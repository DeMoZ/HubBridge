# Design: easy-connect

## Context

See proposal.md (Why). The current state that matters:

- **Phone.** `BridgeService` (foreground service of type `connectedDevice`, `START_STICKY`) is started only from
  `MainActivity`'s buttons "Start: Wi-Fi/LAN + ADB", "Start: ADB only (localhost)" and "Pair a new computer"
  (`MainActivity.kt:55-57`). The manifest has no receiver and no `RECEIVE_BOOT_COMPLETED`, and the service is
  `exported="false"` (`AndroidManifest.xml`). The mode is held only in memory (`BridgeService.lanMode`). A
  sticky restart arrives with a null intent and falls back to LAN mode (`onStartCommand`, line 113). NSD is
  registered once, in `startAgent` (`BridgeService.kt:162-167`). The screen and the notification are English
  only. `strings.xml` has only `app_name`.
- **Window.** `App::auto_connect` runs once, 2.5 s after start, with `Settings.last_target`
  (`app.rs:810-825`). `run_connection` retries forever with backoff 1→10 s, but returns for good on
  `needs_pairing()` (`app.rs:1659-1691`, `635-645`). `last_target` keeps the `Target` as given, so a
  `Target::Adb(<transport serial>)` survives a reboot that changes or removes that serial (`app.rs:1700-1705`).
  `Target::Agent` resolves to the mDNS addresses plus `PairedAgent.last_addr` (`app.rs:1554-1577`).
  `Client::open` saves loopback addresses as `last_addr` on purpose (`client.rs:229-231`). Errors reach the page
  as raw `format!("{e:#}")` under "Reconnecting to …" (`index.html:796-799`). The idle panel always shows the
  first-time steps "Install / Start → Pair a new computer / Pair" (`index.html:807-808`).
- **adb.** The window polls `adb devices -l` every 2 s. Transports are merged by `ro.serialno`, and saved
  `ip:5555` addresses get `adb connect` every ~6 s; a "refused" marks the address as "phone restarted"
  (`app.rs:827-939`). `install` runs `adb install -r -g`, adds the app to the `deviceidle` whitelist, allows
  `RUN_ANY_IN_BACKGROUND` and opens `MainActivity`, but does not start the bridge (`install.rs:219-265`). The adb
  server is started implicitly by the first adb command of whoever runs first. Nothing in the window starts it
  on purpose.
- **Protocol** (`docs/PROTOCOL.md`). For a wrong key the agent closes the connection after the hellos, and the
  host reports that as `LinkError::AuthFailed` (`link/src/lib.rs:455-466`). The host cannot tell a wrong key
  from any other close at that point.

Facts measured on 2026-11-30 (phone SM-G970F, Android 12, uptime ~10 h):

- `adb devices -l` lists three transports of one phone: `192.168.1.108:42675` (wireless debugging),
  `192.168.1.108:5555` (tcpip) and `adb-R28M303RHET-LfTN6A._adb-tls-connect._tcp.`.
- On the phone: `service.adb.tcp.port=5555`, `persist.adb.tcp.port` is empty, `adb_wifi_enabled=1`.
- The bridge runs: it was started from the app UI 3 h 45 min earlier, `RUN_ANY_IN_BACKGROUND: allow`.
- `adb forward --list` holds only UniversalKM's `localabstract:ukm_display` forward.
- The open window is `/Applications/HubBridge.app` 0.1.0; the new build is `dist/HubBridge.app` 0.2.0. Both
  Info.plists carry `NSLocalNetworkUsageDescription` and `NSBonjourServices = _hubbridge._tcp`.

## Root causes

Each cause is marked **confirmed** (by code or measurement) or **hypothesis**, with its check in tasks.md
group 1.

