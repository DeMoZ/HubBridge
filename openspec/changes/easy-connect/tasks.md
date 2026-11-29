# Tasks

Specs: `specs/phone-agent-lifecycle/spec.md`, `specs/desktop-phone-connection/spec.md`. How: `design.md` (R1…R11
are its root causes, D1…D14 its decisions).

Rules for every task:

- **Protocol.** No change to the wire protocol: no new `Message` variant, hellos, key derivation and record
  framing stay as they are, and `PROTO_VERSION` stays 1.
- **Secrets and scratch dirs.** Never print `host.json` or `agent-state.json`, and never read the saved
  settings' secrets. Inspect them only through the code and the CLI (`hubbridge agents`). Every manual simulator
  or CLI run uses a scratch `HUBBRIDGE_HOME=<scratch>` and `--state-dir <scratch>`, except the real-hardware
  checks that must use the real pairing (marked).
- **Desktop page.** The page script never declares a top-level `ipc`. Dev scripts never declare a top-level
  `const t` (wrap them in a block). The WebView is touched on the main thread only.
- **Platforms.** macOS-only code sits behind `cfg(target_os = "macos")`, and Windows keeps compiling (CI).
  There is no Linux code.
- **adb.** Use the user's adb with a timeout on every command, always with `-s <serial>`
  (`adb -s 192.168.1.108:5555 …`). Never `adb kill-server`.
- **[Roman] tasks.** They need Roman to look at or press something on the phone or the Mac, to reboot the phone,
  or to grant a permission. The executor prepares everything and asks for exactly that step.
- **Installing debug builds** on the phone is allowed in groups 6, 7 and 8. If `adb install -r` reports a
  signature mismatch, stop and ask Roman: an uninstall forgets the paired computers.
- **Branch.** This branch is stacked on `feat/mac-screen-to-monitor`. Do not edit that change's files.

## 1. Check the hypotheses first (before any code)

- [ ] 1.1 R8, Local Network.
  - **[Roman]** opens System Settings → Privacy & Security → Local Network and says whether HubBridge is listed
    and on. Ask about both the 0.1.0 copy in `/Applications` and `dist/HubBridge.app` if both are listed.
  - Then **[Roman]** quits the 0.1.0 window and starts `dist/HubBridge.app` once.
  - Verify: record in `design.md` R8 (date, on/off, whether macOS asked) whether the window sees the phone on
    "On this network" within 10 s, plus the exact error under "Reconnecting…" if it does not.
  - Mark R8 confirmed or refuted there.
- [ ] 1.2 R1, R9 and R11, reboot baseline with today's code.
  - **[Roman]** reboots the phone and unlocks it.
  - With a 10 s Bash timeout on each command, record:
    - `adb devices -l`;
    - over any ready transport: `adb -s <serial> shell settings get global adb_wifi_enabled`,
      `getprop service.adb.tcp.port`, `dumpsys activity services com.demoz.hubbridge` (service record yes/no);
    - `dist/cli/hubbridge discover` (real `HUBBRIDGE_HOME`, read-only command);
    - the window's text and connection state 60 s after the unlock.
  - Then **[Roman]** opens HubBridge on the phone and presses "Start: Wi-Fi/LAN + ADB". Record whether `discover`
    finds the phone within 10 s (R11 with Wi-Fi already up).
  - Verify: write the table into `design.md` under "Root causes" and update the status of R1 (bridge not
    running), R9 (wireless debugging and 5555 after the boot) and R11.
- [x] 1.3 R5, reproduce in a test before any fix.
  - Add `crates/host/tests/e2e.rs::resume_closed_after_hello` with a fake TCP agent built from `hubbridge_link` /
    `hubbridge_proto`: it reads the `ClientHello`, answers a valid `ServerHello` (`Proceed`, the agent id of a
    key in a scratch store), then closes.
  - Assert that `Client::connect` returns `LinkError::AuthFailed` today.
  - Verify: `cargo test -p hubbridge-host --test e2e resume_closed_after_hello` passes. It shows that a
    plain close becomes "pair again"; group 4 builds the window rule on it.
- [ ] 1.4 R10, the adb server owner.
  - **[Roman]**, optional and only if he agrees to restart the shared adb server (UniversalKM uses it too):
    `adb kill-server`, start `dist/HubBridge.app` so it starts the server, wait until the phone's
    `192.168.1.108:5555` transport is `device`, quit the window, then run
    `adb -s 192.168.1.108:5555 shell true` in Terminal.
  - Verify: record in `design.md` R10 whether it says "No route to host" or "offline" (confirmed) or works
    (refuted).
  - If Roman declines, record "taken from UniversalKM's measurement on this Mac" and keep group 8.1.

## 2. Phone: saved choice, start after boot and update, adb entry points (stage 1)

