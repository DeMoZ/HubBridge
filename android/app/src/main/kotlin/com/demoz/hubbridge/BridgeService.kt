package com.demoz.hubbridge

import android.app.KeyguardManager
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.content.res.Configuration
import android.hardware.usb.UsbDeviceConnection
import android.hardware.usb.UsbManager
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import android.provider.Settings
import android.util.Log
import org.json.JSONObject
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.CopyOnWriteArraySet
import java.util.concurrent.Executors

/**
 * Foreground service that keeps the bridge alive with the screen off: runs the native
 * agent, holds a partial wake lock and a low-latency Wi-Fi lock, announces itself on NSD,
 * and pushes USB hot-plug changes to the agent.
 */
class BridgeService : Service(), NativeAgent.Callbacks {

    private val main = Handler(Looper.getMainLooper())
    private val io = Executors.newSingleThreadExecutor()
    private lateinit var scanner: UsbScanner
    private lateinit var nsd: NsdAdvertiser
    private lateinit var displayWatcher: DisplayWatcher
    private var wakeLock: PowerManager.WakeLock? = null
    private var wifiLock: WifiManager.WifiLock? = null
    private var running = false
    private var wifiCallback: ConnectivityManager.NetworkCallback? = null
    /** Port, agent id and name of the announcement in LAN mode. */
    private var nsdInfo: Triple<Int, String, String>? = null
    private var nsdRegisteredAt = 0L
    /** The Wi-Fi networks that were up when the announcement was made. */
    private var announcedOn = AnnouncedNetworks<Network>(emptyList())
    private lateinit var mirrorOutput: MirrorOutput
    /** Connections opened for hosts, by device id. */
    private val connections = ConcurrentHashMap<Int, UsbDeviceConnection>()

