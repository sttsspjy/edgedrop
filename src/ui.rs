//! The edge strip: a thin bar that opens into a panel of device tiles when the mouse (or a
//! dragged file) rests on it.
//!
//! Idle cost: one window, no timers. Timers run only while the panel is open, during a
//! flash, while pairing or an invite is open, and for the short open delay and fade-in.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, POINTL, RECT, S_OK, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{
    CF_HDROP, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl, OleInitialize, RegisterDragDrop,
    ReleaseStgMedium, RevokeDragDrop,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::Shell::{
    ABM_NEW, ABM_REMOVE, ABN_FULLSCREENAPP, APPBARDATA, DragQueryFileW, HDROP, NIN_BALLOONUSERCLICK, NIN_SELECT, SHAppBarMessage,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HSTRING, Ref, implement, w};

use crate::clip::{self, Clip};
use crate::config::{Edge, PeerKind, StripStyle, Theme};
use crate::state::{self, Action, Flash, MAX_TILES, Payload, Presence, Shared, Staged, Upd, WM_APP_REFRESH, XState, st};
use crate::tray::{self, WM_APP_TRAY};
use crate::util::{Key, R, VERSION, err, fmt_ago, fmt_pct, now_ms, truncate_utf8};
use crate::invite::{self, Terms};
use crate::{dialogs, inet, log, net, pair, send, shell, update, win};

const WM_APP_APPBAR: u32 = WM_APP + 2;
const T_COLLAPSE: usize = 1;
const T_FLASH: usize = 2;
const T_PAIR: usize = 3;
const T_TRIM: usize = 4;
const T_DWELL: usize = 5;
const T_FADE: usize = 6;

/// WM_COPYDATA from another edgedrop.exe: "send these paths to this device".
pub const COPY_SEND: usize = 0xED01;
/// WM_COPYDATA from another edgedrop.exe (started a second time): "show yourself".
pub const COPY_SHOW: usize = 0xED02;

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static INSTALLING: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    Tile(usize),
    Footer,
    Header,
    Menu,
}

#[derive(Clone, PartialEq, Debug)]
enum Tile {
    Peer(Key, String),
    Pair,
}

/// What is being dragged over the panel.
#[derive(Clone, Copy, PartialEq, Debug)]
enum DragKind {
    Files(u32),
    Text,
    Other,
}

#[derive(Clone, Copy)]
struct Moving {
    start: POINT,
    grab_y: i32,
    active: bool,
}

#[derive(Clone, Copy)]
struct Fonts {
    name: HFONT,
    small: HFONT,
    tiny: HFONT,
    big: HFONT,
    letter: HFONT,
}

type Rgb = (u8, u8, u8);

#[derive(Clone, Copy)]
struct Pal {
    bg: Rgb,
    tile: Rgb,
    tile_hover: Rgb,
    tile_off: Rgb,
    pair: Rgb,
    pair_hover: Rgb,
    text: Rgb,
    text_off: Rgb,
    muted: Rgb,
    accent: Rgb,
    on_accent: Rgb,
    good: Rgb,
    bad: Rgb,
    purple: Rgb,
    bar_bg: Rgb,
    ok: Rgb,
    send: Rgb,
    err: Rgb,
    strip: Rgb,
}

struct Ui {
    hwnd: HWND,
    expanded: bool,
    drag: Option<DragKind>,
    hover: Option<Hit>,
    last_inside: Instant,
    hold_until: Instant,
    modal: bool,
    fs_hidden: bool,
    dpi: u32,
    fonts: Fonts,
    pal: Pal,
    dwell: bool,
    fade: u8,
    moving: Option<Moving>,
    tray: bool,
    icon_small: Option<HICON>,
    icon_big: Option<HICON>,
    toast_action: Action,
    tip: String,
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
fn c(t: Rgb) -> COLORREF {
    rgb(t.0, t.1, t.2)
}

// ---------- theme ----------

fn system_dark() -> bool {
    win::reg_get_dword(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "AppsUseLightTheme") != Some(1)
}

/// Windows' accent colour (Settings > Personalization > Colors), toned down if too light for white text.
fn system_accent() -> Rgb {
    let Some(v) = win::reg_get_dword(r"Software\Microsoft\Windows\DWM", "AccentColor") else { return (0x3b, 0x82, 0xf6) };
    let (r, g, b) = ((v & 0xff) as f32, (v >> 8 & 0xff) as f32, (v >> 16 & 0xff) as f32);
    let lum = (0.299 * r + 0.587 * g + 0.114 * b) / 255.0;
    let k = if lum > 0.55 { 0.55 / lum } else { 1.0 };
    ((r * k) as u8, (g * k) as u8, (b * k) as u8)
}

fn palette(theme: Theme) -> Pal {
    let dark = match theme {
        Theme::Dark => true,
        Theme::Light => false,
        Theme::System => system_dark(),
    };
    let accent = system_accent();
    if dark {
        Pal {
            bg: (0x1c, 0x1c, 0x1f),
            tile: (0x2d, 0x2d, 0x33),
            tile_hover: (0x38, 0x38, 0x40),
            tile_off: (0x25, 0x25, 0x29),
            pair: (0x23, 0x23, 0x27),
            pair_hover: (0x2e, 0x2e, 0x34),
            text: (0xf4, 0xf4, 0xf6),
            text_off: (0x8a, 0x8a, 0x90),
            muted: (0x9a, 0x9a, 0xa3),
            accent,
            on_accent: (0xff, 0xff, 0xff),
            good: (0x22, 0xc5, 0x5e),
            bad: (0xef, 0x44, 0x44),
            purple: (0xa7, 0x8b, 0xfa),
            bar_bg: (0x44, 0x44, 0x4c),
            ok: (0x86, 0xef, 0xac),
            send: (0x93, 0xc5, 0xfd),
            err: (0xfc, 0xa5, 0xa5),
            strip: (0x8c, 0x8c, 0x92),
        }
    } else {
        Pal {
            bg: (0xf3, 0xf3, 0xf5),
            tile: (0xff, 0xff, 0xff),
            tile_hover: (0xe6, 0xe6, 0xec),
            tile_off: (0xea, 0xea, 0xee),
            pair: (0xe8, 0xe8, 0xec),
            pair_hover: (0xdc, 0xdc, 0xe2),
            text: (0x18, 0x18, 0x1b),
            text_off: (0x80, 0x80, 0x88),
            muted: (0x66, 0x66, 0x70),
            accent,
            on_accent: (0xff, 0xff, 0xff),
            good: (0x16, 0xa3, 0x4a),
            bad: (0xdc, 0x26, 0x26),
            purple: (0x7c, 0x3a, 0xed),
            bar_bg: (0xd4, 0xd4, 0xd8),
            ok: (0x15, 0x80, 0x3d),
            send: (0x1d, 0x4e, 0xd8),
            err: (0xb9, 0x1c, 0x1c),
            strip: (0x8c, 0x8c, 0x92),
        }
    }
}

const AVATAR: [Rgb; 8] = [
    (0x3b, 0x82, 0xf6),
    (0x8b, 0x5c, 0xf6),
    (0xec, 0x48, 0x99),
    (0xf5, 0x9e, 0x0b),
    (0x10, 0xb9, 0x81),
    (0x06, 0xb6, 0xd4),
    (0xef, 0x44, 0x44),
    (0x65, 0xa3, 0x0d),
];

fn avatar_color(k: &Key, dim: bool, p: &Pal) -> Rgb {
    let a = AVATAR[(k[0] ^ k[7]) as usize % AVATAR.len()];
    if !dim {
        return a;
    }
    let m = |x: u8, y: u8| ((x as u16 + y as u16) / 2) as u8;
    (m(a.0, p.tile_off.0), m(a.1, p.tile_off.1), m(a.2, p.tile_off.2))
}

fn initial(label: &str) -> String {
    label.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect()).unwrap_or_else(|| "?".into())
}

// ---------- monitors & geometry ----------

struct Mon {
    work: RECT,
    name: String,
    primary: bool,
}

fn mon_info(h: HMONITOR) -> Option<Mon> {
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    unsafe {
        if !GetMonitorInfoW(h, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool() {
            return None;
        }
    }
    let n = mi.szDevice.iter().position(|&c| c == 0).unwrap_or(mi.szDevice.len());
    Some(Mon {
        work: mi.monitorInfo.rcWork,
        name: String::from_utf16_lossy(&mi.szDevice[..n]),
        primary: mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
    })
}

fn monitors() -> Vec<Mon> {
    unsafe extern "system" fn each(h: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        unsafe { (*(lp.0 as *mut Vec<HMONITOR>)).push(h) };
        true.into()
    }
    let mut hs: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut hs as *mut _ as isize));
    }
    let mut v: Vec<Mon> = hs.into_iter().filter_map(mon_info).collect();
    v.sort_by_key(|m| (!m.primary, m.work.left, m.work.top));
    v
}

/// Work area (screen minus taskbar) of the configured monitor, or the primary one.
fn work_area(name: Option<&str>) -> RECT {
    if let Some(n) = name && let Some(m) = monitors().into_iter().find(|m| m.name == n) {
        return m.work;
    }
    unsafe { mon_info(MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY)) }
        .map(|m| m.work)
        .unwrap_or(RECT { left: 0, top: 0, right: 1920, bottom: 1080 })
}

struct Geo {
    strip: RECT,
    panel: RECT,
    tw: i32,
    th: i32,
    gap: i32,
    pad: i32,
    tiles_top: i32,
    head: RECT,
    menu: RECT,
    foot: RECT,
    n: usize,
    radius: i32,
    s: f32,
}

impl Geo {
    fn px(&self, v: f32) -> i32 {
        (v * self.s).round() as i32
    }
}

fn tile_count(g: &Shared) -> usize {
    let p = g.tile_peers().len();
    if p < MAX_TILES { p + 1 } else { p }
}

fn geo(dpi: u32) -> Geo {
    let (edge, pos, mon, n) = {
        let g = st();
        (g.cfg.edge, g.cfg.strip_pos.clamp(0.05, 0.95), g.cfg.monitor.clone(), tile_count(&g))
    };
    let s = dpi as f32 / 96.0;
    let px = |v: f32| (v * s).round() as i32;
    let m = work_area(mon.as_deref());
    let cy = m.top + ((m.bottom - m.top) as f32 * pos) as i32;

    let (sw, sh) = (px(5.0).max(4), px(150.0));
    let sx = if edge == Edge::Right { m.right - sw } else { m.left };
    let sy = (cy - sh / 2).clamp(m.top, (m.bottom - sh).max(m.top));

    let (tw, gap, pad) = (px(118.0), px(8.0), px(10.0));
    let (head_h, foot_h) = (px(30.0), px(30.0));
    let rows = if n <= 1 { 1 } else { n.div_ceil(2) } as i32;
    let chrome = pad + head_h + foot_h + px(4.0);
    let mut th = px(112.0);
    let avail = (m.bottom - m.top) - chrome - (rows - 1) * gap;
    if rows * th > avail {
        th = (avail / rows).max(px(72.0));
    }
    let inner_w = tw * 2 + gap;
    let pw = pad * 2 + inner_w;
    let head = RECT { left: pad, top: pad / 2, right: pw - pad, bottom: pad / 2 + head_h };
    let tiles_top = head.bottom + px(2.0);
    let tiles_bottom = tiles_top + rows * th + (rows - 1) * gap;
    let foot = RECT { left: pad, top: tiles_bottom + px(2.0), right: pw - pad, bottom: tiles_bottom + px(2.0) + foot_h };
    let ph = foot.bottom + pad / 2;
    let menu = RECT { left: head.right - px(30.0), top: head.top + px(3.0), right: head.right, bottom: head.bottom - px(3.0) };
    let px_ = if edge == Edge::Right { m.right - pw } else { m.left };
    let py = (cy - ph / 2).clamp(m.top, (m.bottom - ph).max(m.top));
    Geo {
        strip: RECT { left: sx, top: sy, right: sx + sw, bottom: sy + sh },
        panel: RECT { left: px_, top: py, right: px_ + pw, bottom: py + ph },
        tw,
        th,
        gap,
        pad,
        tiles_top,
        head,
        menu,
        foot,
        n,
        radius: px(14.0),
        s,
    }
}

