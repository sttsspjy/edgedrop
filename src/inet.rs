//! "Reachable over the internet": keeps this PC findable by its paired devices when they are
//! not on the same network, without any server:
//!
//! 1. Asks the home router to forward a port to EdgeDrop (UPnP or NAT-PMP), and notes any global
//!    IPv6 address (no router port needed there when the router lets it through).
//! 2. Leaves an encrypted note on the DHT for each paired device saying where that is (see dht.rs).
//! 3. Paired devices also tell each other their addresses every time they talk.
//!
//! The work runs on one thread that sleeps until the network changes, a paired device is added,
//! or the router port / the notes need renewing (hourly). Nothing runs while the setting is off.

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::portmap::{self, Mapping};
use crate::state::{self, st};
use crate::util::{Key, is_public_ip, random};
use crate::{dht, log, net, win};

const LEASE_SECS: u32 = 2 * 3600;
const RENEW_EVERY: Duration = Duration::from_secs(50 * 60);

/// What the internet side looks like right now (shown in the menu, sent to paired devices).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub checked: bool,
    pub mapping: Option<(SocketAddr, &'static str)>,
    pub ipv6: Vec<SocketAddr>,
    /// Why the router route doesn't work, if it doesn't.
    pub problem: Option<String>,
    /// Public address a paired device saw us connect from (helps a hand-made port forward).
    pub seen: Option<IpAddr>,
}

impl Status {
    /// Addresses paired devices should try, best first.
    pub fn addrs(&self) -> Vec<SocketAddr> {
        let mut out: Vec<SocketAddr> = self.mapping.iter().map(|m| m.0).collect();
        out.extend(self.ipv6.iter().copied());
        out.truncate(8);
        out
    }

    pub fn reachable(&self) -> bool {
        !self.addrs().is_empty()
    }

    /// One line for the menu.
    pub fn describe(&self) -> String {
        if !self.checked {
            return "Checking how this PC can be reached…".into();
        }
        match (&self.mapping, self.ipv6.is_empty()) {
            (Some((a, via)), _) => format!("Reachable at {a} (router port via {via})"),
            (None, false) => "Reachable over IPv6 only".to_string(),
            (None, true) => format!("Not reachable from outside: {}", self.problem.as_deref().unwrap_or("the router doesn't forward a port")),
        }
    }

    /// The public address paired devices last saw this PC at, if any.
    pub fn seen_line(&self) -> Option<String> {
        self.seen.map(|ip| format!("Your internet address: {ip}"))
    }
}

struct Inner {
    status: Status,
    mapping: Option<Mapping>,
    mapped_at: Option<Instant>,
    published: Option<(Vec<SocketAddr>, u64, Vec<Key>, Instant)>,
    wake: bool,
}

static INNER: Mutex<Inner> = Mutex::new(Inner { status: Status { checked: false, mapping: None, ipv6: Vec::new(), problem: None, seen: None }, mapping: None, mapped_at: None, published: None, wake: false });
static WAKE: Condvar = Condvar::new();
static RUNNING: AtomicBool = AtomicBool::new(false);
static WATCHING: AtomicBool = AtomicBool::new(false);
static QUITTING: AtomicBool = AtomicBool::new(false);

fn inner() -> std::sync::MutexGuard<'static, Inner> {
    INNER.lock().unwrap_or_else(|p| p.into_inner())
}

pub fn status() -> Status {
    inner().status.clone()
}

/// Addresses to tell paired devices about (empty while the setting is off).
pub fn advertised() -> Vec<SocketAddr> {
    if !st().cfg.internet {
        return Vec::new();
    }
    inner().status.addrs()
}

/// A paired device told us which address it sees us at.
pub fn note_seen(ip: IpAddr) {
    if is_public_ip(&ip) {
        inner().status.seen = Some(ip);
    }
}

/// Debug builds only: the scripted two-instance tests stay off the router and the DHT.
pub fn offline_test() -> bool {
    cfg!(debug_assertions) && std::env::var_os("EDGEDROP_TEST_NO_INTERNET").is_some()
}

/// Start (or wake) the background work if the setting is on.
pub fn start() {
    if !st().cfg.internet || offline_test() {
        return;
    }
    {
        let mut g = inner();
        g.wake = true;
    }
    WAKE.notify_all();
    if !RUNNING.swap(true, Ordering::SeqCst) {
        net::spawn("inet", run);
    }
    if !WATCHING.swap(true, Ordering::SeqCst) {
        net::spawn("netwatch", || {
            loop {
                win::wait_for_address_change();
                std::thread::sleep(Duration::from_secs(3)); // let DHCP / IPv6 settle
                if !st().cfg.internet {
                    continue;
                }
                inner().published = None; // addresses may differ now
                start();
            }
        });
    }
}

