//! The edge strip: a thin gray bar that turns into a 2x2 grid of device tiles when the
//! mouse (or a dragged file) touches it.
//!
//! Idle cost: one window, no timers. Timers run only while the panel is open, during a
//! flash, or while pairing.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, POINTL, RECT, S_OK, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl, OleInitialize, RegisterDragDrop,
    ReleaseStgMedium, RevokeDragDrop,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::{ABM_NEW, ABM_REMOVE, ABN_FULLSCREENAPP, APPBARDATA, DragQueryFileW, HDROP, SHAppBarMessage};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Ref, implement, w};

use crate::config::Edge;
use crate::state::{self, Flash, Presence, Shared, WM_APP_REFRESH, XState, st};
use crate::util::{Key, R, err, fmt_pct, now_ms};
use crate::{dialogs, log, net, pair, send, win};

const WM_APP_APPBAR: u32 = WM_APP + 2;
const T_COLLAPSE: usize = 1;
const T_FLASH: usize = 2;
const T_PAIR: usize = 3;
const T_TRIM: usize = 4;

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    Tile(usize),
    Footer,
}

#[derive(Clone, PartialEq)]
enum Tile {
    Peer(Key, String),
    Pair,
    Empty,
}

struct Ui {
    hwnd: HWND,
    expanded: bool,
    dragging: bool,
    drag_has_files: bool,
    hover: Option<Hit>,
    last_inside: Instant,
    hold_until: Instant,
    modal: bool,
    fs_hidden: bool,
    dpi: u32,
    f_name: HFONT,
    f_small: HFONT,
    f_big: HFONT,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

/// Borrow the UI state briefly. Never call Win32 functions that can dispatch messages inside.
fn ui<T>(f: impl FnOnce(&mut Ui) -> T) -> T {
    UI.with(|u| f(u.borrow_mut().as_mut().expect("ui not initialised")))
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

// ---------- geometry ----------

struct Geo {
    strip: RECT,
    panel: RECT,
    tile: i32,
    gap: i32,
    pad: i32,
    foot: i32,
    radius: i32,
}

fn geo(dpi: u32) -> Geo {
    let (edge, pos) = {
        let g = st();
        (g.cfg.edge, g.cfg.strip_pos.clamp(0.05, 0.95))
    };
    let s = dpi as f32 / 96.0;
    let px = |v: f32| (v * s).round() as i32;
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetMonitorInfoW(MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY), &mut mi);
    }
    let m = mi.rcMonitor;
    let cy = m.top + ((m.bottom - m.top) as f32 * pos) as i32;

    let (sw, sh) = (px(5.0).max(4), px(150.0));
    let sx = if edge == Edge::Right { m.right - sw } else { m.left };
    let sy = (cy - sh / 2).clamp(m.top, m.bottom - sh);

    let (tile, gap, pad, foot) = (px(118.0), px(8.0), px(10.0), px(30.0));
    let pw = pad * 2 + tile * 2 + gap;
    let ph = pad * 2 + tile * 2 + gap + foot;
    let px_ = if edge == Edge::Right { m.right - pw } else { m.left };
    let py = (cy - ph / 2).clamp(m.top, m.bottom - ph);
    Geo {
        strip: RECT { left: sx, top: sy, right: sx + sw, bottom: sy + sh },
        panel: RECT { left: px_, top: py, right: px_ + pw, bottom: py + ph },
        tile,
        gap,
        pad,
        foot,
        radius: px(14.0),
    }
}

fn tile_rect(g: &Geo, i: usize) -> RECT {
    let (col, row) = ((i % 2) as i32, (i / 2) as i32);
    let x = g.pad + col * (g.tile + g.gap);
    let y = g.pad + row * (g.tile + g.gap);
    RECT { left: x, top: y, right: x + g.tile, bottom: y + g.tile }
}

fn footer_rect(g: &Geo) -> RECT {
    let top = g.pad + g.tile * 2 + g.gap;
    RECT { left: g.pad, top, right: g.pad + g.tile * 2 + g.gap, bottom: top + g.foot }
}

fn hit_test(g: &Geo, x: i32, y: i32) -> Option<Hit> {
    let inside = |r: RECT| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
    (0..4).find(|&i| inside(tile_rect(g, i))).map(Hit::Tile).or_else(|| inside(footer_rect(g)).then_some(Hit::Footer))
}

fn tiles(g: &Shared) -> [Tile; 4] {
    let peers = g.tile_peers();
    let mut out = [Tile::Empty, Tile::Empty, Tile::Empty, Tile::Empty];
    for (i, (k, name)) in peers.iter().enumerate() {
        out[i] = Tile::Peer(*k, name.clone());
    }
    if peers.len() < 4 {
        out[peers.len()] = Tile::Pair;
    }
    out
}