fn tile_rect(g: &Geo, i: usize) -> RECT {
    if g.n <= 1 {
        return RECT { left: g.pad, top: g.tiles_top, right: g.pad + g.tw * 2 + g.gap, bottom: g.tiles_top + g.th };
    }
    let (col, row) = ((i % 2) as i32, (i / 2) as i32);
    let x = g.pad + col * (g.tw + g.gap);
    let y = g.tiles_top + row * (g.th + g.gap);
    RECT { left: x, top: y, right: x + g.tw, bottom: y + g.th }
}

fn hit_test(g: &Geo, x: i32, y: i32) -> Option<Hit> {
    let inside = |r: RECT| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
    if inside(g.menu) {
        return Some(Hit::Menu);
    }
    if y < g.head.bottom {
        return Some(Hit::Header);
    }
    (0..g.n).find(|&i| inside(tile_rect(g, i))).map(Hit::Tile).or_else(|| inside(g.foot).then_some(Hit::Footer))
}

fn tiles(g: &Shared) -> Vec<Tile> {
    let mut out: Vec<Tile> = g.tile_peers().into_iter().map(|(k, n)| Tile::Peer(k, n)).collect();
    if out.len() < MAX_TILES {
        out.push(Tile::Pair);
    }
    out
}

fn tile_at(i: usize) -> Option<Tile> {
    tiles(&st()).get(i).cloned()
}

// ---------- show / hide ----------

fn strip_alpha(g: &Shared) -> u8 {
    let active = g.busy() || g.flash.is_some_and(|f| f.1 > Instant::now()) || g.pairing_active() || invite::active().is_some();
    if active {
        return 235;
    }
    match g.cfg.strip_style {
        StripStyle::Visible => 200,
        StripStyle::Subtle => 90,
        StripStyle::Hidden => 1, // still catches the mouse, but can't be seen
    }
}

fn apply_alpha() {
    let (hwnd, expanded, fade) = ui(|u| (u.hwnd, u.expanded, u.fade));
    let a = if expanded { fade } else { strip_alpha(&st()) };
    unsafe {
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), a, LWA_ALPHA);
    }
}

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
        let show = if hidden { SWP_HIDEWINDOW } else { SWP_SHOWWINDOW };
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE | show);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
    apply_alpha();
}

/// Re-place only if the panel/strip should now have a different size or position.
fn replace_if_moved() {
    let (hwnd, expanded, dpi) = ui(|u| (u.hwnd, u.expanded, u.dpi));
    let g = geo(dpi);
    let want = if expanded { g.panel } else { g.strip };
    let mut wr = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut wr);
    }
    if wr != want {
        place();
    }
}

fn expand() {
    let (already, hwnd) = ui(|u| (u.expanded, u.hwnd));
    if already {
        return;
    }
    ui(|u| {
        u.expanded = true;
        u.dwell = false;
        u.fade = 60;
        u.last_inside = Instant::now();
    });
    place();
    unsafe {
        let _ = KillTimer(Some(hwnd), T_DWELL);
        SetTimer(Some(hwnd), T_FADE, 15, None);
        SetTimer(Some(hwnd), T_COLLAPSE, 100, None);
        let _ = KillTimer(Some(hwnd), T_TRIM);
    }
    net::refresh_presence(Duration::from_secs(15));
    update::maybe_check();
}

fn collapse() {
    let hwnd = ui(|u| {
        u.expanded = false;
        u.hover = None;
        u.fade = 255;
        u.hwnd
    });
    place();
    unsafe {
        let _ = KillTimer(Some(hwnd), T_COLLAPSE);
        let _ = KillTimer(Some(hwnd), T_FADE);
        SetTimer(Some(hwnd), T_TRIM, 4000, None);
    }
    maybe_auto_install();
}

/// Open the panel for a few seconds (tray click, second launch, after pairing).
fn peek(secs: u64) {
    expand();
    ui(|u| u.hold_until = Instant::now() + Duration::from_secs(secs));
}

fn invalidate() {
    let hwnd = ui(|u| u.hwnd);
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn cursor() -> POINT {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    pt
}

fn client_point(screen: POINT) -> POINT {
    let hwnd = ui(|u| u.hwnd);
    let mut wr = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut wr);
    }
    POINT { x: screen.x - wr.left, y: screen.y - wr.top }
}

fn to_screen(p: POINT) -> POINT {
    let hwnd = ui(|u| u.hwnd);
    let mut wr = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut wr);
    }
    POINT { x: p.x + wr.left, y: p.y + wr.top }
}

// ---------- painting ----------

fn fill(dc: HDC, r: &RECT, col: COLORREF) {
    unsafe {
        let b = CreateSolidBrush(col);
        FillRect(dc, r, b);
        let _ = DeleteObject(HGDIOBJ(b.0));
    }
}

/// Alpha-blend a w x h patch of colour `col`; `cover(x, y)` says how much of the pixel whose
/// centre is (x, y) is inside the shape. Gives smooth edges that plain GDI can't.
fn blend_patch(dc: HDC, x: i32, y: i32, w: i32, h: i32, col: COLORREF, cover: impl Fn(f32, f32) -> f32) {
    if w <= 0 || h <= 0 {
        return;
    }
    unsafe {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let Ok(bmp) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else { return };
        let px = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
        let (r, g, b) = ((col.0 & 0xff) as f32, (col.0 >> 8 & 0xff) as f32, (col.0 >> 16 & 0xff) as f32);
        for yy in 0..h {
            for xx in 0..w {
                let a = cover(xx as f32 + 0.5, yy as f32 + 0.5).clamp(0.0, 1.0);
                let i = ((yy * w + xx) * 4) as usize;
                px[i] = (b * a).round() as u8;
                px[i + 1] = (g * a).round() as u8;
                px[i + 2] = (r * a).round() as u8;
                px[i + 3] = (a * 255.0).round() as u8;
            }
        }
        let src = CreateCompatibleDC(Some(dc));
        let old = SelectObject(src, HGDIOBJ(bmp.0));
        let bf = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
        let _ = AlphaBlend(dc, x, y, w, h, src, 0, 0, w, h, bf);
        SelectObject(src, old);
        let _ = DeleteDC(src);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
    }
}

/// Rounded rectangle with anti-aliased corners.
fn round(dc: HDC, r: &RECT, col: COLORREF, radius: i32) {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let rad = radius.min(w / 2).min(h / 2);
    if rad < 2 {
        fill(dc, r, col);
        return;
    }
    fill(dc, &RECT { left: r.left + rad, right: r.right - rad, ..*r }, col);
    fill(dc, &RECT { left: r.left, right: r.left + rad, top: r.top + rad, bottom: r.bottom - rad }, col);
    fill(dc, &RECT { left: r.right - rad, right: r.right, top: r.top + rad, bottom: r.bottom - rad }, col);
    let f = rad as f32;
    let cov = move |dx: f32, dy: f32| f - dx.hypot(dy) + 0.5;
    blend_patch(dc, r.left, r.top, rad, rad, col, move |x, y| cov(x - f, y - f));
    blend_patch(dc, r.right - rad, r.top, rad, rad, col, move |x, y| cov(x, y - f));
    blend_patch(dc, r.left, r.bottom - rad, rad, rad, col, move |x, y| cov(x - f, y));
    blend_patch(dc, r.right - rad, r.bottom - rad, rad, rad, col, cov);
}

fn circle(dc: HDC, cx: i32, cy: i32, radius: f32, col: COLORREF) {
    let ri = radius.ceil() as i32 + 1;
    let off = ri as f32;
    blend_patch(dc, cx - ri, cy - ri, ri * 2, ri * 2, col, move |x, y| radius - (x - off).hypot(y - off) + 0.5);
}

fn text(dc: HDC, r: RECT, s: &str, font: HFONT, col: COLORREF, fmt: DRAW_TEXT_FORMAT) {
    let mut w: Vec<u16> = s.encode_utf16().collect();
    let mut r = r;
    unsafe {
        SelectObject(dc, HGDIOBJ(font.0));
        SetTextColor(dc, col);
        DrawTextW(dc, &mut w, &mut r, fmt | DT_NOPREFIX);
    }
}

const MID: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0);
const LEFT: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0);

fn short_error(e: &str) -> String {
    let e = e.split(" (").next().unwrap_or(e);
    truncate_utf8(e, 60).to_string()
}

/// Everything the painter needs from the UI thread's state.
struct View {
    expanded: bool,
    hover: Option<Hit>,
    drag: Option<DragKind>,
    dpi: u32,
    fonts: Fonts,
    pal: Pal,
}

/// (status line, its colour, progress fraction, small detail line) for a device tile.
fn peer_status(g: &Shared, k: &Key, hovered: bool, p: &Pal) -> (String, Rgb, Option<f32>, String) {
    if let Some(o) = g.outgoing.get(k) {
        match &o.state {
            XState::Running => {
                if o.total == 0 || (o.done == 0 && o.speed.rate == 0.0) {
                    return ("Connecting\u{2026}".into(), p.send, None, o.label.clone());
                }
                let frac = o.done as f32 / o.total.max(1) as f32;
                let detail = o.speed.describe(o.done, o.total).unwrap_or_else(|| o.label.clone());
                return (format!("Sending {}%", fmt_pct(o.done, o.total)), p.send, Some(frac), detail);
            }
            XState::Done if o.ended.is_some_and(|t| t.elapsed() < Duration::from_secs(6)) => {
                return ("Sent \u{2713}".into(), p.ok, None, o.label.clone());
            }
            XState::Failed(e) if o.ended.is_some_and(|t| t.elapsed() < Duration::from_secs(600)) => {
                let detail = if o.retry.is_empty() { String::new() } else { "Click to try again".into() };
                return (short_error(e), p.err, None, detail);
            }
            _ => {}
        }
    }
    let peer = g.cfg.peer(k);
    if peer.is_some_and(|p| p.expired()) {
        return ("Pairing ended".into(), p.muted, None, if hovered { "Click for details".into() } else { String::new() });
    }
    if let Some(i) = g.incoming.values().find(|i| i.from == *k) {
        let frac = if i.total == 0 { 0.0 } else { i.done as f32 / i.total as f32 };
        let detail = i.speed.describe(i.done, i.total).unwrap_or_else(|| if i.count == 1 { "1 item".into() } else { format!("{} items", i.count) });
        return (format!("Receiving {}%", fmt_pct(i.done, i.total)), p.ok, Some(frac), detail);
    }
    let seen = peer.map(|p| p.last_seen).unwrap_or(0);
    let ends = peer.map(|p| p.expires_at).filter(|t| *t > 0).map(|t| format!("Ends {}", fmt_in(t.saturating_sub(now_ms()))));
    match g.presence(k) {
        Presence::Online => ("Ready".into(), p.ok, None, if hovered { "Click to send files".into() } else { ends.unwrap_or_default() }),
        Presence::Offline => {
            let detail = if hovered {
                "Click to check again".into()
            } else if seen > 0 {
                format!("Seen {}", fmt_ago(now_ms().saturating_sub(seen)))
            } else {
                String::new()
            };
            ("Offline".into(), p.muted, None, detail)
        }
        Presence::Checking | Presence::Unknown => ("Checking\u{2026}".into(), p.muted, None, String::new()),
    }
}

