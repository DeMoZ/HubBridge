# Spec Delta

## Purpose

Defines how the desktop window finds a paired phone again and keeps reconnecting to it over Wi-Fi/LAN or adb.
It covers when the window asks for pairing, how it starts the phone app over adb, and how it explains in plain
words, with one action, why it cannot connect.

## ADDED Requirements

### Requirement: The window reconnects to the phone, not to an address
After a successful connection the window SHALL remember the phone (its agent id) as the target, however it was reached: Wi-Fi/LAN, a typed address or adb. Every attempt SHALL try the phone's mDNS addresses first, then the last Wi-Fi/LAN address that worked, then a fresh adb forward through a ready adb transport of that phone. A loopback address SHALL NOT be saved or used as the phone's address.

#### Scenario: Last connected over ADB, phone rebooted
- **WHEN** the window was last connected through `adb forward` on transport `192.168.1.108:42675`, the phone reboots and comes back on Wi-Fi with the bridge running
- **THEN** the window connects again over Wi-Fi (or through a new forward on whatever transport of that phone adb lists now), without the user pressing anything, and never tries the old forward port

#### Scenario: Old saved forward port
- **WHEN** the key store holds `127.0.0.1:53647` as the phone's last address from an earlier version
- **THEN** neither the window nor the `hubbridge` CLI tries that address, and the phone card does not show it as the phone's address

#### Scenario: New IP address
- **WHEN** the phone gets a new Wi-Fi address after a reboot and announces itself by mDNS
- **THEN** the window connects to the new address

### Requirement: The window knows which adb phone is which paired phone
The window SHALL link a paired phone to its adb identity (`ro.serialno`) when it connected to that phone through adb, or when an adb network transport has the same IP as the phone's Wi-Fi address. The link SHALL be saved with the window settings, outside the key store.

#### Scenario: Learned from an ADB connection
- **WHEN** the window connects to paired phone P through an adb transport whose `ro.serialno` is `R28M303RHET`
- **THEN** later attempts for P use a ready adb transport of `R28M303RHET`, whichever serial adb gives it

### Requirement: An attempt starts at once when the phone appears
While the window is reconnecting, it SHALL start the next attempt within one second when mDNS reports the target phone or when a ready adb transport of the target phone appears, instead of waiting for the backoff.

#### Scenario: Phone announces itself during a 10 s backoff
- **WHEN** the window waits 10 s before the next attempt and the phone's mDNS announcement arrives
- **THEN** the attempt starts within one second and connects

### Requirement: Retries never stop while the phone is only away
The window SHALL keep reconnecting to the target until the user presses Disconnect, picks another target, or the phone rejects this computer as not paired. The wait between attempts SHALL be at most 10 seconds.

#### Scenario: Phone off for an hour
- **WHEN** the phone is off for an hour and then turned on with the bridge starting by itself
- **THEN** the window connects within 15 seconds after the bridge starts, without a click

### Requirement: Pairing is asked for only when it is really lost
The window SHALL stop retrying and show "needs pairing" when the target phone explicitly says this computer is not paired, or when it answers with an agent id this computer has no key for. Which answers count as the target's is set by the next requirement. When a connection is closed by the phone after its hello, the window SHALL show "needs pairing" only after this happened on three attempts in a row; until then it SHALL keep retrying as for any lost connection.

#### Scenario: Phone forgot this computer
- **WHEN** the phone answers "not paired"
- **THEN** the window shows "needs pairing" with a Pair button and stops retrying

#### Scenario: One handshake cut off
- **WHEN** the phone closes one connection right after its hello (the bridge restarted, Wi-Fi blinked) and the next attempt succeeds
- **THEN** the window never showed "needs pairing" and is connected

#### Scenario: Key really refused
- **WHEN** three attempts in a row end with the phone closing after its hello
- **THEN** the window shows "needs pairing"

### Requirement: Only an answer that can be the target's loses the pairing
A "not paired" or unknown-id answer SHALL count as the target's when it carries the target's agent id, or an id with no key here that came through the linked adb phone's forward, or when the target is a typed address or adb transport. On the network, another id is another phone: the window SHALL keep retrying and say so; while mDNS does not see the target and there is no key for that id, it SHALL offer to pair and say this is for a reinstalled app.

#### Scenario: Another phone at the old address
- **WHEN** a phone this computer is not paired with answers on the network at the target's old address while mDNS does not see the target
- **THEN** the window keeps retrying, says that another phone answers there and that if HubBridge was reinstalled on the target it has to be paired again, and offers "Pair"

#### Scenario: Reinstalled app behind the linked phone's forward
- **WHEN** the linked phone's own forward answers with an agent id this computer holds no key for
- **THEN** the window shows "needs pairing"

### Requirement: The window says why it cannot connect, with one action
While not connected to its target, the window SHALL show one plain sentence about the most likely cause and at most one main button for it. The sentence SHALL be one of these: phone not seen (turn it on, unlock it, same Wi-Fi), bridge not running, phone app not installed, macOS blocking Local Network access, pairing lost, phone app too old or too new. The raw error SHALL stay available as secondary detail. The sentence SHALL appear only after the problem has lasted at least 3 seconds.

