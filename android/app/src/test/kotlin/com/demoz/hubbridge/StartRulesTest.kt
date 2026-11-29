package com.demoz.hubbridge

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

private val onLan = Saved(on = true, lan = true)
private val onAdb = Saved(on = true, lan = false)
private val offAdb = Saved(on = false, lan = false)

class StartRulesTest {

    private fun starts(saved: Saved) = Decision(start = true, stop = false, saved = saved)
    private fun nothing(saved: Saved) = Decision(start = false, stop = false, saved = saved)
    private fun stops(saved: Saved) = Decision(start = false, stop = true, saved = saved)

    private fun startsOnlyWhenOn(trigger: Trigger) {
        assertEquals(starts(onAdb), StartRules.decide(trigger, onAdb))
        assertEquals(nothing(offAdb), StartRules.decide(trigger, offAdb))
    }

    @Test
    fun bootStartsOnlyWhenOn() = startsOnlyWhenOn(Trigger.BOOT)

    @Test
    fun packageReplacedStartsOnlyWhenOn() = startsOnlyWhenOn(Trigger.PACKAGE_REPLACED)

    @Test
    fun aStickyRestartStartsOnlyWhenOn() = startsOnlyWhenOn(Trigger.STICKY_RESTART)

    @Test
    fun theOpenedScreenStartsOnlyWhenOn() = startsOnlyWhenOn(Trigger.APP_OPENED)

    /** After a force stop nothing restarts the bridge: opening the app does, and only then. */
    @Test
    fun theOpenedScreenStartsABridgeThatIsOnAndNotRunning() {
        val opened = StartRules.decide(Trigger.APP_OPENED, onLan)
        assertTrue(StartRules.receiverActs(opened, running = false))
        assertFalse(StartRules.receiverActs(opened, running = true))
        assertFalse(StartRules.receiverActs(StartRules.decide(Trigger.APP_OPENED, offAdb), running = false))
    }

    @Test
    fun userOnSavesOnAndTheMode() {
        assertEquals(starts(onAdb), StartRules.decide(Trigger.USER_ON, Saved(), mode = false))
        assertEquals(starts(onLan), StartRules.decide(Trigger.USER_ON, offAdb, mode = true))
    }

    @Test
    fun userOffStopsAndSavesOff() {
        assertEquals(stops(offAdb), StartRules.decide(Trigger.USER_OFF, onAdb))
    }

    @Test
    fun anAutomaticAdbStartStartsOnlyWhenOn() = startsOnlyWhenOn(Trigger.ADB_AUTO)

    @Test
    fun anAutomaticStartWhileOffStaysOff() {
        // Not even with a mode in the request.
        assertEquals(nothing(Saved()), StartRules.decide(Trigger.ADB_AUTO, Saved(), mode = false))
    }

    @Test
    fun anAdbStartSavesOnAndKeepsTheMode() {
        assertEquals(starts(onAdb), StartRules.decide(Trigger.ADB_START, offAdb))
    }

    @Test
    fun anAdbStartWithAModeSavesThatMode() {
        assertEquals(starts(onLan), StartRules.decide(Trigger.ADB_START, offAdb, mode = true))
        assertEquals(starts(onAdb), StartRules.decide(Trigger.ADB_START, onLan, mode = false))
    }

    @Test
    fun anAdbStopStopsAndSavesOff() {
        assertEquals(stops(offAdb), StartRules.decide(Trigger.ADB_STOP, onAdb))
    }

    @Test
    fun aTapOnTheResumeNotificationTurnsOn() {
        assertEquals(starts(onAdb), StartRules.decide(Trigger.RESUME_TAP, offAdb))
    }

    @Test
    fun pairingWhileOffTurnsOnInTheSavedMode() {
        assertEquals(starts(onAdb), StartRules.decide(Trigger.PAIR, offAdb))
    }

    @Test
    fun stopThenBootDoesNotStart() {
        val stopped = StartRules.decide(Trigger.USER_OFF, onLan).saved
        assertEquals(nothing(stopped), StartRules.decide(Trigger.BOOT, stopped))
    }

    @Test
    fun aNewInstallIsOffInLanMode() {
        assertEquals(Saved(on = false, lan = true), Saved())
    }

    @Test
    fun aBootOrUpdateLeavesARunningBridgeAlone() {
        val start = StartRules.decide(Trigger.PACKAGE_REPLACED, onLan)
        assertTrue(StartRules.receiverActs(start, running = false))
        assertFalse(StartRules.receiverActs(start, running = true))
        assertFalse(StartRules.receiverActs(StartRules.decide(Trigger.BOOT, offAdb), running = false))
    }

    @Test
    fun theExtrasOfTheAdbEntryPoint() {
        assertEquals(Trigger.ADB_START, StartRules.controlTrigger(on = true, auto = false))
        assertEquals(Trigger.ADB_AUTO, StartRules.controlTrigger(on = true, auto = true))
        assertEquals(Trigger.ADB_STOP, StartRules.controlTrigger(on = false, auto = false))
        assertEquals(Trigger.ADB_STOP, StartRules.controlTrigger(on = false, auto = true))
        assertNull(StartRules.controlTrigger(on = null, auto = false))
    }
}
