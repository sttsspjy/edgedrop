//! Thin safe wrappers over the Win32 calls the non-UI code needs.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;

use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS, GetLastError, ERROR_ALREADY_EXISTS, HLOCAL, LocalFree};
use windows::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses,
    IP_ADAPTER_ADDRESSES_LH, NotifyAddrChange,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::ProcessStatus::K32EmptyWorkingSet;
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_DWORD, REG_SZ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegDeleteTreeW, RegGetValueW, RegSetKeyValueW,
};
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, GetCurrentThread, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling, SetProcessInformation, SetThreadInformation,
    THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE, ThreadPowerThrottling,
};
use windows::Win32::UI::Shell::{FOLDERID_Downloads, KNOWN_FOLDER_FLAG, SHGetKnownFolderPath, ShellExecuteW};
use windows::core::GUID;
use windows::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO, MessageBoxW,
    SW_SHOWNORMAL,
};
use windows::core::{HSTRING, PCWSTR, w};

use crate::util::wide;

/// Let CLI commands print to the console they were started from (this is a GUI program).
pub fn attach_console() {
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

pub fn info(title: &str, text: &str) {
    unsafe {
        MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(title), MB_OK | MB_ICONINFORMATION | MB_TOPMOST | MB_SETFOREGROUND);
    }
}

pub fn error(title: &str, text: &str) {
    unsafe {
        MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(title), MB_OK | MB_ICONERROR | MB_TOPMOST | MB_SETFOREGROUND);
    }
}

pub fn ask(title: &str, text: &str) -> bool {
    unsafe {
        MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(title), MB_YESNO | MB_ICONQUESTION | MB_TOPMOST | MB_SETFOREGROUND)
            == IDYES
    }
}

/// Returns false if another instance already runs with the same data directory.
pub fn single_instance(tag: &str) -> bool {
    let name = format!("Local\\EdgeDrop-{tag}");
    unsafe {
        match CreateMutexW(None, true, &HSTRING::from(name)) {
            // The handle is deliberately never closed: the mutex lives as long as the process.
            Ok(_handle) => GetLastError() != ERROR_ALREADY_EXISTS,
            Err(_) => true,
        }
    }
}

fn blob(b: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB { cbData: b.len() as u32, pbData: b.as_ptr() as *mut u8 }
}

unsafe fn take_blob(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    unsafe {
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(Some(HLOCAL(out.pbData as _)));
        v
    }
}

/// Encrypt with DPAPI (bound to the current Windows user).
pub fn protect(data: &[u8]) -> Option<Vec<u8>> {
    let input = blob(data);
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(&input, w!("EdgeDrop key"), None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).ok()?;
        Some(take_blob(out))
    }
}

pub fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
    let input = blob(data);
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).ok()?;
        Some(take_blob(out))
    }
}

pub fn downloads_dir() -> Option<String> {
    known_folder(&FOLDERID_Downloads).map(|p| p.to_string_lossy().into_owned())
}

pub fn known_folder(id: &GUID) -> Option<std::path::PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(id, KNOWN_FOLDER_FLAG(0), None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s.map(std::path::PathBuf::from)
    }
}

/// HKCU string value (the key is created if needed).
pub fn reg_set_str(subkey: &str, name: &str, value: &str) -> bool {
    let v = wide(value);
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(subkey),
            &HSTRING::from(name),
            REG_SZ.0,
            Some(v.as_ptr() as *const _),
            (v.len() * 2) as u32,
        ) == ERROR_SUCCESS
    }
}

pub fn reg_set_dword(subkey: &str, name: &str, value: u32) -> bool {
    unsafe {
        RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(subkey), &HSTRING::from(name), REG_DWORD.0, Some(&value as *const u32 as *const _), 4)
            == ERROR_SUCCESS
    }
}

