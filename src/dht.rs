//! Finding paired devices on the internet without any server of anyone's.
//!
//! Each PC leaves a small note on BitTorrent's Mainline DHT (millions of ordinary computers,
//! run by nobody in particular) saying where it can be reached. Every note is meant for exactly
//! one paired device: it is stored under a name only those two devices can compute (a new one
//! every day), signed with a key derived the same way, and encrypted so only they can read it.
//! DHT nodes hold an opaque blob for a couple of hours; they can't tell who it is from or for,
//! and no transfer ever goes near them.
//!
//! Idle cost: none. The DHT client only exists while a note is being written or read, and is
//! shut down a minute later. Nodes that answered are remembered, so the public bootstrap nodes
//! are rarely needed.

#![allow(deprecated)] // mainline's blocking API is "deprecated" in favour of async, not going away

use std::net::SocketAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chacha20poly1305::aead::Aead;
use chacha20poly1305::{ChaCha20Poly1305, KeyInit};
use mainline::{Dht, MutableItem, SigningKey};

use crate::proto::{Rd, W};
use crate::state::st;
use crate::util::{Key, R, mac, now_ms, random, x25519};
use crate::{log, net};

/// Largest value BEP 44 allows is 1000 bytes; leave room for the nonce and tag.
const MAX_PLAIN: usize = 900;
const LINGER: Duration = Duration::from_secs(60);

/// Where one note lives and how it is locked.
#[derive(Clone, PartialEq, Debug)]
pub struct Slot {
    sign: [u8; 32],
    enc: [u8; 32],
}

impl Slot {
    /// The note `publisher` leaves for one paired device on `day`. Both devices can compute it:
    /// pass your own secret key and the other device's public key.
    pub fn for_pair(my_sk: &Key, their_pk: &Key, publisher: &Key, day: u64) -> Option<Slot> {
        let ss = x25519(my_sk, their_pk)?;
        let d = day.to_be_bytes();
        Some(Slot { sign: mac(&ss, &[b"edgedrop dht sign v1", publisher, &d]), enc: mac(&ss, &[b"edgedrop dht enc v1", publisher, &d]) })
    }

    /// A note derived from a shared secret (invite codes).
    pub fn from_secret(secret: &[u8; 32], label: &[u8]) -> Slot {
        Slot { sign: mac(secret, &[b"edgedrop dht sign v1", label]), enc: mac(secret, &[b"edgedrop dht enc v1", label]) }
    }

    fn signing_key(&self) -> SigningKey {
        SigningKey::from_bytes(&self.sign)
    }

    pub fn seal(&self, plain: &[u8]) -> Vec<u8> {
        let nonce = random::<12>();
        let cipher = ChaCha20Poly1305::new(&self.enc.into());
        let mut out = nonce.to_vec();
        out.extend(cipher.encrypt(&nonce.into(), plain).expect("encrypting a short note"));
        out
    }

    pub fn open(&self, sealed: &[u8]) -> Option<Vec<u8>> {
        if sealed.len() < 12 + 16 {
            return None;
        }
        let (nonce, ct) = sealed.split_at(12);
        let nonce: [u8; 12] = nonce.try_into().ok()?;
        ChaCha20Poly1305::new(&self.enc.into()).decrypt(&nonce.into(), ct).ok()
    }
}

pub fn today() -> u64 {
    now_ms() / 86_400_000
}

/// Note content: a version byte, when it was written, and the addresses.
pub fn encode_addrs(addrs: &[SocketAddr]) -> Vec<u8> {
    let list = addrs.iter().take(8).map(|a| a.to_string()).collect::<Vec<_>>().join(" ");
    W::default().u8(1).u64(now_ms()).str(&list).0
}

