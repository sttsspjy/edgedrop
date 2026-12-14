//! Wire protocol.
//!
//! Every TCP connection starts with one mode byte, then length-prefixed (u16 BE) Noise messages:
//!   'S' session  — Noise_IK: the caller must already know our static key, and we only answer
//!                  if its own static key belongs to a paired device. Anyone else gets silence.
//!   'P' pairing  — Noise_XX, accepted only while the user has pairing mode switched on, and
//!                  only from the local network.
//!   'I' invite   — Noise_XXpsk0 keyed with an invite code, accepted only while an invite is
//!                  open. Without the code the very first message fails and nothing is answered.
//! After the handshake, every message is an encrypted frame whose first byte is its type.

use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};

use snow::{Builder, HandshakeState, TransportState};

use crate::util::{Key, R, err};

pub const IK: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";
pub const XX: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
pub const XX_PSK: &str = "Noise_XXpsk0_25519_ChaChaPoly_BLAKE2s";
pub const PROLOGUE: &[u8] = b"edgedrop/1";
pub const INVITE_PROLOGUE: &[u8] = b"edgedrop/1 invite";
pub const MAX_MSG: usize = 65535;
pub const MAX_PLAIN: usize = MAX_MSG - 16;
/// File bytes per DATA frame (one byte goes to the type tag).
pub const CHUNK: usize = MAX_PLAIN - 1;

pub const M_PING: u8 = 1; // + roster
pub const M_PONG: u8 = 2; // + roster
pub const M_OFFER: u8 = 10; // u32 entries, u64 total bytes, u64 largest file
pub const M_TEXT: u8 = 14; // UTF-8 text for the receiver's clipboard (0.2+); answered with M_DONE_OK
pub const M_ACCEPT: u8 = 11;
pub const M_REJECT: u8 = 12; // + str reason
pub const M_FILE: u8 = 13; // u8 kind, str relative path ('/' separated), u64 size
pub const M_DATA: u8 = 20; // raw bytes
pub const M_DONE: u8 = 30;
pub const M_DONE_OK: u8 = 31;
pub const M_CANCEL: u8 = 40;
pub const M_PAIR_YES: u8 = 50;
pub const M_PAIR_NO: u8 = 51;
pub const M_UPD_GET: u8 = 60; // "send me your EdgeDrop build" (0.2+)
pub const M_UPD_INFO: u8 = 61; // str version, u64 size, 32-byte SHA-256, str signature (hex, may be empty); then M_DATA..., M_DONE
pub const M_INVITE: u8 = 70; // u8 role (1 inviter, 2 joiner), u8 kind (0 own, 1 person), u64 pairing lifetime ms (0 = forever), bytes hello

/// Longest text sent as a clipboard message; longer text travels as a .txt file instead.
pub const MAX_TEXT: usize = MAX_PLAIN - 1;

pub const KIND_FILE: u8 = 0;
pub const KIND_DIR: u8 = 1;

// ---------- byte encoding ----------

#[derive(Default)]
pub struct W(pub Vec<u8>);

impl W {
    pub fn new(tag: u8) -> Self {
        W(vec![tag])
    }
    pub fn u8(mut self, v: u8) -> Self {
        self.0.push(v);
        self
    }
    pub fn u16(mut self, v: u16) -> Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn u32(mut self, v: u32) -> Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn u64(mut self, v: u64) -> Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn bytes(mut self, v: &[u8]) -> Self {
        self.0.extend_from_slice(v);
        self
    }
    pub fn str(self, s: &str) -> Self {
        let s = crate::util::truncate_utf8(s, 4096);
        self.u16(s.len() as u16).bytes(s.as_bytes())
    }
}

pub struct Rd<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Rd<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Rd { b, i: 0 }
    }
    fn take(&mut self, n: usize) -> R<&'a [u8]> {
        let s = self.b.get(self.i..self.i + n).ok_or("truncated message")?;
        self.i += n;
        Ok(s)
    }
    pub fn u8(&mut self) -> R<u8> {
        Ok(self.take(1)?[0])
    }
    pub fn u16(&mut self) -> R<u16> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }
    pub fn u32(&mut self) -> R<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn u64(&mut self) -> R<u64> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }
    pub fn key(&mut self) -> R<Key> {
        Ok(self.take(32)?.try_into().unwrap())
    }
    pub fn str(&mut self) -> R<String> {
        let n = self.u16()? as usize;
        String::from_utf8(self.take(n)?.to_vec()).map_err(|_| "bad utf-8".into())
    }
}

