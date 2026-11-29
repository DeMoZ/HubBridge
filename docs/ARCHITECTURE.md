# HubBridge architecture

An Android phone sits on a USB-C hub with USB devices (and maybe displays / capture
dongles). HubBridge makes those devices usable from a macOS or Windows computer over
Wi-Fi/LAN, or through `adb forward` while developing.

```mermaid
flowchart LR
  subgraph Hub["USB-C hub (PD pass-through recommended)"]
    UART["USB-UART / MCU"]
    HID["HID: keyboard, gamepad"]
    CAP["HDMI→USB capture (UVC)"]
    ETH["USB Ethernet (optional wired link)"]
    HDMI["HDMI out (only if the phone has DP Alt Mode)"]
  end

  subgraph Phone["Android phone — Bridge Agent"]
    direction TB
    UI["MainActivity (Kotlin)"]
    SVC["BridgeService: foreground service<br/>wake lock, Wi-Fi low-latency lock,<br/>NSD _hubbridge._tcp, USB receiver"]
    SCAN["UsbScanner: UsbManager,<br/>permissions, raw descriptors"]
    CORE["Rust agent core (JNI .so)<br/>TCP server · SPAKE2 pairing · Noise sessions<br/>device registry · events<br/>(step 2: usbfs I/O on the device fd)"]
    UI --> SVC --> SCAN --> CORE
  end

  subgraph Desktop["macOS / Windows — Host"]
    direction TB
    HOSTLIB["hubbridge-host (Rust lib)<br/>discovery · pairing · session · reconnect · RTT"]
    CLI["hubbridge CLI (step 1)"]
    GUI["tray app, tao + wry (step 4)"]
    OSI["OS integration (steps 2–3)<br/>USB/IP on 127.0.0.1:3240 → usbip-win2 / vhci-hcd<br/>class proxies: serial PTY, virtual HID<br/>virtual display (IddCx / CGVirtualDisplay)<br/>virtual camera (MF / CMIO extension)"]
    CLI --> HOSTLIB
    GUI --> HOSTLIB
    HOSTLIB --> OSI
  end

  Hub == "USB host mode" ==> Phone
  CORE <-- "TCP + Noise: Wi-Fi/LAN (mDNS) or adb forward" --> HOSTLIB
```

## Components

### 1. Android Bridge Agent (`android/` + `crates/android` + `crates/agent`)

