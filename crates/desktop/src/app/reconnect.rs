//! The window's side of finding the phone again (the rules are in `phone.rs`): the link
//! between a paired phone and its adb identity, the cause sentence, starting the phone app
//! over adb and waking the connection loop.

use std::collections::HashMap;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use hubbridge_host::ConnectErrorKind;
use hubbridge_host::adb::{self, AdbDevice, BridgeState, StartOutcome};
use hubbridge_host::install::InstallReport;
use hubbridge_host::lan;
use serde_json::json;

use super::phone::{self, AdbPhone, Facts, HeldLink, RestoreAction};
use super::{App, Model, PhoneView, Target, lock, now_ms, short};

/// Why the target is not connected, for the cause sentence.
#[derive(Debug, Default)]
pub(super) struct Down {
    pub since: Option<Instant>,
    pub error: Option<ConnectErrorKind>,
}

/// Kept between adb polls so that a transport that drops for a moment shows no warning.
#[derive(Debug, Default)]
pub(super) struct LinkMemory {
    /// The phone of each transport serial, and when adb last listed that serial.
    transports: HashMap<String, (String, Instant)>,
    /// The links that were ready lately, by phone key.
    held: HashMap<String, Vec<HeldLink>>,
}

/// The state of restoring one phone's ADB over Wi-Fi.
#[derive(Debug, Default)]
pub(super) struct Restore {
    usb_ready_since: Option<Instant>,
    last_check: Option<Instant>,
    running: bool,
}

/// What adb said about a phone's bridge, and what the window did about it.
#[derive(Debug, Default)]
pub(super) struct BridgeCheck {
    state: Option<BridgeState>,
    checked: Option<Instant>,
    last_auto: Option<Instant>,
    auto_started_ms: Option<u64>,
    in_flight: bool,
}

fn state_name(state: &BridgeState) -> &'static str {
    match state {
        BridgeState::Running => "running",
        BridgeState::Off => "off",
        BridgeState::Stopped(_) => "stopped",
        BridgeState::Unknown => "unknown",
    }
}

/// The states in which the window looks for its phone and has none.
fn looking(state: &str) -> bool {
    matches!(state, "connecting" | "reconnecting")
}

/// The adb phone that is the target: the one linked to the paired phone, or the one that has
/// the adb transport the user picked.
fn target_phone<'a>(
    target: &Target,
    linked: &std::collections::BTreeMap<String, String>,
    phones: &'a [PhoneView],
) -> Option<&'a PhoneView> {
    match target {
        Target::Agent(id) => {
            let key = linked.get(id)?;
            phones.iter().find(|p| &p.key == key)
        }
        Target::Adb(serial) => phones.iter().find(|p| p.transports.iter().any(|t| &t.serial == serial)),
        Target::Addr(_) => None,
    }
}

/// Whether a failed attempt may mean that the phone is not there any more. An answer in
/// the HubBridge protocol proves it is.
fn nobody_answered(kind: &ConnectErrorKind) -> bool {
    use ConnectErrorKind as Kind;
    matches!(
        kind,
        Kind::Refused | Kind::TimedOut | Kind::NoRoute(_) | Kind::ForwardEmpty | Kind::Other
    )
}

/// The toast after an install: what is left for the user to do.
fn install_toast_key(bridge_started: bool, paired_with_phone: bool) -> &'static str {
    match (bridge_started, paired_with_phone) {
        (false, _) => "installedOpen",
        (true, true) => "installedRunning",
        (true, false) => "installedPair",
    }
}

const LOCAL_NETWORK_SETTINGS: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_LocalNetwork";

fn local_network_settings_command() -> Command {
    let mut command = Command::new("/usr/bin/open");
    command.arg(LOCAL_NETWORK_SETTINGS);
    command
}

impl App {
    /// A toast the page translates.
    pub(super) fn toast_key(&self, kind: &str, key: &str, args: serde_json::Value) {
        let toast = json!({ "key": key, "args": args });
        (self.push)(format!("window.onToast&&window.onToast({kind:?},{toast});"));
    }

    // --- brief drops ---------------------------------------------------------------------