/// First payload of every handshake: who I am, where I listen, (0.2+) which version I run and
/// (0.3+) where I can be reached from the internet plus the address I see the other side at.
/// Older versions stop reading after the fields they know, so fields can be appended.
pub struct Hello {
    pub port: u16,
    pub name: String,
    pub version: Option<String>,
    pub addrs: Vec<SocketAddr>,
    pub seen: Option<IpAddr>,
}

#[cfg(test)]
pub fn hello_bytes(port: u16, name: &str) -> Vec<u8> {
    hello_with(port, name, &[], None)
}

pub fn hello_with(port: u16, name: &str, addrs: &[SocketAddr], seen: Option<IpAddr>) -> Vec<u8> {
    let list = addrs.iter().take(8).map(|a| a.to_string()).collect::<Vec<_>>().join(" ");
    W::new(1).u16(port).str(name).str(crate::util::VERSION).str(&list).str(&seen.map(|ip| ip.to_string()).unwrap_or_default()).0
}

pub fn parse_hello(b: &[u8]) -> R<Hello> {
    let mut r = Rd::new(b);
    if r.u8()? != 1 {
        return Err("unsupported protocol version".into());
    }
    let (port, name) = (r.u16()?, r.str()?);
    let version = r.str().ok().filter(|v| !v.is_empty() && v.len() <= 32 && v.chars().all(|c| c.is_ascii_graphic()));
    let addrs = r.str().map(|s| s.split_whitespace().take(8).filter_map(|a| a.parse().ok()).collect()).unwrap_or_default();
    let seen = r.str().ok().and_then(|s| s.parse().ok());
    Ok(Hello { port, name, version, addrs, seen })
}

// ---------- framing ----------

fn read_frame(s: &mut TcpStream, buf: &mut [u8]) -> R<usize> {
    let mut len = [0u8; 2];
    s.read_exact(&mut len).map_err(err)?;
    let n = u16::from_be_bytes(len) as usize;
    s.read_exact(&mut buf[..n]).map_err(err)?;
    Ok(n)
}

fn hs_write(s: &mut TcpStream, hs: &mut HandshakeState, prefix: &[u8], payload: &[u8]) -> R<()> {
    let mut out = vec![0u8; prefix.len() + 2 + MAX_MSG];
    out[..prefix.len()].copy_from_slice(prefix);
    let at = prefix.len();
    let n = hs.write_message(payload, &mut out[at + 2..]).map_err(err)?;
    out[at..at + 2].copy_from_slice(&(n as u16).to_be_bytes());
    s.write_all(&out[..at + 2 + n]).map_err(err)
}

fn hs_read(s: &mut TcpStream, hs: &mut HandshakeState) -> R<Vec<u8>> {
    let mut frame = vec![0u8; MAX_MSG];
    let n = read_frame(s, &mut frame)?;
    let mut payload = vec![0u8; MAX_MSG];
    let m = hs.read_message(&frame[..n], &mut payload).map_err(|_| "handshake rejected".to_string())?;
    payload.truncate(m);
    Ok(payload)
}

/// An authenticated, encrypted connection to one paired device.
pub struct Session {
    pub stream: TcpStream,
    ts: TransportState,
    rx: Vec<u8>,
    tx: Vec<u8>,
    plain: Vec<u8>,
}

impl Session {
    fn new(stream: TcpStream, ts: TransportState) -> Self {
        Session { stream, ts, rx: vec![0; MAX_MSG], tx: vec![0; MAX_MSG + 2], plain: vec![0; MAX_MSG] }
    }

    pub fn send(&mut self, msg: &[u8]) -> R<()> {
        if msg.len() > MAX_PLAIN {
            return Err("message too large".into());
        }
        let n = self.ts.write_message(msg, &mut self.tx[2..]).map_err(err)?;
        self.tx[..2].copy_from_slice(&(n as u16).to_be_bytes());
        self.stream.write_all(&self.tx[..2 + n]).map_err(|e| format!("Connection lost ({e})"))
    }