- [x] 2.1 Add `android/app/src/main/kotlin/com/demoz/hubbridge/StartRules.kt` (no Android types).
  - It holds `data class Saved(on: Boolean, lan: Boolean)`, `enum Trigger` (`BOOT`, `PACKAGE_REPLACED`,
    `STICKY_RESTART`, `USER_ON`, `USER_OFF`, `ADB_AUTO`, `ADB_START`, `ADB_STOP`, `RESUME_TAP`, `PAIR`) and
    `fun decide(trigger, saved, mode: Boolean?) -> Decision(start: Boolean, stop: Boolean, saved: Saved)`,
    following D1's table.
  - Add `StartRulesTest.kt` with one test per row, plus: automatic start while off stays off, Stop then boot does
    not start, adb start with a mode saves that mode, and a new install is off with LAN.
  - Verify: `./gradlew testDebugUnitTest` passes.
- [x] 2.2 Add `BridgePrefs.kt` (`SharedPreferences("bridge")`, `load(): Saved`, `save(Saved)`) and route every
  start and stop in `BridgeService.onStartCommand` through `StartRules`.
  - The intent action maps to a `Trigger`. A null intent is `STICKY_RESTART`: start in the saved mode if on,
    else `stopSelf()` + `START_NOT_STICKY`. `ACTION_STOP` saves off.
  - `MainActivity`'s current Start buttons send `USER_ON` with their mode, and "Pair a new computer" sends
    `PAIR`.
  - Keep `lastError` and add `lastErrorKind` (`PORT_BUSY`, `START_REFUSED`).
  - Verify: `./gradlew assembleDebug` builds, and `StartRulesTest` still passes.
- [x] 2.3 Add `BootReceiver.kt` and wire it in the manifest.
  - Manifest: `RECEIVE_BOOT_COMPLETED`; a receiver `exported="true"` with intent filters for
    `android.intent.action.BOOT_COMPLETED` and `android.intent.action.MY_PACKAGE_REPLACED` only.
  - When `StartRules` says start, the receiver:
    1. posts the resume notification on a new channel `resume` ("HubBridge is off" / "Tap to turn it on", with
       a `PendingIntent` to `BridgeService` carrying `ACTION_RESUME`);
    2. calls `startForegroundService`, catching `IllegalStateException` / `SecurityException` and leaving the
       notification up in that case.
  - `BridgeService` cancels the resume notification when `startAgent` succeeds. When `startAgent` fails, it
    posts the resume notification with the port-busy text.
  - Verify: `./gradlew assembleDebug`, and `aapt2 dump xmltree` (or `apkanalyzer manifest print`) on the APK
    shows the receiver with exactly those two actions and the permission.
- [x] 2.4 Add `ControlActivity.kt` (D4).
  - Manifest: `exported="true"`, `android:permission="android.permission.DUMP"`,
    `android:theme="@android:style/Theme.NoDisplay"`, `excludeFromRecents="true"`, `noHistory="true"`.
  - It reads the extras `on`, `lan` (only if present), `auto` and maps them to `ADB_AUTO` / `ADB_START` /
    `ADB_STOP`, applies `StartRules`, sends the service intent, and calls `finish()` in `onCreate`. It never
    starts pairing.
  - Verify: `./gradlew assembleDebug`. A JVM test of the extras → `Trigger` mapping lives in
    `StartRulesTest` (the mapping is a pure function in `StartRules.kt`).
- [x] 2.5 Add `StatusProvider.kt`.
  - Manifest: authority `com.demoz.hubbridge.status`, `exported="true"`,
    `readPermission="android.permission.DUMP"`, no `writePermission`, so writes are refused.
  - `query` returns one row with the columns `on`, `lan`, `running`, `port`, `error`, from `BridgePrefs` and
    `BridgeService`. The other methods throw `UnsupportedOperationException`.
  - Verify: `./gradlew assembleDebug`. The output format that the host parses gets a test in 3.4.
- [x] 2.6 NSD follows Wi-Fi (D2 context, R11).
  - In `BridgeService` in LAN mode, register a `ConnectivityManager.NetworkCallback` for `TRANSPORT_WIFI`.
  - `onAvailable` re-registers NSD (unregister, then register with the same port, id and name), at most once
    per second. Unregister the callback in `onDestroy` and when switching to ADB-only.
  - Verify: `./gradlew assembleDebug`. Hardware check in 6.2.
- [x] 2.7 Update `docs/ARCHITECTURE.md` §1.
  - In the `BridgeService` / `MainActivity` rows and the repository layout, add `BootReceiver`,
    `ControlActivity`, `StatusProvider`, `StartRules` and the saved choice.
  - Add the adb commands
    `am start -n com.demoz.hubbridge/.ControlActivity --ez on true [--ez auto true] [--ez lan false]` and
    `content query --uri content://com.demoz.hubbridge.status/state`.
  - Verify: `rg -n "ControlActivity|StatusProvider|BootReceiver" docs/ARCHITECTURE.md` finds each name.