    /// Which phone each serial in adb's list belonged to when it was last ready.
    pub(super) fn remember_transports(&self, list: &[AdbDevice]) -> HashMap<String, String> {
        let now = Instant::now();
        let facts = lock(&self.facts);
        let mut memory = lock(&self.link_memory);
        for d in list {
            match facts.get(&d.serial).and_then(|f| f.phone_serial.clone()) {
                Some(phone) => {
                    memory.transports.insert(d.serial.clone(), (phone, now));
                }
                None => {
                    if let Some(known) = memory.transports.get_mut(&d.serial) {
                        known.1 = now;
                    }
                }
            }
        }
        memory
            .transports
            .retain(|_, (_, listed)| now.duration_since(*listed) < phone::LINK_GRACE);
        memory
            .transports
            .iter()
            .map(|(serial, (phone, _))| (serial.clone(), phone.clone()))
            .collect()
    }

    /// Hold the link chips for a moment; actions keep using what is ready now.
    pub(super) fn hold_links(&self, phones: &mut [PhoneView]) {
        let now = Instant::now();
        let mut memory = lock(&self.link_memory);
        let mut held = HashMap::new();
        for p in phones {
            let before = memory.held.get(&p.key).map_or(&[][..], Vec::as_slice);
            let (shown, keep) = phone::debounce_links(before, &p.links, now);
            p.links = shown;
            held.insert(p.key.clone(), keep);
        }
        memory.held = held;
    }

    // --- ADB over Wi-Fi back over the cable ----------------------------------------------

    /// After a reboot adbd no longer listens on the network: with the cable in, it is
    /// switched back without the user pressing anything.
    pub(super) fn restore_wifi_over_cable(self: &Arc<Self>, phones: &mut [PhoneView]) {
        let now = Instant::now();
        let saved = lock(&self.settings).adb_wifi.clone();
        let mut restores = lock(&self.restores);
        // A phone that left adb's list is no longer on the cable.
        for (key, r) in restores.iter_mut() {
            if !phones.iter().any(|p| &p.key == key) {
                r.usb_ready_since = None;
            }
        }
        for p in phones {
            let ready = |network: bool| {
                p.transports
                    .iter()
                    .find(|t| t.network == network && t.state == "device")
            };
            let usb = ready(false).map(|t| t.serial.clone());
            let has_network = ready(true).is_some();
            let r = restores.entry(p.key.clone()).or_default();
            r.usb_ready_since = usb.as_ref().map(|_| r.usb_ready_since.unwrap_or(now));
            let due = phone::should_restore(
                now,
                saved.contains_key(&p.key),
                r.usb_ready_since,
                has_network,
                r.running,
                r.last_check,
            );
            if let Some(serial) = usb.filter(|_| due) {
                r.running = true;
                r.last_check = Some(now);
                let me = Arc::clone(self);
                let key = p.key.clone();
                self.rt.spawn(async move {
                    me.restore_wifi(&key, &serial).await;
                    if let Some(r) = lock(&me.restores).get_mut(&key) {
                        r.running = false;
                    }
                });
            }
            p.wifi_restoring = r.running;
        }
    }

    async fn restore_wifi(&self, key: &str, usb_serial: &str) {
        // Asked first, so that a listening adbd is not restarted. Without an answer nothing
        // is done.
        let port = adb::adb_with_timeout(
            Some(usb_serial),
            &["shell", "getprop", "service.adb.tcp.port"],
            Duration::from_secs(5),
        )
        .await;
        let Ok(port) = port else { return };
        let ip = adb::wifi_ip(usb_serial).await.ok();
        let restored = match phone::restore_action(&port, ip) {
            RestoreAction::Connect(ip) => {
                let addr = format!("{ip}:{}", adb::TCPIP_PORT);
                adb::connect(&addr).await.map(|()| addr)
            }
            RestoreAction::Tcpip => adb::enable_wifi(usb_serial).await,
            RestoreAction::Nothing => return,
        };
        match restored {
            Ok(addr) => {
                lock(&self.refused).remove(&addr);
                let mut s = lock(&self.settings);
                // Only while it is still wanted; the address may be a new one.
                if let Some(saved) = s.adb_wifi.get_mut(key)
                    && *saved != addr
                {
                    *saved = addr;
                    s.save();
                }
            }
            Err(e) => tracing::warn!("ADB over Wi-Fi back over the cable: {e:#}"),
        }
    }