pub fn decode_addrs(b: &[u8]) -> Option<(u64, Vec<SocketAddr>)> {
    let mut r = Rd::new(b);
    if r.u8().ok()? != 1 {
        return None;
    }
    let at = r.u64().ok()?;
    let addrs = r.str().ok()?.split_whitespace().take(8).filter_map(|a| a.parse().ok()).collect();
    Some((at, addrs))
}

// ---------- the DHT client, alive only while needed ----------

struct Client {
    dht: Dht,
    last_used: Instant,
}

static CLIENT: Mutex<Option<Client>> = Mutex::new(None);

#[cfg(test)]
static TEST_BOOTSTRAP: Mutex<Option<Vec<String>>> = Mutex::new(None);

fn build(nodes: &[String]) -> R<Dht> {
    let mut b = Dht::builder();
    b.port(0).request_timeout(Duration::from_millis(1500)).bootstrap(nodes);
    #[cfg(test)]
    b.bind_address(std::net::Ipv4Addr::LOCALHOST);
    b.build().map_err(|e| format!("DHT: {e}"))
}

fn client() -> R<Dht> {
    let mut g = CLIENT.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(c) = g.as_mut() {
        c.last_used = Instant::now();
        return Ok(c.dht.clone());
    }
    #[cfg(test)]
    let test_nodes = TEST_BOOTSTRAP.lock().unwrap().clone();
    #[cfg(not(test))]
    let test_nodes: Option<Vec<String>> = None;
    let dht = if let Some(nodes) = test_nodes {
        build(&nodes)?
    } else {
        // Nodes that answered last time first; the public bootstrap nodes only if they are gone.
        let cached = st().cfg.dht_nodes.clone();
        let mut dht = None;
        if cached.len() >= 8 {
            let d = build(&cached)?;
            if d.bootstrapped() {
                dht = Some(d);
            }
        }
        match dht {
            Some(d) => d,
            None => {
                let mut nodes = cached;
                nodes.extend(mainline::DEFAULT_BOOTSTRAP_NODES.iter().map(|s| s.to_string()));
                build(&nodes)?
            }
        }
    };
    *g = Some(Client { dht: dht.clone(), last_used: Instant::now() });
    drop(g);
    net::spawn("dht-linger", || {
        loop {
            std::thread::sleep(Duration::from_secs(10));
            let mut g = CLIENT.lock().unwrap_or_else(|p| p.into_inner());
            if g.as_ref().is_none_or(|c| c.last_used.elapsed() >= LINGER) {
                if let Some(c) = g.take() {
                    drop(g);
                    remember_nodes(&c.dht);
                }
                return; // dropping the Dht stops its thread and closes its socket
            }
        }
    });
    Ok(dht)
}

fn remember_nodes(dht: &Dht) {
    let nodes: Vec<String> = dht.to_bootstrap().into_iter().take(32).collect();
    if nodes.len() >= 8 && crate::state::try_st().is_some() {
        let mut g = st();
        if g.cfg.dht_nodes != nodes {
            g.cfg.dht_nodes = nodes;
            g.save();
        }
    }
}

fn touch() {
    if let Some(c) = CLIENT.lock().unwrap_or_else(|p| p.into_inner()).as_mut() {
        c.last_used = Instant::now();
    }
}

/// Write a note (replaces the previous one in the same slot).
pub fn put(slot: &Slot, plain: &[u8]) -> R<()> {
    if plain.len() > MAX_PLAIN {
        return Err("note too large".into());
    }
    let dht = client()?;
    let item = MutableItem::new(slot.signing_key(), &slot.seal(plain), now_ms() as i64, None);
    let res = dht.put_mutable(item, None);
    touch();
    res.map(|_| ()).map_err(|e| format!("DHT: {e}"))
}