pub fn reg_get_dword(subkey: &str, name: &str) -> Option<u32> {
    let mut v: u32 = 0;
    let mut len = 4u32;
    unsafe {
        (RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(subkey),
            &HSTRING::from(name),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut _),
            Some(&mut len),
        ) == ERROR_SUCCESS)
            .then_some(v)
    }
}

pub fn reg_delete_tree(subkey: &str) {
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(subkey));
    }
}

pub fn disk_free(dir: &Path) -> Option<u64> {
    let mut avail = 0u64;
    let wdir = wide(&dir.to_string_lossy());
    unsafe { GetDiskFreeSpaceExW(PCWSTR(wdir.as_ptr()), Some(&mut avail), None, None).ok()? };
    Some(avail)
}

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

pub fn autostart_enabled() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, w!("EdgeDrop"), RRF_RT_REG_SZ, None, None, None) == ERROR_SUCCESS }
}

pub fn set_autostart(on: bool) -> bool {
    match std::env::current_exe() {
        Ok(exe) => set_autostart_for(on, &exe),
        Err(_) => false,
    }
}

/// Start `exe` with Windows (or stop starting EdgeDrop with Windows).
pub fn set_autostart_for(on: bool, exe: &Path) -> bool {
    unsafe {
        if on {
            let val = wide(&format!("\"{}\"", exe.display()));
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                w!("EdgeDrop"),
                REG_SZ.0,
                Some(val.as_ptr() as *const _),
                (val.len() * 2) as u32,
            ) == ERROR_SUCCESS
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, w!("EdgeDrop")) == ERROR_SUCCESS
        }
    }
}

/// Open a web link in the default browser (https only).
pub fn open_url(url: &str) {
    if url.starts_with("https://") || url.starts_with("http://") {
        let w = wide(url);
        unsafe {
            ShellExecuteW(None, w!("open"), PCWSTR(w.as_ptr()), None, None, SW_SHOWNORMAL);
        }
    }
}

pub fn open_path(p: &Path) {
    let wp = wide(&p.to_string_lossy());
    unsafe {
        ShellExecuteW(None, w!("open"), PCWSTR(wp.as_ptr()), None, None, SW_SHOWNORMAL);
    }
}

pub fn show_in_explorer(p: &Path) {
    let args = wide(&format!("/select,\"{}\"", p.display()));
    unsafe {
        ShellExecuteW(None, w!("open"), w!("explorer.exe"), PCWSTR(args.as_ptr()), None, SW_SHOWNORMAL);
    }
}

/// Run the whole process in Windows "efficiency mode" (EcoQoS). Transfer threads opt back out.
pub fn process_eco_mode() {
    let st = PROCESS_POWER_THROTTLING_STATE {
        Version: 1,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    };
    unsafe {
        let _ = SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            &st as *const _ as *const _,
            std::mem::size_of_val(&st) as u32,
        );
    }
}

/// Full speed for the calling thread (used by transfer threads).
pub fn thread_full_speed() {
    let st = THREAD_POWER_THROTTLING_STATE {
        Version: 1,
        ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    unsafe {
        let _ = SetThreadInformation(
            GetCurrentThread(),
            ThreadPowerThrottling,
            &st as *const _ as *const _,
            std::mem::size_of_val(&st) as u32,
        );
    }
}

/// Give idle memory back to the OS (it is paged back in cheaply when needed).
pub fn trim_memory() {
    unsafe {
        let _ = K32EmptyWorkingSet(GetCurrentProcess());
    }
}

/// One IPv4 interface that is up: its address, prefix length and default gateway (if any).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Iface {
    pub ip: Ipv4Addr,
    pub prefix: u8,
    pub gateway: Option<Ipv4Addr>,
}

/// What the network adapters that are up currently have: IPv4 interfaces, and global IPv6
/// addresses (stable ones first, temporary "privacy" ones after them).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Addrs {
    pub v4: Vec<Iface>,
    pub v6: Vec<Ipv6Addr>,
}