/// Something changed (a device was paired, the setting was switched): do the work again soon.
pub fn poke() {
    inner().published = None;
    start();
}

/// EdgeDrop is quitting: remove the router port and do nothing more.
pub fn shutdown() {
    QUITTING.store(true, Ordering::SeqCst);
    let m = inner().mapping.take();
    if let Some(m) = m {
        portmap::unmap(&m);
    }
}

/// The setting was switched off: remove the router port.
pub fn stop() {
    let m = {
        let mut g = inner();
        g.status = Status::default();
        g.published = None;
        g.mapped_at = None;
        g.wake = true;
        g.mapping.take()
    };
    WAKE.notify_all();
    if let Some(m) = m {
        // Talking to the router can take a few seconds: not on the UI thread.
        net::spawn("unmap", move || {
            portmap::unmap(&m);
            log!("removed the router port {}", m.external_port);
        });
    }
}

fn run() {
    loop {
        if !st().cfg.internet || QUITTING.load(Ordering::SeqCst) {
            RUNNING.store(false, Ordering::SeqCst);
            return;
        }
        refresh();
        let mut g = inner();
        g.wake = false;
        let (g2, _) = WAKE.wait_timeout_while(g, RENEW_EVERY, |i| !i.wake).unwrap_or_else(|p| p.into_inner());
        drop(g2);
    }
}

fn refresh() {
    let (port, mut wanted) = {
        let g = st();
        (g.cfg.port, g.cfg.public_port)
    };
    if wanted == 0 {
        // A random high port: nothing on the internet expects EdgeDrop there.
        wanted = 20000 + (u16::from_be_bytes(random::<2>()) % 40000);
        let mut g = st();
        g.cfg.public_port = wanted;
        g.save();
    }

    // 1. Router port (renewed before its lease runs out).
    let due = inner().mapped_at.is_none_or(|t| t.elapsed() >= RENEW_EVERY);
    if due {
        let (mapping, problem) = match portmap::discover() {
            None => (None, Some("no router answered (UPnP / NAT-PMP off?)".to_string())),
            Some(router) => match portmap::map(&router, port, wanted, LEASE_SECS) {
                Err(e) => (None, Some(e)),
                Ok(m) if !is_public_ip(&IpAddr::V4(m.external_ip)) => {
                    // A router behind another router, or the provider's shared address (CGNAT).
                    portmap::unmap(&m);
                    (None, Some(format!("your provider shares its address ({}): no direct way in", m.external_ip)))
                }
                Ok(m) => (Some(m), None),
            },
        };
        if !st().cfg.internet || QUITTING.load(Ordering::SeqCst) {
            // Switched off (or quitting) while we were asking the router.
            if let Some(m) = &mapping {
                portmap::unmap(m);
            }
            return;
        }
        let mut g = inner();
        if let Some(m) = &mapping {
            if g.mapping.as_ref().map(|x| (x.external_ip, x.external_port)) != Some((m.external_ip, m.external_port)) {
                log!("router forwards {}:{} to this PC ({})", m.external_ip, m.external_port, m.via.name());
            }
            g.status.mapping = Some((SocketAddr::from((m.external_ip, m.external_port)), m.via.name()));
            g.mapped_at = Some(Instant::now());
        } else {
            if g.status.problem != problem {
                log!("no router port: {}", problem.as_deref().unwrap_or(""));
            }
            g.status.mapping = None;
            g.mapped_at = None;
        }
        let taken = problem.as_deref().is_some_and(|p| p.contains("already forwarded"));
        g.mapping = mapping;
        g.status.problem = problem;
        drop(g);
        if taken {
            // Another device has that port: pick a different one next time.
            let mut c = st();
            c.cfg.public_port = 0;
            c.save();
        }
    }

    // 2. IPv6.
    let v6: Vec<SocketAddr> = win::local_addrs().v6.into_iter().take(4).map(|ip| SocketAddr::from((ip, port))).collect();
    {
        let mut g = inner();
        g.status.ipv6 = v6;
        g.status.checked = true;
    }
    state::notify();

    // 3. Notes on the DHT for every paired device (when something changed, daily, or hourly).
    let addrs = inner().status.addrs();
    let (sk, pk, peers) = {
        let g = st();
        (g.sk, g.pk, g.cfg.peers.iter().filter(|p| !p.removed && !p.expired()).filter_map(|p| p.key()).collect::<Vec<Key>>())
    };
    let day = dht::today();
    let stale = inner().published.as_ref().is_none_or(|(a, d, p, at)| *a != addrs || *d != day || *p != peers || at.elapsed() >= RENEW_EVERY);
    if peers.is_empty() || addrs.is_empty() || !stale {
        return;
    }
    let mut ok = 0;
    for k in &peers {
        match dht::publish_for_peer(&sk, &pk, k, &addrs) {
            Ok(()) => ok += 1,
            Err(e) => log!("DHT note failed: {e}"),
        }
    }
    log!("DHT: left a note for {ok} of {} device(s) ({} address(es))", peers.len(), addrs.len());
    if ok > 0 {
        inner().published = Some((addrs, day, peers, Instant::now()));
    }
}

