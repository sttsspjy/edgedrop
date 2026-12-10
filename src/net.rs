//! Listening, finding paired devices on the LAN, and presence checks.
//!
//! Idle cost: two threads blocked in accept()/recv_from(). Nothing is sent on the network
//! unless the user hovers the strip (presence check), drops a file, or is pairing.
//!
//! Finding a device whose IP changed: a UDP broadcast carrying a nonce and a tag
//! MAC'd with a key only the two paired devices can derive (X25519 of their static keys).
//! Other machines, including stock LocalSend, cannot tell what the packet is or who it is for,
//! and nobody replies to it except the device it is meant for.

use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::proto::{self, Hello, M_OFFER, M_PING, M_PONG, M_TEXT, M_UPD_GET, Rd, Session, W};
use crate::state::{self, Presence, Shared, st};
use crate::util::{DEFAULT_PORT, Key, R, err, hex, mac, now_ms, random, x25519};
use crate::{log, pair, recv, shell, update, win};

const MAX_CONNS: usize = 24;
static CONNS: AtomicUsize = AtomicUsize::new(0);

pub fn start() -> R<()> {
    let port = st().cfg.port;
    let tl = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))
        .map_err(|e| format!("Port {port} is already in use ({e}). Is another copy of EdgeDrop running?"))?;
    let us = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)).map_err(|e| format!("UDP port {port}: {e}"))?;
    us.set_broadcast(true).map_err(err)?;
    spawn("tcp-listen", move || accept_loop(tl));
    spawn("udp-listen", move || udp_loop(us));
    Ok(())
}

pub fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    let _ = thread::Builder::new().name(name.into()).stack_size(256 * 1024).spawn(f);
}

fn accept_loop(tl: TcpListener) {
    for conn in tl.incoming() {
        let Ok(s) = conn else {
            thread::sleep(Duration::from_millis(50));
            continue;
        };
        if CONNS.fetch_add(1, Ordering::SeqCst) >= MAX_CONNS {
            CONNS.fetch_sub(1, Ordering::SeqCst);
            continue; // dropped
        }
        spawn("conn", move || {
            let from = s.peer_addr().map(|a| a.to_string()).unwrap_or_default();
            if let Err(e) = handle_conn(s) {
                log!("incoming from {from}: {e}");
            }
            CONNS.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

pub fn prep(s: &TcpStream) {
    let _ = s.set_nodelay(true);
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(30)));
}

fn handle_conn(mut s: TcpStream) -> R<()> {
    prep(&s);
    let ip = s.peer_addr().map_err(err)?.ip();
    let mut mode = [0u8];
    s.read_exact(&mut mode).map_err(err)?;
    match mode[0] {
        b'S' => session_in(s, ip),
        b'P' => pair::respond(s, ip),
        _ => Ok(()), // not ours: silently close
    }
}

fn session_in(s: TcpStream, ip: IpAddr) -> R<()> {
    let (sk, hello) = {
        let g = st();
        (g.sk, proto::hello_bytes(g.cfg.port, &g.cfg.device_name))
    };
    let (mut sess, rpk, their) = proto::respond(s, &sk, &hello, |k| st().cfg.is_trusted(k))?;
    note_contact(&rpk, ip, &their);
    let _ = sess.stream.set_read_timeout(Some(Duration::from_secs(60)));
    let msg = sess.recv()?.to_vec();
    match msg[0] {
        M_PING => {
            merge_roster_bytes(&msg[1..]);
            let pong = {
                let g = st();
                W::new(M_PONG).bytes(&roster_bytes(&g)).0
            };
            sess.send(&pong)
        }
        M_OFFER => recv::receive(sess, rpk, &msg),
        M_TEXT => recv::receive_text(sess, rpk, &msg[1..]),
        M_UPD_GET => update::serve(&mut sess),
        _ => Err("unexpected message".into()),
    }
}

/// A paired device just proved who it is from `ip`: remember where it lives, when it was last
/// seen and which version it runs (a newer one is offered as an update).
pub fn note_contact(k: &Key, ip: IpAddr, hello: &Hello) {
    let mut g = st();
    g.set_presence(k, Presence::Online);
    let ip_s = ip.to_string();
    let now = now_ms();
    let mut changed = false;
    if let Some(p) = g.cfg.peer_mut(k) {
        if p.addr.as_deref() != Some(&ip_s) || p.port != hello.port {
            p.addr = Some(ip_s);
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
    if let Some(v) = &hello.version && peer_updates && update::is_newer(v, crate::util::VERSION) {
        update::fetch_from_peer_later(*k, v.clone());
    }
}

// ---------- UDP: find + pairing beacons ----------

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
        } else if p.starts_with(b"EDP1") {
            pair::on_beacon(p, src);
        }
    }
}

fn answer_find(us: &UdpSocket, p: &[u8], src: SocketAddr) {
    let (sk, port, peers) = {
        let g = st();
        (g.sk, g.cfg.port, g.cfg.active_peers().filter_map(|p| p.key()).collect::<Vec<_>>())
    };
    let (nonce, tag) = (&p[4..20], &p[20..36]);
    for pk in peers {
        let Some(k) = find_key(&sk, &pk) else { continue };
        if crate::util::ct_eq(&mac(&k, &[b"q", nonce])[..16], tag) {
            let pb = port.to_be_bytes();
            let reply = W(b"EDA1".to_vec()).bytes(nonce).bytes(&mac(&k, &[b"a", nonce, &pb])[..16]).bytes(&pb).0;
            let _ = us.send_to(&reply, src);
            return;
        }
    }
}

/// Broadcast "where is <peer>?" on every local network. Only that peer can answer.
pub fn find_peer(sk: &Key, pk: &Key, port: u16) -> Option<SocketAddr> {
    let k = find_key(sk, pk)?;
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    sock.set_broadcast(true).ok()?;
    let nonce = random::<16>();
    let q = W(b"EDF1".to_vec()).bytes(&nonce).bytes(&mac(&k, &[b"q", &nonce])[..16]).0;
    let targets = win::broadcast_addrs();
    let mut ports = vec![port];
    if port != DEFAULT_PORT {
        ports.push(DEFAULT_PORT);
    }
    let mut buf = [0u8; 64];
    for _attempt in 0..4 {
        for t in &targets {
            for p in &ports {
                let _ = sock.send_to(&q, (*t, *p));
            }
        }
        let until = Instant::now() + Duration::from_millis(350);
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            if left.is_zero() || sock.set_read_timeout(Some(left)).is_err() {
                break;
            }
            let Ok((n, src)) = sock.recv_from(&mut buf) else { continue };
            if n != 38 || !buf.starts_with(b"EDA1") || buf[4..20] != nonce {
                continue;
            }
            let pb = [buf[36], buf[37]];
            if crate::util::ct_eq(&mac(&k, &[b"a", &nonce, &pb])[..16], &buf[20..36]) {
                return Some(SocketAddr::new(src.ip(), u16::from_be_bytes(pb)));
            }
        }
    }
    None
}

