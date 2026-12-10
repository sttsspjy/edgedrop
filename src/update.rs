//! Keeping EdgeDrop up to date without copying a new .exe to every PC by hand.
//!
//! Three ways an update arrives:
//!  * **Update source**: once a day (and from "Check for updates now") EdgeDrop reads
//!    `latest.json` from the project's GitHub releases, from any https URL, or from a folder
//!    (a synced OneDrive/Dropbox folder or a NAS share works well for private builds), then
//!    downloads `edgedrop.exe` and checks its size and SHA-256.
//!  * **Your other devices**: every EdgeDrop connection says which version each side runs.
//!    When a paired device runs a newer one, this PC fetches it from that device over the
//!    same encrypted, mutually authenticated channel used for files.
//!  * **A file you pick** ("Update from a file…").
//!
//! If the build contains a release key (release-key.pub at build time), an update from a
//! paired device installs by itself only with a valid Ed25519 signature from that key;
//! otherwise it waits for one click. Updates from the configured source must carry a valid
//! signature whenever a release key is built in.
//!
//! Installing = rename the running exe to edgedrop.old.exe (Windows allows renaming a running
//! program), put the new one in its place, start it, and quit. The new process waits for the
//! old one to exit, deletes the .old.exe and says "Updated". It happens only while nothing is
//! being transferred.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::proto::{CHUNK, M_DATA, M_DONE, M_UPD_GET, M_UPD_INFO, Rd, Session, W};
use crate::state::{self, Action, Staged, Upd, st};
use crate::util::{self, Key, R, VERSION, err, hex, now_ms, unhex, unhex32};
use crate::{log, net};

const SIG_CONTEXT: &[u8] = b"edgedrop release v1\n";
const MAX_EXE: u64 = 64 * 1024 * 1024;
const RELEASE_KEY: Option<&str> = option_env!("EDGEDROP_RELEASE_KEY");
const DEFAULT_SOURCE: &str = env!("EDGEDROP_DEFAULT_UPDATE_SOURCE");
const CHECK_EVERY_MS: u64 = 20 * 3600 * 1000;

static CHECKING: AtomicBool = AtomicBool::new(false);
static PEER_FETCH: AtomicBool = AtomicBool::new(false);
/// Versions that failed to download or verify this session (don't retry them on every ping).
static BAD_VERSIONS: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Flag(&'static AtomicBool);
impl Drop for Flag {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

// ---------- versions ----------

/// (major, minor, patch, 1 for a release / 0 for a pre-release like 1.0.0-beta)
pub fn parse_version(v: &str) -> Option<(u64, u64, u64, u8)> {
    let v = v.trim().trim_start_matches('v');
    let (core, pre) = match v.split_once('-') {
        Some((c, _)) => (c, true),
        None => (v.split('+').next().unwrap_or(v), false),
    };
    let mut it = core.split('.').map(|p| p.parse::<u64>());
    let (a, b, c) = (it.next()?.ok()?, it.next().unwrap_or(Ok(0)).ok()?, it.next().unwrap_or(Ok(0)).ok()?);
    if it.next().is_some() {
        return None;
    }
    Some((a, b, c, if pre { 0 } else { 1 }))
}

/// True if version `a` is newer than `b` (false if either doesn't parse).
pub fn is_newer(a: &str, b: &str) -> bool {
    matches!((parse_version(a), parse_version(b)), (Some(x), Some(y)) if x > y)
}

// ---------- integrity and signatures ----------

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let d = Sha256::digest(data);
    let mut out = [0u8; 32];
    out.copy_from_slice(&d);
    out
}

fn signed_message(version: &str, sha: &[u8; 32]) -> Vec<u8> {
    [SIG_CONTEXT, version.as_bytes(), b"\n", hex(sha).as_bytes()].concat()
}

pub fn release_key() -> Option<Key> {
    RELEASE_KEY.and_then(unhex32)
}

fn verify_with(key: &Key, version: &str, sha: &[u8; 32], sig_hex: Option<&str>) -> bool {
    let Some(sig) = sig_hex.and_then(|s| unhex(s.trim())).and_then(|v| <[u8; 64]>::try_from(v).ok()) else { return false };
    let Ok(vk) = VerifyingKey::from_bytes(key) else { return false };
    vk.verify_strict(&signed_message(version, sha), &Signature::from_bytes(&sig)).is_ok()
}

/// Valid signature from the built-in release key (false when there is no key).
pub fn verify(version: &str, sha: &[u8; 32], sig_hex: Option<&str>) -> bool {
    release_key().is_some_and(|k| verify_with(&k, version, sha, sig_hex))
}

/// `edgedrop --gen-release-key`: (private seed hex, public key hex).
pub fn gen_key() -> (String, String) {
    let seed = util::random::<32>();
    let pk = SigningKey::from_bytes(&seed).verifying_key().to_bytes();
    (hex(&seed), hex(&pk))
}

/// Signature (hex) of an exe for `version`, with the private seed (hex).
pub fn sign(seed_hex: &str, version: &str, exe: &[u8]) -> R<String> {
    let seed = unhex32(seed_hex.trim()).ok_or("the signing key must be 64 hex characters")?;
    let sig = SigningKey::from_bytes(&seed).sign(&signed_message(version, &sha256(exe)));
    Ok(hex(&sig.to_bytes()))
}

pub fn sig_path(exe: &Path) -> PathBuf {
    let mut s = exe.as_os_str().to_owned();
    s.push(".sig");
    PathBuf::from(s)
}

fn old_path(exe: &Path) -> PathBuf {
    let stem = exe.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "edgedrop".into());
    exe.with_file_name(format!("{stem}.old.exe"))
}