| Part | Language | Job |
|---|---|---|
| `MainActivity` | Kotlin | One status sentence and one Turn on / Turn off button (which saves the choice), then pairing, the mode (Wi-Fi/LAN + ADB or ADB only), the request to be exempt from battery optimization, a Wi-Fi-off line, the USB devices and the paired computers. The sentence and the notification title are chosen by the pure `PhoneStatus` (JVM tests); every text is a resource in English and Russian (lint: `MissingTranslation` is an error). Receives `USB_DEVICE_ATTACHED` so the user can tick "always open HubBridge" (persistent per-device permission). |
| `StartRules`, `BridgePrefs` | Kotlin | The saved choice (on/off and mode, `SharedPreferences("bridge")`, default off with Wi-Fi/LAN) kept apart from whether the bridge runs. Every start and stop goes through the pure `StartRules.decide` (JVM tests): a boot, an app update, a sticky restart and an automatic start from a computer start only when the choice is on and never change it; only the user's actions and a requested start or stop from a computer do. |
| `BootReceiver` | Kotlin | `BOOT_COMPLETED` (after the first unlock) and `MY_PACKAGE_REPLACED`, nothing else: starts the service when the choice is on. It first posts "HubBridge is off: tap to turn it on" on its own channel; the service removes it once the agent runs, so a refused start (or a busy port) is never silent. |
| `ControlActivity`, `StatusProvider` | Kotlin | The adb entry points, guarded by `android.permission.DUMP` (the shell user and the system only). The activity has no UI and never opens a pairing window; the provider is read-only and returns one row `on, lan, running, port, error` (no secrets). |
| `BridgeService` | Kotlin | Foreground service of type `connectedDevice` with an ongoing notification; `START_STICKY`, restarted in the saved mode. Holds a partial wake lock and a `WIFI_MODE_FULL_LOW_LATENCY` lock, registers `_hubbridge._tcp` with `NsdManager` and registers it again for every Wi-Fi network that appears (at most once a second), listens for attach/detach/permission broadcasts, asks for USB permission when a host requests it. |
| `DisplayWatcher` | Kotlin | Presentation displays (monitors on the USB-C port or hub) and the Samsung DeX flag as JSON, on every `DisplayListener` event. |
| `MirrorOutput`, `MirrorPresentation`, `MirrorDecoder` | Kotlin | The video output of a mirror: a `Presentation` on the monitor opened by the service (needs DeX off) with a surface of the stream's shape between black bars, and a `MediaCodec` H.264 decoder in low-latency mode rendering the newest picture. A window that Android cancels while the monitor is still there (a mode change) is opened again, with a new decoder, a limited number of times. Start refusals, lost surfaces and decoder errors go back to the agent. |
| `UsbScanner` | Kotlin | Builds the device list from `UsbManager`: ids, class, configurations, interfaces, endpoints; with permission also the serial and the raw descriptors (`UsbDeviceConnection.getRawDescriptors()`). |
| `NativeAgent` / `crates/android` | Kotlin ↔ Rust (JNI) | Thin JSON bridge; Rust calls back `onPermissionRequested` / `onStatusChanged`, USB open/close, and for mirrors `onMirrorStart` / `onVideoFrame` / `onMirrorStats` / `onMirrorStop` (the video output behind the agent's `VideoSink`). |
| `crates/agent` | Rust | TCP server (dual-stack `[::]` in LAN mode, `127.0.0.1` in ADB-only mode), pairing window (6-digit PIN, 120 s, 3 attempts), paired hosts store, sessions, device registry with diff → `DeviceAdded`/`DeviceRemoved` events, idle timeout; phone displays and mirroring (below). |

**Control over adb** (what the desktop host uses):

```
adb shell am start -n com.demoz.hubbridge/.ControlActivity --ez on true [--ez auto true] [--ez lan false]
adb shell content query --uri content://com.demoz.hubbridge.status/state
```

`--ez auto true` marks an automatic start, which does nothing when the user turned the bridge off;
`--ez on false` turns it off. The query prints
`Row: 0 on=true, lan=true, running=true, port=47800, error=`.

**Displays and mirroring in `crates/agent`** (`video.rs`; messages in [PROTOCOL.md](PROTOCOL.md)):

- `Agent::set_displays` takes the platform's presentation displays; a changed list goes as
  `DisplaysChanged` only to sessions that sent `GetDisplays`.
- The platform's video output is the `VideoSink` trait (`start`, `frame`, `stats`, `stop`; only
  called from threads that may block); `fake::FakeVideoSink` checks the H.264 stream for the
  simulator and the tests. The platform reports back with `mirror_failed`, `request_keyframe` and
  `set_phone_locked`.
- Stream registry: one stream per display, bound to the control session and host id that started
  it. A media session is a second resumed session whose first request is `MirrorAttach`
  (`media: true` in the status JSON, so the phone does not count it as a computer). Its frames go
  to a sink thread through a queue of three; it sends acknowledgements, keyframe requests and a
  status every second.
- A stream ends exactly once (stop request, display removed, video session lost, not attached
  within 5 s, decoder stalled for 2 s or failed, the platform's report, the control session
  ending, agent shutdown): the sink is stopped, the owner gets `MirrorStopped` when the phone
  side ended it, and the media session closes.

Why the core is in Rust and not Kotlin: one implementation of the protocol and crypto
for both ends; and from step 2 the hot path (USB transfers) runs in Rust directly on the
usbfs file descriptor from `UsbDeviceConnection.getFileDescriptor()` — `USBDEVFS_SUBMITURB`
gives asynchronous, queued bulk/interrupt transfers and **isochronous** transfers, which the
Java `UsbDeviceConnection` API does not offer at all, without a JNI hop per packet.

### 2. Desktop host (`crates/host`)

- Library `hubbridge-host`: `discover()` (mDNS), `resolve()` (address / name / id / `adb`),
  `Client::pair` / `Client::connect` (tries every resolved address), request/response with
  ids, event stream, `ping()` RTT, `adb::forward()` (reuses an existing forward).
- Each session has one writer task that owns the socket's write half. `Client::submit`
  only puts the encoded frame into a bounded queue (64 frames) and waits only while it is
  full, so callers may time out or be aborted without harming the session; frames leave
  whole and in the order they were accepted. A write or read failure ends the session for
  every caller at once ("connection lost: <reason>", one `Disconnected` event); `close()`
  sends what is queued, then `Bye`, within 2 s.
- Key store `host.json` in the user config dir, owner-only permissions (Keychain /
  Credential Manager in step 4).
