//! Windows shell integration: installing for the current user (no admin rights, no installer),
//! the Start menu entry, "Apps & features" registration, and Explorer "Send to" shortcuts.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile};
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, FOLDERID_Programs, FOLDERID_SendTo, IShellLinkW, ShellLink};
use windows::core::{HSTRING, Interface};

use crate::state::st;
use crate::util::{self, R, VERSION, err};
use crate::{art, log, net, update, win};

const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\EdgeDrop";
const SEND_TO_PREFIX: &str = "EdgeDrop - ";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// %LOCALAPPDATA%\Programs\EdgeDrop: where per-user apps live (no admin rights needed).
pub fn install_dir() -> Option<PathBuf> {
    win::known_folder(&FOLDERID_LocalAppData).map(|d| d.join("Programs").join("EdgeDrop"))
}

pub fn installed_exe() -> Option<PathBuf> {
    install_dir().map(|d| d.join("edgedrop.exe"))
}

fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

/// Is this process the installed copy?
pub fn is_installed() -> bool {
    match (std::env::current_exe(), installed_exe()) {
        (Ok(me), Some(inst)) => same_path(&me, &inst),
        _ => false,
    }
}

/// Run `f` with COM initialised on this thread (for shortcut objects off the UI thread).
fn with_com<T>(f: impl FnOnce() -> T) -> T {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let out = f();
        if hr.is_ok() {
            CoUninitialize();
        }
        out
    }
}

/// The icon as an .ico file in the data folder, for shortcuts (always matches this build).
pub fn icon_file() -> PathBuf {
    let p = util::app_dir().join("edgedrop.ico");
    let ico = art::ico_file(art::ICO_SIZES);
    if std::fs::read(&p).map(|b| b != ico).unwrap_or(true) {
        let _ = std::fs::write(&p, ico);
    }
    p
}

fn create_shortcut(lnk: &Path, target: &Path, args: &str, description: &str) -> R<()> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(err)?;
        link.SetPath(&HSTRING::from(target.as_os_str())).map_err(err)?;
        link.SetArguments(&HSTRING::from(args)).map_err(err)?;
        link.SetDescription(&HSTRING::from(description)).map_err(err)?;
        if let Some(dir) = target.parent() {
            let _ = link.SetWorkingDirectory(&HSTRING::from(dir.as_os_str()));
        }
        let _ = link.SetIconLocation(&HSTRING::from(icon_file().as_os_str()), 0);
        let file: IPersistFile = link.cast().map_err(err)?;
        file.Save(&HSTRING::from(lnk.as_os_str()), true).map_err(err)
    }
}

fn start_menu_lnk() -> Option<PathBuf> {
    win::known_folder(&FOLDERID_Programs).map(|d| d.join("EdgeDrop.lnk"))
}

/// Start menu entry + "Apps & features" entry for the installed copy (kept current on start).
pub fn register_installed() {
    let Some(exe) = installed_exe() else { return };
    if let Some(lnk) = start_menu_lnk()
        && !lnk.exists()
            && let Err(e) = with_com(|| create_shortcut(&lnk, &exe, "", "Send files to your other devices")) {
                log!("start menu shortcut: {e}");
            }
    let size_kb = std::fs::metadata(&exe).map(|m| (m.len() / 1024) as u32).unwrap_or(0);
    let k = UNINSTALL_KEY;
    win::reg_set_str(k, "DisplayName", "EdgeDrop");
    win::reg_set_str(k, "DisplayVersion", VERSION);
    win::reg_set_str(k, "Publisher", "EdgeDrop");
    win::reg_set_str(k, "DisplayIcon", &format!("{},0", exe.display()));
    win::reg_set_str(k, "InstallLocation", &exe.parent().unwrap_or(&exe).display().to_string());
    win::reg_set_str(k, "UninstallString", &format!("\"{}\" --uninstall", exe.display()));
    win::reg_set_dword(k, "NoModify", 1);
    win::reg_set_dword(k, "NoRepair", 1);
    win::reg_set_dword(k, "EstimatedSize", size_kb);
}