## 3. Host library: addresses, connect errors, adb control, install (stage 1)

- [x] 3.1 Stop saving loopback addresses (D5, R4).
  - `Client::open` saves `last_addr` only when `!addr.ip().is_loopback()`. Update the comment.
  - `hubbridge_host::resolve` skips a loopback `last_addr`, and `hubbridge agents` prints "-" for one.
  - Verify:
    - a unit test in `lib.rs` (move the fallback into a pure helper so the test needs no mDNS): a store whose
      agent has `last_addr = "127.0.0.1:53647"` gives no address from that fallback;
    - an e2e test against the in-process agent: after a connect via `127.0.0.1:<port>`, the store's `last_addr`
      stays unset;
    - `cargo test -p hubbridge-host` passes.
- [x] 3.2 Typed connect error (D6).
  - In `client.rs`, `tcp()` returns `ConnectError { attempts: Vec<(SocketAddr, io::ErrorKind, Option<i32>)> }`,
    and the handshake errors keep their `LinkError`.
  - Add a pub `fn error_kind(&anyhow::Error) -> ConnectErrorKind` (`Refused`, `TimedOut`,
    `NoRoute(SocketAddr)`, `ForwardEmpty`, `ClosedAfterHello`, `NotPaired`, `UnknownAgent(String)`,
    `Version`, `NotFound`, `Other`):
    - raw OS error 65 (EHOSTUNREACH) or 51 (ENETUNREACH), or `ErrorKind::HostUnreachable`, gives `NoRoute`;
    - `LinkError::Closed` before the `ServerHello` on a loopback address gives `ForwardEmpty`;
    - `AuthFailed` gives `ClosedAfterHello`.
  - Keep the user-facing message of `{e:#}` unchanged.
  - Verify: unit tests build each error and check its kind, and the 1.3 test now asserts
    `ClosedAfterHello`.
- [x] 3.3 Add a pure `is_local_lan(ip, local_ifaces) -> bool` (RFC 1918, link-local, or the same subnet as an
  interface, read with `getifaddrs` behind `cfg(unix)`, and on Windows from the adapter list or just RFC 1918 +
  link-local).
  - Verify: unit tests for 192.168.1.108, 10.0.0.5, 172.16.0.1, 169.254.1.1, 8.8.8.8 and 127.0.0.1.
- [x] 3.4 adb control helpers in `adb.rs` (D4, D7). Each runs with a 5–10 s timeout.
  - `allow_background(serial)`, moved from `install::finish`: `deviceidle whitelist +pkg` and `cmd appops set
    … RUN_ANY_IN_BACKGROUND allow`.
  - `bridge_state(serial) -> BridgeState { Running, Off, Stopped(String), Unknown }`: `content query`, parsed by
    a pure `parse_status_row`, then a fallback to `dumpsys activity services com.demoz.hubbridge/.BridgeService`
    parsed by a pure `parse_service_running`.
  - `start_bridge(serial, auto, lan: Option<bool>) -> Result<StartOutcome { Sent, NoControlActivity }>`:
    `allow_background`, then `am start -n com.demoz.hubbridge/.ControlActivity --ez on true --ez auto <auto>`
    plus `--ez lan` when given. `am` output containing "does not exist" gives `NoControlActivity`; another
    `Error:` line is an error.
  - Verify: unit tests on recorded outputs:
    - a provider row with `running=true`;
    - `on=false`;
    - `error=port 47800 busy`;
    - "No such provider" → fallback;
    - `dumpsys` with and without a `ServiceRecord`;
    - `am` output "Starting: Intent { … }";
    - "Error type 3 … does not exist";
    - a "Permission Denial" line.
- [x] 3.5 Install ends with the bridge running (D8).
  - `install::finish` calls `allow_background`, then, when `launch` is set, `start_bridge(serial, false, None)`.
    On `NoControlActivity` it opens `MainActivity` as before.
  - `InstallReport` gains `bridge_started: bool`, and `hubbridge install-apk` prints "bridge started" or "open
    the app and turn it on".
  - Verify: `cargo test -p hubbridge-host` passes, `cargo clippy -p hubbridge-host --all-targets -- -D warnings`
    is clean, and the CLI help text mentions that the bridge is started.
- [x] 3.6 Add the CLI command `hubbridge phone-start [--serial S] [--auto] [--adb-only]` and
  `hubbridge phone-status [--serial S]`, on top of 3.4, for checks and scripts.
  - Verify: `cargo run -p hubbridge-host -- phone-status --help` lists the options. The commands are listed in
    `docs/ARCHITECTURE.md` §2's CLI list.

## 4. Window controller: one phone target, path order, pairing rule, wake, auto start, advice (stage 1)

