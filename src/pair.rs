//! Pairing: the only time an EdgeDrop device announces itself on the network.
//!
//! Turn on "Pair new device" on both of your devices within two minutes. They find each
//! other with a short-lived UDP beacon, run a Noise XX handshake, and each shows a 6-digit
//! code. Confirm on both screens that the codes match, and they trust each other's keys
//! from then on. Devices already paired with either side learn about the new one too.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::config::{Peer, PeerKind};
use crate::proto::{self, Hello, M_PAIR_NO, M_PAIR_YES, M_PING, Session, W};
use crate::state::{self, Flash, Presence, st};
use crate::util::{DEFAULT_PORT, Key, R, err, hex, now_ms};
use crate::{inet, log, net, win};

const WINDOW: Duration = Duration::from_secs(120);
static BUSY: AtomicBool = AtomicBool::new(false);
static BEACON_RUNNING: AtomicBool = AtomicBool::new(false);

struct BusyGuard;
impl Drop for BusyGuard {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::SeqCst);
    }
}

pub fn start() {
    st().pairing_until = Some(Instant::now() + WINDOW);
    state::notify();
    if !BEACON_RUNNING.swap(true, Ordering::SeqCst) {
        net::spawn("pair-beacon", beacon_loop);
    }
}

pub fn cancel() {
    st().pairing_until = None;
    state::notify();
}

pub fn active() -> bool {
    st().pairing_active()
}

fn beacon_loop() {
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).and_then(|s| s.set_broadcast(true).map(|_| s));
    if let Ok(sock) = sock {
        while active() {
            let pkt = {
                let g = st();
                W(b"EDP1".to_vec())
                    .bytes(&g.pk)
                    .u16(g.cfg.port)
                    .str(crate::util::truncate_utf8(&g.cfg.device_name, 48))
                    .0
            };
            let my_port = st().cfg.port;
            // Our own port plus the default range, so test instances on one PC also meet.
            let mut ports: Vec<u16> = (DEFAULT_PORT..DEFAULT_PORT + 4).collect();
            if !ports.contains(&my_port) {
                ports.push(my_port);
            }
            for b in win::broadcast_addrs() {
                for p in &ports {
                    let _ = sock.send_to(&pkt, (b, *p));
                }
            }
            thread::sleep(Duration::from_millis(1000));
        }
    }
    BEACON_RUNNING.store(false, Ordering::SeqCst);
    state::notify(); // pairing window closed: repaint the tile
}

/// A beacon from another device in pairing mode. The device with the smaller key dials.
pub fn on_beacon(p: &[u8], src: SocketAddr) {
    let parsed = (|| -> R<(Key, u16)> {
        let mut r = proto::Rd::new(&p[4..]);
        Ok((r.key()?, r.u16()?))
    })();
    let Ok((their_pk, port)) = parsed else { return };
    {
        let g = st();
        if !g.pairing_active() || their_pk == g.pk || g.cfg.is_trusted(&their_pk) || g.pk > their_pk {
            return;
        }
    }
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    net::spawn("pair-out", move || {
        let _busy = BusyGuard;
        if let Err(e) = initiate(src.ip(), port, &their_pk) {
            log!("pairing (outgoing) ended: {e}");
        }
    });
}

fn initiate(ip: IpAddr, port: u16, their_pk: &Key) -> R<()> {
    let s = TcpStream::connect_timeout(&SocketAddr::new(ip, port), Duration::from_secs(3)).map_err(err)?;
    net::prep(&s);
    let (sk, hello) = my_hello();
    let paired = proto::pair_initiate(s, &sk, &hello)?;
    if &paired.their_pk != their_pk {
        return Err("beacon and handshake keys differ".into());
    }
    confirm(paired, ip)
}

/// Incoming 'P' connection (mode byte already read).
pub fn respond(s: TcpStream, ip: IpAddr) -> R<()> {
    if !active() || BUSY.swap(true, Ordering::SeqCst) {
        return Ok(()); // not pairing: stay silent
    }
    let _busy = BusyGuard;
    let (sk, hello) = my_hello();
    let paired = proto::pair_respond(s, &sk, &hello)?;
    if st().cfg.is_trusted(&paired.their_pk) {
        return Err("already paired".into());
    }
    confirm(paired, ip)
}