    /// Next decrypted message (never empty).
    pub fn recv(&mut self) -> R<&[u8]> {
        let n = read_frame(&mut self.stream, &mut self.rx).map_err(|e| format!("Connection lost ({e})"))?;
        let m = self.ts.read_message(&self.rx[..n], &mut self.plain).map_err(|_| "Decryption failed".to_string())?;
        if m == 0 {
            return Err("empty message".into());
        }
        Ok(&self.plain[..m])
    }
}

// ---------- session handshake (Noise IK) ----------

pub fn initiate(mut s: TcpStream, sk: &Key, their_pk: &Key, hello: &[u8]) -> R<(Session, Hello)> {
    let mut hs = Builder::new(IK.parse().map_err(err)?)
        .local_private_key(sk)
        .map_err(err)?
        .remote_public_key(their_pk)
        .map_err(err)?
        .prologue(PROLOGUE)
        .map_err(err)?
        .build_initiator()
        .map_err(err)?;
    hs_write(&mut s, &mut hs, b"S", hello)?;
    let their = parse_hello(&hs_read(&mut s, &mut hs)?)?;
    let ts = hs.into_transport_mode().map_err(err)?;
    Ok((Session::new(s, ts), their))
}

/// Mode byte 'S' has already been consumed. `trusted` decides whether to answer at all.
pub fn respond(
    mut s: TcpStream,
    sk: &Key,
    hello: &[u8],
    trusted: impl Fn(&Key) -> bool,
) -> R<(Session, Key, Hello)> {
    let mut hs = Builder::new(IK.parse().map_err(err)?)
        .local_private_key(sk)
        .map_err(err)?
        .prologue(PROLOGUE)
        .map_err(err)?
        .build_responder()
        .map_err(err)?;
    let their = parse_hello(&hs_read(&mut s, &mut hs)?)?;
    let rpk: Key = hs.get_remote_static().ok_or("no static key")?.try_into().map_err(|_| "bad key")?;
    if !trusted(&rpk) {
        return Err("unknown device".into()); // drop without replying
    }
    hs_write(&mut s, &mut hs, b"", hello)?;
    let ts = hs.into_transport_mode().map_err(err)?;
    Ok((Session::new(s, ts), rpk, their))
}

// ---------- pairing handshake (Noise XX) ----------

pub struct Paired {
    pub session: Session,
    pub their_pk: Key,
    pub hello: Hello,
    pub handshake_hash: Vec<u8>,
}

pub fn pair_initiate(mut s: TcpStream, sk: &Key, hello: &[u8]) -> R<Paired> {
    let mut hs = Builder::new(XX.parse().map_err(err)?)
        .local_private_key(sk)
        .map_err(err)?
        .prologue(PROLOGUE)
        .map_err(err)?
        .build_initiator()
        .map_err(err)?;
    hs_write(&mut s, &mut hs, b"P", &[])?;
    let their = parse_hello(&hs_read(&mut s, &mut hs)?)?;
    hs_write(&mut s, &mut hs, b"", hello)?;
    finish_pair(s, hs, their)
}

pub fn pair_respond(mut s: TcpStream, sk: &Key, hello: &[u8]) -> R<Paired> {
    let mut hs = Builder::new(XX.parse().map_err(err)?)
        .local_private_key(sk)
        .map_err(err)?
        .prologue(PROLOGUE)
        .map_err(err)?
        .build_responder()
        .map_err(err)?;
    hs_read(&mut s, &mut hs)?;
    hs_write(&mut s, &mut hs, b"", hello)?;
    let their = parse_hello(&hs_read(&mut s, &mut hs)?)?;
    finish_pair(s, hs, their)
}

fn finish_pair(s: TcpStream, hs: HandshakeState, hello: Hello) -> R<Paired> {
    let their_pk: Key = hs.get_remote_static().ok_or("no static key")?.try_into().map_err(|_| "bad key")?;
    let handshake_hash = hs.get_handshake_hash().to_vec();
    let ts = hs.into_transport_mode().map_err(err)?;
    Ok(Paired { session: Session::new(s, ts), their_pk, hello, handshake_hash })
}

// ---------- invite handshake (Noise XXpsk0) ----------

