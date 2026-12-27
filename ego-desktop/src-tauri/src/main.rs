#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[macro_use]
mod net;
mod app;
mod clock;
mod node_slot;
mod autostart;
mod offline_guard;
mod onetime;
mod adversary;
mod genesis;
mod invariants;
mod robustness;
mod rule_switch;
mod pool_chain;
mod proposal_cull;
mod claim_chain;
mod sale_chain;
mod game_chain;
mod game_wins;
mod beacon_chain;
mod tbls;
mod scale;
mod shielded;
mod shielded_chain;
mod market_chain;
mod escrow;
mod storage_proof;
mod coverage_proof;
mod device_location;
mod ui;
mod sideband;
mod sideband_spool;
mod sideband_lan;
mod bft_committee;
mod bls_agg;
mod block_heal;
mod blocks;
mod ecvrf;
mod chain_db;
mod drs;
mod history;
mod state_cert;
mod state_sync;
mod storage_pay;
mod contract_exec;
mod dao_chat;
mod dao_chain;
mod vault_chain;
mod hold_chain;
mod pq_chain;
mod pq_msg;
mod https_pq;
mod gateway;
mod router_v6;
mod account_record;
mod phone_mail;
mod push_alerts;
mod webrtc_gateway;
mod phone_storage;
mod phone_dao;
mod file_delete;
mod commands;
mod compute_admission;
mod config;
mod consensus_host;
mod desktop_entry;
mod email;
mod error;
mod l2;
mod ledger;
mod maintenance;
mod mdns_reset;
mod mempool;
mod p2p;
mod poc;
mod proof;
mod public_sites;
mod site_mirror;
mod site_copies;
mod site_db;
mod ego_browser;
mod eo_names;
mod eo_web;
mod phone_eo;
mod python_host;
mod rpc;
mod sandbox;
mod sharding;
mod tokenomics;
mod tls;
mod tm_live;
mod utils;

#[cfg(test)]
mod tests;

use tauri::{Manager, SystemTray, SystemTrayEvent, SystemTrayMenu, SystemTrayMenuItem};
use tauri::{CustomMenuItem, Menu, MenuItem, Submenu};

#[cfg(target_os = "windows")]
fn register_windows_notifications() {
    use std::os::windows::process::CommandExt;
    let aumid = crate::net::APP_ID;
    let key = format!(r"HKCU\SOFTWARE\Classes\AppUserModelId\{}", aumid);

    // WinRT toast notifications require a PNG for IconUri — .ico silently fails to render.
    // Try next to the exe first (production), fall back to src-tauri/icons/ (dev build).
    let icon_path = std::env::current_exe().ok()
        .and_then(|p| p.parent().map(|d| d.join("icons").join("icon.png")))
        .filter(|p| p.exists())
        .or_else(|| {
            let dev = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("icons")
                .join("icon.png");
            if dev.exists() { Some(dev) } else { None }
        })
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();

    // Register the AUMID so Windows trusts this process for toast notifications.
    // Must happen before Tauri's notification subsystem initialises.
    let _ = std::process::Command::new("reg")
        .args(["add", &key, "/v", "DisplayName", "/t", "REG_EXPAND_SZ", "/d", crate::net::APP_NAME, "/f"])
        .creation_flags(0x08000000)
        .output();

    if !icon_path.is_empty() {
        let _ = std::process::Command::new("reg")
            .args(["add", &key, "/v", "IconUri", "/t", "REG_EXPAND_SZ", "/d", &icon_path, "/f"])
            .creation_flags(0x08000000)
            .output();
    }

    // Create a Start Menu shortcut the first time the app runs on this machine.
    // Windows 10/11 requires either an installed shortcut or the registry key above;
    // having both guarantees notifications work without admin rights on any machine.
    let exe_path = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();

    if let Ok(appdata) = std::env::var("APPDATA") {
        let programs = format!(r"{}\Microsoft\Windows\Start Menu\Programs", appdata);
        let lnk = format!(r"{}\{}.lnk", programs, crate::net::APP_NAME);
        let old = format!(r"{}\Ego Desktop.lnk", programs);
        if !exe_path.is_empty() && !std::path::Path::new(&lnk).exists() {
            let script = format!(
                "$ws=New-Object -ComObject WScript.Shell;\
                 $s=$ws.CreateShortcut('{lnk}');\
                 $s.TargetPath='{exe}';\
                 $s.Description='{name}';\
                 $s.Save();\
                 if((Test-Path -LiteralPath '{old}') -and -not (Test-Path -LiteralPath $ws.CreateShortcut('{old}').TargetPath)){{\
                 Remove-Item -LiteralPath '{old}' -Force}}",
                name = crate::net::APP_NAME,
                old = old.replace('\'', "''"),
                lnk = lnk.replace('\'', "''"),
                exe = exe_path.replace('\'', "''"),
            );
            let _ = crate::utils::powershell()
                .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", &script])
                .creation_flags(0x08000000)
                .output();
        }
    }
}

/// Let Windows close the app when it needs to.
///
/// Installers close running programs through the Restart Manager, which asks each top
/// level window whether the session may end and then tells it that it is ending. The
/// only close path this app had hides the window to the tray, so the request was
/// ignored: the installer gave up with "unable to automatically close all requested
/// applications", and Windows shutdown and sign-out were held up the same way. The main
/// window now agrees to the question and exits cleanly when told the session is ending.
#[cfg(target_os = "windows")]
mod session_end {
    const WM_QUERYENDSESSION: u32 = 0x0011;
    const WM_ENDSESSION: u32 = 0x0016;
    const SUBCLASS_ID: usize = 0x4547_4F31;

    type SubclassProc = unsafe extern "system" fn(isize, u32, usize, isize, usize, usize) -> isize;

