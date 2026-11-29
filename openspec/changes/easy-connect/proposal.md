# Proposal: easy-connect

## Why

On real hardware the connection looks unstable: after the phone is turned off and on, the user doesn't know
how to get connected again or what to press on either side. "Connect" in the Mac window seems to do nothing,
and it looks as if pairing has to be started from the phone every time. UniversalKM, on the same Mac and
phone, "just reconnects". The causes are in the code (design.md "Root causes"):

- the phone app never starts by itself: no boot receiver, nothing after an app update, and the Mac never
  starts it over adb;
- the window keeps retrying a stale target (an old `adb forward` port, an adb serial that changed after
  the reboot), and shows raw English socket errors under "Reconnecting…";
- one dropped handshake can turn into "needs pairing" and stop the retries for good;
- both apps put pairing steps in front of an already-paired user.

## What Changes

- **Phone app starts by itself.** It remembers whether the user turned the bridge on and in which mode.
  When it is on, it starts again after the phone boots (after the first unlock), after an app update and
  after Android kills it. An explicit "Turn off" stays off. If Android does not let it start, it posts a
  "HubBridge is off: tap to turn it on" notification.
- **The Mac can start the phone app over adb**, through an activity that only adb (shell) and the app itself
  can open (guarded by `android.permission.DUMP`, as UniversalKM does). "Install app" ends with the bridge
  running. When the window can reach the phone over adb but the bridge doesn't answer, it starts the bridge
  itself, a limited number of times, and only if the user did not turn it off on the phone.
- **The window connects to the phone, not to an address or a transport.** The saved target is always the
  phone (agent id). Each attempt tries mDNS addresses, the last Wi-Fi address, then a fresh `adb forward`
  through whichever adb transport of that phone is ready now. Loopback forward ports are no longer saved as
  the phone's address. When mDNS sees the phone, the next attempt starts at once.
- **Pairing is asked for only when it is really lost.** An explicit "not paired" or "unknown phone" stops
  the retries as before. A connection that only closes after the hello must happen three times in a row
  before the window says "needs pairing".
- **Plain words and one action, in English and Russian, on both sides.** The window works out why it can't
  connect (phone not seen, bridge not running, app not installed, macOS Local Network blocked, pairing lost,
  versions don't match) and shows one sentence with one button: Try again / Start on phone / Install app /
  Open Local Network settings / Pair. Raw errors move to a "Details" line. The phone screen gets one main
  On/Off button, a status sentence that names the paired computers, and a short "Pair a new computer"
  explanation ("only once per computer"). Both apps are translated (en, ru).
- **adb path hardening taken from UniversalKM** (stage 3): on macOS the adb server is started "disclaimed"
  (`responsibility_spawnattrs_setdisclaim`), so it keeps its own Local Network access after the window quits.
  ADB over Wi-Fi comes back over a plugged cable by itself after a reboot (`getprop service.adb.tcp.port` first,
  at most once a minute). The window holds a status for a few seconds, so brief adb blips don't make it
  flicker.
- No wire protocol change: hellos, key derivation, record framing and `PROTO_VERSION` stay as they are, and no
  `Message` variant is added.

Stages, so that the first one brings the biggest relief:

1. Phone autostart plus adb start, the window's single-phone target, the pairing fix, and plain advice in the
   window.
2. Phone app screen and notification: wording, ru translation, the battery exemption prompt.
3. adb hardening: the disclaimed adb server, cable recovery, status debounce.

## Capabilities

### New Capabilities

- `phone-agent-lifecycle`: when the Android bridge service runs. This covers the saved on/off and mode
  setting, starting after a boot or an update and after the system kills it, the fallback notification, the
  adb control entry point, and what the phone screen and the notification say.
- `desktop-phone-connection`: how the desktop window finds and reconnects to a paired phone. This covers the
  phone as the target, the order of paths, starting the phone app over adb, when to ask for pairing, the
  diagnosis with one action in plain words, and the adb server and Wi-Fi recovery.

### Modified Capabilities

None. `desktop-window-design` keeps its top-bar states, and the active change `mac-screen-to-monitor` already
holds a delta for it, so this change adds new capabilities instead of a second delta.

## Impact

- Android: `AndroidManifest.xml` (boot / package-replaced receiver, `RECEIVE_BOOT_COMPLETED`,
  `REQUEST_IGNORE_BATTERY_OPTIMIZATIONS`, the DUMP-guarded control activity), `BridgeService.kt` (saved
  intent, start rules, Wi-Fi network callback for NSD), new `BootReceiver.kt`, `ControlActivity.kt`,
  `StartRules.kt` (pure, JVM tests), `MainActivity.kt` (status and buttons), `res/values{,-ru}/strings.xml`.
- Host library: `client.rs` (no loopback `last_addr`, handshake failure classification), `lib.rs`
  (`resolve` ignores loopback `last_addr`), `adb.rs` (start-server on macOS with the disclaim, `getprop`
  helpers, the app-running check), `install.rs` (starts the bridge after an install).
- Desktop: `app.rs` (target is the phone, agent↔phone mapping in settings, a new connect path order, wake
  on mDNS, the diagnosis model `ConnView.advice`, auto-start over adb, new `Request`s), `ui/index.html`
  (advice line and button, en/ru texts, idle panel for paired users).
- Docs: `ARCHITECTURE.md` (lifecycle, connection order), `LIMITATIONS.md` (reboot, Local Network, battery,
  ADB over Wi-Fi after a reboot), `ROADMAP.md` (disclaimed adb ticked), release notes.
- No new dependencies. Windows keeps compiling: the macOS-only spawn sits behind `cfg(target_os = "macos")`.
