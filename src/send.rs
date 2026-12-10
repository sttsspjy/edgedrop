//! Sending side: a drop on a tile becomes one transfer, straight away.

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::proto::{
    CHUNK, KIND_DIR, KIND_FILE, M_ACCEPT, M_CANCEL, M_DATA, M_DONE, M_DONE_OK, M_FILE, M_OFFER, M_REJECT, M_TEXT, MAX_TEXT, Rd, Session,
    W,
};
use crate::state::{self, Action, Flash, Outgoing, Payload, Speed, XState, st};
use crate::util::{GB, Key, R};
use crate::{log, net, update, win};

pub struct Entry {
    pub src: PathBuf,
    pub rel: String,
    pub kind: u8,
    pub size: u64,
}

const MAX_ENTRIES: usize = 200_000;

/// Expand dropped paths into a flat list (folders are walked; links are skipped).
pub fn collect(paths: &[PathBuf]) -> R<Vec<Entry>> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<Entry>) -> R<()> {
        let rd = std::fs::read_dir(dir).map_err(|e| format!("Can't read {}: {e}", dir.display()))?;
        for ent in rd.flatten() {
            if out.len() > MAX_ENTRIES {
                return Err("Too many files (limit 200,000)".into());
            }
            let Ok(ft) = ent.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            let name = ent.file_name().to_string_lossy().into_owned();
            let r = format!("{rel}/{name}");
            if ft.is_dir() {
                out.push(Entry { src: ent.path(), rel: r.clone(), kind: KIND_DIR, size: 0 });
                walk(&ent.path(), &r, out)?;
            } else if ft.is_file() {
                let size = ent.metadata().map(|m| m.len()).unwrap_or(0);
                out.push(Entry { src: ent.path(), rel: r, kind: KIND_FILE, size });
            }
        }
        Ok(())
    }

    let mut out = Vec::new();
    for p in paths {
        let meta = std::fs::metadata(p).map_err(|e| format!("Can't read {}: {e}", p.display()))?;
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| p.to_string_lossy().chars().filter(|c| c.is_alphanumeric()).collect::<String>() + "-drive");
        if meta.is_dir() {
            out.push(Entry { src: p.clone(), rel: name.clone(), kind: KIND_DIR, size: 0 });
            walk(p, &name, &mut out)?;
        } else {
            out.push(Entry { src: p.clone(), rel: name, kind: KIND_FILE, size: meta.len() });
        }
    }
    if out.is_empty() {
        return Err("Nothing to send".into());
    }
    Ok(out)
}

/// Offer, stream every entry, wait for the receiver to confirm. Returns bytes sent.
pub fn transfer(sess: &mut Session, entries: &[Entry], cancel: &AtomicBool, progress: &mut dyn FnMut(u64)) -> R<u64> {
    let total: u64 = entries.iter().map(|e| e.size).sum();
    let largest = entries.iter().map(|e| e.size).max().unwrap_or(0);
    sess.send(&W::new(M_OFFER).u32(entries.len() as u32).u64(total).u64(largest).0)?;
    let resp = sess.recv()?.to_vec();
    match resp[0] {
        M_ACCEPT => {}
        M_REJECT => return Err(format!("Refused: {}", Rd::new(&resp[1..]).str().unwrap_or_default())),
        _ => return Err("protocol error".into()),
    }

    let mut buf = vec![0u8; 1 + CHUNK];
    buf[0] = M_DATA;
    let mut sent = 0u64;
    for e in entries {
        if cancel.load(Ordering::Relaxed) {
            let _ = sess.send(&[M_CANCEL]);
            return Err("Cancelled".into());
        }
        // Open before announcing, so an unreadable file fails cleanly.
        let mut f = if e.kind == KIND_FILE {
            Some(File::open(&e.src).map_err(|err| format!("Can't open {}: {err}", e.src.display()))?)
        } else {
            None
        };
        sess.send(&W::new(M_FILE).u8(e.kind).str(&e.rel).u64(e.size).0)?;
        if let Some(f) = f.as_mut() {
            let mut left = e.size;
            while left > 0 {
                if cancel.load(Ordering::Relaxed) {
                    let _ = sess.send(&[M_CANCEL]);
                    return Err("Cancelled".into());
                }
                let want = (CHUNK as u64).min(left) as usize;
                let n = f.read(&mut buf[1..1 + want]).map_err(|err| format!("Read error: {err}"))?;
                if n == 0 {
                    let _ = sess.send(&[M_CANCEL]);
                    return Err(format!("{} shrank while sending", e.rel));
                }
                sess.send(&buf[..1 + n])?;
                left -= n as u64;
                sent += n as u64;
                progress(sent);
            }
        }
    }
    sess.send(&[M_DONE])?;
    // The receiver may still be flushing a large file to disk.
    let _ = sess.stream.set_read_timeout(Some(Duration::from_secs(300)));
    let resp = sess.recv()?;
    if resp[0] != M_DONE_OK {
        return Err("Receiver did not confirm".into());
    }
    Ok(sent)
}