fn psk_builder<'a>(sk: &'a Key, psk: &'a Key) -> R<Builder<'a>> {
    Builder::new(XX_PSK.parse().map_err(err)?)
        .local_private_key(sk)
        .map_err(err)?
        .psk(0, psk)
        .map_err(err)?
        .prologue(INVITE_PROLOGUE)
        .map_err(err)
}

/// Dial side of an invite. Returns the session and the other side's static key.
pub fn invite_initiate(mut s: TcpStream, sk: &Key, psk: &Key) -> R<(Session, Key)> {
    let mut hs = psk_builder(sk, psk)?.build_initiator().map_err(err)?;
    hs_write(&mut s, &mut hs, b"I", &[])?;
    hs_read(&mut s, &mut hs)?;
    hs_write(&mut s, &mut hs, b"", &[])?;
    let their: Key = hs.get_remote_static().ok_or("no static key")?.try_into().map_err(|_| "bad key")?;
    Ok((Session::new(s, hs.into_transport_mode().map_err(err)?), their))
}

/// Listen side of an invite (mode byte 'I' already read). Someone without the code fails on
/// the first message, before this side has sent anything.
pub fn invite_respond(mut s: TcpStream, sk: &Key, psk: &Key) -> R<(Session, Key)> {
    let mut hs = psk_builder(sk, psk)?.build_responder().map_err(err)?;
    hs_read(&mut s, &mut hs)?;
    hs_write(&mut s, &mut hs, b"", &[])?;
    hs_read(&mut s, &mut hs)?;
    let their: Key = hs.get_remote_static().ok_or("no static key")?.try_into().map_err(|_| "bad key")?;
    Ok((Session::new(s, hs.into_transport_mode().map_err(err)?), their))
}