unsafe fn sockaddr_ip(sa: *const SOCKADDR) -> Option<IpAddr> {
    unsafe {
        if sa.is_null() {
            return None;
        }
        if (*sa).sa_family == AF_INET {
            let sin = &*(sa as *const SOCKADDR_IN);
            Some(IpAddr::V4(Ipv4Addr::from(sin.sin_addr.S_un.S_addr.to_ne_bytes())))
        } else if (*sa).sa_family == AF_INET6 {
            let sin6 = &*(sa as *const SOCKADDR_IN6);
            Some(IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.u.Byte)))
        } else {
            None
        }
    }
}

pub fn local_addrs() -> Addrs {
    let mut out = Addrs::default();
    let mut temp_v6 = Vec::new();
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER | GAA_FLAG_INCLUDE_GATEWAYS;
    let mut size: u32 = 16 * 1024;
    let mut buf: Vec<u64> = Vec::new(); // u64 for alignment
    unsafe {
        for _ in 0..3 {
            buf.resize((size as usize).div_ceil(8), 0);
            let r = GetAdaptersAddresses(AF_UNSPEC.0 as u32, flags, None, Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH), &mut size);
            if r == ERROR_BUFFER_OVERFLOW.0 {
                continue;
            }
            if r != ERROR_SUCCESS.0 {
                return out;
            }
            let mut a = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
            while !a.is_null() {
                let ad = &*a;
                // 24 = IF_TYPE_SOFTWARE_LOOPBACK, 131 = IF_TYPE_TUNNEL (Teredo, 6to4...)
                if ad.OperStatus == IfOperStatusUp && ad.IfType != 24 && ad.IfType != 131 {
                    let mut gateway = None;
                    let mut g = ad.FirstGatewayAddress;
                    while !g.is_null() {
                        if let Some(IpAddr::V4(ip)) = sockaddr_ip((*g).Address.lpSockaddr) {
                            gateway.get_or_insert(ip);
                        }
                        g = (*g).Next;
                    }
                    let mut u = ad.FirstUnicastAddress;
                    while !u.is_null() {
                        let ua = &*u;
                        match sockaddr_ip(ua.Address.lpSockaddr) {
                            Some(IpAddr::V4(ip)) if !ip.is_link_local() && !ip.is_loopback() => {
                                out.v4.push(Iface { ip, prefix: ua.OnLinkPrefixLength.min(32), gateway });
                            }
                            // DadState 4 = preferred (usable); SuffixOrigin 4 = random (temporary address).
                            Some(IpAddr::V6(ip)) if crate::util::is_global_v6(&ip) && ua.DadState.0 == 4 => {
                                if ua.SuffixOrigin.0 == 4 { temp_v6.push(ip) } else { out.v6.push(ip) }
                            }
                            _ => {}
                        }
                        u = ua.Next;
                    }
                }
                a = ad.Next;
            }
            break;
        }
    }
    out.v6.extend(temp_v6);
    out.v6.dedup();
    out
}

/// Directed broadcast address of every IPv4 interface that is up, plus 255.255.255.255.
pub fn broadcast_addrs() -> Vec<Ipv4Addr> {
    let mut out = vec![Ipv4Addr::BROADCAST];
    for i in local_addrs().v4 {
        let plen = i.prefix as u32;
        if plen > 0 && plen < 31 {
            let mask: u32 = u32::MAX << (32 - plen);
            let b = Ipv4Addr::from(u32::from(i.ip) | !mask);
            if !out.contains(&b) {
                out.push(b);
            }
        }
    }
    out
}

/// Blocks until an IP address of this PC changes (joined another network, woke up, ...).
/// Costs nothing while it waits.
pub fn wait_for_address_change() {
    unsafe {
        if NotifyAddrChange(std::ptr::null_mut(), std::ptr::null()) != ERROR_SUCCESS.0 {
            // Not available: fall back to a slow poll so callers still loop sensibly.
            std::thread::sleep(std::time::Duration::from_secs(600));
        }
    }
}