/// Copy this exe into the install folder, register it, make it start with Windows, and
/// launch the installed copy (which waits for this process to exit). The caller then quits.
pub fn install_and_launch() -> R<()> {
    let dir = install_dir().ok_or("Can't find your local app data folder")?;
    std::fs::create_dir_all(&dir).map_err(err)?;
    let me = std::env::current_exe().map_err(err)?;
    let dst = dir.join("edgedrop.exe");
    if !same_path(&me, &dst) {
        std::fs::copy(&me, &dst).map_err(|e| format!("Can't copy EdgeDrop to {}: {e}", dir.display()))?;
        let sig = update::sig_path(&me);
        if sig.exists() {
            let _ = std::fs::copy(&sig, update::sig_path(&dst));
        }
    }
    register_installed();
    win::set_autostart_for(true, &dst);
    Command::new(&dst).arg("--installed").arg(std::process::id().to_string()).spawn().map_err(|e| format!("Can't start {}: {e}", dst.display()))?;
    log!("installed to {}", dst.display());
    Ok(())
}

/// Remove everything outside the data folder that EdgeDrop created. With `delete_data`, the
/// settings, pairings and log go too. Called after the running instance has quit.
pub fn uninstall(delete_data: bool) {
    with_com(|| sync_send_to_with(false, &[]));
    if let Some(l) = start_menu_lnk() {
        let _ = std::fs::remove_file(l);
    }
    win::set_autostart(false);
    win::reg_delete_tree(UNINSTALL_KEY);
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let (Some(dir), true) = (install_dir(), is_installed()) {
        dirs.push(dir);
    }
    if delete_data && std::env::var_os("EDGEDROP_HOME").is_none() {
        dirs.push(util::app_dir());
    }
    if !dirs.is_empty() {
        // Our own exe can't delete itself while running: let cmd do it a moment after we exit.
        let mut line = String::from("/c ping 127.0.0.1 -n 3 >nul");
        for d in &dirs {
            line.push_str(&format!(" & rmdir /s /q \"{}\"", d.display()));
        }
        let _ = Command::new("cmd.exe").raw_arg(line).creation_flags(CREATE_NO_WINDOW).spawn();
    }
    log!("uninstalled (data deleted: {delete_data})");
}

// ---------- Explorer "Send to" ----------

fn send_to_dir() -> Option<PathBuf> {
    win::known_folder(&FOLDERID_SendTo)
}

/// File-name-safe version of a device label.
fn lnk_name(label: &str) -> String {
    let clean: String = label.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c }).collect();
    format!("{SEND_TO_PREFIX}{}.lnk", clean.trim().trim_end_matches('.'))
}

/// Make the "EdgeDrop - <device>" entries match the paired devices (or remove them all).
fn sync_send_to_with(enabled: bool, devices: &[(String, String)]) {
    let Some(dir) = send_to_dir() else { return };
    let Ok(exe) = std::env::current_exe() else { return };
    let wanted: Vec<(String, String)> = if enabled { devices.iter().map(|(label, key)| (lnk_name(label), key.clone())).collect() } else { vec![] };
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with(SEND_TO_PREFIX) && name.ends_with(".lnk") && !wanted.iter().any(|w| w.0 == name) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    for (name, key) in wanted {
        let args = format!("--send {}", &key[..16.min(key.len())]);
        if let Err(e) = create_shortcut(&dir.join(&name), &exe, &args, "Send with EdgeDrop") {
            log!("send-to shortcut {name}: {e}");
        }
    }
}

/// Call after devices were paired, unpaired or renamed, or the setting changed.
pub fn peers_changed() {
    let (enabled, devices) = {
        let g = st();
        let d: Vec<(String, String)> = g.cfg.active_peers().map(|p| (p.label().to_string(), p.pubkey.clone())).collect();
        (g.cfg.send_to_menu, d)
    };
    // Nothing to do when the feature was never used.
    if !enabled && !send_to_dir().is_some_and(|d| has_our_shortcuts(&d)) {
        return;
    }
    net::spawn("send-to", move || with_com(|| sync_send_to_with(enabled, &devices)));
}

fn has_our_shortcuts(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .map(|rd| rd.flatten().any(|e| e.file_name().to_string_lossy().starts_with(SEND_TO_PREFIX)))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn send_to_names_are_file_safe() {
        assert_eq!(lnk_name("Laptop"), "EdgeDrop - Laptop.lnk");
        assert_eq!(lnk_name("A/B: C?"), "EdgeDrop - A_B_ C_.lnk");
        assert_eq!(lnk_name("dots..."), "EdgeDrop - dots.lnk");
    }
}