// ---------- show / hide ----------

fn place() {
    let (hwnd, expanded, dpi, hidden) = ui(|u| (u.hwnd, u.expanded, u.dpi, u.fs_hidden));
    let g = geo(dpi);
    let r = if expanded { g.panel } else { g.strip };
    unsafe {
        if expanded {
            let rgn = CreateRoundRectRgn(0, 0, r.right - r.left + 1, r.bottom - r.top + 1, g.radius, g.radius);
            SetWindowRgn(hwnd, Some(rgn), false);
        } else {
            SetWindowRgn(hwnd, None, false);
        }
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), if expanded { 255 } else { 200 }, LWA_ALPHA);
        let show = if hidden { SWP_HIDEWINDOW } else { SWP_SHOWWINDOW };
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE | show);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn expand() {
    let (already, hwnd) = ui(|u| (u.expanded, u.hwnd));
    if already {
        return;
    }
    ui(|u| {
        u.expanded = true;
        u.last_inside = Instant::now();
    });
    place();
    unsafe {
        SetTimer(Some(hwnd), T_COLLAPSE, 100, None);
        let _ = KillTimer(Some(hwnd), T_TRIM);
    }
    net::refresh_presence(Duration::from_secs(15));
}

fn collapse() {
    let hwnd = ui(|u| {
        u.expanded = false;
        u.hover = None;
        u.hwnd
    });
    place();
    unsafe {
        let _ = KillTimer(Some(hwnd), T_COLLAPSE);
        SetTimer(Some(hwnd), T_TRIM, 4000, None);
    }
}

fn invalidate() {
    let hwnd = ui(|u| u.hwnd);
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn client_point(screen: POINT) -> POINT {
    let hwnd = ui(|u| u.hwnd);
    let mut wr = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut wr);
    }
    POINT { x: screen.x - wr.left, y: screen.y - wr.top }
}

// ---------- painting ----------

fn fill(dc: HDC, r: &RECT, c: COLORREF) {
    unsafe {
        let b = CreateSolidBrush(c);
        FillRect(dc, r, b);
        let _ = DeleteObject(HGDIOBJ(b.0));
    }
}

fn round(dc: HDC, r: &RECT, c: COLORREF, radius: i32) {
    unsafe {
        let b = CreateSolidBrush(c);
        let ob = SelectObject(dc, HGDIOBJ(b.0));
        let op = SelectObject(dc, GetStockObject(NULL_PEN));
        let _ = RoundRect(dc, r.left, r.top, r.right + 1, r.bottom + 1, radius, radius);
        SelectObject(dc, op);
        SelectObject(dc, ob);
        let _ = DeleteObject(HGDIOBJ(b.0));
    }
}

fn text(dc: HDC, r: RECT, s: &str, font: HFONT, c: COLORREF, fmt: DRAW_TEXT_FORMAT) {
    let mut w: Vec<u16> = s.encode_utf16().collect();
    let mut r = r;
    unsafe {
        SelectObject(dc, HGDIOBJ(font.0));
        SetTextColor(dc, c);
        DrawTextW(dc, &mut w, &mut r, fmt | DT_NOPREFIX);
    }
}

const C_BG: (u8, u8, u8) = (0x1c, 0x1c, 0x1f);
fn c(t: (u8, u8, u8)) -> COLORREF {
    rgb(t.0, t.1, t.2)
}
const BLUE: (u8, u8, u8) = (0x3b, 0x82, 0xf6);
const GREEN: (u8, u8, u8) = (0x22, 0xc5, 0x5e);
const RED: (u8, u8, u8) = (0xef, 0x44, 0x44);
const PURPLE: (u8, u8, u8) = (0x8b, 0x5c, 0xf6);
const MUTED: (u8, u8, u8) = (0x9a, 0x9a, 0xa3);

fn short_error(e: &str) -> String {
    let e = e.split(" (").next().unwrap_or(e);
    crate::util::truncate_utf8(e, 60).to_string()
}