- [x] 4.1 Target is the phone (D5).
  - `run_connection` always saves `last_target = Target::Agent(client.agent_id)`.
  - Add `Settings.agent_phones: BTreeMap<String, String>` (serde default), filled after a connection through
    `Target::Adb(serial)` from `facts[serial].phone_serial`, and by a pure
    `phone_for_agent(last_wifi_ip, &[PhoneView]) -> Option<String>` (a ready network transport `ip:port`
    with the same IP).
  - Verify: unit tests:
    - the settings round-trip with and without `agent_phones` (an old file loads);
    - `phone_for_agent` matches `192.168.1.108:5555` to `192.168.1.108:47800`;
    - it matches no mDNS-name transport;
    - it gives `None` for two phones with the same IP.
- [x] 4.2 Path order (D5).
  - Add a pure `connect_plan(mdns: &[SocketAddr], last_addr: Option<SocketAddr>, adb: Option<&str>) ->
    Vec<PathStep>`: mDNS IPv4, mDNS IPv6, non-loopback `last_addr` not already listed, then `Forward(serial)`.
  - `resolve(Target::Agent)` runs `adb::forward` only for that last step and only when the linked phone has a
    ready `action_serial`.
  - Verify: unit tests:
    - loopback `last_addr` dropped;
    - duplicates dropped;
    - forward last;
    - no forward without a linked ready phone;
    - an empty plan gives the "not found" kind.
- [x] 4.3 Wrong phone and pairing rule (D5, D9).
  - After `Client::connect`, if `client.agent_id != target id` for `Target::Agent`, close the client and count
    the attempt as `OtherPhone`.
  - `UnknownAgent(id)` with `id != target` is `OtherPhone`, not `needs_pair`.
  - Count consecutive `ClosedAfterHello` in a pure `PairingGate { fn on_result(kind) -> Verdict { Retry,
    NeedsPair } }`: `NeedsPair` at 3 in a row, or at once for `NotPaired` / `UnknownAgent(target)`; any other
    result resets the count.
  - Verify:
    - unit tests of `PairingGate` (1 and 2 closes retry, 3 gives needs_pair, a success in between resets,
      `NotPaired` is immediate);
    - an e2e test with the 1.3 fake agent: the controller's pure loop step stays in "reconnecting" after one
      close and connects on the next attempt to the in-process agent.
- [x] 4.4 Wake (D10).
  - Add `App.wake: Notify`. The backoff sleep in `run_connection` is a `select!` with `wake.notified()`.
  - The mDNS callback notifies when the target agent id is in the list. `poll_adb` notifies when the linked
    phone's `action_serial` goes from none to some.
  - `Request::Connect` for the current target resets the backoff and the gate and notifies instead of aborting
    the task; another target still restarts as now.
  - Verify: a tokio test of the loop's wait helper with a paused clock (`tokio::time::pause`): a notify during a
    10 s wait ends it in under 1 s of virtual time; without a notify it waits the full backoff.
- [x] 4.5 Automatic and requested start over adb (D7).
  - In `poll_adb`, for the linked phone of the current target, when the window has not been connected for at
    least 5 s, adb has a ready `action_serial` and the app is installed:
    - read `bridge_state`, at most every 6 s, and only in this situation;
    - when it is not `Running` and the last automatic start was at least 60 s ago, `start_bridge(auto = true)`;
    - set `PhoneView.auto_started_ms` and `PhoneView.bridge` (`running | off | stopped | unknown`) and notify
      `wake`.
  - Add `Request::PhoneStart { key }`: a non-automatic start on that phone's `action_serial`, with a toast for
    the outcome.
  - `Request::Connect` for the current target also sends a non-automatic start when the linked phone's bridge
    is not `Running` (spec "Try now").
  - Verify: unit tests of a pure `should_auto_start(now, not_connected_since, ready, installed, state,
    last_auto)` for every condition, including "off stays off" (the phone refuses; the function still allows
    one try a minute, which is cheap and harmless) and "connected sends nothing".
  - Add `Request` deserialize tests for `phone_start`.
- [x] 4.6 Advice model (D6).
  - Add `ConnView.advice: Option<AdviceView { key, action, args }>` and `ConnView.detail: Option<String>`
    (raw error), filled by a pure `advise(&Facts) -> Option<AdviceView>` with D6's rule order and the 3 s
    problem delay.
  - Facts come from the model, the linked phone's `PhoneView`, the last `ConnectErrorKind` and `macos`.
  - Add `Request::OpenLocalNetworkSettings` (macOS: `/usr/bin/open` with the fixed address
    `x-apple.systempreferences:com.apple.preference.security?Privacy_LocalNetwork`; nothing elsewhere), the way
    `OpenScreenSettings` works.
  - Verify: one unit test per rule and the priority between rules:
    - needs_pair beats everything;
    - `NoRoute` to 192.168.1.108 on macOS gives `local_network`;
    - `NoRoute` on Windows does not;
    - `NoRoute` to 8.8.8.8 does not;
    - bridge off with adb gives `bridge_off` + `phone_start`;
    - nothing seen gives `phone_not_seen` + `connect`;
    - under 3 s gives `None`.