/// Open an authenticated session to a paired device: last known address first, then a find.
pub fn connect_peer(pk: &Key) -> R<Session> {
    let (sk, hello, addr, port) = {
        let g = st();
        let p = g.cfg.peer(pk).filter(|p| !p.removed).ok_or("Not paired")?;
        (
            g.sk,
            proto::hello_bytes(g.cfg.port, &g.cfg.device_name),
            p.addr.as_deref().and_then(|a| a.parse::<IpAddr>().ok()),
            p.port,
        )
    };
    let try_at = |sa: SocketAddr, timeout: Duration| -> R<Session> {
        let s = TcpStream::connect_timeout(&sa, timeout).map_err(err)?;
        prep(&s);
        let (sess, their) = proto::initiate(s, &sk, pk, &hello)?;
        note_contact(pk, sa.ip(), &their);
        Ok(sess)
    };
    if let Some(ip) = addr {
        match try_at(SocketAddr::new(ip, port), Duration::from_millis(800)) {
            Ok(sess) => return Ok(sess),
            Err(e) => log!("connect {ip}:{port} failed: {e}"),
        }
    }
    let sa = find_peer(&sk, pk, port).ok_or("Offline (not found on the network)")?;
    try_at(sa, Duration::from_secs(3)).map_err(|e| {
        log!("connect {sa} (found) failed: {e}");
        format!("Offline ({e})")
    })
}

// ---------- roster: every device of the owner learns about the others ----------

pub fn roster_bytes(g: &Shared) -> Vec<u8> {
    let entries: Vec<_> = g.cfg.peers.iter().filter_map(|p| Some((p.key()?, p))).collect();
    let mut w = W::default().u16(entries.len() as u16 + 1);
    w = w.bytes(&g.pk).str(&g.cfg.device_name).u16(g.cfg.port).u64(g.cfg.name_updated_at).u8(0);
    for (k, p) in entries {
        w = w.bytes(&k).str(&p.name).u16(p.port).u64(p.updated_at).u8(p.removed as u8);
    }
    w.0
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
            Some(p) if at > p.updated_at => {
                p.name = name;
                p.port = port;
                p.updated_at = at;
                p.removed = removed;
                changed = true;
            }
            Some(_) => {}
            None if room => {
                g.cfg.peers.push(crate::config::Peer {
                    pubkey: hex(&k),
                    name,
                    alias: None,
                    addr: None,
                    port,
                    updated_at: at,
                    removed,
                    last_seen: 0,
                    version: None,
                });
                changed = true;
            }
            None => {}
        }
    }
    Ok(changed)
}

fn merge_roster_bytes(b: &[u8]) {
    let mut g = st();
    match merge_roster(&mut g, b) {
        Ok(true) => {
            g.save();
            drop(g);
            shell::peers_changed();
            state::notify();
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
        W::new(M_PING).bytes(&roster_bytes(&g)).0
    };
    sess.send(&msg)?;
    let resp = sess.recv()?.to_vec();
    if resp[0] != M_PONG {
        return Err("unexpected reply".into());
    }
    merge_roster_bytes(&resp[1..]);
    Ok(())
}

/// Check the tiles' devices in the background (called when the strip expands).
pub fn refresh_presence(max_age: Duration) {
    let todo: Vec<Key> = {
        let mut g = st();
        let keys: Vec<Key> = g.tile_peers().into_iter().map(|(k, _)| k).collect();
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
    use crate::config::{Config, Peer};
    use crate::util::generate_secret;

    fn shared(name: &str) -> Shared {
        let cfg = Config { device_name: name.into(), name_updated_at: 1, port: 1, receive_dir: ".".into(), ..Config::default() };
        Shared::new(cfg, generate_secret())
    }

    fn peer_of(s: &Shared, at: u64) -> Peer {
        Peer {
            pubkey: hex(&s.pk),
            name: s.cfg.device_name.clone(),
            alias: None,
            addr: None,
            port: 1,
            updated_at: at,
            removed: false,
            last_seen: 0,
            version: None,
        }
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
}
