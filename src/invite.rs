//! Pairing with a device anywhere, by invite code.
//!
//! One side makes an invite and gets a code like `7KQM-X3WD-9PLA-HN2T`; the other side types it
//! in (read it out on a call, or paste it in a chat). The code is the only secret:
//!
//! - it keys the handshake (Noise XXpsk0), so a device without it fails on the very first
//!   message and gets no answer at all, and both sides know the other one had the code;
//! - the two devices find each other with it: on the local network by a broadcast only the
//!   other side can answer, and over the internet through notes on the DHT that only holders
//!   of the code can find and read (see dht.rs).
//!
//! An invite works once and for 15 minutes. It says whose device the other side will be (one
//! of your own, or someone else's) and for how long the pairing lasts.

use std::net::{IpAddr, SocketAddr, TcpStream};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::config::PeerKind;
use crate::dht::{self, Slot};
use crate::proto::{self, M_INVITE, M_PAIR_YES, Rd, Session, W};
use crate::state::{self, Flash, st};
use crate::util::{DEFAULT_PORT, Key, R, mac, now_ms, random};
use crate::{inet, log, net, pair, win};

pub const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
pub const WINDOW: Duration = Duration::from_secs(15 * 60);
const JOIN_FOR: Duration = Duration::from_secs(3 * 60);
const ROLE_INVITER: u8 = 1;
const ROLE_JOINER: u8 = 2;

/// What the inviter decided: whose device the other one is, and for how long.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Terms {
    pub kind: PeerKind,
    /// 0 = until unpaired.
    pub lifetime_ms: u64,
}

// ---------- codes ----------

fn check_char(data: &str) -> u8 {
    ALPHABET[(mac(b"edgedrop invite check", &[data.as_bytes()])[0] % 32) as usize]
}

/// A fresh code: 15 random characters (75 bits) and a check character, in groups of four.
pub fn new_code() -> String {
    let data: String = random::<15>().iter().map(|b| ALPHABET[(b % 32) as usize] as char).collect();
    let full = format!("{data}{}", check_char(&data) as char);
    full.as_bytes().chunks(4).map(|c| std::str::from_utf8(c).unwrap_or("")).collect::<Vec<_>>().join("-")
}

/// Accepts what people actually type: any case, spaces or dashes, O for 0 and I/L for 1.
/// Returns the 15 data characters.
pub fn normalize(code: &str) -> R<String> {
    let mut s = String::new();
    for c in code.chars() {
        let c = match c.to_ascii_uppercase() {
            ' ' | '-' | '.' | '_' => continue,
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        };
        if !ALPHABET.contains(&(c as u8)) || !c.is_ascii() {
            return Err(format!("\u{201c}{c}\u{201d} can't be in an invite code."));
        }
        s.push(c);
    }
    if s.len() != 16 {
        return Err(format!("An invite code has 16 characters; this one has {}.", s.len()));
    }
    let (data, check) = s.split_at(15);
    if check.as_bytes()[0] != check_char(data) {
        return Err("That code has a typo somewhere. Check it with the other side.".into());
    }
    Ok(data.to_string())
}

/// Everything derived from one code.
#[derive(Clone)]
pub struct Secret([u8; 32]);

impl Secret {
    pub fn from_code(code: &str) -> R<Secret> {
        Ok(Secret(mac(b"edgedrop invite v1", &[normalize(code)?.as_bytes()])))
    }
    fn psk(&self) -> Key {
        mac(&self.0, &[b"psk"])
    }
    fn lan(&self) -> Key {
        mac(&self.0, &[b"lan"])
    }
    fn slot(&self, role: u8) -> Slot {
        Slot::from_secret(&self.0, &[b'n', role])
    }
}

// ---------- the open invite (or the code being joined) ----------

struct Open {
    secret: Secret,
    role: u8,
    terms: Terms,
    until: Instant,
    /// Ended (paired, cancelled or replaced): background work stops.
    done: bool,
    serial: u64,
}

static OPEN: Mutex<Option<Open>> = Mutex::new(None);
static BUSY: AtomicBool = AtomicBool::new(false);

fn open() -> std::sync::MutexGuard<'static, Option<Open>> {
    OPEN.lock().unwrap_or_else(|p| p.into_inner())
}