- [x] 4.7 Install toast and next step (D8).
  - After `install`, the toast says "installed and running, it connects by itself" when the phone's key is
    linked to a paired agent, and "… press Pair a new computer on the phone, then Pair here" otherwise. Both
    texts are page keys in en and ru, passed as `{kind, key, args}` (a toast-by-key helper that the page
    translates).
  - Verify: a unit test for the choice between the two keys.
  - Run `cargo test -p hubbridge-desktop` and `cargo clippy -p hubbridge-desktop --all-targets -- -D warnings`.
    Both must pass.
- [x] 4.8 Docs: `docs/ARCHITECTURE.md` "Desktop window".
  - Add a paragraph on the phone as the target, the path order, `agent_phones`, the pairing rule, the wake, the
    automatic start and the advice keys.
  - Verify: the paragraph names `agent_phones`, `advise` and the 3-close rule, and
    `cargo test -p hubbridge-desktop` still passes.

## 5. Window page: the cause sentence, one button, the idle panel (stage 1)

- [x] 5.1 In `ui/index.html` `renderConn()`, for `connecting` / `reconnecting` / `needs_pair`:
  - show `t("adv_" + c.advice.key, args)` as the main line;
  - show one button by `c.advice.action`: `connect` → "Try now", `phone_start` → "Start on phone",
    `install` → "Install app", `local_network` → "Open Local Network settings", `pair` → "Pair";
  - put `c.detail` in a `<details>` "Details" (selectable text);
  - keep Cancel.

  The top bar is unchanged. Add the request mapping in the click handler (`phone_start`,
  `open_local_network`), and keep `put()` focus behavior.
  - Verify: `cargo test -p hubbridge-desktop` (translation-key, contrast, `put()` focus-host and no-`ipc`
    tests) passes.
- [x] 5.2 Texts in en and ru, in the `I18N` blocks.
  - Advice keys: `adv_phone_not_seen`, `adv_phone_answers_fails`, `adv_bridge_not_running`, `adv_bridge_off`,
    `adv_not_installed`, `adv_local_network`, `adv_pairing_lost`, `adv_app_too_old`, `adv_app_too_new`,
    `adv_other_phone`.
  - Buttons: `tryNow`, `startOnPhone`, `openLocalNet`.
  - Card notes: `autoStarted` ("Started HubBridge on the phone"), `bridgeOff`.
  - Install toasts: `installedRunning`, `installedPair`.
  - The wording follows design.md "Target user flow". Change `s2t` to "On the phone: open HubBridge and press
    Turn on, then Pair a new computer", and `pairHelp` to "On the phone: HubBridge → Pair a new computer
    (needed once for each computer). Enter the 6-digit PIN."
  - Verify: the existing test that every `en` key has a `ru` key passes. Add a test that every key `advise` can
    return has an `adv_` text in both languages: it parses the page, like the existing guard tests.
- [x] 5.3 Idle panel for paired users.
  - When `M.agents.some(a => a.paired)`, the idle panel shows "Your phones" with each paired phone's link chip
    and Connect, instead of the three setup steps. With no paired phone the steps stay.
  - The phone card on "USB and ADB" shows `autoStarted` / `bridgeOff` notes from `PhoneView`.
  - Verify: `cargo test -p hubbridge-desktop` passes, and a dev-script render check with a fixture model
    (`HUBBRIDGE_DEV_SCRIPT` with `window.onState({...})` in a block) shows "Your phones" and no `.steps`
    element. Read the result back through `window.ipc.postMessage` (memory: values land in stderr as `bad
    message from the window`).
- [x] 5.4 Simulator check of the whole stage-1 window path without a phone.
  - Run `hubbridge-agent-sim --pin 123456 --listen 0.0.0.0:<free port>` with a scratch `HUBBRIDGE_HOME` /
    `--state-dir`, pair the dev window (`cargo run -p hubbridge-desktop` with that `HUBBRIDGE_HOME`), stop the
    sim, wait 10 s, start it again on the same port.
  - Verify by dev-script reads: the state goes "reconnecting" with `advice.key = phone_not_seen` after ≥ 3 s,
    then "connected" within 2 s of the sim's mDNS announcement, and never `needs_pair`. Record the timings in
    the task note.
  - Note (2026-11-30, sim announced as `SimPhone54` on this Mac, port 47811, scratch dirs):
    - First run, before the mDNS fix: the advice was `phone_answers_fails` (the stopped sim stayed in the
      mDNS cache) and the reconnect waited for the backoff, 5.0 s (10 s down) and 10.0 s (25 s down) after
      the sim was back. mdns-sd reports nothing for an announcement identical to a cached record.
    - With `Browser::verify` (design.md D10): down 10 s: `phone_not_seen` 3.0 s after the stop, connected
      1.00 s after the sim was listening and announcing. Down 30 s: `phone_not_seen` after 3.0 s, connected
      0.78 s after. `needs_pair` never appeared.

