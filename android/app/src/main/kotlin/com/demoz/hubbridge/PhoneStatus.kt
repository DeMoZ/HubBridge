package com.demoz.hubbridge

// What the phone says about the bridge, with no Android types, so that the JVM tests
// (`PhoneStatusTest`) can run them. The texts are string resources.

/** Why the bridge is not running although it was asked to. */
enum class ErrorKind { PORT_BUSY, START_REFUSED }

/** A sentence to show: which one, and the names it speaks of. */
data class Status(val key: Key, val args: List<String> = emptyList()) {
    enum class Key {
        OFF,

        /** On, but not up (yet). */
        STARTING,
        PORT_BUSY,
        START_REFUSED,
        PAIRING,
        CONNECTED,

        /** On, nobody connected; [Status.args] names the paired computers. */
        WAITING,
        NOTHING_PAIRED,

        /** A notification title only: a computer's screen on a display. Computer, display. */
        MIRRORING,

        /** A notification title only: the PIN. */
        PIN,
    }
}

object PhoneStatus {
    private fun names(computers: List<String>): List<String> = listOf(computers.joinToString(", "))

    /** The screen's one sentence. [computers] are connected now, [paired] may connect. */
    fun of(
        on: Boolean,
        running: Boolean,
        computers: List<String>,
        paired: List<String>,
        pairing: Boolean,
        error: ErrorKind?,
        port: Int,
    ): Status = when {
        !running && error == ErrorKind.PORT_BUSY -> Status(Status.Key.PORT_BUSY, listOf(port.toString()))
        !running && error == ErrorKind.START_REFUSED -> Status(Status.Key.START_REFUSED)
        !running -> Status(if (on) Status.Key.STARTING else Status.Key.OFF)
        pairing -> Status(Status.Key.PAIRING)
        computers.isNotEmpty() -> Status(Status.Key.CONNECTED, names(computers))
        paired.isNotEmpty() -> Status(Status.Key.WAITING, names(paired))
        else -> Status(Status.Key.NOTHING_PAIRED)
    }

    /**
     * Whether the main button says Turn off. Also for a bridge that is on and not running:
     * otherwise the user could not turn it off, and a boot would start it again.
     */
    fun offersTurnOff(on: Boolean, running: Boolean): Boolean = on || running

    /** Computers reach the phone over the network only while it has one. */
    fun warnsNoWifi(running: Boolean, lan: Boolean, hasNetwork: Boolean): Boolean = running && lan && !hasNetwork

    /**
     * The title of the running bridge's notification. [mirrorHost] and [shownOn] are set
     * while a computer's screen is shown.
     */
    fun title(
        pin: String?,
        mirrorHost: String?,
        shownOn: String?,
        computers: List<String>,
        paired: List<String>,
    ): Status = when {
        pin != null -> Status(Status.Key.PIN, listOf(pin))
        mirrorHost != null && shownOn != null -> Status(Status.Key.MIRRORING, listOf(mirrorHost, shownOn))
        computers.isNotEmpty() -> Status(Status.Key.CONNECTED, names(computers))
        paired.isNotEmpty() -> Status(Status.Key.WAITING, names(paired))
        else -> Status(Status.Key.NOTHING_PAIRED)
    }
}