/// (inviting?, time left) while an invite is open or a code is being joined.
pub fn active() -> Option<(bool, Duration)> {
    let g = open();
    let o = g.as_ref().filter(|o| !o.done)?;
    let left = o.until.checked_duration_since(Instant::now())?;
    Some((o.role == ROLE_INVITER, left))
}

/// The LAN answer key while an invite is open here (only the inviter answers).
pub fn lan_key() -> Option<Key> {
    let g = open();
    g.as_ref().filter(|o| !o.done && o.role == ROLE_INVITER && o.until > Instant::now()).map(|o| o.secret.lan())
}

pub fn cancel() {
    if let Some(o) = open().as_mut() {
        o.done = true;
    }
    state::notify();
}

fn still(serial: u64) -> bool {
    open().as_ref().is_some_and(|o| o.serial == serial && !o.done && o.until > Instant::now())
}

fn start(secret: Secret, role: u8, terms: Terms, for_: Duration) -> u64 {
    let serial = u64::from_be_bytes(random::<8>());
    *open() = Some(Open { secret, role, terms, until: Instant::now() + for_, done: false, serial });
    // Invites are for reaching devices elsewhere: make sure this PC is reachable and looking.
    {
        let mut g = st();
        if !g.cfg.internet {
            g.cfg.internet = true;
            g.save();
        }
    }
    inet::start();
    state::notify();
    serial
}

/// Make an invite. Returns the code to give to the other side.
pub fn create(terms: Terms) -> String {
    create_with(new_code(), terms)
}

/// Debug builds only: an invite with a code chosen by the scripted two-instance test.
#[cfg(debug_assertions)]
pub fn create_with_code(code: &str, terms: Terms) -> R<String> {
    Secret::from_code(code)?;
    Ok(create_with(code.to_string(), terms))
}

fn create_with(code: String, terms: Terms) -> String {
    let secret = Secret::from_code(&code).expect("a valid code");
    let serial = start(secret.clone(), ROLE_INVITER, terms, WINDOW);
    log!("invite opened ({terms:?})");
    net::spawn("invite", move || work(secret, ROLE_INVITER, serial));
    code
}

/// Join with a code from the other side. Runs in the background; the result shows up as a
/// notification (or an error box).
pub fn join(code: &str) -> R<()> {
    let secret = Secret::from_code(code)?;
    let serial = start(secret.clone(), ROLE_JOINER, Terms { kind: PeerKind::Own, lifetime_ms: 0 }, JOIN_FOR);
    log!("joining an invite");
    net::spawn("invite", move || {
        work(secret, ROLE_JOINER, serial);
        let failed = open().as_ref().is_some_and(|o| o.serial == serial && !o.done);
        if failed {
            if let Some(o) = open().as_mut() {
                o.done = true;
            }
            state::notify();
            st().flash(Flash::Bad, 1500);
            let status = inet::status();
            win::error(
                "EdgeDrop - invite",
                &format!(
                    "Couldn't reach the device that made this invite.\n\n\
                     \u{2022} Is the code right, and was it made less than 15 minutes ago?\n\
                     \u{2022} Is EdgeDrop running there?\n\
                     \u{2022} Over the internet, at least one of the two PCs must be reachable: its router has to forward a port (UPnP or NAT-PMP switched on) or it needs IPv6.\n\n\
                     This PC: {}",
                    status.describe()
                ),
            );
        }
    });
    Ok(())
}

