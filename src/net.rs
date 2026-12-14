//! Listening, finding paired devices (on the LAN and over the internet), and presence checks.
//!
//! Idle cost: two threads blocked in accept()/recv_from() (plus one for IPv6 if available).
//! Nothing is sent on the network unless the user hovers the strip (presence check), drops a
//! file, or is pairing; with "Reachable over the internet" on, see inet.rs for the little more.
//!
//! Finding a device whose IP changed: a UDP broadcast carrying a nonce and a tag
//! MAC'd with a key only the two paired devices can derive (X25519 of their static keys).
//! Other machines, including stock LocalSend, cannot tell what the packet is or who it is for,
//! and nobody replies to it except the device it is meant for. Over the internet, the
//! addresses a device announced last time and its encrypted DHT note are tried instead.

use std::collections::HashMap;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crate::proto::{self, Hello, M_OFFER, M_PING, M_PONG, M_TEXT, M_UPD_GET, Rd, Session, W};
use crate::state::{self, Presence, Shared, st};
use crate::util::{DEFAULT_PORT, Key, R, err, hex, mac, now_ms, random, x25519};
use crate::{inet, invite, log, pair, recv, shell, update, win};

const MAX_CONNS: usize = 24;
/// Connections at once from one address outside the local network (port scanners, ...).
const MAX_PER_REMOTE_IP: usize = 3;
static CONNS: AtomicUsize = AtomicUsize::new(0);
static PER_IP: Mutex<Option<HashMap<IpAddr, usize>>> = Mutex::new(None);

pub fn start() -> R<()> {
    let port = st().cfg.port;
    let tl = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))
        .map_err(|e| format!("Port {port} is already in use ({e}). Is another copy of EdgeDrop running?"))?;
    let us = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)).map_err(|e| format!("UDP port {port}: {e}"))?;
    us.set_broadcast(true).map_err(err)?;
    spawn("tcp-listen", move || accept_loop(tl));
    // IPv6 too, when this PC has it (reachable from the internet without a router port).
    if let Ok(tl6) = TcpListener::bind((Ipv6Addr::UNSPECIFIED, port)) {
        spawn("tcp-listen6", move || accept_loop(tl6));
    }
    spawn("udp-listen", move || udp_loop(us));
    Ok(())
}

pub fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    let _ = thread::Builder::new().name(name.into()).stack_size(256 * 1024).spawn(f);
}

/// On this PC's own networks: private IPv4, link-local, IPv6 unique-local, loopback.
pub fn is_local_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_link_local() || v4.is_loopback(),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_local_ip(&IpAddr::V4(v4));
            }
            let s0 = v6.segments()[0];
            v6.is_loopback() || (s0 & 0xffc0) == 0xfe80 || (s0 & 0xfe00) == 0xfc00
        }
    }
}

/// Counts connections from addresses outside the local network; false = too many already.
fn per_ip(ip: IpAddr, delta: isize) -> bool {
    if is_local_ip(&ip) {
        return true;
    }
    let mut g = PER_IP.lock().unwrap_or_else(|p| p.into_inner());
    let m = g.get_or_insert_with(HashMap::new);
    let n = m.entry(ip).or_insert(0);
    if delta > 0 {
        if *n >= MAX_PER_REMOTE_IP {
            return false;
        }
        *n += 1;
    } else {
        *n = n.saturating_sub(1);
        if *n == 0 {
            m.remove(&ip);
        }
    }
    true
}

fn accept_loop(tl: TcpListener) {
    for conn in tl.incoming() {
        let Ok(s) = conn else {
            thread::sleep(Duration::from_millis(50));
            continue;
        };
        let Ok(peer) = s.peer_addr() else { continue };
        let ip = canonical(peer.ip());
        if !per_ip(ip, 1) {
            continue; // dropped
        }
        if CONNS.fetch_add(1, Ordering::SeqCst) >= MAX_CONNS {
            CONNS.fetch_sub(1, Ordering::SeqCst);
            per_ip(ip, -1);
            continue; // dropped
        }
        spawn("conn", move || {
            if let Err(e) = handle_conn(s, ip) {
                log!("incoming from {peer}: {e}");
            }
            CONNS.fetch_sub(1, Ordering::SeqCst);
            per_ip(ip, -1);
        });
    }
}