## 6. Stage 1 on the real phone

- [x] 6.1 Install the stage-1 debug build on the phone.
  - Run `hubbridge phone-start --serial 192.168.1.108:5555` (non-automatic) and
    `hubbridge phone-status --serial 192.168.1.108:5555`.
  - Then run `adb -s 192.168.1.108:5555 shell am start -n com.demoz.hubbridge/.ControlActivity --ez on false`
    and status again, then turn it back on.
  - Verify:
    - status shows `running=true`, then `on=false, running=false`, then running again;
    - `adb shell content query` works from adb;
    - the manifest guard holds (no other app is available to try it): `dumpsys package com.demoz.hubbridge`
      shows `permission=android.permission.DUMP` on both the activity and the provider.
  - If `am start` of the guarded activity is refused for shell on this phone, stop and switch to D4's fallback
    after asking Roman.
  - Note (2026-11-30, SM-G970F, over `192.168.1.108:5555`): same signing certificate, `adb install -r`
    succeeded. Before it: app 0.2.0 with the bridge running, `adb_wifi_enabled=1`, `service.adb.tcp.port=5555`,
    `persist.adb.tcp.port` empty. After the install, with no saved choice: `on=false, running=false`.
    `phone-start`: `running=true` within 1 s and `discover` found the phone. `--ez on false`: `on=false,
    running=false`, no service record; an automatic start then left it off. A non-automatic start: running
    again. A `content insert` on the provider is refused. `cmd package resolve-activity` shows
    `permission=android.permission.DUMP` on `ControlActivity`. This phone's `dumpsys package` prints no
    permission for either component, so the provider's guard is shown by the manifest of the installed APK
    (same SHA-256 as the build checked with `aapt2`: `readPermission` DUMP).
- [ ] 6.2 Reboot. **[Roman]** reboots the phone with the bridge on and unlocks it; the dev or packaged stage-1
  window is running.
  - Verify, with timestamps:
    - the bridge notification appears within 30 s of the unlock;
    - `hubbridge discover` finds the phone (R11);
    - the window connects without a click within 15 s after the bridge starts;
    - there is no resume notification left.
  - Record whether wireless debugging stayed on (R9) and the timings in `design.md` "Root causes".
- [ ] 6.3 Off stays off.
  - **[Roman]** presses Stop in the phone notification, then reboots and unlocks.
  - Verify: no bridge notification after the boot; the window shows `adv_bridge_off` (if adb has the phone) or
    `adv_phone_not_seen`, and does not turn the bridge on by itself.
  - **[Roman]** presses "Start on phone" in the window (or Turn on on the phone). Verify the window connects.
- [x] 6.4 Update and kill.
  - Install the build again from the window's "Install app" (or `hubbridge install-apk`) while connected.
  - Then run `adb -s 192.168.1.108:5555 shell am kill com.demoz.hubbridge` (or `am crash`).
  - Verify:
    - after the install the bridge runs again within 10 s and the window reconnects with no pairing and no
      press on the phone;
    - after the kill the service comes back (sticky) or the window's automatic start brings it back within
      75 s, and the card shows `autoStarted` when that happened.
  - Note (2026-11-30, SM-G970F, the stage-1 dev window with the real pairing, Wi-Fi session; times from the
    drop or the end of the install):
    - the window's "Install app" while connected: reconnected 2.2 s after the drop, toast `installedRunning`;
    - `adb install -r` alone (only `MY_PACKAGE_REPLACED` can start it): bridge running 3.8 s after the
      install finished, window connected by 2.2 s;
    - `am crash`: connected again 2.5 s later (sticky restart; no automatic start was involved);
    - `am force-stop` (no sticky restart): the window's automatic start, connected 7.2 s and 8.3 s later
      (two runs), the card showing `autoStarted`.
    No run asked for pairing, and nothing was pressed on the phone. Also seen (not a substitute for 6.3,
    which uses the notification's Stop and a reboot): after `--ez on false` the window said `bridge_off`, the
    bridge stayed off for 65 s while the window kept looking, and "Start on phone" connected. The first run
    showed `phone_not_seen` for 5 s there, because a bridge state read by the automatic start outlived the
    session; fixed (states are dropped when a session ends) and checked in a second run.
- [ ] 6.5 Wi-Fi blink and Local Network.
  - **[Roman]** turns the phone's Wi-Fi off for 20 s and on again during a Wi-Fi session. Verify the window
    reconnects without "needs pairing".
  - If 1.1 found Local Network off: **[Roman]** keeps it off and starts the window. Verify the window shows
    `adv_local_network`, and the button opens that settings page. Then **[Roman]** turns it on, quits and reopens
    the window; verify it connects.
  - Record in `docs/LIMITATIONS.md` §5 what macOS did.
- [ ] 6.6 Write down in `docs/LIMITATIONS.md` what stage 1 proved and what it leaves:
  - §2: the bridge starts after the first unlock, not before;
  - §2: a Samsung "Battery → Unrestricted" note if 6.2–6.4 showed kills;
  - §3: ADB over Wi-Fi after a reboot, per 1.2 and 6.2.
  - Verify: the sections name the measured facts with the date.

## 7. Phone screen and notification (stage 2)

- [x] 7.1 Add `PhoneStatus.kt` (pure): `of(on, running, lan, wifi, computers: List<String>, paired:
  List<String>, pairing: Boolean, error: ErrorKind?) -> Status(key, args)`, covering the spec's scenarios (on +
  connected, on + waiting for named paired computers, on + nothing paired, off, error port busy, pairing PIN,
  Wi-Fi off in LAN mode).
  - Verify: `PhoneStatusTest` passes (`./gradlew testDebugUnitTest`).
