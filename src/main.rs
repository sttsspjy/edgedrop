#![windows_subsystem = "windows"]
//! EdgeDrop: a thin strip on the edge of the screen. Hover it, drop files on one of your
//! devices, and they land in that device's receive folder. No accept step, and invisible to
//! anything on the network that is not one of your paired devices.

mod art;
mod clip;
mod config;
mod dht;
mod dialogs;
mod inet;
mod invite;
mod net;
mod pair;
mod portmap;
mod proto;
mod recv;
mod send;
mod shell;
mod state;
mod tray;
mod ui;
mod update;
mod util;
mod win;

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use util::VERSION;

fn main() {
    util::init_log();
    let args: Vec<String> = std::env::args().collect();
    let arg = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
    let mut notice: Option<(String, String)> = None;
    match arg(1) {
        "--version" => {
            win::attach_console();
            println!("edgedrop {VERSION}");
            return;
        }
        "--send" => std::process::exit(cli_send(&args[2..])),
        "--ping" => {
            win::attach_console();
            std::process::exit(cli_ping(arg(2)))
        }
        "--check-update" => {
            win::attach_console();
            std::process::exit(cli_check_update())
        }
        "--net-check" => {
            win::attach_console();
            if config::config_path().exists()
                && let Ok((cfg, sk, _)) = config::load_or_create()
            {
                state::init(cfg, sk);
            }
            println!("{}", inet::net_check());
            return;
        }
        "--gen-release-key" => {
            win::attach_console();
            let (secret, public) = update::gen_key();
            println!("Public key  (save as release-key.pub in the repo):\n{public}\n");
            println!("Private key (store as the EDGEDROP_SIGNING_KEY secret; never commit it):\n{secret}");
            return;
        }
        "--sign-release" => {
            win::attach_console();
            std::process::exit(cli_sign(arg(2), arg(3)))
        }
        "--uninstall" => {
            if win::ask("Uninstall EdgeDrop", "Remove EdgeDrop from this PC?") {
                let data = win::ask("Uninstall EdgeDrop", "Also delete this device's settings and pairings?\n\nChoose No to keep them for a later reinstall.");
                ui::close_running();
                shell::uninstall(data);
            }
            return;
        }
        "--after-update" => {
            update::after_update(arg(2).parse().unwrap_or(0));
            let from = arg(3);
            log!("updated from {from} to {VERSION}");
            notice = Some(("EdgeDrop is up to date".into(), format!("Updated from {from} to {VERSION}.")));
        }
        "--installed" => update::after_update(arg(2).parse().unwrap_or(0)),
        _ => {}
    }

    // First start of a downloaded exe: offer to install it properly (per user, no admin).
    let fresh = !config::config_path().exists();
    if fresh && arg(1) != "--installed" && arg(1) != "--portable" && !shell::is_installed() && std::env::var_os("EDGEDROP_HOME").is_none() {
        let dir = shell::install_dir().map(|d| d.display().to_string()).unwrap_or_default();
        if win::ask(
            "Install EdgeDrop?",
            &format!(
                "Install EdgeDrop for your account?\n\n\
                 Yes: copy it to {dir}, add it to the Start menu and start it with Windows. It keeps itself up to date.\n\
                 No: just run it from where it is now."
            ),
        ) {
            match shell::install_and_launch() {
                Ok(()) => return,
                Err(e) => win::error("EdgeDrop", &format!("Installing failed: {e}\n\nEdgeDrop will run from here instead.")),
            }
        }
    }

    // One instance per data folder (EDGEDROP_HOME lets a second test instance run). Starting
    // it again shows the running one's panel instead of doing nothing.
    if !win::single_instance(&util::instance_tag()) {
        ui::show_running();
        return;
    }
    let (cfg, sk, first_run) = match config::load_or_create() {
        Ok(x) => x,
        Err(e) => {
            win::error("EdgeDrop", &e);
            return;
        }
    };
    state::init(cfg, sk);
    win::process_eco_mode();
    if let Err(e) = net::start() {
        win::error("EdgeDrop", &e);
        return;
    }
    if cfg!(debug_assertions) && std::env::var_os("EDGEDROP_TEST_PAIR_ON_START").is_some() {
        pair::start();
    }
    #[cfg(debug_assertions)]
    if let (Ok(mut code), Ok(role)) = (std::env::var("EDGEDROP_TEST_INVITE"), std::env::var("EDGEDROP_TEST_INVITE_AS")) {
        // Scripted two-instance test: "inviter-own", "inviter-person-<days>" or "joiner".
        // Code "auto": make one and leave it in the data folder for the script.
        if code == "auto" {
            code = invite::new_code();
            let _ = std::fs::write(util::app_dir().join("test-invite-code.txt"), &code);
        }
        let res = match role.strip_prefix("inviter-") {
            Some("own") => invite::create_with_code(&code, invite::Terms { kind: config::PeerKind::Own, lifetime_ms: 0 }).map(|_| ()),
            Some(p) => {
                let days: u64 = p.trim_start_matches("person-").parse().unwrap_or(0);
                invite::create_with_code(&code, invite::Terms { kind: config::PeerKind::Person, lifetime_ms: days * 86_400_000 }).map(|_| ())
            }
            None => invite::join(&code),
        };
        if let Err(e) = res {
            log!("test invite: {e}");
        }
    }
    if shell::is_installed() {
        net::spawn("register", shell::register_installed);
    }
    clip::clean_temp();
    update::start_background_checks();
    inet::start();
    log!("started {VERSION}, listening on port {}", state::st().cfg.port);
    if let Err(e) = ui::run(first_run, notice) {
        win::error("EdgeDrop", &format!("Could not start the strip: {e}"));
    }
    inet::shutdown();
    log!("quit");
}