fn footer_label(g: &Shared) -> (String, bool) {
    match &g.update {
        Upd::Ready(s) if !s.install_when_idle => return (format!("\u{2b06} EdgeDrop {} is ready \u{2014} click to install", s.version), true),
        Upd::Ready(s) => return (format!("\u{2b06} Updating to {} when idle\u{2026}", s.version), false),
        Upd::Downloading { version, pct } => return (format!("\u{2b07} Downloading EdgeDrop {version}\u{2026} {pct}%"), false),
        _ => {}
    }
    if let Some((p, from, _)) = g.last_received.as_ref().filter(|l| l.2.elapsed() < Duration::from_secs(600)) {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        return (format!("\u{2193} {name} from {from} \u{2014} click to show"), false);
    }
    let dir = PathBuf::from(&g.cfg.receive_dir);
    let short = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(g.cfg.receive_dir.clone());
    let per = if g.cfg.per_device_folders { "\\<device>" } else { "" };
    (format!("Saving to {short}{per}"), false)
}

fn draw(dc: HDC, w: i32, h: i32, v: &View) {
    let gm = geo(v.dpi);
    let px = |x: f32| gm.px(x);
    let p = &v.pal;
    let f = &v.fonts;
    let rc = RECT { left: 0, top: 0, right: w, bottom: h };
    unsafe {
        SetBkMode(dc, TRANSPARENT);
    }
    let g = st();
    let flash = g.flash.filter(|f| f.1 > Instant::now()).map(|f| f.0);
    if !v.expanded {
        // ---- collapsed strip ----
        let base = match flash {
            Some(Flash::Good) => p.good,
            Some(Flash::Bad) => p.bad,
            None if g.pairing_active() || invite::active().is_some() => p.purple,
            None => p.strip,
        };
        fill(dc, &rc, c(base));
        if flash.is_none() && let Some(pr) = g.overall_progress() {
            let fh = ((h as f32) * pr.clamp(0.03, 1.0)) as i32;
            fill(dc, &RECT { left: 0, top: h - fh, right: w, bottom: h }, c(p.accent));
        }
        return;
    }

    // ---- panel ----
    fill(dc, &rc, c(p.bg));

    // Header: grip (drag to move), this device's name, and the menu button.
    let hd = gm.head;
    let mid = (hd.top + hd.bottom) / 2;
    let header_hot = v.hover == Some(Hit::Header);
    let grip = if header_hot { p.text } else { p.muted };
    for row in 0..3 {
        for col in 0..2 {
            circle(dc, hd.left + px(4.0) + col * px(5.0), mid - px(5.0) + row * px(5.0), 1.3 * gm.s, c(grip));
        }
    }
    let title = format!("EdgeDrop \u{00b7} {}", g.cfg.device_name);
    text(dc, RECT { left: hd.left + px(16.0), right: gm.menu.left - px(4.0), ..hd }, &title, f.small, c(p.muted), LEFT);
    if v.hover == Some(Hit::Menu) {
        round(dc, &gm.menu, c(p.tile_hover), px(6.0));
    }
    let (mx, my) = ((gm.menu.left + gm.menu.right) / 2, (gm.menu.top + gm.menu.bottom) / 2);
    for i in -1..=1 {
        circle(dc, mx + i * px(5.0), my, 1.6 * gm.s, c(if v.hover == Some(Hit::Menu) { p.text } else { p.muted }));
    }

    let dragging = matches!(v.drag, Some(DragKind::Files(_) | DragKind::Text));
    for (i, t) in tiles(&g).iter().enumerate() {
        let r = tile_rect(&gm, i);
        let hovered = v.hover == Some(Hit::Tile(i));
        let inner = |t: i32, b: i32| RECT { left: r.left + px(8.0), right: r.right - px(8.0), top: r.top + t, bottom: r.top + b };
        match t {
            Tile::Peer(k, name) => {
                let target = hovered && dragging;
                let offline = g.presence(k) == Presence::Offline || !g.cfg.is_trusted(k);
                let bg = if target {
                    p.accent
                } else if hovered {
                    p.tile_hover
                } else if offline {
                    p.tile_off
                } else {
                    p.tile
                };
                round(dc, &r, c(bg), px(10.0));
                let (status, scol, prog, detail) = if target {
                    let what = match v.drag {
                        Some(DragKind::Files(1)) => "1 item".to_string(),
                        Some(DragKind::Files(n)) => format!("{n} items"),
                        _ => "Text \u{2192} its clipboard".to_string(),
                    };
                    ("Drop to send".to_string(), p.on_accent, None, what)
                } else {
                    peer_status(&g, k, hovered && v.drag.is_none(), p)
                };
                // Avatar: a coloured circle with the device's initial.
                let (acx, acy, ar) = ((r.left + r.right) / 2, r.top + px(25.0), 13.5 * gm.s);
                let (acol, lcol) = if target { (p.on_accent, p.accent) } else { (avatar_color(k, offline, p), (0xff, 0xff, 0xff)) };
                circle(dc, acx, acy, ar, c(acol));
                let ri = ar as i32 + 1;
                text(dc, RECT { left: acx - ri, right: acx + ri, top: acy - ri, bottom: acy + ri }, &initial(name), f.letter, c(lcol), MID);

                let name_col = if target { p.on_accent } else if offline { p.text_off } else { p.text };
                let sub_col = if target { p.on_accent } else { p.muted };
                let th = gm.th;
                let k_ = |frac: f32| (th as f32 * frac) as i32;
                text(dc, inner(k_(0.39), k_(0.57)), name, f.name, c(name_col), MID);
                text(dc, inner(k_(0.57), k_(0.72)), &status, f.small, c(scol), MID);
                if !detail.is_empty() {
                    text(dc, inner(k_(0.72), k_(0.86)), &detail, f.tiny, c(sub_col), MID);
                }
                if let Some(pr) = prog {
                    let bar = RECT { left: r.left + px(12.0), right: r.right - px(12.0), top: r.bottom - px(10.0), bottom: r.bottom - px(6.0) };
                    round(dc, &bar, c(p.bar_bg), px(2.0));
                    let fw = ((bar.right - bar.left) as f32 * pr.clamp(0.0, 1.0)) as i32;
                    if fw > 0 {
                        round(dc, &RECT { right: bar.left + fw.max(px(4.0)), ..bar }, c(p.accent), px(2.0));
                    }
                }
            }
            Tile::Pair => {
                let pairing = g.pairing_active();
                let bg = if hovered { p.pair_hover } else { p.pair };
                round(dc, &r, c(bg), px(10.0));
                let th = gm.th;
                let k_ = |frac: f32| (th as f32 * frac) as i32;
                let wide = gm.n <= 1;
                if let Some((inviting, left)) = invite::active() {
                    let s = left.as_secs();
                    let title = if inviting { "Invite open" } else { "Joining\u{2026}" };
                    text(dc, inner(k_(0.14), k_(0.40)), title, f.name, c(p.purple), MID);
                    let what = if inviting { "for code" } else { "for the PC" };
                    text(dc, inner(k_(0.42), k_(0.86)), &format!("Waiting {what}\n{}:{:02} left\nClick to cancel.", s / 60, s % 60), f.small, c(p.muted), DT_CENTER | DT_WORDBREAK);
                } else if pairing {
                    let left = g.pairing_until.map(|t| t.saturating_duration_since(Instant::now()).as_secs()).unwrap_or(0);
                    text(dc, inner(k_(0.14), k_(0.40)), &format!("Pairing\u{2026} {left}s"), f.name, c(p.purple), MID);
                    text(
                        dc,
                        inner(k_(0.42), k_(0.92)),
                        "Start pairing on your other device too.\nClick to cancel.",
                        f.small,
                        c(p.muted),
                        DT_CENTER | DT_WORDBREAK,
                    );
                } else if wide {
                    text(dc, inner(k_(0.06), k_(0.46)), "+", f.big, c(p.muted), MID);
                    text(dc, inner(k_(0.46), k_(0.64)), "Pair your first device", f.name, c(p.text), MID);
                    text(dc, inner(k_(0.66), k_(0.96)), "Click here, then do the same
on your other PC.", f.small, c(p.muted), DT_CENTER | DT_WORDBREAK);
                } else {
                    text(dc, inner(k_(0.10), k_(0.52)), "+", f.big, c(p.muted), MID);
                    text(dc, inner(k_(0.52), k_(0.72)), "Pair a device", f.small, c(p.muted), MID);
                }
            }
        }
    }

    let fr = gm.foot;
    let (label, important) = footer_label(&g);
    let fc = if important {
        p.accent
    } else if v.hover == Some(Hit::Footer) {
        p.text
    } else {
        p.muted
    };
    text(dc, RECT { left: fr.left + px(4.0), right: fr.right - px(4.0), ..fr }, &label, f.small, c(fc), LEFT);
}

fn paint(hwnd: HWND) {
    let v = ui(|u| View { expanded: u.expanded, hover: u.hover, drag: u.drag, dpi: u.dpi, fonts: u.fonts, pal: u.pal });
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let (w, h) = (rc.right.max(1), rc.bottom.max(1));
        let mem = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        let old = SelectObject(mem, HGDIOBJ(bmp.0));
        draw(mem, w, h, &v);
        let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem);
        let _ = EndPaint(hwnd, &ps);
    }
}

// ---------- drag & drop ----------

fn format(cf: u16) -> FORMATETC {
    FORMATETC { cfFormat: cf, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 }
}