/// Where a paired device may be on the internet: what it told us last time, plus its DHT note.
/// The DHT is only asked if `ask_dht` (it takes a second or two).
pub fn candidates(k: &Key, ask_dht: bool) -> Vec<SocketAddr> {
    let ask_dht = ask_dht && !offline_test();
    let (sk, internet, mut out) = {
        let g = st();
        let known: Vec<SocketAddr> = g.cfg.peer(k).map(|p| p.addrs.iter().filter_map(|a| a.parse().ok()).collect()).unwrap_or_default();
        (g.sk, g.cfg.internet, known)
    };
    if ask_dht && internet {
        for a in dht::lookup_peer(&sk, k) {
            if usable(&a) && !out.contains(&a) {
                out.push(a);
            }
        }
    }
    out.retain(usable);
    out.truncate(12);
    out
}

/// Only public addresses are dialled from what a peer or a note says.
pub fn usable(a: &SocketAddr) -> bool {
    is_public_ip(&a.ip()) && a.port() != 0
}

/// Remember the addresses a paired device announced (if they changed).
pub fn store_peer_addrs(k: &Key, addrs: &[SocketAddr]) -> bool {
    let list: Vec<String> = addrs.iter().filter(|a| usable(a)).take(8).map(|a| a.to_string()).collect();
    let mut g = st();
    match g.cfg.peer_mut(k) {
        Some(p) if p.addrs != list => {
            p.addrs = list;
            true
        }
        _ => false,
    }
}

/// `edgedrop --net-check`: what the router and network allow, without changing anything
/// except a short-lived test mapping that is removed again.
pub fn net_check() -> String {
    let mut out = Vec::new();
    let a = win::local_addrs();
    out.push(format!("Local IPv4: {}", a.v4.iter().map(|i| i.ip.to_string()).collect::<Vec<_>>().join(", ")));
    out.push(format!("Global IPv6: {}", if a.v6.is_empty() { "none".to_string() } else { a.v6.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(", ") }));
    match portmap::discover() {
        None => out.push("Router: no UPnP or NAT-PMP answer (port forwarding by request is off or unsupported)".into()),
        Some(r) => {
            out.push(format!("Router: answers {} ; its internet address: {}", r.via.name(), r.external_ip.map(|i| i.to_string()).unwrap_or("unknown".into())));
            if let Some(ip) = r.external_ip
                && !is_public_ip(&IpAddr::V4(ip))
            {
                out.push("  That address is not public: the provider (or a second router) shares it. Port forwarding can't help.".into());
            }
            let port = crate::state::try_st().map(|g| g.cfg.port).unwrap_or(crate::util::DEFAULT_PORT);
            let test_port = 20000 + (u16::from_be_bytes(random::<2>()) % 40000);
            match portmap::map(&r, port, test_port, 60) {
                Ok(m) => {
                    out.push(format!("  Test port mapping: OK ({}:{} -> this PC, removed again)", m.external_ip, m.external_port));
                    portmap::unmap(&m);
                }
                Err(e) => out.push(format!("  Test port mapping: refused ({e})")),
            }
        }
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_lists_and_describes_routes() {
        let mut s = Status { checked: true, ..Default::default() };
        assert!(!s.reachable());
        assert!(s.describe().starts_with("Not reachable"));
        s.ipv6 = vec!["[2a00:1450::5]:47819".parse().unwrap()];
        assert_eq!(s.describe(), "Reachable over IPv6 only");
        s.mapping = Some(("203.0.113.9:41000".parse().unwrap(), "UPnP"));
        assert_eq!(s.addrs()[0], "203.0.113.9:41000".parse().unwrap());
        assert!(s.describe().contains("203.0.113.9:41000"));
    }

    #[test]
    fn only_public_addresses_are_dialled() {
        assert!(!usable(&"203.0.113.9:1".parse().unwrap()), "documentation range");
        assert!(usable(&"8.8.4.4:41000".parse().unwrap()));
        assert!(!usable(&"192.168.1.5:47819".parse().unwrap()));
        assert!(!usable(&"8.8.4.4:0".parse().unwrap()));
        assert!(usable(&"[2a00:1450::5]:47819".parse().unwrap()));
    }
}
