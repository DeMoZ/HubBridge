//! The rules of reaching a paired phone again, with no I/O, so that every one has a test:
//! the order of paths, when to ask for pairing, when to start the phone app over adb, why a
//! connection fails (the advice), and the wait between attempts.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use hubbridge_host::adb::{BridgeState, TCPIP_PORT};
use hubbridge_host::lan::{Iface, is_local_lan};
use hubbridge_host::{ConnectErrorKind, error_kind};
use hubbridge_link::LinkError;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::{LinkView, PhoneView, is_ip_port};

/// How long the window must have been without its phone before it asks the bridge's state
/// over adb and starts it by itself.
pub const AUTO_START_AFTER: Duration = Duration::from_secs(5);
/// At most one automatic start in this time, per phone.
pub const AUTO_START_EVERY: Duration = Duration::from_secs(60);
/// The bridge's state is read over adb at most this often, per phone.
pub const BRIDGE_CHECK_EVERY: Duration = Duration::from_secs(6);
/// A problem shorter than this gets no cause sentence.
pub const PROBLEM_DELAY: Duration = Duration::from_secs(3);
/// The cable must have been ready this long before ADB over Wi-Fi is restored through it.
pub const RESTORE_SETTLE: Duration = Duration::from_secs(10);
/// At most one such restore in this time, per phone.
pub const RESTORE_EVERY: Duration = Duration::from_secs(60);
/// A link that was ready stays shown as ready this long: adbd restarts drop transports briefly.
pub const LINK_GRACE: Duration = Duration::from_secs(3);
/// This many closes after the hello in a row mean the key is not accepted.
const CLOSES_BEFORE_PAIRING: u32 = 3;

// ---------------------------------------------------------------------------------------
// Which adb phone is which paired phone
// ---------------------------------------------------------------------------------------

/// The one phone with a ready `ip:port` transport at the paired phone's Wi-Fi address.
pub fn phone_for_agent(last_wifi_ip: IpAddr, phones: &[PhoneView]) -> Option<String> {
    let mut matching = phones.iter().filter(|p| {
        p.transports.iter().any(|t| {
            t.state == "device"
                && t.network
                && is_ip_port(&t.serial)
                && t.serial.parse::<SocketAddr>().is_ok_and(|a| a.ip() == last_wifi_ip)
        })
    });
    let first = matching.next()?;
    matching.next().is_none().then(|| first.key.clone())
}

// ---------------------------------------------------------------------------------------
// The order of paths
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathStep {
    Addr(SocketAddr),
    /// A fresh `adb forward` through this transport.
    Forward(String),
}

/// Where one attempt looks for a paired phone: its mDNS addresses (IPv4 first), then the
/// last Wi-Fi/LAN address that worked, then adb. adb comes last because a forward accepts
/// the TCP connection even when nothing listens behind it, and the first accepted
/// connection is the one used.
pub fn connect_plan(mdns: &[SocketAddr], last_addr: Option<SocketAddr>, adb: Option<&str>) -> Vec<PathStep> {
    let mut addrs = mdns.to_vec();
    addrs.sort_by_key(SocketAddr::is_ipv6);
    addrs.extend(last_addr.filter(|a| !a.ip().is_loopback()));
    let mut plan: Vec<PathStep> = Vec::new();
    for step in addrs.into_iter().map(PathStep::Addr) {
        if !plan.contains(&step) {
            plan.push(step);
        }
    }
    plan.extend(adb.map(|serial| PathStep::Forward(serial.to_string())));
    plan
}

// ---------------------------------------------------------------------------------------
// The wrong phone, and when pairing is really lost
// ---------------------------------------------------------------------------------------

/// Another phone than the target answered and let us in.
#[derive(Debug)]
pub struct OtherPhone {
    pub addr: SocketAddr,
}

impl std::fmt::Display for OtherPhone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "another phone answers at {}", self.addr)
    }
}

impl std::error::Error for OtherPhone {}

/// What a failed attempt means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Judged {
    pub kind: ConnectErrorKind,
    /// A phone this computer has no key for answered on the network instead of the target.
    pub stranger: bool,
    /// The linked phone's forward reached another phone that this computer is paired
    /// with: the link is wrong.
    pub wrong_link: bool,
}