fn looks_like_exe(b: &[u8]) -> bool {
    b.len() > 1024 && b.starts_with(b"MZ")
}

// ---------- update source: latest.json ----------

#[derive(Deserialize, Debug)]
pub struct Manifest {
    pub version: String,
    pub sha256: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub sig: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Debug, PartialEq)]
enum Source {
    /// URL of latest.json
    Http(String),
    /// Folder holding latest.json and edgedrop.exe
    Folder(PathBuf),
}

pub fn source_setting() -> String {
    state::try_st()
        .and_then(|g| g.cfg.update_source.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_SOURCE.to_string())
}

pub fn default_source() -> &'static str {
    DEFAULT_SOURCE
}

fn parse_source(s: &str) -> Option<Source> {
    let s = s.trim().trim_matches('"');
    if s.is_empty() {
        return None;
    }
    if s.starts_with("https://") {
        let url = if s.ends_with(".json") { s.to_string() } else { format!("{}/latest.json", s.trim_end_matches('/')) };
        return Some(Source::Http(url));
    }
    if s.starts_with("http://") {
        return None; // never install code fetched over plain http
    }
    let p = PathBuf::from(s);
    let dir = if s.to_ascii_lowercase().ends_with(".json") { p.parent()?.to_path_buf() } else { p };
    Some(Source::Folder(dir))
}

fn source_label(src: &Source) -> String {
    match src {
        Source::Http(u) if u.starts_with("https://github.com/") => "GitHub".into(),
        Source::Http(u) => u.split('/').nth(2).unwrap_or("the web").to_string(),
        Source::Folder(p) => p.display().to_string(),
    }
}

fn read_manifest(src: &Source) -> R<Manifest> {
    let bytes = match src {
        Source::Http(url) => http_get(url, 64 * 1024, &mut |_, _| {})?,
        Source::Folder(dir) => fs::read(dir.join("latest.json")).map_err(|e| format!("{}: {e}", dir.join("latest.json").display()))?,
    };
    let text = String::from_utf8_lossy(&bytes);
    serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| format!("latest.json is not valid: {e}"))
}

fn fetch_exe(src: &Source, m: &Manifest, progress: &mut dyn FnMut(u64, u64)) -> R<Vec<u8>> {
    match src {
        Source::Http(manifest_url) => {
            let url = match &m.url {
                Some(u) if u.starts_with("https://") => u.clone(),
                _ => format!("{}/edgedrop.exe", manifest_url.rsplit_once('/').map(|x| x.0).unwrap_or(manifest_url)),
            };
            http_get(&url, MAX_EXE, progress)
        }
        Source::Folder(dir) => {
            let p = dir.join("edgedrop.exe");
            let b = fs::read(&p).map_err(|e| format!("{}: {e}", p.display()))?;
            progress(b.len() as u64, b.len() as u64);
            Ok(b)
        }
    }
}