fn peer_lock(pk: &Key) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<Key, Arc<Mutex<()>>>>> = OnceLock::new();
    LOCKS.get_or_init(Default::default).lock().unwrap_or_else(|p| p.into_inner()).entry(*pk).or_default().clone()
}

/// Called by the UI when files (or text) are dropped on a device's tile, picked with a click,
/// sent from the clipboard or handed over by `edgedrop --send`.
pub fn start_send(pk: Key, payload: Payload) {
    let cancel = {
        let mut g = st();
        let o = g.outgoing.entry(pk).or_insert_with(Outgoing::new);
        if o.state != XState::Running {
            *o = Outgoing::new();
        }
        if o.jobs == 0 {
            o.label = payload.label();
        }
        o.jobs += 1;
        o.cancel.clone()
    };
    state::notify();
    net::spawn("send", move || {
        win::thread_full_speed();
        let res = run(&pk, &payload, &cancel);
        finish(&pk, &payload, res);
    });
}

/// Retry everything that failed for this device. Returns false if there was nothing to retry.
pub fn retry(pk: Key) -> bool {
    let todo = {
        let mut g = st();
        match g.outgoing.get_mut(&pk) {
            Some(o) if o.state != XState::Running && !o.retry.is_empty() => std::mem::take(&mut o.retry),
            _ => return false,
        }
    };
    for p in todo {
        start_send(pk, p);
    }
    true
}

fn run(pk: &Key, payload: &Payload, cancel: &AtomicBool) -> R<u64> {
    match payload {
        Payload::Files(paths) => run_files(pk, paths, cancel),
        Payload::Text(t) if t.len() > MAX_TEXT => {
            // Too long for one clipboard message: send it as a text file instead.
            let dir = std::env::temp_dir().join("EdgeDrop");
            let _ = std::fs::create_dir_all(&dir);
            let p = dir.join(format!("Clipboard text {}.txt", crate::util::now_ms() / 1000));
            std::fs::write(&p, t).map_err(|e| format!("Can't save the text: {e}"))?;
            run_files(pk, &[p], cancel)
        }
        Payload::Text(t) => run_text(pk, t, cancel),
    }
}

fn run_text(pk: &Key, text: &str, cancel: &AtomicBool) -> R<u64> {
    let total = text.len() as u64;
    if let Some(o) = st().outgoing.get_mut(pk) {
        o.total += total;
    }
    let lock = peer_lock(pk);
    let _turn = lock.lock().unwrap_or_else(|p| p.into_inner());
    if cancel.load(Ordering::Relaxed) {
        return Err("Cancelled".into());
    }
    let mut sess = net::connect_peer(pk)?;
    // connect_peer just recorded the version the device runs; 0.1.x has no clipboard support.
    let (version, name) = {
        let g = st();
        let p = g.cfg.peer(pk);
        (p.and_then(|p| p.version.clone()), p.map(|p| p.label().to_string()).unwrap_or_default())
    };
    if !version.as_deref().is_some_and(|v| !update::is_newer("0.2.0", v)) {
        return Err(format!("Update EdgeDrop on {name} to send text"));
    }
    let mut msg = Vec::with_capacity(1 + text.len());
    msg.push(M_TEXT);
    msg.extend_from_slice(text.as_bytes());
    sess.send(&msg)?;
    if sess.recv()?[0] != M_DONE_OK {
        return Err("Receiver did not confirm".into());
    }
    if let Some(o) = st().outgoing.get_mut(pk) {
        o.done += total;
    }
    Ok(total)
}