/// Background work while an invite is open (inviter) or a code is being joined (joiner):
/// leave a note where this side can be reached, look for the other side's note (and, joining,
/// on the local network), and dial whatever is found.
fn work(secret: Secret, role: u8, serial: u64) {
    let other = if role == ROLE_INVITER { ROLE_JOINER } else { ROLE_INVITER };
    let mut published: Option<Vec<SocketAddr>> = None;
    let mut tried: Vec<SocketAddr> = Vec::new();
    let mut round = 0u32;
    while still(serial) {
        round += 1;
        // Where this side can be reached (once the router has answered).
        let mine = inet::advertised();
        let use_dht = !inet::offline_test();
        if use_dht && !mine.is_empty() && published.as_ref() != Some(&mine) {
            match dht::put(&secret.slot(role), &dht::encode_addrs(&mine)) {
                Ok(()) => published = Some(mine),
                Err(e) => log!("invite note: {e}"),
            }
        }
        if !still(serial) {
            break;
        }
        // The other side: same network first (joiner only; the inviter answers broadcasts).
        let mut targets: Vec<SocketAddr> = Vec::new();
        if role == ROLE_JOINER {
            // The other PC's port isn't known yet: ours, and the default range (as pairing does).
            let mut ports: Vec<u16> = (DEFAULT_PORT..DEFAULT_PORT + 4).collect();
            let mine = st().cfg.port;
            if !ports.contains(&mine) {
                ports.push(mine);
            }
            if let Some(sa) = net::lan_find(&secret.lan(), b"EDI1", b"EDJ1", &ports) {
                targets.push(sa);
            }
        }
        if targets.is_empty()
            && use_dht
            && let Some((_, addrs)) = dht::get(&secret.slot(other)).as_deref().and_then(dht::decode_addrs)
        {
            // Retry an address only every few rounds (the other side may come up later).
            targets.extend(addrs.into_iter().filter(|a| inet::usable(a) && (!tried.contains(a) || round.is_multiple_of(4))));
        }
        if !targets.is_empty() && still(serial) {
            tried.extend(targets.iter().copied());
            let attempts = targets.iter().map(|a| {
                let a = *a;
                Box::new(move || TcpStream::connect_timeout(&a, Duration::from_secs(4)).ok().map(|s| (s, a)))
                    as Box<dyn FnOnce() -> Option<(TcpStream, SocketAddr)> + Send>
            });
            if let Some((s, sa)) = net::race(attempts.collect(), Duration::from_secs(5)) {
                match dial(s, sa.ip()) {
                    Ok(()) => return,
                    Err(e) => log!("invite: {sa}: {e}"),
                }
            }
        }
        // Wait a little between rounds, waking early if it ends.
        let pause = if role == ROLE_JOINER { 4 } else { 8 };
        for _ in 0..pause * 4 {
            if !still(serial) {
                return;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

/// Tests only: show an open invite on the panel without starting any network work.
#[cfg(test)]
pub fn preview_open(inviting: bool) {
    let role = if inviting { ROLE_INVITER } else { ROLE_JOINER };
    let terms = Terms { kind: PeerKind::Person, lifetime_ms: 0 };
    *open() = Some(Open { secret: Secret([0; 32]), role, terms, until: Instant::now() + Duration::from_secs(14 * 60 + 32), done: false, serial: 1 });
}

fn current() -> Option<(Secret, u8, Terms)> {
    let g = open();
    g.as_ref().filter(|o| !o.done && o.until > Instant::now()).map(|o| (o.secret.clone(), o.role, o.terms))
}

/// Outgoing invite handshake.
fn dial(s: TcpStream, ip: IpAddr) -> R<()> {
    let (secret, role, terms) = current().ok_or("invite ended")?;
    if BUSY.swap(true, Ordering::SeqCst) {
        return Err("busy".into());
    }
    let res = (|| {
        net::prep(&s);
        let sk = st().sk;
        let (sess, their) = proto::invite_initiate(s, &sk, &secret.psk())?;
        finish(sess, their, ip, role, terms, true)
    })();
    BUSY.store(false, Ordering::SeqCst);
    res
}

/// Incoming 'I' connection (mode byte already read). Silent unless an invite is open here and
/// the caller has its code.
pub fn respond(s: TcpStream, ip: IpAddr) -> R<()> {
    let Some((secret, role, terms)) = current() else { return Ok(()) };
    if BUSY.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    let res = (|| {
        let sk = st().sk;
        let (sess, their) = proto::invite_respond(s, &sk, &secret.psk())?;
        finish(sess, their, ip, role, terms, false)
    })();
    BUSY.store(false, Ordering::SeqCst);
    res
}

fn invite_msg(role: u8, terms: Terms, hello: &[u8]) -> Vec<u8> {
    let kind = if terms.kind == PeerKind::Person { 1 } else { 0 };
    W::new(M_INVITE).u8(role).u8(kind).u64(terms.lifetime_ms).bytes(hello).0
}

/// Both sides had the code. Swap who they are and the inviter's terms, then trust each other.
fn finish(mut sess: Session, their_pk: Key, ip: IpAddr, role: u8, terms: Terms, dialer: bool) -> R<()> {
    if their_pk == st().pk {
        return Err("that's this PC".into());
    }
    let _ = sess.stream.set_read_timeout(Some(Duration::from_secs(20)));
    let hello = net::my_hello(Some(ip));
    let mine = invite_msg(role, terms, &hello);
    let theirs = if dialer {
        sess.send(&mine)?;
        sess.recv()?.to_vec()
    } else {
        let t = sess.recv()?.to_vec();
        sess.send(&mine)?;
        t
    };
    if theirs[0] != M_INVITE {
        return Err("unexpected message".into());
    }
    let mut r = Rd::new(&theirs[1..]);
    let (their_role, their_kind, their_life) = (r.u8()?, r.u8()?, r.u64()?);
    let their_hello = proto::parse_hello(&theirs[1 + 1 + 1 + 8..])?;
    if their_role == role || !(their_role == ROLE_INVITER || their_role == ROLE_JOINER) {
        return Err("both sides used the code the same way".into());
    }
    // The inviter's terms count.
    let terms = if role == ROLE_INVITER {
        terms
    } else {
        Terms { kind: if their_kind == 1 { PeerKind::Person } else { PeerKind::Own }, lifetime_ms: their_life }
    };
    // Last step: both confirm, so neither side keeps a pairing the other dropped.
    sess.send(&[M_PAIR_YES])?;
    if sess.recv()?[0] != M_PAIR_YES {
        return Err("the other side stopped".into());
    }
    {
        let mut g = open();
        match g.as_mut() {
            Some(o) if !o.done => o.done = true,
            _ => return Err("invite ended".into()),
        }
    }
    let expires_at = if terms.lifetime_ms == 0 { 0 } else { now_ms() + terms.lifetime_ms };
    log!("invite accepted by both sides");
    pair::adopt(sess, their_pk, &their_hello, ip, terms.kind, expires_at);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_survive_how_people_type_them() {
        for _ in 0..50 {
            let c = new_code();
            assert_eq!(c.len(), 19);
            assert_eq!(c.matches('-').count(), 3);
            let data = normalize(&c).unwrap();
            assert_eq!(normalize(&c.to_lowercase()).unwrap(), data);
            assert_eq!(normalize(&c.replace('-', " ")).unwrap(), data);
            assert_eq!(Secret::from_code(&c.replace('-', "")).unwrap().0, Secret::from_code(&c).unwrap().0);
        }
        // O/0 and I/L/1 are the same character.
        let data = "0123456789ABCDE";
        let code = format!("{data}{}", check_char(data) as char);
        assert!(normalize(&code.replace('0', "O").replace('1', "l")).is_ok());
    }

    #[test]
    fn typos_are_caught() {
        let c = new_code();
        assert!(normalize(&c[..18]).is_err(), "too short");
        assert!(normalize(&format!("{c}A")).is_err(), "too long");
        assert!(normalize(&c.replacen(|ch: char| ch != '-', "U", 1)).is_err(), "U is not used");
        // Changing any one character is noticed almost always (1 in 32 slips through).
        let mut caught = 0;
        for i in [0usize, 1, 2, 3, 5, 6, 7, 8, 10, 11, 12, 13, 15, 16, 17] {
            let mut b = c.clone().into_bytes();
            b[i] = if b[i] == b'X' { b'Y' } else { b'X' };
            if normalize(&String::from_utf8(b).unwrap()).is_err() {
                caught += 1;
            }
        }
        assert!(caught >= 12, "caught {caught} of 15");
    }

    #[test]
    fn invite_messages_round_trip() {
        let m = invite_msg(ROLE_INVITER, Terms { kind: PeerKind::Person, lifetime_ms: 86_400_000 }, &proto::hello_bytes(5, "Inviter"));
        let mut r = Rd::new(&m[1..]);
        assert_eq!((r.u8().unwrap(), r.u8().unwrap(), r.u64().unwrap()), (ROLE_INVITER, 1, 86_400_000));
        assert_eq!(proto::parse_hello(&m[11..]).unwrap().name, "Inviter");
    }
}