    #[link(name = "comctl32")]
    extern "system" {
        fn SetWindowSubclass(hwnd: isize, proc_: SubclassProc, id: usize, data: usize) -> i32;
        fn DefSubclassProc(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
    }

    unsafe extern "system" fn on_message(
        hwnd: isize, msg: u32, wparam: usize, lparam: isize, _id: usize, _data: usize,
    ) -> isize {
        match msg {
            WM_QUERYENDSESSION => 1,
            WM_ENDSESSION if wparam != 0 => {
                eprintln!("[Shutdown] Windows asked the app to close (installer or sign-out) — exiting");
                crate::python_host::stop_all();
                extern "system" { fn SetThreadExecutionState(es_flags: u32) -> u32; }
                SetThreadExecutionState(0x8000_0000);
                std::process::exit(0);
            }
            _ => DefSubclassProc(hwnd, msg, wparam, lparam),
        }
    }

    /// Must run on the thread that owns the window.
    pub fn install(hwnd: isize) {
        let ok = unsafe { SetWindowSubclass(hwnd, on_message, SUBCLASS_ID, 0) };
        if ok == 0 {
            eprintln!("[Shutdown] could not listen for session end; installers may not be able to close the app");
        }
    }
}

static INSTANCE_LOCK: once_cell::sync::OnceCell<std::net::TcpListener> =
    once_cell::sync::OnceCell::new();

/// End copies of this app left running from before an install.
///
/// Closing the window only hides the app to the tray, so an installer cannot shut it
/// down. After an update the old process keeps the single-instance lock, the new launch
/// asks it to show itself and exits, and the stale process, its files replaced beneath
/// it, never comes back: the app will not open until it is ended in Task Manager.
///
/// A copy counts as stale when it runs under this program's name but from a path that
/// is gone or differs (Windows cannot overwrite a running exe, so installers move it
/// aside), or when it started before this exe was written. A copy started after the
/// install is simply a second launch, and is left alone to be brought forward.
fn retire_stale_instances() -> usize {
    use sysinfo::System;
    let Ok(me) = std::env::current_exe() else { return 0 };
    let Some(my_name) = me.file_name().map(|n| n.to_string_lossy().to_lowercase()) else { return 0 };
    let my_path = std::fs::canonicalize(&me).unwrap_or_else(|_| me.clone());
    let written = std::fs::metadata(&me)
        .ok()
        .map(|m| {
            let at = |t: std::io::Result<std::time::SystemTime>| t.ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            at(m.modified()).max(at(m.created()))
        })
        .unwrap_or(0);
    let my_pid = sysinfo::get_current_pid().ok();

    let mut sys = System::new();
    sys.refresh_processes();
    let mut ended = 0;
    for (pid, proc_) in sys.processes() {
        if Some(*pid) == my_pid || proc_.name().to_lowercase() != my_name {
            continue;
        }
        let stale = match proc_.exe() {
            None => true,
            Some(path) => {
                let theirs = std::fs::canonicalize(path).ok();
                theirs.as_deref() != Some(my_path.as_path())
                    || proc_.start_time().saturating_add(2) < written
            }
        };
        if stale && proc_.kill() {
            eprintln!("[Startup] ended an older copy still running from before the install (pid {pid})");
            ended += 1;
        }
    }
    ended
}

static APP_HIDDEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn hide_main(window: &tauri::Window) {
    #[cfg(target_os = "macos")]
    {
        let _ = window.app_handle().hide();
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window.hide();
    }
    APP_HIDDEN.store(true, std::sync::atomic::Ordering::Relaxed);
    crate::commands::auth::invalidate_pin_cache();
    if crate::commands::auth::locks_when_hidden() {
        let _ = window.emit("ego://app-locked", ());
    }
}

fn show_main(window: &tauri::Window) {
    #[cfg(target_os = "macos")]
    {
        let _ = window.app_handle().show();
    }
    APP_HIDDEN.store(false, std::sync::atomic::Ordering::Relaxed);
    let _ = window.show();
    let _ = window.unminimize();
    let _ = window.set_focus();
}

const WINDOW_MIN_WIDTH: f64 = 900.0;
const WINDOW_MIN_HEIGHT: f64 = 605.0;

fn small_window_zoom(width: u32, height: u32, scale: f64) -> Option<f64> {
    if width == 0 || height == 0 || !(scale > 0.0) {
        return None;
    }
    let fit = (width as f64 / scale / WINDOW_MIN_WIDTH).min(height as f64 / scale / WINDOW_MIN_HEIGHT);
    Some(((fit * 100.0).floor() / 100.0).clamp(0.5, 1.0))
}

#[cfg(target_os = "linux")]
fn fit_small_window(window: &tauri::Window, size: tauri::PhysicalSize<u32>, scale: f64) {
    static APPLIED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let Some(zoom) = small_window_zoom(size.width, size.height, scale) else {
        return;
    };
    if APPLIED.swap(zoom.to_bits(), std::sync::atomic::Ordering::Relaxed) == zoom.to_bits() {
        return;
    }
    let _ = window.with_webview(move |webview| {
        use webkit2gtk::WebViewExt;
        webview.inner().set_zoom_level(zoom);
    });
}

#[cfg(not(target_os = "linux"))]
fn fit_small_window(_window: &tauri::Window, _size: tauri::PhysicalSize<u32>, _scale: f64) {}

fn acquire_single_instance_lock() -> bool {
    let port: u16 = std::env::var("EGO_LOCK_PORT")
        .ok().and_then(|v| v.parse().ok())
        .unwrap_or(crate::net::LOCK_PORT);
    let mut retired = false;
    // Retry for a few seconds: during a maintenance self-restart the new process
    // starts while the old one is still releasing the port.
    for attempt in 0..8 {
        if attempt == 1 && !retired {
            retired = true;
            if retire_stale_instances() > 0 {
                std::thread::sleep(std::time::Duration::from_millis(800));
            }
        }
        match std::net::TcpListener::bind(format!("127.0.0.1:{}", port)) {
            Ok(l) => {
                let _ = INSTANCE_LOCK.set(l);
                return true;
            }
            Err(_) if attempt < 7 => std::thread::sleep(std::time::Duration::from_millis(500)),
            Err(_) => {}
        }
    }
    // Another instance is running — poke it to show its window, then exit.
    let _ = std::net::TcpStream::connect(format!("127.0.0.1:{}", port));
    false
}

fn register_suspend_listeners() {
    #[cfg(target_os = "windows")]
    {
        unsafe extern "system" fn power_cb(
            _context: *const std::ffi::c_void,
            event: u32,
            _setting: *const std::ffi::c_void,
        ) -> u32 {
            const PBT_APMSUSPEND: u32 = 4;
            const PBT_APMRESUMESUSPEND: u32 = 7;
            const PBT_APMRESUMEAUTOMATIC: u32 = 18;
            match event {
                PBT_APMSUSPEND => crate::p2p::notify_power_event(true),
                PBT_APMRESUMESUSPEND | PBT_APMRESUMEAUTOMATIC => crate::p2p::notify_power_event(false),
                _ => {}
            }
            0
        }

        #[repr(C)]
        struct DeviceNotifySubscribeParameters {
            callback: unsafe extern "system" fn(*const std::ffi::c_void, u32, *const std::ffi::c_void) -> u32,
            context: *const std::ffi::c_void,
        }

        #[link(name = "powrprof")]
        extern "system" {
            fn PowerRegisterSuspendResumeNotification(
                flags: u32,
                recipient: *const std::ffi::c_void,
                registration_handle: *mut *mut std::ffi::c_void,
            ) -> u32;
        }

        const DEVICE_NOTIFY_CALLBACK: u32 = 2;
        let params = Box::leak(Box::new(DeviceNotifySubscribeParameters {
            callback: power_cb,
            context: std::ptr::null(),
        }));
        let mut handle: *mut std::ffi::c_void = std::ptr::null_mut();
        let rc = unsafe {
            PowerRegisterSuspendResumeNotification(
                DEVICE_NOTIFY_CALLBACK,
                params as *const _ as *const std::ffi::c_void,
                &mut handle,
            )
        };
        if rc == 0 {
            eprintln!("[Power] Suspend/resume notifications registered (Windows)");
        } else {
            eprintln!("[Power] Suspend notification registration failed ({rc}) — relying on clock-jump detection");
        }
    }

    #[cfg(target_os = "macos")]
    {
        use std::ffi::c_void;

        const K_IO_MESSAGE_CAN_SYSTEM_SLEEP: u32 = 0xE000_0270;
        const K_IO_MESSAGE_SYSTEM_WILL_SLEEP: u32 = 0xE000_0280;
        const K_IO_MESSAGE_SYSTEM_HAS_POWERED_ON: u32 = 0xE000_0300;

        static ROOT_PORT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

        #[link(name = "IOKit", kind = "framework")]
        extern "C" {
            fn IORegisterForSystemPower(
                refcon: *mut c_void,
                the_port_ref: *mut *mut c_void,
                callback: extern "C" fn(*mut c_void, u32, u32, *mut c_void),
                notifier: *mut u32,
            ) -> u32;
            fn IOAllowPowerChange(kernel_port: u32, notification_id: isize) -> i32;
            fn IONotificationPortGetRunLoopSource(notify: *mut c_void) -> *mut c_void;
        }

        #[link(name = "CoreFoundation", kind = "framework")]
        extern "C" {
            fn CFRunLoopGetCurrent() -> *mut c_void;
            fn CFRunLoopAddSource(rl: *mut c_void, source: *mut c_void, mode: *const c_void);
            fn CFRunLoopRun();
            static kCFRunLoopDefaultMode: *const c_void;
        }

        extern "C" fn power_cb(_refcon: *mut c_void, _service: u32, message_type: u32, argument: *mut c_void) {
            let port = ROOT_PORT.load(std::sync::atomic::Ordering::Relaxed);
            match message_type {
                K_IO_MESSAGE_SYSTEM_WILL_SLEEP => {
                    crate::p2p::notify_power_event(true);
                    unsafe { IOAllowPowerChange(port, argument as isize); }
                }
                K_IO_MESSAGE_CAN_SYSTEM_SLEEP => {
                    unsafe { IOAllowPowerChange(port, argument as isize); }
                }
                K_IO_MESSAGE_SYSTEM_HAS_POWERED_ON => {
                    crate::p2p::notify_power_event(false);
                }
                _ => {}
            }
        }

        std::thread::spawn(|| unsafe {
            let mut notify_port: *mut c_void = std::ptr::null_mut();
            let mut notifier: u32 = 0;
            let root_port = IORegisterForSystemPower(
                std::ptr::null_mut(),
                &mut notify_port,
                power_cb,
                &mut notifier,
            );
            if root_port == 0 {
                eprintln!("[Power] IORegisterForSystemPower failed — relying on clock-jump detection");
                return;
            }
            ROOT_PORT.store(root_port, std::sync::atomic::Ordering::Relaxed);
            let source = IONotificationPortGetRunLoopSource(notify_port);
            CFRunLoopAddSource(CFRunLoopGetCurrent(), source, kCFRunLoopDefaultMode);
            eprintln!("[Power] Suspend/resume notifications registered (macOS IOKit)");
            CFRunLoopRun();
        });
    }

    #[cfg(target_os = "linux")]
    {
        std::thread::spawn(|| loop {
            let child = std::process::Command::new("dbus-monitor")
                .args([
                    "--system",
                    "type='signal',interface='org.freedesktop.login1.Manager',member='PrepareForSleep'",
                ])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn();
            match child {
                Ok(mut c) => {
                    if let Some(out) = c.stdout.take() {
                        use std::io::{BufRead, BufReader};
                        eprintln!("[Power] Suspend/resume notifications registered (Linux logind)");
                        for line in BufReader::new(out).lines().map_while(Result::ok) {
                            let l = line.trim();
                            if l.starts_with("boolean") {
                                if l.ends_with("true") {
                                    crate::p2p::notify_power_event(true);
                                } else if l.ends_with("false") {
                                    crate::p2p::notify_power_event(false);
                                }
                            }
                        }
                    }
                    let _ = c.wait();
                    std::thread::sleep(std::time::Duration::from_secs(5));
                }
                Err(_) => {
                    eprintln!("[Power] dbus-monitor unavailable — relying on clock-jump detection");
                    return;
                }
            }
        });
    }
}

const SERVER_FLAGS: [&str; 2] = ["--server", "--headless"];

#[derive(Clone, Copy, PartialEq, Debug)]
enum CliCommand {
    Address,
    RecoveryPhrase,
    GenesisEntry,
    GenesisHash,
    ClaimAddress,
    TestnetSnapshot,
    Help,
}

fn wants_server(args: &[String]) -> bool {
    args.iter().any(|a| SERVER_FLAGS.contains(&a.as_str())) || std::env::var("EGO_HEADLESS").as_deref() == Ok("1")
}

fn cli_command(args: &[String]) -> Option<CliCommand> {
    args.iter().find_map(|a| match a.as_str() {
        "--address" => Some(CliCommand::Address),
        "--recovery-phrase" => Some(CliCommand::RecoveryPhrase),
        "--genesis-entry" => Some(CliCommand::GenesisEntry),
        "--genesis-hash" => Some(CliCommand::GenesisHash),
        "--claim-address" => Some(CliCommand::ClaimAddress),
        "--testnet-snapshot" => Some(CliCommand::TestnetSnapshot),
        "--help" | "-h" => Some(CliCommand::Help),
        _ => None,
    })
}

#[cfg(target_os = "windows")]
fn console_for_output() -> bool {
    extern "system" {
        fn AttachConsole(process_id: u32) -> i32;
        fn GetConsoleWindow() -> isize;
    }
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) != 0 || GetConsoleWindow() != 0 }
}

