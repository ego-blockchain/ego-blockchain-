use once_cell::sync::OnceCell;
use tauri::Manager;

static HANDLE: OnceCell<tauri::AppHandle> = OnceCell::new();

pub const RESTART_EXIT_CODE: i32 = 75;

pub fn set_handle(handle: tauri::AppHandle) {
    let _ = HANDLE.set(handle);
}

pub fn handle() -> Option<&'static tauri::AppHandle> {
    HANDLE.get()
}

pub fn emit_all<S: serde::Serialize + Clone>(event: &str, payload: S) {
    if let Some(h) = handle() {
        let _ = h.emit_all(event, payload);
    }
}

pub fn notify(title: &str, body: &str) {
    match handle() {
        Some(h) => crate::commands::notifications::notify(h, title, body),
        None => eprintln!("[Notice] {title}: {body}"),
    }
}

pub fn restart() {
    if let Some(h) = handle() {
        h.restart();
    }
    if under_service_manager() {
        eprintln!("[Node] stopping so it can start again; the service manager starts it again");
        std::process::exit(RESTART_EXIT_CODE);
    }
    match start_again() {
        Ok(pid) => {
            #[cfg(windows)]
            eprintln!("[Node] stopping; a fresh copy of the node is starting as process {pid} (stop it with: Stop-Process -Id {pid})");
            #[cfg(not(windows))]
            eprintln!("[Node] stopping; a fresh copy of the node is starting as process {pid} (stop it with: kill {pid})");
        }
        Err(e) => eprintln!("[Node] stopping, and could not start a fresh copy ({e}); start it again by hand"),
    }
    std::process::exit(RESTART_EXIT_CODE);
}

fn under_service_manager() -> bool {
    std::env::var_os("INVOCATION_ID").is_some() || std::env::var_os("EGO_SUPERVISED").map_or(false, |v| v != "0")
}

fn start_again() -> Result<u32, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    std::process::Command::new(exe)
        .args(std::env::args_os().skip(1))
        .spawn()
        .map(|child| child.id())
        .map_err(|e| e.to_string())
}
