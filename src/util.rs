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

pub fn init_log() {
    let p = app_dir().join("edgedrop.log");
    if std::fs::metadata(&p).map(|m| m.len() > 512 * 1024).unwrap_or(false) {
        let _ = std::fs::remove_file(&p);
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
    if s.len() % 2 != 0 {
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
    fn truncation_respects_chars() {
        assert_eq!(truncate_utf8("héllo", 2), "h");
        assert_eq!(truncate_utf8("abc", 10), "abc");
    }
}