/// IPv4 seen through the IPv6 socket shows up as ::ffff:a.b.c.d.
fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    }
}

pub fn prep(s: &TcpStream) {
    let _ = s.set_nodelay(true);
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(30)));
}

fn handle_conn(mut s: TcpStream, ip: IpAddr) -> R<()> {
    prep(&s);
    let mut mode = [0u8];
    if s.read_exact(&mut mode).is_err() {
        return Ok(()); // connected and left (a scan, or the loser of a connection race)
    }
    match mode[0] {
        b'S' => session_in(s, ip),
        b'P' if is_local_ip(&ip) => pair::respond(s, ip),
        b'I' => invite::respond(s, ip),
        _ => Ok(()), // not ours: silently close
    }
}

/// The hello this device sends: name, port, version, internet addresses, and (when answering)
/// the address the other side is seen at.
pub fn my_hello(seen: Option<IpAddr>) -> Vec<u8> {
    let addrs = inet::advertised();
    let g = st();
    proto::hello_with(g.cfg.port, &g.cfg.device_name, &addrs, seen.filter(|ip| !is_local_ip(ip)))
}

fn session_in(s: TcpStream, ip: IpAddr) -> R<()> {
    let sk = st().sk;
    let hello = my_hello(Some(ip));
    let (mut sess, rpk, their) = proto::respond(s, &sk, &hello, |k| st().cfg.is_trusted(k))?;
    note_contact(&rpk, ip, &their);
    let _ = sess.stream.set_read_timeout(Some(Duration::from_secs(60)));
    let msg = sess.recv()?.to_vec();
    match msg[0] {
        M_PING => {
            merge_roster_bytes(&rpk, &msg[1..]);
            let pong = {
                let g = st();
                W::new(M_PONG).bytes(&roster_for(&g, &rpk)).0
            };
            sess.send(&pong)
        }
        M_OFFER => recv::receive(sess, rpk, &msg),
        M_TEXT => recv::receive_text(sess, rpk, &msg[1..]),
        M_UPD_GET if st().cfg.is_own(&rpk) => update::serve(&mut sess),
        _ => Err("unexpected message".into()),
    }
}

/// A paired device just proved who it is from `ip`: remember where it lives, when it was last
/// seen, which version it runs (a newer one is offered as an update, by your own devices only)
/// and where it says it can be reached from the internet.
pub fn note_contact(k: &Key, ip: IpAddr, hello: &Hello) {
    let ip = canonical(ip);
    if let Some(seen) = hello.seen {
        inet::note_seen(seen);
    }
    let addrs_changed = inet::store_peer_addrs(k, &hello.addrs);
    let mut g = st();
    g.set_presence(k, Presence::Online);
    let ip_s = ip.to_string();
    let now = now_ms();
    let mut changed = addrs_changed;
    let mut own = false;
    if let Some(p) = g.cfg.peer_mut(k) {
        own = p.is_own();
        // The last address is for the local network (where the device listens on its own port);
        // from the internet it is reached through the addresses it announces instead.
        let addr = is_local_ip(&ip).then_some(ip_s);
        if p.addr != addr || p.port != hello.port {
            p.addr = addr;
            p.port = hello.port;
            changed = true;
        }
        if hello.version.is_some() && p.version != hello.version {
            p.version = hello.version.clone();
            changed = true;
        }
        // Saved at most every 10 minutes: "seen 2 h ago" doesn't need more.
        if now.saturating_sub(p.last_seen) > 600_000 {
            changed = true;
        }
        p.last_seen = now;
    }
    if changed {
        g.save();
    }
    let peer_updates = g.cfg.peer_updates;
    drop(g);
    state::notify();
    if let Some(v) = &hello.version
        && own
        && peer_updates
        && update::is_newer(v, crate::util::VERSION)
    {
        update::fetch_from_peer_later(*k, v.clone());
    }
}

// ---------- UDP: find + pairing/invite beacons ----------

fn find_key(sk: &Key, pk: &Key) -> Option<[u8; 32]> {
    Some(mac(&x25519(sk, pk)?, &[b"edgedrop find v1"]))
}

