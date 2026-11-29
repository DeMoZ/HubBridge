package com.demoz.hubbridge

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Typeface
import android.hardware.usb.UsbManager
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.PowerManager
import android.provider.Settings
import android.view.View
import android.widget.Button
import android.widget.LinearLayout
import android.widget.RadioButton
import android.widget.RadioGroup
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import java.net.Inet4Address

/**
 * One screen: what the bridge is doing in one sentence, the button that turns it on or off,
 * and below it pairing, the connection mode, the USB devices and the paired computers.
 */
class MainActivity : Activity() {

    private lateinit var status: TextView
    private lateinit var noWifi: TextView
    private lateinit var battery: LinearLayout
    private lateinit var power: Button
    private lateinit var pinView: TextView
    private lateinit var modeLan: RadioButton
    private lateinit var modeAdb: RadioButton
    private lateinit var address: TextView
    private lateinit var devices: TextView
    private lateinit var hosts: LinearLayout
    private val refresh: () -> Unit = { render() }

    private val networkCallback = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) = runOnUiThread(refresh)
        override fun onLost(network: Network) = runOnUiThread(refresh)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val pad = (16 * resources.displayMetrics.density).toInt()
        val col = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(pad, pad, pad, pad)
        }
        fun button(parent: LinearLayout, text: Int, style: Int = 0, onClick: () -> Unit) =
            Button(this, null, 0, style.takeIf { it != 0 } ?: android.R.style.Widget_DeviceDefault_Button).apply {
                setText(text)
                isAllCaps = false
                setOnClickListener { onClick() }
                parent.addView(this)
            }
        fun label(parent: LinearLayout, sizeSp: Float, bold: Boolean = false, text: Int = 0) = TextView(this).apply {
            textSize = sizeSp
            if (bold) typeface = Typeface.DEFAULT_BOLD
            if (text != 0) setText(text)
            setPadding(0, pad / 2, 0, pad / 2)
            setTextIsSelectable(true)
            parent.addView(this)
        }

        label(col, 22f, bold = true, text = R.string.app_name)
        status = label(col, 17f)
        noWifi = label(col, 14f, text = R.string.no_wifi)
        battery = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        col.addView(battery)
        label(battery, 14f, text = R.string.battery_warning)
        button(battery, R.string.battery_allow) { askToIgnoreBatteryOptimizations() }

        power = button(col, R.string.turn_on, android.R.style.Widget_Material_Button_Colored) { togglePower() }
        power.textSize = 18f
        pinView = label(col, 34f, bold = true).apply { typeface = Typeface.MONOSPACE }

        button(col, R.string.pair_new) {
            ensureNotifications()
            BridgeService.send(this, BridgeService.ACTION_PAIR)
        }
        label(col, 13f, text = R.string.pair_once)

        label(col, 18f, bold = true, text = R.string.connection)
        val modes = RadioGroup(this).apply { orientation = LinearLayout.VERTICAL }
        fun mode(text: Int, lan: Boolean) = RadioButton(this).apply {
            id = View.generateViewId()
            setText(text)
            setOnClickListener { chooseMode(lan) }
            modes.addView(this)
        }
        modeLan = mode(R.string.mode_lan, true)
        modeAdb = mode(R.string.mode_adb, false)
        col.addView(modes)
        address = label(col, 13f)

        label(col, 18f, bold = true, text = R.string.usb_devices)
        devices = label(col, 13f).apply { typeface = Typeface.MONOSPACE }
        button(col, R.string.usb_rescan) {
            if (BridgeService.isRunning) BridgeService.send(this, BridgeService.ACTION_RESCAN)
        }
        label(col, 18f, bold = true, text = R.string.paired_computers)
        hosts = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        col.addView(hosts)

        setContentView(ScrollView(this).apply { addView(col) })
        handleUsbIntent(intent)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handleUsbIntent(intent)
    }

    /** Opened by USB_DEVICE_ATTACHED ("open HubBridge for this device?"): permission is now granted. */
    private fun handleUsbIntent(intent: Intent?) {
        if (intent?.action == "android.hardware.usb.action.USB_DEVICE_ATTACHED" && BridgeService.isRunning) {
            BridgeService.send(this, BridgeService.ACTION_RESCAN)
        }
    }

    override fun onStart() {
        super.onStart()
        BridgeService.listeners.add(refresh)
        getSystemService(ConnectivityManager::class.java)
            .registerNetworkCallback(NetworkRequest.Builder().build(), networkCallback)
    }

    /** Also on the way back from the battery request. */
    override fun onResume() {
        super.onResume()
        startIfLeftOn()
        render()
    }

    /**
     * A bridge that is on and not running (after a force stop, or a kill with no restart by
     * Android, or a refused start) is started from here: a screen in front may start it.
     */
    private fun startIfLeftOn() {
        val decision = StartRules.decide(Trigger.APP_OPENED, BridgePrefs(this).load())
        if (!StartRules.receiverActs(decision, BridgeService.isRunning)) return
        try {
            startForegroundService(BridgeService.triggerIntent(this, Trigger.APP_OPENED))
        } catch (e: IllegalStateException) {
            BridgeService.startRefused(this, e)
        } catch (e: SecurityException) {
            BridgeService.startRefused(this, e)
        }
    }

    override fun onStop() {
        BridgeService.listeners.remove(refresh)
        getSystemService(ConnectivityManager::class.java).unregisterNetworkCallback(networkCallback)
        super.onStop()
    }

    private fun ensureNotifications() {
        if (Build.VERSION.SDK_INT >= 33 &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 1)
        }
    }

    private fun togglePower() {
        if (PhoneStatus.offersTurnOff(BridgePrefs(this).load().on, BridgeService.isRunning)) {
            BridgeService.send(this, BridgeService.ACTION_STOP)
        } else {
            ensureNotifications()
            BridgeService.send(this, BridgeService.ACTION_START, lan = BridgePrefs(this).load().lan)
        }
    }

    /** A bridge that is on is restarted in the new mode; otherwise the mode is only saved. */
    private fun chooseMode(lan: Boolean) {
        val prefs = BridgePrefs(this)
        val saved = prefs.load()
        if (BridgeService.isRunning || saved.on) {
            ensureNotifications()
            BridgeService.send(this, BridgeService.ACTION_START, lan = lan)
        } else {
            prefs.save(saved.copy(lan = lan))
            render()
        }
    }

    /** A sideloaded bridge the user wants to stay reachable: Android's own request screen. */
    @SuppressLint("BatteryLife")
    private fun askToIgnoreBatteryOptimizations() {
        try {
            startActivity(
                Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, Uri.parse("package:$packageName"))
            )
        } catch (_: ActivityNotFoundException) {
            Toast.makeText(this, R.string.battery_no_screen, Toast.LENGTH_LONG).show()
        }
    }

    /** Wi-Fi, or the Ethernet adapter of the hub. */
    @Suppress("DEPRECATION")
    private fun hasLocalNetwork(): Boolean {
        val cm = getSystemService(ConnectivityManager::class.java)
        return cm.allNetworks.any { network ->
            val caps = cm.getNetworkCapabilities(network)
            caps != null && (
                caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
                    caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)
                )
        }
    }

    private fun localIpv4(): String? {
        val cm = getSystemService(ConnectivityManager::class.java)
        val lp: LinkProperties = cm.getLinkProperties(cm.activeNetwork) ?: return null
        return lp.linkAddresses.map { it.address }.firstOrNull { it is Inet4Address }?.hostAddress
    }

    private fun sentence(s: Status): String {
        val text = when (s.key) {
            Status.Key.OFF -> R.string.status_off
            Status.Key.STARTING -> R.string.status_starting
            Status.Key.PORT_BUSY -> R.string.status_port_busy
            Status.Key.START_REFUSED -> R.string.status_start_refused
            Status.Key.PAIRING, Status.Key.PIN -> R.string.status_pairing
            Status.Key.CONNECTED, Status.Key.MIRRORING -> R.string.status_connected
            Status.Key.WAITING -> R.string.status_waiting
            Status.Key.NOTHING_PAIRED -> R.string.status_nothing_paired
        }
        return getString(text, *s.args.toTypedArray())
    }

    private fun render() {
        val running = BridgeService.isRunning
        val saved = BridgePrefs(this).load()
        val lan = if (running) BridgeService.lanMode else saved.lan
        val st = BridgeService.statusOrNull()
        val pairing = st?.optBoolean("pairing_active") == true && BridgeService.pin.isNotEmpty()
        val computers = BridgeService.computers(st).map { it.optString("host_name") }

        status.text = sentence(
            PhoneStatus.of(
                saved.on, running, computers, BridgeService.pairedNames(st), pairing,
                BridgeService.lastErrorKind, BridgeService.PORT,
            )
        )
        noWifi.visibility =
            if (PhoneStatus.warnsNoWifi(running, lan, hasLocalNetwork())) View.VISIBLE else View.GONE
        val exempt = getSystemService(PowerManager::class.java).isIgnoringBatteryOptimizations(packageName)
        battery.visibility = if (exempt) View.GONE else View.VISIBLE
        power.setText(if (PhoneStatus.offersTurnOff(saved.on, running)) R.string.turn_off else R.string.turn_on)

        pinView.visibility = if (pairing) View.VISIBLE else View.GONE
        if (pairing) {
            val left = st?.optInt("pairing_seconds_left") ?: 0
            pinView.text = getString(R.string.pin_with_time, BridgeService.pin, left)
            pinView.textSize = 28f
        }

        modeLan.isChecked = lan
        modeAdb.isChecked = !lan
        // For "Connect by IP address" on networks that block discovery.
        val ip = if (running && lan) localIpv4() else null
        address.visibility = if (ip != null) View.VISIBLE else View.GONE
        if (ip != null) address.text = getString(R.string.address, "$ip:${BridgeService.port}")

        val usb = getSystemService(UsbManager::class.java)
        var list = if (!running) "—" else UsbScanner(this).devices().joinToString("\n") { d ->
            val perm = getString(if (usb.hasPermission(d)) R.string.usb_allowed else R.string.usb_no_permission)
            "[%d] %04x:%04x %s (%s)".format(d.deviceId, d.vendorId, d.productId, d.productName ?: "?", perm)
        }.ifEmpty { getString(R.string.usb_none) }
        if (!packageManager.hasSystemFeature(PackageManager.FEATURE_USB_HOST)) {
            list = "${getString(R.string.usb_no_host)}\n$list"
        }
        devices.text = list

        hosts.removeAllViews()
        val paired = st?.optJSONArray("paired_hosts")
        if (paired == null || paired.length() == 0) {
            hosts.addView(TextView(this).apply { text = if (running) getString(R.string.paired_none) else "—" })
        } else {
            for (i in 0 until paired.length()) {
                val h = paired.getJSONObject(i)
                val id = h.optString("host_id")
                hosts.addView(Button(this).apply {
                    isAllCaps = false
                    text = getString(R.string.forget, h.optString("name"), id.take(8))
                    setOnClickListener { NativeAgent.forgetHost(id); render() }
                })
            }
        }
    }
}