fn phrase_rows(words: &[String]) -> String {
    words
        .chunks(6)
        .enumerate()
        .map(|(row, chunk)| {
            chunk
                .iter()
                .enumerate()
                .map(|(i, w)| format!("{:>2}. {:<10}", row * 6 + i + 1, w))
                .collect::<Vec<_>>()
                .join(" ")
                .trim_end()
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn node_running_here() -> bool {
    let port: u16 = std::env::var("EGO_LOCK_PORT").ok().and_then(|v| v.parse().ok()).unwrap_or(crate::net::LOCK_PORT);
    std::net::TcpListener::bind(("127.0.0.1", port)).is_err()
}

fn run_cli(command: CliCommand) -> i32 {
    match command {
        CliCommand::Help => {
            println!("Ego Desktop {}", env!("CARGO_PKG_VERSION"));
            println!();
            println!("  (no options)        open the app with its window");
            println!("  --server            run the full node with no window, for servers and computers without a screen");
            println!("  --address           print this computer's wallet address");
            println!("  --recovery-phrase   print the 24 words that restore this computer's wallet");
            println!("  --genesis-entry     print this computer's line for the starting validator list");
            println!("  --genesis-hash TS KEYS VALIDATORS [SNAPSHOT]  print the genesis hash for a launch time and the genesis files");
            println!("  --testnet-snapshot  print every testnet balance, staked coins included, for the mainnet genesis");
            println!("  --claim-address     print the testnet addresses whose coins this mainnet wallet can claim");
            println!();
            println!("EGO_DATA_DIR sets the data folder. Press Ctrl+C to stop a node started with --server.");
            0
        }
        CliCommand::Address => {
            let address = crate::ledger::Ledger::load().address;
            if address.is_empty() {
                eprintln!("This computer has no Ego wallet yet. Start the node once with --server, or open Ego Desktop, to create one.");
                return 1;
            }
            println!("{address}");
            0
        }
        CliCommand::TestnetSnapshot => {
            if crate::net::is_mainnet() {
                eprintln!("Run --testnet-snapshot with the testnet build: it reads the testnet chain on this computer.");
                return 1;
            }
            let path = crate::ledger::base_data_dir().join("chain_rocksdb");
            match crate::chain_db::testnet_snapshot_at(&path) {
                Ok(r) => {
                    let total = crate::claim_chain::total_of(&r.snapshot);
                    for (addr, why, amount) in &r.left_out {
                        eprintln!("left out {addr} ({why}): {} EGOC", amount / 1_000_000);
                    }
                    eprintln!(
                        "Snapshot at block {} ({}): {} addresses, {} EGOC; staked principal {} EGOC, staking contract holds {} EGOC",
                        r.snapshot.height,
                        r.snapshot.block_hash,
                        r.snapshot.balances.len(),
                        total / 1_000_000,
                        r.staked_principal / 1_000_000,
                        r.staking_contract / 1_000_000,
                    );
                    for p in crate::claim_chain::snapshot_problems(&r.snapshot) {
                        eprintln!("problem: {p}");
                    }
                    println!("{}", serde_json::to_string_pretty(&r.snapshot).unwrap_or_default());
                    0
                }
                Err(e) => {
                    eprintln!("The testnet snapshot could not be taken: {e}");
                    1
                }
            }
        }
        CliCommand::ClaimAddress => {
            let address = crate::ledger::Ledger::load().address;
            let seed: Option<[u8; 32]> = crate::ledger::load_seed().ok().flatten().and_then(|s| s.get(..32).and_then(|b| b.try_into().ok()));
            let Some(kp) = seed.and_then(|s| ego_core::KeyPair::from_bytes(&s).ok()).filter(|_| !address.is_empty()) else {
                eprintln!("This computer has no Ego wallet yet. Start the node once with --server, or open Ego Desktop, to create one.");
                return 1;
            };
            let twins = crate::claim_chain::testnet_twins(
                &address,
                &hex::encode(kp.ed25519_public_key().as_bytes()),
                &hex::encode(&kp.dilithium_public_key().key_data),
            );
            if twins.is_empty() {
                eprintln!("This wallet's keys do not match its address, so it can claim no testnet coins.");
                return 1;
            }
            for t in twins {
                println!("{t}");
            }
            0
        }
        CliCommand::GenesisHash => {
            let args: Vec<String> = std::env::args().collect();
            let at = args.iter().position(|a| a == "--genesis-hash").unwrap_or(0);
            let ts = args.get(at + 1).and_then(|v| v.parse::<i64>().ok());
            let (Some(ts), Some(keys_path), Some(seats_path)) = (ts, args.get(at + 2), args.get(at + 3)) else {
                eprintln!("Usage: --genesis-hash <launch unix time> <genesis_mainnet.json> <genesis_validators_mainnet.json> [testnet_snapshot.json]");
                return 1;
            };
            let Some(keys) = std::fs::read_to_string(keys_path).ok().and_then(|s| serde_json::from_str::<crate::pool_chain::Keys>(&s).ok()) else {
                eprintln!("{keys_path} could not be read as the genesis keys file");
                return 1;
            };
            let Ok(raw) = std::fs::read_to_string(seats_path) else {
                eprintln!("{seats_path} could not be read");
                return 1;
            };
            let seats = crate::genesis::parse(&raw);
            let digest = match args.get(at + 4) {
                Some(path) => match std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str::<crate::claim_chain::Snapshot>(&s).ok()) {
                    Some(snap) => crate::claim_chain::digest_of(&snap),
                    None => {
                        eprintln!("{path} could not be read as a testnet snapshot");
                        return 1;
                    }
                },
                None => crate::claim_chain::digest(),
            };
            println!("{}", crate::pool_chain::genesis_hash_with(crate::net::CHAIN_ID, ts, &keys, &seats, &digest));
            0
        }
        CliCommand::GenesisEntry => match crate::genesis::local_entry() {
            Some(entry) => {
                println!("{}", serde_json::to_string(&entry).unwrap_or_default());
                0
            }
            None => {
                eprintln!("This computer has no Ego wallet yet. Start the node once with --server, or open Ego Desktop, to create one.");
                1
            }
        },
        CliCommand::RecoveryPhrase => {
            let ledger = crate::ledger::Ledger::load();
            if ledger.address.is_empty() {
                eprintln!("This computer has no Ego wallet yet. Start the node once with --server, or open Ego Desktop, to create one.");
                return 1;
            }
            let shown = if ledger.security_pin_hash.is_empty() {
                crate::commands::auth::recovery_info_without_pin()
            } else {
                if node_running_here() {
                    eprintln!("This wallet has a PIN, and checking a PIN needs the node's database. Stop the node first, then run this again.");
                    return 1;
                }
                eprint!("This wallet has a PIN. Type it and press Enter: ");
                let mut line = String::new();
                if std::io::stdin().read_line(&mut line).is_err() {
                    return 1;
                }
                tauri::async_runtime::block_on(crate::commands::auth::get_recovery_info(line.trim().to_string()))
            };
            match shown {
                Ok(info) => {
                    println!("Recovery phrase for {}\n", info.address);
                    println!("{}\n", phrase_rows(&info.recovery_phrase));
                    println!("Write these 24 words on paper, in order, and keep them somewhere safe.");
                    println!("Anyone who has them can take the coins in this wallet, and nobody can give them back to you if they are lost.");
                    0
                }
                Err(e) => {
                    eprintln!("The recovery phrase could not be shown: {e}");
                    1
                }
            }
        }
    }
}

fn server_main() {
    eprintln!("Ego Desktop {} server mode: the full node, with no window", env!("CARGO_PKG_VERSION"));
    eprintln!("Data folder: {}", crate::ledger::base_data_dir().display());

    crate::app::init_global_app_state(std::sync::Arc::new(crate::app::AppState::new()));
    let state = crate::app::global_app_state();
    match tauri::async_runtime::block_on(crate::commands::auth::open_wallet(&state, None)) {
        Ok(wallet) => {
            eprintln!("Wallet: {}", wallet.address);
            if wallet.is_new_wallet {
                eprintln!("This computer got a new wallet. Write down its 24 words now: in another terminal, run this program with --recovery-phrase.");
                eprintln!("Without them the wallet and everything it earns cannot be recovered.");
            }
        }
        Err(e) => {
            eprintln!("The wallet could not be opened: {e}");
            std::process::exit(1);
        }
    }

    crate::ledger::reconcile_stake_state();
    crate::chain_db::repair_finality_marker();
    start_node_services();

    let rpc_port: u16 = std::env::var("EGO_RPC_PORT").ok().and_then(|v| v.parse().ok()).unwrap_or(crate::net::RPC_PORT);
    eprintln!("Node running. RPC on port {rpc_port}. Press Ctrl+C to stop.");
    tauri::async_runtime::block_on(async {
        tokio::signal::ctrl_c().await.ok();
    });
    eprintln!("Shutting down");
}

fn start_node_services() {
    // Offline transaction transport, always available.
    //
    // Someone whose connection has just been cut is the last person able
    // to set an environment variable and restart, so this arms itself and
    // waits. Registering costs a directory and a two second poll of an
    // empty folder; a transaction is only ever handed to it when gossip
    // has nowhere to go, so a working connection never touches it.
    //
    // The spool is a directory inside the node's own data folder, so it
    // opens no path that a process could not already reach by writing to
    // the wallet directly, and everything arriving through it is validated
    // exactly as gossip is. Radio hardware still takes a deliberate act:
    // somebody has to run the bridge against the spool.
    //
    // EGO_SIDEBAND_SPOOL=0 turns it off.
    if std::env::var("EGO_SIDEBAND_SPOOL").as_deref() != Ok("0") {
        let spool = crate::sideband_spool::SpoolTransport::default_spool();
        eprintln!("[Sideband] spool at {}", spool.inbox().display());
        crate::sideband::register(Box::new(spool));

        // The link that needs nobody to set it up. Being cut off usually means the
        // router is up and the internet behind it is not, or everyone is on one
        // hotspot with no data — the machines can still reach each other, and a
        // broadcast needs no relay, no discovery and no configuration to arrive.
        match crate::sideband_lan::LanTransport::bind() {
            Ok(lan) => {
                eprintln!("[Sideband] local link on UDP {}", lan.port());
                crate::sideband::register(Box::new(lan));
            }
            Err(e) => eprintln!("[Sideband] local link unavailable: {e}"),
        }

        tauri::async_runtime::spawn(async move {
            loop {
                crate::sideband::poll_once(crate::ui::handle()).await;
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
        });
    }

    crate::commands::updates::spawn_update_notifier();
    crate::commands::updates::spawn_chain_anchor_watch();

    // Runtime freeze detector. A task on the async runtime bumps a counter every
    // second; this plain OS thread, which a frozen runtime cannot stop, reports when
    // the counter stops moving. Paired with the [Stall] slow step lines it names
    // whatever is holding the runtime.
    {
        use std::sync::atomic::{AtomicI64, Ordering};
        static HEARTBEAT: AtomicI64 = AtomicI64::new(0);
        let now_ms = || chrono::Utc::now().timestamp_millis();
        HEARTBEAT.store(now_ms(), Ordering::Relaxed);
        tauri::async_runtime::spawn(async move {
            loop {
                HEARTBEAT.store(chrono::Utc::now().timestamp_millis(), Ordering::Relaxed);
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        });
        std::thread::spawn(move || {
            let mut frozen_since: Option<i64> = None;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(500));
                let lag = now_ms() - HEARTBEAT.load(Ordering::Relaxed);
                match (lag >= 5_000, frozen_since) {
                    (true, None) => {
                        frozen_since = Some(now_ms() - lag);
                        eprintln!("[Stall] async runtime not responding ({} ms so far)", lag);
                    }
                    (false, Some(start)) => {
                        eprintln!("[Stall] async runtime was frozen for {:.1}s", (now_ms() - start) as f64 / 1000.0);
                        frozen_since = None;
                    }
                    _ => {}
                }
            }
        });
    }

    std::thread::spawn(|| {
        eprintln!("[Startup] RocksDB pre-warm thread started");
        let _ = crate::chain_db::get_db();
        eprintln!("[Startup] RocksDB pre-warm thread done");
    });

    std::thread::spawn(|| {
        eprintln!("[Startup] Seed+PQ cache thread started");
        crate::p2p::prime_ed25519_seed_cache();
        eprintln!("[Startup] Seed cache primed");
        crate::commands::auth::ensure_pq_cache();
        eprintln!("[Startup] PQ cache ready");
    });

    tauri::async_runtime::spawn(async {
        tokio::task::spawn_blocking(crate::poc::init_session_start)
            .await.ok();
    });

    tauri::async_runtime::spawn(crate::site_db::sync_loop());

    tauri::async_runtime::spawn(async move {
        use futures::FutureExt;
        let ran = std::panic::AssertUnwindSafe(crate::p2p::start_p2p_server(crate::ui::handle().cloned())).catch_unwind().await;
        if ran.is_err() {
            eprintln!("[P2P] networking stopped after an internal error; restarting Ego Desktop so the node reconnects");
            crate::ui::restart();
        }
    });

    tauri::async_runtime::spawn(async move {
        let my_endpoint = crate::p2p::wait_for_public_endpoint(60).await;

        if my_endpoint.contains("/p2p-circuit") {
            tracing::info!("Relay circuit confirmed: {}", my_endpoint);
        } else if !my_endpoint.is_empty() {
            tracing::warn!("Relay not confirmed in 20s — using: {}", my_endpoint);
        } else {
            tracing::warn!("No endpoint — check network");
        }

        tokio::task::spawn_blocking(|| {
            crate::chain_db::restore_in_memory_state_from_db();
            crate::genesis::announce_on_start();
            crate::shielded_chain::repair_pool_state();
            crate::sharding::load_agreed_shard_count_from_db();

            let my_addr = crate::ledger::Ledger::load().address;
            if !my_addr.is_empty() {
                crate::p2p::set_local_validator(&my_addr);
                tracing::info!("Registered local validator: {}", &my_addr[..my_addr.len().min(20)]);
            }
        }).await.ok();

        crate::p2p::fetch_and_cache_egoc_price().await;

        crate::p2p::sync_chain_from_peers().await;

        // Restore pending TXs after oracle sync so confirmed nonces are populated.
        tokio::task::spawn_blocking(|| crate::commands::tx_pending::restore_to_mempool()).await.ok();

        crate::p2p::broadcast_peer_announce(crate::ui::handle()).await;
        tracing::info!("Peer announce sent (endpoint: {})", my_endpoint);
        // Tell the network how much space we share, so every node's
        // "Network Storage Available" adds ours in.
        crate::p2p::broadcast_data_manifest().await;

        // Oracle-backed peer rendezvous: register our relayed endpoint and
        // dial peers the oracle knows about, so two NAT'd nodes behind one
        // relay actually connect (DHT discovery alone left them isolated at
        // "Active Nodes: 1" on separate solo chains). Re-run periodically so
        // a node that joins later is discovered and the relay circuit (which
        // may not be confirmed at first tick) is retried.
        crate::p2p::oracle_peer_discovery_tick().await;
        tokio::spawn(async {
            loop {
                tokio::time::sleep(crate::p2p::discovery_pause()).await;
                crate::p2p::oracle_peer_discovery_tick().await;
            }
        });

        // Publish this validator's address↔BLS binding on-chain so the
        // oracle/peers can stake-weight its QC votes. Retries periodically:
        // the fn skips itself once registered, and under emission v2 it
        // defers until the node has staked the floor — so a node that
        // stakes later still registers without a restart.
        tokio::spawn(async {
            tokio::time::sleep(std::time::Duration::from_secs(8)).await;
            loop {
                tokio::task::spawn_blocking(crate::p2p::maybe_emit_validator_registration).await.ok();
                tokio::task::spawn_blocking(crate::p2p::maybe_send_machine_bind).await.ok();
                tokio::task::spawn_blocking(crate::p2p::maybe_send_uptime_checkin).await.ok();
                tokio::task::spawn_blocking(crate::p2p::maybe_send_state_vote).await.ok();
                tokio::task::spawn_blocking(crate::p2p::maybe_send_hold_votes).await.ok();
                tokio::task::spawn_blocking(crate::p2p::maybe_send_testnet_claim).await.ok();
                tokio::time::sleep(std::time::Duration::from_secs(300)).await;
            }
        });

        tokio::spawn(async {
            tokio::time::sleep(std::time::Duration::from_secs(20)).await;
            loop {
                crate::commands::buy::tick().await;
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            }
        });

        tokio::spawn(async {
            tokio::time::sleep(std::time::Duration::from_secs(15)).await;
            loop {
                tokio::task::spawn_blocking(crate::p2p::maybe_send_ready).await.ok();
                tokio::time::sleep(std::time::Duration::from_secs(15)).await;
            }
        });

        tokio::spawn(async {
            tokio::time::sleep(std::time::Duration::from_secs(20)).await;
            loop {
                tokio::task::spawn_blocking(crate::p2p::beacon_tick).await.ok();
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            }
        });

        tokio::spawn(crate::p2p::run_state_sync_loop());

        crate::p2p::restore_dht_cache().await;

        crate::p2p::dht_publish_self(&{
            let l = crate::ledger::Ledger::load(); l.address
        }, &my_endpoint, "Ego Node").await;
        crate::p2p::dht_discover_peers().await;

        crate::p2p::dht_discover_relays().await;

        let peers = crate::p2p::get_live_peers();
        let ledger_addr = { let l = crate::ledger::Ledger::load(); l.address };
        crate::sharding::run_shard_startup(&ledger_addr, &my_endpoint, &peers, 0).await;
        crate::p2p::broadcast_shard_announce().await;
        tracing::info!("Shard announce sent");

        crate::p2p::dht_publish_shard_assignments(&ledger_addr, &my_endpoint).await;

        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        crate::p2p::sync_chain_from_peers().await;
        tracing::info!("Chain sync requested");

        crate::p2p::register_with_relay_as_ego_node().await;

        // PoSt check runs every 6 h — track iteration count (30s × 720 = 6h).
        const SNAPSHOT_EVERY_N_TICKS: u32 = 20;
        let mut loop_tick: u32 = 0;
        const POST_EVERY_N_TICKS: u32 = 720;  // 720 × 30s = 6 h
        // Once the network has enough independent nodes the RPC oracle
        // is no longer needed — pure P2P gossip takes over.
        const P2P_SELF_SUFFICIENT_PEERS: usize = 50;

        let mut last_tick_wall = std::time::SystemTime::now();

        // Stuck-detection: if our tip stops advancing while the oracle is
        // ahead, we're likely wedged on a hole in the oracle's block feed
        // (a block the paginated endpoint is missing). Force a snapshot jump.
        let mut last_seen_tip = crate::chain_db::latest_block_info().0;
        let mut tip_stuck_since = std::time::Instant::now();

        // Every network call below is bounded so one hung P2P/DHT/relay
        // request can never stall the loop for minutes. A stalled loop
        // used to trip the wall-clock "wake-from-sleep" heuristic, which
        // then fired an even more expensive re-sync — a runaway spiral
        // that left the node solo-forking instead of following the chain.
        macro_rules! bounded {
            ($secs:expr, $fut:expr) => {
                let step_started = std::time::Instant::now();
                let timed_out = tokio::time::timeout(std::time::Duration::from_secs($secs), $fut).await.is_err();
                let took = step_started.elapsed();
                if timed_out {
                    tracing::warn!("loop step timed out after {}s (skipping, will retry next tick): {}", $secs, stringify!($fut));
                }
                if took.as_millis() >= 2_000 {
                    eprintln!("[Stall] slow step ({:.1}s): {}", took.as_secs_f64(), stringify!($fut));
                }
            };
        }

        loop {
            for _ in 0..6 {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                if crate::p2p::ORACLE_GAP_FILL_NEEDED.swap(false, std::sync::atomic::Ordering::Relaxed) {
                    bounded!(20, crate::p2p::sync_chain_from_peers());
                }
            }
            loop_tick = loop_tick.wrapping_add(1);

            let now_wall = std::time::SystemTime::now();
            let wall_elapsed = now_wall.duration_since(last_tick_wall).unwrap_or_default().as_secs();
            last_tick_wall = now_wall;
            // Only treat a large gap as a genuine suspend/resume — with the
            // bounded calls below the loop can no longer drift past ~60s on
            // its own, so a gap this big really is a sleep/hibernate.
            if wall_elapsed > 120 {
                tracing::info!("Wake-from-sleep detected ({}s gap) — reconnecting P2P", wall_elapsed);

                bounded!(15, crate::p2p::sync_chain_from_peers());
                bounded!(15, crate::p2p::restore_dht_cache());
                bounded!(15, crate::p2p::dht_discover_peers());
                bounded!(15, crate::p2p::oracle_peer_discovery_tick());
                bounded!(15, crate::p2p::register_with_relay_as_ego_node());
                crate::p2p::touch_proposal_timestamp();
            }

            let _ = crate::p2p::ORACLE_GAP_FILL_NEEDED.swap(false, std::sync::atomic::Ordering::Relaxed);
            bounded!(15, crate::p2p::broadcast_peer_announce(crate::ui::handle()));
            // Re-announce our free space every ~2.5 min; peers drop
            // reports older than 30 min from the network total.
            if loop_tick % 5 == 0 {
                bounded!(15, crate::p2p::broadcast_data_manifest());
                // Repeat this week's deletes for nodes that were offline.
                bounded!(15, crate::file_delete::repeat_mine());
            }
            bounded!(15, crate::p2p::sync_chain_from_peers());
            bounded!(15, crate::p2p::dht_discover_relays());

            let cur_tip = crate::chain_db::latest_block_info().0;
            if cur_tip > last_seen_tip {
                last_seen_tip = cur_tip;
                tip_stuck_since = std::time::Instant::now();
            } else if tip_stuck_since.elapsed().as_secs() > 100 {
                bounded!(25, crate::p2p::request_snapshot_from_peers(cur_tip));
                last_seen_tip = crate::chain_db::latest_block_info().0;
                tip_stuck_since = std::time::Instant::now();
            }

            let my_addr = tokio::task::spawn_blocking(|| crate::ledger::Ledger::load().address)
                .await.unwrap_or_default();
            if !my_addr.is_empty() {
                bounded!(15, crate::commands::messenger::poll_relay_inbox(&my_addr, crate::ui::handle()));
            }

            bounded!(20, crate::commands::messenger::resend_pending_contact_requests());

            bounded!(10, crate::pq_msg::tick());

            bounded!(15, crate::p2p::fetch_and_cache_egoc_price());

            bounded!(15, crate::commands::outbox::flush_pending());

            bounded!(20, crate::p2p::check_file_replication());

            bounded!(15, crate::commands::compute::compute_node_heartbeat());

            if loop_tick % POST_EVERY_N_TICKS == 1 {
                bounded!(30, crate::proof::run_post_checks(crate::ui::handle()));
            }

            bounded!(30, crate::p2p::oracle_archive_tick());

            if loop_tick % SNAPSHOT_EVERY_N_TICKS == 3 {
                bounded!(90, crate::p2p::push_snapshot_to_oracle());
            }

            let shard_peers = crate::p2p::get_live_peers();
            let ledger_addr = tokio::task::spawn_blocking(|| crate::ledger::Ledger::load().address)
                .await.unwrap_or_default();
            let endpoint = crate::p2p::get_public_endpoint().await;
            bounded!(20, crate::sharding::run_shard_startup(&ledger_addr, &endpoint, &shard_peers, 0));
            bounded!(15, crate::p2p::broadcast_shard_announce());
            bounded!(15, crate::sharding::check_master_health(&ledger_addr, &endpoint, 0));

            bounded!(20, crate::p2p::push_shard_data_to_slaves());

            let ep3 = crate::p2p::get_public_endpoint().await;
            bounded!(15, crate::p2p::dht_publish_shard_assignments(&ledger_addr, &ep3));
            bounded!(15, crate::p2p::broadcast_vacancy_notices());
            bounded!(120, crate::p2p::history_tick());
            bounded!(60, crate::p2p::wallet_history_tick(false));
            bounded!(60, crate::commands::governance::dao_reveal_tick());
        }
    });

    tauri::async_runtime::spawn(async move {
        crate::commands::consensus::run_post_loop().await;
    });

    tauri::async_runtime::spawn(async move {
        crate::p2p::run_shard_rebalance_monitor().await;
    });

    tauri::async_runtime::spawn(async move {
        crate::mempool::run_batch_loop().await;
    });

    tauri::async_runtime::spawn(async move {
        crate::commands::coverage::run_background_coverage_loop().await;
    });

    tauri::async_runtime::spawn(async move {
        crate::rpc::start_rpc_server().await;
    });

    tauri::async_runtime::spawn(async move {
        let _ = crate::tls::ensure_tls_certs();
        crate::rpc::start_https_server().await;
    });

    tauri::async_runtime::spawn(crate::gateway::supervise());
    tauri::async_runtime::spawn(crate::public_sites::run());
    tauri::async_runtime::spawn(crate::eo_web::start());
    tauri::async_runtime::spawn(crate::account_record::run());
    tauri::async_runtime::spawn(crate::phone_mail::run_catch_up());
    tauri::async_runtime::spawn(crate::commands::storage::renew_loop());

    tauri::async_runtime::spawn(async move {
        crate::p2p::run_view_change_monitor().await;
    });

    tauri::async_runtime::spawn(async move {
        crate::p2p::run_solo_liveness_watchdog().await;
    });

    tauri::async_runtime::spawn(async move {
        crate::p2p::run_sync_status_watcher().await;
    });

    crate::contract_exec::start();
    crate::clock::start();

    tauri::async_runtime::spawn(async move {
        crate::p2p::run_power_event_loop().await;
    });

    tauri::async_runtime::spawn(async move {
        crate::p2p::run_porep_challenge_loop().await;
    });

    crate::maintenance::start_health_watchdog();
}

/// Default log filter, used when EGO_LOG is unset.
///
/// Must be one line with no whitespace between directives. EnvFilter discards a
/// directive it cannot parse without saying so, so a stray space silently turns
/// the rule off and the noise it was meant to suppress carries on. That is not a
/// hypothetical: it shipped that way once, and looked like a stale build.
const DEFAULT_LOG_FILTER: &str =
    "ego_desktop=info,warn,libp2p_gossipsub=error,libp2p_dcutr=error,libp2p_relay=error,rustls=error";

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn limit_malloc_arenas() {
    if std::env::var_os("MALLOC_ARENA_MAX").is_some() {
        return;
    }
    std::env::set_var("MALLOC_ARENA_MAX", "2");
    unsafe { libc::mallopt(libc::M_ARENA_MAX, 2) };
}

fn main() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    limit_malloc_arenas();
    let _ = rustls::crypto::CryptoProvider::install_default(crate::https_pq::provider());
    let args: Vec<String> = std::env::args().skip(1).collect();
    let server = wants_server(&args);
    let command = cli_command(&args);
    #[cfg(target_os = "windows")]
    let has_console = (server || command.is_some()) && console_for_output();
    crate::utils::open_file_limit();
    {
        use tracing_subscriber::{fmt, EnvFilter, prelude::*};
        // `libp2p_gossipsub=error` silences the noisy "Send Queue full" WARN that dumps
        // the entire message payload as a raw byte array — it's backpressure to a slow
        // (relayed) peer, not corruption, and gossip resends, so it's safe to quiet.
        // dcutr and the relay client warn on every hole-punch attempt they drop,
        // and a node connected to a few dozen peers through a relay drops them
        // constantly: "Dropping in-flight connect request because we are at
        // capacity". It is libp2p managing its own concurrency, the peers stay
        // reachable over the relay, and nothing is lost. But it emits faster
        // than anything else in the log, and a real consensus stall was sitting
        // underneath thousands of those lines, unreadable. Kept at error so a
        // genuine failure still surfaces.
        let filter = EnvFilter::try_from_env("EGO_LOG")
            .unwrap_or_else(|_| EnvFilter::new(DEFAULT_LOG_FILTER));
        tracing_subscriber::registry()
            .with(fmt::layer().with_target(false))
            .with(filter)
            .init();
    }
    if let Some(command) = command {
        std::process::exit(run_cli(command));
    }
    tracing::info!("Ego Desktop starting");

    // Windows WebView2 (Chromium) suspends compositing for occluded/minimized
    // windows to save power, and after long periods minimized can fail to
    // properly resume it on restore — the window redraws only partially
    // (title bar / corners) until something forces a repaint. Disabling
    // Chromium's native window occlusion detection avoids that suspension
    // in the first place. Must be set before the WebView2 environment is
    // created, so this has to happen this early in main().
    #[cfg(target_os = "windows")]
    {
        let extra_arg = "--disable-features=CalculateNativeWinOcclusion";
        let existing = std::env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS").unwrap_or_default();
        if !existing.contains("CalculateNativeWinOcclusion") {
            let combined = if existing.is_empty() {
                extra_arg.to_string()
            } else {
                format!("{existing} {extra_arg}")
            };
            std::env::set_var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS", combined);
        }
    }

    #[cfg(target_os = "windows")]
    if !(server && has_console) {
        start_file_log();
    }

    #[cfg(unix)]
    if unsafe { libc::isatty(2) } == 0 {
        start_file_log();
    }

    #[cfg(target_os = "windows")]
    if !server {
        register_windows_notifications();
    }

    maintenance::init_process_start();
    maintenance::start_power_source_watcher();

    #[cfg(target_os = "windows")]
    {
        // Keep the machine awake so storage/compute clients are never cut off by an idle
        // sleep. TWO mechanisms, because one alone is not enough on modern hardware:
        //   1. SetThreadExecutionState(ES_SYSTEM_REQUIRED): the classic API. Works on
        //      traditional S3 sleep but is IGNORED by Windows 11 "Modern Standby" (S0).
        //   2. PowerSetRequest(PowerRequestExecutionRequired): the Modern-Standby-aware
        //      power request that actually holds a Win11 laptop in the working state.
        // The display is deliberately allowed to turn off (no ES_DISPLAY_REQUIRED) — a
        // node behaves like a server: stay running, but don't waste power lighting a screen.
        extern "system" {
            fn SetThreadExecutionState(es_flags: u32) -> u32;
            fn PowerCreateRequest(context: *const ReasonContext) -> isize;
            fn PowerSetRequest(power_request: isize, request_type: u32) -> i32;
        }
        #[repr(C)]
        struct ReasonContext { version: u32, flags: u32, simple_reason_string: *const u16 }

        const ES_CONTINUOUS: u32        = 0x80000000;
        const ES_SYSTEM_REQUIRED: u32   = 0x00000001;
        const ES_AWAYMODE_REQUIRED: u32 = 0x00000040;
        const POWER_REQUEST_CONTEXT_SIMPLE_STRING: u32 = 0x00000001;
        const POWER_REQUEST_SYSTEM_REQUIRED: u32 = 1;
        const POWER_REQUEST_EXECUTION_REQUIRED: u32 = 3;

        let mut request_handle: isize = 0;
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_AWAYMODE_REQUIRED);

            let reason: Vec<u16> = "Ego node is serving storage and compute\0".encode_utf16().collect();
            let ctx = ReasonContext {
                version: 0,
                flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
                simple_reason_string: reason.as_ptr(),
            };
            let h = PowerCreateRequest(&ctx);
            if h != 0 && h != -1 {
                PowerSetRequest(h, POWER_REQUEST_SYSTEM_REQUIRED);
                PowerSetRequest(h, POWER_REQUEST_EXECUTION_REQUIRED);
                // Hold the request (never closed) and its reason string for the whole
                // process lifetime; the maintenance thread below sets/clears it as the
                // machine moves between AC and battery power.
                std::mem::forget(reason);
                request_handle = h;
            }
        }
        eprintln!("[Node] Sleep prevention active (Windows: execution-state + power-request)");

        // Re-assert periodically from a long-lived thread: returning from a forced sleep,
        // a fast-user-switch, or another app toggling power state can clear ES_CONTINUOUS.
        // On battery the lock is released instead, so an unplugged laptop can sleep
        // normally and the battery is not drained flat by the node.
        std::thread::spawn(move || {
            extern "system" {
                fn SetThreadExecutionState(es_flags: u32) -> u32;
                fn PowerSetRequest(power_request: isize, request_type: u32) -> i32;
                fn PowerClearRequest(power_request: isize, request_type: u32) -> i32;
            }
            let mut engaged = true;
            loop {
                std::thread::sleep(std::time::Duration::from_secs(50));
                let wanted = crate::maintenance::wake_lock_wanted();
                unsafe {
                    if wanted {
                        SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_AWAYMODE_REQUIRED);
                        if !engaged && request_handle != 0 {
                            PowerSetRequest(request_handle, POWER_REQUEST_SYSTEM_REQUIRED);
                            PowerSetRequest(request_handle, POWER_REQUEST_EXECUTION_REQUIRED);
                        }
                    } else if engaged {
                        SetThreadExecutionState(ES_CONTINUOUS);
                        if request_handle != 0 {
                            PowerClearRequest(request_handle, POWER_REQUEST_SYSTEM_REQUIRED);
                            PowerClearRequest(request_handle, POWER_REQUEST_EXECUTION_REQUIRED);
                        }
                    }
                }
                engaged = wanted;
            }
        });
    }

    #[cfg(target_os = "macos")]
    {
        // -i prevent idle sleep (works on battery too), -m prevent disk sleep, -s prevent
        // system sleep (AC only). Display is allowed to turn off (no -d) — server-like.
        // A watchdog re-launches caffeinate if it ever exits, so the wake lock survives a
        // forced sleep/wake or the helper being killed.
        std::thread::spawn(|| loop {
            if !crate::maintenance::wake_lock_wanted() {
                std::thread::sleep(std::time::Duration::from_secs(15));
                continue;
            }
            let child = std::process::Command::new("caffeinate")
                .args(["-i", "-m", "-s"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
            match child {
                Ok(mut c) => {
                    eprintln!("[Node] Sleep prevention active (macOS caffeinate)");
                    loop {
                        match c.try_wait() {
                            Ok(Some(_)) | Err(_) => break,
                            Ok(None) => {
                                if !crate::maintenance::wake_lock_wanted() {
                                    let _ = c.kill();
                                    let _ = c.wait();
                                    break;
                                }
                                std::thread::sleep(std::time::Duration::from_secs(5));
                            }
                        }
                    }
                }
                Err(e) => {
                    eprintln!("[Node] Sleep prevention unavailable: {e}");
                    return;
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(5));
        });
    }

    #[cfg(target_os = "linux")]
    {
        // systemd-inhibit blocks sleep + idle + lid-close for the whole node lifetime. A
        // watchdog re-launches it if it exits (e.g. killed on resume) so the lock persists.
        std::thread::spawn(|| {
            loop {
                if !crate::maintenance::wake_lock_wanted() {
                    std::thread::sleep(std::time::Duration::from_secs(15));
                    continue;
                }
                let child = std::process::Command::new("systemd-inhibit")
                    .args([
                        "--what=sleep:idle:handle-lid-switch",
                        "--who=Ego Desktop",
                        "--why=Node is sharing compute or storage",
                        "--mode=block",
                        "sleep", "infinity",
                    ])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn();
                match child {
                    Ok(mut c) => {
                        eprintln!("[Node] Sleep prevention active (Linux systemd-inhibit)");
                        loop {
                            match c.try_wait() {
                                Ok(Some(_)) | Err(_) => break,
                                Ok(None) => {
                                    if !crate::maintenance::wake_lock_wanted() {
                                        let _ = c.kill();
                                        let _ = c.wait();
                                        break;
                                    }
                                    std::thread::sleep(std::time::Duration::from_secs(5));
                                }
                            }
                        }
                        std::thread::sleep(std::time::Duration::from_secs(5));
                    }
                    Err(_) => {
                        // No systemd: best-effort screensaver poke loop so at least the
                        // session's idle timer keeps getting reset.
                        eprintln!("[Node] Sleep prevention: systemd-inhibit unavailable, using xdg-screensaver fallback");
                        loop {
                            if crate::maintenance::wake_lock_wanted() {
                                let _ = std::process::Command::new("xdg-screensaver")
                                    .args(["reset"])
                                    .stdout(std::process::Stdio::null())
                                    .stderr(std::process::Stdio::null())
                                    .status();
                            }
                            std::thread::sleep(std::time::Duration::from_secs(50));
                        }
                    }
                }
            }
        });
    }

    if !acquire_single_instance_lock() {
        if server {
            eprintln!("Ego Desktop is already running on this computer. Stop it first, then start the node with --server.");
            std::process::exit(1);
        }
        std::process::exit(0);
    }

    register_suspend_listeners();

    if server {
        server_main();
        return;
    }

    let quit = CustomMenuItem::new("quit".to_string(), "Quit");
    let hide = CustomMenuItem::new("hide".to_string(), "Hide");
    let show = CustomMenuItem::new("show".to_string(), "Show");
    let tray_menu = SystemTrayMenu::new()
        .add_item(show)
        .add_item(hide)
        .add_native_item(SystemTrayMenuItem::Separator)
        .add_item(quit);
    let tray = SystemTray::new().with_menu(tray_menu);
    // The menu bar draws a template icon from its alpha alone, so the opaque app
    // icon showed as a white square. tray.png is the EGO glyph on transparency.
    #[cfg(target_os = "macos")]
    let tray = tray.with_icon(tauri::Icon::Raw(include_bytes!("../icons/tray.png").to_vec()));

    let submenu = Submenu::new(
        "Ego Desktop",
        Menu::new()
            .add_native_item(MenuItem::About("Ego Desktop".to_string(), tauri::AboutMetadata::new()))
            .add_native_item(MenuItem::Separator)
            .add_native_item(MenuItem::Services)
            .add_native_item(MenuItem::Separator)
            .add_native_item(MenuItem::Hide)
            .add_native_item(MenuItem::HideOthers)
            .add_native_item(MenuItem::ShowAll)
            .add_native_item(MenuItem::Separator)
            .add_native_item(MenuItem::Quit),
    );
    let menu = Menu::new()
        .add_submenu(submenu)
        .add_submenu(Submenu::new("File",
            Menu::new().add_native_item(MenuItem::CloseWindow)))
        .add_submenu(Submenu::new("Edit",
            Menu::new()
                .add_native_item(MenuItem::Undo)
                .add_native_item(MenuItem::Redo)
                .add_native_item(MenuItem::Separator)
                .add_native_item(MenuItem::Cut)
                .add_native_item(MenuItem::Copy)
                .add_native_item(MenuItem::Paste)
                .add_native_item(MenuItem::SelectAll)))
        .add_submenu(Submenu::new("View",
            Menu::new().add_native_item(MenuItem::EnterFullScreen)))
        .add_submenu(Submenu::new("Window",
            Menu::new()
                .add_native_item(MenuItem::Minimize)
                .add_native_item(MenuItem::Zoom)));

    let shared_app_state = std::sync::Arc::new(app::AppState::new());
    crate::app::init_global_app_state(shared_app_state.clone());

    tauri::Builder::default()
        .manage((*shared_app_state).clone())
        .system_tray(tray)
        .menu(menu)

        .on_page_load(|window, payload| crate::ego_browser::page_load(&window, payload.url()))
        .on_window_event(|event| {
            if crate::ego_browser::is_tab(event.window().label()) {
                crate::ego_browser::window_event(&event);
                return;
            }
            if crate::ego_browser::is_prompt(event.window().label()) {
                crate::ego_browser::prompt_event(&event);
                return;
            }
            match event.event() {
                tauri::WindowEvent::CloseRequested { api, .. } => {
                    hide_main(event.window());
                    api.prevent_close();
                }
                tauri::WindowEvent::Resized(size) => {
                    let scale = event.window().scale_factor().unwrap_or(1.0);
                    fit_small_window(event.window(), *size, scale);
                }
                tauri::WindowEvent::ScaleFactorChanged { scale_factor, new_inner_size, .. } => {
                    fit_small_window(event.window(), *new_inner_size, *scale_factor);
                }
                tauri::WindowEvent::Focused(true) => {
                    use tauri::Manager;
                    APP_HIDDEN.store(false, std::sync::atomic::Ordering::Relaxed);
                    let win = event.window();
                    let app_handle = win.app_handle();
                    let state = app_handle.state::<app::AppState>();
                    let pending = state.pending_chat_address.lock().unwrap().clone();
                    if let Some((addr, set_at)) = pending {
                        // Only treat this focus as "the user clicked the toast" if it
                        // happened within a few seconds of the message arriving — a
                        // window focus long after (e.g. reopening the app hours later
                        // for something unrelated) must not force-navigate away from
                        // whatever the user actually meant to do.
                        const NOTIFICATION_CLICK_WINDOW_SECS: i64 = 15;
                        let now = chrono::Utc::now().timestamp();
                        if now - set_at <= NOTIFICATION_CLICK_WINDOW_SECS {
                            state.pending_chat_address.lock().unwrap().take();
                            // Ensure window is visible (may have been hidden to tray)
                            if !win.is_visible().unwrap_or(true) {
                                let _ = win.show();
                            }
                            let _ = win.emit("ego://open-chat", serde_json::json!({ "address": addr }));
                        }
                    }
                }
                _ => {}
            }
        })
        .on_system_tray_event(|app, event| match event {
            SystemTrayEvent::LeftClick { .. } => {
                let window = app.get_window("main").unwrap();
                // A minimized window still reports itself visible, so checking only
                // is_visible hid a minimized app instead of bringing it back, and the
                // next click showed it without restoring it: nothing appeared at all.
                let on_screen = !APP_HIDDEN.load(std::sync::atomic::Ordering::Relaxed)
                    && window.is_visible().unwrap_or(false)
                    && !window.is_minimized().unwrap_or(false);
                if on_screen {
                    hide_main(&window);
                } else {
                    show_main(&window);
                }
            }
            SystemTrayEvent::MenuItemClick { id, .. } => match id.as_str() {
                "quit" => {
                    crate::python_host::stop_all();
                    #[cfg(target_os = "windows")]
                    unsafe {
                        extern "system" { fn SetThreadExecutionState(esFlags: u32) -> u32; }
                        SetThreadExecutionState(0x80000000u32); // ES_CONTINUOUS only = release lock
                    }
                    std::process::exit(0);
                }
                "hide" => {
                    hide_main(&app.get_window("main").unwrap());
                }
                "show" => {
                    show_main(&app.get_window("main").unwrap());
                }
                _ => {}
            },
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            net::network_info,
            commands::auth::init_wallet,
            commands::auth::generate_keypair,
            commands::auth::import_keypair,
            commands::auth::get_address,
            commands::auth::list_wallets,
            commands::auth::create_wallet,
            commands::auth::import_wallet,
            commands::auth::switch_wallet,
            commands::auth::delete_wallet,
            commands::auth::rename_wallet,
            commands::auth::set_security_pin,
            commands::auth::verify_pin,
            commands::auth::pin_cache_status,
            commands::auth::reset_pin_with_recovery_phrase,
            commands::auth::get_password_status,
            commands::auth::set_password,
            commands::auth::verify_password,
            commands::auth::lock_app,
            commands::auth::get_auto_lock,
            commands::auth::set_auto_lock,
            commands::auth::password_cache_status,
            commands::auth::reset_password_with_recovery_phrase,
            commands::auth::get_recovery_info,
            commands::auth::get_pin_status,
            commands::auth::verify_biometric,
            commands::wallet::get_balance,
            commands::wallet::send_transaction,
            commands::pq_protect::pq_protection_status,
            commands::pq_protect::protect_wallet_pq,
            commands::credits::get_credits_balance,
            commands::credits::mint_credits,
            commands::credits::pay_credits,
            commands::wallet::send_transaction_with_pin,
            commands::wallet::send_transaction_with_password,
            commands::wallet::prepare_transaction,
            commands::wallet::commit_transaction,
            commands::wallet::get_reservation_connect_info,
            commands::wallet::terminate_reservation_early,
            commands::wallet::get_transaction_history,
            commands::wallet::get_reward_history,
            commands::wallet::get_tx_fee,
            commands::wallet::clear_pending_transactions,
            commands::storage::store_file,
            commands::storage::subscribe_storage_plan,
            commands::storage::get_storage_plan,
            commands::storage::set_storage_auto_renew,
            commands::storage::get_file_metadata,
            commands::storage::get_stored_files,
            commands::storage::get_egosafe_files,
            commands::storage::get_storage_metrics,
            commands::storage::configure_storage,
            commands::storage::get_available_drives,
            commands::storage::reset_storage,
            commands::sideband::sideband_status,
            commands::sideband::sideband_queue_tx,
            commands::shielded::shielded_status,
            commands::shielded::shielded_forget_note,
            commands::shielded::shielded_forget_spent,
            commands::shielded::shielded_scan_notes,
            commands::market::market_params,
            commands::market::market_offers,
            commands::market::market_offer,
            commands::market::market_quote,
            commands::market::market_trade,
            commands::market::market_my_trades,
            commands::market::market_my_cases,
            commands::market::market_my_offers,
            commands::market::market_profile,
            commands::market::market_leaderboard,
            commands::market::market_post_offer,
            commands::market::market_close_offer,
            commands::market::market_open_trade,
            commands::market::market_fund,
            commands::market::market_cancel,
            commands::market::market_mark_paid,
            commands::market::market_dispute,
            commands::market::market_freeze,
            commands::market::market_ready_assets,
            commands::market::market_reclaim,
            commands::market::market_feedback,
            commands::market::market_settle,
            commands::market::market_chat,
            commands::market::market_chat_read,
            commands::market::market_chat_unread,
            commands::market::market_chat_send,
            commands::market::market_escrow_status,
            commands::market::market_chain_address,
            commands::market::market_networks,
            commands::market::market_save_networks,
            commands::market::market_publish_arbiter,
            commands::shielded::shielded_cancel_withdrawal,
            commands::shielded::shielded_cancel_deposit,
            commands::shielded::shield_deposit,
            commands::shielded::shield_withdraw,
            commands::shielded::invariant_report,
            commands::storage::create_public_share,
            commands::storage::create_contact_share,
            commands::storage::import_secure_share,
            commands::storage::delete_stored_file,
            commands::storage::retrieve_file_preview,
            commands::storage::save_file_to_disk,
            commands::storage::download_stored_file,
            commands::storage::request_file_from_contact,
            commands::coverage::get_coverage_status,
            commands::coverage::get_poc_events,
            commands::coverage::get_network_peers,
            commands::earnings::get_earnings_data,
            commands::earnings::get_earn_guide,
            commands::earnings::get_hosted_storage,
            commands::earnings::submit_poc_event,
            commands::earnings::get_poc_score,
            commands::staking::get_staking_info,
            commands::staking::stake_coins,
            commands::staking::unstake_coins,
            commands::staking::get_consensus_health,
            commands::auth::pq_cache_ready,
            commands::auth::get_app_settings,
            commands::auth::save_app_settings,
            commands::explorer::get_network_stats,
            commands::explorer::get_state_stats,
            commands::explorer::get_egoc_price_usd,
            commands::explorer::get_network_capacity,
            commands::explorer::get_p2p_status,
            commands::explorer::get_blocks,
            commands::explorer::get_all_transactions,
            commands::explorer::get_activity,
            commands::totp::totp_status,
            commands::totp::totp_begin_setup,
            commands::totp::totp_confirm_setup,
            commands::totp::totp_disable,
            commands::totp::confirm_status,
            commands::totp::authorize_action,
            commands::explorer::get_block_info,
            commands::explorer::get_transaction_info,
            commands::explorer::get_file_events,
            commands::explorer::get_base_fee,
            commands::explorer::get_supply_info,
            commands::explorer::set_log_level,
            commands::notifications::import_shared_file,
            commands::messenger::get_my_contact_bundle,
            commands::messenger::revoke_contact_bundle,
            commands::messenger::import_contact,
            commands::messenger::approve_contact_request,
            commands::messenger::decline_contact_request,
            commands::messenger::get_contacts,
            commands::messenger::send_message,
            commands::messenger::receive_message,
            commands::messenger::get_messages,
            commands::messenger::mark_messages_read,
            commands::messenger::get_unread_count,
            commands::messenger::delete_contact,
            commands::messenger::rename_contact,
            commands::messenger::delete_message_for_everyone,
            commands::messenger::clear_conversation,
            commands::messenger::block_contact,
            commands::messenger::unblock_contact,
            commands::messenger::get_blocked_contacts,
            commands::messenger::get_display_name,
            commands::messenger::set_display_name,
            commands::messenger::get_my_avatar,
            commands::messenger::set_my_avatar,
            commands::wallet::create_ramp_session,
            commands::updates::check_for_update,
            commands::wallet::get_presale_config,
            commands::messenger::clear_messages,
            commands::messenger::delete_message,
            commands::messenger::react_to_message,
            commands::messenger::edit_message,
            commands::storage::open_file,
            commands::consensus::get_porep_status,
            commands::consensus::respond_to_challenges,
            commands::consensus::prove_stored_files,
            commands::consensus::get_post_score,
            commands::consensus::get_combined_drs,
            commands::consensus::get_chain_drs,
            commands::consensus::resync_chain,
            commands::consensus::get_tokenomics,
            commands::consensus::get_holders,
            commands::contracts::compile_urego,
            commands::contracts::deploy_contract,
            commands::contracts::preview_contract_deploy,
            commands::contracts::call_contract,
            commands::contracts::query_contract,
            commands::contracts::get_contract_state,
            commands::contracts::get_contract,
            commands::contracts::list_deployed_contracts,
            commands::contracts::get_contract_activity,
            commands::contracts::get_contract_events,
            commands::rollup::get_rollup_status,
            commands::rollup::get_shard_stats,
            commands::rollup::get_shard_map_status,
            commands::wallet::query_remote_node,
            commands::wallet::fetch_swap_rates,
            commands::wallet::changenow_estimate,
            commands::wallet::changenow_create_exchange,
            commands::wallet::changenow_get_status,
            commands::wallet::presale_create_iou,
            commands::wallet::presale_verify_iou,
            commands::wallet::presale_list_iou,
            commands::buy::buy_config,
            commands::buy::buy_card,
            commands::buy::buy_crypto,
            commands::buy::buy_check,
            commands::buy::buy_list,
            commands::game::game_day,
            commands::game::game_solve,
            commands::game::game_top,
            commands::game::game_hop_start,
            commands::game::game_hop_finish,
            commands::game::game_hop_top,
            commands::game::game_chain_view,
            commands::game::game_send_wins,
            commands::wallet::presale_info,
            commands::wallet::presale_stripe_checkout,
            commands::wallet::presale_stripe_verify,
            commands::wallet::presale_stripe_create_iou,
            commands::multichain::get_external_addresses,
            commands::multichain::fetch_chain_balance,
            commands::multichain::fetch_chain_transactions,
            commands::multichain::lookup_token_info,
            commands::multichain::add_custom_token,
            commands::multichain::get_custom_tokens,
            commands::multichain::remove_custom_token,
            commands::multichain::send_external_tx,
            commands::multichain::estimate_external_fee,
            commands::multichain::fetch_coin_chart,
            commands::multichain::fetch_single_price,
            commands::multichain::fetch_eur_usd_rate,
            commands::multichain::fetch_coin_candles,
            commands::multichain::request_ext_tx_code,
            commands::multichain::confirm_ext_tx,
            commands::ai::ask_ego_ai,
            commands::ai::save_ai_key,
            commands::ai::get_ai_key_status,
            commands::auth::get_mainnet_address,
            commands::light_client::get_block_headers,
            commands::light_client::get_tx_proof,
            commands::light_client::verify_tx_proof,
            commands::light_client::request_headers_from_peer,
            commands::light_client::get_account_proof,
            commands::governance::submit_governance_vote,
            commands::governance::get_governance_proposals,
            commands::governance::is_feature_active,
            commands::governance::create_dao_proposal,
            commands::holds::get_holds,
            commands::pools::get_pools,
            commands::pools::pool_grant,
            commands::pools::pool_cancel,
            commands::pools::pool_pause,
            commands::pools::pool_rekey,
            commands::phone_access::get_phone_access,
            commands::phone_access::allow_phone_access,
            commands::holds::hold_request,
            commands::holds::hold_vote,
            commands::holds::hold_appeal,
            commands::holds::hold_open_return,
            commands::governance::delete_dao_proposal,
            commands::governance::get_dao_proposals,
            commands::governance::get_dao_proposal,
            commands::governance::cast_stake_vote,
            commands::governance::grade_knowledge_test,
            commands::governance::cast_knowledge_vote,
            commands::governance::get_proposal_results,
            commands::governance::vote_ban_proposer,
            commands::governance::get_ban_status,
            commands::dao_chat::dao_chat_feed,
            commands::dao_chat::dao_chat_post,
            commands::dao_chat::dao_chat_set_name,
            commands::dao_chat::dao_chat_vote,
            commands::dao_chat::dao_chat_edit,
            commands::dao_chat::dao_chat_delete,
            commands::dao_chat::dao_chat_sync,
            commands::gateway::gateway_status,
            commands::governance::get_proposal_rate_limit,
            commands::governance::get_safu_fund,
            commands::hosting::deploy_site,
            commands::hosting::deploy_site_begin,
            commands::hosting::deploy_site_file,
            commands::hosting::deploy_site_text,
            commands::hosting::finalize_deploy,
            commands::hosting::get_hosted_sites,
            commands::hosting::undeploy_site,
            commands::hosting::set_custom_domain,
            commands::hosting::hosting_heartbeat,
            commands::hosting::get_hosting_nodes,
            commands::hosting::check_domain_available,
            commands::hosting::check_domain_status,
            commands::hosting::public_sites_status,
            commands::hosting::public_sites_refresh,
            commands::hosting::get_hosting_plans,
            commands::hosting::get_my_hosting_plan,
            commands::hosting::purchase_hosting_plan,
            commands::hosting::cancel_hosting_plan,
            commands::hosting::hosting_change_info,
            commands::hosting::get_hosting_access,
            commands::hosting::setup_eo_certificates,
            commands::hosting::open_in_browser,
            commands::eo_name::eo_name_info,
            commands::eo_name::my_eo_names,
            commands::eo_name::eo_db_usage,
            commands::eo_name::site_copies,
            commands::eo_name::eo_site_url,
            commands::eo_name::eo_sharing,
            commands::eo_name::set_eo_sharing,
            ego_browser::open_ego_browser,
            ego_browser::ego_browser_prompt,
            ego_browser::ego_browser_prompt_ready,
            ego_browser::ego_browser_answer,
            commands::eo_name::register_eo_name,
            commands::eo_name::give_eo_name,
            commands::hosting::approve_python_site,
            commands::hosting::revoke_python_trust,
            commands::auth::export_wallet_backup,
            commands::auth::import_wallet_backup,
            commands::compute::detect_hardware,
            commands::compute::configure_compute_node,
            commands::compute::get_compute_status,
            commands::compute::get_compute_nodes,
            commands::compute::post_compute_job,
            commands::compute::cancel_compute_job,
            commands::compute::get_compute_jobs,
            commands::compute::accept_compute_job,
            commands::compute::complete_compute_job,
            commands::compute::get_compute_earnings,
            commands::compute::compute_node_heartbeat,
            commands::compute::post_capacity_offer,
            commands::compute::cancel_capacity_offer,
            commands::compute::get_capacity_offers,
            commands::compute::book_reservation,
            commands::compute::start_rental,
            commands::compute::send_reservation_heartbeat,
            commands::compute::get_reservations,
            commands::compute::terminate_reservation,
            commands::compute::provider_terminate_reservation,
            commands::compute::open_ssh_terminal,
            commands::compute::run_remote_command,
            commands::compute::run_remote_intent,
            commands::compute::upload_to_rental,
            commands::compute::upload_folder_to_rental,
            commands::compute::list_rental_files,
            commands::compute::download_from_rental,
            commands::compute::get_rental_file_b64,
            commands::compute::launch_web_app,
            commands::compute::open_rental_app,
            commands::compute::get_remote_usage,
            commands::compute::delete_reservation_history_item,
            commands::compute::get_or_create_ssh_key,
            commands::storage_deals::create_storage_deal,
            commands::storage_deals::send_storage_proof,
            commands::storage_deals::get_storage_deals,
            commands::storage_deals::terminate_storage_deal,
            commands::cluster::create_cluster_booking,
            commands::cluster::get_cluster_bookings,
            commands::cluster::terminate_cluster,
            commands::cluster::get_cluster_wg_config,
            commands::cluster::get_node_wg_config,
            commands::cluster::get_cluster_connect_info,
            commands::cluster::send_cluster_node_heartbeat,
            commands::l2::open_state_channel,
            commands::l2::get_my_channels,
            commands::l2::close_state_channel,
            commands::l2::finalize_state_channel,
            commands::l2::submit_l2_batch,
            commands::l2::get_rollup_batches,
            commands::l2::challenge_rollup_batch
        ])
        .setup(|app| {
            eprintln!("[Startup] setup() called — spawning background init threads");
            std::thread::spawn(crate::desktop_entry::ensure_launchers);

            crate::ui::set_handle(app.handle());
            start_node_services();
            tauri::async_runtime::spawn(crate::commands::game::run_wins_loop(app.handle()));


            let window = app.get_window("main").unwrap();

            // Set window icon explicitly so the taskbar always shows the
            // correct high-res icon regardless of embedded EXE resources.
            let _ = window.set_icon(tauri::Icon::Raw(
                include_bytes!("../icons/icon.png").to_vec(),
            ));

            // Ask Windows 11 DWM to apply OS-level rounded corners.
            // DWMWA_WINDOW_CORNER_PREFERENCE = 33, DWMWCP_ROUND = 2
            // Safe no-op on Windows 10 (attribute is silently ignored).
            #[cfg(target_os = "windows")]
            if let Ok(hwnd_ptr) = window.hwnd() {
                use winapi::shared::minwindef::DWORD;
                use winapi::shared::windef::HWND;
                use winapi::um::dwmapi::DwmSetWindowAttribute;
                // hwnd_ptr.0 is isize; cast through usize to get a *mut HWND__
                let hwnd = hwnd_ptr.0 as usize as HWND;
                let preference: DWORD = 2; // DWMWCP_ROUND
                unsafe {
                    DwmSetWindowAttribute(
                        hwnd,
                        33, // DWMWA_WINDOW_CORNER_PREFERENCE
                        &preference as *const DWORD as *const winapi::ctypes::c_void,
                        std::mem::size_of::<DWORD>() as DWORD,
                    );
                }
            }

            #[cfg(target_os = "windows")]
            if let Ok(hwnd) = window.hwnd() {
                session_end::install(hwnd.0);
            }

            crate::autostart::keep_enabled();
            let start_hidden = crate::autostart::launched_hidden();
            app.listen_global("frontend-ready", move |_| {
                eprintln!("[Startup] frontend-ready received, showing window (hidden={start_hidden})");
                let _ = window.emit("ego://app-locked", ());
                if !start_hidden {
                    window.show().unwrap();
                    window.set_focus().unwrap();
                }
            });

            // When another launch connects to our lock port, bring the window to front.
            {
                let win = app.get_window("main").unwrap();
                std::thread::spawn(move || {
                    if let Some(listener) = INSTANCE_LOCK.get() {
                        loop {
                            if listener.accept().is_ok() {
                                // Clicking a message notification relaunches the app, and the
                                // relaunch lands here. That is a far surer sign than a window
                                // focus, so it opens the chat even if the notification sat in
                                // the notification centre for a while.
                                const NOTIFICATION_KEEP_SECS: i64 = 30 * 60;
                                let pending = crate::app::global_app_state()
                                    .pending_chat_address.lock().unwrap().take();
                                show_main(&win);
                                if let Some((addr, set_at)) = pending {
                                    if chrono::Utc::now().timestamp() - set_at <= NOTIFICATION_KEEP_SECS {
                                        let _ = win.emit("ego://open-chat", serde_json::json!({ "address": addr }));
                                    }
                                }
                            }
                        }
                    }
                });
            }

            let handle_market = app.handle();
            tauri::async_runtime::spawn(async move {
                crate::commands::market::run_market_loop(handle_market).await;
            });

            #[cfg(debug_assertions)]
            app.get_window("main").unwrap().open_devtools();

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
const LOG_LIMIT_BYTES: u64 = 100 * 1024 * 1024;
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
const LOG_KEEP_BYTES: u64 = 10 * 1024 * 1024;
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
const LOG_TRIM_EVERY_SECS: u64 = 600;

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn start_file_log() {
    let log_path = crate::ledger::base_data_dir().join("ego.log");
    let _ = std::fs::create_dir_all(log_path.parent().unwrap_or(std::path::Path::new(".")));
    trim_log(&log_path, LOG_LIMIT_BYTES, LOG_KEEP_BYTES);
    {
        let path = log_path.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_secs(LOG_TRIM_EVERY_SECS));
            trim_log(&path, LOG_LIMIT_BYTES, LOG_KEEP_BYTES);
        });
    }
    let Ok(file) = std::fs::OpenOptions::new().create(true).append(true).open(&log_path) else { return };
    let Ok((reader, writer)) = std::io::pipe() else { return };
    if std::thread::Builder::new()
        .name("ego-log".into())
        .spawn(move || copy_log_lines(reader, file, || chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string()))
        .is_err()
    {
        return;
    }
    #[cfg(target_os = "windows")]
    {
        extern "system" {
            fn SetStdHandle(nStdHandle: u32, hHandle: isize) -> i32;
        }
        const STD_ERROR_HANDLE: u32 = 0xFFFFFFF4;
        use std::os::windows::io::IntoRawHandle;
        let handle = writer.into_raw_handle() as isize;
        unsafe { SetStdHandle(STD_ERROR_HANDLE, handle); }
    }
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        unsafe { libc::dup2(writer.as_raw_fd(), 2); }
    }
}

fn copy_log_lines(source: impl std::io::Read, mut sink: impl std::io::Write, now: impl Fn() -> String) {
    use std::io::BufRead;
    let mut lines = std::io::BufReader::new(source);
    let mut line = Vec::new();
    loop {
        line.clear();
        match lines.read_until(b'\n', &mut line) {
            Ok(0) => return,
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return,
        }
        let mut out = Vec::with_capacity(line.len() + 21);
        if !has_own_time(&line) {
            out.extend_from_slice(now().as_bytes());
            out.push(b' ');
        }
        out.extend_from_slice(&line);
        let _ = sink.write_all(&out);
    }
}

fn has_own_time(line: &[u8]) -> bool {
    line.len() > 19 && line.starts_with(b"20") && line[4] == b'-' && line[10] == b'T'
}

fn trim_log(path: &std::path::Path, limit: u64, keep: u64) {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::OpenOptions::new().read(true).write(true).open(path) else { return };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if len <= limit {
        return;
    }
    let keep = keep.min(len);
    let mut tail = Vec::with_capacity(keep as usize);
    if file.seek(SeekFrom::Start(len - keep)).is_ok() {
        let _ = file.by_ref().take(keep).read_to_end(&mut tail);
    }
    let _ = std::fs::write(path.with_extension("log.old"), &tail);
    let _ = file.set_len(0);
}

#[cfg(test)]
mod log_trim_tests {
    use super::trim_log;

    #[test]
    fn every_log_line_gets_the_time_unless_it_already_has_one() {
        let input = b"[Consensus] h=5 waiting\n2026-12-10T05:04:09.479098Z ERROR disk\n\nno newline at the end".to_vec();
        let mut out = Vec::new();
        super::copy_log_lines(&input[..], &mut out, || "2026-12-10 05:04:10".to_string());
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "2026-12-10 05:04:10 [Consensus] h=5 waiting\n2026-12-10T05:04:09.479098Z ERROR disk\n2026-12-10 05:04:10 \n2026-12-10 05:04:10 no newline at the end"
        );
    }

    #[test]
    fn a_log_written_through_the_pipe_reaches_the_file_with_times() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ego.log");
        let file = std::fs::OpenOptions::new().create(true).append(true).open(&path).unwrap();
        let (reader, mut writer) = std::io::pipe().unwrap();
        let t = std::thread::spawn(move || super::copy_log_lines(reader, file, || "T".to_string()));
        writeln!(writer, "one").unwrap();
        writeln!(writer, "two").unwrap();
        drop(writer);
        t.join().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "T one\nT two\n");
    }

    #[test]
    fn a_log_over_the_limit_keeps_its_tail_aside_and_starts_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ego.log");
        std::fs::write(&path, b"0123456789abcdefghij").unwrap();
        trim_log(&path, 32, 4);
        assert_eq!(std::fs::read(&path).unwrap(), b"0123456789abcdefghij", "a log under the limit is left alone");
        assert!(!dir.path().join("ego.log.old").exists());

        trim_log(&path, 8, 4);
        assert_eq!(std::fs::read(&path).unwrap(), b"", "the live log starts empty");
        assert_eq!(std::fs::read(dir.path().join("ego.log.old")).unwrap(), b"ghij", "the last lines are kept aside");

        let mut appender = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        std::io::Write::write_all(&mut appender, b"next").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"next", "a writer in append mode carries on at the new end");
        trim_log(&dir.path().join("missing.log"), 1, 1);
    }
}