fn udp_loop(us: UdpSocket) {
    let mut buf = [0u8; 1500];
    loop {
        // Windows reports ICMP "port unreachable" as an error on the next recv; just carry on.
        let Ok((n, src)) = us.recv_from(&mut buf) else { continue };
        let p = &buf[..n];
        if n == 36 && p.starts_with(b"EDF1") {
            answer_find(&us, p, src);
        } else if n == 36 && p.starts_with(b"EDI1") {
            if let Some(k) = invite::lan_key() {
                lan_answer(&us, &k, b"EDJ1", p, src);
            }
        } else if p.starts_with(b"EDP1") {
            pair::on_beacon(p, src);
        }
    }
}

fn answer_find(us: &UdpSocket, p: &[u8], src: SocketAddr) {
    let (sk, peers) = {
        let g = st();
        (g.sk, g.cfg.active_peers().filter(|p| !p.expired()).filter_map(|p| p.key()).collect::<Vec<_>>())
    };
    for pk in peers {
        let Some(k) = find_key(&sk, &pk) else { continue };
        if lan_answer(us, &k, b"EDA1", p, src) {
            return;
        }
    }
}

/// Answer a 36-byte LAN query (magic, nonce, tag) if its tag was made with `k`.
fn lan_answer(us: &UdpSocket, k: &[u8; 32], magic: &[u8; 4], p: &[u8], src: SocketAddr) -> bool {
    let (nonce, tag) = (&p[4..20], &p[20..36]);
    if !crate::util::ct_eq(&mac(k, &[b"q", nonce])[..16], tag) {
        return false;
    }
    let pb = st().cfg.port.to_be_bytes();
    let reply = W(magic.to_vec()).bytes(nonce).bytes(&mac(k, &[b"a", nonce, &pb])[..16]).bytes(&pb).0;
    let _ = us.send_to(&reply, src);
    true
}

/// Broadcast "where is <peer>?" on every local network. Only that peer can answer.
pub fn find_peer(sk: &Key, pk: &Key, port: u16) -> Option<SocketAddr> {
    let mut ports = vec![port];
    if port != DEFAULT_PORT {
        ports.push(DEFAULT_PORT);
    }
    lan_find(&find_key(sk, pk)?, b"EDF1", b"EDA1", &ports)
}

/// Broadcast a query keyed with `k`; returns where the one device that knows `k` answered from.
pub fn lan_find(k: &[u8; 32], q_magic: &[u8; 4], a_magic: &[u8; 4], ports: &[u16]) -> Option<SocketAddr> {
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    sock.set_broadcast(true).ok()?;
    let nonce = random::<16>();
    let q = W(q_magic.to_vec()).bytes(&nonce).bytes(&mac(k, &[b"q", &nonce])[..16]).0;
    let targets = win::broadcast_addrs();
    let mut buf = [0u8; 64];
    for _attempt in 0..4 {
        for t in &targets {
            for p in ports {
                let _ = sock.send_to(&q, (*t, *p));
            }
        }
        let until = Instant::now() + Duration::from_millis(350);
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            if left.is_zero() || sock.set_read_timeout(Some(left)).is_err() {
                break;
            }
            let Ok((n, src)) = sock.recv_from(&mut buf) else { continue };
            if n != 38 || !buf.starts_with(a_magic) || buf[4..20] != nonce {
                continue;
            }
            let pb = [buf[36], buf[37]];
            if crate::util::ct_eq(&mac(k, &[b"a", &nonce, &pb])[..16], &buf[20..36]) {
                return Some(SocketAddr::new(src.ip(), u16::from_be_bytes(pb)));
            }
        }
    }
    None
}

// ---------- connecting ----------

type Attempt = Box<dyn FnOnce() -> Option<(TcpStream, SocketAddr)> + Send>;

fn dial(sa: SocketAddr, timeout: Duration) -> Attempt {
    Box::new(move || TcpStream::connect_timeout(&sa, timeout).ok().map(|s| (s, sa)))
}

/// Run connection attempts side by side; the first TCP connection that works wins (the others
/// are closed as they finish). None if all fail within `timeout`.
pub fn race(attempts: Vec<Attempt>, timeout: Duration) -> Option<(TcpStream, SocketAddr)> {
    let n = attempts.len();
    let (tx, rx) = mpsc::channel();
    for a in attempts {
        let tx = tx.clone();
        spawn("dial", move || {
            let _ = tx.send(a());
        });
    }
    drop(tx);
    let deadline = Instant::now() + timeout;
    for _ in 0..n {
        let left = deadline.checked_duration_since(Instant::now())?;
        match rx.recv_timeout(left) {
            Ok(Some(won)) => return Some(won),
            Ok(None) => continue,
            Err(_) => return None,
        }
    }
    None
}

