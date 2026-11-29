//! The window's side of finding the phone again (the rules are in `phone.rs`): the link
//! between a paired phone and its adb identity, the cause sentence, starting the phone app
//! over adb and waking the connection loop.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use hubbridge_host::adb::{self, AdbDevice, BridgeState, StartOutcome};
use hubbridge_host::client::ConnectError;
use hubbridge_host::install::InstallReport;
use hubbridge_host::lan;
use hubbridge_host::{Client, ConnectErrorKind, Store};
use serde_json::json;

use super::phone::{self, AdbPhone, Facts, HeldLink, Judged, OtherPhone, RestoreAction};
use super::{App, Model, PhoneView, Target, lock, now_ms, short};

/// Why the target is not connected, for the cause sentence.
#[derive(Debug, Default)]
pub(super) struct Down {
    pub since: Option<Instant>,
    pub error: Option<ConnectErrorKind>,
    /// Where a phone this computer is not paired with answered instead of the target.
    pub stranger: Option<SocketAddr>,
}

/// The addresses of one attempt, tried in this order.
#[derive(Debug, Default)]
pub(super) struct Paths {
    pub direct: Vec<SocketAddr>,
    /// A forward through the adb phone linked to the target.
    pub forward: Option<SocketAddr>,
}

impl Paths {
    pub fn all(&self) -> Vec<SocketAddr> {
        self.direct.iter().copied().chain(self.forward).collect()
    }
}

/// A failed attempt.
#[derive(Debug)]
pub(super) struct Failed {
    pub error: anyhow::Error,
    pub judged: Judged,
    /// The address that answered, if one did.
    pub answered_at: Option<SocketAddr>,
}

async fn judged(
    store: &tokio::sync::Mutex<Store>,
    error: anyhow::Error,
    target_id: Option<&str>,
    via_forward: bool,
    answered_at: Option<SocketAddr>,
) -> Failed {
    let store = store.lock().await;
    let judged = phone::judge(&error, target_id, via_forward, |id| store.key_for(id).is_some());
    Failed {
        error,
        judged,
        answered_at,
    }
}

/// A session with the target through these addresses; another phone's is closed.
async fn connect_to(
    store: &tokio::sync::Mutex<Store>,
    addrs: &[SocketAddr],
    target_id: Option<&str>,
) -> anyhow::Result<Client> {
    let client = {
        let mut store = store.lock().await;
        Client::connect(addrs, &mut store).await?
    };
    if target_id.is_some_and(|id| id != client.agent_id) {
        let addr = client.addr;
        client.close().await;
        return Err(OtherPhone { addr }.into());
    }
    Ok(client)
}

/// One attempt. The first network address that answers ends the network part; the forward
/// follows when none answers, and also when the one that answered is another phone: the
/// target's old address may be someone else's by now, or its app may have been reinstalled,
/// which only its own forward can tell.
pub(super) async fn connect_paths(
    store: &tokio::sync::Mutex<Store>,
    paths: &Paths,
    target_id: Option<&str>,
) -> Result<Client, Failed> {
    let mut unreached = Vec::new();
    let mut another = None;
    // One at a time, to know which one answered.
    for &addr in &paths.direct {
        let error = match connect_to(store, &[addr], target_id).await {
            Ok(client) => return Ok(client),
            Err(e) => e,
        };
        match error.downcast::<ConnectError>() {
            Ok(e) => unreached.extend(e.attempts),
            Err(e) => {
                let failed = judged(store, e, target_id, false, Some(addr)).await;
                if failed.judged.kind != ConnectErrorKind::OtherPhone {
                    return Err(failed);
                }
                another = Some(failed);
                break;
            }
        }
    }
    if let Some(forward) = paths.forward {
        let error = match connect_to(store, &[forward], target_id).await {
            Ok(client) => return Ok(client),
            Err(e) => e,
        };
        match error.downcast::<ConnectError>() {
            Ok(e) => unreached.extend(e.attempts),
            Err(e) => return Err(judged(store, e, target_id, true, Some(forward)).await),
        }
    }
    match another {
        Some(failed) => Err(failed),
        None => {
            let error = ConnectError { attempts: unreached }.into();
            Err(judged(store, error, target_id, false, None).await)
        }
    }
}

