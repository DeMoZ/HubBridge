# Spec Delta

## Purpose

Defines when the HubBridge bridge on the Android phone runs, how it comes back by itself after a reboot, an
app update or a kill, how a computer can start it over adb, and what the phone tells the user about it.

## ADDED Requirements

### Requirement: The phone remembers the user's on/off choice and mode
The phone app SHALL save whether the user turned the bridge on and which mode they picked (Wi-Fi/LAN + ADB, or ADB only). Only an explicit user action changes the choice: the on/off button on the phone screen, Stop in the notification, or a Start request from a computer. A lost connection, a crash, a kill by Android or a reboot SHALL NOT change it.

#### Scenario: Turned on once
- **WHEN** the user presses Turn on with the mode "Wi-Fi/LAN + ADB" and later the phone reboots
- **THEN** the saved choice is still "on" with that mode

#### Scenario: Turned off from the notification
- **WHEN** the user presses Stop in the bridge notification
- **THEN** the bridge stops and the saved choice becomes "off"

#### Scenario: First start of a new install
- **WHEN** the app was just installed and nobody has turned it on yet
- **THEN** the saved choice is "off" and the mode is "Wi-Fi/LAN + ADB"

### Requirement: The bridge starts after the phone boots
When the saved choice is "on", the bridge SHALL start on its own after the phone has booted and been unlocked once, in the saved mode, with no user action. When the choice is "off" nothing SHALL start.

#### Scenario: Phone turned off and on
- **WHEN** the bridge was on, the phone is turned off, turned on and unlocked
- **THEN** within 30 seconds of the unlock the bridge listens on its port, announces itself on the network (in Wi-Fi/LAN mode) and shows its notification

#### Scenario: Turned off before the reboot
- **WHEN** the user turned the bridge off and the phone reboots
- **THEN** the bridge does not start and no notification is shown

### Requirement: The bridge comes back after an app update
When the saved choice is "on" and the app is replaced by a newer version (from a computer over adb or otherwise), the bridge SHALL start again in the saved mode without the user opening the app.

#### Scenario: Update from the Mac window
- **WHEN** the bridge is running and the window installs a new version of the phone app
- **THEN** within 10 seconds after the install the new version's bridge is running with the saved mode, and a paired window reconnects without pairing

### Requirement: The bridge comes back after Android stops it
When Android ends the app's process while the saved choice is "on", the bridge SHALL be restarted by the system's sticky-service restart in the saved mode.

#### Scenario: Process killed
- **WHEN** the bridge runs and its process is killed (low memory, or `am kill`)
- **THEN** the bridge runs again in the saved mode once Android restarts the service, without a user action

### Requirement: A start that Android refuses leaves a way back
If the bridge cannot start on its own (Android refuses to start the service, or the agent cannot open its port), the phone SHALL show a notification saying HubBridge is off, with the reason. Tapping it starts the bridge. The notification SHALL disappear once the bridge runs.

#### Scenario: Start refused at boot
- **WHEN** the bridge was on and Android refuses to start the service after a reboot
- **THEN** a notification "HubBridge is off: tap to turn it on" is shown, and tapping it starts the bridge and removes the notification

#### Scenario: Port taken
- **WHEN** the agent cannot listen on port 47800
- **THEN** the phone screen and a notification say that the port is busy, with the port number

### Requirement: A computer can start the bridge over adb
The app SHALL offer one entry point that starts the bridge when opened over adb. Only adb (the shell user) and the app itself may open it. It SHALL take "on", an optional mode and an "automatic" flag. An automatic request SHALL do nothing when the saved choice is "off". A non-automatic request SHALL turn the bridge on and save "on". The entry point SHALL NOT open a pairing window or show any UI beyond what Android needs for a moment.

#### Scenario: Automatic start while the user turned it off
- **WHEN** a computer sends an automatic start over adb while the saved choice is "off"
- **THEN** the bridge stays off and the saved choice stays "off"

#### Scenario: Start pressed on the computer
- **WHEN** a computer sends a non-automatic start over adb while the bridge is off
- **THEN** the bridge starts in the saved mode, the saved choice becomes "on", and no PIN is shown

#### Scenario: Another app tries it
- **WHEN** another app on the phone tries to open the entry point
- **THEN** Android refuses it with a permission error and the bridge state does not change

### Requirement: NSD announcement follows the Wi-Fi network
In Wi-Fi/LAN mode the bridge SHALL be announced on the network whenever the phone has a Wi-Fi network, including when Wi-Fi connects only after the bridge started (for example at boot) or reconnects later.

#### Scenario: Wi-Fi connects after the bridge started
- **WHEN** the bridge starts while Wi-Fi is not connected yet, and Wi-Fi connects later
- **THEN** within 10 seconds of the Wi-Fi connection a computer on that network finds the phone by mDNS

### Requirement: The phone screen says what is going on in plain words
The phone screen SHALL show one status sentence and one main button for the bridge (Turn on / Turn off). The sentence SHALL say whether the bridge is on, which computers are connected, or which paired computers it is waiting for. With no paired computer it SHALL say that one must be paired. "Pair a new computer" SHALL be a secondary action that says it is needed only once per computer. The mode choice SHALL be a secondary setting.

#### Scenario: On and waiting for a paired Mac
- **WHEN** the bridge is on, one computer "MacBook Pro" is paired and none is connected
- **THEN** the screen says the bridge is on and waiting for MacBook Pro, which connects by itself, and the main button is Turn off

#### Scenario: Opened while on and not running
- **WHEN** the saved choice is "on", the bridge is not running (force stop, or Android ended it and did not restart it) and the user opens the app
- **THEN** the bridge starts in the saved mode without another tap, and the main button is Turn off

#### Scenario: Nothing paired yet
- **WHEN** the bridge is on and no computer is paired
- **THEN** the screen says to pair a computer and shows "Pair a new computer" as the next step

#### Scenario: Off
- **WHEN** the saved choice is "off"
- **THEN** the screen says HubBridge is off and computers cannot connect, and the main button is Turn on

### Requirement: The phone warns about Android background limits
When Android may stop the app in the background (the app is not exempt from battery optimization), the phone screen SHALL say so and offer one button that opens Android's request to allow it. The line SHALL disappear once the app is exempt.

#### Scenario: Not exempt
- **WHEN** the app is subject to battery optimization
- **THEN** the screen shows a line that Android may stop HubBridge in the background and a button "Allow in background"

#### Scenario: Exempt
- **WHEN** the app is on the battery optimization allow list (for example after an install from the Mac window)
- **THEN** that line is not shown

### Requirement: The phone app speaks the phone's language
The phone screen, the notifications and the start error texts SHALL be available in English and Russian and follow the phone's language.

#### Scenario: Russian phone
- **WHEN** the phone's language is Russian
- **THEN** the status sentence, the buttons and the notification texts are in Russian