- [x] 7.2 Move every user-visible text of `MainActivity`, `BridgeService` (notification titles, texts, the
  Stop action, the channel names) and `BootReceiver` into `res/values/strings.xml`, and add
  `res/values-ru/strings.xml` with every key.
  - Verify: a JVM test (or a Gradle `lint` check with `MissingTranslation` as an error) shows that every key in
    `values` exists in `values-ru`; `./gradlew lintDebug` has no `MissingTranslation`.
- [x] 7.3 Rebuild the `MainActivity` layout (D11).
  - Contents: the status sentence from `PhoneStatus`; one main button, Turn on / Turn off; a secondary
    "Connection" row with the two modes (changing it while on restarts the agent in the new mode and saves it);
    "Pair a new computer" with "Needed once for each computer" under it; the PIN view; the Wi-Fi-off line; the
    battery line with "Allow in background" (`REQUEST_IGNORE_BATTERY_OPTIMIZATIONS` in the manifest,
    `Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS` with `package:com.demoz.hubbridge`, shown only while
    `!isIgnoringBatteryOptimizations`); the USB devices and the paired computers with Forget.
  - Verify: `./gradlew assembleDebug lintDebug` is clean.
  - Note: `lintDebug` failed before this change on the manifest theme (`DeviceDefault.DayNight` needs API 29,
    `minSdk` is 26); fixed with `AppTheme` in `values` and `values-v29`. Result: 0 errors, 8 warnings in code and
    settings this task did not write. Also added under "Connection": the phone's address in Wi-Fi/LAN mode, for
    "Connect by IP address" where discovery is blocked.
- [x] 7.4 Notification wording, from `PhoneStatus`: "Connected to MacBook Pro" / "Waiting for MacBook Pro" /
  "Pairing PIN: 123456" / "Showing MacBook Pro's screen on HDMI Screen", with the mode and the USB device count
  as the content text, and "Turn off" as the action.
  - Verify: `PhoneStatusTest` covers the notification title choice.
- [ ] 7.5 **[Roman]**, stage 2 on the phone.
  - Install the stage-2 debug build. **[Roman]** looks at the phone screen in each state (off; on and waiting;
    connected; pairing; Wi-Fi off) with the phone in Russian and then in English, and presses "Allow in
    background" once if the line shows.
  - Verify Roman's reading: one sentence, one main button, Russian texts, and the battery line gone after
    allowing.
  - Record any wording he wants changed and apply it, keeping en and ru equal.

## 8. adb hardening from UniversalKM (stage 3)

- [x] 8.1 Disclaimed adb server on macOS (D12).
  - `adb::ensure_server()`: probe `127.0.0.1:<ANDROID_ADB_SERVER_PORT|5037>` (300 ms), cached for 2 s. When
    nothing listens on macOS, `posix_spawn` `adb start-server` with
    `responsibility_spawnattrs_setdisclaim(attr, 1)` from `dlsym(RTLD_DEFAULT, "responsibility_spawnattrs_setdisclaim")`
    (a plain spawn if it is missing), stdio to `/dev/null`, wait ≤ 10 s with `waitpid` polling, SIGKILL at the
    timeout.
  - Call it at the top of `adb_with_timeout`. On Windows it is a no-op. It never kills a server.
  - Verify:
    - `cargo test -p hubbridge-host` (a unit test for the port choice from the environment variable);
    - `cargo check -p hubbridge-host --target x86_64-pc-windows-msvc` (if the target is installed; CI otherwise);
    - an `#[ignore]` macOS test that runs `ensure_server` against a scratch `ANDROID_ADB_SERVER_PORT` (a free
      port, so the shared server is untouched), checks the port answers, then stops only that scratch server
      with `adb -P <port> kill-server`.
  - Note (2026-11-30): the ignored test passed with `ADB_MDNS_AUTO_CONNECT=0` for the scratch server (so that
    it attaches to no phone); the shared server kept its pid and its three transports. The Windows `cargo check`
    cannot run on this Mac (`ring` needs the MSVC toolchain): CI covers it (9.1). The code is in
    `crates/host/src/adb/server.rs`.
