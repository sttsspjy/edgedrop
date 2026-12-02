//! Persistent settings: this device's identity, its paired devices and UI preferences.
//! Stored as JSON in %APPDATA%\EdgeDrop\config.json; the private key is DPAPI-encrypted.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::util::{self, DEFAULT_PORT, Key, R, err, hex, now_ms, unhex, unhex32};
use crate::win;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Peer {
    pub pubkey: String,
    pub name: String,
    #[serde(default)]
    pub alias: Option<String>,
    #[serde(default)]
    pub addr: Option<String>,
    pub port: u16,
    pub updated_at: u64,
    #[serde(default)]
    pub removed: bool,
}

impl Peer {
    pub fn key(&self) -> Option<Key> {
        unhex32(&self.pubkey)
    }
    pub fn label(&self) -> &str {
        self.alias.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or(&self.name)
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub enum Edge {
    Left,
    Right,
}

fn d_port() -> u16 {
    DEFAULT_PORT
}
fn d_edge() -> Edge {
    Edge::Right
}
fn d_pos() -> f32 {
    0.5
}
fn d_max() -> u64 {
    20
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Config {
    pub device_name: String,
    #[serde(default)]
    pub name_updated_at: u64,
    #[serde(default = "d_port")]
    pub port: u16,
    pub receive_dir: String,
    #[serde(default = "d_edge")]
    pub edge: Edge,
    /// Vertical centre of the strip, 0.0 = top of the screen, 1.0 = bottom.
    #[serde(default = "d_pos")]
    pub strip_pos: f32,
    /// Per-file size limit in GiB (enforced by both sender and receiver).
    #[serde(default = "d_max")]
    pub max_file_gb: u64,
    /// DPAPI-protected private key (hex). Never leaves this Windows account.
    pub secret_key: String,
    pub public_key: String,
    #[serde(default)]
    pub peers: Vec<Peer>,
}

impl Config {
    /// Paired, non-removed devices in pairing order.
    pub fn active_peers(&self) -> impl Iterator<Item = &Peer> {
        self.peers.iter().filter(|p| !p.removed)
    }
    pub fn peer(&self, k: &Key) -> Option<&Peer> {
        let h = hex(k);
        self.peers.iter().find(|p| p.pubkey == h)
    }
    pub fn peer_mut(&mut self, k: &Key) -> Option<&mut Peer> {
        let h = hex(k);
        self.peers.iter_mut().find(|p| p.pubkey == h)
    }
    pub fn is_trusted(&self, k: &Key) -> bool {
        self.peer(k).is_some_and(|p| !p.removed)
    }
}

pub fn config_path() -> PathBuf {
    util::app_dir().join("config.json")
}

/// Returns (config, secret key, first_run).
pub fn load_or_create() -> R<(Config, Key, bool)> {
    let path = config_path();
    if path.exists() {
        let text = std::fs::read_to_string(&path).map_err(err)?;
        // Tolerate a UTF-8 BOM (some editors add one when the file is edited by hand).
        let text = text.trim_start_matches('\u{feff}');
        let cfg: Config = serde_json::from_str(text).map_err(|e| format!("config.json is damaged: {e}"))?;
        let blob = unhex(&cfg.secret_key).ok_or("config.json: bad key encoding")?;
        let sk: Key = win::unprotect(&blob)
            .and_then(|v| v.try_into().ok())
            .ok_or("Could not unlock this device's key (was config.json copied from another PC or user?)")?;
        if hex(&util::public_from_secret(&sk)) != cfg.public_key {
            return Err("config.json: key mismatch".into());
        }
        return Ok((cfg, sk, false));
    }

    let sk = util::generate_secret();
    let pk = util::public_from_secret(&sk);
    let protected = win::protect(&sk).ok_or("DPAPI encryption failed")?;
    let port = std::env::var("EDGEDROP_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(DEFAULT_PORT);
    let receive_dir = std::env::var("EDGEDROP_RECV")
        .ok()
        .or_else(win::downloads_dir)
        .unwrap_or_else(|| util::app_dir().join("Inbox").to_string_lossy().into_owned());
    let name = std::env::var("EDGEDROP_NAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "My PC".into());
    let cfg = Config {
        device_name: util::truncate_utf8(&name, 48).to_string(),
        name_updated_at: now_ms(),
        port,
        receive_dir,
        edge: Edge::Right,
        strip_pos: 0.5,
        max_file_gb: 20,
        secret_key: hex(&protected),
        public_key: hex(&pk),
        peers: Vec::new(),
    };
    save(&cfg)?;
    Ok((cfg, sk, true))
}

pub fn save(cfg: &Config) -> R<()> {
    let path = config_path();
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(cfg).map_err(err)?;
    std::fs::write(&tmp, text).map_err(err)?;
    std::fs::rename(&tmp, &path).map_err(err)
}