/// Open an authenticated session to a paired device: its last known address first; then the
/// local network and the internet addresses it announced, side by side; then its DHT note.
pub fn connect_peer(pk: &Key) -> R<Session> {
    let (sk, addr, port, expired, internet) = {
        let g = st();
        let p = g.cfg.peer(pk).filter(|p| !p.removed).ok_or("Not paired")?;
        (g.sk, p.addr.as_deref().and_then(|a| a.parse::<IpAddr>().ok()), p.port, p.expired(), g.cfg.internet)
    };
    if expired {
        return Err("Pairing ended".into());
    }
    let hello = my_hello(None);
    let shake = |s: TcpStream, sa: SocketAddr| -> R<Session> {
        prep(&s);
        let (sess, their) = proto::initiate(s, &sk, pk, &hello)?;
        note_contact(pk, sa.ip(), &their);
        Ok(sess)
    };
    let last = addr.map(|ip| SocketAddr::new(ip, port));
    if let Some(sa) = last {
        match TcpStream::connect_timeout(&sa, Duration::from_millis(800)) {
            Ok(s) => match shake(s, sa) {
                Ok(sess) => return Ok(sess),
                Err(e) => log!("connect {sa} failed: {e}"),
            },
            Err(e) => log!("connect {sa} failed: {e}"),
        }
    }
    let mut tried: Vec<SocketAddr> = last.into_iter().collect();
    let mut attempts: Vec<Attempt> = Vec::new();
    let pk2 = *pk;
    attempts.push(Box::new(move || {
        let sa = find_peer(&sk, &pk2, port)?;
        TcpStream::connect_timeout(&sa, Duration::from_secs(3)).ok().map(|s| (s, sa))
    }));
    for a in inet::candidates(pk, false) {
        if !tried.contains(&a) {
            tried.push(a);
            attempts.push(dial(a, Duration::from_secs(4)));
        }
    }
    let mut last_err = "Offline (not found on the network)".to_string();
    if let Some((s, sa)) = race(attempts, Duration::from_secs(5)) {
        match shake(s, sa) {
            Ok(sess) => return Ok(sess),
            Err(e) => {
                log!("connect {sa} failed: {e}");
                last_err = format!("Offline ({e})");
            }
        }
    }
    if internet {
        let fresh: Vec<Attempt> = inet::candidates(pk, true)
            .into_iter()
            .filter(|a| !tried.contains(a))
            .map(|a| dial(a, Duration::from_secs(4)))
            .collect();
        if !fresh.is_empty()
            && let Some((s, sa)) = race(fresh, Duration::from_secs(5))
        {
            return shake(s, sa).map_err(|e| {
                log!("connect {sa} (from the DHT) failed: {e}");
                format!("Offline ({e})")
            });
        }
    }
    Err(last_err)
}

// ---------- roster: every device of the owner learns about the others ----------

fn roster_entry(w: W, k: &Key, name: &str, port: u16, at: u64, removed: bool) -> W {
    w.bytes(k).str(name).u16(port).u64(at).u8(removed as u8)
}

/// This device plus its own other devices. Other people's devices are never listed.
pub fn roster_bytes(g: &Shared) -> Vec<u8> {
    let entries: Vec<_> = g.cfg.peers.iter().filter(|p| p.is_own()).filter_map(|p| Some((p.key()?, p))).collect();
    let mut w = W::default().u16(entries.len() as u16 + 1);
    w = roster_entry(w, &g.pk, &g.cfg.device_name, g.cfg.port, g.cfg.name_updated_at, false);
    for (k, p) in entries {
        w = roster_entry(w, &k, &p.name, p.port, p.updated_at, p.removed);
    }
    w.0
}

/// What `to` gets: the whole roster for one of our own devices; just this device (so a rename
/// still reaches them) for someone else's.
pub fn roster_for(g: &Shared, to: &Key) -> Vec<u8> {
    if g.cfg.is_own(to) {
        roster_bytes(g)
    } else {
        roster_entry(W::default().u16(1), &g.pk, &g.cfg.device_name, g.cfg.port, g.cfg.name_updated_at, false).0
    }
}