fn run_files(pk: &Key, paths: &[PathBuf], cancel: &AtomicBool) -> R<u64> {
    let entries = collect(paths)?;
    let limit = st().cfg.max_file_gb * GB;
    if let Some(big) = entries.iter().find(|e| e.size > limit) {
        return Err(format!("{} is over {} GB", big.rel.rsplit('/').next().unwrap_or(&big.rel), limit / GB));
    }
    let total: u64 = entries.iter().map(|e| e.size).sum();
    if let Some(o) = st().outgoing.get_mut(pk) {
        o.total += total;
    }
    state::notify();

    // One transfer at a time per device; later drops wait their turn.
    let lock = peer_lock(pk);
    let _turn = lock.lock().unwrap_or_else(|p| p.into_inner());
    if cancel.load(Ordering::Relaxed) {
        return Err("Cancelled".into());
    }
    let mut sess = net::connect_peer(pk)?;
    if let Some(o) = st().outgoing.get_mut(pk) {
        o.label = Payload::Files(paths.to_vec()).label();
        o.speed = Speed::new(o.done);
    }
    let mut last = Instant::now();
    let mut reported = 0u64;
    let mut add = |sent: u64, force: bool| {
        if force || last.elapsed() >= Duration::from_millis(120) {
            last = Instant::now();
            if let Some(o) = st().outgoing.get_mut(pk) {
                o.done += sent - reported;
                let d = o.done;
                o.speed.sample(d);
            }
            reported = sent;
            state::notify();
        }
    };
    let sent = transfer(&mut sess, &entries, cancel, &mut |n| add(n, false))?;
    add(sent, true);
    Ok(sent)
}

