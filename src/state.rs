//! Process-wide state shared by the UI thread and the network threads.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::config::{self, Config};
use crate::util::{self, Key};

pub const WM_APP_REFRESH: u32 = WM_APP + 1;
/// Most devices shown as tiles (the panel grows a row per two devices).
pub const MAX_TILES: usize = 8;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Presence {
    Unknown,
    Checking,
    Online,
    Offline,
}

#[derive(Clone, PartialEq, Debug)]
pub enum XState {
    Running,
    Done,
    Failed(String),
}

/// What a drop (or "Send clipboard") hands to a device.
#[derive(Clone, Debug, PartialEq)]
pub enum Payload {
    Files(Vec<PathBuf>),
    /// Goes straight onto the other device's clipboard.
    Text(String),
}

impl Payload {
    /// Short description for the tile: "photo.jpg", "3 items", "Text".
    pub fn label(&self) -> String {
        match self {
            Payload::Text(_) => "Text".into(),
            Payload::Files(p) if p.len() == 1 => {
                p[0].file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p[0].display().to_string())
            }
            Payload::Files(p) => format!("{} items", p.len()),
        }
    }
}

/// Smoothed transfer rate.
#[derive(Clone, Copy, Debug)]
pub struct Speed {
    pub rate: f64,
    at: Instant,
    bytes: u64,
}

impl Speed {
    pub fn new(bytes: u64) -> Self {
        Speed { rate: 0.0, at: Instant::now(), bytes }
    }
    pub fn sample(&mut self, done: u64) {
        let dt = self.at.elapsed().as_secs_f64();
        if dt < 0.4 {
            return;
        }
        let inst = done.saturating_sub(self.bytes) as f64 / dt;
        self.rate = if self.rate == 0.0 { inst } else { self.rate * 0.7 + inst * 0.3 };
        self.at = Instant::now();
        self.bytes = done;
    }
    /// "38 MB/s · 0:12 left" once a rate is known.
    pub fn describe(&self, done: u64, total: u64) -> Option<String> {
        (self.rate > 1.0).then(|| {
            let left = total.saturating_sub(done) as f64 / self.rate;
            format!("{}/s \u{00b7} {} left", util::fmt_bytes(self.rate as u64), util::fmt_eta(left))
        })
    }
}

/// Outgoing transfers to one device (several drops queue up behind each other).
pub struct Outgoing {
    pub done: u64,
    pub total: u64,
    pub jobs: u32,
    pub state: XState,
    pub ended: Option<Instant>,
    pub cancel: Arc<AtomicBool>,
    /// What is being sent, for the tile ("photo.jpg", "3 items").
    pub label: String,
    pub speed: Speed,
    /// Payloads that failed, offered as "click to retry".
    pub retry: Vec<Payload>,
}

impl Outgoing {
    pub fn new() -> Self {
        Outgoing {
            done: 0,
            total: 0,
            jobs: 0,
            state: XState::Running,
            ended: None,
            cancel: Arc::new(AtomicBool::new(false)),
            label: String::new(),
            speed: Speed::new(0),
            retry: Vec::new(),
        }
    }
}

pub struct Incoming {
    pub from: Key,
    pub done: u64,
    pub total: u64,
    pub count: u32,
    pub speed: Speed,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Flash {
    Good,
    Bad,
}

/// What clicking a notification does.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    None,
    Show(PathBuf),
    OpenUrl(String),
    InstallUpdate,
    OpenPanel,
}

/// Work only the UI thread can do, queued by network threads.
#[derive(Clone, Debug, PartialEq)]
pub enum UiEvent {
    Toast { title: String, body: String, action: Action },
    SetClipboard(String),
}

/// One entry of "Recently received".
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct HistItem {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    pub from: String,
    pub at: u64,
    #[serde(default)]
    pub count: u32,
}

/// A downloaded update waiting to be installed.
#[derive(Clone, Debug, PartialEq)]
pub struct Staged {
    pub version: String,
    pub path: PathBuf,
    pub sig: Option<String>,
    /// Signed with the release key, or fetched from the configured update source: installs
    /// without asking. Builds from a paired device without a valid signature need a click.
    pub trusted: bool,
    /// "GitHub", a folder path, or the device it came from.
    pub from: String,
    /// Install as soon as nothing is being transferred.
    pub install_when_idle: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Upd {
    Idle,
    Checking,
    Downloading { version: String, pct: u32 },
    UpToDate,
    Ready(Staged),
    Failed(String),
}

pub struct Shared {
    pub cfg: Config,
    pub sk: Key,
    pub pk: Key,
    pub presence: HashMap<Key, (Presence, Option<Instant>)>,
    pub pinging: Vec<Key>,
    pub outgoing: HashMap<Key, Outgoing>,
    pub incoming: HashMap<u64, Incoming>,
    pub next_incoming: u64,
    pub last_received: Option<(PathBuf, String, Instant)>,
    pub flash: Option<(Flash, Instant)>,
    pub pairing_until: Option<Instant>,
    pub history: Vec<HistItem>,
    pub events: Vec<UiEvent>,
    pub update: Upd,
}

const HISTORY_MAX: usize = 15;

impl Shared {
    pub fn new(cfg: Config, sk: Key) -> Self {
        Shared {
            cfg,
            sk,
            pk: util::public_from_secret(&sk),
            presence: HashMap::new(),
            pinging: Vec::new(),
            outgoing: HashMap::new(),
            incoming: HashMap::new(),
            next_incoming: 1,
            last_received: None,
            flash: None,
            pairing_until: None,
            history: Vec::new(),
            events: Vec::new(),
            update: Upd::Idle,
        }
    }