- Step 1 front end is the `hubbridge` CLI (`discover`, `pair`, `info`, `devices`, `grant`,
  `ping`, `watch`, `adb`, `install-apk`, `phone-start`, `phone-status`, `agents`, `forget`, `usb`, `serial`,
  `displays`, `mirror`).
- The adb server (`adb/server.rs`): before an adb command, when nothing listens on its port, macOS
  starts it with `adb start-server` as a process responsible for itself
  (`responsibility_spawnattrs_setdisclaim`), so its Local Network permission is its own and
  outlives HubBridge. A running server is never stopped; Windows keeps adb's own implicit start.
- Control of the phone app over adb (`adb.rs`): `bridge_state` (the status provider, else
  `dumpsys` for an older app), `start_bridge` (grants the background permissions again, then opens
  `ControlActivity`; an older app has none and is only opened) and `allow_background`. An install
  ends with a non-automatic `start_bridge`.
- Addresses: a loopback address (an `adb forward` port) is never saved as a phone's last address,
  and one saved by an older version is ignored. A failed attempt has a typed kind (`error_kind`:
  refused, timed out, no route, empty forward, closed after the hello, not paired, unknown phone,
  versions, not found), which the window's pairing rule and advice are built on. `lan.rs` tells
  whether an address is on the local network.
- `mirror/`: the screen mirror. `fit` (stream size), `pace` (at most two frames unacknowledged,
  latest picture wins, keyframe rules), `stats`, `annexb`, `session` (the second connection),
  frame sources (`macos/`: ScreenCaptureKit + VideoToolbox; `test_pattern`: a built-in clip;
  `synthetic`: fake frames for tests) and `cli` (the two commands). Step 4 adds a tray app on tao + wry +
  tray-icon (same stack as UsbMemoryChecker / 360Cleaner), talking to the same library.
- Targets macOS and Windows (the phone side is Android). There is no Linux platform.

### Desktop window (`crates/desktop`)

- One page, `src/ui/index.html`, compiled in with `include_str!`; Rust pushes the whole model
  as JSON (`window.onState`), the page sends `{"action": ...}` requests through `send()`.
  Never declare a top-level `ipc` in the page script (wry owns `window.ipc`).
- Look ("Ambient Glass", dark and light following the system): every color, type size, radius,
  elevation and duration is a token in the page's `:root` blocks, colors as literals. Dark is the
  base `:root`; the light set is written twice (the `prefers-color-scheme: light` media query and
  `:root[data-theme="light"]`) and the increased-contrast / reduced-transparency opaque overrides
  likewise (the reduced-transparency overrides take effect in WebView2 on Windows only; macOS WebKit
  has no `prefers-reduced-transparency`, so the page relies on `prefers-contrast: more`, Increase contrast). Tests in `src/main.rs` keep the copies equal, check WCAG contrast of the real surface
  stacks (text on cards, chips, buttons, placeholders), allow only plain tokens as text colors, and
  guard that the page declares no top-level `ipc` and loads nothing from the network.
- `data-theme` on `<html>` forces a theme: `HUBBRIDGE_DEV_SCRIPT="document.documentElement.dataset.theme='light'"`
  (or `'dark'`) is how screenshots of both themes are made.
- Sheets use `openSheet(id)` / `closeSheet(id)`: Escape and a backdrop click close them, the rest of
  the page is `inert` while one is open, and focus returns to the opener. Content re-rendered with
  `put()` inside a panel or a sheet never drops the focus to the body: it stays on the same control
  or moves to the heading (a test checks every `put()` host).