/// What a failed attempt means for the target `target_id` (an agent id; `None` when the
/// target is an adb transport or a typed address, which name no phone). `via_forward`: the
/// answer came through the forward of the adb phone linked to the target; `paired` tells
/// whether this computer holds a key for an agent id.
///
/// On the network, a refusal by a phone that is not the target says nothing about the
/// pairing with the target: an old address may belong to another phone by now. Through its
/// own forward, an id nobody here is paired with is the target itself: a reinstalled app has
/// a new id and knows no computer.
pub fn judge(e: &anyhow::Error, target_id: Option<&str>, via_forward: bool, paired: impl Fn(&str) -> bool) -> Judged {
    let judged = |kind| Judged {
        kind,
        stranger: false,
        wrong_link: false,
    };
    if e.downcast_ref::<OtherPhone>().is_some() {
        // It let us in, so it is a paired phone.
        return Judged {
            wrong_link: via_forward,
            ..judged(ConnectErrorKind::OtherPhone)
        };
    }
    let kind = error_kind(e);
    let Some(target) = target_id else {
        return judged(kind);
    };
    if !matches!(kind, ConnectErrorKind::NotPaired | ConnectErrorKind::UnknownAgent(_)) {
        return judged(kind);
    }
    let answered = match e.downcast_ref::<LinkError>() {
        Some(LinkError::UnknownAgent(id)) => Some(id.as_str()),
        Some(LinkError::Rejected { agent_id, .. }) => Some(agent_id.as_str()).filter(|id| !id.is_empty()),
        _ => None,
    };
    let Some(other) = answered.filter(|id| *id != target) else {
        return judged(kind);
    };
    match (via_forward, paired(other)) {
        (true, false) => judged(ConnectErrorKind::NotPaired),
        (via_forward, known) => Judged {
            kind: ConnectErrorKind::OtherPhone,
            stranger: !via_forward && !known,
            wrong_link: via_forward,
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Retry,
    /// Retrying will not help: the user has to pair.
    NeedsPair,
}

/// Counts the closes after the hello: one can be a restarting bridge or a Wi-Fi blink.
#[derive(Debug, Default)]
pub struct PairingGate {
    closes: u32,
}

impl PairingGate {
    /// Judge one failed attempt. A success is a [`PairingGate::reset`].
    pub fn on_result(&mut self, kind: &ConnectErrorKind) -> Verdict {
        match kind {
            ConnectErrorKind::ClosedAfterHello => {
                self.closes += 1;
                if self.closes >= CLOSES_BEFORE_PAIRING {
                    Verdict::NeedsPair
                } else {
                    Verdict::Retry
                }
            }
            ConnectErrorKind::NotPaired | ConnectErrorKind::UnknownAgent(_) => Verdict::NeedsPair,
            _ => {
                self.reset();
                Verdict::Retry
            }
        }
    }

    pub fn reset(&mut self) {
        self.closes = 0;
    }
}

// ---------------------------------------------------------------------------------------
// The wait between attempts
// ---------------------------------------------------------------------------------------

/// Wait out the backoff, or less: true when something woke the wait (the phone appeared,
/// or the user asked to try now).
pub async fn wait_retry(wake: &Notify, backoff: Duration) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(backoff) => false,
        _ = wake.notified() => true,
    }
}

// ---------------------------------------------------------------------------------------
// Starting the phone app over adb by itself
// ---------------------------------------------------------------------------------------

/// Whether to send an automatic start now. A bridge seen turned off gets one request, which
/// the phone ignores, and no more while it stays off (`asked_while_off`): each one opens the
/// app's invisible screen on the phone and grants the background permissions again. A state
/// that could not be read does not show that it was turned on again.
pub fn should_auto_start(
    now: Instant,
    not_connected_since: Option<Instant>,
    ready: bool,
    installed: bool,
    state: &BridgeState,
    last_auto: Option<Instant>,
    asked_while_off: bool,
) -> bool {
    ready
        && installed
        && *state != BridgeState::Running
        && !(asked_while_off && matches!(state, BridgeState::Off | BridgeState::Unknown))
        && not_connected_since.is_some_and(|t| now.saturating_duration_since(t) >= AUTO_START_AFTER)
        && last_auto.is_none_or(|t| now.saturating_duration_since(t) >= AUTO_START_EVERY)
}

