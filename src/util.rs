//! Small helpers: paths, logging, hex, crypto primitives borrowed from snow, Win32 odds and ends.

use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use snow::params::{DHChoice, HashChoice};
use snow::resolvers::{CryptoResolver, DefaultResolver};

pub type Key = [u8; 32];
pub type R<T> = Result<T, String>;

pub const DEFAULT_PORT: u16 = 47819;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const GB: u64 = 1024 * 1024 * 1024;

pub fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// %APPDATA%\EdgeDrop, or $EDGEDROP_HOME (lets two instances run side by side for testing).
pub fn app_dir() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let d = match std::env::var_os("EDGEDROP_HOME") {
            Some(h) => PathBuf::from(h),
            None => std::env::var_os("APPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."))
                .join("EdgeDrop"),
        };
        let _ = std::fs::create_dir_all(&d);
        d
    })
    .clone()
}

pub fn log_path() -> PathBuf {
    app_dir().join("edgedrop.log")
}

/// Identifies one EdgeDrop data folder (one instance per folder; EDGEDROP_HOME allows a second).
pub fn instance_tag() -> String {
    hex(&mac(app_dir().to_string_lossy().as_bytes(), &[b"instance"])[..8])
}

pub fn init_log() {
    let p = log_path();
    if std::fs::metadata(&p).map(|m| m.len() > 512 * 1024).unwrap_or(false) {
        // Keep the previous log around once, for "what happened before the restart?".
        let _ = std::fs::rename(&p, app_dir().join("edgedrop.old.log"));
    }
}

pub fn log_line(msg: &str) {
    let p = app_dir().join("edgedrop.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        let _ = writeln!(f, "{} {}", now_ms() / 1000, msg);
    }
}

#[macro_export]
macro_rules! log {
    ($($t:tt)*) => { $crate::util::log_line(&format!($($t)*)) };
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

pub fn unhex32(s: &str) -> Option<Key> {
    unhex(s)?.try_into().ok()
}

pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("OS random source unavailable");
    b
}

/// Keyed BLAKE2s (HMAC construction, as used inside Noise).
pub fn mac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut h = DefaultResolver.resolve_hash(&HashChoice::Blake2s).expect("blake2s");
    // HMAC keys longer than the block size are hashed first (as RFC 2104 specifies).
    let mut short = [0u8; 32];
    let key = if key.len() > h.block_len() {
        h.reset();
        h.input(key);
        h.result(&mut short);
        &short[..]
    } else {
        key
    };
    let data: Vec<u8> = parts.concat();
    let mut out = [0u8; 32];
    h.hmac(key, &data, &mut out);
    out
}

pub fn x25519(sk: &Key, pk: &Key) -> Option<Key> {
    let mut dh = DefaultResolver.resolve_dh(&DHChoice::Curve25519)?;
    dh.set(sk);
    let mut out = [0u8; 32];
    dh.dh(pk, &mut out).ok()?;
    if out == [0u8; 32] {
        return None; // low-order point
    }
    Some(out)
}

pub fn public_from_secret(sk: &Key) -> Key {
    let mut dh = DefaultResolver.resolve_dh(&DHChoice::Curve25519).expect("x25519");
    dh.set(sk);
    dh.pubkey().try_into().expect("32-byte key")
}

pub fn generate_secret() -> Key {
    // Curve25519 private keys are clamped by the DH implementation; any 32 random bytes work.
    random::<32>()
}

/// A globally routable IPv6 unicast address (2000::/3, minus documentation and Teredo).
pub fn is_global_v6(ip: &std::net::Ipv6Addr) -> bool {
    let s = ip.segments();
    (s[0] & 0xe000) == 0x2000 && !(s[0] == 0x2001 && s[1] == 0x0db8) && !(s[0] == 0x2001 && s[1] == 0)
}