#### Scenario: Phone off
- **WHEN** the target phone is not seen by mDNS, not listed by adb, and attempts fail
- **THEN** the window says the phone is not reachable and to turn it on, unlock it and keep it on the same Wi-Fi as this computer, says it keeps trying by itself, and offers "Try now"

#### Scenario: Bridge not running, adb available
- **WHEN** adb lists a ready transport of the target phone with the app installed but the bridge does not answer
- **THEN** the window says HubBridge is not running on the phone and offers "Start on phone"

#### Scenario: App not installed
- **WHEN** adb lists the target phone and the app is not installed on it
- **THEN** the window offers "Install app"

#### Scenario: Local Network blocked on macOS
- **WHEN** on macOS connecting to the phone's LAN address fails with "no route to host" while the address is on the Mac's local network
- **THEN** the window says macOS is blocking HubBridge's Local Network access and offers "Open Local Network settings", which opens that page of System Settings

#### Scenario: Pairing lost
- **WHEN** the state is "needs pairing"
- **THEN** the window says the phone no longer knows this computer (app reinstalled, or the computer removed on the phone), tells the user to press "Pair a new computer" on the phone, and offers "Pair"

#### Scenario: Short blip
- **WHEN** the connection drops and comes back within 3 seconds
- **THEN** no cause sentence was shown

### Requirement: Try now really tries everything now
Pressing Connect or "Try now" for the current target SHALL start an attempt at once with the backoff reset. When adb lists a ready transport of the target phone and the bridge does not answer, it SHALL also start the bridge over adb as a non-automatic request.

#### Scenario: Connect pressed while reconnecting
- **WHEN** the window is reconnecting to phone P and the user presses Connect on P's card
- **THEN** an attempt starts within one second, and the card shows that it is trying

### Requirement: The window starts the phone app over adb by itself
When adb lists a ready transport of the target phone with the app installed and the bridge does not answer, the window SHALL send an automatic start over adb, and the phone ignores it if the user turned the bridge off there. It SHALL do so at most once a minute per phone, and SHALL say on the phone card that it did.

#### Scenario: Bridge killed, adb over Wi-Fi up
- **WHEN** the bridge is not running, the user did not turn it off, and adb lists `192.168.1.108:5555` as ready
- **THEN** the window starts the bridge over adb and connects within 15 seconds, without a click

#### Scenario: User turned the bridge off on the phone
- **WHEN** the user turned the bridge off on the phone and adb is available
- **THEN** the automatic start does not turn it on, the window says HubBridge is off on the phone, and it offers "Start on phone"

### Requirement: Installing the phone app leaves the bridge running
"Install app" in the window and `hubbridge install-apk` SHALL end with the bridge running (a non-automatic start over adb), the app allowed to run in the background where adb can grant it, and the next step shown: pair, if this computer is not paired with that phone; otherwise connect by itself.

#### Scenario: Install on a paired phone
- **WHEN** the window updates the app on a phone it is paired with
- **THEN** the bridge runs afterwards and the window reconnects without pairing and without a press on the phone

#### Scenario: First install
- **WHEN** the window installs the app on a phone it has never paired with
- **THEN** the bridge runs afterwards, the toast says to press "Pair a new computer" on the phone and then Pair here, and the phone appears on the network list

### Requirement: The idle window does not push pairing on a paired user
When at least one phone is paired, the idle connection panel SHALL show the paired phones' state and the Connect action instead of the first-time setup steps. The setup steps (install, turn on, pair) SHALL be shown only when no phone is paired.

#### Scenario: Paired user after Disconnect
- **WHEN** one phone is paired and the user pressed Disconnect
- **THEN** the connection panel shows that phone with Connect, not the three setup steps

### Requirement: The adb server keeps its own network access on macOS
On macOS, when the window or the CLI finds no adb server running, it SHALL start it as a process responsible for itself, so that macOS checks adb's own Local Network permission and the server keeps working after HubBridge quits. It SHALL never stop a running adb server.

#### Scenario: Window quits
- **WHEN** the window started the adb server, has ADB over Wi-Fi to the phone, and quits
- **THEN** `adb -s 192.168.1.108:5555 shell true` from Terminal still works

### Requirement: ADB over Wi-Fi comes back over the cable after a reboot
When ADB over Wi-Fi was turned on for a phone, the phone has a ready USB transport but no network transport, and this has lasted 10 seconds, the window SHALL bring ADB over Wi-Fi back. If adbd already listens on 5555 it SHALL only connect; otherwise it SHALL switch adbd to TCP. It SHALL do this at most once a minute per phone, and not at all when the phone has no Wi-Fi address.

#### Scenario: Cable plugged after a reboot
- **WHEN** ADB over Wi-Fi was on, the phone rebooted, and the user plugs the cable in
- **THEN** within about 15 seconds the phone's Wi-Fi transport is back, and the "plug the cable once" note goes away

### Requirement: Connection texts in the window's language
Every new text of the window (causes, buttons, phone card notes, toasts about starting the phone app) SHALL exist in English and Russian.

#### Scenario: Russian window
- **WHEN** the window's language is Russian and the bridge is not running on the phone
- **THEN** the cause sentence and the "Start on phone" button are in Russian