/// What a target saved as an adb transport becomes at start-up. 0.1.0 saved the transport,
/// and a reboot removes or renames it. A transport that is ready is kept: it works, and its
/// first session turns it into the phone. Otherwise it becomes the phone linked to it, or
/// the only paired one. With several paired phones and no link there is no telling which it
/// was: `None`, no automatic connect, and the idle panel offers each of them.
fn saved_target(saved: Target, ready: bool, linked: Option<String>, paired: &[String]) -> Option<Target> {
    if !matches!(saved, Target::Adb(_)) || ready {
        return Some(saved);
    }
    match (linked, paired) {
        (Some(id), _) => Some(Target::Agent(id)),
        (None, []) => Some(saved),
        (None, [only]) => Some(Target::Agent(only.clone())),
        (None, _) => None,
    }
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
    /// An automatic start was already sent to the bridge seen turned off.
    asked_while_off: bool,
}

impl BridgeCheck {
    /// Whether to send an automatic start now; remembers that one is sent.
    fn take_auto_start(&mut self, now: Instant, down_since: Option<Instant>, state: &BridgeState) -> bool {
        // "Unknown" shows no other state: what was seen last still holds.
        if matches!(state, BridgeState::Running | BridgeState::Stopped(_)) {
            self.asked_while_off = false;
        }
        let due = phone::should_auto_start(now, down_since, true, true, state, self.last_auto, self.asked_while_off);
        if due {
            self.last_auto = Some(now);
            self.asked_while_off = *state == BridgeState::Off;
        }
        due
    }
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

    pub(super) async fn migrate_saved(&self, saved: Target) -> Option<Target> {
        let Target::Adb(serial) = &saved else {
            return Some(saved);
        };
        let serial = serial.clone();
        let paired: Vec<String> = self.store.lock().await.data.agents.keys().cloned().collect();
        let ready = lock(&self.model)
            .adb
            .phones
            .iter()
            .any(|p| p.transports.iter().any(|t| t.serial == serial && t.state == "device"));
        // A cable's serial is the phone's `ro.serialno` itself.
        let phone = lock(&self.facts)
            .get(&serial)
            .and_then(|f| f.phone_serial.clone())
            .unwrap_or_else(|| serial.clone());
        let linked = lock(&self.settings)
            .agent_phones
            .iter()
            .find(|(id, key)| **key == phone && paired.contains(id))
            .map(|(id, _)| id.clone());
        let target = saved_target(saved, ready, linked, &paired);
        // A cable keeps its serial, so adb stays a way to this phone.
        if let Some(Target::Agent(id)) = &target
            && !adb::is_network_serial(&serial)
        {
            let mut s = lock(&self.settings);
            if !s.agent_phones.contains_key(id) {
                s.agent_phones.insert(id.clone(), serial);
                s.save();
            }
        }
        target
    }

    /// Pairing through the forward of `old`'s phone shows that this phone is `new` now.
    pub(super) fn move_link(&self, old: &str, new: &str) {
        if old == new {
            return;
        }
        let mut s = lock(&self.settings);
        if let Some(phone) = s.agent_phones.remove(old) {
            s.agent_phones.insert(new.to_string(), phone);
            s.save();
        }
    }

    /// A failure before any address was tried.
    pub(super) async fn judge_failure(&self, error: anyhow::Error, target_id: Option<&str>) -> Failed {
        judged(&self.store, error, target_id, false, None).await
    }