/// Last-writer-wins merge. Returns true if anything changed.
pub fn merge_roster(g: &mut Shared, b: &[u8]) -> R<bool> {
    let mut r = Rd::new(b);
    let n = r.u16()?.min(64);
    let mut changed = false;
    for _ in 0..n {
        let (k, name, port, at, removed) = (r.key()?, r.str()?, r.u16()?, r.u64()?, r.u8()? != 0);
        if k == g.pk || at > now_ms() + 86_400_000 {
            continue; // ourselves, or a timestamp from the far future
        }
        let name = crate::util::truncate_utf8(&name, 48).to_string();
        let room = g.cfg.peers.len() < 32;
        match g.cfg.peer_mut(&k) {
            Some(p) if !p.is_own() => {} // someone else's device: only they can tell us about it
            Some(p) if at > p.updated_at => {
                p.name = name;
                p.port = port;
                p.updated_at = at;
                p.removed = removed;
                changed = true;
            }
            Some(_) => {}
            None if room => {
                g.cfg.peers.push(crate::config::Peer { pubkey: hex(&k), name, port, updated_at: at, removed, ..Default::default() });
                changed = true;
            }
            None => {}
        }
    }
    Ok(changed)
}

/// Someone else's device only gets to rename itself.
fn merge_self_entry(g: &mut Shared, from: &Key, b: &[u8]) -> R<bool> {
    let mut r = Rd::new(b);
    let n = r.u16()?.min(64);
    for _ in 0..n {
        let (k, name, port, at, _removed) = (r.key()?, r.str()?, r.u16()?, r.u64()?, r.u8()?);
        if k != *from || at > now_ms() + 86_400_000 {
            continue;
        }
        if let Some(p) = g.cfg.peer_mut(&k)
            && at > p.updated_at
        {
            p.name = crate::util::truncate_utf8(&name, 48).to_string();
            p.port = port;
            p.updated_at = at;
            return Ok(true);
        }
    }
    Ok(false)
}

fn merge_roster_bytes(from: &Key, b: &[u8]) {
    let mut g = st();
    let res = if g.cfg.is_own(from) { merge_roster(&mut g, b) } else { merge_self_entry(&mut g, from, b) };
    match res {
        Ok(true) => {
            g.save();
            drop(g);
            shell::peers_changed();
            state::notify();
            inet::poke(); // devices learned from the roster get a DHT note too
        }
        Ok(false) => {}
        Err(e) => log!("bad roster: {e}"),
    }
}

// ---------- presence ----------

pub fn ping(pk: &Key) -> R<()> {
    let mut sess = connect_peer(pk)?;
    let msg = {
        let g = st();
        W::new(M_PING).bytes(&roster_for(&g, pk)).0
    };
    sess.send(&msg)?;
    let resp = sess.recv()?.to_vec();
    if resp[0] != M_PONG {
        return Err("unexpected reply".into());
    }
    merge_roster_bytes(pk, &resp[1..]);
    Ok(())
}