/// Status line, its color and an optional progress fraction for a device tile.
fn peer_status(g: &Shared, k: &Key) -> (String, (u8, u8, u8), Option<f32>) {
    if let Some(o) = g.outgoing.get(k) {
        match &o.state {
            XState::Running => {
                let label = if o.total == 0 { "Connecting\u{2026}".to_string() } else { format!("Sending {}%", fmt_pct(o.done, o.total)) };
                let frac = if o.total == 0 { 0.0 } else { o.done as f32 / o.total as f32 };
                return (label, (0x93, 0xc5, 0xfd), Some(frac));
            }
            XState::Done if o.ended.is_some_and(|t| t.elapsed() < Duration::from_secs(6)) => {
                return ("Sent \u{2713}".into(), GREEN, None);
            }
            XState::Failed(e) if o.ended.is_some_and(|t| t.elapsed() < Duration::from_secs(60)) => {
                return (short_error(e), (0xfc, 0xa5, 0xa5), None);
            }
            _ => {}
        }
    }
    if let Some(i) = g.incoming.values().find(|i| i.from == *k) {
        let frac = if i.total == 0 { 0.0 } else { i.done as f32 / i.total as f32 };
        return (format!("Receiving {}%", fmt_pct(i.done, i.total)), (0x86, 0xef, 0xac), Some(frac));
    }
    match g.presence(k) {
        Presence::Online => ("Ready".into(), (0x86, 0xef, 0xac), None),
        Presence::Offline => ("Offline".into(), MUTED, None),
        Presence::Checking | Presence::Unknown => ("Checking\u{2026}".into(), MUTED, None),
    }
}

fn paint(hwnd: HWND) {
    let (expanded, hover, dragging, has_files, dpi, f_name, f_small, f_big) =
        ui(|u| (u.expanded, u.hover, u.dragging, u.drag_has_files, u.dpi, u.f_name, u.f_small, u.f_big));
    let gm = geo(dpi);
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let (w, h) = (rc.right.max(1), rc.bottom.max(1));
        let mem = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        let old = SelectObject(mem, HGDIOBJ(bmp.0));
        SetBkMode(mem, TRANSPARENT);

        let g = st();
        let flash = g.flash.filter(|f| f.1 > Instant::now()).map(|f| f.0);
        if !expanded {
            // ---- collapsed strip ----
            let base = match flash {
                Some(Flash::Good) => GREEN,
                Some(Flash::Bad) => RED,
                None if g.pairing_active() => PURPLE,
                None => (0x8c, 0x8c, 0x92),
            };
            fill(mem, &rc, c(base));
            if flash.is_none() {
                if let Some(p) = g.overall_progress() {
                    let fh = ((h as f32) * p.clamp(0.03, 1.0)) as i32;
                    fill(mem, &RECT { left: 0, top: h - fh, right: w, bottom: h }, c(BLUE));
                }
            }
        } else {
            // ---- panel ----
            fill(mem, &rc, c(C_BG));
            let s = dpi as f32 / 96.0;
            let px = |v: f32| (v * s).round() as i32;
            for (i, t) in tiles(&g).iter().enumerate() {
                let r = tile_rect(&gm, i);
                let hovered = hover == Some(Hit::Tile(i));
                match t {
                    Tile::Peer(k, name) => {
                        let target = hovered && dragging && has_files;
                        let offline = g.presence(k) == Presence::Offline;
                        let bg = if target {
                            BLUE
                        } else if hovered {
                            (0x36, 0x36, 0x3c)
                        } else if offline {
                            (0x25, 0x25, 0x29)
                        } else {
                            (0x2d, 0x2d, 0x33)
                        };
                        round(mem, &r, c(bg), px(10.0));
                        let (status, scol, prog) = if target {
                            ("Drop to send".to_string(), (0xff, 0xff, 0xff), None)
                        } else {
                            peer_status(&g, k)
                        };
                        let name_col = if offline && !target { (0x8a, 0x8a, 0x90) } else { (0xf4, 0xf4, 0xf6) };
                        let inner = |t: f32, b: f32| RECT {
                            left: r.left + px(8.0),
                            right: r.right - px(8.0),
                            top: r.top + (gm.tile as f32 * t) as i32,
                            bottom: r.top + (gm.tile as f32 * b) as i32,
                        };
                        let mid = DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS;
                        text(mem, inner(0.22, 0.52), name, f_name, c(name_col), mid);
                        text(mem, inner(0.54, 0.74), &status, f_small, c(if target { (0xff, 0xff, 0xff) } else { scol }), mid);
                        if let Some(p) = prog {
                            let bar = RECT { left: r.left + px(12.0), right: r.right - px(12.0), top: r.bottom - px(14.0), bottom: r.bottom - px(10.0) };
                            round(mem, &bar, rgb(0x44, 0x44, 0x4c), px(4.0));
                            let fw = ((bar.right - bar.left) as f32 * p.clamp(0.0, 1.0)) as i32;
                            if fw > 0 {
                                round(mem, &RECT { right: bar.left + fw.max(px(4.0)), ..bar }, c(BLUE), px(4.0));
                            }
                        }
                    }
                    Tile::Pair => {
                        let pairing = g.pairing_active();
                        let bg = if hovered { (0x2c, 0x2c, 0x32) } else { (0x22, 0x22, 0x26) };
                        round(mem, &r, c(bg), px(10.0));
                        let inner = |t: f32, b: f32| RECT {
                            left: r.left + px(8.0),
                            right: r.right - px(8.0),
                            top: r.top + (gm.tile as f32 * t) as i32,
                            bottom: r.top + (gm.tile as f32 * b) as i32,
                        };
                        let mid = DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS;
                        if pairing {
                            let left = g.pairing_until.map(|t| t.saturating_duration_since(Instant::now()).as_secs()).unwrap_or(0);
                            text(mem, inner(0.18, 0.44), &format!("Pairing\u{2026} {left}s"), f_name, c(PURPLE), mid);
                            text(mem, inner(0.46, 0.86), "Start pairing on your other device too\nClick to cancel", f_small, c(MUTED), DT_CENTER | DT_WORDBREAK);
                        } else {
                            text(mem, inner(0.12, 0.52), "+", f_big, c(MUTED), mid);
                            text(mem, inner(0.52, 0.74), "Pair a device", f_small, c(MUTED), mid);
                        }
                    }
                    Tile::Empty => round(mem, &r, rgb(0x21, 0x21, 0x24), px(10.0)),
                }
            }
            let fr = footer_rect(&gm);
            let recent = g.last_received.as_ref().filter(|l| l.2.elapsed() < Duration::from_secs(600));
            let label = match recent {
                Some((p, from, _)) => format!(
                    "\u{2193} {} from {} \u{2014} click to show",
                    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    from
                ),
                None => {
                    let dir = PathBuf::from(&g.cfg.receive_dir);
                    let short = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(g.cfg.receive_dir.clone());
                    format!("Saving to {short}  \u{00b7}  right-click for options")
                }
            };
            let fc = if hover == Some(Hit::Footer) { (0xf4, 0xf4, 0xf6) } else { MUTED };
            text(mem, RECT { left: fr.left + px(4.0), right: fr.right - px(4.0), ..fr }, &label, f_small, c(fc), DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
        }
        drop(g);

        let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem);
        let _ = EndPaint(hwnd, &ps);
    }
}