// ---------------------------------------------------------------------------------------
// ADB over Wi-Fi back over the cable
// ---------------------------------------------------------------------------------------

/// Whether to bring ADB over Wi-Fi back now: it was on for this phone (`saved_wifi`), the
/// phone is on the cable and has no network transport, and no restore runs or ran lately.
pub fn should_restore(
    now: Instant,
    saved_wifi: bool,
    usb_ready_since: Option<Instant>,
    has_network: bool,
    running: bool,
    last_check: Option<Instant>,
) -> bool {
    saved_wifi
        && !has_network
        && !running
        && usb_ready_since.is_some_and(|t| now.saturating_duration_since(t) >= RESTORE_SETTLE)
        && last_check.is_none_or(|t| now.saturating_duration_since(t) >= RESTORE_EVERY)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreAction {
    /// adbd already listens on the port: connecting is enough, and restarting it would
    /// drop every transport.
    Connect(Ipv4Addr),
    /// Switch adbd to TCP over the cable.
    Tcpip,
    /// The phone has no Wi-Fi address.
    Nothing,
}

/// `port_prop` is the phone's `service.adb.tcp.port`.
pub fn restore_action(port_prop: &str, ip: Option<Ipv4Addr>) -> RestoreAction {
    match ip {
        None => RestoreAction::Nothing,
        Some(ip) if port_prop.trim() == TCPIP_PORT.to_string() => RestoreAction::Connect(ip),
        Some(_) => RestoreAction::Tcpip,
    }
}

// ---------------------------------------------------------------------------------------
// Link chips that do not flicker
// ---------------------------------------------------------------------------------------

/// A link as it was when last ready, and when that was.
#[derive(Debug, Clone)]
pub struct HeldLink {
    link: LinkView,
    ready_at: Instant,
}

/// What the chips show: a link that stopped being ready (or vanished from adb's list) less
/// than [`LINK_GRACE`] ago is still shown as it was. Returns the chips, USB first, and what
/// to hold for the next call.
pub fn debounce_links(prev: &[HeldLink], now_links: &[LinkView], now: Instant) -> (Vec<LinkView>, Vec<HeldLink>) {
    let mut shown = Vec::new();
    let mut held = Vec::new();
    for kind in ["usb", "wifi"] {
        let current = now_links.iter().find(|l| l.kind == kind);
        let before = prev
            .iter()
            .find(|h| h.link.kind == kind && now.saturating_duration_since(h.ready_at) < LINK_GRACE);
        match (current, before) {
            (Some(link), _) if link.ready => {
                shown.push(link.clone());
                held.push(HeldLink {
                    link: link.clone(),
                    ready_at: now,
                });
            }
            (_, Some(before)) => {
                shown.push(before.link.clone());
                held.push(before.clone());
            }
            (Some(link), None) => shown.push(link.clone()),
            (None, None) => {}
        }
    }
    (shown, held)
}

// ---------------------------------------------------------------------------------------
// Why it does not connect
// ---------------------------------------------------------------------------------------

/// One cause and at most one button. The page translates `adv_<key>` and fills in `args`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AdviceView {
    pub key: &'static str,
    /// connect | phone_start | install | local_network | pair, or empty for no button.
    pub action: &'static str,
    /// `name` of the phone; with adb also `phone` (its key) and `serial`; `addr` of the
    /// unpaired phone that `pair` is offered for.
    pub args: Value,
}

/// Every key [`advise`] can return.
#[cfg(test)]
pub const ADVICE_KEYS: [&str; 11] = [
    "phone_not_seen",
    "phone_answers_fails",
    "bridge_not_running",
    "bridge_off",
    "not_installed",
    "local_network",
    "pairing_lost",
    "app_too_old",
    "app_too_new",
    "other_phone",
    "other_phone_pair",
];

/// The target phone as adb sees it, when adb has a ready transport of it.
#[derive(Debug, Clone)]
pub struct AdbPhone {
    pub key: String,
    pub serial: String,
    pub installed: bool,
    /// `None` until it has been read.
    pub bridge: Option<BridgeState>,
}