/// HTTPS GET with WinHTTP (system TLS and proxy settings; follows redirects).
pub fn http_get(url: &str, max: u64, progress: &mut dyn FnMut(u64, u64)) -> R<Vec<u8>> {
    use windows::Win32::Networking::WinHttp::*;
    use windows::core::{HSTRING, PCWSTR, w};

    struct H(*mut core::ffi::c_void);
    impl Drop for H {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }
    let rest = url.strip_prefix("https://").ok_or("only https URLs are allowed")?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let fail = |what: &str| format!("{what} failed ({})", windows::core::Error::from_thread().message());
    unsafe {
        let ses = H(WinHttpOpen(
            &HSTRING::from(format!("EdgeDrop/{VERSION}")),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ));
        if ses.0.is_null() {
            return Err(fail("WinHttpOpen"));
        }
        let _ = WinHttpSetTimeouts(ses.0, 15_000, 15_000, 30_000, 30_000);
        let con = H(WinHttpConnect(ses.0, &HSTRING::from(host), INTERNET_DEFAULT_HTTPS_PORT, 0));
        if con.0.is_null() {
            return Err(fail("Connecting"));
        }
        let req = H(WinHttpOpenRequest(con.0, w!("GET"), &HSTRING::from(path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE));
        if req.0.is_null() {
            return Err(fail("Request"));
        }
        WinHttpSendRequest(req.0, None, None, 0, 0, 0).map_err(|e| format!("Can't reach {host} ({})", e.message()))?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).map_err(|e| format!("No answer from {host} ({})", e.message()))?;
        let query_num = |what: u32| -> Option<u64> {
            let mut v: u32 = 0;
            let mut len = 4u32;
            WinHttpQueryHeaders(req.0, what | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(&mut v as *mut u32 as *mut _), &mut len, std::ptr::null_mut())
                .ok()
                .map(|_| v as u64)
        };
        let status = query_num(WINHTTP_QUERY_STATUS_CODE).unwrap_or(0);
        if status == 404 {
            return Err("nothing published there yet (HTTP 404)".into());
        }
        if status != 200 {
            return Err(format!("HTTP {status} from {host}"));
        }
        let total = query_num(WINHTTP_QUERY_CONTENT_LENGTH).unwrap_or(0);
        if total > max {
            return Err("download is too large".into());
        }
        let mut out = Vec::with_capacity(total as usize);
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let mut n = 0u32;
            WinHttpReadData(req.0, buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut n).map_err(|e| format!("Download interrupted ({})", e.message()))?;
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n as usize]);
            if out.len() as u64 > max {
                return Err("download is too large".into());
            }
            progress(out.len() as u64, total);
        }
        Ok(out)
    }
}

// ---------- checking ----------

/// Start the once-a-day background check (first one shortly after startup).
pub fn start_background_checks() {
    net::spawn("update-timer", || {
        thread::sleep(Duration::from_secs(45));
        loop {
            maybe_check();
            thread::sleep(Duration::from_secs(6 * 3600));
        }
    });
}

/// Check if automatic updates are on and the last check is old enough.
pub fn maybe_check() {
    let due = {
        let g = st();
        g.cfg.auto_update && now_ms().saturating_sub(g.cfg.last_update_check) > CHECK_EVERY_MS && !matches!(g.update, Upd::Ready(_))
    };
    if due {
        check_now(false);
    }
}

/// Check the update source in the background. `manual` = the user asked (reports "up to date").
pub fn check_now(manual: bool) {
    if CHECKING.swap(true, Ordering::SeqCst) {
        return;
    }
    net::spawn("update-check", move || {
        let _f = Flag(&CHECKING);
        let prev = st().update.clone();
        if manual {
            set(Upd::Checking);
        }
        match check() {
            Ok(Some(staged)) => ready(staged),
            Ok(None) => {
                let mut g = st();
                if !matches!(g.update, Upd::Ready(_)) {
                    g.update = if manual || prev == Upd::Idle { Upd::UpToDate } else { prev };
                }
                if manual {
                    g.toast("EdgeDrop is up to date", format!("You have the latest version ({VERSION})."), Action::None);
                }
                drop(g);
                state::notify();
            }
            Err(e) => {
                log!("update check failed: {e}");
                let mut g = st();
                if !matches!(g.update, Upd::Ready(_)) {
                    g.update = if manual { Upd::Failed(e.clone()) } else { prev };
                }
                if manual {
                    g.toast("Couldn't check for updates", e, Action::None);
                }
                drop(g);
                state::notify();
            }
        }
    });
}