/// Check the tiles' devices in the background (called when the strip expands).
pub fn refresh_presence(max_age: Duration) {
    let todo: Vec<Key> = {
        let mut g = st();
        let keys: Vec<Key> = g.tile_peers().into_iter().map(|(k, _)| k).filter(|k| g.cfg.is_trusted(k)).collect();
        let mut todo = Vec::new();
        for k in keys {
            if g.pinging.contains(&k) {
                continue;
            }
            let fresh = g.presence.get(&k).and_then(|p| p.1).is_some_and(|t| t.elapsed() < max_age);
            if !fresh {
                if g.presence(&k) == Presence::Unknown {
                    g.set_presence(&k, Presence::Checking);
                }
                g.pinging.push(k);
                todo.push(k);
            }
        }
        todo
    };
    if !todo.is_empty() {
        state::notify();
    }
    for k in todo {
        spawn("ping", move || {
            let ok = ping(&k).is_ok();
            let mut g = st();
            g.pinging.retain(|x| *x != k);
            if !ok {
                g.set_presence(&k, Presence::Offline);
            }
            state::notify();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Peer, PeerKind};
    use crate::util::generate_secret;

    fn shared(name: &str) -> Shared {
        let cfg = Config { device_name: name.into(), name_updated_at: 1, port: 1, receive_dir: ".".into(), ..Config::default() };
        Shared::new(cfg, generate_secret())
    }

    fn peer_of(s: &Shared, at: u64) -> Peer {
        Peer { pubkey: hex(&s.pk), name: s.cfg.device_name.clone(), port: 1, updated_at: at, ..Default::default() }
    }

    #[test]
    fn roster_spreads_and_removal_wins() {
        let (mut a, mut b, c) = (shared("A"), shared("B"), shared("C"));
        // A knows B and C; B only knows A.
        a.cfg.peers = vec![peer_of(&b, 10), peer_of(&c, 10)];
        b.cfg.peers = vec![peer_of(&a, 10)];
        assert!(merge_roster(&mut b, &roster_bytes(&a)).unwrap());
        assert!(b.cfg.is_trusted(&c.pk));
        assert!(b.cfg.peer(&b.pk).is_none(), "never lists itself");

        // A unpairs C later; B learns it and does not resurrect C from older data.
        a.cfg.peers[1].removed = true;
        a.cfg.peers[1].updated_at = 20;
        assert!(merge_roster(&mut b, &roster_bytes(&a)).unwrap());
        assert!(!b.cfg.is_trusted(&c.pk));
        let stale = {
            let mut old = shared("X");
            old.pk = a.pk;
            old.cfg.peers = vec![peer_of(&c, 10)];
            roster_bytes(&old)
        };
        assert!(!merge_roster(&mut b, &stale).unwrap());
        assert!(!b.cfg.is_trusted(&c.pk));
    }

    #[test]
    fn other_peoples_devices_stay_out_of_rosters() {
        let (mut a, mut b, friend) = (shared("A"), shared("B"), shared("Friend"));
        let mut f = peer_of(&friend, 10);
        f.kind = PeerKind::Person;
        a.cfg.peers = vec![peer_of(&b, 10), f.clone()];
        b.cfg.peers = vec![peer_of(&a, 10)];
        // My other device never learns about my friend...
        merge_roster(&mut b, &roster_bytes(&a)).unwrap();
        assert!(b.cfg.peer(&friend.pk).is_none());
        // ...and my friend only ever hears about this one device.
        let to_friend = roster_for(&a, &friend.pk);
        assert_eq!(Rd::new(&to_friend).u16().unwrap(), 1);
        // A roster from one of my devices can't unpair (or rename) my friend.
        let mut f_removed = f.clone();
        f_removed.removed = true;
        f_removed.kind = PeerKind::Own;
        f_removed.updated_at = 99;
        b.cfg.peers.push(f_removed);
        merge_roster(&mut a, &roster_bytes(&b)).unwrap();
        assert!(a.cfg.is_trusted(&friend.pk));
        assert_eq!(a.cfg.peer(&friend.pk).unwrap().kind, PeerKind::Person);
        // The friend can rename itself, but can't add devices to my list.
        let mut fr = friend;
        fr.cfg.device_name = "Friend's laptop".into();
        fr.cfg.name_updated_at = 50;
        fr.cfg.peers = vec![peer_of(&b, 10)];
        let fpk = fr.pk;
        assert!(merge_self_entry(&mut a, &fpk, &roster_bytes(&fr)).unwrap());
        assert_eq!(a.cfg.peer(&fpk).unwrap().name, "Friend's laptop");
        assert_eq!(a.cfg.peers.len(), 2);
    }

    #[test]
    fn local_addresses() {
        for s in ["192.168.1.2", "10.0.0.1", "127.0.0.1", "169.254.3.4", "fe80::1", "fd12::3", "::ffff:192.168.1.9"] {
            assert!(is_local_ip(&s.parse().unwrap()), "{s}");
        }
        for s in ["8.8.8.8", "2a00:1450::1", "100.64.0.1"] {
            assert!(!is_local_ip(&s.parse().unwrap()), "{s}");
        }
        assert_eq!(canonical("::ffff:8.8.8.8".parse().unwrap()), "8.8.8.8".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn race_takes_the_first_working_connection() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let good = l.local_addr().unwrap();
        let dead = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap(); // closed again
        let started = Instant::now();
        let won = race(vec![dial(dead, Duration::from_secs(2)), dial(good, Duration::from_secs(2))], Duration::from_secs(3));
        assert_eq!(won.map(|w| w.1), Some(good));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(race(vec![dial(dead, Duration::from_millis(300))], Duration::from_secs(1)).is_none());
    }
}