fn finish(pk: &Key, payload: &Payload, res: R<u64>) {
    let mut g = st();
    let name = g.cfg.peer(pk).map(|p| p.label().to_string()).unwrap_or_default();
    let mut flash = None;
    if let Some(o) = g.outgoing.get_mut(pk) {
        o.jobs = o.jobs.saturating_sub(1);
        match &res {
            Ok(n) => log!("sent {n} bytes to {name}"),
            Err(e) => log!("send to {name} failed: {e}"),
        }
        if let Err(e) = &res {
            o.retry.push(payload.clone());
            // Keep the first error: later ones are usually just "Cancelled" for queued sends.
            if !matches!(o.state, XState::Failed(_)) {
                o.state = XState::Failed(e.clone());
            }
            o.ended = Some(Instant::now());
            o.cancel.store(true, Ordering::Relaxed); // abandon anything queued behind it
            flash = Some(Flash::Bad);
        } else if o.jobs == 0 && o.state == XState::Running {
            o.state = XState::Done;
            o.done = o.total;
            o.ended = Some(Instant::now());
            flash = Some(Flash::Good);
        }
    }
    match flash {
        Some(Flash::Good) => g.flash(Flash::Good, 1500),
        Some(Flash::Bad) => {
            if matches!(res, Err(ref e) if e.starts_with("Offline")) {
                g.set_presence(pk, state::Presence::Offline);
            }
            if let Err(e) = &res && e != "Cancelled" {
                g.toast(format!("Couldn't send to {name}"), format!("{e}\nClick its tile to try again."), Action::OpenPanel);
            }
            g.flash(Flash::Bad, 2500)
        }
        None => {}
    }
    drop(g);
    state::notify();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{hello_bytes, initiate, respond};
    use crate::util::{generate_secret, hex, public_from_secret, random};
    use std::net::{TcpListener, TcpStream};

    #[test]
    fn end_to_end_folder_transfer() {
        let root = std::env::temp_dir().join(format!("edgedrop-e2e-{}", hex(&random::<6>())));
        let src = root.join("src");
        let dst = root.join("dst");
        std::fs::create_dir_all(src.join("Album/sub")).unwrap();
        std::fs::create_dir_all(src.join("Album/empty")).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        let big: Vec<u8> = (0..(CHUNK * 3 + 1234)).map(|i| (i * 7 % 251) as u8).collect();
        std::fs::write(src.join("Album/sub/big.bin"), &big).unwrap();
        std::fs::write(src.join("Album/a.txt"), b"hello").unwrap();
        std::fs::write(src.join("note.txt"), b"top-level").unwrap();
        std::fs::write(dst.join("note.txt"), b"already here").unwrap();

        let (ska, skb) = (generate_secret(), generate_secret());
        let (pka, pkb) = (public_from_secret(&ska), public_from_secret(&skb));
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let dst2 = dst.clone();
        let rx = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut mode = [0u8];
            s.read_exact(&mut mode).unwrap();
            let (mut sess, _, _) = respond(s, &skb, &hello_bytes(2, "B"), |k| *k == pka).unwrap();
            let offer = sess.recv().unwrap().to_vec();
            let mut r = Rd::new(&offer[1..]);
            let (count, total, _largest) = (r.u32().unwrap(), r.u64().unwrap(), r.u64().unwrap());
            sess.send(&[M_ACCEPT]).unwrap();
            crate::recv::receive_files(&mut sess, &dst2, count, total, 20 * GB, false, &mut |_| {}).unwrap()
        });

        let entries = collect(&[src.join("Album"), src.join("note.txt")]).unwrap();
        let s = TcpStream::connect(addr).unwrap();
        let (mut sess, _) = initiate(s, &ska, &pkb, &hello_bytes(1, "A")).unwrap();
        let mut seen = 0;
        let sent = transfer(&mut sess, &entries, &AtomicBool::new(false), &mut |n| seen = n).unwrap();
        assert_eq!(sent as usize, big.len() + 5 + 9);
        assert_eq!(seen, sent);
        let first = rx.join().unwrap().unwrap();
        assert_eq!(first, dst.join("Album"));

        assert_eq!(std::fs::read(dst.join("Album/sub/big.bin")).unwrap(), big);
        assert_eq!(std::fs::read(dst.join("Album/a.txt")).unwrap(), b"hello");
        assert!(dst.join("Album/empty").is_dir());
        assert_eq!(std::fs::read(dst.join("note.txt")).unwrap(), b"already here");
        assert_eq!(std::fs::read(dst.join("note (1).txt")).unwrap(), b"top-level");
        let leftovers: Vec<_> = walk_all(&dst).into_iter().filter(|p| p.to_string_lossy().ends_with(".edgedrop-part")).collect();
        assert!(leftovers.is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn oversize_offer_is_refused_by_receiver_limit() {
        let (ska, skb) = (generate_secret(), generate_secret());
        let (pka, pkb) = (public_from_secret(&ska), public_from_secret(&skb));
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let rx = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut mode = [0u8];
            s.read_exact(&mut mode).unwrap();
            let (mut sess, _, _) = respond(s, &skb, &hello_bytes(2, "B"), |k| *k == pka).unwrap();
            let offer = sess.recv().unwrap().to_vec();
            let largest = u64::from_be_bytes(offer[13..21].try_into().unwrap());
            assert!(largest > 20 * GB);
            sess.send(&W::new(M_REJECT).str("larger than 20 GB").0).unwrap();
        });
        let s = TcpStream::connect(addr).unwrap();
        let (mut sess, _) = initiate(s, &ska, &pkb, &hello_bytes(1, "A")).unwrap();
        let fake = vec![Entry { src: PathBuf::from("nope"), rel: "huge.iso".into(), kind: KIND_FILE, size: 21 * GB }];
        let e = transfer(&mut sess, &fake, &AtomicBool::new(false), &mut |_| {}).unwrap_err();
        assert_eq!(e, "Refused: larger than 20 GB");
        rx.join().unwrap();
    }

    fn walk_all(p: &Path) -> Vec<PathBuf> {
        let mut v = vec![];
        for e in std::fs::read_dir(p).unwrap().flatten() {
            v.push(e.path());
            if e.path().is_dir() {
                v.extend(walk_all(&e.path()));
            }
        }
        v
    }
}