fn my_hello() -> (Key, Vec<u8>) {
    let hello = net::my_hello(None);
    (st().sk, hello)
}

fn auto_accept() -> bool {
    // Debug builds only: lets the scripted two-instance test pair without clicking.
    cfg!(debug_assertions) && std::env::var_os("EDGEDROP_TEST_AUTOPAIR").is_some()
}

fn confirm(p: proto::Paired, ip: IpAddr) -> R<()> {
    let mut sess = p.session;
    let name = crate::util::truncate_utf8(&p.hello.name, 48).to_string();
    let code = proto::pairing_code(&p.handshake_hash);
    let _ = sess.stream.set_read_timeout(Some(Duration::from_secs(150)));

    let yes = auto_accept()
        || win::ask(
            "EdgeDrop - pair a device",
            &format!(
                "Pair with \u{201c}{name}\u{201d}?\n\n\
                 The other device should be showing this same code:\n\n\
                 \u{2003}\u{2003}\u{2003}{code}\n\n\
                 Only say Yes if the codes match and the device is yours.\n\
                 It will be able to send files to this PC without asking."
            ),
        );
    let _ = sess.send(&[if yes { M_PAIR_YES } else { M_PAIR_NO }]);
    if !yes {
        return Err("declined here".into());
    }
    let theirs = sess.recv().map(|m| m[0]).unwrap_or(M_PAIR_NO);
    if theirs != M_PAIR_YES {
        win::info("EdgeDrop", &format!("Pairing was cancelled on \u{201c}{name}\u{201d}."));
        return Err("declined there".into());
    }
    st().pairing_until = None;
    adopt(sess, p.their_pk, &p.hello, ip, PeerKind::Own, 0);
    Ok(())
}

/// Trust a device both sides just agreed on (pairing or invite). For one of our own devices,
/// swap device lists over the same session so all of them learn about each other; someone
/// else's device is only ever known to this one.
pub fn adopt(mut sess: Session, their_pk: Key, hello: &Hello, ip: IpAddr, kind: PeerKind, expires_at: u64) {
    let name = crate::util::truncate_utf8(&hello.name, 48).to_string();
    let others: Vec<Key> = {
        let mut g = st();
        let alias = g.cfg.peer(&their_pk).and_then(|p| p.alias.clone());
        let entry = Peer {
            pubkey: hex(&their_pk),
            name: name.clone(),
            alias,
            addr: net::is_local_ip(&ip).then(|| ip.to_string()),
            port: hello.port,
            updated_at: now_ms(),
            removed: false,
            last_seen: now_ms(),
            version: hello.version.clone(),
            kind,
            expires_at,
            addrs: hello.addrs.iter().filter(|a| inet::usable(a)).map(|a| a.to_string()).collect(),
        };
        match g.cfg.peer_mut(&their_pk) {
            Some(existing) => *existing = entry,
            None => g.cfg.peers.push(entry),
        }
        g.set_presence(&their_pk, Presence::Online);
        g.flash(Flash::Good, 2000);
        let body = match kind {
            PeerKind::Own => format!("\u{201c}{name}\u{201d} is now one of your devices. Drag files onto its tile to send them."),
            PeerKind::Person => format!("You can now send files to \u{201c}{name}\u{201d}. Drag them onto its tile."),
        };
        g.toast("Paired", body, state::Action::OpenPanel);
        g.save();
        g.cfg.active_peers().filter(|x| x.is_own()).filter_map(|x| x.key()).filter(|k| *k != their_pk).collect()
    };
    log!("paired with {name} ({kind:?})");
    state::notify();

    if kind == PeerKind::Own {
        let mine = {
            let g = st();
            W::new(M_PING).bytes(&net::roster_bytes(&g)).0
        };
        if sess.send(&mine).is_ok()
            && let Ok(m) = sess.recv()
            && m[0] == M_PING
        {
            let m = m[1..].to_vec();
            let mut g = st();
            if net::merge_roster(&mut g, &m).unwrap_or(false) {
                g.save();
            }
        }
        // Tell our other devices about the newcomer right away (they merge our roster on ping).
        for k in others {
            net::spawn("ping", move || {
                let _ = net::ping(&k);
            });
        }
    }
    crate::shell::peers_changed();
    inet::poke(); // leave the new device a DHT note
    state::notify();
}