    /// Keep what the cause sentence needs, and drop a link the attempt showed to be wrong.
    pub(super) fn note_failure(&self, target_id: Option<&str>, failed: Failed) {
        if failed.judged.wrong_link
            && let Some(id) = target_id
        {
            let mut s = lock(&self.settings);
            if s.agent_phones.remove(id).is_some() {
                s.save();
            }
        }
        let mut down = lock(&self.down);
        down.stranger = failed.answered_at.filter(|_| failed.judged.stranger);
        down.error = Some(failed.judged.kind);
    }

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

    /// Link the paired phones to adb network transports at their current Wi-Fi addresses:
    /// those mDNS gives now, and that of a live Wi-Fi session (for networks that block
    /// mDNS). Never a saved one, which may be another phone's by now. A link that exists is
    /// never replaced by this guess.
    pub(super) fn link_by_address(&self, phones: &[PhoneView]) {
        let agents: Vec<(String, Vec<SocketAddr>)> = {
            let m = lock(&self.model);
            let live = m
                .conn
                .agent_id
                .clone()
                .zip(m.conn.addr.as_deref().and_then(|a| a.parse().ok()))
                .filter(|_| m.conn.state == "connected" && m.conn.via.as_deref() == Some("wifi"))
                .map(|(id, addr)| (id, vec![addr]));
            m.agents
                .iter()
                .filter(|a| a.paired && a.online)
                .map(|a| {
                    let addrs = a.addrs.iter().filter_map(|a| a.parse().ok()).collect();
                    (a.agent_id.clone(), addrs)
                })
                .chain(live)
                .collect()
        };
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
        let (since, error, stranger) = {
            let mut down = lock(&self.down);
            if !looking(&m.conn.state) && m.conn.state != "needs_pair" {
                *down = Down::default();
                return;
            }
            let since = *down.since.get_or_insert_with(Instant::now);
            (since, down.error.clone(), down.stranger)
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
            stranger,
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
        // Said at once: an attempt that is still under way may take seconds to end.
        self.update(|m| {
            if looking(&m.conn.state) {
                m.conn.state = "connecting".into();
            }
        });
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
            check.asked_while_off = false;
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
            if !check.take_auto_start(Instant::now(), since, &state) {
                return;
            }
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

    use std::sync::Mutex;

    use hubbridge_agent::{Agent, AgentConfig};
    use hubbridge_host::discovery::DiscoveredAgent;
    use hubbridge_host::store::PairedAgent;
    use hubbridge_link::Secret;

    use super::super::phone::{PairingGate, Verdict};
    use super::super::{AgentLink, AgentView, PhoneFacts, Request, Settings, TransportView};
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hubbridge-test-{tag}-{}", hubbridge_link::random_id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// An agent in this process, listening on loopback.
    async fn phone_app(tag: &str) -> (Agent, SocketAddr) {
        let agent = Agent::new(AgentConfig {
            state_dir: temp_dir(tag),
            name: tag.into(),
            model: "test".into(),
            os: "test".into(),
            app_version: "0".into(),
            usb_host: true,
        })
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let serving = agent.clone();
        tokio::spawn(async move { serving.serve(listener).await });
        (agent, addr)
    }

    async fn pair_with(store: &mut Store, agent: &Agent, addr: SocketAddr) -> String {
        let pin = agent.start_pairing();
        Client::pair(&[addr], store, &pin).await.unwrap().close().await;
        agent.agent_id()
    }

    fn scratch_store() -> Store {
        Store::load(&temp_dir("host").join("host.json")).unwrap()
    }

    fn knows_nothing_of(id: &str, store: &mut Store) {
        store.data.agents.insert(
            id.into(),
            PairedAgent {
                name: "My Phone".into(),
                key: Secret::random(),
                last_addr: None,
                paired_at_ms: 0,
            },
        );
    }

    /// The states the page was sent, without repeats.
    type States = Arc<Mutex<Vec<String>>>;

    /// The controller without its watchers: no mDNS, no adb, settings in memory only.
    fn window(store: Store) -> (Arc<App>, States) {
        let states = States::default();
        let log = Arc::clone(&states);
        let push = Arc::new(move |script: String| {
            let Some(json) = script
                .strip_prefix("window.onState&&window.onState(")
                .and_then(|s| s.strip_suffix(");"))
            else {
                return;
            };
            let model: serde_json::Value = serde_json::from_str(json).unwrap();
            let state = model["conn"]["state"].as_str().unwrap().to_string();
            let mut log = lock(&log);
            if log.last() != Some(&state) {
                log.push(state);
            }
        });
        let app = App::build(
            tokio::runtime::Handle::current(),
            push,
            Arc::new(|| {}),
            store,
            Settings::default(),
        );
        (app, states)
    }

    fn announce(app: &App, id: &str, addr: SocketAddr) {
        *lock(&app.discovered) = vec![DiscoveredAgent {
            agent_id: id.into(),
            name: "Phone".into(),
            addrs: vec![addr],
            proto_version: None,
        }];
    }

    async fn until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "no {what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn state_of(app: &App) -> String {
        lock(&app.model).conn.state.clone()
    }

    /// One close after the hello (a restarting bridge) keeps the window's connection loop
    /// reconnecting, and its next attempt gets in with the same key.
    #[tokio::test]
    async fn one_close_after_the_hello_does_not_ask_for_pairing() {
        let (agent, real) = phone_app("agent").await;
        let mut store = scratch_store();
        let id = pair_with(&mut store, &agent, real).await;
        let (app, states) = window(store);

        announce(&app, &id, common::closes_after_hello(&id).await);
        app.connect(Target::Agent(id.clone()));
        until("failed attempt", || state_of(&app) == "reconnecting").await;
        assert_eq!(lock(&app.down).error, Some(ConnectErrorKind::ClosedAfterHello));
        announce(&app, &id, real);
        until("connection", || state_of(&app) == "connected").await;
        assert_eq!(*lock(&states), ["connecting", "reconnecting", "connected"]);
        app.disconnect();
        agent.shutdown();
    }

    #[tokio::test]
    async fn three_closes_in_a_row_stop_the_loop_at_needs_pairing() {
        let mut store = scratch_store();
        knows_nothing_of("mine", &mut store);
        let (app, states) = window(store);
        announce(&app, "mine", common::always_closes_after_hello("mine").await);
        app.connect(Target::Agent("mine".into()));
        until("needs pairing", || state_of(&app) == "needs_pair").await;
        assert_eq!(*lock(&states), ["connecting", "reconnecting", "needs_pair"]);
        until("end of the loop", || {
            lock(&app.conn_task).as_ref().is_some_and(|t| t.is_finished())
        })
        .await;
    }

    /// Try now while an attempt is still under way: the page hears of it at once.
    #[tokio::test]
    async fn try_now_says_it_is_trying_during_an_attempt() {
        let mut store = scratch_store();
        knows_nothing_of("mine", &mut store);
        let (app, states) = window(store);
        announce(&app, "mine", common::closes_after_hello("mine").await);
        app.connect(Target::Agent("mine".into()));
        until("failed attempt", || state_of(&app) == "reconnecting").await;
        // Accepts and never answers, so the next attempt hangs in its handshake.
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        announce(&app, "mine", silent.local_addr().unwrap());
        let _held = silent.accept().await.unwrap();
        assert_eq!(state_of(&app), "reconnecting");
        app.handle(Request::Connect {
            target: Target::Agent("mine".into()),
        });
        assert_eq!(state_of(&app), "connecting");
        // The attempt under way fails, and the one asked for starts: no "reconnecting"
        // in between.
        drop(_held);
        let _next = tokio::time::timeout(Duration::from_secs(10), silent.accept())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(*lock(&states), ["connecting", "reconnecting", "connecting"]);
        app.disconnect();
    }

    /// Pairing offered for another phone, and a wrong PIN: the window stays with its target.
    #[tokio::test]
    async fn a_failed_pairing_leaves_the_connection_loop_alone() {
        let (mine, mine_at) = phone_app("mine").await;
        let (other, other_at) = phone_app("other").await;
        let mut store = scratch_store();
        let id = pair_with(&mut store, &mine, mine_at).await;
        let (app, states) = window(store);
        announce(&app, &id, mine_at);
        app.connect(Target::Agent(id.clone()));
        until("connection", || state_of(&app) == "connected").await;
        let session = lock(&app.client).clone().unwrap();

        let pin = other.start_pairing();
        let wrong = if pin == "000000" { "000001" } else { "000000" };
        app.pair_phone(Target::Addr(other_at.to_string()), wrong.into()).await;
        app.pair_phone(Target::Addr(closed_port().await.to_string()), pin).await;
        assert_eq!(*lock(&states), ["connecting", "connected"]);
        assert_eq!(lock(&app.model).conn.target, Some(Target::Agent(id.clone())));
        assert!(app.is_current_target(&Target::Agent(id)));
        assert!(Arc::ptr_eq(&session, lock(&app.client).as_ref().unwrap()));
        assert!(!lock(&app.model).busy.contains("pair"));
        app.disconnect();

        // With no loop at work, the window offers pairing again.
        let target = Target::Addr(closed_port().await.to_string());
        app.pair_phone(target.clone(), "000000".into()).await;
        assert_eq!(state_of(&app), "needs_pair");
        assert_eq!(lock(&app.model).conn.target, Some(target));
        mine.shutdown();
        other.shutdown();
    }

    fn via(direct: &[SocketAddr], forward: Option<SocketAddr>) -> Paths {
        Paths {
            direct: direct.to_vec(),
            forward,
        }
    }

    async fn fails(store: &tokio::sync::Mutex<Store>, paths: &Paths, target: &str) -> Failed {
        match connect_paths(store, paths, Some(target)).await {
            Ok(c) => panic!("connected to {}", c.agent_id),
            Err(failed) => failed,
        }
    }

    /// Nothing listens there.
    async fn closed_port() -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap()
    }

