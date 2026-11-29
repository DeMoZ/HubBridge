package com.demoz.hubbridge

import android.app.Activity
import android.os.Bundle

/**
 * The adb entry point of a computer: turns the bridge on or off, with no UI. The manifest
 * guards it with `android.permission.DUMP`, which only the shell user (adb) and the system
 * hold. It never opens a pairing window.
 *
 * `adb shell am start -n com.demoz.hubbridge/.ControlActivity --ez on true [--ez auto true] [--ez lan false]`
 */
class ControlActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        handle()
        // Theme.NoDisplay: the activity must be finished before it would be shown.
        finish()
    }

    private fun handle() {
        val extras = intent?.extras
        fun flag(name: String): Boolean? =
            if (extras?.containsKey(name) == true) extras.getBoolean(name) else null

        val trigger = StartRules.controlTrigger(flag("on"), flag("auto") == true) ?: return
        val mode = flag(BridgeService.EXTRA_LAN)
        val decision = StartRules.decide(trigger, BridgePrefs(this).load(), mode)
        if (!decision.start && !decision.stop) return
        // The service applies the same rules and saves the choice.
        val service = BridgeService.triggerIntent(this, trigger, mode)
        try {
            if (decision.stop) startService(service) else startForegroundService(service)
        } catch (e: IllegalStateException) {
            BridgeService.startRefused(this, e)
        } catch (e: SecurityException) {
            BridgeService.startRefused(this, e)
        }
    }
}
