//! The small dialogs EdgeDrop needs: a one-line text box, and folder/file pickers.

use std::path::PathBuf;

use std::cell::RefCell;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::Controls::{EM_LIMITTEXT, EM_SETSEL};
use windows::Win32::Graphics::Gdi::{
    COLOR_WINDOW, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, DEFAULT_CHARSET, DeleteObject, GetMonitorInfoW, HFONT, HGDIOBJ,
    MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, OUT_DEFAULT_PRECIS,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, IShellItem,
    SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

const ID_EDIT: i32 = 100;

thread_local! {
    static RESULT: RefCell<Option<Option<String>>> = const { RefCell::new(None) };
}

unsafe extern "system" fn input_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_COMMAND => {
                let id = (wp.0 & 0xffff) as i32;
                if id == IDOK.0 {
                    let edit = GetDlgItem(Some(hwnd), ID_EDIT).unwrap_or_default();
                    let mut buf = [0u16; 1024];
                    let n = GetWindowTextW(edit, &mut buf) as usize;
                    let text = String::from_utf16_lossy(&buf[..n]);
                    RESULT.with(|r| *r.borrow_mut() = Some(Some(text)));
                } else if id == IDCANCEL.0 {
                    RESULT.with(|r| *r.borrow_mut() = Some(None));
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                RESULT.with(|r| *r.borrow_mut() = Some(None));
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

fn ui_font(scale: f32) -> HFONT {
    unsafe {
        CreateFontW(
            -(15.0 * scale) as i32,
            0,
            0,
            0,
            400,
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
    }
}

/// Modal one-line text input (up to `max` characters). Returns None if cancelled.
pub fn input_box(title: &str, prompt: &str, initial: &str, max: usize) -> Option<String> {
    unsafe {
        let hinst = GetModuleHandleW(None).ok()?;
        let class = w!("EdgeDropInput");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(input_proc),
            hInstance: hinst.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH((COLOR_WINDOW.0 + 1) as usize as *mut _),
            ..Default::default()
        };
        RegisterClassExW(&wc); // fails harmlessly if already registered

        let scale = GetDpiForSystem() as f32 / 96.0;
        let px = |v: f32| (v * scale) as i32;
        let (w, h) = (px(if max > 64 { 520.0 } else { 380.0 }), px(150.0));
        let mon = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let wa = mi.rcWork;
        let (x, y) = (wa.left + (wa.right - wa.left - w) / 2, wa.top + (wa.bottom - wa.top - h) / 2);

        let dlg = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT,
            class,
            &HSTRING::from(title),
            WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .ok()?;
        let font = ui_font(scale);
        let mut rc = Default::default();
        let _ = GetClientRect(dlg, &mut rc);
        let cw = rc.right;
        let child = |cls: PCWSTR, text: &str, style: WINDOW_STYLE, ex: WINDOW_EX_STYLE, x, y, w, h, id: i32| {
            let c = CreateWindowExW(
                ex,
                cls,
                &HSTRING::from(text),
                WS_CHILD | WS_VISIBLE | style,
                x,
                y,
                w,
                h,
                Some(dlg),
                Some(HMENU(id as usize as *mut _)),
                Some(hinst.into()),
                None,
            )
            .unwrap_or_default();
            SendMessageW(c, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
            c
        };
        let m = px(12.0);
        child(w!("STATIC"), prompt, WINDOW_STYLE(0), WINDOW_EX_STYLE(0), m, m, cw - 2 * m, px(20.0), -1);
        let edit = child(
            w!("EDIT"),
            initial,
            WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            WS_EX_CLIENTEDGE,
            m,
            m + px(26.0),
            cw - 2 * m,
            px(26.0),
            ID_EDIT,
        );
        SendMessageW(edit, EM_LIMITTEXT, Some(WPARAM(max.min(1000))), None);
        let (bw, bh) = (px(84.0), px(28.0));
        let by = m + px(64.0);
        child(w!("BUTTON"), "OK", WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32), WINDOW_EX_STYLE(0), cw - m - 2 * bw - px(8.0), by, bw, bh, IDOK.0);
        child(w!("BUTTON"), "Cancel", WS_TABSTOP, WINDOW_EX_STYLE(0), cw - m - bw, by, bw, bh, IDCANCEL.0);

        let _ = SetForegroundWindow(dlg);
        let _ = SetFocus(Some(edit));
        SendMessageW(edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));

        RESULT.with(|r| *r.borrow_mut() = None);
        let mut msg = MSG::default();
        loop {
            if let Some(res) = RESULT.with(|r| r.borrow_mut().take()) {
                let _ = DestroyWindow(dlg);
                let _ = DeleteObject(HGDIOBJ(font.0));
                return res.map(|s| s.trim().to_string());
            }
            if GetMessageW(&mut msg, None, 0, 0).0 <= 0 {
                PostQuitMessage(0);
                let _ = DestroyWindow(dlg);
                return None;
            }
            if !IsDialogMessageW(dlg, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

/// Standard Windows folder picker.
pub fn pick_folder(owner: HWND, initial: &str) -> Option<String> {
    unsafe {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dlg.GetOptions().ok()?;
        dlg.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        let _ = dlg.SetTitle(w!("Where should EdgeDrop save received files?"));
        if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(initial), None) {
            let _ = dlg.SetFolder(&item);
        }
        dlg.Show(Some(owner)).ok()?;
        let item = dlg.GetResult().ok()?;
        let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s
    }
}

fn item_path(item: &IShellItem) -> Option<PathBuf> {
    unsafe {
        let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s.map(PathBuf::from)
    }
}

/// "Send files…": pick one or more files to send.
pub fn pick_files(owner: HWND, title: &str) -> Vec<PathBuf> {
    let run = || -> Option<Vec<PathBuf>> {
        unsafe {
            let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let opts = dlg.GetOptions().ok()?;
            dlg.SetOptions(opts | FOS_ALLOWMULTISELECT | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST).ok()?;
            let _ = dlg.SetTitle(&HSTRING::from(title));
            dlg.Show(Some(owner)).ok()?;
            let items = dlg.GetResults().ok()?;
            let n = items.GetCount().ok()?;
            Some((0..n).filter_map(|i| items.GetItemAt(i).ok().and_then(|it| item_path(&it))).collect())
        }
    };
    run().unwrap_or_default()
}

/// "Update from a file…": pick an edgedrop.exe.
pub fn pick_exe(owner: HWND) -> Option<PathBuf> {
    unsafe {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dlg.GetOptions().ok()?;
        dlg.SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST).ok()?;
        let _ = dlg.SetTitle(w!("Pick the new edgedrop.exe"));
        let spec = [
            COMDLG_FILTERSPEC { pszName: w!("EdgeDrop program"), pszSpec: w!("*.exe") },
            COMDLG_FILTERSPEC { pszName: w!("All files"), pszSpec: w!("*.*") },
        ];
        let _ = dlg.SetFileTypes(&spec);
        dlg.Show(Some(owner)).ok()?;
        item_path(&dlg.GetResult().ok()?)
    }
}
