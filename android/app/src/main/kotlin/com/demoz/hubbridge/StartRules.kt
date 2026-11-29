package com.demoz.hubbridge

// When the bridge starts and stops, with no Android types, so that the JVM tests
// (`StartRulesTest`) can run them.

/** What the user chose: the bridge on or off, and the mode (Wi-Fi/LAN + ADB, or ADB only). */
data class Saved(val on: Boolean = false, val lan: Boolean = true)

/** What asks the bridge to start or stop. */
enum class Trigger {
    BOOT,
    PACKAGE_REPLACED,

    /** Android restarts the sticky service after it ended the process. */
    STICKY_RESTART,
    USER_ON,

    /** The app's screen came to the front. */
    APP_OPENED,

    /** The phone's button or Stop in the notification. */
    USER_OFF,

    /** A computer starting the bridge by itself, over adb. */
    ADB_AUTO,
    ADB_START,
    ADB_STOP,

    /** A tap on the "HubBridge is off" notification. */
    RESUME_TAP,

    /** Pair a new computer. */
    PAIR,
}

/** [start]: the bridge should run, in the mode [saved] names. [saved] is what to keep. */
data class Decision(val start: Boolean, val stop: Boolean, val saved: Saved)

object StartRules {
    /** [mode] is the mode the trigger names (true = Wi-Fi/LAN + ADB), if it names one. */
    fun decide(trigger: Trigger, saved: Saved, mode: Boolean? = null): Decision = when (trigger) {
        // Only an explicit user action changes the choice, and these are none.
        Trigger.BOOT, Trigger.PACKAGE_REPLACED, Trigger.STICKY_RESTART, Trigger.APP_OPENED, Trigger.ADB_AUTO ->
            Decision(start = saved.on, stop = false, saved = saved)
        Trigger.USER_ON, Trigger.ADB_START ->
            Decision(start = true, stop = false, saved = Saved(on = true, lan = mode ?: saved.lan))
        Trigger.RESUME_TAP, Trigger.PAIR ->
            Decision(start = true, stop = false, saved = saved.copy(on = true))
        Trigger.USER_OFF, Trigger.ADB_STOP ->
            Decision(start = false, stop = true, saved = saved.copy(on = false))
    }

    /**
     * Whether a boot, an update or the opened screen has anything left to do. A computer may
     * have started the bridge before the broadcast arrived: then no start is needed, and
     * "HubBridge is off" must not be shown.
     */
    fun receiverActs(decision: Decision, running: Boolean): Boolean = decision.start && !running

    /** The extras of the adb entry point (`ControlActivity`). Without `on` there is no request. */
    fun controlTrigger(on: Boolean?, auto: Boolean): Trigger? = when {
        on == null -> null
        !on -> Trigger.ADB_STOP
        auto -> Trigger.ADB_AUTO
        else -> Trigger.ADB_START
    }
}