fn dropped_paths(obj: &IDataObject) -> Vec<PathBuf> {
    let mut out = Vec::new();
    unsafe {
        let Ok(mut medium) = obj.GetData(&format(CF_HDROP.0)) else { return out };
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

fn dropped_text(obj: &IDataObject) -> Option<String> {
    unsafe {
        let mut medium = obj.GetData(&format(CF_UNICODETEXT.0)).ok()?;
        let g = medium.u.hGlobal;
        let p = GlobalLock(g) as *const u16;
        let out = if p.is_null() {
            None
        } else {
            let n = GlobalSize(g) / 2;
            let s = std::slice::from_raw_parts(p, n);
            let end = s.iter().position(|&c| c == 0).unwrap_or(n);
            Some(String::from_utf16_lossy(&s[..end]))
        };
        let _ = GlobalUnlock(g);
        ReleaseStgMedium(&mut medium);
        out.filter(|t| !t.is_empty())
    }
}

fn drag_kind(obj: Option<&IDataObject>) -> DragKind {
    let Some(o) = obj else { return DragKind::Other };
    unsafe {
        if o.QueryGetData(&format(CF_HDROP.0)) == S_OK {
            let n = o
                .GetData(&format(CF_HDROP.0))
                .map(|mut m| {
                    let n = DragQueryFileW(HDROP(m.u.hGlobal.0), u32::MAX, None);
                    ReleaseStgMedium(&mut m);
                    n
                })
                .unwrap_or(1);
            DragKind::Files(n)
        } else if o.QueryGetData(&format(CF_UNICODETEXT.0)) == S_OK {
            DragKind::Text
        } else {
            DragKind::Other
        }
    }
}

/// Update hover from a drag position and return the effect to show.
fn drag_at(pt: &POINTL) -> DROPEFFECT {
    let local = client_point(POINT { x: pt.x, y: pt.y });
    let (dpi, kind, prev) = ui(|u| (u.dpi, u.drag, u.hover));
    let gm = geo(dpi);
    let hit = hit_test(&gm, local.x, local.y);
    let on_peer = matches!(hit, Some(Hit::Tile(i)) if matches!(tile_at(i), Some(Tile::Peer(..))));
    let hover = if on_peer { hit } else { None };
    ui(|u| {
        u.hover = hover;
        u.last_inside = Instant::now();
    });
    if hover != prev {
        invalidate();
    }
    if on_peer && matches!(kind, Some(DragKind::Files(_) | DragKind::Text)) { DROPEFFECT_COPY } else { DROPEFFECT_NONE }
}

/// Start sending to the device on tile `i`. Returns true if a send was started.
///
/// The tile is copied out first so the state lock is released before `start_send`, which
/// takes the lock itself (holding it across that call deadlocked the UI thread on every drop).
fn drop_on_tile(i: usize, payload: Payload) -> bool {
    let Some(Tile::Peer(k, name)) = tile_at(i) else { return false };
    match &payload {
        Payload::Files(p) if p.is_empty() => return false,
        Payload::Text(t) if t.is_empty() => return false,
        _ => {}
    }
    log!("drop: {} -> {name}", payload.label());
    send::start_send(k, payload);
    true
}

#[implement(IDropTarget)]
struct StripDrop;

impl IDropTarget_Impl for StripDrop_Impl {
    fn DragEnter(&self, data: Ref<IDataObject>, _keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> windows::core::Result<()> {
        let kind = drag_kind(data.as_ref());
        ui(|u| u.drag = Some(kind));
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
            u.drag = None;
            u.hover = None;
        });
        invalidate();
        Ok(())
    }

    fn Drop(&self, data: Ref<IDataObject>, _keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> windows::core::Result<()> {
        let e = drag_at(pt);
        let (hit, kind) = ui(|u| (u.hover.take(), u.drag.take()));
        let mut result = DROPEFFECT_NONE;
        if let (Some(Hit::Tile(i)), Some(obj)) = (hit, data.as_ref()) {
            let payload = match kind {
                Some(DragKind::Files(_)) => Some(Payload::Files(dropped_paths(obj))),
                Some(DragKind::Text) => dropped_text(obj).map(Payload::Text),
                _ => None,
            };
            if let Some(p) = payload && e == DROPEFFECT_COPY && drop_on_tile(i, p) {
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
    if ui(|u| u.moving.is_some()) {
        on_move_drag();
        return;
    }
    if !ui(|u| u.expanded) {
        // A short rest before opening, so passing the screen edge (or a scroll bar next to it)
        // doesn't pop the panel open. Dragged files open it at once (DragEnter).
        let delay = st().cfg.hover_delay_ms;
        if delay == 0 {
            expand();
        } else if !ui(|u| std::mem::replace(&mut u.dwell, true)) {
            let hwnd = ui(|u| u.hwnd);
            unsafe {
                SetTimer(Some(hwnd), T_DWELL, delay.clamp(10, 2000), None);
            }
        }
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

fn on_button_down(lp: LPARAM) {
    if !ui(|u| u.expanded) {
        return;
    }
    let (x, y) = lparam_point(lp);
    let (dpi, hwnd) = ui(|u| (u.dpi, u.hwnd));
    if hit_test(&geo(dpi), x, y) == Some(Hit::Header) {
        ui(|u| u.moving = Some(Moving { start: cursor(), grab_y: y, active: false }));
        unsafe {
            SetCapture(hwnd);
        }
    }
}

/// Dragging the header: the strip follows to the nearest left/right edge of whichever
/// monitor the mouse is on.
fn on_move_drag() {
    let Some(m) = ui(|u| u.moving) else { return };
    let pt = cursor();
    if !m.active {
        if (pt.x - m.start.x).abs() + (pt.y - m.start.y).abs() < 5 {
            return;
        }
        ui(|u| u.moving = Some(Moving { active: true, ..m }));
    }
    let Some(mon) = (unsafe { mon_info(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST)) }) else { return };
    let w = mon.work;
    let ph = { geo(ui(|u| u.dpi)).panel.bottom - geo(ui(|u| u.dpi)).panel.top };
    let centre = pt.y - m.grab_y + ph / 2;
    {
        let mut g = st();
        g.cfg.edge = if pt.x < (w.left + w.right) / 2 { Edge::Left } else { Edge::Right };
        g.cfg.strip_pos = ((centre - w.top) as f32 / (w.bottom - w.top).max(1) as f32).clamp(0.05, 0.95);
        g.cfg.monitor = (!mon.primary).then_some(mon.name);
    }
    ui(|u| u.last_inside = Instant::now());
    place();
}

/// Returns true if a move (not a click) just ended.
fn end_move() -> bool {
    let Some(m) = ui(|u| u.moving.take()) else { return false };
    unsafe {
        let _ = ReleaseCapture();
    }
    if m.active {
        st().save();
        log!("strip moved");
    }
    m.active
}

fn on_click(lp: LPARAM) {
    let (x, y) = lparam_point(lp);
    let (dpi, hwnd) = ui(|u| (u.dpi, u.hwnd));
    let gm = geo(dpi);
    match hit_test(&gm, x, y) {
        Some(Hit::Menu) => {
            let at = to_screen(POINT { x: gm.menu.right, y: gm.menu.bottom });
            show_menu(at, None, false);
        }
        Some(Hit::Tile(i)) => match tile_at(i) {
            Some(Tile::Pair) => {
                if invite::active().is_some() {
                    invite::cancel()
                } else if pair::active() {
                    pair::cancel()
                } else {
                    pair::start()
                }
            }
            Some(Tile::Peer(k, name)) => {
                if !st().cfg.is_trusted(&k) {
                    modal(|| {
                        win::info(
                            "EdgeDrop",
                            &format!(
                                "The pairing with \u{201c}{name}\u{201d} has ended, so the two PCs no longer talk to each other.\n\n\
                                 To go on: right-click its tile \u{2192} Pairing ends, and do the same on that PC; or make a new invite.\n\
                                 Not needed any more: right-click it \u{2192} Unpair."
                            ),
                        )
                    });
                    return;
                }
                if send::retry(k) {
                    return;
                }
                let (running, offline) = {
                    let mut g = st();
                    let running = g.outgoing.get(&k).is_some_and(|o| o.state == XState::Running);
                    if !running {
                        g.outgoing.remove(&k);
                    }
                    (running, g.presence(&k) == Presence::Offline)
                };
                if running {
                    return;
                }
                if offline {
                    st().set_presence(&k, Presence::Checking);
                    net::refresh_presence(Duration::ZERO);
                    invalidate();
                } else {
                    pick_and_send(hwnd, k, &name);
                }
            }
            None => {}
        },
        Some(Hit::Footer) => {
            let (ready, recent, dir) = {
                let g = st();
                (
                    matches!(&g.update, Upd::Ready(s) if !s.install_when_idle),
                    g.last_received.as_ref().filter(|l| l.2.elapsed() < Duration::from_secs(600)).map(|l| l.0.clone()),
                    PathBuf::from(&g.cfg.receive_dir),
                )
            };
            if ready {
                install_update(true);
                return;
            }
            match recent {
                Some(p) if p.exists() => win::show_in_explorer(&p),
                _ => {
                    let _ = std::fs::create_dir_all(&dir);
                    win::open_path(&dir)
                }
            }
        }
        Some(Hit::Header) | None => {}
    }
}

fn modal<T>(f: impl FnOnce() -> T) -> T {
    ui(|u| u.modal = true);
    let out = f();
    ui(|u| {
        u.modal = false;
        u.last_inside = Instant::now();
    });
    out
}

fn pick_and_send(hwnd: HWND, k: Key, name: &str) {
    let files = modal(|| dialogs::pick_files(hwnd, &format!("Send to {name}")));
    if !files.is_empty() {
        send::start_send(k, Payload::Files(files));
    }
}

fn on_set_cursor() -> bool {
    let (expanded, dpi, moving) = ui(|u| (u.expanded, u.dpi, u.moving.is_some()));
    if !expanded {
        return false;
    }
    let p = client_point(cursor());
    let id = match hit_test(&geo(dpi), p.x, p.y) {
        _ if moving => IDC_SIZEALL,
        Some(Hit::Header) => IDC_SIZEALL,
        Some(Hit::Tile(_) | Hit::Footer | Hit::Menu) => IDC_HAND,
        None => IDC_ARROW,
    };
    unsafe {
        SetCursor(LoadCursorW(None, id).ok());
    }
    true
}

// ---------- menu ----------

const CMD_PAIR: usize = 1;
const CMD_PAIR_CANCEL: usize = 2;
const CMD_RENAME_SELF: usize = 3;
const CMD_FOLDER: usize = 4;
const CMD_OPEN_FOLDER: usize = 5;
const CMD_DOCK_LEFT: usize = 6;
const CMD_DOCK_RIGHT: usize = 7;
const CMD_AUTOSTART: usize = 8;
const CMD_QUIT: usize = 9;
const CMD_STYLE_VISIBLE: usize = 10;
const CMD_STYLE_SUBTLE: usize = 11;
const CMD_STYLE_HIDDEN: usize = 12;
const CMD_DELAY_NONE: usize = 13;
const CMD_DELAY_SHORT: usize = 14;
const CMD_DELAY_LONG: usize = 15;
const CMD_THEME_SYSTEM: usize = 16;
const CMD_THEME_DARK: usize = 17;
const CMD_THEME_LIGHT: usize = 18;
const CMD_TRAY: usize = 19;
const CMD_RENAME_PEER: usize = 20;
const CMD_UNPAIR: usize = 21;
const CMD_CANCEL_SEND: usize = 22;
const CMD_SEND_CLIP: usize = 23;
const CMD_RETRY: usize = 24;
const CMD_SEND_FILES: usize = 25;
const CMD_NOTIFY: usize = 30;
const CMD_PER_DEVICE: usize = 31;
const CMD_SENDTO: usize = 32;
const CMD_AUTO_UPDATE: usize = 33;
const CMD_PEER_UPDATES: usize = 34;
const CMD_CHECK_UPDATE: usize = 35;
const CMD_INSTALL_UPDATE: usize = 36;
const CMD_UPDATE_FILE: usize = 37;
const CMD_UPDATE_SOURCE: usize = 38;
const CMD_OPEN_LOG: usize = 39;
const CMD_UNINSTALL: usize = 40;
const CMD_HISTORY_CLEAR: usize = 41;
const CMD_INSTALL_SELF: usize = 42;
const CMD_INVITE_OWN: usize = 43;
const CMD_JOIN: usize = 44;
const CMD_INVITE_CANCEL: usize = 45;
const CMD_INTERNET: usize = 46;
const CMD_INVITE_PERSON: usize = 50; // + index into LIFETIMES
const CMD_EXPIRE: usize = 60; // + index into LIFETIMES

/// How long a pairing with someone else's device lasts: (menu text, milliseconds; 0 = no end).
const LIFETIMES: [(&str, u64); 4] = [("with no end date", 0), ("for 1 day", 86_400_000), ("for 1 week", 7 * 86_400_000), ("for 30 days", 30 * 86_400_000)];

/// "in 5 days", "in 3 h", "in 12 min".
fn fmt_in(ms: u64) -> String {
    let m = ms / 60_000;
    match m {
        0 => "in under a minute".into(),
        1..=59 => format!("in {m} min"),
        60..=2879 => format!("in {} h", m / 60),
        _ => format!("in {} days", m / 1440),
    }
}
const CMD_HISTORY: usize = 100; // + index
const CMD_MONITOR: usize = 200; // + index

struct Menu(HMENU);

impl Menu {
    fn new() -> Self {
        Menu(unsafe { CreatePopupMenu().unwrap_or_default() })
    }
    fn add(&self, flags: MENU_ITEM_FLAGS, id: usize, s: &str) {
        unsafe {
            let _ = AppendMenuW(self.0, flags, id, &HSTRING::from(s));
        }
    }
    fn item(&self, id: usize, s: &str) {
        self.add(MF_STRING, id, s);
    }
    fn check(&self, id: usize, s: &str, on: bool) {
        self.add(MF_STRING | if on { MF_CHECKED } else { MF_UNCHECKED }, id, s);
    }
    fn note(&self, s: &str) {
        self.add(MF_STRING | MF_GRAYED, 0, s);
    }
    fn sep(&self) {
        self.add(MF_SEPARATOR, 0, "");
    }
    /// Attach a submenu (the parent owns it from now on).
    fn sub(&self, s: &str, m: Menu) {
        self.add(MF_POPUP, m.0.0 as usize, s);
    }
}

fn update_status_line(g: &Shared) -> String {
    match &g.update {
        Upd::Checking => "Checking for updates\u{2026}".into(),
        Upd::Downloading { version, pct } => format!("Downloading {version}\u{2026} {pct}%"),
        Upd::Failed(e) => format!("Last check failed: {}", short_error(e)),
        Upd::Ready(s) => format!("Version {} is ready", s.version),
        Upd::Idle | Upd::UpToDate if g.cfg.last_update_check > 0 => {
            format!("Up to date (checked {})", fmt_ago(now_ms().saturating_sub(g.cfg.last_update_check)))
        }
        _ => "Not checked yet".into(),
    }
}

fn history_label(h: &state::HistItem) -> String {
    let what = match (&h.path, &h.text) {
        (Some(p), _) => PathBuf::from(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.clone()),
        (None, Some(t)) => {
            let one: String = t.chars().take(32).map(|c| if c.is_control() { ' ' } else { c }).collect();
            format!("\u{201c}{one}\u{201d}")
        }
        _ => "?".into(),
    };
    let what = if h.count > 1 { format!("{what} +{}", h.count - 1) } else { what };
    format!("{what}  \u{2014}  {}, {}", h.from, fmt_ago(now_ms().saturating_sub(h.at)))
}

fn show_menu(at: POINT, peer: Option<(Key, String)>, from_tray: bool) {
    let hwnd = ui(|u| u.hwnd);
    let mons = monitors();
    let net_status = inet::status();
    let inviting = invite::active().is_some();
    let (pairing, cfg, sending, retry, history, upd_line, ready, autostart, peer_info) = {
        let g = st();
        let o = peer.as_ref().and_then(|(k, _)| g.outgoing.get(k));
        let peer_info = peer.as_ref().and_then(|(k, _)| g.cfg.peer(k)).map(|p| (p.kind, p.expires_at));
        (
            g.pairing_active(),
            g.cfg.clone(),
            o.is_some_and(|o| o.state == XState::Running),
            o.is_some_and(|o| o.state != XState::Running && !o.retry.is_empty()),
            g.history.clone(),
            update_status_line(&g),
            match &g.update {
                Upd::Ready(s) => Some(s.version.clone()),
                _ => None,
            },
            win::autostart_enabled(),
            peer_info,
        )
    };

    let m = Menu::new();
    if let Some((_, name)) = &peer {
        m.note(name);
        if let Some((kind, expires_at)) = peer_info {
            m.note(match kind {
                PeerKind::Own => "One of your devices",
                PeerKind::Person => "Someone else's device",
            });
            if expires_at > 0 {
                let now = now_ms();
                m.note(&if now >= expires_at { "Pairing has ended".to_string() } else { format!("Pairing ends {}", fmt_in(expires_at - now)) });
            }
        }
        m.item(CMD_SEND_FILES, "Send files\u{2026}");
        match clip::describe() {
            Some(kind) => m.item(CMD_SEND_CLIP, &format!("Send clipboard ({kind})")),
            None => m.add(MF_STRING | MF_GRAYED, CMD_SEND_CLIP, "Send clipboard (empty)"),
        }
        if retry {
            m.item(CMD_RETRY, "Try again");
        }
        if sending {
            m.item(CMD_CANCEL_SEND, "Cancel sending");
        }
        m.item(CMD_RENAME_PEER, "Rename tile\u{2026}");
        let exp = Menu::new();
        exp.note("From now on, on this PC (do the same on the other one):");
        for (i, (label, _)) in LIFETIMES.iter().enumerate() {
            let label = if i == 0 { "No end date" } else { label.trim_start_matches("for ") };
            exp.item(CMD_EXPIRE + i, &format!("{}{}", if i == 0 { "" } else { "Ends in " }, label));
        }
        m.sub("Pairing ends", exp);
        m.item(CMD_UNPAIR, "Unpair this device\u{2026}");
        m.sep();
    }
    if let Some(v) = &ready {
        m.item(CMD_INSTALL_UPDATE, &format!("\u{2b06} Install EdgeDrop {v} now"));
        m.sep();
    }
    if pairing {
        m.item(CMD_PAIR_CANCEL, "Cancel pairing");
    } else {
        m.item(CMD_PAIR, "Pair a new device (same network)\u{2026}");
    }
    let inet_m = Menu::new();
    inet_m.item(CMD_INVITE_OWN, "Invite one of my devices\u{2026}");
    inet_m.sep();
    inet_m.note("Invite someone else's device:");
    for (i, (label, _)) in LIFETIMES.iter().enumerate() {
        inet_m.item(CMD_INVITE_PERSON + i, &format!("    Paired {label}\u{2026}"));
    }
    inet_m.sep();
    inet_m.item(CMD_JOIN, "Enter an invite code\u{2026}");
    if inviting {
        inet_m.item(CMD_INVITE_CANCEL, "Cancel the open invite");
    }
    inet_m.sep();
    inet_m.check(CMD_INTERNET, "Reachable over the internet", cfg.internet);
    if cfg.internet {
        inet_m.note(&net_status.describe());
        if !net_status.reachable()
            && let Some(l) = net_status.seen_line()
        {
            inet_m.note(&l);
        }
    }
    m.sub("Pair over the internet", inet_m);
    let hist = Menu::new();
    if history.is_empty() {
        hist.note("Nothing received yet");
    } else {
        for (i, h) in history.iter().enumerate() {
            hist.item(CMD_HISTORY + i, &history_label(h));
        }
        hist.sep();
        hist.item(CMD_HISTORY_CLEAR, "Clear this list");
    }
    m.sub("Recently received", hist);
    m.item(CMD_OPEN_FOLDER, "Open receive folder");
    m.sep();

    let set = Menu::new();
    set.item(CMD_RENAME_SELF, &format!("This device: {}  (rename\u{2026})", cfg.device_name));
    set.item(CMD_FOLDER, &format!("Receive folder: {}  (change\u{2026})", cfg.receive_dir));
    set.check(CMD_PER_DEVICE, "A subfolder for each device", cfg.per_device_folders);
    set.sep();
    let strip = Menu::new();
    strip.note("Tip: drag the panel's top bar to move it");
    strip.check(CMD_DOCK_LEFT, "Left edge", cfg.edge == Edge::Left);
    strip.check(CMD_DOCK_RIGHT, "Right edge", cfg.edge == Edge::Right);
    if mons.len() > 1 {
        strip.sep();
        for (i, mon) in mons.iter().enumerate() {
            let current = match &cfg.monitor {
                Some(n) => *n == mon.name,
                None => mon.primary,
            };
            let label = if mon.primary { format!("Screen {} (main)", i + 1) } else { format!("Screen {}", i + 1) };
            strip.check(CMD_MONITOR + i, &label, current);
        }
    }
    strip.sep();
    strip.check(CMD_STYLE_VISIBLE, "Visible", cfg.strip_style == StripStyle::Visible);
    strip.check(CMD_STYLE_SUBTLE, "Faint", cfg.strip_style == StripStyle::Subtle);
    strip.check(CMD_STYLE_HIDDEN, "Invisible until hovered", cfg.strip_style == StripStyle::Hidden);
    strip.sep();
    strip.check(CMD_DELAY_NONE, "Open instantly", cfg.hover_delay_ms == 0);
    strip.check(CMD_DELAY_SHORT, "Open after a short rest", cfg.hover_delay_ms > 0 && cfg.hover_delay_ms < 400);
    strip.check(CMD_DELAY_LONG, "Open after a longer rest", cfg.hover_delay_ms >= 400);
    set.sub("Strip", strip);
    let theme = Menu::new();
    theme.check(CMD_THEME_SYSTEM, "Same as Windows", cfg.theme == Theme::System);
    theme.check(CMD_THEME_DARK, "Dark", cfg.theme == Theme::Dark);
    theme.check(CMD_THEME_LIGHT, "Light", cfg.theme == Theme::Light);
    set.sub("Theme", theme);
    set.sep();
    set.check(CMD_TRAY, "Show icon in the notification area", cfg.tray_icon);
    if cfg.tray_icon {
        set.check(CMD_NOTIFY, "Notify me when something arrives", cfg.notifications);
    } else {
        set.add(MF_STRING | MF_GRAYED, CMD_NOTIFY, "Notifications (need the icon)");
    }
    set.check(CMD_SENDTO, "Add devices to Explorer's \u{201c}Send to\u{201d} menu", cfg.send_to_menu);
    set.check(CMD_AUTOSTART, "Start with Windows", autostart);
    m.sub("Settings", set);

    let upd = Menu::new();
    upd.note(&format!("EdgeDrop {VERSION}  \u{00b7}  {upd_line}"));
    if let Some(v) = &ready {
        upd.item(CMD_INSTALL_UPDATE, &format!("Install {v} now"));
    }
    upd.item(CMD_CHECK_UPDATE, "Check for updates now");
    upd.item(CMD_UPDATE_FILE, "Update from a file\u{2026}");
    upd.sep();
    upd.check(CMD_AUTO_UPDATE, "Update automatically", cfg.auto_update);
    upd.check(CMD_PEER_UPDATES, "Get new versions from my other devices", cfg.peer_updates);
    upd.item(CMD_UPDATE_SOURCE, "Update source\u{2026}");
    upd.sep();
    upd.item(CMD_OPEN_LOG, "Open log");
    if !shell::is_installed() {
        upd.item(CMD_INSTALL_SELF, "Install EdgeDrop for this user\u{2026}");
    }
    upd.item(CMD_UNINSTALL, "Uninstall EdgeDrop\u{2026}");
    m.sub("Updates & about", upd);
    m.sep();
    m.item(CMD_QUIT, "Quit EdgeDrop");

    let edge = cfg.edge;
    let cmd = modal(|| unsafe {
        let _ = SetForegroundWindow(hwnd);
        let align = if from_tray {
            TPM_RIGHTALIGN | TPM_BOTTOMALIGN
        } else if edge == Edge::Right {
            TPM_RIGHTALIGN
        } else {
            TPM_LEFTALIGN
        };
        let cmd = TrackPopupMenu(m.0, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY | align, at.x, at.y, None, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(m.0);
        cmd.0 as usize
    });
    modal(|| run_command(cmd, peer.map(|p| p.0), &mons, &history));
}

fn on_right_click(lp: LPARAM) {
    let (x, y) = lparam_point(lp);
    let dpi = ui(|u| u.dpi);
    let peer = match hit_test(&geo(dpi), x, y) {
        Some(Hit::Tile(i)) => match tile_at(i) {
            Some(Tile::Peer(k, n)) => Some((k, n)),
            _ => None,
        },
        _ => None,
    };
    show_menu(cursor(), peer, false);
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

fn set_cfg(f: impl FnOnce(&mut crate::config::Config)) {
    let mut g = st();
    f(&mut g.cfg);
    g.save();
}

fn send_clipboard(hwnd: HWND, k: Key) {
    let payload = match clip::read(hwnd) {
        Ok(Clip::Files(p)) => Payload::Files(p),
        Ok(Clip::Image(p)) => Payload::Files(vec![p]),
        Ok(Clip::Text(t)) => Payload::Text(t),
        Ok(Clip::Empty) => {
            win::info("EdgeDrop", "The clipboard is empty (or holds something EdgeDrop can't send).");
            return;
        }
        Err(e) => {
            win::error("EdgeDrop", &format!("Couldn't read the clipboard: {e}"));
            return;
        }
    };
    send::start_send(k, payload);
}

fn run_command(cmd: usize, peer: Option<Key>, mons: &[Mon], history: &[state::HistItem]) {
    let hwnd = ui(|u| u.hwnd);
    match cmd {
        0 => return,
        CMD_PAIR => pair::start(),
        CMD_PAIR_CANCEL => pair::cancel(),
        CMD_INVITE_OWN => make_invite(hwnd, Terms { kind: PeerKind::Own, lifetime_ms: 0 }),
        i if (CMD_INVITE_PERSON..CMD_INVITE_PERSON + LIFETIMES.len()).contains(&i) => {
            make_invite(hwnd, Terms { kind: PeerKind::Person, lifetime_ms: LIFETIMES[i - CMD_INVITE_PERSON].1 })
        }
        CMD_JOIN => {
            if let Some(code) = dialogs::input_box("Enter an invite code", "The invite code from the other PC (like 7KQM-X3WD-9PLA-HN2T):", "", 40)
                && !code.is_empty()
            {
                match invite::join(&code) {
                    Ok(()) => peek(4),
                    Err(e) => win::error("EdgeDrop - invite", &e),
                }
            }
        }
        CMD_INVITE_CANCEL => invite::cancel(),
        CMD_INTERNET => {
            let on = !st().cfg.internet;
            set_cfg(|c| c.internet = on);
            if on {
                inet::start();
                win::info(
                    "EdgeDrop - reachable over the internet",
                    "Your paired devices can now reach this PC from other networks:\n\n\
                     \u{2022} EdgeDrop asks your router to forward a port to it (UPnP / NAT-PMP), and uses IPv6 where there is one.\n\
                     \u{2022} It leaves a small note on the BitTorrent DHT for each paired device saying where this PC is. Only that device can find or read it; nobody else can tell what it is.\n\n\
                     Files always go straight from PC to PC, encrypted. No server is involved, so at least one of the two PCs must be reachable (see this menu for how this one is doing).",
                );
            } else {
                inet::stop();
            }
        }
        i if (CMD_EXPIRE..CMD_EXPIRE + LIFETIMES.len()).contains(&i) => {
            if let Some(k) = peer {
                let ms = LIFETIMES[i - CMD_EXPIRE].1;
                let mut g = st();
                if let Some(p) = g.cfg.peer_mut(&k) {
                    p.expires_at = if ms == 0 { 0 } else { now_ms() + ms };
                }
                g.save();
                drop(g);
                inet::poke();
            }
        }
        CMD_SEND_FILES => {
            if let Some(k) = peer {
                let name = st().cfg.peer(&k).map(|p| p.label().to_string()).unwrap_or_default();
                pick_and_send(hwnd, k, &name);
            }
        }
        CMD_SEND_CLIP => {
            if let Some(k) = peer {
                send_clipboard(hwnd, k);
            }
        }
        CMD_RETRY => {
            if let Some(k) = peer {
                send::retry(k);
            }
        }
        CMD_RENAME_SELF => {
            let cur = st().cfg.device_name.clone();
            if let Some(n) = dialogs::input_box("Rename this device", "Name your other devices show for this one:", &cur, 48) && !n.is_empty() && n != cur {
                set_cfg(|c| {
                    c.device_name = truncate_utf8(&n, 48).to_string();
                    c.name_updated_at = now_ms();
                });
                ping_all(); // spread the new name
            }
        }
        CMD_FOLDER => {
            let cur = st().cfg.receive_dir.clone();
            if let Some(d) = dialogs::pick_folder(hwnd, &cur) {
                set_cfg(|c| c.receive_dir = d);
            }
        }
        CMD_OPEN_FOLDER => {
            let d = PathBuf::from(&st().cfg.receive_dir);
            let _ = std::fs::create_dir_all(&d);
            win::open_path(&d);
        }
        CMD_DOCK_LEFT | CMD_DOCK_RIGHT => {
            set_cfg(|c| c.edge = if cmd == CMD_DOCK_LEFT { Edge::Left } else { Edge::Right });
            collapse();
        }
        i if (CMD_MONITOR..CMD_MONITOR + 32).contains(&i) => {
            if let Some(mon) = mons.get(i - CMD_MONITOR) {
                let name = (!mon.primary).then(|| mon.name.clone());
                set_cfg(|c| c.monitor = name);
                collapse();
            }
        }
        CMD_STYLE_VISIBLE | CMD_STYLE_SUBTLE | CMD_STYLE_HIDDEN => {
            set_cfg(|c| {
                c.strip_style = match cmd {
                    CMD_STYLE_SUBTLE => StripStyle::Subtle,
                    CMD_STYLE_HIDDEN => StripStyle::Hidden,
                    _ => StripStyle::Visible,
                }
            });
            apply_alpha();
        }
        CMD_DELAY_NONE | CMD_DELAY_SHORT | CMD_DELAY_LONG => set_cfg(|c| {
            c.hover_delay_ms = match cmd {
                CMD_DELAY_NONE => 0,
                CMD_DELAY_LONG => 600,
                _ => 150,
            }
        }),
        CMD_THEME_SYSTEM | CMD_THEME_DARK | CMD_THEME_LIGHT => {
            let t = match cmd {
                CMD_THEME_DARK => Theme::Dark,
                CMD_THEME_LIGHT => Theme::Light,
                _ => Theme::System,
            };
            set_cfg(|c| c.theme = t);
            ui(|u| u.pal = palette(t));
        }
        CMD_TRAY => {
            let on = !st().cfg.tray_icon;
            set_cfg(|c| c.tray_icon = on);
            set_tray(on);
        }
        CMD_NOTIFY => set_cfg(|c| c.notifications = !c.notifications),
        CMD_PER_DEVICE => set_cfg(|c| c.per_device_folders = !c.per_device_folders),
        CMD_SENDTO => {
            set_cfg(|c| c.send_to_menu = !c.send_to_menu);
            shell::peers_changed();
            if st().cfg.send_to_menu {
                win::info(
                    "EdgeDrop",
                    "Right-click files in Explorer \u{2192} Send to \u{2192} \u{201c}EdgeDrop - <device>\u{201d}.\n\n(On Windows 11, Send to is under \u{201c}Show more options\u{201d}.)",
                );
            }
        }
        CMD_AUTOSTART => {
            let on = !win::autostart_enabled();
            if !win::set_autostart(on) {
                win::error("EdgeDrop", "Could not change the startup setting.");
            }
        }
        CMD_AUTO_UPDATE => {
            set_cfg(|c| c.auto_update = !c.auto_update);
            update::maybe_check();
        }
        CMD_PEER_UPDATES => set_cfg(|c| c.peer_updates = !c.peer_updates),
        CMD_CHECK_UPDATE => update::check_now(true),
        CMD_INSTALL_UPDATE => install_update(true),
        CMD_UPDATE_FILE => {
            if let Some(p) = dialogs::pick_exe(hwnd) {
                match update::from_file(&p) {
                    Ok(s) => {
                        let older = update::is_newer(VERSION, &s.version);
                        let q = format!(
                            "Replace EdgeDrop {VERSION} with {}{}?\n\nEdgeDrop restarts by itself; it takes a second.",
                            s.version,
                            if older { " (an OLDER version)" } else { "" }
                        );
                        if win::ask("EdgeDrop update", &q) {
                            st().update = Upd::Ready(s.clone());
                            start_install(s);
                        }
                    }
                    Err(e) => win::error("EdgeDrop", &e),
                }
            }
        }
        CMD_UPDATE_SOURCE => {
            let cur = update::source_setting();
            let prompt = "Where to look for new versions: an https:// URL of latest.json, or a folder\n(e.g. a OneDrive folder or \\\\NAS\\share). Empty = the project's GitHub releases.";
            if let Some(s) = dialogs::input_box("Update source", prompt, &cur, 400) {
                let s = s.trim().to_string();
                set_cfg(|c| c.update_source = (!s.is_empty() && s != update::default_source()).then_some(s));
                update::check_now(true);
            }
        }
        CMD_OPEN_LOG => win::open_path(&crate::util::log_path()),
        CMD_INSTALL_SELF => {
            if win::ask(
                "Install EdgeDrop",
                "Copy EdgeDrop to your user programs folder, add it to the Start menu and start it with Windows?\n\nIt then keeps itself up to date. No admin rights needed.",
            ) {
                match shell::install_and_launch() {
                    Ok(()) => quit(),
                    Err(e) => win::error("EdgeDrop", &e),
                }
            }
        }
        CMD_UNINSTALL => {
            if win::ask("Uninstall EdgeDrop", "Remove EdgeDrop from this PC?\n\n(Start menu entry, start with Windows, Send to entries and, if installed, the program itself.)") {
                let data = win::ask(
                    "Uninstall EdgeDrop",
                    "Also delete this device's settings and pairings?\n\nChoose No to keep them for a later reinstall.",
                );
                shell::uninstall(data);
                quit();
            }
        }
        CMD_HISTORY_CLEAR => {
            let mut g = st();
            g.history.clear();
            state::save_history(&g.history);
        }
        i if (CMD_HISTORY..CMD_HISTORY + 32).contains(&i) => {
            if let Some(h) = history.get(i - CMD_HISTORY) {
                match (&h.path, &h.text) {
                    (Some(p), _) if PathBuf::from(p).exists() => win::show_in_explorer(&PathBuf::from(p)),
                    (Some(_), _) => win::info("EdgeDrop", "That item has been moved or deleted."),
                    (None, Some(t))
                        if clip::set_text(hwnd, t).is_ok() => {
                            st().toast("Copied to the clipboard", t.chars().take(80).collect::<String>(), Action::None);
                        }
                    _ => {}
                }
            }
        }
        CMD_QUIT => quit(),
        CMD_RENAME_PEER => {
            let Some(k) = peer else { return };
            let (cur, real) = {
                let g = st();
                let p = g.cfg.peer(&k);
                (p.map(|p| p.label().to_string()).unwrap_or_default(), p.map(|p| p.name.clone()).unwrap_or_default())
            };
            if let Some(n) = dialogs::input_box("Rename tile", &format!("Label for \u{201c}{real}\u{201d} (empty = its own name):"), &cur, 48) {
                let mut g = st();
                if let Some(p) = g.cfg.peer_mut(&k) {
                    p.alias = (!n.is_empty()).then(|| truncate_utf8(&n, 48).to_string());
                }
                g.save();
                drop(g);
                shell::peers_changed();
            }
        }
        CMD_UNPAIR => {
            let Some(k) = peer else { return };
            let (name, own) = st().cfg.peer(&k).map(|p| (p.label().to_string(), p.is_own())).unwrap_or_default();
            let what = if own {
                "It will no longer be able to send to or receive from your devices.\nYour other devices forget it the next time they connect to this one."
            } else {
                "It will no longer be able to send to this PC or receive from it."
            };
            if win::ask("EdgeDrop", &format!("Unpair \u{201c}{name}\u{201d}?\n\n{what}")) {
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
                shell::peers_changed();
                ping_all(); // spread the removal
            }
        }
        CMD_CANCEL_SEND => {
            if let Some(k) = peer && let Some(o) = st().outgoing.get(&k) {
                o.cancel.store(true, Ordering::Relaxed);
            }
        }
        _ => {}
    }
    replace_if_moved();
    state::notify();
}

/// Open an invite, put its code on the clipboard and show it.
fn make_invite(hwnd: HWND, terms: Terms) {
    let code = invite::create(terms);
    let _ = clip::set_text(hwnd, &code);
    let what = match terms.kind {
        PeerKind::Own => "That PC becomes one of your devices (it also learns about your other devices).".to_string(),
        PeerKind::Person => {
            let how_long = match terms.lifetime_ms {
                0 => "until one of you unpairs".to_string(),
                ms => format!("for {}", fmt_in(ms).trim_start_matches("in ")),
            };
            format!("That PC and this one can send each other files {how_long}. It never sees your other devices.")
        }
    };
    win::info(
        "EdgeDrop - invite",
        &format!(
            "Invite code (copied to the clipboard):\n\n\u{2003}\u{2003}{code}\n\n\
             Give it to the other side: read it out on a call or paste it in a chat. On their PC: \u{22ef} \u{2192} Pair over the internet \u{2192} Enter an invite code.\n\n\
             {what}\n\n\
             The code works once, in the next 15 minutes, and only for someone who has it: give it only to the person you mean."
        ),
    );
    peek(4);
}

fn quit() {
    let hwnd = ui(|u| u.hwnd);
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

// ---------- updates ----------

/// Install the staged update (asks first if it isn't signed or from the update source).
fn install_update(user: bool) {
    let (s, busy) = {
        let g = st();
        match &g.update {
            Upd::Ready(s) => (s.clone(), g.busy()),
            _ => return,
        }
    };
    if user && !s.trusted {
        let q = format!(
            "Install EdgeDrop {} from \u{201c}{}\u{201d}?\n\nThis copy is not signed with the EdgeDrop release key. Install it only if you built it yourself or trust that device.\n\nEdgeDrop restarts by itself; it takes a second.",
            s.version, s.from
        );
        if !win::ask("EdgeDrop update", &q) {
            return;
        }
    }
    if busy {
        if let Upd::Ready(x) = &mut st().update {
            x.install_when_idle = true;
        }
        st().toast("Update waiting", "EdgeDrop updates itself as soon as the current transfer is done.", Action::None);
        state::notify();
        return;
    }
    start_install(s);
}

fn start_install(s: Staged) {
    if INSTALLING.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Upd::Ready(x) = &mut st().update {
        x.install_when_idle = false;
    }
    net::spawn("install", move || match update::install(&s) {
        Ok(()) => {
            if let Some(h) = state::hwnd() {
                unsafe {
                    let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
        }
        Err(e) => {
            log!("installing update failed: {e}");
            let mut g = st();
            g.update = Upd::Failed(e.clone());
            g.toast("Couldn't install the update", e, Action::None);
            drop(g);
            INSTALLING.store(false, Ordering::SeqCst);
            state::notify();
        }
    });
}

/// Automatic updates install themselves while EdgeDrop is idle (panel closed, nothing moving).
fn maybe_auto_install() {
    let ready = {
        let g = st();
        match &g.update {
            Upd::Ready(s) if s.install_when_idle && !g.busy() && !g.pairing_active() => Some(s.clone()),
            _ => None,
        }
    };
    let idle = ui(|u| !u.expanded && !u.modal && u.drag.is_none() && u.moving.is_none());
    if let (Some(s), true) = (ready, idle) {
        start_install(s);
    }
}

// ---------- tray & notifications ----------

fn set_tray(on: bool) {
    let (hwnd, have, icon) = ui(|u| (u.hwnd, u.tray, u.icon_small));
    if on && !have {
        let ok = icon.is_some_and(|i| tray::add(hwnd, i, "EdgeDrop"));
        ui(|u| {
            u.tray = ok;
            u.tip = "EdgeDrop".into();
        });
    } else if !on && have {
        tray::remove(hwnd);
        ui(|u| u.tray = false);
    }
}

fn tray_tip(g: &Shared) -> String {
    if let Some(p) = g.overall_progress() {
        return format!("EdgeDrop \u{2014} transferring {}%", (p * 100.0) as u32);
    }
    let peers = g.tile_peers();
    let online = peers.iter().filter(|(k, _)| g.presence(k) == Presence::Online).count();
    match peers.len() {
        0 => "EdgeDrop \u{2014} no devices paired yet".into(),
        n => format!("EdgeDrop \u{2014} {online} of {n} devices online"),
    }
}

fn do_action(a: Action) {
    match a {
        Action::Show(p) if p.exists() => win::show_in_explorer(&p),
        Action::Show(_) => win::open_path(&PathBuf::from(&st().cfg.receive_dir)),
        Action::OpenUrl(u) => win::open_url(&u),
        Action::InstallUpdate => install_update(true),
        Action::OpenPanel => peek(5),
        Action::None => {}
    }
}

fn on_tray(lp: LPARAM) {
    match (lp.0 & 0xffff) as u32 {
        NIN_SELECT | 0x401 /* NIN_KEYSELECT */ => peek(5),
        WM_CONTEXTMENU => show_menu(cursor(), None, true),
        NIN_BALLOONUSERCLICK => {
            let a = ui(|u| std::mem::replace(&mut u.toast_action, Action::None));
            do_action(a);
        }
        _ => {}
    }
}

/// Work queued by other threads: notifications and clipboard text.
fn drain_events() {
    let (events, notify_on) = {
        let mut g = st();
        (std::mem::take(&mut g.events), g.cfg.notifications)
    };
    let (hwnd, tray_on, big) = ui(|u| (u.hwnd, u.tray, u.icon_big));
    for ev in events {
        match ev {
            state::UiEvent::Toast { title, body, action } => {
                if notify_on && tray_on {
                    tray::notify(hwnd, big, &title, &body);
                    ui(|u| u.toast_action = action);
                }
            }
            state::UiEvent::SetClipboard(t) => {
                if let Err(e) = clip::set_text(hwnd, &t) {
                    log!("setting the clipboard failed: {e}");
                }
            }
        }
    }
}

// ---------- timers & refresh ----------

fn on_timer(id: usize) {
    let hwnd = ui(|u| u.hwnd);
    match id {
        T_COLLAPSE => {
            let (busy_ui, hold, last) = ui(|u| (u.drag.is_some() || u.modal || u.moving.is_some(), u.hold_until, u.last_inside));
            if busy_ui || Instant::now() < hold {
                return;
            }
            let pt = cursor();
            let mut wr = RECT::default();
            unsafe {
                let _ = GetWindowRect(hwnd, &mut wr);
            }
            let inside = pt.x >= wr.left && pt.x < wr.right && pt.y >= wr.top && pt.y < wr.bottom;
            if inside {
                ui(|u| u.last_inside = Instant::now());
            } else if last.elapsed() > Duration::from_millis(300) {
                collapse();
            }
        }
        T_DWELL => {
            unsafe {
                let _ = KillTimer(Some(hwnd), T_DWELL);
            }
            ui(|u| u.dwell = false);
            let pt = cursor();
            let mut wr = RECT::default();
            unsafe {
                let _ = GetWindowRect(hwnd, &mut wr);
            }
            // A little slack: the strip is only a few pixels wide.
            if pt.x >= wr.left - 3 && pt.x < wr.right + 3 && pt.y >= wr.top && pt.y < wr.bottom {
                expand();
            }
        }
        T_FADE => {
            let done = ui(|u| {
                u.fade = u.fade.saturating_add(65);
                u.fade == 255
            });
            apply_alpha();
            if done {
                unsafe {
                    let _ = KillTimer(Some(hwnd), T_FADE);
                }
            }
        }
        T_FLASH => {
            unsafe {
                let _ = KillTimer(Some(hwnd), T_FLASH);
            }
            apply_alpha();
            invalidate();
        }
        T_PAIR => {
            if !pair::active() && invite::active().is_none() {
                unsafe {
                    let _ = KillTimer(Some(hwnd), T_PAIR);
                }
                apply_alpha();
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
    drain_events();
    let hwnd = ui(|u| u.hwnd);
    let (flash_left, pairing, tip) = {
        let g = st();
        (g.flash.and_then(|f| f.1.checked_duration_since(Instant::now())), g.pairing_active(), tray_tip(&g))
    };
    unsafe {
        if let Some(left) = flash_left {
            SetTimer(Some(hwnd), T_FLASH, left.as_millis() as u32 + 30, None);
        }
        if pairing || invite::active().is_some() {
            SetTimer(Some(hwnd), T_PAIR, 1000, None);
        }
    }
    let tray_on = ui(|u| u.tray);
    if tray_on && ui(|u| u.tip != tip) {
        tray::set_tip(hwnd, &tip);
        ui(|u| u.tip = tip);
    }
    replace_if_moved();
    apply_alpha();
    invalidate();
    maybe_auto_install();
}

/// WM_COPYDATA from another edgedrop.exe (Explorer "Send to", a second launch).
fn on_copydata(cds: &COPYDATASTRUCT) -> bool {
    match cds.dwData {
        COPY_SHOW => {
            peek(6);
            true
        }
        COPY_SEND => {
            if cds.lpData.is_null() || cds.cbData < 4 || cds.cbData > 4 * 1024 * 1024 {
                return false;
            }
            let words = unsafe { std::slice::from_raw_parts(cds.lpData as *const u16, cds.cbData as usize / 2) };
            let parts: Vec<String> = String::from_utf16_lossy(words).split('\0').filter(|s| !s.is_empty()).map(String::from).collect();
            let Some((target, paths)) = parts.split_first() else { return false };
            let Some(k) = st().cfg.find_peer(target).and_then(|p| p.key()) else { return false };
            if paths.is_empty() {
                return false;
            }
            send::start_send(k, Payload::Files(paths.iter().map(PathBuf::from).collect()));
            true
        }
        _ => false,
    }
}

fn window_title() -> String {
    format!("EdgeDrop {}", crate::util::instance_tag())
}

fn find_running() -> Option<HWND> {
    unsafe { FindWindowW(w!("EdgeDropStrip"), &HSTRING::from(window_title())).ok().filter(|h| !h.is_invalid()) }
}

fn copydata(kind: usize, payload: &[u16]) -> Option<bool> {
    let h = find_running()?;
    let cds = COPYDATASTRUCT { dwData: kind, cbData: (payload.len() * 2) as u32, lpData: payload.as_ptr() as *mut _ };
    let r = unsafe { SendMessageW(h, WM_COPYDATA, Some(WPARAM(0)), Some(LPARAM(&cds as *const _ as isize))) };
    Some(r.0 != 0)
}

/// Ask an already running EdgeDrop to send files (so progress shows on its strip).
/// None = not running; Some(false) = it didn't know that device.
pub fn send_via_running(target: &str, paths: &[PathBuf]) -> Option<bool> {
    let mut s = String::from(target);
    for p in paths {
        let abs = std::path::absolute(p).unwrap_or_else(|_| p.clone());
        s.push('\0');
        s.push_str(&abs.to_string_lossy());
    }
    s.push('\0');
    let w: Vec<u16> = s.encode_utf16().collect();
    copydata(COPY_SEND, &w)
}

/// A second launch: show the running instance's panel instead of silently doing nothing.
pub fn show_running() -> bool {
    copydata(COPY_SHOW, &[0]).is_some()
}

/// For --uninstall: close the running instance and wait for it to exit.
pub fn close_running() {
    let Some(h) = find_running() else { return };
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
        if pid != 0 {
            update::after_update(pid); // waits for it to exit
        }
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

fn make_fonts(dpi: u32) -> Fonts {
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
    Fonts { name: f(14.5, 600), small: f(12.0, 400), tiny: f(11.0, 400), big: f(30.0, 300), letter: f(13.0, 700) }
}

fn delete_fonts(f: Fonts) {
    for h in [f.name, f.small, f.tiny, f.big, f.letter] {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(h.0));
        }
    }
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
            WM_LBUTTONDOWN => {
                on_button_down(lp);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                if !end_move() {
                    on_click(lp);
                }
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                end_move();
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                on_right_click(lp);
                LRESULT(0)
            }
            WM_SETCURSOR if (lp.0 & 0xffff) as u32 == HTCLIENT => {
                if on_set_cursor() { LRESULT(1) } else { DefWindowProcW(hwnd, msg, wp, lp) }
            }
            WM_TIMER => {
                on_timer(wp.0);
                LRESULT(0)
            }
            WM_APP_REFRESH => {
                on_refresh();
                LRESULT(0)
            }
            WM_APP_TRAY => {
                on_tray(lp);
                LRESULT(0)
            }
            WM_COPYDATA => LRESULT(on_copydata(&*(lp.0 as *const COPYDATASTRUCT)) as isize),
            WM_APP_APPBAR => {
                if wp.0 as u32 == ABN_FULLSCREENAPP {
                    ui(|u| u.fs_hidden = lp.0 != 0);
                    place();
                }
                LRESULT(0)
            }
            WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
                let theme = st().cfg.theme;
                ui(|u| u.pal = palette(theme));
                place();
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_DPICHANGED => {
                let dpi = (wp.0 >> 16) as u32 & 0xffff;
                let fonts = make_fonts(dpi);
                let old = ui(|u| {
                    u.dpi = dpi;
                    std::mem::replace(&mut u.fonts, fonts)
                });
                delete_fonts(old);
                place();
                LRESULT(0)
            }
            WM_DESTROY => {
                let mut abd = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: hwnd, ..Default::default() };
                SHAppBarMessage(ABM_REMOVE, &mut abd);
                if ui(|u| u.tray) {
                    tray::remove(hwnd);
                }
                let _ = RevokeDragDrop(hwnd);
                PostQuitMessage(0);
                LRESULT(0)
            }
            m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
                register_appbar(hwnd); // Explorer restarted
                if ui(|u| std::mem::replace(&mut u.tray, false)) {
                    set_tray(true);
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

/// Run the strip. `notice` is shown once as a notification (e.g. "Updated to 0.3.0").
pub fn run(first_run: bool, notice: Option<(String, String)>) -> R<()> {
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
            &HSTRING::from(window_title()),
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
        let (theme, tray_on) = {
            let g = st();
            (g.cfg.theme, g.cfg.tray_icon)
        };
        let small = GetSystemMetrics(SM_CXSMICON).max(16) as u32;
        UI.with(|u| {
            *u.borrow_mut() = Some(Ui {
                hwnd,
                expanded: false,
                drag: None,
                hover: None,
                last_inside: Instant::now(),
                hold_until: Instant::now(),
                modal: false,
                fs_hidden: false,
                dpi,
                fonts: make_fonts(dpi),
                pal: palette(theme),
                dwell: false,
                fade: 255,
                moving: None,
                tray: false,
                icon_small: tray::make_icon(small),
                icon_big: tray::make_icon((small * 2).max(32)),
                toast_action: Action::None,
                tip: String::new(),
            })
        });
        state::set_hwnd(hwnd);
        let target: IDropTarget = StripDrop.into();
        RegisterDragDrop(hwnd, &target).map_err(err)?;
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);
        // Let the drag-and-drop and WM_COPYDATA from a non-elevated Explorer through if we run elevated.
        let _ = ChangeWindowMessageFilterEx(hwnd, WM_COPYDATA, MSGFLT_ALLOW, None);
        register_appbar(hwnd);
        // The scripted two-instance test (debug builds) runs without tray icons or toasts.
        let quiet = cfg!(debug_assertions) && std::env::var_os("EDGEDROP_TEST_AUTOPAIR").is_some();
        if tray_on && !quiet {
            set_tray(true);
        }
        place();

        if let Some((title, body)) = notice {
            st().toast(title, body, Action::OpenPanel);
        }
        on_refresh();

        if first_run && std::env::var_os("EDGEDROP_TEST_AUTOPAIR").is_none() {
            let side = if st().cfg.edge == Edge::Right { "right" } else { "left" };
            win::info(
                "EdgeDrop is running",
                &format!(
                    "Look for the thin strip on the {side} edge of your screen. It opens when you rest the mouse on it.\n\n\
                     \u{2022} Drag files (or text) onto a device to send them. No accept step.\n\
                     \u{2022} Or click a device to pick files, or right-click it to send the clipboard.\n\
                     \u{2022} Click \u{201c}+ Pair a device\u{201d} here and on your other PC to link them.\n\
                     \u{2022} Drag the panel's top bar to move it; \u{22ef} opens the settings."
                ),
            );
            peek(8);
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

    fn peer(name: &str, k: &Key) -> Peer {
        Peer { pubkey: hex(k), name: name.into(), addr: Some("127.0.0.1".into()), port: 1, updated_at: 1, ..Default::default() }
    }

    fn init_once(home: &std::path::Path, peers: Vec<Peer>) {
        // Keep this test's log lines out of the real %APPDATA%\EdgeDrop.
        unsafe { std::env::set_var("EDGEDROP_HOME", home) };
        let cfg = Config { device_name: "PC".into(), port: 1, receive_dir: home.to_string_lossy().into_owned(), peers, ..Config::default() };
        state::init(cfg, generate_secret());
    }

    #[test]
    fn dropping_on_a_tile_does_not_deadlock() {
        let home = std::env::temp_dir().join(format!("edgedrop-ui-{}", hex(&random::<6>())));
        let k = public_from_secret(&generate_secret());
        init_once(&home, vec![peer("Laptop", &k)]);
        st().cfg.peers = vec![peer("Laptop", &k)];

        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(drop_on_tile(0, Payload::Files(vec![PathBuf::from("Z:\\edgedrop-missing-file")])));
        });
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)),
            Ok(true),
            "drop_on_tile hung: the state lock must not be held across start_send"
        );
        assert!(!drop_on_tile(1, Payload::Files(vec![PathBuf::from("x")])), "tile 1 is the Pair tile, not a device");
        assert!(!drop_on_tile(0, Payload::Text(String::new())), "empty text is not sent");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn layout_grows_with_devices() {
        let mut g = Geo {
            strip: RECT::default(),
            panel: RECT::default(),
            tw: 100,
            th: 90,
            gap: 8,
            pad: 10,
            tiles_top: 40,
            head: RECT { left: 10, top: 5, right: 218, bottom: 35 },
            menu: RECT { left: 188, top: 8, right: 218, bottom: 32 },
            foot: RECT::default(),
            n: 1,
            radius: 14,
            s: 1.0,
        };
        // Only the pair tile: it spans both columns.
        assert_eq!(tile_rect(&g, 0), RECT { left: 10, top: 40, right: 218, bottom: 130 });
        g.n = 5;
        assert_eq!(tile_rect(&g, 3), RECT { left: 118, top: 138, right: 218, bottom: 228 });
        assert_eq!(tile_rect(&g, 4).top, 236, "third row");
        assert_eq!(hit_test(&g, 200, 20), Some(Hit::Menu));
        assert_eq!(hit_test(&g, 50, 20), Some(Hit::Header));
        assert_eq!(hit_test(&g, 50, 50), Some(Hit::Tile(0)));
        assert_eq!(hit_test(&g, 50, 133), None, "the gap between tiles");
    }

    #[test]
    fn copydata_send_resolves_device_by_name() {
        let home = std::env::temp_dir().join(format!("edgedrop-ui-{}", hex(&random::<6>())));
        let k = public_from_secret(&generate_secret());
        init_once(&home, vec![]);
        // Unknown device: refused.
        let msg: Vec<u16> = "Nobody\0C:\\x.txt\0".encode_utf16().collect();
        let cds = COPYDATASTRUCT { dwData: COPY_SEND, cbData: (msg.len() * 2) as u32, lpData: msg.as_ptr() as *mut _ };
        assert!(!on_copydata(&cds));
        assert_eq!(initial("laptop-7"), "L");
        assert_eq!(initial("  #2 desk"), "2");
        let _ = k;
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Renders the panel in several states to PNGs (run with --ignored, then look at them).
    #[test]
    #[ignore]
    fn render_previews() {
        use crate::state::{Outgoing, Speed};
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        let out = std::env::var("EDGEDROP_PREVIEW_DIR").map(PathBuf::from).unwrap_or_else(|_| std::env::temp_dir().join("edgedrop-preview"));
        let _ = std::fs::create_dir_all(&out);
        let home = out.join("home");
        let keys: Vec<Key> = (0..5).map(|_| public_from_secret(&generate_secret())).collect();
        init_once(&home, vec![]);
        let names = ["Laptop", "Office PC", "Living room", "Surface", "Gaming rig"];
        let shot = |file: &str, dpi: u32, pal: Pal, hover: Option<Hit>, drag: Option<DragKind>| {
            let fonts = make_fonts(dpi);
            let gm = geo(dpi);
            let (w, h) = (gm.panel.right - gm.panel.left, gm.panel.bottom - gm.panel.top);
            unsafe {
                let bmi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: w,
                        biHeight: -h,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
                let screen = GetDC(None);
                let dc = CreateCompatibleDC(Some(screen));
                let bmp = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
                let old = SelectObject(dc, HGDIOBJ(bmp.0));
                draw(dc, w, h, &View { expanded: true, hover, drag, dpi, fonts, pal });
                let _ = GdiFlush();
                let px = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
                for a in px.as_chunks_mut::<4>().0 {
                    a[3] = 255;
                }
                clip::save_png(&out.join(file), w as u32, h as u32, px).unwrap();
                SelectObject(dc, old);
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = DeleteDC(dc);
                ReleaseDC(None, screen);
            }
            delete_fonts(fonts);
        };
        let dark = palette(Theme::Dark);
        let light = palette(Theme::Light);

        shot("0-empty.png", 96, dark, Some(Hit::Tile(0)), None);
        {
            let mut g = st();
            g.cfg.peers = names.iter().zip(&keys).map(|(n, k)| peer(n, k)).collect();
            g.cfg.peers[3].last_seen = now_ms() - 3 * 3_600_000;
            g.set_presence(&keys[0], Presence::Online);
            g.set_presence(&keys[1], Presence::Online);
            g.set_presence(&keys[2], Presence::Online);
            g.set_presence(&keys[3], Presence::Offline);
            let mut o = Outgoing::new();
            o.total = 800 * 1024 * 1024;
            o.done = 300 * 1024 * 1024;
            o.label = "Holiday photos".into();
            o.speed = Speed::new(0);
            o.speed.rate = 42.0 * 1024.0 * 1024.0;
            g.outgoing.insert(keys[0], o);
            let mut f = Outgoing::new();
            f.state = XState::Failed("Offline (not found on the network)".into());
            f.ended = Some(Instant::now());
            f.retry = vec![Payload::Text("x".into())];
            g.outgoing.insert(keys[4], f);
            g.incoming.insert(1, state::Incoming { from: keys[2], done: 10, total: 40, count: 3, speed: Speed::new(0) });
            g.last_received = Some((PathBuf::from("C:\\Users\\me\\Downloads\\report.pdf"), "Office PC".into(), Instant::now()));
        }
        shot("1-dark.png", 96, dark, Some(Hit::Tile(1)), None);
        shot("2-light-drag.png", 96, light, Some(Hit::Tile(1)), Some(DragKind::Files(3)));
        shot("3-dark-150pct.png", 144, dark, Some(Hit::Menu), None);
        st().update = Upd::Ready(Staged {
            version: "0.3.0".into(),
            path: PathBuf::new(),
            sig: None,
            trusted: false,
            from: "Laptop".into(),
            install_when_idle: false,
        });
        shot("4-update.png", 96, light, None, None);
        {
            let mut g = st();
            g.update = Upd::Idle;
            g.outgoing.clear();
            g.incoming.clear();
            g.cfg.peers[1].kind = PeerKind::Person;
            g.cfg.peers[1].expires_at = now_ms() + 6 * 86_400_000 + 60_000;
            g.cfg.peers[3].kind = PeerKind::Person;
            g.cfg.peers[3].expires_at = now_ms() - 1000;
        }
        invite::preview_open(true);
        shot("5-invite.png", 96, dark, None, None);
        shot("6-expired-hover.png", 96, light, Some(Hit::Tile(3)), None);
        invite::preview_open(false);
        shot("7-joining.png", 96, dark, None, None);
        invite::cancel();
        println!("previews in {}", out.display());
    }
}