    // --- which phone ---------------------------------------------------------------------

    fn phone_of_target(&self, target: &Target, phones: &[PhoneView]) -> Option<PhoneView> {
        target_phone(target, &lock(&self.settings).agent_phones, phones).cloned()
    }

    /// The target's adb phone, from what the page shows now.
    fn current_phone(&self) -> Option<PhoneView> {
        let m = lock(&self.model);
        self.phone_of_target(m.conn.target.as_ref()?, &m.adb.phones)
    }

    /// The adb transport to use for the paired phone `agent_id`, when adb has a ready one.
    pub(super) fn linked_serial(&self, agent_id: &str) -> Option<String> {
        let m = lock(&self.model);
        self.phone_of_target(&Target::Agent(agent_id.to_string()), &m.adb.phones)?
            .action_serial
    }

    /// `ro.serialno` of a transport.
    pub(super) async fn phone_serial_of(&self, serial: &str) -> Option<String> {
        let known = lock(&self.facts).get(serial).and_then(|f| f.phone_serial.clone());
        match known {
            Some(s) => Some(s),
            None => adb::phone_serial(serial).await,
        }
    }

    /// A session through an adb transport proves which adb phone the paired phone is.
    pub(super) async fn link_adb_phone(&self, agent_id: &str, serial: &str) {
        if let Some(phone) = self.phone_serial_of(serial).await {
            let mut s = lock(&self.settings);
            if s.agent_phones.get(agent_id) != Some(&phone) {
                s.agent_phones.insert(agent_id.to_string(), phone);
                s.save();
            }
        }
    }

    /// Link the paired phones to adb network transports at their Wi-Fi addresses. A link
    /// learned from a session is never replaced by this guess.
    pub(super) fn link_by_address(&self, phones: &[PhoneView]) {
        let agents: Vec<(String, Vec<std::net::SocketAddr>)> = lock(&self.model)
            .agents
            .iter()
            .filter(|a| a.paired)
            .map(|a| {
                let addrs = a.addrs.iter().filter_map(|a| a.parse().ok()).collect();
                (a.agent_id.clone(), addrs)
            })
            .collect();
        let mut s = lock(&self.settings);
        let mut learned = false;
        for (id, addrs) in agents {
            if s.agent_phones.contains_key(&id) {
                continue;
            }
            if let Some(key) = addrs.iter().find_map(|a| phone::phone_for_agent(a.ip(), phones)) {
                s.agent_phones.insert(id, key);
                learned = true;
            }
        }
        if learned {
            s.save();
        }
    }

    // --- the cause sentence --------------------------------------------------------------

    /// Fill in `conn.advice` and `conn.detail`; part of every model change.
    pub(super) fn apply_advice(&self, m: &mut Model) {
        m.conn.advice = None;
        m.conn.detail = None;
        m.conn.phone = m
            .conn
            .target
            .as_ref()
            .and_then(|t| self.phone_of_target(t, &m.adb.phones))
            .map(|p| p.key);
        let (since, error) = {
            let mut down = lock(&self.down);
            if !looking(&m.conn.state) && m.conn.state != "needs_pair" {
                *down = Down::default();
                return;
            }
            (*down.since.get_or_insert_with(Instant::now), down.error.clone())
        };
        m.conn.detail = m.conn.error.clone();
        let Some(target) = &m.conn.target else { return };
        let phone = self.phone_of_target(target, &m.adb.phones);
        // The paired phone behind the target, if there is one.
        let agent_id = match target {
            Target::Agent(id) => Some(id.clone()),
            _ => phone.as_ref().and_then(|p| {
                let s = lock(&self.settings);
                s.agent_phones
                    .iter()
                    .find(|(_, key)| **key == p.key)
                    .map(|(id, _)| id.clone())
            }),
        };
        let agent = agent_id.and_then(|id| m.agents.iter().find(|a| a.agent_id == id));
        let adb = phone.and_then(|p| {
            let serial = p.action_serial?;
            let bridge = lock(&self.checks).get(&p.key).and_then(|c| c.state.clone());
            Some(AdbPhone {
                installed: p.app_version.is_some(),
                key: p.key,
                serial,
                bridge,
            })
        });
        // Asked of the system only for the one rule that needs it.
        let ifaces = match error {
            Some(ConnectErrorKind::NoRoute(_)) => lan::local_ifaces(),
            _ => Vec::new(),
        };
        let name = agent
            .map(|a| a.name.clone())
            .or_else(|| m.conn.target_label.clone())
            .unwrap_or_default();
        m.conn.advice = phone::advise(&Facts {
            state: &m.conn.state,
            down_for: since.elapsed(),
            name: &name,
            mdns_seen: agent.is_some_and(|a| a.online),
            adb,
            last_error: error.as_ref(),
            paired: agent.is_some_and(|a| a.paired),
            macos: m.macos,
            ifaces: &ifaces,
        });
    }