/// Everything the cause is worked out from.
#[derive(Debug, Clone)]
pub struct Facts<'a> {
    /// The connection state of the page.
    pub state: &'a str,
    pub down_for: Duration,
    pub name: &'a str,
    pub mdns_seen: bool,
    pub adb: Option<AdbPhone>,
    pub last_error: Option<&'a ConnectErrorKind>,
    /// Where a phone this computer is not paired with answered instead of the target.
    pub stranger: Option<SocketAddr>,
    /// This computer holds a key for the target phone.
    pub paired: bool,
    pub macos: bool,
    pub ifaces: &'a [Iface],
}

/// The most likely cause, by a fixed order of rules: the first that matches wins.
pub fn advise(f: &Facts) -> Option<AdviceView> {
    let advice = |key: &'static str, action: &'static str| {
        let mut args = json!({ "name": f.name });
        if let Some(phone) = &f.adb {
            args["phone"] = json!(phone.key);
            args["serial"] = json!(phone.serial);
            if let Some(BridgeState::Stopped(error)) = &phone.bridge {
                args["err"] = json!(error);
            }
        }
        Some(AdviceView { key, action, args })
    };

    // Final, so shown at once: nothing retries, and the page needs its Pair button. A
    // phone that never was paired has lost nothing: the page's own pairing words fit.
    if f.state == "needs_pair" {
        return if f.paired { advice("pairing_lost", "pair") } else { None };
    }
    if !matches!(f.state, "connecting" | "reconnecting") || f.down_for < PROBLEM_DELAY {
        return None;
    }
    if let Some(ConnectErrorKind::Version { phone_older }) = f.last_error {
        let action = if f.adb.is_some() { "install" } else { "" };
        return advice(if *phone_older { "app_too_old" } else { "app_too_new" }, action);
    }
    if f.macos
        && let Some(ConnectErrorKind::NoRoute(addr)) = f.last_error
        && is_local_lan(addr.ip(), f.ifaces)
    {
        return advice("local_network", "local_network");
    }
    if let Some(phone) = &f.adb {
        if !phone.installed {
            return advice("not_installed", "install");
        }
        match &phone.bridge {
            Some(BridgeState::Off) => return advice("bridge_off", "phone_start"),
            Some(BridgeState::Stopped(_)) => return advice("bridge_not_running", "phone_start"),
            // Not read (yet): an empty forward shows that nothing answers on the phone.
            None | Some(BridgeState::Unknown) if f.last_error == Some(&ConnectErrorKind::ForwardEmpty) => {
                return advice("bridge_not_running", "phone_start");
            }
            _ => {}
        }
    }
    if f.last_error == Some(&ConnectErrorKind::OtherPhone) {
        // With the target gone from the network, the phone that answers may be the target
        // with a new id (the app was reinstalled): it can be paired.
        if let Some(addr) = f.stranger.filter(|_| !f.mdns_seen) {
            let mut said = advice("other_phone_pair", "pair")?;
            said.args["addr"] = json!(addr.to_string());
            return Some(said);
        }
        return advice("other_phone", "connect");
    }
    if f.mdns_seen {
        return advice("phone_answers_fails", "connect");
    }
    advice("phone_not_seen", "connect")
}

#[cfg(test)]
mod tests {
    use hubbridge_proto::HelloError;

    use super::super::TransportView;
    use super::*;