    /// A reinstalled phone app has a new id and says "not paired". On the network that is
    /// another phone, which can be paired; through the linked phone's own forward it is the
    /// target, and the pairing is lost.
    #[tokio::test]
    async fn a_reinstalled_phone_app_asks_for_pairing() {
        let (reinstalled, addr) = phone_app("reinstalled").await;
        let mut store = scratch_store();
        knows_nothing_of("mine", &mut store);
        let store = tokio::sync::Mutex::new(store);

        let network = fails(&store, &via(&[addr], None), "mine").await;
        assert_eq!(network.judged.kind, ConnectErrorKind::OtherPhone, "{:#}", network.error);
        assert!(network.judged.stranger);
        assert_eq!(network.answered_at, Some(addr));
        assert_eq!(PairingGate::default().on_result(&network.judged.kind), Verdict::Retry);

        // The old address answers, and the forward is asked as well.
        for paths in [via(&[addr], Some(addr)), via(&[], Some(addr))] {
            let failed = fails(&store, &paths, "mine").await;
            assert_eq!(failed.judged.kind, ConnectErrorKind::NotPaired, "{:#}", failed.error);
            assert!(!failed.judged.wrong_link);
            assert_eq!(
                PairingGate::default().on_result(&failed.judged.kind),
                Verdict::NeedsPair
            );
        }
        reinstalled.shutdown();
    }

