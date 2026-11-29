package com.demoz.hubbridge

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

private val mac = listOf("MacBook Pro")

class PhoneStatusTest {

    private fun of(
        on: Boolean = true,
        running: Boolean = true,
        computers: List<String> = emptyList(),
        paired: List<String> = emptyList(),
        pairing: Boolean = false,
        error: ErrorKind? = null,
    ) = PhoneStatus.of(on, running, computers, paired, pairing, error, 47800)

    @Test
    fun onAndConnectedNamesTheComputers() {
        assertEquals(Status(Status.Key.CONNECTED, mac), of(computers = mac, paired = mac))
        assertEquals(
            Status(Status.Key.CONNECTED, listOf("MacBook Pro, Desk PC")),
            of(computers = listOf("MacBook Pro", "Desk PC")),
        )
    }

    @Test
    fun onAndWaitingNamesThePairedComputers() {
        assertEquals(Status(Status.Key.WAITING, mac), of(paired = mac))
    }

    @Test
    fun onWithNothingPairedAsksToPair() {
        assertEquals(Status(Status.Key.NOTHING_PAIRED), of())
    }

    @Test
    fun offSaysSo() {
        assertEquals(Status(Status.Key.OFF), of(on = false, running = false, paired = mac))
    }

    @Test
    fun aBusyPortIsNamedWithItsNumber() {
        assertEquals(
            Status(Status.Key.PORT_BUSY, listOf("47800")),
            of(running = false, error = ErrorKind.PORT_BUSY),
        )
    }

    @Test
    fun aRefusedStartAndAStartUnderWay() {
        assertEquals(Status(Status.Key.START_REFUSED), of(running = false, error = ErrorKind.START_REFUSED))
        assertEquals(Status(Status.Key.STARTING), of(running = false))
    }

    @Test
    fun pairingComesBeforeTheConnections() {
        assertEquals(Status(Status.Key.PAIRING), of(computers = mac, paired = mac, pairing = true))
    }

    @Test
    fun aBridgeThatIsOnCanAlwaysBeTurnedOff() {
        assertTrue(PhoneStatus.offersTurnOff(on = true, running = false))
        assertTrue(PhoneStatus.offersTurnOff(on = true, running = true))
        assertTrue(PhoneStatus.offersTurnOff(on = false, running = true))
        assertFalse(PhoneStatus.offersTurnOff(on = false, running = false))
    }

    @Test
    fun wifiIsMissedOnlyByARunningBridgeInLanMode() {
        assertTrue(PhoneStatus.warnsNoWifi(running = true, lan = true, hasNetwork = false))
        assertFalse(PhoneStatus.warnsNoWifi(running = true, lan = true, hasNetwork = true))
        assertFalse(PhoneStatus.warnsNoWifi(running = true, lan = false, hasNetwork = false))
        assertFalse(PhoneStatus.warnsNoWifi(running = false, lan = true, hasNetwork = false))
    }

    @Test
    fun theNotificationTitle() {
        fun title(
            pin: String? = null,
            mirrorHost: String? = null,
            shownOn: String? = null,
            computers: List<String> = emptyList(),
            paired: List<String> = mac,
        ) = PhoneStatus.title(pin, mirrorHost, shownOn, computers, paired)

        assertEquals(
            Status(Status.Key.PIN, listOf("123456")),
            title(pin = "123456", mirrorHost = "MacBook Pro", shownOn = "HDMI Screen", computers = mac),
        )
        assertEquals(
            Status(Status.Key.MIRRORING, listOf("MacBook Pro", "HDMI Screen")),
            title(mirrorHost = "MacBook Pro", shownOn = "HDMI Screen", computers = mac),
        )
        // A mirror that is not on a display yet is not announced.
        assertEquals(Status(Status.Key.CONNECTED, mac), title(mirrorHost = "MacBook Pro", computers = mac))
        assertEquals(Status(Status.Key.WAITING, mac), title())
        assertEquals(Status(Status.Key.NOTHING_PAIRED), title(paired = emptyList()))
    }
}