    fn addr(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    fn phone(key: &str, serials: &[(&str, &str)]) -> PhoneView {
        PhoneView {
            transports: serials
                .iter()
                .map(|(serial, state)| TransportView {
                    serial: serial.to_string(),
                    state: state.to_string(),
                    network: hubbridge_host::adb::is_network_serial(serial),
                    hint: None,
                })
                .collect(),
            ..PhoneView::new(key.to_string())
        }
    }

    #[test]
    fn a_network_transport_at_the_phones_address_links_it() {
        let ip = addr("192.168.1.108:47800").ip();
        let phones = [
            phone("OTHER", &[("192.168.1.20:5555", "device")]),
            phone("R28M303RHET", &[("192.168.1.108:5555", "device")]),
        ];
        assert_eq!(phone_for_agent(ip, &phones).as_deref(), Some("R28M303RHET"));
        // An mDNS name of wireless debugging has no address, and an offline transport proves
        // nothing.
        let phones = [
            phone("A", &[("adb-R28M303RHET-LfTN6A._adb-tls-connect._tcp.", "device")]),
            phone("B", &[("192.168.1.108:5555", "offline")]),
        ];
        assert_eq!(phone_for_agent(ip, &phones), None);
        // Two phones with the same address: no telling which.
        let phones = [
            phone("A", &[("192.168.1.108:5555", "device")]),
            phone("B", &[("192.168.1.108:42675", "device")]),
        ];
        assert_eq!(phone_for_agent(ip, &phones), None);
    }

    #[test]
    fn mdns_first_then_the_last_address_then_adb() {
        let plan = connect_plan(
            &[addr("[fd00::2]:47800"), addr("192.168.1.108:47800")],
            Some(addr("192.168.1.50:47800")),
            Some("192.168.1.108:5555"),
        );
        assert_eq!(
            plan,
            [
                PathStep::Addr(addr("192.168.1.108:47800")),
                PathStep::Addr(addr("[fd00::2]:47800")),
                PathStep::Addr(addr("192.168.1.50:47800")),
                PathStep::Forward("192.168.1.108:5555".into()),
            ]
        );
    }

    #[test]
    fn the_plan_drops_loopback_and_repeated_addresses() {
        let mdns = [addr("192.168.1.108:47800")];
        let only = [PathStep::Addr(mdns[0])];
        assert_eq!(connect_plan(&mdns, Some(addr("127.0.0.1:53647")), None), only);
        assert_eq!(connect_plan(&mdns, Some(mdns[0]), None), only);
        // No forward without a linked, ready phone; nothing at all gives an empty plan.
        assert_eq!(connect_plan(&[], Some(addr("127.0.0.1:53647")), None), []);
        assert_eq!(
            connect_plan(&[], None, Some("R28M303RHET")),
            [PathStep::Forward("R28M303RHET".into())]
        );
    }

    #[test]
    fn three_closes_in_a_row_ask_for_pairing() {
        let mut gate = PairingGate::default();
        let closed = ConnectErrorKind::ClosedAfterHello;
        assert_eq!(gate.on_result(&closed), Verdict::Retry);
        assert_eq!(gate.on_result(&closed), Verdict::Retry);
        assert_eq!(gate.on_result(&closed), Verdict::NeedsPair);
    }

    #[test]
    fn anything_else_in_between_starts_the_count_again() {
        let mut gate = PairingGate::default();
        let closed = ConnectErrorKind::ClosedAfterHello;
        gate.on_result(&closed);
        gate.on_result(&closed);
        gate.reset(); // a success
        assert_eq!(gate.on_result(&closed), Verdict::Retry);
        gate.on_result(&closed);
        assert_eq!(gate.on_result(&ConnectErrorKind::Refused), Verdict::Retry);
        assert_eq!(gate.on_result(&closed), Verdict::Retry);
    }

    #[test]
    fn an_explicit_answer_asks_for_pairing_at_once() {
        for kind in [ConnectErrorKind::NotPaired, ConnectErrorKind::UnknownAgent("x".into())] {
            assert_eq!(PairingGate::default().on_result(&kind), Verdict::NeedsPair);
        }
    }

    fn rejected_by(id: &str) -> anyhow::Error {
        LinkError::Rejected {
            code: HelloError::NotPaired,
            message: String::new(),
            agent_id: id.into(),
        }
        .into()
    }

    fn unknown(id: &str) -> anyhow::Error {
        LinkError::UnknownAgent(id.into()).into()
    }

    /// This computer is paired with `mine` and `second`.
    fn kind_of(e: &anyhow::Error, target: Option<&str>, via_forward: bool) -> (ConnectErrorKind, bool, bool) {
        let j = judge(e, target, via_forward, |id| matches!(id, "mine" | "second"));
        (j.kind, j.stranger, j.wrong_link)
    }

    #[test]
    fn another_phones_refusal_on_the_network_is_not_a_lost_pairing() {
        use ConnectErrorKind as Kind;
        let network = |e: anyhow::Error| kind_of(&e, Some("mine"), false);
        assert_eq!(network(rejected_by("mine")), (Kind::NotPaired, false, false));
        assert_eq!(
            network(unknown("mine")),
            (Kind::UnknownAgent("mine".into()), false, false)
        );
        // A phone nobody here is paired with: it may be offered for pairing.
        assert_eq!(network(rejected_by("new")), (Kind::OtherPhone, true, false));
        assert_eq!(network(unknown("new")), (Kind::OtherPhone, true, false));
        // A paired one that forgot this computer is simply another phone.
        assert_eq!(network(rejected_by("second")), (Kind::OtherPhone, false, false));
        let other = OtherPhone {
            addr: addr("192.168.1.108:47800"),
        };
        assert_eq!(network(other.into()), (Kind::OtherPhone, false, false));
        // A target that names no phone takes the answer as it is.
        assert_eq!(kind_of(&rejected_by("new"), None, false).0, Kind::NotPaired);
    }

    #[test]
    fn through_its_own_forward_an_unpaired_id_is_the_reinstalled_target() {
        use ConnectErrorKind as Kind;
        let forward = |e: anyhow::Error| kind_of(&e, Some("mine"), true);
        assert_eq!(forward(rejected_by("new")), (Kind::NotPaired, false, false));
        assert_eq!(forward(unknown("new")), (Kind::NotPaired, false, false));
        assert_eq!(PairingGate::default().on_result(&Kind::NotPaired), Verdict::NeedsPair);
        // Another paired phone there shows that the link is wrong.
        assert_eq!(forward(rejected_by("second")), (Kind::OtherPhone, false, true));
        let other = OtherPhone {
            addr: addr("127.0.0.1:53647"),
        };
        assert_eq!(forward(other.into()), (Kind::OtherPhone, false, true));
    }

    #[tokio::test(start_paused = true)]
    async fn a_wake_cuts_the_backoff_short() {
        use std::sync::Arc;
        let wake = Arc::new(Notify::new());
        let ten = Duration::from_secs(10);

        let started = tokio::time::Instant::now();
        assert!(!wait_retry(&wake, ten).await);
        assert!(started.elapsed() >= ten);

        let waker = Arc::clone(&wake);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            waker.notify_one();
        });
        let started = tokio::time::Instant::now();
        assert!(wait_retry(&wake, ten).await);
        assert!(started.elapsed() < Duration::from_secs(1));