- **Reaching the phone** (`app/phone.rs`: the rules, with no I/O; `app/reconnect.rs`: their use).
  After the first success the target is the phone (`Target::Agent`), however it was reached, and
  that is what the settings keep. `agent_phones` in the settings links a paired phone to its adb
  identity (`ro.serialno`): learned from a session through an adb transport, or from an adb
  `ip:port` transport at the phone's Wi-Fi address. Each attempt tries the mDNS addresses (IPv4
  first), then the last non-loopback address, then a fresh `adb forward` through the linked phone's
  ready transport (last, because a forward accepts a connection even with nothing behind it).
  Another phone answering at a network address is a failed attempt, never a lost pairing, and the
  forward is still tried; while mDNS does not see the target, an unpaired one there is offered for
  pairing. Through the linked phone's own forward, an unpaired id is the target with a reinstalled
  app ("needs pairing"), and another paired phone drops the link. The address guess uses only the
  addresses mDNS gives now. A saved adb target whose transport is not ready at start-up becomes the
  linked or the only paired phone. "Needs pairing"
  comes from an explicit "not paired" or an unknown id from the target, or from the 3-close rule:
  three attempts in a row closed after the hello. The wait between attempts (1 to 10 s) ends early
  when mDNS reports the target or adb gets a ready transport of it (after an unanswered attempt the
  phone's mDNS record is re-verified, so a phone that vanished stops counting as seen and its
  return is reported again); Connect for the current target
  resets the backoff and the count instead of restarting the loop. While the window has been without
  its phone for 5 s and adb has it with the app installed, it reads the bridge's state (at most every
  6 s) and sends an automatic start at most once a minute; the phone ignores it when turned off
  there, so a bridge seen off gets only one. A connected window sends none of these commands. `advise` is a pure function from these
  facts to one cause and at most one button (`ConnView.advice`, shown after 3 s; the raw error is
  `ConnView.detail`); the page translates the keys `phone_not_seen`, `phone_answers_fails`,
  `bridge_not_running`, `bridge_off`, `not_installed`, `local_network`, `pairing_lost`,
  `app_too_old`, `app_too_new` and `other_phone`. `open_local_network_settings` opens only the fixed
  Local Network address.
- ADB over Wi-Fi over the cable: for a phone it was turned on for, with a ready USB transport and
  no ready network one for 10 s, the window reads `service.adb.tcp.port` and the Wi-Fi address over
  USB, then only runs `adb connect` when adbd already listens on 5555 and `adb tcpip` otherwise (at
  most once a minute; `PhoneView.wifi_restoring`). The link chips keep a ready state for 3 s after a
  transport drops or leaves adb's list (`debounce_links`), so adbd restarts flash no warning;
  actions always use what is ready now.
- One-shot events go through the same model push as everything else. `update.offer` is a counter:
  the page opens the update sheet when it sees the value grow. `update.failed_launch` (the process
  got `--update-failed`) makes the page show its toast once.
