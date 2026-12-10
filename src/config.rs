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
    /// When this device last answered (ms since 1970), for "seen 2 h ago" on its tile.
    #[serde(default)]
    pub last_seen: u64,
    /// EdgeDrop version it reported the last time it connected.
    #[serde(default)]
    pub version: Option<String>,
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

/// How visible the collapsed strip is.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug, Default)]
pub enum StripStyle {
    #[default]
    Visible,
    Subtle,
    /// Invisible until hovered (it still shows transfer progress and flashes).
    Hidden,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug, Default)]
pub enum Theme {
    /// Follow Windows' light/dark app setting.
    #[default]
    System,
    Dark,
    Light,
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
fn d_true() -> bool {
    true
}
fn d_hover() -> u32 {
    150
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

    /// Monitor the strip sits on (its device name, e.g. \\.\DISPLAY2). None = primary.
    #[serde(default)]
    pub monitor: Option<String>,
    #[serde(default)]
    pub strip_style: StripStyle,
    /// How long the mouse must rest on the strip before it opens (dragging opens it at once).
    #[serde(default = "d_hover")]
    pub hover_delay_ms: u32,
    #[serde(default)]
    pub theme: Theme,
    #[serde(default = "d_true")]
    pub tray_icon: bool,
    #[serde(default = "d_true")]
    pub notifications: bool,
    /// Save what each device sends into its own subfolder of the receive folder.
    #[serde(default)]
    pub per_device_folders: bool,
    /// Keep "EdgeDrop - <device>" shortcuts in Explorer's Send to menu.
    #[serde(default)]
    pub send_to_menu: bool,
    /// Check the update source once a day and install new versions by themselves.
    #[serde(default = "d_true")]
    pub auto_update: bool,
    /// Pick up newer versions from paired devices.
    #[serde(default = "d_true")]
    pub peer_updates: bool,
    /// https URL of a latest.json, or a folder (e.g. a synced OneDrive folder or a NAS share)
    /// holding latest.json + edgedrop.exe. None = the project's GitHub releases.
    #[serde(default)]
    pub update_source: Option<String>,
    #[serde(default)]
    pub last_update_check: u64,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            device_name: "My PC".into(),
            name_updated_at: 0,
            port: DEFAULT_PORT,
            receive_dir: String::new(),
            edge: Edge::Right,
            strip_pos: 0.5,
            max_file_gb: 20,
            secret_key: String::new(),
            public_key: String::new(),
            peers: Vec::new(),
            monitor: None,
            strip_style: StripStyle::Visible,
            hover_delay_ms: d_hover(),
            theme: Theme::System,
            tray_icon: true,
            notifications: true,
            per_device_folders: false,
            send_to_menu: false,
            auto_update: true,
            peer_updates: true,
            update_source: None,
            last_update_check: 0,
        }
    }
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
    /// Find a paired device by its label, its own name, or the start of its key.
    pub fn find_peer(&self, query: &str) -> Option<&Peer> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return None;
        }
        self.active_peers()
            .find(|p| p.label().to_lowercase() == q || p.name.to_lowercase() == q)
            .or_else(|| self.active_peers().find(|p| q.len() >= 8 && p.pubkey.starts_with(&q)))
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
        secret_key: hex(&protected),
        public_key: hex(&pk),
        ..Config::default()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_config_files_still_load_with_new_defaults() {
        let old = r#"{"device_name":"PC","port":47819,"receive_dir":"C:\\x","edge":"Left","strip_pos":0.3,
            "max_file_gb":20,"secret_key":"00","public_key":"11",
            "peers":[{"pubkey":"ab","name":"Laptop","port":1,"updated_at":5}]}"#;
        let c: Config = serde_json::from_str(old).unwrap();
        assert_eq!(c.edge, Edge::Left);
        assert!(c.tray_icon && c.notifications && c.auto_update && c.peer_updates);
        assert_eq!(c.hover_delay_ms, 150);
        assert_eq!(c.strip_style, StripStyle::Visible);
        assert_eq!(c.peers[0].last_seen, 0);
        assert!(c.peers[0].version.is_none());
    }

    #[test]
    fn find_peer_by_label_name_or_key_prefix() {
        let mut c = Config::default();
        c.peers.push(Peer {
            pubkey: "0123456789abcdef".repeat(4),
            name: "LAPTOP-7".into(),
            alias: Some("Laptop".into()),
            addr: None,
            port: 1,
            updated_at: 1,
            removed: false,
            last_seen: 0,
            version: None,
        });
        assert!(c.find_peer("laptop").is_some());
        assert!(c.find_peer("LAPTOP-7").is_some());
        assert!(c.find_peer("0123456789ab").is_some());
        assert!(c.find_peer("0123").is_none(), "too short to be a key prefix");
        assert!(c.find_peer("desktop").is_none());
    }
}