/// 6-digit comparison code both screens show. A man-in-the-middle ends up with two
/// different handshakes, so the codes would not match.
pub fn pairing_code(handshake_hash: &[u8]) -> String {
    let h = crate::util::mac(handshake_hash, &[b"edgedrop pairing code"]);
    let n = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) % 1_000_000;
    format!("{:03} {:03}", n / 1000, n % 1000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::{generate_secret, public_from_secret};
    use std::net::TcpListener;

    fn pair_of_sockets() -> (TcpStream, TcpStream) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let a = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (b, _) = l.accept().unwrap();
        (a, b)
    }

    #[test]
    fn ik_roundtrip_and_rejection() {
        let (ska, skb) = (generate_secret(), generate_secret());
        let (pka, pkb) = (public_from_secret(&ska), public_from_secret(&skb));

        // Trusted: full round trip.
        let (a, mut b) = pair_of_sockets();
        let t = std::thread::spawn(move || {
            let mut mode = [0u8];
            b.read_exact(&mut mode).unwrap();
            assert_eq!(&mode, b"S");
            let (mut sess, rpk, hello) = respond(b, &skb, &hello_bytes(2, "B"), |k| *k == pka).unwrap();
            assert_eq!(rpk, pka);
            assert_eq!(hello.name, "A");
            let m = sess.recv().unwrap().to_vec();
            sess.send(&m).unwrap();
        });
        let (mut sess, hello) = initiate(a, &ska, &pkb, &hello_bytes(1, "A")).unwrap();
        assert_eq!(hello.port, 2);
        let big = vec![7u8; MAX_PLAIN];
        sess.send(&big).unwrap();
        assert_eq!(sess.recv().unwrap(), &big[..]);
        t.join().unwrap();

        // Untrusted initiator: responder says nothing and the initiator fails.
        let (a, mut b) = pair_of_sockets();
        let t = std::thread::spawn(move || {
            let mut mode = [0u8];
            b.read_exact(&mut mode).unwrap();
            assert!(respond(b, &skb, &hello_bytes(2, "B"), |_| false).is_err());
        });
        assert!(initiate(a, &ska, &pkb, &hello_bytes(1, "A")).is_err());
        t.join().unwrap();

        // Initiator that has the wrong key for the responder: decryption fails, no reply.
        let wrong = public_from_secret(&generate_secret());
        let (a, mut b) = pair_of_sockets();
        let t = std::thread::spawn(move || {
            let mut mode = [0u8];
            b.read_exact(&mut mode).unwrap();
            assert!(respond(b, &skb, &hello_bytes(2, "B"), |_| true).is_err());
        });
        assert!(initiate(a, &ska, &wrong, &hello_bytes(1, "A")).is_err());
        t.join().unwrap();
    }

    #[test]
    fn hello_is_backward_compatible() {
        // What 0.1.x sends: no version field.
        let old = W::new(1).u16(7).str("Old PC").0;
        let h = parse_hello(&old).unwrap();
        assert_eq!((h.port, h.name.as_str(), h.version), (7, "Old PC", None));
        // What we send parses fully, and its prefix is exactly what 0.1.x reads.
        let new = hello_bytes(9, "New PC");
        let h = parse_hello(&new).unwrap();
        assert_eq!(h.version.as_deref(), Some(crate::util::VERSION));
        assert!(new.starts_with(&W::new(1).u16(9).str("New PC").0));
        // 0.2 hellos (version, no addresses) still parse.
        let v02 = W::new(1).u16(9).str("PC").str("0.2.0").0;
        let h = parse_hello(&v02).unwrap();
        assert!(h.addrs.is_empty() && h.seen.is_none());
        // Addresses and the observed address round-trip.
        let a: Vec<SocketAddr> = vec!["203.0.113.5:40000".parse().unwrap(), "[2001:db8::7]:47819".parse().unwrap()];
        let h = parse_hello(&hello_with(9, "PC", &a, Some("198.51.100.9".parse().unwrap()))).unwrap();
        assert_eq!(h.addrs, a);
        assert_eq!(h.seen, Some("198.51.100.9".parse().unwrap()));
    }

    #[test]
    fn invite_handshake_needs_the_code() {
        let (ska, skb) = (generate_secret(), generate_secret());
        let psk = [9u8; 32];
        let (a, mut b) = pair_of_sockets();
        let t = std::thread::spawn(move || {
            let mut mode = [0u8];
            b.read_exact(&mut mode).unwrap();
            assert_eq!(&mode, b"I");
            let (mut s, their) = invite_respond(b, &skb, &psk).unwrap();
            let m = s.recv().unwrap().to_vec();
            s.send(&m).unwrap();
            their
        });
        let (mut s, their) = invite_initiate(a, &ska, &psk).unwrap();
        assert_eq!(their, public_from_secret(&skb));
        s.send(b"hi").unwrap();
        assert_eq!(s.recv().unwrap(), b"hi");
        assert_eq!(t.join().unwrap(), public_from_secret(&ska));

        // Wrong code: the listener rejects the first message and closes without writing a byte.
        let (mut a, mut b) = pair_of_sockets();
        let t = std::thread::spawn(move || {
            let mut mode = [0u8];
            b.read_exact(&mut mode).unwrap();
            assert!(invite_respond(b, &skb, &psk).is_err());
        });
        let mut hs = psk_builder(&ska, &[1u8; 32]).unwrap().build_initiator().unwrap();
        hs_write(&mut a, &mut hs, b"I", &[]).unwrap();
        t.join().unwrap();
        let _ = a.set_read_timeout(Some(std::time::Duration::from_secs(5)));
        let mut buf = [0u8; 1];
        assert_eq!(a.read(&mut buf).unwrap_or(0), 0, "listener sent nothing");
    }

    #[test]
    fn xx_pairing_codes_match() {
        let (ska, skb) = (generate_secret(), generate_secret());
        let (a, mut b) = pair_of_sockets();
        let t = std::thread::spawn(move || {
            let mut mode = [0u8];
            b.read_exact(&mut mode).unwrap();
            assert_eq!(&mode, b"P");
            pair_respond(b, &skb, &hello_bytes(2, "B")).unwrap()
        });
        let pa = pair_initiate(a, &ska, &hello_bytes(1, "A")).unwrap();
        let pb = t.join().unwrap();
        assert_eq!(pa.their_pk, public_from_secret(&skb));
        assert_eq!(pb.their_pk, public_from_secret(&ska));
        assert_eq!(pairing_code(&pa.handshake_hash), pairing_code(&pb.handshake_hash));
        assert_eq!(pa.hello.name, "B");
        assert_eq!(pb.hello.name, "A");
    }
}
