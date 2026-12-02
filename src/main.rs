#![windows_subsystem = "windows"]
//! EdgeDrop: a thin strip on the edge of the screen. Hover it, drop files on one of your
//! devices, and they land in that device's receive folder. No accept step, and invisible to
//! anything on the network that is not one of your paired devices.

mod config;
mod dialogs;
mod net;
mod pair;
mod proto;
mod recv;
mod send;
mod state;
mod ui;
mod util;
mod win;

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

fn main() {
    util::init_log();
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("--send") => std::process::exit(cli_send(&args[2..])),
        Some("--ping") => std::process::exit(cli_ping(args.get(2).map(String::as_str).unwrap_or(""))),
        _ => {}
    }

    // One instance per data folder (EDGEDROP_HOME lets a second test instance run).
    let tag = util::hex(&util::mac(util::app_dir().to_string_lossy().as_bytes(), &[b"instance"])[..8]);
    if !win::single_instance(&tag) {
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
    log!("started, listening on port {}", state::st().cfg.port);
    if let Err(e) = ui::run(first_run) {
        win::error("EdgeDrop", &format!("Could not start the strip: {e}"));
    }
    log!("quit");
}

fn cli_load(target: &str) -> util::R<util::Key> {
    if !config::config_path().exists() {
        return Err("EdgeDrop has not been set up on this PC yet".into());
    }
    let (cfg, sk, _) = config::load_or_create()?;
    state::init(cfg, sk);
    let g = state::st();
    let t = target.to_lowercase();
    g.cfg
        .active_peers()
        .find(|p| p.label().to_lowercase() == t || p.name.to_lowercase() == t || p.pubkey.starts_with(&t))
        .and_then(|p| p.key())
        .ok_or_else(|| format!("no paired device called \"{target}\""))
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

/// `edgedrop.exe --send <device name> <file or folder>...`
/// Sends without the UI (handy for scripts or an Explorer "Send to" shortcut). Exit code 0 on success.
fn cli_send(args: &[String]) -> i32 {
    let run = || -> util::R<u64> {
        let (target, paths) = args.split_first().ok_or("usage: edgedrop --send <device> <paths...>")?;
        if paths.is_empty() {
            return Err("no files given".into());
        }
        let pk = cli_load(target)?;
        let entries = send::collect(&paths.iter().map(PathBuf::from).collect::<Vec<_>>())?;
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
            1
        }
    }
}
