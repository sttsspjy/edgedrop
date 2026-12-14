//! Receiving side: no prompt. Files from a paired device go straight into the receive folder.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::proto::{KIND_DIR, KIND_FILE, M_ACCEPT, M_CANCEL, M_DATA, M_DONE, M_DONE_OK, M_FILE, M_REJECT, MAX_TEXT, Rd, Session, W};
use crate::state::{self, Action, Flash, HistItem, Incoming, Speed, UiEvent, st};
use crate::util::{GB, Key, R, err, fmt_bytes, now_ms};
use crate::{log, win};

const MAX_ENTRIES: u32 = 200_000;
const PART: &str = ".edgedrop-part";

pub fn receive(mut sess: Session, from: Key, offer: &[u8]) -> R<()> {
    crate::win::thread_full_speed();
    let mut r = Rd::new(&offer[1..]);
    let (count, total, largest) = (r.u32()?, r.u64()?, r.u64()?);
    let (dir, limit, from_name, mark) = {
        let g = st();
        let name = g.cfg.peer(&from).map(|p| p.label().to_string()).unwrap_or_default();
        // Files from someone else's PC get the same "from the internet" mark as downloads.
        let mark = g.cfg.peer(&from).is_some_and(|p| !p.is_own());
        let mut dir = PathBuf::from(&g.cfg.receive_dir);
        if g.cfg.per_device_folders {
            dir.push(device_folder(&name));
        }
        (dir, g.cfg.max_file_gb * GB, name, mark)
    };

    let reject = |sess: &mut Session, why: &str| -> R<()> {
        log!("rejected offer from {from_name}: {why}");
        sess.send(&W::new(M_REJECT).str(why).0)?;
        Err(why.to_string())
    };
    if largest > limit {
        return reject(&mut sess, &format!("larger than {} GB", limit / GB));
    }
    if count == 0 || count > MAX_ENTRIES {
        return reject(&mut sess, "too many files");
    }
    if fs::create_dir_all(&dir).is_err() {
        return reject(&mut sess, "receive folder unavailable");
    }
    if let Some(free) = win::disk_free(&dir) && total.saturating_add(64 * 1024 * 1024) > free {
        return reject(&mut sess, "receiver disk is full");
    }
    sess.send(&[M_ACCEPT])?;
    let _ = sess.stream.set_read_timeout(Some(Duration::from_secs(60)));

    let id = {
        let mut g = st();
        let id = g.next_incoming;
        g.next_incoming += 1;
        g.incoming.insert(id, Incoming { from, done: 0, total, count, speed: Speed::new(0) });
        id
    };
    state::notify();

    let mut last = Instant::now();
    let mut progress = |done: u64| {
        if last.elapsed() >= Duration::from_millis(120) {
            last = Instant::now();
            if let Some(i) = st().incoming.get_mut(&id) {
                i.done = done;
                i.speed.sample(done);
            }
            state::notify();
        }
    };
    let res = receive_files(&mut sess, &dir, count, total, limit, mark, &mut progress);

    let mut g = st();
    g.incoming.remove(&id);
    match &res {
        Ok(first) => {
            log!("received {count} item(s), {total} bytes from {from_name}");
            if let Some(p) = first {
                let what = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let body = if count > 1 && !p.is_dir() {
                    format!("{what} and more ({})", fmt_bytes(total))
                } else {
                    format!("{what} ({})", fmt_bytes(total))
                };
                g.toast(format!("Received from {from_name}"), body, Action::Show(p.clone()));
                g.add_history(HistItem {
                    path: Some(p.to_string_lossy().into_owned()),
                    text: None,
                    from: from_name.clone(),
                    at: now_ms(),
                    count,
                });
                g.last_received = Some((p.clone(), from_name, Instant::now()));
            }
            g.flash(Flash::Good, 1500);
        }
        Err(e) => {
            log!("receive from {from_name} failed: {e}");
            g.flash(Flash::Bad, 2500);
        }
    }
    drop(g);
    state::notify();
    res.map(|_| ())
}