    pub fn save(&self) {
        if let Err(e) = config::save(&self.cfg) {
            crate::log!("saving config failed: {e}");
        }
    }

    pub fn flash(&mut self, f: Flash, ms: u64) {
        self.flash = Some((f, Instant::now() + Duration::from_millis(ms)));
    }

    pub fn pairing_active(&self) -> bool {
        self.pairing_until.is_some_and(|t| t > Instant::now())
    }

    pub fn presence(&self, k: &Key) -> Presence {
        self.presence.get(k).map(|p| p.0).unwrap_or(Presence::Unknown)
    }

    pub fn set_presence(&mut self, k: &Key, p: Presence) {
        let when = if matches!(p, Presence::Online | Presence::Offline) { Some(Instant::now()) } else { None };
        self.presence.insert(*k, (p, when));
    }

    /// Paired devices in the order they were paired, one per tile.
    pub fn tile_peers(&self) -> Vec<(Key, String)> {
        self.cfg.active_peers().filter_map(|p| Some((p.key()?, p.label().to_string()))).take(MAX_TILES).collect()
    }

    /// Combined progress of everything in flight, for the collapsed strip.
    pub fn overall_progress(&self) -> Option<f32> {
        let (mut d, mut t) = (0u64, 0u64);
        for o in self.outgoing.values().filter(|o| o.state == XState::Running) {
            d += o.done;
            t += o.total;
        }
        for i in self.incoming.values() {
            d += i.done;
            t += i.total;
        }
        let any = self.outgoing.values().any(|o| o.state == XState::Running) || !self.incoming.is_empty();
        any.then(|| if t == 0 { 0.0 } else { (d as f64 / t as f64) as f32 })
    }

    pub fn busy(&self) -> bool {
        self.overall_progress().is_some()
    }

    /// Queue a notification (shown by the UI thread if notifications are on).
    pub fn toast(&mut self, title: impl Into<String>, body: impl Into<String>, action: Action) {
        self.events.push(UiEvent::Toast { title: title.into(), body: body.into(), action });
    }

    pub fn add_history(&mut self, item: HistItem) {
        self.history.insert(0, item);
        self.history.truncate(HISTORY_MAX);
        save_history(&self.history);
    }
}

fn history_path() -> PathBuf {
    util::app_dir().join("history.json")
}

pub fn load_history() -> Vec<HistItem> {
    std::fs::read_to_string(history_path())
        .ok()
        .and_then(|t| serde_json::from_str::<Vec<HistItem>>(t.trim_start_matches('\u{feff}')).ok())
        .unwrap_or_default()
}

pub fn save_history(h: &[HistItem]) {
    if let Ok(text) = serde_json::to_string_pretty(h) {
        let _ = std::fs::write(history_path(), text);
    }
}

static SHARED: OnceLock<Mutex<Shared>> = OnceLock::new();
static HWND_VAL: AtomicUsize = AtomicUsize::new(0);

pub fn init(cfg: Config, sk: Key) {
    let mut s = Shared::new(cfg, sk);
    s.history = load_history();
    let _ = SHARED.set(Mutex::new(s));
}

pub fn st() -> MutexGuard<'static, Shared> {
    SHARED.get().expect("state not initialised").lock().unwrap_or_else(|p| p.into_inner())
}

/// The state, if `init` has run (CLI commands may not have set it up).
pub fn try_st() -> Option<MutexGuard<'static, Shared>> {
    SHARED.get().map(|m| m.lock().unwrap_or_else(|p| p.into_inner()))
}

pub fn set_hwnd(h: HWND) {
    HWND_VAL.store(h.0 as usize, Ordering::SeqCst);
}

pub fn hwnd() -> Option<HWND> {
    match HWND_VAL.load(Ordering::SeqCst) {
        0 => None,
        h => Some(HWND(h as *mut _)),
    }
}

/// Ask the UI thread to repaint (and handle queued events). Safe to call from any thread,
/// with or without the lock held.
pub fn notify() {
    if let Some(h) = hwnd() {
        unsafe {
            let _ = PostMessageW(Some(h), WM_APP_REFRESH, WPARAM(0), LPARAM(0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_labels() {
        assert_eq!(Payload::Text("x".into()).label(), "Text");
        assert_eq!(Payload::Files(vec![PathBuf::from("C:\\a\\photo.jpg")]).label(), "photo.jpg");
        assert_eq!(Payload::Files(vec![PathBuf::from("a"), PathBuf::from("b")]).label(), "2 items");
    }

    #[test]
    fn speed_needs_a_rate_before_describing() {
        let mut s = Speed::new(0);
        assert!(s.describe(0, 100).is_none());
        s.rate = 1024.0 * 1024.0;
        assert_eq!(s.describe(0, 10 * 1024 * 1024).unwrap(), "1.0 MB/s \u{00b7} 0:10 left");
        s.sample(5); // too soon after creation: ignored
        assert_eq!(s.rate, 1024.0 * 1024.0);
    }
}