#[cfg(test)]
mod small_window_tests {
    use super::{small_window_zoom, WINDOW_MIN_HEIGHT, WINDOW_MIN_WIDTH};

    #[test]
    fn a_window_below_the_minimum_shrinks_the_page_to_fit_and_never_below_half() {
        assert_eq!(small_window_zoom(1200, 805, 1.0), Some(1.0));
        assert_eq!(small_window_zoom(900, 605, 1.0), Some(1.0));
        assert_eq!(small_window_zoom(1800, 1210, 2.0), Some(1.0));
        assert_eq!(small_window_zoom(720, 900, 1.0), Some(0.8));
        assert_eq!(small_window_zoom(1440, 900, 2.0), Some(0.74));
        assert_eq!(small_window_zoom(1366, 400, 1.0), Some(0.66));
        assert_eq!(small_window_zoom(200, 150, 1.0), Some(0.5));
        assert_eq!(small_window_zoom(0, 600, 1.0), None);
        assert_eq!(small_window_zoom(900, 605, 0.0), None);
    }

    #[test]
    fn the_fit_uses_the_same_minimum_as_the_window_config() {
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let window = &conf["tauri"]["windows"][0];
        assert_eq!(window["minWidth"].as_f64(), Some(WINDOW_MIN_WIDTH));
        assert_eq!(window["minHeight"].as_f64(), Some(WINDOW_MIN_HEIGHT));
    }
}