/// Text sent with "Send clipboard" (or dragged text): straight onto this PC's clipboard.
pub fn receive_text(mut sess: Session, from: Key, bytes: &[u8]) -> R<()> {
    if bytes.is_empty() || bytes.len() > MAX_TEXT {
        return Err("bad text message".into());
    }
    let text = String::from_utf8(bytes.to_vec()).map_err(|_| "text is not UTF-8".to_string())?;
    sess.send(&[M_DONE_OK])?;
    let mut g = st();
    let from_name = g.cfg.peer(&from).map(|p| p.label().to_string()).unwrap_or_default();
    log!("received {} bytes of text from {from_name}", text.len());
    let preview: String = text.chars().take(80).map(|c| if c.is_control() { ' ' } else { c }).collect();
    let url = text.trim();
    let is_url = (url.starts_with("https://") || url.starts_with("http://")) && !url.contains(char::is_whitespace);
    let action = if is_url { Action::OpenUrl(url.to_string()) } else { Action::None };
    let title = if is_url { format!("Link from {from_name} (copied)") } else { format!("Text from {from_name} (copied)") };
    g.events.push(UiEvent::SetClipboard(text.clone()));
    g.toast(title, if is_url { format!("{preview}
Click to open it") } else { preview }, action);
    g.add_history(HistItem { path: None, text: Some(text), from: from_name, at: now_ms(), count: 1 });
    g.flash(Flash::Good, 1200);
    drop(g);
    state::notify();
    Ok(())
}

/// Folder name for "a folder per device" (the device's label, made safe for Windows).
pub fn device_folder(label: &str) -> String {
    sanitize(&label.replace('/', "_")).ok().and_then(|v| v.into_iter().next()).unwrap_or_else(|| "Other device".into())
}

/// Deletes the paths it holds unless disarmed (partial files after an error).
struct Cleanup(Vec<PathBuf>);
impl Drop for Cleanup {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = fs::remove_file(p);
        }
    }
}

pub fn receive_files(
    sess: &mut Session,
    dir: &Path,
    count: u32,
    total: u64,
    limit: u64,
    mark: bool,
    progress: &mut dyn FnMut(u64),
) -> R<Option<PathBuf>> {
    let mut tops: HashMap<String, String> = HashMap::new();
    let mut first: Option<PathBuf> = None;
    let mut received = 0u64;
    let mut seen = 0u32;
    loop {
        let msg = sess.recv()?;
        match msg[0] {
            M_FILE => {
                let mut r = Rd::new(&msg[1..]);
                let (kind, rel, size) = (r.u8()?, r.str()?, r.u64()?);
                seen += 1;
                if seen > count {
                    return Err("sender sent more entries than offered".into());
                }
                let comps = sanitize(&rel)?;
                let single_file = comps.len() == 1 && kind == KIND_FILE;
                let top = map_top(dir, &mut tops, &comps[0], single_file)?;
                let mut dest = dir.join(&top);
                for c in &comps[1..] {
                    dest.push(c);
                }
                if first.is_none() {
                    first = Some(dir.join(&top));
                }
                match kind {
                    KIND_DIR => fs::create_dir_all(&dest).map_err(err)?,
                    KIND_FILE => {
                        if size > limit || received.saturating_add(size) > total {
                            return Err("file larger than offered".into());
                        }
                        received += write_file(sess, &dest, size, single_file, received, progress)?;
                        if mark {
                            mark_from_internet(&dest);
                        }
                    }
                    _ => return Err("unknown entry kind".into()),
                }
            }
            M_DONE => {
                sess.send(&[M_DONE_OK])?;
                progress(received);
                return Ok(first);
            }
            M_CANCEL => return Err("Cancelled by sender".into()),
            _ => return Err("protocol error".into()),
        }
    }
}

fn write_file(
    sess: &mut Session,
    dest: &Path,
    size: u64,
    reserved: bool,
    base: u64,
    progress: &mut dyn FnMut(u64),
) -> R<u64> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(err)?;
    }
    let mut part = dest.as_os_str().to_owned();
    part.push(PART);
    let part = PathBuf::from(part);
    // A single top-level file was reserved as an empty placeholder by map_top; remove it on failure too.
    let mut cleanup = Cleanup(if reserved { vec![part.clone(), dest.to_path_buf()] } else { vec![part.clone()] });

    let _ = fs::remove_file(&part);
    let f = OpenOptions::new().write(true).create_new(true).open(&part).map_err(err)?;
    let _ = f.set_len(size); // preallocate: less fragmentation, early "disk full"
    let mut w = BufWriter::with_capacity(1 << 20, f);
    let mut got = 0u64;
    while got < size {
        let msg = sess.recv()?;
        match msg[0] {
            M_DATA => {
                let data = &msg[1..];
                if got + data.len() as u64 > size {
                    return Err("sender sent more data than announced".into());
                }
                w.write_all(data).map_err(err)?;
                got += data.len() as u64;
                progress(base + got);
            }
            M_CANCEL => return Err("Cancelled by sender".into()),
            _ => return Err("protocol error".into()),
        }
    }
    let f: File = w.into_inner().map_err(|e| e.to_string())?;
    drop(f);
    fs::rename(&part, dest).map_err(err)?;
    cleanup.0.clear();
    Ok(got)
}

/// Give a file the "downloaded from the internet" mark (zone 3) that browsers and mail programs
/// add. Windows then asks before running it, and Office opens it in Protected View. Drives
/// without alternate data streams (FAT, exFAT) can't hold the mark; the file is kept anyway.
pub fn mark_from_internet(p: &Path) {
    let mut ads = p.as_os_str().to_owned();
    ads.push(":Zone.Identifier");
    let _ = fs::write(PathBuf::from(ads), "[ZoneTransfer]\r\nZoneId=3\r\n");
}