/// `edgedrop --check-update`: read the update source and report, without downloading.
pub fn cli_check() -> R<String> {
    let setting = source_setting();
    let src = parse_source(&setting).ok_or("no update source configured")?;
    let m = read_manifest(&src)?;
    let verdict = if is_newer(&m.version, VERSION) { "newer, would update" } else { "not newer" };
    let signed = match release_key() {
        Some(_) => "a release key is built in: the update must be signed",
        None => "no release key built in",
    };
    Ok(format!("source: {setting}
latest: {} ({verdict}; this is {VERSION})
{signed}", m.version))
}

fn set(u: Upd) {
    st().update = u;
    state::notify();
}

fn check() -> R<Option<Staged>> {
    let setting = source_setting();
    let src = parse_source(&setting).ok_or("No update source is set (Updates \u{2192} Update source\u{2026})")?;
    // Count the attempt even if it fails, so an unreachable source is tried once a day, not on every hover.
    {
        let mut g = st();
        g.cfg.last_update_check = now_ms();
        g.save();
    }
    let m = read_manifest(&src)?;
    log!("update source says {} (we run {VERSION})", m.version);
    if !is_newer(&m.version, VERSION) {
        return Ok(None);
    }
    if let Upd::Ready(s) = &st().update && !is_newer(&m.version, &s.version) {
        return Ok(Some(s.clone()));
    }
    let version = m.version.clone();
    set(Upd::Downloading { version: version.clone(), pct: 0 });
    let mut last = Instant::now();
    let bytes = fetch_exe(&src, &m, &mut |done, total| {
        if total > 0 && last.elapsed() > Duration::from_millis(250) {
            last = Instant::now();
            set(Upd::Downloading { version: version.clone(), pct: (done * 100 / total) as u32 });
        }
    })?;
    if m.size != 0 && bytes.len() as u64 != m.size {
        return Err("the download is incomplete".into());
    }
    let sha = sha256(&bytes);
    if !hex(&sha).eq_ignore_ascii_case(m.sha256.trim()) {
        return Err("the download is damaged (SHA-256 mismatch)".into());
    }
    if !looks_like_exe(&bytes) {
        return Err("the download is not a Windows program".into());
    }
    if release_key().is_some() && !verify(&m.version, &sha, m.sig.as_deref()) {
        return Err(format!("{} is not signed with the EdgeDrop release key; not installing it", m.version));
    }
    let path = stage_bytes(&m.version, &bytes)?;
    log!("downloaded update {} from {}", m.version, source_label(&src));
    Ok(Some(Staged {
        version: m.version,
        path,
        sig: m.sig.filter(|s| !s.trim().is_empty()),
        trusted: true,
        from: source_label(&src),
        // "Update automatically" off: it waits for a click (footer, menu or notification).
        install_when_idle: st().cfg.auto_update,
    }))
}

fn stage_bytes(version: &str, bytes: &[u8]) -> R<PathBuf> {
    let dir = util::app_dir().join("update");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).map_err(err)?;
    let safe: String = version.chars().filter(|c| c.is_ascii_alphanumeric() || ".-+".contains(*c)).collect();
    let p = dir.join(format!("edgedrop-{safe}.exe"));
    fs::write(&p, bytes).map_err(|e| format!("Can't save the update: {e}"))?;
    Ok(p)
}

/// A staged update is ready: install it when idle, or ask.
fn ready(s: Staged) {
    let mut g = st();
    if let Upd::Ready(cur) = &g.update && !is_newer(&s.version, &cur.version) && cur.trusted >= s.trusted {
        return;
    }
    if s.install_when_idle {
        g.toast(format!("Updating EdgeDrop to {}", s.version), "It restarts by itself in a moment (when no transfer is running).", Action::None);
    } else {
        g.toast(
            format!("EdgeDrop {} is available", s.version),
            format!("Got it from {}. Click to install it (EdgeDrop restarts in a second).", s.from),
            Action::InstallUpdate,
        );
    }
    g.update = Upd::Ready(s);
    drop(g);
    state::notify();
}

// ---------- from your other devices ----------

/// A paired device runs `version` (newer than ours): fetch it in the background.
pub fn fetch_from_peer_later(pk: Key, version: String) {
    {
        let g = st();
        if !g.cfg.peer_updates {
            return;
        }
        match &g.update {
            Upd::Ready(s) if !is_newer(&version, &s.version) => return,
            Upd::Downloading { .. } => return,
            _ => {}
        }
    }
    if BAD_VERSIONS.lock().map(|b| b.contains(&version)).unwrap_or(false) || PEER_FETCH.swap(true, Ordering::SeqCst) {
        return;
    }
    net::spawn("peer-update", move || {
        let _f = Flag(&PEER_FETCH);
        // Let whatever connection told us about the version finish its own work first.
        thread::sleep(Duration::from_secs(2));
        match fetch_from_peer(&pk) {
            Ok(s) => {
                log!("fetched EdgeDrop {} from {} (signed: {})", s.version, s.from, s.trusted);
                ready(s);
            }
            Err(e) => {
                log!("fetching update {version} from a paired device failed: {e}");
                if let Ok(mut b) = BAD_VERSIONS.lock() {
                    b.push(version);
                }
                let mut g = st();
                if matches!(g.update, Upd::Downloading { .. }) {
                    g.update = Upd::Idle;
                }
                drop(g);
                state::notify();
            }
        }
    });
}

fn fetch_from_peer(pk: &Key) -> R<Staged> {
    let mut sess = net::connect_peer(pk)?;
    let from = st().cfg.peer(pk).map(|p| p.label().to_string()).unwrap_or_default();
    sess.send(&[M_UPD_GET])?;
    let _ = sess.stream.set_read_timeout(Some(Duration::from_secs(30)));
    let info = sess.recv()?.to_vec();
    if info[0] != M_UPD_INFO {
        return Err("unexpected reply".into());
    }
    let mut r = Rd::new(&info[1..]);
    let (version, size, sha, sig) = (r.str()?, r.u64()?, r.key()?, r.str()?);
    if !is_newer(&version, VERSION) {
        return Err(format!("{version} is not newer"));
    }
    if !(1024..=MAX_EXE).contains(&size) {
        return Err("bad size".into());
    }
    set(Upd::Downloading { version: version.clone(), pct: 0 });
    let mut buf: Vec<u8> = Vec::with_capacity(size as usize);
    let mut last = Instant::now();
    loop {
        let m = sess.recv()?;
        match m[0] {
            M_DATA => {
                buf.extend_from_slice(&m[1..]);
                if buf.len() as u64 > size {
                    return Err("sent more than announced".into());
                }
                if last.elapsed() > Duration::from_millis(250) {
                    last = Instant::now();
                    set(Upd::Downloading { version: version.clone(), pct: (buf.len() as u64 * 100 / size) as u32 });
                }
            }
            M_DONE => break,
            _ => return Err("protocol error".into()),
        }
    }
    if buf.len() as u64 != size || sha256(&buf) != sha {
        return Err("the copy is damaged".into());
    }
    if !looks_like_exe(&buf) {
        return Err("not a Windows program".into());
    }
    let sig = Some(sig).filter(|s| !s.is_empty());
    let trusted = verify(&version, &sha, sig.as_deref());
    let path = stage_bytes(&version, &buf)?;
    let auto = trusted && st().cfg.auto_update;
    Ok(Staged { version, path, sig, trusted, from, install_when_idle: auto })
}

/// Answer M_UPD_GET: send the exe we are running (and its release signature, if we have one).
pub fn serve(sess: &mut Session) -> R<()> {
    let exe = std::env::current_exe().map_err(err)?;
    let bytes = fs::read(&exe).map_err(err)?;
    let sha = sha256(&bytes);
    let sig = fs::read_to_string(sig_path(&exe)).map(|s| s.trim().to_string()).unwrap_or_default();
    log!("sending this EdgeDrop build ({VERSION}) to a paired device");
    sess.send(&W::new(M_UPD_INFO).str(VERSION).u64(bytes.len() as u64).bytes(&sha).str(&sig).0)?;
    let mut frame = Vec::with_capacity(1 + CHUNK);
    for chunk in bytes.chunks(CHUNK) {
        frame.clear();
        frame.push(M_DATA);
        frame.extend_from_slice(chunk);
        sess.send(&frame)?;
    }
    sess.send(&[M_DONE])
}

// ---------- from a file ----------

/// "Update from a file…": read the picked exe's version by asking it, and stage it.
pub fn from_file(path: &Path) -> R<Staged> {
    let bytes = fs::read(path).map_err(|e| format!("Can't read {}: {e}", path.display()))?;
    if !looks_like_exe(&bytes) || bytes.len() as u64 > MAX_EXE {
        return Err("That is not an EdgeDrop program file.".into());
    }
    let version = run_version(path)?;
    let sig = fs::read_to_string(sig_path(path)).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let staged = stage_bytes(&version, &bytes)?;
    Ok(Staged { version, path: staged, sig, trusted: true, from: "a file".into(), install_when_idle: false })
}

/// Run `exe --version` and return the version it prints ("edgedrop 1.2.3").
fn run_version(exe: &Path) -> R<String> {
    let mut child = Command::new(exe)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Can't start {}: {e}", exe.display()))?;
    let start = Instant::now();
    loop {
        if child.try_wait().map_err(err)?.is_some() {
            break;
        }
        if start.elapsed() > Duration::from_secs(15) {
            let _ = child.kill();
            return Err("The new version did not respond.".into());
        }
        thread::sleep(Duration::from_millis(50));
    }
    let mut out = String::new();
    if let Some(mut so) = child.stdout.take() {
        use std::io::Read;
        let _ = so.read_to_string(&mut out);
    }
    out.trim()
        .strip_prefix("edgedrop ")
        .map(str::trim)
        .filter(|v| parse_version(v).is_some())
        .map(String::from)
        .ok_or_else(|| "That program is not EdgeDrop (or is older than 0.2).".to_string())
}

// ---------- installing ----------

/// Swap in the staged exe and start it. On success the caller must quit right away.
pub fn install(s: &Staged) -> R<()> {
    // The new build has to start and report the version we expect before we commit to it.
    let v = run_version(&s.path)?;
    if v != s.version {
        return Err(format!("The update reports version {v}, expected {}.", s.version));
    }
    let exe = std::env::current_exe().map_err(err)?;
    let old = old_path(&exe);
    let _ = fs::remove_file(&old);
    fs::rename(&exe, &old).map_err(|e| format!("Can't replace {}: {e}", exe.display()))?;
    if let Err(e) = fs::copy(&s.path, &exe) {
        let _ = fs::rename(&old, &exe);
        return Err(format!("Can't write {}: {e}", exe.display()));
    }
    let _ = match &s.sig {
        Some(sig) => fs::write(sig_path(&exe), sig),
        None => fs::remove_file(sig_path(&exe)).or(Ok(())),
    };
    let child = Command::new(&exe).arg("--after-update").arg(std::process::id().to_string()).arg(VERSION).spawn();
    if let Err(e) = child {
        let _ = fs::remove_file(&exe);
        let _ = fs::rename(&old, &exe);
        return Err(format!("Can't start the new version: {e}"));
    }
    let _ = fs::remove_dir_all(util::app_dir().join("update"));
    log!("installed {} (from {}), restarting", s.version, s.from);
    Ok(())
}

/// In the freshly started new version: wait for the old process to exit, then tidy up.
pub fn after_update(old_pid: u32) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, old_pid) {
            WaitForSingleObject(h, 20_000);
            let _ = CloseHandle(h);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let old = old_path(&exe);
        for _ in 0..20 {
            if !old.exists() || fs::remove_file(&old).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(250));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_order() {
        assert!(is_newer("0.2.0", "0.1.9"));
        assert!(is_newer("1.0.0", "0.99.99"));
        assert!(is_newer("0.2.1", "0.2.0"));
        assert!(is_newer("v0.3", "0.2.9"));
        assert!(is_newer("1.0.0", "1.0.0-beta.2"));
        assert!(!is_newer("1.0.0-beta.2", "1.0.0"));
        assert!(!is_newer("0.2.0", "0.2.0"));
        assert!(!is_newer("garbage", "0.1.0"));
        assert!(!is_newer("0.1.0", "garbage"));
        assert_eq!(parse_version("1.2.3+build5"), Some((1, 2, 3, 1)));
        assert_eq!(parse_version("1.2.3.4"), None);
    }

    #[test]
    fn signatures_bind_version_and_content() {
        let (seed, pk_hex) = gen_key();
        let pk = unhex32(&pk_hex).unwrap();
        let exe = b"MZ pretend this is a program".to_vec();
        let sig = sign(&seed, "1.2.3", &exe).unwrap();
        let sha = sha256(&exe);
        assert!(verify_with(&pk, "1.2.3", &sha, Some(&sig)));
        assert!(!verify_with(&pk, "1.2.4", &sha, Some(&sig)), "a signature is for one version only");
        assert!(!verify_with(&pk, "1.2.3", &sha256(b"MZ something else"), Some(&sig)));
        assert!(!verify_with(&pk, "1.2.3", &sha, None));
        assert!(!verify_with(&pk, "1.2.3", &sha, Some("zz")));
        let other = unhex32(&gen_key().1).unwrap();
        assert!(!verify_with(&other, "1.2.3", &sha, Some(&sig)));
    }

    #[test]
    fn sources() {
        assert_eq!(
            parse_source("https://github.com/o/r/releases/latest/download/latest.json"),
            Some(Source::Http("https://github.com/o/r/releases/latest/download/latest.json".into()))
        );
        assert_eq!(parse_source("https://example.com/edgedrop/"), Some(Source::Http("https://example.com/edgedrop/latest.json".into())));
        assert_eq!(parse_source("http://example.com/latest.json"), None, "no plain http");
        assert_eq!(parse_source("\"D:\\OneDrive\\EdgeDrop\""), Some(Source::Folder(PathBuf::from("D:\\OneDrive\\EdgeDrop"))));
        assert_eq!(parse_source("\\\\nas\\apps\\edgedrop\\latest.json"), Some(Source::Folder(PathBuf::from("\\\\nas\\apps\\edgedrop"))));
        assert_eq!(parse_source("  "), None);
        assert_eq!(source_label(&Source::Http("https://github.com/x".into())), "GitHub");
        assert_eq!(source_label(&Source::Http("https://dl.example.com/a/latest.json".into())), "dl.example.com");
    }

    #[test]
    fn manifest_parses_with_optional_fields() {
        let m: Manifest = serde_json::from_str(r#"{"version":"0.3.0","sha256":"ab"}"#).unwrap();
        assert_eq!(m.version, "0.3.0");
        assert!(m.sig.is_none() && m.url.is_none() && m.size == 0);
    }

    /// Talks to the internet: run with --ignored.
    #[test]
    #[ignore]
    fn https_get_follows_redirects() {
        let body = http_get("https://github.com/rust-lang/rust/raw/HEAD/README.md", 1 << 20, &mut |_, _| {}).unwrap();
        assert!(String::from_utf8_lossy(&body).contains("Rust"));
        let e = http_get("https://github.com/rust-lang/rust/releases/download/no-such-tag/x.json", 1 << 20, &mut |_, _| {}).unwrap_err();
        assert!(e.contains("404"), "{e}");
    }

    #[test]
    fn folder_source_downloads_and_verifies() {
        let dir = std::env::temp_dir().join(format!("edgedrop-upd-{}", hex(&util::random::<6>())));
        fs::create_dir_all(&dir).unwrap();
        let mut exe = b"MZ".to_vec();
        exe.resize(4096, 7);
        fs::write(dir.join("edgedrop.exe"), &exe).unwrap();
        let manifest = format!(r#"{{"version":"9.0.0","sha256":"{}","size":{}}}"#, hex(&sha256(&exe)), exe.len());
        fs::write(dir.join("latest.json"), manifest).unwrap();
        let src = parse_source(dir.to_str().unwrap()).unwrap();
        let m = read_manifest(&src).unwrap();
        let got = fetch_exe(&src, &m, &mut |_, _| {}).unwrap();
        assert_eq!(got, exe);
        assert!(hex(&sha256(&got)).eq_ignore_ascii_case(&m.sha256));
        fs::remove_dir_all(&dir).unwrap();
    }
}