// ---------- drag & drop ----------

fn hdrop_format() -> FORMATETC {
    FORMATETC { cfFormat: CF_HDROP.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 }
}

fn dropped_paths(obj: &IDataObject) -> Vec<PathBuf> {
    let mut out = Vec::new();
    unsafe {
        let Ok(mut medium) = obj.GetData(&hdrop_format()) else { return out };
        let hdrop = HDROP(medium.u.hGlobal.0);
        let n = DragQueryFileW(hdrop, u32::MAX, None);
        for i in 0..n {
            let len = DragQueryFileW(hdrop, i, None) as usize;
            let mut buf = vec![0u16; len + 1];
            DragQueryFileW(hdrop, i, Some(&mut buf));
            out.push(PathBuf::from(String::from_utf16_lossy(&buf[..len])));
        }
        ReleaseStgMedium(&mut medium);
    }
    out
}

/// Update hover from a drag position and return the effect to show.
fn drag_at(pt: &POINTL) -> DROPEFFECT {
    let local = client_point(POINT { x: pt.x, y: pt.y });
    let (dpi, has_files, prev) = ui(|u| (u.dpi, u.drag_has_files, u.hover));
    let gm = geo(dpi);
    let hit = hit_test(&gm, local.x, local.y);
    let ts = tiles(&st());
    let on_peer = matches!(hit, Some(Hit::Tile(i)) if matches!(ts[i], Tile::Peer(..)));
    let hover = if on_peer { hit } else { None };
    ui(|u| {
        u.hover = hover;
        u.last_inside = Instant::now();
    });
    if hover != prev {
        invalidate();
    }
    if on_peer && has_files { DROPEFFECT_COPY } else { DROPEFFECT_NONE }
}

/// Start sending `paths` to the device on tile `i`. Returns true if a send was started.
///
/// The tile is copied out first so the state lock is released before `start_send`, which
/// takes the lock itself (holding it across that call deadlocked the UI thread on every drop).
fn drop_on_tile(i: usize, paths: Vec<PathBuf>) -> bool {
    let tile = tiles(&st())[i].clone();
    let Tile::Peer(k, name) = tile else { return false };
    if paths.is_empty() {
        return false;
    }
    log!("drop: {} item(s) -> {name}", paths.len());
    send::start_send(k, paths);
    true
}

#[implement(IDropTarget)]
struct StripDrop;