- Modules besides the controller: `net.rs` (the system `curl`, so the app carries no TLS library;
  opens only `https://` links), `update.rs` (latest GitHub release, SHA-256 check against the
  published digest, unpacking, the bundle id check, the script that replaces the app after it quits)
  and `donations.rs` (the Support sheet's list). The saved donations list lives in the HubBridge
  config folder (or in `HUBBRIDGE_HOME`); the update download (`HubBridge-update-<version>`,
  removed after the install or when it fails) and the replace script (`HubBridge-update.sh` /
  `.ps1`) are in the system temp folder.
- **Phone displays and mirroring** (`app/mirroring.rs`): the right column shows "Phone displays"
  between the connection and the USB devices. `Model.displays` (`DisplaysView`: `supported`, the
  list, the DeX flag) is filled after a connect, only when the phone app passes the version gate, and
  follows `DisplaysChanged`. `Model.mirror` is a `MirrorView` (`idle | starting | running | stopped |
  failed`, display, stream size, fps, the readout, the reason, `phone_locked`, and `permission`, a
  counter that makes the page open the Screen Recording sheet when it grows). Requests:
  `mirror_start {display_id, fps}`, `mirror_stop`, `open_screen_settings`. The last one opens only
  the fixed address `x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture`
  with `/usr/bin/open`; the page cannot pass another. A start checks the Screen Recording permission
  first; "mirror" is a busy key that is refused once the app closes for an update, and an update waits
  for a start in progress like for a starting bridge. The readout reaches the model once a second.
  A disconnect, a quit (`LoopDestroyed`) and an update stop the mirror before the session closes; a
  lost connection ends it with its reason, and a reconnect does not start it again. One mirror at a
  time. Capture and encoder callbacks run on their own queues and never touch the WebView. On
  Windows the panel lists the displays and says that mirroring needs macOS for now.
- In a checkout on a case-insensitive disk (the macOS default) `target/debug/hubbridge` (CLI) and
  `target/debug/HubBridge` (window) are one file: the package built last wins. Build the one you are
  about to run (`cargo run -p hubbridge-host -- …` / `cargo run -p hubbridge-desktop`).
- Updating works only in a release build that runs from `HubBridge.app` (or the `.exe` folder on
  Windows). It is refused while the phone app is being installed or a pairing runs. After the last
  such check no APK install, pairing or bridge start can begin; bridges still starting are waited
  for (30 s at most), then all bridges are stopped and the phone is disconnected before the app
  quits. For checks,
  `HUBBRIDGE_UPDATES_URL` (`https://` only) replaces the address of the latest release.
- The release notes are shown in the update window up to the first "Install" / "Установка" heading,
  so those sections come last in `docs/releases/v<version>.md`.
- `crates/desktop/assets/donations.json` (the built-in copy) and `hubbridge.json` in
  [DeMoZ/donations](https://github.com/DeMoZ/donations) must be identical. The window downloads the
  latter every time the Support sheet opens (raw.githubusercontent.com, then jsDelivr) and keeps the
  last usable copy as `donations.json` in the config folder.
- The app icon is drawn by `scripts/make-icon.swift`; `scripts/make-icon.sh` writes
  `crates/desktop/assets/icon.png` and `AppIcon.icns` (macOS only, outputs are committed). The Android
  launcher icon is an adaptive icon with the same mark.

### 3. OS integration layer (steps 2–3, design)

**USB devices — two paths:**

1. **Generic: USB/IP.** The phone acts as the USB/IP *server* (exports the device; URBs are
   executed on usbfs). The host app opens a local USB/IP endpoint on `127.0.0.1:3240` and
   tunnels it over the encrypted HubBridge session, then attaches with the OS client:
   - Windows: [usbip-win2](https://github.com/vadimgrn/usbip-win2) — its recent releases ship
     attestation-signed drivers, so no test-signing mode is needed (older builds and forks
     needed it);
   - macOS: no USB/IP client exists. A virtual host controller needs Apple's
     `IOUSBHostControllerInterface` with the restricted entitlement
     `com.apple.developer.usb.host-controller-interface`, granted only on request. Plan for
     macOS without it → class proxies below.
2. **Class proxies** (no kernel driver, per device class):
   - CDC-ACM / FTDI / CP210x / CH34x serial (built, step 2b) → the chip logic runs **on the
     host** over the generic step 2a transfers (`crates/host/src/serial`): the encoders for
     each chip are pure functions checked against the Linux drivers, the agent stays
     chip-agnostic and needs no update per chip. The port core keeps several bulk IN
     transfers in flight, writes OUT transfers in order and reads modem status from the
     interrupt endpoint (CDC-ACM, CH34x), the in-band header (FTDI) or polling (CP210x). Front
     ends: a pseudo-terminal (macOS `openpty` → `/dev/ttysNNN`), a raw TCP port and an
     RFC 2217 TCP port (macOS and Windows; a Windows virtual COM port would need a signed driver
     such as com0com and is not shipped). A planned *generic* agent-side IN stream (chip
     agnostic, keeps IN transfers queued on the phone) is the option if UART adapters turn
     out to lose bytes at high baud rates over Wi-Fi; see LIMITATIONS "Serial over Wi-Fi";
   - HID → report descriptors + interrupt IN reports forwarded; the host injects via a virtual
     HID device (macOS HIDDriverKit dext, DriverKit entitlements + user approval; Windows VHF
     driver or ViGEm-style gamepad driver) or, for keyboards/mice only, synthesized input
     events (`CGEvent` / `SendInput`, no driver);
   - Mass storage → better exported as a file share (SMB/WebDAV from the phone) than
     block-level over Wi-Fi.

**Video:**

- (a) **PC → phone / hub display:** the host creates a virtual monitor
  (Windows: Indirect Display Driver, IddCx, UMDF — signing required, see LIMITATIONS;
  macOS: `CGVirtualDisplay` — private API, used by DeskPad/BetterDisplay), captures it
  (Windows.Graphics.Capture / Desktop Duplication; ScreenCaptureKit), encodes H.264/HEVC in
  hardware (Media Foundation with NVENC/QSV/AMF; VideoToolbox low-latency rate control), and
  streams to the phone. The phone decodes with `MediaCodec` (`KEY_LOW_LATENCY`) onto a
  `SurfaceView` on its own screen, or on the hub's HDMI output through the `Presentation`
  API when the phone exposes that output as a real secondary display (DP Alt Mode).
- (b) **Capture dongle on the hub → PC:** UVC device read on the phone either through
  Camera2 (Android 14+ external camera, when the OEM enabled it) or in user space on the usbfs
  fd (libuvc-style, isochronous or bulk). MJPEG frames are forwarded as is, or YUY2/NV12 is
  encoded with `MediaCodec` to H.264/HEVC. On the PC the stream is shown in the host app and
  exposed as a webcam: Windows 11 `MFCreateVirtualCamera` (no driver), macOS CoreMediaIO
  Camera Extension (system extension, Developer ID + notarization, user approval).

## Transport and protocol

- **TCP now, for everything.** `adb forward` only forwards TCP, and USB data needs
  reliable ordered delivery anyway.
- **Security:** PIN pairing with SPAKE2 (no offline brute force of the 6-digit PIN), then
  per-session Noise `NNpsk0_25519_ChaChaPoly_BLAKE2s` with the long-term key — mutual
  authentication, encryption, forward secrecy. Details in [PROTOCOL.md](PROTOCOL.md).
- **Video (step 3):** a second TCP connection to the same port, an ordinary resumed session
  that attaches itself to a mirror stream, for Wi-Fi/LAN and `adb forward` alike. A large
  frame never waits in front of a ping or a USB reply, there is one code path and no second
  encryption stack. A stall on Wi-Fi stops the picture; the two-frame acknowledgement window
  keeps the delay from growing. QUIC with unreliable datagrams (a lost packet would cost one
  frame, not a stall) stays a later option if measurements call for it.
  WebRTC is not needed: there is no NAT to traverse on a LAN, and its stack is heavy.

## Repository layout

```
HubBridge/
├── Cargo.toml                 Rust workspace
├── crates/
│   ├── proto/                 wire types, USB model, descriptor parser, fixtures (no I/O)
│   ├── link/                  record layer, SPAKE2 pairing, Noise sessions (tokio)
│   ├── agent/                 agent core: server, pairing window, sessions, device registry
│   ├── android/               JNI cdylib libhubbridge_android.so (built with cargo-ndk)
│   ├── agent-sim/             desktop agent with fake devices (CP210x/FTDI/CH340/CDC-ACM UARTs, keyboard, flash drive)
│   ├── host/                  desktop library + `hubbridge` CLI, e2e tests
│   │   └── src/mirror/        screen mirroring: fit, Annex B, pacing, stats, session, frame sources
│   └── desktop/               desktop window `HubBridge` (tao + wry): phones, pairing, adb, devices
│       ├── src/               app.rs (controller), app/{phone,reconnect,mirroring}.rs, net.rs,
│       │                      update.rs, donations.rs, ui/index.html
│       └── assets/            app icon: icon.png (1024), AppIcon.icns (made by scripts/make-icon.sh);
│                              donations.json: built-in copy of the Support list
├── android/                   Gradle project (AGP 9, Kotlin, no AndroidX)
│   └── app/src/main/kotlin/com/demoz/hubbridge/
│       ├── MainActivity.kt    UI
│       ├── BridgeService.kt   foreground service, locks, NSD, USB events
│       ├── PhoneStatus.kt     which sentence the screen and the notification say (pure, JVM tests)
│       ├── StartRules.kt      the saved choice and when the bridge starts (pure, JVM tests)
│       ├── BridgePrefs.kt     the saved choice on disk
│       ├── BootReceiver.kt    start after a boot or an update; the "tap to turn it on" notification
│       ├── ControlActivity.kt adb: turn the bridge on or off (DUMP only)
│       ├── StatusProvider.kt  adb: the bridge's state (DUMP only)
│       ├── UsbScanner.kt      UsbManager → JSON
│       ├── DisplayWatcher.kt  presentation displays → JSON
│       ├── Mirror*.kt         video output on the monitor: window, decoder, running streams
│       ├── NsdAdvertiser.kt   _hubbridge._tcp
│       └── NativeAgent.kt     JNI declarations
├── scripts/                   make-icon.sh / make-icon.swift: redraw the app icon (macOS);
│                              build-macos.sh: .app, .dmg, update zip, CLI archive; version.sh: the version
├── docs/                      ARCHITECTURE, LIMITATIONS, PROTOCOL, ROADMAP, RELEASING
│   └── releases/              release notes, one v<version>.md per release
└── .github/workflows/
    ├── ci.yml                 fmt, clippy, tests on macOS and Windows; APK
    └── release.yml            a v* tag builds and publishes the release (see RELEASING.md)
```

Releases (version, signing, files) are described in [RELEASING.md](RELEASING.md).

Planned additions: `crates/usbio` (usbfs URB engine on Android, step 2), `crates/usbip`
(USB/IP codec + localhost server, step 2),
`os/windows/idd` and `os/macos/` (driver/extension
projects, step 3).