    #[tokio::test]
    async fn another_phone_at_the_old_address_does_not_hide_the_forward() {
        let (mine, mine_at) = phone_app("mine").await;
        let (other, other_at) = phone_app("other").await;
        let mut store = scratch_store();
        let id = pair_with(&mut store, &mine, mine_at).await;
        pair_with(&mut store, &other, other_at).await;
        let store = tokio::sync::Mutex::new(store);
        let client = connect_paths(&store, &via(&[other_at], Some(mine_at)), Some(&id))
            .await
            .unwrap();
        assert_eq!(client.agent_id, id);
        client.close().await;
        // With nothing behind the forward, that is what is said.
        let closes = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let empty = closes.local_addr().unwrap();
        tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            while let Ok((mut stream, _)) = closes.accept().await {
                let _ = stream.read(&mut [0; 256]).await;
            }
        });
        let failed = fails(&store, &via(&[closed_port().await], Some(empty)), &id).await;
        assert_eq!(failed.judged.kind, ConnectErrorKind::ForwardEmpty, "{:#}", failed.error);
        let failed = fails(&store, &via(&[closed_port().await], None), &id).await;
        assert_eq!(failed.judged.kind, ConnectErrorKind::Refused, "{:#}", failed.error);
        mine.shutdown();
        other.shutdown();
    }

    #[tokio::test]
    async fn a_link_whose_forward_reaches_another_paired_phone_is_dropped() {
        let (other, other_at) = phone_app("other").await;
        let mut store = scratch_store();
        pair_with(&mut store, &other, other_at).await;
        knows_nothing_of("mine", &mut store);
        let (app, _) = window(store);
        lock(&app.settings).agent_phones.insert("mine".into(), "WRONG".into());

        // Another phone on the network says nothing about the link.
        let failed = fails(&app.store, &via(&[other_at], None), "mine").await;
        app.note_failure(Some("mine"), failed);
        assert!(lock(&app.settings).agent_phones.contains_key("mine"));

        let failed = fails(&app.store, &via(&[], Some(other_at)), "mine").await;
        assert_eq!(failed.judged.kind, ConnectErrorKind::OtherPhone, "{:#}", failed.error);
        app.note_failure(Some("mine"), failed);
        assert!(!lock(&app.settings).agent_phones.contains_key("mine"));
        other.shutdown();
    }

    #[tokio::test]
    async fn a_saved_address_links_no_adb_phone() {
        let (app, _) = window(scratch_store());
        let mut phone = PhoneView::new("R28M303RHET".into());
        phone.transports.push(TransportView {
            serial: "192.168.1.108:5555".into(),
            state: "device".into(),
            network: true,
            hint: None,
        });
        let seen = |online| AgentView {
            agent_id: "agent".into(),
            name: "Phone".into(),
            addrs: vec!["192.168.1.108:47800".into()],
            online,
            paired: true,
            link: AgentLink::default(),
        };
        // Off the network the card shows the saved address, which may be anyone's by now.
        lock(&app.model).agents = vec![seen(false)];
        app.link_by_address(std::slice::from_ref(&phone));
        assert!(lock(&app.settings).agent_phones.is_empty());
        lock(&app.model).agents = vec![seen(true)];
        app.link_by_address(&[phone]);
        assert_eq!(lock(&app.settings).agent_phones["agent"], "R28M303RHET");
    }

    /// mDNS is blocked: the address of the live Wi-Fi session is a current one too.
    #[tokio::test]
    async fn a_live_wifi_session_links_the_adb_phone_at_its_address() {
        let (app, _) = window(scratch_store());
        let mut phone = PhoneView::new("R28M303RHET".into());
        phone.transports.push(TransportView {
            serial: "192.168.1.108:5555".into(),
            state: "device".into(),
            network: true,
            hint: None,
        });
        let session = |state: &str, via: &str| {
            let mut m = lock(&app.model);
            m.conn.state = state.into();
            m.conn.via = Some(via.into());
            m.conn.agent_id = Some("agent".into());
            m.conn.addr = Some("192.168.1.108:47800".into());
        };
        // The address of a session that is over, or of a forward, proves nothing now.
        for (state, via) in [("reconnecting", "wifi"), ("connected", "adb")] {
            session(state, via);
            app.link_by_address(std::slice::from_ref(&phone));
            assert!(lock(&app.settings).agent_phones.is_empty(), "{state} {via}");
        }
        session("connected", "wifi");
        app.link_by_address(&[phone]);
        assert_eq!(lock(&app.settings).agent_phones["agent"], "R28M303RHET");
    }

    #[test]
    fn a_saved_adb_transport_that_is_gone_becomes_the_phone() {
        let adb = || Target::Adb("192.168.1.108:42675".into());
        let one = ["a".to_string()];
        let two = ["a".to_string(), "b".to_string()];
        let phone = |id: &str| Some(Target::Agent(id.into()));
        assert_eq!(saved_target(adb(), false, None, &one), phone("a"));
        assert_eq!(saved_target(adb(), false, Some("b".into()), &two), phone("b"));
        // No telling which phone it was: none is picked.
        assert_eq!(saved_target(adb(), false, None, &two), None);
        // Nothing to turn it into, or it still works.
        assert_eq!(saved_target(adb(), false, None, &[]), Some(adb()));
        assert_eq!(saved_target(adb(), true, None, &two), Some(adb()));
        assert_eq!(saved_target(adb(), true, Some("a".into()), &one), Some(adb()));
        let typed = Target::Addr("phone.local".into());
        assert_eq!(saved_target(typed.clone(), false, None, &two), Some(typed));
    }

    #[tokio::test]
    async fn a_dead_adb_target_among_several_phones_stays_idle() {
        let mut store = scratch_store();
        knows_nothing_of("a", &mut store);
        knows_nothing_of("b", &mut store);
        let (app, _) = window(store);
        lock(&app.settings).last_target = Some(Target::Adb("192.168.1.108:42675".into()));
        app.auto_connect().await;
        assert_eq!(state_of(&app), "idle");
        assert!(lock(&app.conn_task).is_none());
    }

    #[tokio::test]
    async fn the_target_of_0_1_0_is_migrated_at_start_up() {
        let mut store = scratch_store();
        knows_nothing_of("a", &mut store);
        let (app, _) = window(store);
        // A cable's serial also stays the way to the phone over adb.
        let cable = Target::Adb("R28M303RHET".into());
        assert_eq!(app.migrate_saved(cable).await, Some(Target::Agent("a".into())));
        assert_eq!(lock(&app.settings).agent_phones["a"], "R28M303RHET");

        // With several paired phones, what adb knows about the transport decides.
        knows_nothing_of("b", &mut *app.store.lock().await);
        lock(&app.settings).agent_phones.insert("b".into(), "SECOND".into());
        lock(&app.facts).insert(
            "192.168.1.9:5555".into(),
            PhoneFacts {
                phone_serial: Some("SECOND".into()),
                app_version: None,
            },
        );
        let wifi = Target::Adb("192.168.1.9:5555".into());
        assert_eq!(app.migrate_saved(wifi).await, Some(Target::Agent("b".into())));
    }

    #[tokio::test]
    async fn pairing_through_the_forward_moves_the_link() {
        let (app, _) = window(scratch_store());
        lock(&app.settings)
            .agent_phones
            .insert("old".into(), "R28M303RHET".into());
        app.move_link("old", "new");
        let links = lock(&app.settings).agent_phones.clone();
        assert_eq!(links, BTreeMap::from([("new".into(), "R28M303RHET".into())]));
    }

    #[test]
    fn a_bridge_turned_off_is_asked_once() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let mut check = BridgeCheck::default();
        let mut ask = |secs, state: &BridgeState| check.take_auto_start(at(secs), Some(start), state);
        assert!(ask(5, &BridgeState::Off));
        assert!(!ask(70, &BridgeState::Off));
        assert!(!ask(700, &BridgeState::Off));
        // A failed read in between changes nothing.
        assert!(!ask(700, &BridgeState::Unknown));
        assert!(!ask(700, &BridgeState::Off));
        // Turned on again there, then killed.
        let killed = BridgeState::Stopped(String::new());
        assert!(ask(701, &killed));
        assert!(!ask(702, &killed), "once a minute");
        assert!(ask(761, &killed));
        assert!(ask(900, &BridgeState::Off));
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