/// Read the newest note in a slot that opens with its key.
pub fn get(slot: &Slot) -> Option<Vec<u8>> {
    let dht = match client() {
        Ok(d) => d,
        Err(e) => {
            log!("{e}");
            return None;
        }
    };
    let pk = slot.signing_key().verifying_key().to_bytes();
    let mut best: Option<(i64, Vec<u8>)> = None;
    let started = Instant::now();
    for item in dht.get_mutable(&pk, None, None) {
        if let Some(plain) = slot.open(item.value())
            && best.as_ref().is_none_or(|b| item.seq() > b.0)
        {
            best = Some((item.seq(), plain));
        }
        // The first answers are what we need; don't wait for the slowest nodes.
        if best.is_some() && started.elapsed() > Duration::from_millis(800) {
            break;
        }
    }
    touch();
    best.map(|b| b.1)
}

/// Where a paired device said it can be reached (today's note, or yesterday's).
pub fn lookup_peer(my_sk: &Key, their_pk: &Key) -> Vec<SocketAddr> {
    let day = today();
    for d in [day, day.saturating_sub(1)] {
        let Some(slot) = Slot::for_pair(my_sk, their_pk, their_pk, d) else { return Vec::new() };
        if let Some((_, addrs)) = get(&slot).as_deref().and_then(decode_addrs) {
            return addrs;
        }
    }
    Vec::new()
}

/// Leave today's note for one paired device.
pub fn publish_for_peer(my_sk: &Key, my_pk: &Key, their_pk: &Key, addrs: &[SocketAddr]) -> R<()> {
    let slot = Slot::for_pair(my_sk, their_pk, my_pk, today()).ok_or("bad key")?;
    put(&slot, &encode_addrs(addrs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::{generate_secret, public_from_secret};

    #[test]
    fn both_sides_derive_the_same_slot_and_nobody_else_can() {
        let (a, b, c) = (generate_secret(), generate_secret(), generate_secret());
        let (pa, pb) = (public_from_secret(&a), public_from_secret(&b));
        let pc = public_from_secret(&c);
        let written = Slot::for_pair(&a, &pb, &pa, 100).unwrap();
        assert_eq!(written, Slot::for_pair(&b, &pa, &pa, 100).unwrap());
        assert_ne!(written, Slot::for_pair(&b, &pa, &pa, 101).unwrap(), "changes every day");
        assert_ne!(written, Slot::for_pair(&b, &pa, &pb, 100).unwrap(), "each direction has its own");
        assert_ne!(written, Slot::for_pair(&c, &pa, &pa, 100).unwrap(), "a third device can't find it");
        let _ = pc;

        let addrs: Vec<SocketAddr> = vec!["203.0.113.1:40000".parse().unwrap(), "[2001:db8::2]:47819".parse().unwrap()];
        let sealed = written.seal(&encode_addrs(&addrs));
        let opened = Slot::for_pair(&b, &pa, &pa, 100).unwrap().open(&sealed).unwrap();
        assert_eq!(decode_addrs(&opened).unwrap().1, addrs);
        assert!(Slot::from_secret(&[1; 32], b"x").open(&sealed).is_none());
        let mut tampered = sealed.clone();
        tampered[20] ^= 1;
        assert!(written.open(&tampered).is_none());
    }

    /// Publish and look up through a small local DHT (no internet needed).
    #[test]
    fn publish_and_lookup_on_a_local_dht() {
        let testnet = mainline::Testnet::builder(10).bind_address(std::net::Ipv4Addr::LOCALHOST).build().unwrap();
        *TEST_BOOTSTRAP.lock().unwrap() = Some(testnet.bootstrap.clone());
        let (a, b) = (generate_secret(), generate_secret());
        let (pa, pb) = (public_from_secret(&a), public_from_secret(&b));
        let addrs: Vec<SocketAddr> = vec!["198.51.100.20:41000".parse().unwrap()];
        publish_for_peer(&a, &pa, &pb, &addrs).unwrap();
        assert_eq!(lookup_peer(&b, &pa), addrs);
        assert!(lookup_peer(&b, &pb).is_empty(), "nothing published the other way");
        *CLIENT.lock().unwrap() = None;
    }
}