- [ ] 8.2 **[Roman]**, only with his OK to restart the shared adb server.
  - Run `adb kill-server`, start the stage-3 window, and allow the macOS Local Network prompt for `adb` if it
    appears. Wait for the phone's Wi-Fi transport, quit the window, then run `adb -s 192.168.1.108:5555 shell true`
    in Terminal.
  - Verify it works. Record the prompt behavior in `docs/LIMITATIONS.md` §5, replacing the "adb after quitting
    the app" bullet, and tick the ROADMAP "spawning the adb server disclaimed" item.
- [x] 8.3 Cable recovery (D13).
  - Add a pure `should_restore(now, saved_wifi: bool, usb_ready_since: Option<Instant>, has_network: bool,
    running: bool, last_check: Option<Instant>) -> bool` (10 s settle, 60 s interval).
  - In `poll_adb`, run the restore: `getprop service.adb.tcp.port` and `wifi_ip` over USB; when the port is
    5555, `adb connect` only, otherwise `enable_wifi`; update `Settings.adb_wifi` when the IP changed. Set
    `PhoneView.wifi_restoring` while it runs.
  - Verify: unit tests for each condition of `should_restore`, plus a pure `restore_action(port_prop, ip) ->
    Connect | Tcpip | Nothing` test (port "5555" → Connect, "" → Tcpip, no IP → Nothing).
- [x] 8.4 Page and texts for stage 3.
  - `wifiRestoring` note (en, ru): "Switching ADB over Wi-Fi back on through the cable…".
  - Link chips keep a ready state for 3 s after a transport goes not ready, so adbd restarts don't flash a
    warning. Do this in the controller, with a pure `debounce_links(prev, now_links, now)`.
  - Verify: unit tests of `debounce_links` (a blip under 3 s shows nothing; a drop longer than 3 s shows), and
    `cargo test -p hubbridge-desktop` passes.
- [ ] 8.5 **[Roman]**, cable recovery on the phone.
  - With ADB over Wi-Fi saved, **[Roman]** reboots the phone (with wireless debugging off if 1.2 showed it
    survives), then plugs the cable into the Mac.
  - Verify:
    - within ~15 s `adb devices` lists `192.168.1.108:5555` again;
    - the card's "plug the cable once" note goes away;
    - a second plug within a minute does not restart adbd (no transport drop in `adb devices`).

## 9. Integration checks and release notes

- [ ] 9.1 Run on this Mac:
  - `cargo fmt --all --check`;
  - `cargo clippy --workspace --all-targets -- -D warnings`;
  - `cargo test --workspace`;
  - `cargo ndk -t arm64-v8a -P 26 clippy -p hubbridge-android -p hubbridge-agent -- -D warnings`;
  - `cd android && ./gradlew testDebugUnitTest lintDebug assembleDebug`.

  Then push the branch and check that CI's Windows job and the APK job pass.
  - Verify: all are green.
  - Note (2026-11-30): the five local checks pass (364 Rust tests, 2 ignored; 33 JVM tests; lint 0 errors).
    Open: the push and CI, not run (no push in this session).
- [x] 9.2 Add release notes: an "Easier reconnecting" section in the next `docs/releases/v<version>.md`, before
  the "Install" heading so the update window shows it.
  - It explains: the phone app starts by itself after a reboot and an update, "Turn off" stays off, the window
    reconnects to the phone by any path and says what to press, and the one-time step that phones updated by
    hand need (press Turn on once).
  - Verify: `rg -n "Install|Установка" docs/releases/v<version>.md` shows these sections come after the new one.
- [ ] 9.3 **[Roman]**, the whole flow on the packaged app.
  - Build with `scripts/build-macos.sh --skip-tests` (the `.dmg` step may fail locally; the `.app` is enough).
    **[Roman]** replaces `/Applications/HubBridge.app` with it and starts it.
  - Then: install the phone app from the window, pair once, put the phone on the hub, turn the phone off for 2
    minutes and on again, unlock it.
  - Verify:
    - no click on either side after the unlock;
    - "Connected" on both sides within 45 s of the unlock;
    - every advice sentence Roman met on the way was clear to him (his words recorded in the task note).

## Workflow follow-up

- Review round (Opus, high) on the diff against both specs; findings go back to an executor, then a new
  review, up to 3 rounds.
- After review: `/opsx:archive easy-connect`. Archive `mac-screen-to-monitor` first or together with it, since
  this branch is stacked on it.