    /// The advice depends on how long the problem has lasted, so it can change when nothing
    /// else does.
    pub(super) async fn advice_ticker(self: Arc<Self>) {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            tick.tick().await;
            let changed = {
                let mut m = lock(&self.model);
                if !looking(&m.conn.state) {
                    continue;
                }
                let before = m.conn.advice.clone();
                self.apply_advice(&mut m);
                m.conn.advice != before
            };
            if changed {
                self.push_model();
            }
        }
    }

    // --- waking the connection loop ------------------------------------------------------

    /// mDNS reports the phone the window waits for: the next attempt starts now.
    pub(super) fn wake_if_target_seen(&self) {
        let waiting_for = {
            let m = lock(&self.model);
            match &m.conn.target {
                Some(Target::Agent(id)) if looking(&m.conn.state) => id.clone(),
                _ => return,
            }
        };
        if lock(&self.discovered).iter().any(|a| a.agent_id == waiting_for) {
            self.wake.notify_one();
        }
    }

    /// After an attempt nobody answered: is the phone's mDNS record still true?
    pub(super) fn doubt_mdns(&self, agent_id: &str, kind: &ConnectErrorKind) {
        if nobody_answered(kind)
            && let Some(browser) = lock(&self.browser).as_ref()
        {
            browser.verify(agent_id);
        }
    }

    /// adb has a ready transport of the target phone now and had none before.
    pub(super) fn target_phone_appeared(&self, m: &Model, now: &[PhoneView]) -> bool {
        let Some(target) = m.conn.target.as_ref().filter(|_| looking(&m.conn.state)) else {
            return false;
        };
        let ready = |phones: &[PhoneView]| {
            self.phone_of_target(target, phones)
                .is_some_and(|p| p.action_serial.is_some())
        };
        ready(now) && !ready(&m.adb.phones)
    }

    /// Whether the connection loop is already working on `target`.
    pub(super) fn is_current_target(&self, target: &Target) -> bool {
        let running = lock(&self.conn_task).as_ref().is_some_and(|t| !t.is_finished());
        running && lock(&self.model).conn.target.as_ref() == Some(target)
    }

    /// "Connect" or "Try now" for the current target: an attempt at once with everything
    /// reset, and over adb the phone app is started too.
    pub(super) fn retry_now(self: &Arc<Self>) {
        if !looking(&lock(&self.model).conn.state) {
            return;
        }
        self.retry_reset.store(true, Ordering::SeqCst);
        self.wake.notify_one();
        let Some(phone) = self.current_phone().filter(|p| p.app_version.is_some()) else {
            return;
        };
        let Some(serial) = phone.action_serial else { return };
        let me = Arc::clone(self);
        self.rt.spawn(async move {
            if adb::bridge_state(&serial).await == BridgeState::Running {
                return;
            }
            match adb::start_bridge(&serial, false, None).await {
                Ok(StartOutcome::Sent) => {
                    adb::wait_until_running(&serial).await;
                    me.wake.notify_one();
                }
                Ok(StartOutcome::NoControlActivity) => {}
                Err(e) => me.toast_key("err", "phoneStartFailed", json!({ "err": short(&e) })),
            }
        });
    }

    // --- the phone app over adb ----------------------------------------------------------

    pub(super) fn show_checks(&self, phones: &mut [PhoneView]) {
        let checks = lock(&self.checks);
        for p in phones {
            let check = checks.get(&p.key);
            p.bridge = check.and_then(|c| c.state.as_ref()).map(state_name);
            p.auto_started_ms = check.and_then(|c| c.auto_started_ms);
        }
    }

    /// What was read about the bridges no longer holds; when they were started stays.
    pub(super) fn forget_bridge_states(&self) {
        for check in lock(&self.checks).values_mut() {
            check.state = None;
            check.checked = None;
        }
    }

    fn set_bridge_state(&self, key: &str, state: BridgeState) {
        lock(&self.checks).entry(key.to_string()).or_default().state = Some(state);
        self.update(|m| self.show_checks(&mut m.adb.phones));
    }

    /// While the window looks for its phone and adb has it: ask whether the bridge runs,
    /// and start it when it does not. A connected window sends nothing.
    pub(super) fn consider_auto_start(self: &Arc<Self>, phones: &[PhoneView]) {
        let target = {
            let m = lock(&self.model);
            match &m.conn.target {
                Some(t) if looking(&m.conn.state) => t.clone(),
                _ => return,
            }
        };
        let waited = lock(&self.down)
            .since
            .is_some_and(|t| t.elapsed() >= phone::AUTO_START_AFTER);
        if !waited {
            return;
        }
        let Some(found) = self.phone_of_target(&target, phones) else {
            return;
        };
        let Some(serial) = found.action_serial.filter(|_| found.app_version.is_some()) else {
            return;
        };
        {
            let mut checks = lock(&self.checks);
            let check = checks.entry(found.key.clone()).or_default();
            let recent = check.checked.is_some_and(|t| t.elapsed() < phone::BRIDGE_CHECK_EVERY);
            if check.in_flight || recent {
                return;
            }
            check.in_flight = true;
            check.checked = Some(Instant::now());
        }
        let me = Arc::clone(self);
        let key = found.key;
        self.rt.spawn(async move {
            me.check_and_start(&key, &serial).await;
            if let Some(check) = lock(&me.checks).get_mut(&key) {
                check.in_flight = false;
            }
        });
    }

    async fn check_and_start(&self, key: &str, serial: &str) {
        let state = adb::bridge_state(serial).await;
        self.set_bridge_state(key, state.clone());
        // Asked again: the window may have connected, or the user pressed Disconnect.
        let since = {
            let still_looking = looking(&lock(&self.model).conn.state);
            lock(&self.down).since.filter(|_| still_looking)
        };
        {
            let mut checks = lock(&self.checks);
            let check = checks.entry(key.to_string()).or_default();
            let now = Instant::now();
            if !phone::should_auto_start(now, since, true, true, &state, check.last_auto) {
                return;
            }
            check.last_auto = Some(now);
        }
        match adb::start_bridge(serial, true, None).await {
            Ok(StartOutcome::Sent) => {}
            Ok(StartOutcome::NoControlActivity) => return,
            Err(e) => return tracing::warn!("start the phone app over adb: {e:#}"),
        }
        self.wake.notify_one();
        // A bridge the user turned off ignores the request, and the card must not claim
        // that it was started.
        if state != BridgeState::Off && adb::wait_until_running(serial).await {
            lock(&self.checks).entry(key.to_string()).or_default().auto_started_ms = Some(now_ms());
            self.set_bridge_state(key, BridgeState::Running);
            self.wake.notify_one();
        }
    }

    /// "Start on phone".
    pub(super) async fn phone_start(self: &Arc<Self>, key: String) {
        let serial = lock(&self.model)
            .adb
            .phones
            .iter()
            .find(|p| p.key == key)
            .and_then(|p| p.action_serial.clone());
        let Some(serial) = serial else {
            return self.toast_key("err", "phoneStartNoAdb", json!({}));
        };
        let busy = format!("phonestart:{key}");
        if lock(&self.model).busy.contains(&busy) {
            return;
        }
        self.set_busy(&busy, true);
        match adb::start_bridge(&serial, false, None).await {
            Ok(StartOutcome::Sent) => {
                if adb::wait_until_running(&serial).await {
                    self.set_bridge_state(&key, BridgeState::Running);
                    self.toast_key("ok", "phoneStarted", json!({}));
                } else {
                    self.toast_key("err", "phoneStartNotRunning", json!({}));
                }
            }
            // An old app: opening it is all that can be done.
            Ok(StartOutcome::NoControlActivity) => match adb::open_app(&serial).await {
                Ok(()) => self.toast_key("ok", "phoneStartOpened", json!({})),
                Err(e) => self.toast_key("err", "phoneStartFailed", json!({ "err": short(&e) })),
            },
            Err(e) => self.toast_key("err", "phoneStartFailed", json!({ "err": short(&e) })),
        }
        self.set_busy(&busy, false);
        self.wake.notify_one();
    }

    /// Says what an install leaves to do: nothing for a paired phone, pairing otherwise.
    pub(super) async fn toast_installed(&self, report: &InstallReport, phone: Option<&str>) {
        let paired = {
            let store = self.store.lock().await;
            let linked = &lock(&self.settings).agent_phones;
            phone.is_some_and(|phone| linked.iter().any(|(id, p)| p == phone && store.key_for(id).is_some()))
        };
        self.toast_key(
            "ok",
            install_toast_key(report.bridge_started, paired),
            json!({
                "v": report.version.as_deref().unwrap_or("?"),
                "device": report.device.label(),
            }),
        );
    }

    pub(super) fn open_local_network_settings(&self) {
        if !cfg!(target_os = "macos") {
            return;
        }
        match local_network_settings_command().status() {
            Ok(status) if status.success() => {}
            Ok(status) => self.toast("err", format!("Couldn't open System Settings ({status})")),
            Err(e) => self.toast("err", format!("Couldn't open System Settings: {e}")),
        }
    }
}