/// Pick a free name for a top-level item ("photo (1).jpg", "Folder (2)") and reserve it
/// atomically, so concurrent transfers never overwrite each other or existing files.
fn map_top(dir: &Path, tops: &mut HashMap<String, String>, name: &str, file: bool) -> R<String> {
    if let Some(m) = tops.get(name) {
        return Ok(m.clone());
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if file && i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    for n in 0..10_000 {
        let cand = if n == 0 { name.to_string() } else { format!("{stem} ({n}){ext}") };
        let p = dir.join(&cand);
        let res = if file { OpenOptions::new().write(true).create_new(true).open(&p).map(|_| ()) } else { fs::create_dir(&p) };
        match res {
            Ok(()) => {
                tops.insert(name.to_string(), cand.clone());
                return Ok(cand);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("no free file name".into())
}

/// Turn a sender-supplied relative path into safe Windows path components.
/// Never allows absolute paths, drive letters, "..", alternate data streams or device names.
pub fn sanitize(rel: &str) -> R<Vec<String>> {
    if rel.is_empty() || rel.len() > 4096 {
        return Err("bad path".into());
    }
    let parts: Vec<&str> = rel.split('/').collect();
    if parts.len() > 64 {
        return Err("path too deep".into());
    }
    let mut out = Vec::with_capacity(parts.len());
    for c in parts {
        if c.is_empty() || c == "." || c == ".." {
            return Err("bad path".into());
        }
        let mut s: String =
            c.chars().map(|ch| if (ch as u32) < 32 || "<>:\"/\\|?*".contains(ch) { '_' } else { ch }).collect();
        while s.ends_with('.') || s.ends_with(' ') {
            s.pop();
        }
        if s.is_empty() {
            s = "_".into();
        }
        let base = s.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
        let reserved = matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
            || ((base.starts_with("COM") || base.starts_with("LPT"))
                && base.chars().count() == 4
                && base.chars().nth(3).is_some_and(|d| d.is_ascii_digit() || "¹²³".contains(d)));
        if reserved {
            s.insert(0, '_');
        }
        if s.chars().count() > 200 {
            s = s.chars().take(200).collect();
        }
        out.push(s);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_blocks_escapes() {
        assert!(sanitize("../x").is_err());
        assert!(sanitize("a/../../x").is_err());
        assert!(sanitize("").is_err());
        assert!(sanitize("a//b").is_err());
        assert_eq!(sanitize("C:\\Windows\\x").unwrap(), vec!["C__Windows_x"]);
        assert_eq!(sanitize("file.txt:stream").unwrap(), vec!["file.txt_stream"]);
        assert_eq!(sanitize("con.txt").unwrap(), vec!["_con.txt"]);
        assert_eq!(sanitize("COM1").unwrap(), vec!["_COM1"]);
        assert_eq!(sanitize("COMPUTER.txt").unwrap(), vec!["COMPUTER.txt"]);
        assert_eq!(sanitize("trail. ").unwrap(), vec!["trail"]);
        assert_eq!(sanitize("Photos/2024/a.jpg").unwrap(), vec!["Photos", "2024", "a.jpg"]);
    }

    #[test]
    fn files_from_other_people_get_the_download_mark() {
        let dir = std::env::temp_dir().join(format!("edgedrop-test-{}", crate::util::hex(&crate::util::random::<6>())));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("setup.exe");
        fs::write(&p, b"MZ").unwrap();
        mark_from_internet(&p);
        let mut ads = p.as_os_str().to_owned();
        ads.push(":Zone.Identifier");
        assert!(fs::read_to_string(PathBuf::from(ads)).unwrap().contains("ZoneId=3"));
        assert_eq!(fs::read(&p).unwrap(), b"MZ", "the file itself is unchanged");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn device_folder_names_are_safe() {
        assert_eq!(device_folder("Laptop"), "Laptop");
        assert_eq!(device_folder("My PC: work/home"), "My PC_ work_home");
        assert_eq!(device_folder("con"), "_con");
        assert_eq!(device_folder(""), "Other device");
    }

    #[test]
    fn top_level_names_never_collide() {
        let dir = std::env::temp_dir().join(format!("edgedrop-test-{}", crate::util::hex(&crate::util::random::<6>())));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.jpg"), b"existing").unwrap();
        let mut tops = HashMap::new();
        assert_eq!(map_top(&dir, &mut tops, "a.jpg", true).unwrap(), "a (1).jpg");
        let mut tops2 = HashMap::new();
        assert_eq!(map_top(&dir, &mut tops2, "a.jpg", true).unwrap(), "a (2).jpg");
        assert_eq!(map_top(&dir, &mut tops, "Folder", false).unwrap(), "Folder");
        assert_eq!(map_top(&dir, &mut tops, "Folder", false).unwrap(), "Folder", "same transfer reuses its mapping");
        assert_eq!(map_top(&dir, &mut tops2, "Folder", false).unwrap(), "Folder (1)");
        assert_eq!(fs::read(dir.join("a.jpg")).unwrap(), b"existing");
        fs::remove_dir_all(&dir).unwrap();
    }
}
