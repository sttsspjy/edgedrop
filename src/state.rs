//! Process-wide state shared by the UI thread and the network threads.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::config::{self, Config};
use crate::util::Key;

pub const WM_APP_REFRESH: u32 = WM_APP + 1;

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

/// Outgoing transfers to one device (several drops queue up behind each other).
pub struct Outgoing {
    pub done: u64,
    pub total: u64,
    pub jobs: u32,
    pub state: XState,
    pub ended: Option<Instant>,
    pub cancel: Arc<AtomicBool>,
}

pub struct Incoming {
    pub from: Key,
    pub done: u64,
    pub total: u64,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Flash {
    Good,
    Bad,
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
}

impl Shared {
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

    /// Up to four paired devices, in the order they were paired: one per tile.
    pub fn tile_peers(&self) -> Vec<(Key, String)> {
        self.cfg.active_peers().filter_map(|p| Some((p.key()?, p.label().to_string()))).take(4).collect()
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
}

static SHARED: OnceLock<Mutex<Shared>> = OnceLock::new();
static HWND_VAL: AtomicUsize = AtomicUsize::new(0);

pub fn init(cfg: Config, sk: Key) {
    let pk = crate::util::public_from_secret(&sk);
    let _ = SHARED.set(Mutex::new(Shared {
        cfg,
        sk,
        pk,
        presence: HashMap::new(),
        pinging: Vec::new(),
        outgoing: HashMap::new(),
        incoming: HashMap::new(),
        next_incoming: 1,
        last_received: None,
        flash: None,
        pairing_until: None,
    }));
}

pub fn st() -> MutexGuard<'static, Shared> {
    SHARED.get().expect("state not initialised").lock().unwrap_or_else(|p| p.into_inner())
}

pub fn set_hwnd(h: HWND) {
    HWND_VAL.store(h.0 as usize, Ordering::SeqCst);
}

/// Ask the UI thread to repaint. Safe to call from any thread, with or without the lock held.
pub fn notify() {
    let h = HWND_VAL.load(Ordering::SeqCst);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut _)), WM_APP_REFRESH, WPARAM(0), LPARAM(0));
        }
    }
}