/// The host's test helpers, for the fake agent that closes right after its hello.
#[cfg(test)]
#[path = "../../../host/tests/common/mod.rs"]
mod common;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use hubbridge_agent::{Agent, AgentConfig};
    use hubbridge_host::store::PairedAgent;
    use hubbridge_host::{Client, Store};
    use hubbridge_link::Secret;

    use super::super::phone::{PairingGate, Verdict, attempt_kind};
    use super::super::{Request, Settings, TransportView};
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hubbridge-test-{tag}-{}", hubbridge_link::random_id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// One close after the hello (a restarting bridge) keeps the window reconnecting, and
    /// the next attempt gets in with the same key.
    #[tokio::test]
    async fn one_close_after_the_hello_does_not_ask_for_pairing() {
        let agent = Agent::new(AgentConfig {
            state_dir: temp_dir("agent"),
            name: "Test Phone".into(),
            model: "test".into(),
            os: "test".into(),
            app_version: "0".into(),
            usb_host: true,
        })
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let real = listener.local_addr().unwrap();
        let serving = agent.clone();
        tokio::spawn(async move { serving.serve(listener).await });
        let mut store = Store::load(&temp_dir("host").join("host.json")).unwrap();
        let pin = agent.start_pairing();
        Client::pair(&[real], &mut store, &pin).await.unwrap().close().await;
        let id = agent.agent_id();

        let mut gate = PairingGate::default();
        let cut = common::closes_after_hello(&id).await;
        let e = Client::connect(&[cut], &mut store).await.err().unwrap();
        let kind = attempt_kind(&e, Some(&id));
        assert_eq!(kind, ConnectErrorKind::ClosedAfterHello, "{e:#}");
        assert_eq!(gate.on_result(&kind), Verdict::Retry);

        let client = Client::connect(&[real], &mut store).await.unwrap();
        assert_eq!(client.agent_id, id);
        client.close().await;
        agent.shutdown();
    }

    /// A phone that does not know this computer, at the address of another one.
    #[tokio::test]
    async fn a_stranger_at_the_old_address_is_another_phone() {
        let stranger = Agent::new(AgentConfig {
            state_dir: temp_dir("stranger"),
            name: "Stranger".into(),
            model: "test".into(),
            os: "test".into(),
            app_version: "0".into(),
            usb_host: true,
        })
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let serving = stranger.clone();
        tokio::spawn(async move { serving.serve(listener).await });
        let mut store = Store::load(&temp_dir("host").join("host.json")).unwrap();
        store.data.agents.insert(
            "mine".into(),
            PairedAgent {
                name: "My Phone".into(),
                key: Secret::random(),
                last_addr: None,
                paired_at_ms: 0,
            },
        );
        let e = Client::connect(&[addr], &mut store).await.err().unwrap();
        assert_eq!(attempt_kind(&e, Some("mine")), ConnectErrorKind::OtherPhone, "{e:#}");
        assert_eq!(
            attempt_kind(&e, Some(&stranger.agent_id())),
            ConnectErrorKind::NotPaired,
            "{e:#}"
        );
        stranger.shutdown();
    }

    #[test]
    fn settings_keep_the_linked_phones() {
        // A file of an earlier version has no links.
        let old: Settings = serde_json::from_str(r#"{"last_target":{"kind":"adb","value":"X"}}"#).unwrap();
        assert!(old.agent_phones.is_empty());
        assert_eq!(old.last_target, Some(Target::Adb("X".into())));
        let mut s = Settings::default();
        s.agent_phones.insert("agent".into(), "R28M303RHET".into());
        let back: Settings = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }

    #[test]
    fn the_targets_adb_phone() {
        let mut phone = PhoneView::new("R28M303RHET".into());
        phone.transports.push(TransportView {
            serial: "192.168.1.108:5555".into(),
            state: "device".into(),
            network: true,
            hint: None,
        });
        let phones = [phone];
        let linked = BTreeMap::from([("agent".to_string(), "R28M303RHET".to_string())]);
        let found = |t: Target| target_phone(&t, &linked, &phones).map(|p| p.key.clone());
        assert_eq!(found(Target::Agent("agent".into())).as_deref(), Some("R28M303RHET"));
        assert_eq!(found(Target::Agent("unlinked".into())), None);
        assert_eq!(
            found(Target::Adb("192.168.1.108:5555".into())).as_deref(),
            Some("R28M303RHET")
        );
        assert_eq!(found(Target::Addr("192.168.1.108".into())), None);
    }

    #[test]
    fn only_an_unanswered_attempt_doubts_the_mdns_record() {
        assert!(nobody_answered(&ConnectErrorKind::Refused));
        assert!(nobody_answered(&ConnectErrorKind::TimedOut));
        assert!(!nobody_answered(&ConnectErrorKind::ClosedAfterHello));
        assert!(!nobody_answered(&ConnectErrorKind::NotPaired));
        assert!(!nobody_answered(&ConnectErrorKind::Version { phone_older: true }));
    }

    #[test]
    fn the_install_toast_names_the_next_step() {
        assert_eq!(install_toast_key(true, true), "installedRunning");
        assert_eq!(install_toast_key(true, false), "installedPair");
        assert_eq!(install_toast_key(false, true), "installedOpen");
    }

    #[test]
    fn phone_requests_deserialize() {
        let parse = |s: &str| serde_json::from_str::<Request>(s).unwrap();
        assert!(matches!(
            parse(r#"{"action":"phone_start","key":"R28M303RHET"}"#),
            Request::PhoneStart { key } if key == "R28M303RHET"
        ));
        // The page cannot choose what is opened.
        assert!(matches!(
            parse(r#"{"action":"open_local_network_settings","url":"file:///"}"#),
            Request::OpenLocalNetworkSettings
        ));
        let command = local_network_settings_command();
        assert_eq!(command.get_program(), "/usr/bin/open");
        assert_eq!(command.get_args().collect::<Vec<_>>(), [LOCAL_NETWORK_SETTINGS]);
    }
}