    /** Under the lock screen, and with the screen off, the monitor shows no picture. */
    private val screenReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            val locked = intent.action == Intent.ACTION_SCREEN_OFF || isLocked()
            if (running) NativeAgent.setPhoneLocked(locked && intent.action != Intent.ACTION_USER_PRESENT)
        }
    }

    private fun isLocked(): Boolean = getSystemService(KeyguardManager::class.java).isKeyguardLocked

    private val usbReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            Log.i(TAG, "USB event ${intent.action}")
            pushDevices()
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        instance = this
        scanner = UsbScanner(this)
        nsd = NsdAdvertiser(this)
        displayWatcher = DisplayWatcher(this) { json -> if (running) NativeAgent.setDisplays(json) }
        mirrorOutput = MirrorOutput(this) { main.post { notifyChanged() } }
        createChannel()
        val filter = IntentFilter().apply {
            addAction(UsbManager.ACTION_USB_DEVICE_ATTACHED)
            addAction(UsbManager.ACTION_USB_DEVICE_DETACHED)
            addAction(ACTION_USB_PERMISSION)
        }
        val screen = IntentFilter().apply {
            addAction(Intent.ACTION_SCREEN_OFF)
            addAction(Intent.ACTION_SCREEN_ON)
            addAction(Intent.ACTION_USER_PRESENT)
        }
        if (Build.VERSION.SDK_INT >= 33) {
            registerReceiver(usbReceiver, filter, Context.RECEIVER_NOT_EXPORTED)
            registerReceiver(screenReceiver, screen, Context.RECEIVER_NOT_EXPORTED)
        } else {
            @Suppress("UnspecifiedRegisterReceiverFlag")
            registerReceiver(usbReceiver, filter)
            @Suppress("UnspecifiedRegisterReceiverFlag")
            registerReceiver(screenReceiver, screen)
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_RESCAN) {
            if (running) {
                pushDevices()
                return START_STICKY
            }
            return stopUnused()
        }
        val trigger = triggerOf(intent) ?: return if (running) START_STICKY else stopUnused()
        val prefs = BridgePrefs(this)
        val mode = intent?.takeIf { it.hasExtra(EXTRA_LAN) }?.getBooleanExtra(EXTRA_LAN, true)
        val decision = StartRules.decide(trigger, prefs.load(), mode)
        prefs.save(decision.saved)
        if (decision.stop) {
            lastError = ""
            lastErrorKind = null
            ResumeNotification.cancel(this)
            stopSelf()
            return START_NOT_STICKY
        }
        if (!decision.start) {
            if (running) return START_STICKY
            // A sticky restart (a null intent) owes Android no notification; every other
            // way in here started a foreground service, which has to show one.
            if (intent == null) {
                stopSelf()
                return START_NOT_STICKY
            }
            return stopUnused()
        }
        if (!startForegroundNow()) return START_NOT_STICKY
        if (!running || decision.saved.lan != lanMode) {
            if (!startAgent(decision.saved.lan)) {
                stopSelf()
                return START_NOT_STICKY
            }
        }
        // Also when it was running already: "HubBridge is off" may have been shown since.
        ResumeNotification.cancel(this)
        if (trigger == Trigger.PAIR) {
            pin = NativeAgent.startPairing()
        }
        notifyChanged()
        return START_STICKY
    }

    /** A null intent is Android restarting the sticky service. */
    private fun triggerOf(intent: Intent?): Trigger? {
        if (intent == null) return Trigger.STICKY_RESTART
        return when (intent.action) {
            ACTION_START -> Trigger.USER_ON
            ACTION_STOP -> Trigger.USER_OFF
            ACTION_PAIR -> Trigger.PAIR
            ACTION_RESUME -> Trigger.RESUME_TAP
            ACTION_TRIGGER -> Trigger.entries.firstOrNull { it.name == intent.getStringExtra(EXTRA_TRIGGER) }
            else -> null
        }
    }

    /** Ends a start that has nothing to do, after the notification Android asks for. */
    private fun stopUnused(): Int {
        if (startForegroundNow()) stopSelf()
        return START_NOT_STICKY
    }

    /** False when Android refused: the service is stopped and the way back is shown. */
    private fun startForegroundNow(): Boolean {
        val n = buildNotification()
        try {
            if (Build.VERSION.SDK_INT >= 29) {
                startForeground(NOTIFICATION_ID, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
            } else {
                startForeground(NOTIFICATION_ID, n)
            }
            return true
        } catch (e: RuntimeException) {
            // ForegroundServiceStartNotAllowedException (an IllegalStateException) or SecurityException.
            if (e !is IllegalStateException && e !is SecurityException) throw e
            startRefused(this, e)
            stopSelf()
            return false
        }
    }

    /** False when the agent could not start: the reason is kept and shown. */
    private fun startAgent(lan: Boolean): Boolean {
        val name = Settings.Global.getString(contentResolver, Settings.Global.DEVICE_NAME)?.trim()?.ifEmpty { null } ?: Build.MODEL
        val version = try {
            packageManager.getPackageInfo(packageName, 0).versionName ?: "?"
        } catch (_: PackageManager.NameNotFoundException) {
            "?"
        }
        val p = NativeAgent.start(
            filesDir.absolutePath,
            name,
            "${Build.MANUFACTURER} ${Build.MODEL}",
            "Android ${Build.VERSION.RELEASE} (API ${Build.VERSION.SDK_INT})",
            version,
            packageManager.hasSystemFeature(PackageManager.FEATURE_USB_HOST),
            PORT,
            lan,
            this,
        )
        running = p > 0
        port = p
        lanMode = lan
        pin = ""
        if (!running) {
            lastError = "Cannot start the agent on port $PORT: is the port busy? (see logcat, tag HubBridge)"
            lastErrorKind = ErrorKind.PORT_BUSY
            ResumeNotification.show(this, getString(R.string.resume_port_busy, PORT))
            notifyChanged()
            return false
        }
        lastError = ""
        lastErrorKind = null
        ResumeNotification.cancel(this)
        acquireLocks()
        pushDevices()
        displayWatcher.start()
        val power = getSystemService(PowerManager::class.java)
        NativeAgent.setPhoneLocked(!power.isInteractive || isLocked())
        if (lan) {
            val id = try { JSONObject(NativeAgent.status()).getString("agent_id") } catch (_: Exception) { "" }
            nsdInfo = Triple(p, id, name)
            registerNsd()
            watchWifi()
        } else {
            unwatchWifi()
            nsd.unregister()
        }
        notifyChanged()
        return true
    }

    private fun registerNsd() {
        val (p, id, name) = nsdInfo ?: return
        nsdRegisteredAt = SystemClock.elapsedRealtime()
        nsd.register(p, id, name)
    }

    private val reregisterNsd = Runnable { if (running && lanMode) registerNsd() }

    /**
     * An announcement made before Wi-Fi was up (at boot) or before it reconnected may never
     * reach the network, so it is made again for every Wi-Fi network that appears, at most
     * once a second. Android also reports the networks that are up already, and those have
     * the announcement.
     */
    private fun watchWifi() {
        if (wifiCallback != null) return
        val connectivity = getSystemService(ConnectivityManager::class.java)
        @Suppress("DEPRECATION")
        val up = connectivity.allNetworks.filter {
            connectivity.getNetworkCapabilities(it)?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true
        }
        announcedOn = AnnouncedNetworks(up)
        val callback = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                main.post {
                    if (!announcedOn.needsAnnouncement(network)) return@post
                    main.removeCallbacks(reregisterNsd)
                    val wait = nsdRegisteredAt + NSD_MIN_INTERVAL_MS - SystemClock.elapsedRealtime()
                    main.postDelayed(reregisterNsd, wait.coerceAtLeast(0))
                }
            }

            override fun onLost(network: Network) {
                main.post { announcedOn.lost(network) }
            }
        }
        val wifi = NetworkRequest.Builder().addTransportType(NetworkCapabilities.TRANSPORT_WIFI).build()
        connectivity.registerNetworkCallback(wifi, callback)
        wifiCallback = callback
    }

    private fun unwatchWifi() {
        wifiCallback?.let { getSystemService(ConnectivityManager::class.java).unregisterNetworkCallback(it) }
        wifiCallback = null
        main.removeCallbacks(reregisterNsd)
    }

    /** Samsung DeX can change the configuration without a display event. */
    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        displayWatcher.push()
        // The language may be what changed.
        createChannel()
        notifyChanged()
    }

    private fun acquireLocks() {
        if (wakeLock == null) {
            val pm = getSystemService(PowerManager::class.java)
            wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "HubBridge:bridge").apply {
                setReferenceCounted(false)
                acquire()
            }
        }
        if (wifiLock == null) {
            val wm = applicationContext.getSystemService(WifiManager::class.java)
            // Low-latency mode turns off Wi-Fi power save while the screen is off (API 29+).
            @Suppress("DEPRECATION")
            val mode = if (Build.VERSION.SDK_INT >= 29) WifiManager.WIFI_MODE_FULL_LOW_LATENCY else WifiManager.WIFI_MODE_FULL_HIGH_PERF
            wifiLock = wm.createWifiLock(mode, "HubBridge").apply {
                setReferenceCounted(false)
                acquire()
            }
        }
    }

    /** Re-scan USB off the main thread (opening devices does I/O) and hand the list to Rust. */
    fun pushDevices() {
        if (!running) return
        io.execute {
            NativeAgent.setDevices(scanner.scanJson())
        }
    }

    // --- NativeAgent.Callbacks (Rust threads) -------------------------------------------

    override fun onPermissionRequested(deviceId: Int) {
        main.post {
            val dev = scanner.find(deviceId) ?: return@post
            val usb = getSystemService(UsbManager::class.java)
            if (usb.hasPermission(dev)) {
                pushDevices()
                return@post
            }
            // The system fills in extras, so the PendingIntent must be mutable on API 31+.
            val flags = if (Build.VERSION.SDK_INT >= 31) PendingIntent.FLAG_MUTABLE else 0
            val pi = PendingIntent.getBroadcast(
                this, deviceId, Intent(ACTION_USB_PERMISSION).setPackage(packageName), flags
            )
            usb.requestPermission(dev, pi)
        }
    }

    override fun onStatusChanged() {
        main.post { notifyChanged() }
    }

    override fun onOpenDevice(deviceId: Int): Int {
        val usb = getSystemService(UsbManager::class.java) ?: return -3
        val dev = scanner.find(deviceId) ?: return -2
        if (!usb.hasPermission(dev)) return -1
        connections.remove(deviceId)?.close()
        val conn = usb.openDevice(dev) ?: return -3
        connections[deviceId] = conn
        Log.i(TAG, "opened ${dev.deviceName} for a host")
        return conn.fileDescriptor
    }

    override fun onCloseDevice(deviceId: Int) {
        connections.remove(deviceId)?.let {
            it.close()
            Log.i(TAG, "closed device $deviceId")
        }
        // The kernel driver may re-attach (e.g. a flash drive is mounted again): rescan.
        pushDevices()
    }

    override fun onMirrorStart(streamId: Long, displayId: Int, width: Int, height: Int, fps: Int): Int =
        mirrorOutput.start(streamId, displayId, width, height)

    override fun onVideoFrame(streamId: Long, data: ByteArray, ptsUs: Long, flags: Int): Int =
        mirrorOutput.frame(streamId, data, ptsUs, flags)

    override fun onMirrorStats(streamId: Long): String = mirrorOutput.stats(streamId)

    override fun onMirrorStop(streamId: Long) = mirrorOutput.stop(streamId)

    // --- UI / notification ---------------------------------------------------------------

    private fun notifyChanged() {
        if (running) {
            getSystemService(NotificationManager::class.java).notify(NOTIFICATION_ID, buildNotification())
        }
        for (l in listeners) l()
    }

    /** Also renames the channel after a change of the phone's language. */
    private fun createChannel() {
        val ch = NotificationChannel(CHANNEL, getString(R.string.channel_bridge), NotificationManager.IMPORTANCE_LOW)
        getSystemService(NotificationManager::class.java).createNotificationChannel(ch)
    }

    private fun title(s: Status): String {
        val text = when (s.key) {
            Status.Key.PIN, Status.Key.PAIRING -> R.string.note_pin
            Status.Key.MIRRORING -> R.string.note_mirroring
            Status.Key.CONNECTED -> R.string.note_connected
            Status.Key.WAITING -> R.string.note_waiting
            Status.Key.NOTHING_PAIRED -> R.string.note_nothing_paired
            Status.Key.OFF, Status.Key.STARTING, Status.Key.PORT_BUSY, Status.Key.START_REFUSED ->
                R.string.status_starting
        }
        return getString(text, *s.args.toTypedArray())
    }

    private fun buildNotification(): Notification {
        val st = statusOrNull()
        // A mirror's video connection names the computer whose screen is shown.
        val mirrorHost = sessions(st).firstOrNull { it.optBoolean("media") }?.optString("host_name")
        val devices = st?.optInt("devices") ?: 0
        val shownPin = pin.takeIf { it.isNotEmpty() && st?.optBoolean("pairing_active") == true }
        val title = if (!running) {
            getString(R.string.status_starting)
        } else {
            title(
                PhoneStatus.title(
                    shownPin, mirrorHost, mirrorOutput.shownOn,
                    computers(st).map { it.optString("host_name") }, pairedNames(st),
                )
            )
        }
        val mode = getString(if (lanMode) R.string.mode_lan else R.string.mode_adb)
        val open = PendingIntent.getActivity(
            this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE
        )
        val stop = PendingIntent.getService(
            this, 1, Intent(this, BridgeService::class.java).setAction(ACTION_STOP), PendingIntent.FLAG_IMMUTABLE
        )
        return Notification.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_stat)
            .setContentTitle(title)
            .setContentText(
                getString(R.string.note_content, mode, resources.getQuantityString(R.plurals.usb_count, devices, devices))
            )
            .setContentIntent(open)
            .setOngoing(true)
            .addAction(Notification.Action.Builder(null, getString(R.string.turn_off), stop).build())
            .build()
    }

    override fun onDestroy() {
        instance = null
        running = false
        displayWatcher.stop()
        mirrorOutput.stopAll()
        unwatchWifi()
        unregisterReceiver(screenReceiver)
        unregisterReceiver(usbReceiver)
        for (c in connections.values) c.close()
        connections.clear()
        nsd.unregister()
        NativeAgent.stop()
        wakeLock?.release()
        wifiLock?.release()
        io.shutdown()
        pin = ""
        for (l in listeners) l()
        super.onDestroy()
    }

    companion object {
        private const val TAG = "HubBridge"
        const val PORT = 47800
        const val CHANNEL = "bridge"
        const val NOTIFICATION_ID = 1
        const val ACTION_START = "com.demoz.hubbridge.START"
        const val ACTION_STOP = "com.demoz.hubbridge.STOP"
        const val ACTION_PAIR = "com.demoz.hubbridge.PAIR"
        const val ACTION_RESCAN = "com.demoz.hubbridge.RESCAN"
        const val ACTION_USB_PERMISSION = "com.demoz.hubbridge.USB_PERMISSION"
        const val ACTION_RESUME = "com.demoz.hubbridge.RESUME"
        /** A start asked for by the system or by a computer; [EXTRA_TRIGGER] names which. */
        const val ACTION_TRIGGER = "com.demoz.hubbridge.TRIGGER"
        const val EXTRA_LAN = "lan"
        const val EXTRA_TRIGGER = "trigger"
        private const val NSD_MIN_INTERVAL_MS = 1000L

        @Volatile var instance: BridgeService? = null
            private set
        @Volatile var port: Int = -1
            private set
        @Volatile var lanMode: Boolean = true
            private set
        @Volatile var pin: String = ""
            private set
        @Volatile var lastError: String = ""
            private set
        @Volatile var lastErrorKind: ErrorKind? = null
            private set

        /** Android did not let the service start: keep the reason and show the way back. */
        fun startRefused(context: Context, e: Exception) {
            Log.w(TAG, "Android refused to start the bridge", e)
            lastError = "Android did not let HubBridge start: ${e.message}"
            lastErrorKind = ErrorKind.START_REFUSED
            ResumeNotification.show(context, context.getString(R.string.resume_refused))
            for (l in listeners) l()
        }

        /** UI listeners, called on the main thread. */
        val listeners = CopyOnWriteArraySet<() -> Unit>()

        val isRunning: Boolean get() = instance?.running == true

        fun statusOrNull(): JSONObject? {
            if (!isRunning) return null
            val s = NativeAgent.status()
            return if (s.isEmpty()) null else try { JSONObject(s) } catch (_: Exception) { null }
        }

        /** The sessions that are computers: a mirror's video connection is not another one. */
        fun computers(status: JSONObject?): List<JSONObject> = sessions(status).filter { !it.optBoolean("media") }

        fun pairedNames(status: JSONObject?): List<String> {
            val all = status?.optJSONArray("paired_hosts") ?: return emptyList()
            return (0 until all.length()).map { all.getJSONObject(it).optString("name") }
        }

        fun sessions(status: JSONObject?): List<JSONObject> {
            val all = status?.optJSONArray("sessions") ?: return emptyList()
            return (0 until all.length()).map { all.getJSONObject(it) }
        }

        /** [lan] goes with [ACTION_START] only: every other action keeps the saved mode. */
        fun send(context: Context, action: String, lan: Boolean? = null) {
            val i = Intent(context, BridgeService::class.java).setAction(action)
            if (lan != null) i.putExtra(EXTRA_LAN, lan)
            if (action == ACTION_STOP) context.startService(i) else context.startForegroundService(i)
        }

        /** [send] for a [Trigger] that has no action of its own. */
        fun triggerIntent(context: Context, trigger: Trigger, lan: Boolean? = null): Intent {
            val i = Intent(context, BridgeService::class.java).setAction(ACTION_TRIGGER)
            if (lan != null) i.putExtra(EXTRA_LAN, lan)
            return i.putExtra(EXTRA_TRIGGER, trigger.name)
        }
    }
}