/// An address on the public internet: not private, not carrier-grade NAT (100.64/10), not
/// loopback, link-local, multicast, documentation or otherwise reserved.
pub fn is_public_ip(ip: &std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let o = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                || v4.is_multicast()
                || o[0] == 0
                || o[0] >= 240
                || (o[0] == 100 && (o[1] & 0xc0) == 64)
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || (o[0] == 198 && (o[1] & 0xfe) == 18))
        }
        std::net::IpAddr::V6(v6) => is_global_v6(v6),
    }
}

/// Constant-time comparison (cheap insurance for MAC checks).
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn fmt_pct(done: u64, total: u64) -> u32 {
    if total == 0 { 100 } else { ((done as f64 / total as f64) * 100.0).floor().min(100.0) as u32 }
}

/// "932 KB", "4.7 MB", "12 GB".
pub fn fmt_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else if v < 10.0 {
        format!("{v:.1} {}", UNITS[u])
    } else {
        format!("{v:.0} {}", UNITS[u])
    }
}

/// "0:42", "12:05", "1:02:03".
pub fn fmt_eta(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 || secs > 99.0 * 3600.0 {
        return "\u{2013}".into();
    }
    let s = secs.ceil() as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// "just now", "5 min ago", "3 h ago", "2 days ago".
pub fn fmt_ago(ms: u64) -> String {
    let m = ms / 60_000;
    match m {
        0 => "just now".into(),
        1..=59 => format!("{m} min ago"),
        60..=2879 => format!("{} h ago", m / 60),
        _ => format!("{} days ago", m / 1440),
    }
}

/// Cut a string to at most `max` bytes on a char boundary.
pub fn truncate_utf8(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut i = max;
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    &s[..i]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_roundtrip() {
        let k = random::<32>();
        assert_eq!(unhex32(&hex(&k)), Some(k));
        assert_eq!(unhex("zz"), None);
        assert_eq!(unhex("abc"), None);
    }

    #[test]
    fn dh_is_symmetric() {
        let a = generate_secret();
        let b = generate_secret();
        let (pa, pb) = (public_from_secret(&a), public_from_secret(&b));
        assert_eq!(x25519(&a, &pb), x25519(&b, &pa));
        assert!(x25519(&a, &[0u8; 32]).is_none());
    }

    #[test]
    fn mac_accepts_long_keys() {
        let long = vec![7u8; 300];
        assert_eq!(mac(&long, &[b"x"]), mac(&long, &[b"x"]));
        assert_ne!(mac(&long, &[b"x"]), mac(&long[..299], &[b"x"]));
    }

    #[test]
    fn human_formats() {
        assert_eq!(fmt_bytes(512), "512 B");
        assert_eq!(fmt_bytes(1536), "1.5 KB");
        assert_eq!(fmt_bytes(20 * 1024 * 1024), "20 MB");
        assert_eq!(fmt_bytes(3 * GB), "3.0 GB");
        assert_eq!(fmt_eta(42.2), "0:43");
        assert_eq!(fmt_eta(3725.0), "1:02:05");
        assert_eq!(fmt_eta(f64::INFINITY), "\u{2013}");
        assert_eq!(fmt_ago(10_000), "just now");
        assert_eq!(fmt_ago(5 * 60_000), "5 min ago");
        assert_eq!(fmt_ago(3 * 3_600_000), "3 h ago");
        assert_eq!(fmt_ago(3 * 86_400_000), "3 days ago");
    }

    #[test]
    fn public_addresses() {
        let p = |s: &str| is_public_ip(&s.parse().unwrap());
        assert!(p("8.8.8.8") && p("2a00:1450::1"));
        for s in ["10.1.2.3", "192.168.0.1", "172.16.5.5", "100.64.0.1", "100.127.255.1", "127.0.0.1", "169.254.1.1", "0.1.2.3", "255.255.255.255", "224.0.0.1", "198.18.0.1", "fe80::1", "fd00::1", "2001:db8::1", "::1"] {
            assert!(!p(s), "{s} is not public");
        }
        assert!(p("100.128.0.1"), "just outside 100.64/10");
    }

    #[test]
    fn truncation_respects_chars() {
        assert_eq!(truncate_utf8("héllo", 2), "h");
        assert_eq!(truncate_utf8("abc", 10), "abc");
    }
}