fn cli_load(target: &str) -> util::R<util::Key> {
    if !config::config_path().exists() {
        return Err("EdgeDrop has not been set up on this PC yet".into());
    }
    let (cfg, sk, _) = config::load_or_create()?;
    state::init(cfg, sk);
    let g = state::st();
    g.cfg.find_peer(target).and_then(|p| p.key()).ok_or_else(|| format!("no paired device called \"{target}\""))
}

/// `edgedrop.exe --ping <device name>`: checks the connection, sends no files.
/// Prints and logs the result; exit code 0 if the device answered.
fn cli_ping(target: &str) -> i32 {
    let started = std::time::Instant::now();
    let res = cli_load(target).and_then(|pk| net::ping(&pk));
    let msg = match &res {
        Ok(()) => format!("ping {target}: OK in {} ms", started.elapsed().as_millis()),
        Err(e) => format!("ping {target}: FAILED: {e}"),
    };
    log!("cli: {msg}");
    println!("{msg}");
    if res.is_ok() { 0 } else { 1 }
}

/// `edgedrop.exe --send <device> <file or folder>...`
/// Used by the Explorer "Send to" entries and scripts. If EdgeDrop is running, the running
/// copy does the sending (with progress on the strip); otherwise it is sent from here.
/// Exit code 0 on success.
fn cli_send(args: &[String]) -> i32 {
    let run = || -> util::R<u64> {
        let (target, paths) = args.split_first().ok_or("usage: edgedrop --send <device> <paths...>")?;
        if paths.is_empty() {
            return Err("no files given".into());
        }
        let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
        match ui::send_via_running(target, &paths) {
            Some(true) => return Ok(0),
            Some(false) => return Err(format!("no paired device called \"{target}\"")),
            None => {}
        }
        let pk = cli_load(target)?;
        let entries = send::collect(&paths)?;
        let limit = state::st().cfg.max_file_gb * util::GB;
        if entries.iter().any(|e| e.size > limit) {
            return Err(format!("a file is over {} GB", limit / util::GB));
        }
        let mut sess = net::connect_peer(&pk)?;
        send::transfer(&mut sess, &entries, &AtomicBool::new(false), &mut |_| {})
    };
    match run() {
        Ok(n) => {
            log!("cli: sent {n} bytes");
            0
        }
        Err(e) => {
            log!("cli: send failed: {e}");
            win::attach_console();
            eprintln!("edgedrop: {e}");
            1
        }
    }
}

/// `edgedrop.exe --check-update`: what the update source offers (downloads nothing).
fn cli_check_update() -> i32 {
    if config::config_path().exists() && let Ok((cfg, sk, _)) = config::load_or_create() {
        state::init(cfg, sk);
    }
    match update::cli_check() {
        Ok(msg) => {
            println!("{msg}");
            0
        }
        Err(e) => {
            println!("update check failed: {e}");
            1
        }
    }
}

/// `edgedrop.exe --sign-release <exe> <version>`: writes <exe>.sig using $EDGEDROP_SIGNING_KEY.
fn cli_sign(exe: &str, version: &str) -> i32 {
    let res = (|| -> util::R<String> {
        if exe.is_empty() || update::parse_version(version).is_none() {
            return Err("usage: edgedrop --sign-release <exe> <version>".into());
        }
        let key = std::env::var("EDGEDROP_SIGNING_KEY").map_err(|_| "EDGEDROP_SIGNING_KEY is not set")?;
        let bytes = std::fs::read(exe).map_err(|e| format!("{exe}: {e}"))?;
        let sig = update::sign(&key, version, &bytes)?;
        std::fs::write(update::sig_path(std::path::Path::new(exe)), &sig).map_err(util::err)?;
        Ok(sig)
    })();
    match res {
        Ok(sig) => {
            println!("{sig}");
            0
        }
        Err(e) => {
            eprintln!("edgedrop: {e}");
            1
        }
    }
}