        // A wake that came during the attempt is not lost.
        wake.notify_one();
        let started = tokio::time::Instant::now();
        assert!(wait_retry(&wake, ten).await);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn auto_start_needs_every_condition() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let stopped = BridgeState::Stopped(String::new());
        let go = |now, since, ready, installed, state: &BridgeState, last| {
            should_auto_start(now, since, ready, installed, state, last, false)
        };
        assert!(go(at(5), Some(start), true, true, &stopped, None));
        assert!(!go(at(4), Some(start), true, true, &stopped, None));
        // Connected: nothing is sent.
        assert!(!go(at(100), None, true, true, &stopped, None));
        assert!(!go(at(5), Some(start), false, true, &stopped, None));
        assert!(!go(at(5), Some(start), true, false, &stopped, None));
        assert!(!go(at(5), Some(start), true, true, &BridgeState::Running, None));
        // The phone ignores an automatic start while it is off: it is told once.
        assert!(go(at(5), Some(start), true, true, &BridgeState::Off, None));
        let told = |state: &BridgeState| should_auto_start(at(600), Some(start), true, true, state, Some(at(5)), true);
        assert!(!told(&BridgeState::Off));
        // Killed, force-stopped or after a reboot with the choice "on": not off.
        assert!(told(&stopped));
        assert!(told(&BridgeState::Stopped("port 47800 busy".into())));
        assert!(!told(&BridgeState::Unknown));
        assert!(go(at(5), Some(start), true, true, &BridgeState::Unknown, None));
        assert!(!go(at(64), Some(start), true, true, &stopped, Some(at(5))));
        assert!(go(at(65), Some(start), true, true, &stopped, Some(at(5))));
    }

    #[test]
    fn a_restore_needs_every_condition() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let go = |now, saved, since, network, running, last| should_restore(now, saved, since, network, running, last);
        assert!(go(at(10), true, Some(start), false, false, None));
        // It was never on for this phone.
        assert!(!go(at(10), false, Some(start), false, false, None));
        // No cable, or not settled yet.
        assert!(!go(at(10), true, None, false, false, None));
        assert!(!go(at(9), true, Some(start), false, false, None));
        // ADB over the network is there.
        assert!(!go(at(10), true, Some(start), true, false, None));
        assert!(!go(at(10), true, Some(start), false, true, None));
        assert!(!go(at(69), true, Some(start), false, false, Some(at(10))));
        assert!(go(at(70), true, Some(start), false, false, Some(at(10))));
    }

    #[test]
    fn adbd_is_restarted_only_when_it_does_not_listen_yet() {
        let ip = Ipv4Addr::new(192, 168, 1, 108);
        assert_eq!(restore_action("5555\n", Some(ip)), RestoreAction::Connect(ip));
        assert_eq!(restore_action("", Some(ip)), RestoreAction::Tcpip);
        assert_eq!(restore_action("-1", Some(ip)), RestoreAction::Tcpip);
        assert_eq!(restore_action("5555", None), RestoreAction::Nothing);
        assert_eq!(restore_action("", None), RestoreAction::Nothing);
    }

    fn link(kind: &'static str, ready: bool) -> LinkView {
        LinkView {
            kind,
            ready,
            state: if ready { "device" } else { "offline" }.into(),
            serials: vec![kind.into()],
            hint: None,
        }
    }

    #[test]
    fn a_short_blip_is_not_shown() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let ready = [link("usb", true), link("wifi", true)];
        let (shown, held) = debounce_links(&[], &ready, at(0));
        assert_eq!(shown, ready);
        // One transport goes offline, the other leaves adb's list.
        let (shown, held) = debounce_links(&held, &[link("wifi", false)], at(2000));
        assert_eq!(shown, ready);
        let (shown, _) = debounce_links(&held, &ready, at(2900));
        assert_eq!(shown, ready);
    }

    #[test]
    fn a_longer_drop_is_shown() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let (_, held) = debounce_links(&[], &[link("usb", true), link("wifi", true)], at(0));
        let (_, held) = debounce_links(&held, &[link("wifi", false)], at(2000));
        let (shown, held) = debounce_links(&held, &[link("wifi", false)], at(3000));
        assert_eq!(shown, [link("wifi", false)]);
        assert!(held.is_empty());
        // A link that never was ready is shown as it is, at once.
        let (shown, _) = debounce_links(&[], &[link("usb", false)], at(0));
        assert_eq!(shown, [link("usb", false)]);
    }

    fn facts<'a>() -> Facts<'a> {
        Facts {
            state: "reconnecting",
            down_for: Duration::from_secs(10),
            name: "PhoneXXX",
            mdns_seen: false,
            adb: None,
            last_error: None,
            stranger: None,
            paired: true,
            macos: true,
            ifaces: &[],
        }
    }

    fn adb(installed: bool, bridge: Option<BridgeState>) -> Option<AdbPhone> {
        Some(AdbPhone {
            key: "R28M303RHET".into(),
            serial: "192.168.1.108:5555".into(),
            installed,
            bridge,
        })
    }

    fn said(f: &Facts) -> (&'static str, &'static str) {
        let a = advise(f).unwrap();
        assert!(ADVICE_KEYS.contains(&a.key), "{}", a.key);
        (a.key, a.action)
    }

    #[test]
    fn a_lost_pairing_beats_everything() {
        let version = ConnectErrorKind::Version { phone_older: true };
        let f = Facts {
            state: "needs_pair",
            down_for: Duration::ZERO,
            last_error: Some(&version),
            adb: adb(false, Some(BridgeState::Off)),
            ..facts()
        };
        assert_eq!(said(&f), ("pairing_lost", "pair"));
        // Nothing was lost where nothing was paired.
        assert_eq!(advise(&Facts { paired: false, ..f }), None);
    }

    #[test]
    fn nothing_is_said_before_three_seconds() {
        let f = Facts {
            down_for: Duration::from_millis(2999),
            ..facts()
        };
        assert_eq!(advise(&f), None);
        let f = Facts {
            down_for: PROBLEM_DELAY,
            ..facts()
        };
        assert!(advise(&f).is_some());
        for state in ["idle", "connected"] {
            assert_eq!(advise(&Facts { state, ..facts() }), None);
        }
    }

    #[test]
    fn a_version_mismatch_comes_before_the_network() {
        let older = ConnectErrorKind::Version { phone_older: true };
        let newer = ConnectErrorKind::Version { phone_older: false };
        let with = |kind| Facts {
            last_error: Some(kind),
            ..facts()
        };
        assert_eq!(said(&with(&older)), ("app_too_old", ""));
        assert_eq!(said(&with(&newer)), ("app_too_new", ""));
        let f = Facts {
            adb: adb(false, None),
            ..with(&older)
        };
        assert_eq!(said(&f), ("app_too_old", "install"));
    }

    #[test]
    fn no_route_on_the_local_network_is_macos_blocking() {
        let lan = ConnectErrorKind::NoRoute(addr("192.168.1.108:47800"));
        let wan = ConnectErrorKind::NoRoute(addr("8.8.8.8:47800"));
        let home = [Iface {
            addr: "192.168.1.20".parse().unwrap(),
            netmask: "255.255.255.0".parse().unwrap(),
        }];
        let f = Facts {
            last_error: Some(&lan),
            adb: adb(false, None),
            ifaces: &home,
            ..facts()
        };
        assert_eq!(said(&f), ("local_network", "local_network"));
        // This computer is offline, or on another network: nothing is blocked.
        let office = [Iface {
            addr: "10.0.0.7".parse().unwrap(),
            netmask: "255.255.255.0".parse().unwrap(),
        }];
        for ifaces in [&[][..], &office[..]] {
            let f = Facts {
                last_error: Some(&lan),
                ifaces,
                ..facts()
            };
            assert_eq!(said(&f), ("phone_not_seen", "connect"));
        }
        assert_eq!(
            said(&Facts {
                macos: false,
                adb: None,
                ..f.clone()
            }),
            ("phone_not_seen", "connect")
        );
        let f = Facts {
            last_error: Some(&wan),
            ifaces: &home,
            ..facts()
        };
        assert_eq!(said(&f), ("phone_not_seen", "connect"));
    }

    #[test]
    fn what_adb_knows_comes_before_mdns() {
        let with = |installed, bridge| Facts {
            mdns_seen: true,
            adb: adb(installed, bridge),
            ..facts()
        };
        assert_eq!(said(&with(false, Some(BridgeState::Off))), ("not_installed", "install"));
        assert_eq!(said(&with(true, Some(BridgeState::Off))), ("bridge_off", "phone_start"));
        let stopped = with(true, Some(BridgeState::Stopped("port 47800 busy".into())));
        assert_eq!(said(&stopped), ("bridge_not_running", "phone_start"));
        let args = advise(&stopped).unwrap().args;
        assert_eq!(args["err"], "port 47800 busy");
        assert_eq!(args["phone"], "R28M303RHET");
        assert_eq!(args["serial"], "192.168.1.108:5555");
        assert_eq!(args["name"], "PhoneXXX");

        let empty = ConnectErrorKind::ForwardEmpty;
        let f = Facts {
            last_error: Some(&empty),
            ..with(true, None)
        };
        assert_eq!(said(&f), ("bridge_not_running", "phone_start"));
        // A running bridge is not called stopped.
        let f = Facts {
            last_error: Some(&empty),
            ..with(true, Some(BridgeState::Running))
        };
        assert_eq!(said(&f), ("phone_answers_fails", "connect"));
    }

    #[test]
    fn another_phone_then_mdns_then_not_seen() {
        let other = ConnectErrorKind::OtherPhone;
        let f = Facts {
            mdns_seen: true,
            last_error: Some(&other),
            ..facts()
        };
        assert_eq!(said(&f), ("other_phone", "connect"));
        // An unpaired phone answers: Pair is offered only while the target is not seen.
        let stranger = Some(addr("192.168.1.108:47800"));
        let f = Facts { stranger, ..f };
        assert_eq!(said(&f), ("other_phone", "connect"));
        let f = Facts { mdns_seen: false, ..f };
        assert_eq!(said(&f), ("other_phone_pair", "pair"));
        assert_eq!(advise(&f).unwrap().args["addr"], "192.168.1.108:47800");
        let f = Facts {
            mdns_seen: true,
            ..facts()
        };
        assert_eq!(said(&f), ("phone_answers_fails", "connect"));
        assert_eq!(said(&facts()), ("phone_not_seen", "connect"));
    }
}