#[cfg(test)]
mod log_filter_tests {
    use super::DEFAULT_LOG_FILTER;

    /// EnvFilter drops directives it cannot parse and reports nothing, so a
    /// malformed default disables itself quietly. Parse it strictly instead.
    #[test]
    fn the_default_filter_parses_without_losing_directives() {
        let parsed = tracing_subscriber::filter::EnvFilter::builder()
            .parse(DEFAULT_LOG_FILTER)
            .expect("default log filter must be valid");
        let rendered = parsed.to_string();
        for directive in DEFAULT_LOG_FILTER.split(',') {
            let target = directive.split('=').next().unwrap_or_default();
            assert!(
                rendered.contains(target),
                "directive {directive} was dropped; filter parsed as {rendered}"
            );
        }
    }

    #[test]
    fn the_filter_carries_no_stray_whitespace() {
        assert!(
            !DEFAULT_LOG_FILTER.contains(' '),
            "a space between directives makes EnvFilter discard the rest"
        );
    }

    #[test]
    fn the_noisy_relay_targets_are_actually_covered() {
        // These are the ones that bury a real failure under thousands of lines.
        for target in ["libp2p_relay", "libp2p_dcutr", "libp2p_gossipsub"] {
            assert!(
                DEFAULT_LOG_FILTER.contains(&format!("{target}=error")),
                "{target} is not quieted"
            );
        }
    }
}
