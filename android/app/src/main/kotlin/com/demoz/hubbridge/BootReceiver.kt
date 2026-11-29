package com.demoz.hubbridge

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

/**
 * Starts the bridge again after a boot (once the phone is unlocked) and after an app update,
 * when the user had it on. Both broadcasts can only be sent by the system.
 */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        // The receiver is exported: an explicit intent with any other action means nothing.
        val trigger = when (intent.action) {
            Intent.ACTION_BOOT_COMPLETED -> Trigger.BOOT
            Intent.ACTION_MY_PACKAGE_REPLACED -> Trigger.PACKAGE_REPLACED
            else -> return
        }
        val decision = StartRules.decide(trigger, BridgePrefs(context).load())
        if (!StartRules.receiverActs(decision, BridgeService.isRunning)) return
        // Shown first, so that a refused start is never silent; the service removes it once it runs.
        ResumeNotification.show(context, context.getString(R.string.resume_tap))
        try {
            context.startForegroundService(BridgeService.triggerIntent(context, trigger))
        } catch (e: IllegalStateException) {
            BridgeService.startRefused(context, e)
        } catch (e: SecurityException) {
            BridgeService.startRefused(context, e)
        }
    }
}

/** "HubBridge is off": the way back when the bridge could not start by itself. */
object ResumeNotification {
    private const val CHANNEL = "resume"
    private const val ID = 2

    fun show(context: Context, text: String) {
        val manager = context.getSystemService(NotificationManager::class.java)
        // Low: no sound. It is shown at every boot and update until the bridge runs, and
        // again after every failed start. Android lets an app lower an existing channel.
        manager.createNotificationChannel(
            NotificationChannel(CHANNEL, context.getString(R.string.channel_resume), NotificationManager.IMPORTANCE_LOW)
        )
        val resume = PendingIntent.getForegroundService(
            context,
            2,
            Intent(context, BridgeService::class.java).setAction(BridgeService.ACTION_RESUME),
            PendingIntent.FLAG_IMMUTABLE,
        )
        manager.notify(
            ID,
            Notification.Builder(context, CHANNEL)
                .setSmallIcon(R.drawable.ic_stat)
                .setContentTitle(context.getString(R.string.resume_title))
                .setContentText(text)
                .setContentIntent(resume)
                .setAutoCancel(true)
                .setOnlyAlertOnce(true)
                .build(),
        )
    }

    fun cancel(context: Context) {
        context.getSystemService(NotificationManager::class.java).cancel(ID)
    }
}