impl IDropTarget_Impl for StripDrop_Impl {
    fn DragEnter(&self, data: Ref<IDataObject>, _keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> windows::core::Result<()> {
        let has = data.as_ref().is_some_and(|o| unsafe { o.QueryGetData(&hdrop_format()) } == S_OK);
        ui(|u| {
            u.dragging = true;
            u.drag_has_files = has;
        });
        expand();
        let e = drag_at(pt);
        unsafe { *effect = e };
        Ok(())
    }

    fn DragOver(&self, _keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> windows::core::Result<()> {
        let e = drag_at(pt);
        unsafe { *effect = e };
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        ui(|u| {
            u.dragging = false;
            u.hover = None;
        });
        invalidate();
        Ok(())
    }

    fn Drop(&self, data: Ref<IDataObject>, _keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> windows::core::Result<()> {
        let e = drag_at(pt);
        let hit = ui(|u| {
            u.dragging = false;
            u.hover.take()
        });
        let mut result = DROPEFFECT_NONE;
        if let (Some(Hit::Tile(i)), Some(obj)) = (hit, data.as_ref()) {
            if e == DROPEFFECT_COPY && drop_on_tile(i, dropped_paths(obj)) {
                result = DROPEFFECT_COPY;
                ui(|u| u.hold_until = Instant::now() + Duration::from_millis(1500));
            }
        }
        unsafe { *effect = result };
        invalidate();
        Ok(())
    }
}

// ---------- input ----------

fn lparam_point(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xffff) as i16 as i32, ((lp.0 >> 16) & 0xffff) as i16 as i32)
}

fn on_mouse_move(lp: LPARAM) {
    if !ui(|u| u.expanded) {
        expand();
        return;
    }
    let (x, y) = lparam_point(lp);
    let (dpi, prev) = ui(|u| (u.dpi, u.hover));
    let hit = hit_test(&geo(dpi), x, y);
    ui(|u| {
        u.hover = hit;
        u.last_inside = Instant::now();
    });
    if hit != prev {
        invalidate();
    }
}

fn on_click(lp: LPARAM) {
    let (x, y) = lparam_point(lp);
    let dpi = ui(|u| u.dpi);
    match hit_test(&geo(dpi), x, y) {
        Some(Hit::Tile(i)) => {
            let t = tiles(&st())[i].clone();
            match t {
                Tile::Pair => {
                    if pair::active() {
                        pair::cancel()
                    } else {
                        pair::start()
                    }
                }
                Tile::Peer(k, _) => {
                    let mut g = st();
                    let finished = g.outgoing.get(&k).is_some_and(|o| o.state != XState::Running);
                    if finished {
                        g.outgoing.remove(&k);
                    }
                    let offline = g.presence(&k) == Presence::Offline;
                    drop(g);
                    if offline {
                        st().set_presence(&k, Presence::Checking);
                        net::refresh_presence(Duration::ZERO);
                    }
                    invalidate();
                }
                Tile::Empty => {}
            }
        }
        Some(Hit::Footer) => {
            let (recent, dir) = {
                let g = st();
                (
                    g.last_received.as_ref().filter(|l| l.2.elapsed() < Duration::from_secs(600)).map(|l| l.0.clone()),
                    PathBuf::from(&g.cfg.receive_dir),
                )
            };
            match recent {
                Some(p) if p.exists() => win::show_in_explorer(&p),
                _ => win::open_path(&dir),
            }
        }
        None => {}
    }
}

const CMD_PAIR: usize = 1;
const CMD_PAIR_CANCEL: usize = 2;
const CMD_RENAME_SELF: usize = 3;
const CMD_FOLDER: usize = 4;
const CMD_OPEN_FOLDER: usize = 5;
const CMD_DOCK_LEFT: usize = 6;
const CMD_DOCK_RIGHT: usize = 7;
const CMD_AUTOSTART: usize = 8;
const CMD_QUIT: usize = 9;
const CMD_RENAME_PEER: usize = 20;
const CMD_UNPAIR: usize = 21;
const CMD_CANCEL_SEND: usize = 22;

fn on_menu(lp: LPARAM) {
    let (x, y) = lparam_point(lp);
    let (hwnd, dpi) = ui(|u| (u.hwnd, u.dpi));
    let peer = match hit_test(&geo(dpi), x, y) {
        Some(Hit::Tile(i)) => match &tiles(&st())[i] {
            Tile::Peer(k, n) => Some((*k, n.clone())),
            _ => None,
        },
        _ => None,
    };
    let (pairing, me, edge, dir, sending) = {
        let g = st();
        let sending = peer.as_ref().is_some_and(|(k, _)| g.outgoing.get(k).is_some_and(|o| o.state == XState::Running));
        (g.pairing_active(), g.cfg.device_name.clone(), g.cfg.edge, g.cfg.receive_dir.clone(), sending)
    };
    let autostart = win::autostart_enabled();

    ui(|u| u.modal = true);
    let cmd = unsafe {
        let m = CreatePopupMenu().unwrap_or_default();
        let add = |flags: MENU_ITEM_FLAGS, id: usize, s: &str| {
            let _ = AppendMenuW(m, flags, id, &HSTRING::from(s));
        };
        if let Some((_, name)) = &peer {
            add(MF_STRING | MF_GRAYED, 0, name);
            if sending {
                add(MF_STRING, CMD_CANCEL_SEND, "Cancel sending");
            }
            add(MF_STRING, CMD_RENAME_PEER, "Rename tile\u{2026}");
            add(MF_STRING, CMD_UNPAIR, "Unpair this device\u{2026}");
            add(MF_SEPARATOR, 0, "");
        }
        if pairing {
            add(MF_STRING, CMD_PAIR_CANCEL, "Cancel pairing");
        } else {
            add(MF_STRING, CMD_PAIR, "Pair a new device\u{2026}");
        }
        add(MF_STRING, CMD_RENAME_SELF, &format!("This device: {me}  (rename\u{2026})"));
        add(MF_STRING, CMD_FOLDER, &format!("Receive folder: {dir}  (change\u{2026})"));
        add(MF_STRING, CMD_OPEN_FOLDER, "Open receive folder");
        add(MF_SEPARATOR, 0, "");
        add(MF_STRING | if edge == Edge::Left { MF_CHECKED } else { MF_UNCHECKED }, CMD_DOCK_LEFT, "Left screen edge");
        add(MF_STRING | if edge == Edge::Right { MF_CHECKED } else { MF_UNCHECKED }, CMD_DOCK_RIGHT, "Right screen edge");
        add(MF_STRING | if autostart { MF_CHECKED } else { MF_UNCHECKED }, CMD_AUTOSTART, "Start with Windows");
        add(MF_SEPARATOR, 0, "");
        add(MF_STRING, CMD_QUIT, "Quit EdgeDrop");

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let align = if edge == Edge::Right { TPM_RIGHTALIGN } else { TPM_LEFTALIGN };
        let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY | align, pt.x, pt.y, None, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(m);
        cmd.0 as usize
    };
    run_command(cmd, peer.map(|p| p.0));
    ui(|u| {
        u.modal = false;
        u.last_inside = Instant::now();
    });
}

fn ping_all() {
    let keys: Vec<Key> = st().cfg.active_peers().filter_map(|p| p.key()).collect();
    for k in keys {
        net::spawn("ping", move || {
            let _ = net::ping(&k);
            state::notify();
        });
    }
}

fn run_command(cmd: usize, peer: Option<Key>) {
    let hwnd = ui(|u| u.hwnd);
    match cmd {
        CMD_PAIR => pair::start(),
        CMD_PAIR_CANCEL => pair::cancel(),
        CMD_RENAME_SELF => {
            let cur = st().cfg.device_name.clone();
            if let Some(n) = dialogs::input_box("Rename this device", "Name your other devices show for this one:", &cur) {
                if !n.is_empty() && n != cur {
                    let mut g = st();
                    g.cfg.device_name = crate::util::truncate_utf8(&n, 48).to_string();
                    g.cfg.name_updated_at = now_ms();
                    g.save();
                    drop(g);
                    ping_all(); // spread the new name
                }
            }
        }
        CMD_FOLDER => {
            let cur = st().cfg.receive_dir.clone();
            if let Some(d) = dialogs::pick_folder(hwnd, &cur) {
                let mut g = st();
                g.cfg.receive_dir = d;
                g.save();
            }
        }
        CMD_OPEN_FOLDER => {
            let d = PathBuf::from(&st().cfg.receive_dir);
            let _ = std::fs::create_dir_all(&d);
            win::open_path(&d);
        }
        CMD_DOCK_LEFT | CMD_DOCK_RIGHT => {
            let mut g = st();
            g.cfg.edge = if cmd == CMD_DOCK_LEFT { Edge::Left } else { Edge::Right };
            g.save();
            drop(g);
            collapse();
        }
        CMD_AUTOSTART => {
            let on = !win::autostart_enabled();
            if !win::set_autostart(on) {
                win::error("EdgeDrop", "Could not change the startup setting.");
            }
        }
        CMD_QUIT => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        CMD_RENAME_PEER => {
            let Some(k) = peer else { return };
            let (cur, real) = {
                let g = st();
                let p = g.cfg.peer(&k);
                (p.map(|p| p.label().to_string()).unwrap_or_default(), p.map(|p| p.name.clone()).unwrap_or_default())
            };
            if let Some(n) = dialogs::input_box("Rename tile", &format!("Label for \u{201c}{real}\u{201d} (empty = its own name):"), &cur) {
                let mut g = st();
                if let Some(p) = g.cfg.peer_mut(&k) {
                    p.alias = (!n.is_empty()).then(|| crate::util::truncate_utf8(&n, 48).to_string());
                }
                g.save();
            }
        }
        CMD_UNPAIR => {
            let Some(k) = peer else { return };
            let name = st().cfg.peer(&k).map(|p| p.label().to_string()).unwrap_or_default();
            if win::ask(
                "EdgeDrop",
                &format!("Unpair \u{201c}{name}\u{201d}?\n\nIt will no longer be able to send to or receive from your devices.\nYour other devices forget it the next time they connect to this one."),
            ) {
                {
                    let mut g = st();
                    if let Some(p) = g.cfg.peer_mut(&k) {
                        p.removed = true;
                        p.updated_at = now_ms();
                        p.addr = None;
                        p.alias = None;
                    }
                    g.outgoing.remove(&k);
                    g.presence.remove(&k);
                    g.save();
                }
                ping_all(); // spread the removal
            }
        }
        CMD_CANCEL_SEND => {
            if let Some(k) = peer {
                if let Some(o) = st().outgoing.get(&k) {
                    o.cancel.store(true, Ordering::Relaxed);
                }
            }
        }
        _ => {}
    }
    state::notify();
}

// ---------- timers & refresh ----------

fn on_timer(id: usize) {
    let hwnd = ui(|u| u.hwnd);
    match id {
        T_COLLAPSE => {
            let (dragging, modal, hold, last) = ui(|u| (u.dragging, u.modal, u.hold_until, u.last_inside));
            if dragging || modal || Instant::now() < hold {
                return;
            }
            let mut pt = POINT::default();
            let mut wr = RECT::default();
            unsafe {
                let _ = GetCursorPos(&mut pt);
                let _ = GetWindowRect(hwnd, &mut wr);
            }
            let inside = pt.x >= wr.left && pt.x < wr.right && pt.y >= wr.top && pt.y < wr.bottom;
            if inside {
                ui(|u| u.last_inside = Instant::now());
            } else if last.elapsed() > Duration::from_millis(300) {
                collapse();
            }
        }
        T_FLASH => {
            unsafe {
                let _ = KillTimer(Some(hwnd), T_FLASH);
            }
            invalidate();
        }
        T_PAIR => {
            if !pair::active() {
                unsafe {
                    let _ = KillTimer(Some(hwnd), T_PAIR);
                }
            }
            invalidate();
        }
        T_TRIM => {
            unsafe {
                let _ = KillTimer(Some(hwnd), T_TRIM);
            }
            if !st().busy() {
                win::trim_memory();
            }
        }
        _ => {}
    }
}

fn on_refresh() {
    let hwnd = ui(|u| u.hwnd);
    let (flash_left, pairing) = {
        let g = st();
        (g.flash.and_then(|f| f.1.checked_duration_since(Instant::now())), g.pairing_active())
    };
    unsafe {
        if let Some(left) = flash_left {
            SetTimer(Some(hwnd), T_FLASH, left.as_millis() as u32 + 30, None);
        }
        if pairing {
            SetTimer(Some(hwnd), T_PAIR, 1000, None);
        }
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn register_appbar(hwnd: HWND) {
    // Registering as an app bar (without reserving space) makes the shell tell us when a
    // full-screen app is in front, so the strip can get out of the way of games and videos.
    let mut abd = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: hwnd, uCallbackMessage: WM_APP_APPBAR, ..Default::default() };
    unsafe {
        SHAppBarMessage(ABM_NEW, &mut abd);
    }
}

fn make_fonts(dpi: u32) -> (HFONT, HFONT, HFONT) {
    let s = dpi as f32 / 96.0;
    let f = |size: f32, weight: i32| unsafe {
        CreateFontW(
            -(size * s).round() as i32,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Segoe UI"),
        )
    };
    (f(15.0, 600), f(12.0, 400), f(30.0, 300))
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                paint(hwnd);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_MOUSEMOVE => {
                on_mouse_move(lp);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                on_click(lp);
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                on_menu(lp);
                LRESULT(0)
            }
            WM_TIMER => {
                on_timer(wp.0);
                LRESULT(0)
            }
            WM_APP_REFRESH => {
                on_refresh();
                LRESULT(0)
            }
            WM_APP_APPBAR => {
                if wp.0 as u32 == ABN_FULLSCREENAPP {
                    ui(|u| u.fs_hidden = lp.0 != 0);
                    place();
                }
                LRESULT(0)
            }
            WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
                place();
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_DPICHANGED => {
                let dpi = (wp.0 >> 16) as u32 & 0xffff;
                let (a, b, c2) = make_fonts(dpi);
                let old = ui(|u| {
                    u.dpi = dpi;
                    let old = (u.f_name, u.f_small, u.f_big);
                    (u.f_name, u.f_small, u.f_big) = (a, b, c2);
                    old
                });
                for f in [old.0, old.1, old.2] {
                    let _ = DeleteObject(HGDIOBJ(f.0));
                }
                place();
                LRESULT(0)
            }
            WM_DESTROY => {
                let mut abd = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: hwnd, ..Default::default() };
                SHAppBarMessage(ABM_REMOVE, &mut abd);
                let _ = RevokeDragDrop(hwnd);
                PostQuitMessage(0);
                LRESULT(0)
            }
            m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
                register_appbar(hwnd); // Explorer restarted
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

pub fn run(first_run: bool) -> R<()> {
    unsafe {
        OleInitialize(None).map_err(err)?;
        let hinst = GetModuleHandleW(None).map_err(err)?;
        let class = w!("EdgeDropStrip");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            return Err("RegisterClassExW failed".into());
        }
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            class,
            w!("EdgeDrop"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .map_err(err)?;
        let dpi = match GetDpiForWindow(hwnd) {
            0 => 96,
            d => d,
        };
        let (f_name, f_small, f_big) = make_fonts(dpi);
        UI.with(|u| {
            *u.borrow_mut() = Some(Ui {
                hwnd,
                expanded: false,
                dragging: false,
                drag_has_files: false,
                hover: None,
                last_inside: Instant::now(),
                hold_until: Instant::now(),
                modal: false,
                fs_hidden: false,
                dpi,
                f_name,
                f_small,
                f_big,
            })
        });
        state::set_hwnd(hwnd);
        let target: IDropTarget = StripDrop.into();
        RegisterDragDrop(hwnd, &target).map_err(err)?;
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);
        register_appbar(hwnd);
        place();
        on_refresh();

        if first_run && std::env::var_os("EDGEDROP_TEST_AUTOPAIR").is_none() {
            let side = if st().cfg.edge == Edge::Right { "right" } else { "left" };
            win::info(
                "EdgeDrop is running",
                &format!(
                    "Look for the thin gray strip on the {side} edge of your screen.\n\n\
                     \u{2022} Hover it to see your devices.\n\
                     \u{2022} Drag files onto a device to send them. No accept step.\n\
                     \u{2022} Click \u{201c}+ Pair a device\u{201d} here and on your other PC to link them.\n\
                     \u{2022} Right-click the panel for settings (receive folder, start with Windows, quit)."
                ),
            );
        }
        SetTimer(Some(hwnd), T_TRIM, 5000, None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Peer};
    use crate::util::{generate_secret, hex, public_from_secret, random};

    #[test]
    fn dropping_on_a_tile_does_not_deadlock() {
        let home = std::env::temp_dir().join(format!("edgedrop-ui-{}", hex(&random::<6>())));
        // Keep this test's log lines out of the real %APPDATA%\EdgeDrop.
        unsafe { std::env::set_var("EDGEDROP_HOME", &home) };
        let peer = public_from_secret(&generate_secret());
        let cfg = Config {
            device_name: "PC".into(),
            name_updated_at: 1,
            port: 1,
            receive_dir: home.to_string_lossy().into_owned(),
            edge: Edge::Right,
            strip_pos: 0.5,
            max_file_gb: 20,
            secret_key: String::new(),
            public_key: String::new(),
            peers: vec![Peer {
                pubkey: hex(&peer),
                name: "Laptop".into(),
                alias: None,
                addr: Some("127.0.0.1".into()),
                port: 1,
                updated_at: 1,
                removed: false,
            }],
        };
        state::init(cfg, generate_secret());

        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(drop_on_tile(0, vec![PathBuf::from("Z:\\edgedrop-missing-file")]));
        });
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)),
            Ok(true),
            "drop_on_tile hung: the state lock must not be held across start_send"
        );
        assert!(!drop_on_tile(1, vec![PathBuf::from("x")]), "tile 1 is the Pair tile, not a device");
        let _ = std::fs::remove_dir_all(&home);
    }
}
