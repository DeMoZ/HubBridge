package com.demoz.hubbridge

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class AnnouncedNetworksTest {

    @Test
    fun theNetworkThatWasUpAlreadyHasTheAnnouncement() {
        val networks = AnnouncedNetworks(listOf("home"))
        assertFalse(networks.needsAnnouncement("home"))
        // Reported again: it reconnected.
        assertTrue(networks.needsAnnouncement("home"))
    }

    @Test
    fun aNetworkThatAppearsLaterIsAnnouncedOn() {
        // At a boot, before Wi-Fi is up.
        assertTrue(AnnouncedNetworks(emptyList<String>()).needsAnnouncement("home"))
        assertTrue(AnnouncedNetworks(listOf("home")).needsAnnouncement("office"))
    }

    @Test
    fun aNetworkLostBeforeItsReportIsAnnouncedOnWhenItReturns() {
        val networks = AnnouncedNetworks(listOf("home"))
        networks.lost("home")
        assertTrue(networks.needsAnnouncement("home"))
    }
}