| # | Complaint | Cause | Status |
|---|---|---|---|
| R1 | After the phone is turned off and on, nothing connects and nobody knows what to press | The phone app never starts by itself: no boot receiver, no start after an update, and the mode isn't saved. Until someone opens the app and presses Start, nothing listens on 47800 and nothing is on mDNS. The window keeps retrying with no hint that the phone side is off. | **confirmed** (manifest, `MainActivity.kt:55-57`; after the reinstall the service wasn't running, as the user saw) |
| R2 | After installing or updating the app, it isn't running | `adb install -r` kills the process, and a sticky service is not restarted after a package replace. `install::finish` opens the screen but doesn't start the bridge, and the toast says "On the phone: Start, then Pair" even for a paired phone. | **confirmed** (`install.rs:253-256`, `app.rs:1436-1443`) |
| R3 | "Connect does nothing" | Connect restarts the same loop against the same target: the state goes "connecting" for a moment, then "Reconnecting…" again, with a raw English socket error ("Connection refused (os error 61)", "the phone is not on the network (is the HubBridge app started?)", "127.0.0.1:53647 closed the connection: is the HubBridge agent running?"). The window has the facts to explain this (adb sees the phone, the app is installed, mDNS doesn't see it) but never combines them, and it never starts the phone app although it has adb to it. | **confirmed** (`app.rs:951-954`, `1652-1691`, `index.html:796-799`) |
| R4 | Stale address and target | A connection through `adb forward` saves `127.0.0.1:<port>` as the phone's `last_addr`. When mDNS doesn't see the phone, this is the only address tried. While adb still holds that forward, the TCP connect succeeds and adb closes it, which gives the misleading "closed the connection" error; the card also shows that port as the phone's address. A saved `Target::Adb(serial)` points at a transport that a reboot removes (5555) or renames (the wireless debugging port changes). | **confirmed** (`client.rs:229-231`, `lib.rs:78-83`, `app.rs:1700-1705`; the CLI tried `127.0.0.1:53647` on 2026-11-30) |
| R5 | "Pairing has to be started from the phone every time" (part 1) | Any close after the hellos during a resume becomes `AuthFailed`, which means `needs_pair`, and the loop ends for good. A bridge restart, the app being updated, or a Wi-Fi blink at that moment then asks the user to pair although the key is fine. | **confirmed in code**; whether it happened in the user's session is a **hypothesis** (task 1.3 reproduces it in a test) |
| R6 | Same (part 2) | Both apps steer a paired user to pairing. The idle panel always shows the three setup steps, ending with "Pair a new computer". The toast after an install says "Start, then Pair". The phone screen's buttons are two technical Start modes and "Pair a new computer", with no sentence like "paired with MacBook Pro, it connects by itself". Nothing is translated. | **confirmed** (`index.html:521-524`, `807-808`; `MainActivity.kt`) |
| R7 | The card said "offline" while connected | The 0.1.0 window computed the card from mDNS only. This was fixed after 0.1.0 (commit `cf44e0f`), but the user still runs 0.1.0. | **confirmed** (git); fixed by shipping 0.2.x |
| R8 | Wi-Fi works from the CLI but not from the app | macOS Local Network access of the ad-hoc signed app is off, or was lost after an update (no stable signing identity). LAN connects then fail with "No route to host" (os error 65) and mDNS sees nothing, while loopback (adb forward) still works. The CLI is covered by the terminal's permission. | **hypothesis** (task 1.1) |
| R9 | ADB over Wi-Fi is gone after a reboot, so the Mac cannot reach the phone at all | `adb tcpip 5555` doesn't survive a reboot (`persist.adb.tcp.port` is empty). Android may also turn wireless debugging off at boot, and its port changes. With the phone on the hub there is no cable, so the Mac's adb fallback disappears exactly when the bridge needs starting. | tcpip part **confirmed** (measured property; UniversalKM `AndroidHIDTransport.swift:42-44`); wireless debugging at boot is a **hypothesis** (task 1.2) |
| R10 | adb over Wi-Fi stops working after the window quits | An adb server started implicitly by HubBridge.app counts as part of the app for macOS Local Network checks. It loses the network when the app quits ("No route to host"). | **hypothesis** for HubBridge; measured by UniversalKM on this Mac and macOS (its change `fix-adb-server-local-network`); already in LIMITATIONS §5 (task 1.4) |
| R11 | The phone isn't on mDNS after a boot even though the bridge runs | NSD is registered once. If the bridge starts before Wi-Fi is up (exactly the boot case), Android 12's registration may never be announced on the Wi-Fi network. | **hypothesis** (task 1.2 baseline, task 6.2 after the fix) |

**Seen in the macOS system log during implementation (2026-11-30, read-only; tasks 1.1 and 1.4 are still
open, since their steps were not run):**

- **R8.** The kernel dropped the open 0.1.0 window's connections to port 47800 with `reason: NECP`, error 65,
  with `LocalNetwork: found bundle id com.demoz.hubbridge`: 27 times in the first 4 minutes after it started
  (2026-11-29 22:16), and about 6 a minute in the other samples up to 04:06. So macOS was denying that window
  the local network all along. Whether the setting shows it as off, and what `dist/HubBridge.app` gets, is
  still to be checked (1.1).
- **R10.** The shared adb server (pid 71516, started 2026-11-29 22:40) has that window as its *responsible
  process* (`responsibility_get_pid_responsible_for_pid`). It still reached the phone until
  `scripts/build-macos.sh` re-created `dist/HubBridge.app` (same bundle id, new ad-hoc signature) at 03:57:26.
  At 03:57:33 `nehelper` re-registered the changed bundle and rebuilt the Local Network rules for
  `com.demoz.hubbridge`; from that second macOS dropped the server's packets too (`adb:71516`, NECP), and at
  03:57:40 all its network transports ended ("No route to host" afterwards, while a shell reached the phone).
  So an adb server started implicitly by HubBridge.app shares the app's Local Network decision (confirmed),
  and building a new copy of the app on this Mac can take it away while everything is still running.

## What UniversalKM does, and what carries over

UniversalKM (`/Users/roman/Git/UniversalKM`, v0.1.20) needs no phone app for keyboard and mouse. Over USB it is
an AOA2 HID device. Over Wi-Fi it runs `adb shell hid -`, so the always-on part is the phone's own `adbd`, and
it makes no LAN connections of its own (everything goes through `adb forward` to 127.0.0.1). Its optional Motion
Camera app is the only part with a phone-side lifecycle.

| UniversalKM mechanism (file) | Here |
|---|---|
| `BootReceiver.java` for `BOOT_COMPLETED` + `MY_PACKAGE_REPLACED`: does nothing unless the saved setting is on; posts a "tap to turn it back on" notification first, which the service removes once it runs | **Taken** (D2), but the service is started straight from the receiver: a `connectedDevice` service may start from these broadcasts, while UKM's camera type may not, hence its activity trampoline |
| `MotionService`: `START_STICKY`; "Off from any side is off for good" | **Taken** (D1, D3) |
| `ControlActivity` guarded by `android:permission="android.permission.DUMP"`, opened with `adb shell am start -n … --ez on true`; state read from a DUMP-guarded provider via `content query` (`MotionCamera.swift:43-54`) | **Taken** (D4) |
| Re-applies `deviceidle whitelist` and `RUN_ANY_IN_BACKGROUND` before every switch-on, "the user may have taken them away" (`MotionCameras.swift:218-219`) | **Taken** (D8) |
| Identity by `ro.serialno` across USB / `ip:5555` / mDNS transports; a stable pick of the transport | Already here (`poll_adb`, `action_serial`); extended to link a paired phone to its adb identity (D5) |
| Fixed 5 s retry, never gives up for remembered devices; the user's choice is kept apart from the connection state (`AndroidWiFiChoice.swift:3-5`) | Already here (backoff ≤ 10 s); the "intent vs. state" split is applied to the phone's on/off (D1) |
| Fixed notes for the state, chosen by a pure function: restoring / connected / needs cable / unreachable, "the app keeps trying" (`AndroidWiFiNote.make`; en + ru `Localizable.strings`) | **Taken** as the window's cause sentence (D6) and the phone status sentence (D11) |
| `statusGrace` 5 s and `problemDelay` 3 s against adbd-restart blips | **Taken** (D6: 3 s before a cause is shown; stage 3: transport chips) |
| Cable recovery after a reboot: 10 s settle, at most once per 60 s, `getprop service.adb.tcp.port` first so a running adbd is not restarted (`AndroidWiFiRecovery`, `restoreWiFiOverCable`) | **Taken**, stage 3 (D13) |
| `DisclaimedSpawn.swift`: `posix_spawn` + `responsibility_spawnattrs_setdisclaim` (looked up with `dlsym`) for `adb start-server` only | **Taken**, stage 3 (D12), in Rust with `libc` |
| Own heartbeat over `adb shell cat` (1 s / 2.5 s) | Not needed: the HubBridge session already pings every second and ends after 5 s without an answer |
| No `NSLocalNetworkUsageDescription`, no LAN traffic from the app | **Not transferable**: HubBridge's main path is its own TCP + mDNS on the LAN. The app keeps the key and detects a denial instead (D6) |
| AOA2 HID, `/system/bin/hid`, `app_process` helpers pushed to `/data/local/tmp` | **Not transferable**: the bridge needs USB host access, the usbfs fd and `MediaCodec` in a real app process with the user's USB permissions |
| `adb track-devices` instead of polling | Not now: the 2 s poll works; it can replace polling later without a spec change |

## Target user flow

One-time setup (unchanged steps, fewer of them):

1. The phone is on USB with debugging on. The user presses **Install app** in the window. The app is installed,
   allowed in the background, and its bridge runs.
2. On the phone, the user presses **Pair a new computer** (the screen says it is needed once per computer). In
   the window, **Pair** goes next to the phone; the user types the PIN.
3. Optional: **ADB over Wi-Fi** in the window, so the Mac can also start the phone app without a cable.

Every day after that:

1. With the window running, the user turns the phone on and unlocks it once. The bridge starts by itself after
   the unlock and announces itself on Wi-Fi.
2. The window, which never stopped trying, sees the announcement and connects within a few seconds. Both sides
   say "Connected" (phone notification: "Connected to MacBook Pro").
3. When it can't connect, the window says why in one sentence and offers one button. The phone screen says
   whether HubBridge is on and whom it waits for:
   - "Can't reach PhoneXXX. Turn the phone on, unlock it, and keep it on the same Wi-Fi as this Mac. HubBridge
     keeps trying." [Try now]
   - "HubBridge isn't running on the phone." [Start on phone]. When the window can reach the phone over adb,
     it has already tried this once by itself.
   - "HubBridge is turned off on the phone." [Start on phone]
   - "macOS is blocking HubBridge from the local network." [Open Local Network settings]
   - "The phone doesn't know this Mac any more (the app was reinstalled or this Mac was removed on the phone).
     On the phone press Pair a new computer, then Pair here." [Pair]
   - "The phone app is too old for this HubBridge." [Install app]

## Goals / Non-Goals

**Goals:**
- After the one-time setup, turning the phone on (with the window running) connects with no clicks.
- When that fails, both sides say what is wrong in plain words, in English and Russian, with one action.
- No weaker security: pairing stays PIN + SPAKE2, sessions stay Noise, and the adb entry point is
  shell-only.
- The smallest changes that remove the pain, in three stages.

**Non-Goals:**
- Starting the bridge before the first unlock. That would need the keys in device-protected storage, which is
  weaker; the phone is unlocked once after a boot anyway.
- Surviving a reboot without a cable or wireless debugging on the adb path. This is an Android limit (as in
  UniversalKM); the bridge's own autostart makes the adb path a fallback only.
- Launching the window at login, a tray icon, `adb track-devices`, session resumption of open devices (ROADMAP).
- Any wire protocol change.

## Decisions

### D1. The saved on/off choice and mode live on the phone, apart from the state

`SharedPreferences("bridge")` holds `on: Boolean` (default false) and `lan: Boolean` (default true). The rules
for each trigger are a pure Kotlin object `StartRules`, with no Android types, tested on the JVM like
`MirrorRules`:

| Trigger | Start? | Saved after |
|---|---|---|
| boot, package replaced, sticky restart (null intent), app screen opened while not running | only if `on` | unchanged |
| phone button Turn on (mode m) | yes, mode m | on, m |
| phone button Turn off / notification Stop | stop | off |
| adb automatic start | only if `on` | unchanged |
| adb start (not automatic), optional mode m | yes | on (m if given) |
| adb stop | stop | off |
| notification "tap to turn on" | yes | on |
| Pair a new computer while off | yes, saved mode | on |

The current "Start" buttons stop starting the agent directly. They save the choice, then start, so a Start
pressed in the old way also sets "on". *Alternative:* keep the state only in the service, as now. Rejected,
because a reboot or an update has nothing to restart from.

### D2. Boot and update: an exported receiver starts the service straight away

`BootReceiver` handles `BOOT_COMPLETED` and `MY_PACKAGE_REPLACED`. Both are protected broadcasts that only the
system can send, so `exported="true"` lets no other app in. It needs `RECEIVE_BOOT_COMPLETED`.

When `StartRules` says start, it does two things:

1. It posts the "HubBridge is off: tap to turn it on" notification on its own channel (importance low,
   alert once: it is posted at every boot and update, and again after every failed start). It does nothing
   when the bridge runs already, and every start that ends with the bridge running removes the notification.
2. It calls `startForegroundService`.

Android 12+ lets an app start a foreground service from these broadcasts, and `connectedDevice` is not one of
the types Android 15 forbids from `BOOT_COMPLETED`. The service cancels that notification once `startAgent`
succeeds. If the start throws (`ForegroundServiceStartNotAllowedException`, `SecurityException`), the
notification stays: this is UniversalKM's order, so a refused start is never silent.

`LOCKED_BOOT_COMPLETED` is not used: `agent-state.json` is in credential-encrypted storage.

*Alternative:* UniversalKM's invisible-activity trampoline. Not needed for this service type, and it would need
`SYSTEM_ALERT_WINDOW`. If task 6.1 shows the direct start refused on the SM-G970F, the trampoline is the
fallback (D4's activity already exists).

### D3. Sticky restarts use the saved mode

With a null intent, `onStartCommand` reads the saved choice: when it is on, it starts in the saved mode;
otherwise it calls `stopSelf()` and returns `START_NOT_STICKY`. Stop saves "off" and returns `START_NOT_STICKY`,
as UniversalKM's `MotionService` does.

### D4. adb control: a DUMP-guarded activity and a DUMP-guarded status provider

- `ControlActivity` is exported, uses `Theme.NoDisplay`, finishes in `onCreate`, and has
  `android:permission="android.permission.DUMP"`. Only the shell user (adb) and the system hold DUMP. A
  third-party app cannot get it (it is signature|privileged|development and has to be granted over adb), and the
  app's own uid may always open its own components.
  - Extras: `on` (bool), `lan` (bool, optional), `auto` (bool, default false).
  - It applies `StartRules` and starts or stops the service. A visible activity may start a foreground service.
  - It never opens a pairing window.
  - Command: `adb shell am start -n com.demoz.hubbridge/.ControlActivity --ez on true --ez auto true`.
- `StatusProvider` is exported with `readPermission="android.permission.DUMP"` and no write permission. It
  returns one row: `on`, `lan`, `running`, `port`, `error` (the last start error, empty if none).
  - `adb shell content query --uri content://com.demoz.hubbridge.status/state` prints
    `Row: 0 on=true, lan=true, running=true, port=47800, error=`.
- **Older phone apps** have no provider. The host then falls back to
  `dumpsys activity services com.demoz.hubbridge/.BridgeService` (running yes/no, choice unknown). A missing
  `ControlActivity` ("does not exist" in `am`'s output) falls back to opening `MainActivity`, as today. This is
  feature detection, so no version gate is needed.
- A status query that fails (not: finds no provider) may hide an "off". `dumpsys` then only counts when it says
  running; otherwise the state is `Unknown`.
- *Alternative:* `am start-foreground-service` on the service. It fails, because the service is not exported. An
  unguarded exported entry would let any app switch the bridge on. A broadcast receiver may not start a
  foreground service from the background on Android 12+.

### D5. The window's target is the phone; paths are tried in a fixed order

- After a successful connection, `last_target` is always saved as `Target::Agent(agent_id)`. An old
  `Target::Adb(serial)` in the settings becomes that after its first success.
- `Settings.agent_phones: BTreeMap<agent_id, ro.serialno>` is learned in two ways:
  1. when a connection through `Target::Adb(serial)` succeeds, from the `facts` of that serial;
  2. by a pure `phone_for_agent(last_wifi_ip, phones)` when a ready network transport `ip:port` has the IP of the
     agent's last Wi-Fi address.
- Each attempt for `Target::Agent(id)` builds its address list with a pure
  `connect_plan(mdns, last_addr, adb_serial) -> Vec<Path>`:
  1. mDNS addresses, IPv4 first;
  2. `last_addr`, only when it is not loopback;
  3. last, a fresh `adb forward` through the `action_serial` of the linked phone when adb lists it as ready.

  The forward comes last because a forward accepts the TCP connection even when nothing listens behind it, and
  `Client::tcp` stops at the first accepted connection.
- `Client::open` no longer saves a loopback `last_addr`. `hubbridge_host::resolve` and the window ignore a
  loopback `last_addr` from older key stores. `hubbridge agents` prints "-" for it. The key store file format is
  unchanged.
- **Wrong phone at an address.** When the answering agent id is not the target's, on the network:
  - a paired but different phone is closed at once;
  - an unknown or "not paired" id is reported as "another phone answers at <addr>"; while mDNS does not see the
    target, `pair` is offered for that address (a reinstalled app has a new id).

  Both count as failed attempts, never as `needs_pair`. This matters when DHCP gives the old address to someone
  else. After either, the same attempt still tries the linked phone's forward.
- **Another id through the linked forward.** An id this computer holds no key for, answering "not paired" or
  unknown there, is the target with a reinstalled app: `needs_pair`. A phone this computer is paired with shows
  that the link is wrong: it is dropped. Pairing through the forward moves the link to the new id.
- `link_by_address` guesses only from current addresses, never from a saved one: those mDNS gives now, and
  that of a live Wi-Fi session (for networks that block mDNS).
- A saved `Target::Adb` whose transport is not ready at start-up becomes the linked phone, or the only paired one.
  With several paired phones and no link the window does not connect by itself: the idle panel lists them.
- Pairing leaves the connection loop running until it succeeds. When it fails, a running loop keeps its target
  and state; without one, the window shows `needs_pair` for the address that was paired.
- *Alternative:* keep `Target::Adb` as the saved target, and re-find the serial by `ro.serialno`. That still
  needs adb to be up and ignores Wi-Fi when adb is down. The phone is what the user picked.

### D6. The cause sentence is a pure function of facts the window already has

`ConnView` gains two fields:

- `advice: Option<Advice { key, action, args }>`
- `detail: Option<String>`, the raw error, shown under a "Details" disclosure.

`advise(&Facts) -> Option<Advice>` is pure. Its input `Facts` holds:

- the connection state;
- how long the target has been not connected;
- whether mDNS sees the target;
- the linked phone's adb facts: ready, app installed, `BridgeState` from D4 (`Running`, `Off`, `Stopped(error)`,
  `Unknown`), and when the window last auto-started it;
- the last attempt's `ConnectErrorKind`: `Refused`, `TimedOut`, `NoRoute(lan_addr)`, `ForwardEmpty` (closed
  before the hello), `ClosedAfterHello`, `NotPaired`, `UnknownAgent`, `OtherPhone`, `Version`, `NotFound`,
  `Other`;
- `macos`.

The first rule that matches wins:

1. `needs_pair` → `pairing_lost` [Pair].
2. `Version` → `app_too_old` / `app_too_new` [Install app if adb has the phone].
3. macOS and `NoRoute` to an address in the subnet of an interface that is up → `local_network`
   [Open Local Network settings].
4. adb has the phone and the app is not installed → `not_installed` [Install app].
5. adb has the phone and the bridge is `Off` → `bridge_off` [Start on phone].
6. adb has the phone and the bridge is `Stopped(error)` or not answering → `bridge_not_running`
   [Start on phone], with the error as an argument.
7. mDNS sees the phone but attempts fail → `phone_answers_fails` [Try now].
8. Otherwise → `phone_not_seen` [Try now].

No advice is shown before the problem has lasted 3 s (the `problemDelay` from UniversalKM).

`ConnectErrorKind` comes from a small typed error in `client.rs`. `tcp()` keeps each address with its
`io::Error` (`HostUnreachable` / raw 65 on macOS give `NoRoute`; 51, which an offline Mac gets, does not). The handshake keeps the `LinkError`.

An unpaired phone at the target's old address gives `other_phone`; with `pair` offered it is
`other_phone_pair`, whose sentence says that this is for a reinstalled app.

`advise` builds no texts: the page has them, in en and ru. The top bar keeps its states (desktop-window-design).

### D7. Starting the bridge over adb, automatically and on request

`hubbridge_host::adb` gains these helpers:

- `bridge_state(serial)`: the provider, else `dumpsys`.
- `start_bridge(serial, auto, lan: Option<bool>)`: re-applies the background permissions, then
  `am start ControlActivity`.
- `allow_background(serial)`: moved out of `install::finish`; it runs `deviceidle whitelist +pkg` and
  `appops RUN_ANY_IN_BACKGROUND allow`.

All of them run with timeouts (5–10 s).

`poll_adb` drives the automatic start. When the target phone is linked, adb lists it as ready, the app is
installed, the target has been not connected for at least 5 s, and `bridge_state` is not `Running`, the window
sends an automatic start. A bridge seen `Off` gets one, which the phone ignores, and no more until it is seen in
another state (`Unknown` is none) or the connection state starts over. It does this at most once per 60 s per phone, records `auto_started_ms` for the card
note, and wakes the connection loop (D10).

`bridge_state` is read only in that situation (not connected and adb ready), at most every 6 s, so a connected
window sends no extra adb commands.

`Request::PhoneStart { key }` is the "Start on phone" button: a non-automatic start on the phone's
`action_serial`.

### D8. Install ends with the bridge running

`install::finish` runs `allow_background`, then `start_bridge(serial, auto = false, None)` when `launch` is set
(the window and `install-apk` set it). It falls back to opening `MainActivity` (D4) for an old APK.

The toast after an install depends on whether the window holds a key for an agent linked to that phone:

- linked: "HubBridge 0.2.x installed and running. It connects by itself."
- not linked: "… On the phone press Pair a new computer, then Pair here."

An install can't learn the agent id without a session, so "linked" means "linked through `agent_phones`".

### D9. "Needs pairing" only on explicit answers or three closes in a row

- `NotPaired` and `UnknownAgent` (when the id is the target's, see D5) stop the loop, as today.
- `AuthFailed` (a close after the hellos) increments a counter in `run_connection`. The state becomes
  `needs_pair` only at 3 in a row. Any other outcome resets the counter.
- At a 1→2→4→8 s backoff, 3 attempts take about 7 s. A real key mismatch costs 7 s more than now, and a blink no
  longer costs a pairing.
- *Alternative:* a new `Rejected { code: BadKey }` from the agent. That changes the handshake, so it would need
  a `PROTO_VERSION` bump, and old phones wouldn't send it. Rejected.

### D10. Waking the loop

`App.wake: tokio::sync::Notify`. `run_connection` waits on `select!(sleep(backoff), wake.notified())`. Three
things notify it:

- the mDNS browser callback, when the target agent is in the new list;
- `poll_adb`, when the linked phone gets a ready transport or an automatic start was sent;
- `Request::Connect` for the current target. This resets the backoff and the AuthFailed counter instead of
  aborting the task, so a press never cuts an attempt that is about to succeed. It also triggers a
  non-automatic `start_bridge` when adb has the phone and the bridge isn't `Running`, per the spec's "Try now".

Added in implementation (task 5.4): mdns-sd sends no event for an announcement identical to a record it still
caches (PTR TTL 4500 s), so a phone that vanished without a goodbye and came back at the same address would not
wake the loop, and would count as "seen" all along (`phone_answers_fails` instead of `phone_not_seen`). After
an attempt that got no answer from the phone (`Refused`, `TimedOut`, `NoRoute`, `ForwardEmpty`, `Other`) the
window calls `Browser::verify` (`ServiceDaemon::verify`, RFC 6762 §10.4, 3 s): a record nobody answers for is
dropped, and its return is a change again. The last Wi-Fi address is still tried either way.

### D11. Phone screen and notification (stage 2)

`MainActivity` keeps its code-built layout:

- one status sentence;
- one main button, Turn on / Turn off;
- "Connection: Wi-Fi/LAN + ADB" as a secondary toggle row (radio buttons for the two modes);
- "Pair a new computer" with the line "Needed once for each computer";
- the battery line from the spec, opening `ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS` (permission
  `REQUEST_IGNORE_BATTERY_OPTIMIZATIONS`, normal);
- "Wi-Fi is off: computers can reach the phone only over ADB" when there is no Wi-Fi network;
- the paired-computer list, with Forget kept.

The sentence is chosen by a pure `PhoneStatus.of(on, running, lan, sessions, paired, pairing, error)` → enum +
args (JVM test). The texts live in `res/values/strings.xml` and `res/values-ru/strings.xml`. The notification
uses the same strings: "Connected to MacBook Pro", "Waiting for MacBook Pro", "Pairing PIN: 123456".

### D12. adb server started disclaimed on macOS (stage 3)

`adb::ensure_server()` runs before every adb command. Nothing is cached: a server stopped a moment ago must not
be started again by the command itself.

1. It probes `127.0.0.1:<ANDROID_ADB_SERVER_PORT or 5037>` with a 300 ms TCP connect.
2. If the probe fails, on macOS it runs `adb start-server` through `posix_spawn`, with
   `POSIX_SPAWN_CLOEXEC_DEFAULT`, every signal back to its default, an empty signal mask and
   `responsibility_spawnattrs_setdisclaim(attr, 1)` looked up by `dlsym(RTLD_DEFAULT, …)`. It falls back to a
   plain spawn when the call is missing, sends stdio to `/dev/null`, and waits up to 10 s.
3. On Windows it does nothing: the existing implicit start stays.

It never kills a server. This is UniversalKM's `ensureServer` + `DisclaimedSpawn.swift`. macOS then asks once
about `adb`'s own Local Network access.

### D13. Cable recovery of ADB over Wi-Fi (stage 3)

A pure `should_restore(now, saved_wifi, usb_ready_since, has_network_transport, last_check)` mirrors
UniversalKM's `AndroidWiFiRecovery`: a 10 s settle, a 60 s interval, and nothing while a restore is running.

1. Read `getprop service.adb.tcp.port` and `wlan0` over USB.
2. If the port is 5555, run only `adb connect <ip>:5555`. Otherwise run `enable_wifi`.
3. If the IP changed, the saved address is updated.

The card shows "Switching ADB over Wi-Fi back on through the cable…" while this runs. The current "plug the
cable once" note stays for the time without a cable.

### D14. Stages and release

- **Stage 1** gives the biggest relief: D1–D10 plus the page work for D6. Without stage 2 the phone screen
  still works, because its old Start buttons now save "on".
- **Stage 2:** D11.
- **Stage 3:** D12, D13, and holding the adb transport chips' warning state for 3 s.

The branch is stacked on `feat/mac-screen-to-monitor`, so it ships in the next release (0.2.x) together with
mirroring. The user must move off the 0.1.0 window for R7 anyway.

## Risks / Trade-offs

- [Samsung or another OEM battery manager stops the service or blocks the boot start] → The resume notification
  (D2) and the battery line (D11) cover it, and the install grants `deviceidle` / `RUN_ANY_IN_BACKGROUND`.
  LIMITATIONS gets the Samsung "Battery → Unrestricted" note. Task 6.1 checks the real phone.
- [The DUMP-guarded activity doesn't open from `am start` on some OEM] → Task 6.1 checks it on the SM-G970F
  first. The fallback is opening `MainActivity` (the user taps once), and the window tells the user so.
- [An automatic start fights a user who turned the bridge off] → Automatic requests never turn it on (D1), and
  there is at most one per minute.
- [A real key mismatch now takes ~7 s longer to show] → Accepted (D9).
- [Dropping the loopback `last_addr` breaks someone's name-based resolve of the simulator on 127.0.0.1] → The
  simulator is announced by mDNS and can always be reached by address. Noted in the CLI help.
- [A spurious Local Network advice for another kind of unreachable host] → Shown only for "no route" to an
  address on the Mac's local network, and the raw error stays under Details.
- [Exported receiver and provider] → The receiver listens only to protected system broadcasts. The provider is
  read-only, DUMP-guarded and holds no secrets: no key, PIN or host id.

## Migration Plan

- Phone: a phone updated from 0.2.0 has no saved choice, so it reads as "off". The window's install sends a
  non-automatic start, which saves "on". A user who updates by hand presses Turn on (or the old Start) once.
  Nothing else changes: same package, same signing key, same `agent-state.json`, and no re-pairing.
- Window: old `Target::Adb` / loopback `last_addr` values are ignored or rewritten on the first success. The
  settings file gains `agent_phones` (serde default).
- Rollback: an older window works with the new phone app, because the wire format is unchanged. An older phone
  app works with the new window through the fallbacks of D4.

## Open Questions

- Does Android 12 on the SM-G970F turn wireless debugging off at boot (R9)? This changes only the LIMITATIONS
  wording and the advice text's mention of wireless debugging (task 1.2).
- Does the ad-hoc signed 0.2.x app keep its Local Network permission across an in-app update (R8)? This only
  changes LIMITATIONS (task 1.1, and task 6.5 after the update).
