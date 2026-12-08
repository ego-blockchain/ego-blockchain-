use crate::error::EgoDesktopError;
use serde::{Deserialize, Serialize};
use std::sync::{Mutex, MutexGuard, OnceLock};
use tauri::utils::config::{AppUrl, WindowUrl};
use tauri::{AppHandle, GlobalWindowEvent, Manager, PhysicalPosition, PhysicalSize, Position, Size, Url, WindowBuilder, WindowEvent};

pub const LABEL: &str = "ego-browser";
const SEARCH: &str = "https://www.google.com/search";
const BAR_JS: &str = include_str!("ego_browser_bar.js");
const MAX_TABS: usize = 40;
const COMMAND: &str = "ego-browser:";
const READY_WAIT_MS: u64 = 1_500;
const PROMPT: &str = "ego-approve";
const PROMPT_PAGE: &str = "approve.html";
const PROMPT_WIDTH: f64 = 440.0;
const PROMPT_HEIGHT: f64 = 560.0;
const PROMPT_SHOW_MS: u64 = 2_500;
const PROMPT_WAIT_SECS: u64 = 600;

#[derive(Debug, PartialEq)]
pub enum Nav {
    Go,
    Redirect(Url),
    Stop,
}

#[derive(Clone, Serialize)]
struct Tab {
    id: u32,
    title: String,
    shown: String,
    #[serde(skip)]
    url: String,
}

#[derive(Default)]
struct Tabs {
    next: u32,
    list: Vec<Tab>,
    active: u32,
    place: Option<Place>,
    waiting: Option<(u32, Option<Place>)>,
}

#[derive(Clone, Copy)]
struct Place {
    pos: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
    max: bool,
}

#[derive(Deserialize)]
struct Command {
    t: String,
    cmd: String,
    #[serde(default)]
    id: u32,
    #[serde(default)]
    url: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    bg: bool,
    #[serde(default)]
    req: u64,
    #[serde(default)]
    op: String,
    #[serde(default)]
    col: String,
    #[serde(default)]
    key: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    value: String,
    #[serde(default)]
    limit: usize,
    #[serde(default)]
    entry: String,
    #[serde(default)]
    args: serde_json::Value,
    #[serde(default)]
    contract: String,
    #[serde(default)]
    prefix: String,
}

fn tabs() -> MutexGuard<'static, Tabs> {
    static T: OnceLock<Mutex<Tabs>> = OnceLock::new();
    T.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

fn one_at_a_time() -> MutexGuard<'static, ()> {
    static L: OnceLock<Mutex<()>> = OnceLock::new();
    L.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

fn token() -> &'static str {
    static T: OnceLock<String> = OnceLock::new();
    T.get_or_init(|| hex::encode(rand::random::<[u8; 16]>()))
}

fn label(id: u32) -> String {
    format!("{LABEL}-{id}")
}

fn tab_id(label: &str) -> Option<u32> {
    label.strip_prefix(LABEL)?.strip_prefix('-')?.parse().ok()
}

pub fn is_tab(label: &str) -> bool {
    tab_id(label).is_some()
}

fn search(text: &str) -> Option<Url> {
    let mut u = Url::parse(SEARCH).ok()?;
    u.query_pairs_mut().append_pair("q", text);
    Some(u)
}

fn is_ipv4(host: &str) -> bool {
    let parts: Vec<&str> = host.split('.').collect();
    parts.len() == 4 && parts.iter().all(|p| !p.is_empty() && p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit()))
}

pub fn target_for(input: &str) -> Option<Url> {
    let t = input.trim();
    if t.is_empty() {
        return None;
    }
    let lower = t.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Url::parse(t).ok().or_else(|| search(t));
    }
    if !t.chars().any(char::is_whitespace) {
        let host = t.split(['/', '?', '#']).next().unwrap_or("");
        let bare = host.rsplit_once(':').filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit()) && !p.is_empty()).map_or(host, |(h, _)| h);
        let bare = bare.to_ascii_lowercase();
        if bare == "localhost" || is_ipv4(&bare) {
            return Url::parse(&format!("http://{t}")).ok();
        }
        if let Some((_, tld)) = bare.rsplit_once('.') {
            if (2..=63).contains(&tld.len()) && tld.bytes().all(|b| b.is_ascii_lowercase()) {
                let scheme = if tld == "eo" { "http" } else { "https" };
                if let Ok(u) = Url::parse(&format!("{scheme}://{t}")) {
                    return Some(u);
                }
            }
        }
    }
    search(t)
}

fn start_url() -> Url {
    Url::parse(&format!("http://localhost:{}/", crate::eo_web::port())).expect("start page url")
}

fn is_start(url: &Url) -> bool {
    url.host_str() == Some("localhost") && url.port_or_known_default() == Some(crate::eo_web::port()) && url.path() == "/" && url.query().is_none()
}

fn eo_name(url: &Url) -> Option<String> {
    let host = url.host_str()?.to_ascii_lowercase();
    if host.ends_with(".localhost") {
        return None;
    }
    crate::eo_web::name_from_host(&host)
}

fn host_form_name(url: &Url) -> Option<String> {
    let host = url.host_str()?.to_ascii_lowercase();
    let rest = host.strip_suffix(".localhost")?;
    if url.port_or_known_default() != Some(crate::eo_web::port()) {
        return None;
    }
    crate::eo_web::name_from_host(rest)
}

fn gateway_name(url: &Url) -> Option<String> {
    let host = url.host_str()?.to_ascii_lowercase();
    if url.scheme() == "http" && matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]") {
        return crate::eo_web::name_for_port(url.port_or_known_default()?);
    }
    host_form_name(url)
}

fn gateway_for(name: &str, from: &Url) -> Option<Url> {
    let mut u = Url::parse(&crate::eo_web::url(name)).ok()?;
    u.set_path(from.path());
    u.set_query(from.query());
    u.set_fragment(from.fragment());
    Some(u)
}

pub fn decide(url: &Url, own: &[Url]) -> Nav {
    match url.scheme() {
        "http" | "https" => {}
        "about" | "blob" => return Nav::Go,
        _ => return Nav::Stop,
    }
    if url.host_str().is_some_and(|h| h.eq_ignore_ascii_case("tauri.localhost")) || own.iter().any(|o| o.origin() == url.origin()) {
        return Nav::Stop;
    }
    let moved = || crate::eo_web::ports_per_site().then(|| host_form_name(url)).flatten();
    match eo_name(url).or_else(moved) {
        Some(name) => gateway_for(&name, url).map_or(Nav::Stop, Nav::Redirect),
        None => Nav::Go,
    }
}

pub fn shown(url: &Url) -> String {
    if is_start(url) {
        return String::new();
    }
    if let Some(name) = gateway_name(url) {
        let mut rest = url.path().to_string();
        if let Some(q) = url.query() {
            rest.push('?');
            rest.push_str(q);
        }
        return if rest == "/" { format!("{name}.eo") } else { format!("{name}.eo{rest}") };
    }
    let s = url.as_str();
    s.strip_suffix('/').filter(|_| url.path() == "/" && url.query().is_none()).unwrap_or(s).to_string()
}

fn short_name(url: &Url) -> String {
    if is_start(url) {
        return "New tab".into();
    }
    if let Some(name) = gateway_name(url) {
        return format!("{name}.eo");
    }
    let host = url.host_str().unwrap_or("");
    host.strip_prefix("www.").unwrap_or(host).to_string()
}

fn title(url: &Url) -> String {
    let s = shown(url);
    if s.is_empty() {
        "Ego Browser".into()
    } else {
        format!("{s} | Ego Browser")
    }
}

fn own_origins(app: &AppHandle) -> Vec<Url> {
    let mut own: Vec<Url> = ["https://tauri.localhost", "http://tauri.localhost"].iter().filter_map(|u| Url::parse(u).ok()).collect();
    if let AppUrl::Url(WindowUrl::External(u)) = &app.config().build.dev_path {
        own.push(u.clone());
    }
    own
}

fn main_browser_args(app: &AppHandle) -> Option<String> {
    let config = app.config();
    let windows = &config.tauri.windows;
    windows.iter().find(|w| w.label == "main").or_else(|| windows.first()).and_then(|w| w.additional_browser_args.clone())
}

fn js_string(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

fn bar_script(id: u32) -> String {
    BAR_JS
        .replace("__EGO_TOKEN__", &js_string(token()))
        .replace("__EGO_TAB__", &id.to_string())
        .replace("__EGO_PORT__", &crate::eo_web::port().to_string())
        .replace("__EGO_SITE_PORTS__", &crate::eo_web::site_port_range().map_or_else(|| "null".to_string(), |(a, b)| format!("[{a},{b}]")))
}

fn clean_title(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(100).collect::<String>().trim().to_string()
}

fn site_security(url: &Url) -> Option<serde_json::Value> {
    let name = gateway_name(url)?;
    let me = crate::ledger::Ledger::load().address;
    let owner = crate::eo_names::owner_of(&name, chrono::Utc::now().timestamp());
    let pin = owner.as_deref().and_then(crate::site_mirror::owner_pin);
    let mine = !me.is_empty() && owner.as_deref() == Some(me.as_str());
    let (signed, quantum, files) = if mine {
        (true, pin.is_some(), 0)
    } else {
        match crate::eo_web::load_cached(&name) {
            Some(m) if owner.as_deref() == Some(m.owner.as_str()) && crate::site_mirror::signed_by_owner(&m) => {
                (true, pin.is_some() && !m.dil_signature.is_empty(), m.files.len())
            }
            _ => (false, false, 0),
        }
    };
    Some(serde_json::json!({ "kind": "eo", "name": name, "owner": owner, "mine": mine, "signed": signed, "quantum": quantum, "files": files }))
}

const APP_FILE: &str = "/ego-app.json";

fn app_contract_from(bytes: &[u8]) -> Result<String, String> {
    let v: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| format!("ego-app.json is not valid: {e}"))?;
    let c = v["contract"].as_str().unwrap_or("").trim().to_lowercase();
    if !crate::commands::contracts::is_contract_address(&c) {
        return Err("ego-app.json needs \"contract\" set to the address of a deployed contract.".into());
    }
    Ok(c)
}

fn cached_app_contract(site: &str) -> Option<String> {
    let me = crate::ledger::Ledger::load().address;
    let owner = crate::eo_names::owner_of(site, chrono::Utc::now().timestamp());
    let mine = !me.is_empty() && owner.as_deref() == Some(me.as_str());
    let m = if mine { crate::site_mirror::own_manifest(&me, site) } else { crate::eo_web::load_cached(site) }?;
    let f = m.files.iter().find(|f| f.path == APP_FILE)?;
    let bytes = if mine { crate::site_mirror::own_file(&me, &f.cid) } else { crate::eo_web::cached_file(&f.cid) }?;
    app_contract_from(&bytes).ok()
}

async fn site_contract(site: &str) -> Result<String, String> {
    let (me, owner, m) = crate::eo_web::resolve(site, true).await.map_err(|(_, _, msg)| msg)?;
    let f = m.files.iter().find(|f| f.path == APP_FILE).ok_or_else(|| format!("{site}.eo has no ego-app.json, so it isn't linked to a contract."))?;
    let bytes = crate::eo_web::fetch(&me, &owner, site, &f.cid).await.ok_or("ego-app.json could not be fetched yet. Try again in a moment.")?;
    app_contract_from(&bytes)
}

fn push(app: &AppHandle, id: u32) {
    let Some(w) = app.get_window(&label(id)) else { return };
    let (mut state, url) = {
        let t = tabs();
        let url = t.list.iter().find(|x| x.id == id).map(|x| x.url.clone());
        (serde_json::json!({ "active": t.active, "tabs": t.list }), url)
    };
    let parsed = url.and_then(|u| Url::parse(&u).ok());
    if let Some(sec) = parsed.as_ref().and_then(site_security) {
        state["sec"] = sec;
    }
    if let Some(contract) = parsed.as_ref().and_then(gateway_name).and_then(|site| cached_app_contract(&site)) {
        state["app"] = serde_json::json!({ "contract": contract });
    }
    let _ = w.eval(&format!("window.__egoBrowserTabs&&window.__egoBrowserTabs({},{});", js_string(token()), state));
}

fn push_active(app: &AppHandle) {
    let active = tabs().active;
    push(app, active);
}

fn place_of(app: &AppHandle, id: u32) -> Option<Place> {
    let w = app.get_window(&label(id))?;
    let live = (|| {
        if !w.is_visible().ok()? || w.is_minimized().ok()? {
            return None;
        }
        Some(Place { pos: w.outer_position().ok()?, size: w.inner_size().ok()?, max: w.is_maximized().unwrap_or(false) })
    })();
    let mut t = tabs();
    if live.is_some() {
        t.place = live;
    }
    t.place
}

fn put(w: &tauri::Window, p: &Place) {
    if p.max {
        let _ = w.maximize();
    } else {
        let _ = w.unmaximize();
        let _ = w.set_position(Position::Physical(p.pos));
        let _ = w.set_size(Size::Physical(p.size));
    }
}

#[cfg(windows)]
fn without_animations(w: &tauri::Window) {
    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(hwnd: isize, attribute: u32, value: *const i32, size: u32) -> i32;
    }
    if let Ok(h) = w.hwnd() {
        let off: i32 = 1;
        unsafe {
            DwmSetWindowAttribute(h.0 as isize, 3, &off, 4);
        }
    }
}

#[cfg(not(windows))]
fn without_animations(_: &tauri::Window) {}

fn dark_background() {
    static SET: OnceLock<()> = OnceLock::new();
    SET.get_or_init(|| {
        if std::env::var_os("WEBVIEW2_DEFAULT_BACKGROUND_COLOR").is_none() {
            std::env::set_var("WEBVIEW2_DEFAULT_BACKGROUND_COLOR", "FF030712");
        }
    });
}

fn show_when_ready(app: &AppHandle, id: u32) {
    let waiting = {
        let mut t = tabs();
        match t.waiting {
            Some((w, _)) if w == id => t.waiting.take(),
            _ => None,
        }
    };
    if let Some((id, place)) = waiting {
        show(app, id, place);
    }
}

fn show(app: &AppHandle, id: u32, place: Option<Place>) {
    let Some(w) = app.get_window(&label(id)) else { return };
    let prev = std::mem::replace(&mut tabs().active, id);
    if let Some(p) = place {
        put(&w, &p);
    }
    push(app, id);
    let _ = w.show();
    let _ = w.unminimize();
    let _ = w.set_focus();
    if prev != id {
        if let Some(old) = app.get_window(&label(prev)) {
            let _ = old.hide();
        }
    }
}

fn switch(app: &AppHandle, id: u32) {
    if !tabs().list.iter().any(|t| t.id == id) {
        return;
    }
    let current = tabs().active;
    let place = place_of(app, current);
    show(app, id, place);
}

fn open_tab(app: &AppHandle, target: Url, foreground: bool) -> Result<u32, EgoDesktopError> {
    let (id, current) = {
        let mut t = tabs();
        if t.list.len() >= MAX_TABS {
            return Err(EgoDesktopError::InvalidInput(format!("Ego Browser can keep {MAX_TABS} tabs open. Close one first.")));
        }
        t.next += 1;
        (t.next, (!t.list.is_empty()).then_some(t.active))
    };
    let place = current.and_then(|c| place_of(app, c));
    let own = own_origins(app);
    let handle = app.clone();
    let mut builder = WindowBuilder::new(app, label(id), WindowUrl::External(target.clone()))
        .title(title(&target))
        .inner_size(1200.0, 820.0)
        .min_inner_size(480.0, 360.0)
        .visible(false)
        .initialization_script(&bar_script(id))
        .on_navigation(move |url| on_navigation(&handle, id, &own, url));
    if place.is_none() {
        builder = builder.center();
    }
    if let Some(args) = main_browser_args(app) {
        builder = builder.additional_browser_args(&args);
    }
    dark_background();
    let window = builder.build().map_err(|e| EgoDesktopError::WalletError(e.to_string()))?;
    let _ = window.menu_handle().hide();
    without_animations(&window);
    tabs().list.push(Tab { id, title: short_name(&target), shown: shown(&target), url: target.to_string() });
    if foreground || current.is_none() {
        tabs().waiting = Some((id, place));
        let handle = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(READY_WAIT_MS));
            let _one = one_at_a_time();
            show_when_ready(&handle, id);
        });
        if let Some(c) = current {
            push(app, c);
        }
    } else if let Some(c) = current {
        push(app, c);
    }
    Ok(id)
}

fn close_tab(app: &AppHandle, id: u32) {
    let (was_active, next) = {
        let mut t = tabs();
        let Some(i) = t.list.iter().position(|x| x.id == id) else { return };
        t.list.remove(i);
        let next = t.list.get(i).or_else(|| i.checked_sub(1).and_then(|j| t.list.get(j))).map(|x| x.id);
        (t.active == id, next)
    };
    if was_active {
        if let Some(n) = next {
            let place = place_of(app, id);
            show(app, n, place);
        }
    }
    if let Some(w) = app.get_window(&label(id)) {
        let _ = w.close();
    }
    if !was_active {
        push_active(app);
    }
}

fn close_all(app: &AppHandle) {
    let ids: Vec<u32> = std::mem::take(&mut tabs().list).into_iter().map(|t| t.id).collect();
    for id in ids {
        if let Some(w) = app.get_window(&label(id)) {
            let _ = w.close();
        }
    }
}

fn new_tab(app: &AppHandle, address: &str, foreground: bool) -> Result<u32, EgoDesktopError> {
    let wanted = if address.trim().is_empty() {
        start_url()
    } else {
        target_for(address).ok_or_else(|| EgoDesktopError::InvalidInput("Type a .eo name, a web address or something to search for.".into()))?
    };
    let target = match decide(&wanted, &own_origins(app)) {
        Nav::Go => wanted,
        Nav::Redirect(to) => to,
        Nav::Stop => return Err(EgoDesktopError::InvalidInput("Ego Browser can't open that address.".into())),
    };
    open_tab(app, target, foreground)
}

fn run(app: &AppHandle, from: u32, c: Command) {
    let _one = one_at_a_time();
    let cmd = c.cmd.clone();
    match cmd.as_str() {
        "new" => {
            let _ = new_tab(app, &c.url, !c.bg);
        }
        "ready" => show_when_ready(app, from),
        "db" => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                let req = c.req;
                let result = db_call(&app, from, c).await;
                reply(&app, from, req, result);
            });
        }
        "switch" => switch(app, c.id),
        "close" => close_tab(app, if c.id == 0 { from } else { c.id }),
        "title" => {
            let title = clean_title(&c.title);
            {
                let mut t = tabs();
                let Some(tab) = t.list.iter_mut().find(|x| x.id == from) else { return };
                if title.is_empty() || tab.title == title {
                    return;
                }
                tab.title = title;
            }
            push_active(app);
        }
        _ => {}
    }
}

fn reply(app: &AppHandle, tab: u32, req: u64, result: Result<serde_json::Value, String>) {
    let Some(w) = app.get_window(&label(tab)) else { return };
    let (ok, data) = match result {
        Ok(v) => (true, v),
        Err(e) => (false, serde_json::Value::String(e)),
    };
    let _ = w.eval(&format!("window.__egoBrowserReply&&window.__egoBrowserReply({},{req},{ok},{});", js_string(token()), data));
}

fn consent_lock() -> &'static tokio::sync::Mutex<()> {
    static L: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    L.get_or_init(Default::default)
}

async fn ensure_consent(app: &AppHandle, tab: u32, site: &str) -> Result<(), String> {
    let _one = consent_lock().lock().await;
    if crate::site_db::consented(site) {
        return Ok(());
    }
    let me = crate::ledger::Ledger::load().address;
    if me.is_empty() {
        return Err("Open a wallet first.".into());
    }
    let info = serde_json::json!({ "kind": "consent", "site": format!("{site}.eo"), "address": me });
    if !ask(app, tab, info).await? {
        return Err("You didn't allow this site to save data.".into());
    }
    crate::site_db::set_consent(site, true);
    Ok(())
}

fn contract_args(v: &serde_json::Value) -> Result<(String, String), String> {
    let kind = v["t"].as_str().unwrap_or("none");
    match kind {
        "none" => Ok((String::new(), String::new())),
        "text" => {
            let text = v["v"].as_str().unwrap_or("");
            if text.len() > 16 * 1024 {
                return Err("Text arguments can be at most 16 KB.".into());
            }
            let shown: String = text.chars().take(300).collect();
            let more = if shown.len() < text.len() { "…" } else { "" };
            Ok((hex::encode(text.as_bytes()), format!("\"{shown}{more}\"")))
        }
        "u64" => {
            let list = v["v"].as_array().ok_or("Number arguments must be a list.")?;
            if list.len() > 64 {
                return Err("At most 64 number arguments.".into());
            }
            let mut hex_out = String::new();
            let mut shown = Vec::new();
            for n in list {
                let text = n.as_str().map(str::to_string).unwrap_or_else(|| n.to_string());
                let value: u64 = text.trim().parse().map_err(|_| "Numbers must be whole and between 0 and 18446744073709551615.".to_string())?;
                hex_out.push_str(&hex::encode(value.to_le_bytes()));
                shown.push(value.to_string());
            }
            Ok((hex_out, shown.join(", ")))
        }
        "hex" => {
            let h = v["v"].as_str().unwrap_or("").trim_start_matches("0x").to_lowercase();
            if h.len() % 2 != 0 || h.len() > 32 * 1024 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("Hex arguments must be pairs of 0-9 and a-f, at most 16 KB.".into());
            }
            let shown: String = h.chars().take(64).collect();
            let more = if h.len() > 64 { "…" } else { "" };
            Ok((h.clone(), format!("hex {shown}{more}")))
        }
        _ => Err("Arguments must be text, a number, a list of numbers, or { hex: \"…\" }.".into()),
    }
}

async fn contract_for(site: &str, wanted: &str) -> Result<String, String> {
    let wanted = wanted.trim().to_lowercase();
    if wanted.is_empty() {
        return site_contract(site).await;
    }
    if !crate::commands::contracts::is_contract_address(&wanted) {
        return Err("That is not a contract address.".into());
    }
    Ok(wanted)
}

struct Prompt {
    tab: u32,
    info: serde_json::Value,
    answer: Option<tokio::sync::oneshot::Sender<bool>>,
}

fn prompts() -> MutexGuard<'static, std::collections::HashMap<String, Prompt>> {
    static P: OnceLock<Mutex<std::collections::HashMap<String, Prompt>>> = OnceLock::new();
    P.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

pub fn is_prompt(label: &str) -> bool {
    label.strip_prefix(PROMPT).and_then(|r| r.strip_prefix('-')).is_some_and(|n| n.parse::<u32>().is_ok())
}

fn answer_prompt(label: &str, ok: bool) -> bool {
    let tx = prompts().get_mut(label).map(|p| p.answer.take());
    match tx {
        Some(Some(tx)) => {
            let _ = tx.send(ok);
            true
        }
        Some(None) => true,
        None => false,
    }
}

pub fn prompt_event(event: &GlobalWindowEvent) {
    if matches!(event.event(), WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed) {
        answer_prompt(event.window().label(), false);
    }
}

fn prompt_place(tab: &tauri::Window, w: f64, h: f64) -> Option<(f64, f64)> {
    if !tab.is_visible().unwrap_or(false) {
        return None;
    }
    let scale = tab.scale_factor().ok()?;
    let pos = tab.outer_position().ok()?;
    let size = tab.outer_size().ok()?;
    let x = pos.x as f64 / scale + (size.width as f64 / scale - w) / 2.0;
    let y = pos.y as f64 / scale + ((size.height as f64 / scale - h) / 2.0).max(0.0);
    Some((x, y))
}

fn open_prompt(app: &AppHandle, name: &str, tab: &tauri::Window) -> Result<(), String> {
    let mut b = WindowBuilder::new(app, name, WindowUrl::App(PROMPT_PAGE.into()))
        .title("Ego Browser")
        .inner_size(PROMPT_WIDTH, PROMPT_HEIGHT)
        .resizable(false)
        .maximizable(false)
        .minimizable(false)
        .theme(Some(tauri::Theme::Dark))
        .focused(true)
        .visible(false);
    b = match prompt_place(tab, PROMPT_WIDTH, PROMPT_HEIGHT) {
        Some((x, y)) => b.position(x, y),
        None => b.center(),
    };
    #[cfg(windows)]
    {
        if let Ok(h) = tab.hwnd() {
            b = b.owner_window(h);
        }
    }
    #[cfg(not(windows))]
    {
        b = b.always_on_top(true);
    }
    if let Some(args) = main_browser_args(app) {
        b = b.additional_browser_args(&args);
    }
    dark_background();
    let w = b.build().map_err(|e| format!("Ego Browser couldn't open the approval window: {e}"))?;
    let _ = w.menu_handle().hide();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(PROMPT_SHOW_MS));
        let _ = w.show();
    });
    Ok(())
}

async fn ask(app: &AppHandle, tab: u32, info: serde_json::Value) -> Result<bool, String> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let tab_window = app.get_window(&label(tab)).ok_or("This tab is closed.")?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let name = {
        let mut p = prompts();
        if p.values().any(|x| x.tab == tab) {
            return Err("This site is already waiting for your answer.".into());
        }
        let name = format!("{PROMPT}-{}", NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1);
        p.insert(name.clone(), Prompt { tab, info, answer: Some(tx) });
        name
    };
    let (handle, n, t) = (app.clone(), name.clone(), tab_window.clone());
    let opened = tokio::task::spawn_blocking(move || open_prompt(&handle, &n, &t)).await.unwrap_or_else(|e| Err(e.to_string()));
    if let Err(e) = opened {
        prompts().remove(&name);
        return Err(e);
    }
    let ok = matches!(tokio::time::timeout(std::time::Duration::from_secs(PROMPT_WAIT_SECS), rx).await, Ok(Ok(true)));
    prompts().remove(&name);
    if let Some(w) = app.get_window(&name) {
        let _ = w.close();
    }
    let _ = tab_window.set_focus();
    Ok(ok)
}

#[tauri::command]
pub async fn ego_browser_prompt(window: tauri::Window) -> Result<serde_json::Value, String> {
    let info = prompts().get(window.label()).map(|p| p.info.clone());
    info.ok_or_else(|| "This request is no longer waiting for an answer.".to_string())
}

#[tauri::command]
pub async fn ego_browser_prompt_ready(app: AppHandle, window: tauri::Window, height: f64) -> Result<(), String> {
    let h = if height.is_finite() { height.clamp(220.0, 760.0) } else { PROMPT_HEIGHT };
    let _ = window.set_size(Size::Logical(tauri::LogicalSize { width: PROMPT_WIDTH, height: h }));
    let tab = prompts().get(window.label()).map(|p| p.tab);
    if let Some(t) = tab.and_then(|t| app.get_window(&label(t))) {
        if let Some((x, y)) = prompt_place(&t, PROMPT_WIDTH, h) {
            let _ = window.set_position(Position::Logical(tauri::LogicalPosition { x, y }));
        }
    }
    let _ = window.show();
    let _ = window.set_focus();
    Ok(())
}

#[tauri::command]
pub async fn ego_browser_answer(window: tauri::Window, ok: bool) -> Result<(), String> {
    if !answer_prompt(window.label(), ok) && is_prompt(window.label()) {
        let _ = window.close();
    }
    Ok(())
}

fn plain_function(entry: &str) -> Result<String, String> {
    let entry = entry.trim();
    if entry.is_empty() {
        return Err("Say which function to call.".into());
    }
    if entry.len() > 64 || !entry.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err("Function names use only letters, digits and _, at most 64.".into());
    }
    Ok(entry.to_string())
}

fn sent_from() -> &'static Mutex<std::collections::HashSet<String>> {
    static S: OnceLock<Mutex<std::collections::HashSet<String>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

fn plain_error(e: EgoDesktopError) -> String {
    let s = e.to_string();
    for p in ["Wallet error: ", "Invalid input: ", "Resource not found: "] {
        if let Some(rest) = s.strip_prefix(p) {
            return rest.to_string();
        }
    }
    s
}

async fn contract_call(app: &AppHandle, tab: u32, site: &str, c: &Command) -> Result<serde_json::Value, String> {
    let contract = contract_for(site, &c.contract).await?;
    match c.op.as_str() {
        "c.read" => {
            let (args_hex, _) = contract_args(&c.args)?;
            let args = crate::commands::contracts::CallContractArgs { contract_addr: contract, entrypoint: c.entry.clone(), args_hex };
            let r = crate::commands::contracts::query_contract(args).await.map_err(plain_error)?;
            if !r.success {
                return Err(r.error.unwrap_or_else(|| "The read failed.".into()));
            }
            let mut le = [0u8; 8];
            for (i, b) in r.return_val.iter().take(8).enumerate() {
                le[i] = *b;
            }
            Ok(serde_json::json!({ "value": u64::from_le_bytes(le).to_string(), "raw": hex::encode(&r.return_val) }))
        }
        "c.send" => {
            let (args_hex, shown) = contract_args(&c.args)?;
            let entry = plain_function(&c.entry)?;
            let ledger = crate::ledger::Ledger::load();
            if ledger.address.is_empty() {
                return Err("Open a wallet first.".into());
            }
            let own = c.contract.trim().is_empty() || site_contract(site).await.ok().as_deref() == Some(contract.as_str());
            let info = serde_json::json!({
                "kind": "send",
                "site": format!("{site}.eo"),
                "address": ledger.address,
                "contract": contract,
                "own": own,
                "function": entry,
                "args": shown,
                "fee": crate::tokenomics::CALL_FEE_BASE_UEGOC,
                "balance": ledger.balance_uegoc,
            });
            if !ask(app, tab, info).await? {
                return Err("You declined the transaction.".into());
            }
            let args = crate::commands::contracts::CallContractArgs { contract_addr: contract, entrypoint: entry, args_hex };
            let state = app.state::<crate::app::AppState>();
            let sent = crate::commands::contracts::call_contract(state, args).await.map_err(plain_error)?;
            sent_from().lock().unwrap_or_else(|e| e.into_inner()).insert(site.to_string());
            Ok(serde_json::json!({ "txHash": sent.tx_hash, "status": "pending" }))
        }
        "c.activity" => {
            let limit = c.limit.clamp(1, 1_000) as u32;
            let list = crate::commands::contracts::get_contract_activity(contract, limit).await.map_err(plain_error)?;
            Ok(serde_json::to_value(list).unwrap_or(serde_json::Value::Null))
        }
        "c.state" => {
            let v = crate::commands::contracts::get_contract_state(contract, c.prefix.clone(), c.key.clone()).await.map_err(plain_error)?;
            Ok(serde_json::to_value(v).unwrap_or(serde_json::Value::Null))
        }
        _ => Err("Unknown contract call.".into()),
    }
}

async fn db_call(app: &AppHandle, tab: u32, c: Command) -> Result<serde_json::Value, String> {
    let url = tabs().list.iter().find(|t| t.id == tab).map(|t| t.url.clone()).ok_or("This tab is closed.")?;
    let site = Url::parse(&url).ok().and_then(|u| gateway_name(&u)).ok_or("window.ego works on .eo sites only.")?;
    let consented = crate::site_db::consented(&site);
    if c.op.starts_with("c.") {
        return contract_call(app, tab, &site, &c).await;
    }
    match c.op.as_str() {
        "app" => {
            let contract = site_contract(&site).await.ok();
            Ok(serde_json::json!({ "site": format!("{site}.eo"), "contract": contract }))
        }
        "account" => {
            if !sent_from().lock().unwrap_or_else(|e| e.into_inner()).contains(&site) {
                ensure_consent(app, tab, &site).await?;
            }
            Ok(serde_json::Value::String(crate::ledger::Ledger::load().address))
        }
        "list" => crate::site_db::list(&site, &c.col, &c.author, c.limit.max(1), consented).await,
        "get" => crate::site_db::get(&site, &c.col, &c.author, &c.key, consented).await,
        "me" | "put" | "delete" | "hide" | "unhide" => {
            ensure_consent(app, tab, &site).await?;
            match c.op.as_str() {
                "me" => Ok(serde_json::json!({ "address": crate::ledger::Ledger::load().address })),
                "put" => crate::site_db::write(&site, &c.col, &c.key, &c.value, false).await,
                "delete" => crate::site_db::write(&site, &c.col, &c.key, "", true).await,
                "hide" => crate::site_db::hide(&site, &c.col, &c.author, &c.key, false).await,
                _ => crate::site_db::hide(&site, &c.col, &c.author, &c.key, true).await,
            }
        }
        _ => Err("Unknown ego.db call.".into()),
    }
}

fn later(app: &AppHandle, f: impl FnOnce(AppHandle) + Send + 'static) {
    let app = app.clone();
    std::thread::spawn(move || f(app));
}

fn on_navigation(app: &AppHandle, id: u32, own: &[Url], url: Url) -> bool {
    match decide(&url, own) {
        Nav::Go => {
            let t = title(&url);
            let active = {
                let mut tabs = tabs();
                if let Some(tab) = tabs.list.iter_mut().find(|x| x.id == id) {
                    tab.title = short_name(&url);
                    tab.shown = shown(&url);
                    tab.url = url.to_string();
                }
                tabs.active
            };
            later(app, move |app| {
                if let Some(w) = app.get_window(&label(id)) {
                    let _ = w.set_title(&t);
                }
                if active != id {
                    push(&app, active);
                }
            });
            true
        }
        Nav::Redirect(to) => {
            let js = format!("location.replace({});", js_string(to.as_str()));
            later(app, move |app| {
                if let Some(w) = app.get_window(&label(id)) {
                    let _ = w.eval(&js);
                }
            });
            false
        }
        Nav::Stop => false,
    }
}

fn command_in(payload: &str) -> Option<Command> {
    let c: Command = serde_json::from_str(payload.strip_prefix(COMMAND)?).ok()?;
    (c.t == token()).then_some(c)
}

pub fn page_load(window: &tauri::Window, payload: &str) {
    let Some(id) = tab_id(window.label()) else { return };
    let app = window.app_handle();
    if payload.starts_with(COMMAND) {
        if let Some(c) = command_in(payload) {
            later(&app, move |app| run(&app, id, c));
        }
        return;
    }
    later(&app, move |app| push(&app, id));
}

pub fn window_event(event: &GlobalWindowEvent) {
    let Some(id) = tab_id(event.window().label()) else { return };
    match event.event() {
        WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            later(&event.window().app_handle(), |app| {
                let _one = one_at_a_time();
                close_all(&app);
            });
        }
        WindowEvent::Destroyed => {
            tabs().list.retain(|t| t.id != id);
        }
        _ => {}
    }
}

#[tauri::command]
pub async fn open_ego_browser(app: AppHandle, address: String) -> Result<(), EgoDesktopError> {
    if address.trim().is_empty() {
        return Err(EgoDesktopError::InvalidInput("Type a .eo name, a web address or something to search for.".into()));
    }
    let _one = one_at_a_time();
    new_tab(&app, &address, true).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn approval_windows_are_not_tabs_and_functions_are_plain_names() {
        assert!(is_prompt("ego-approve-3"));
        assert!(!is_prompt("ego-approve-x"));
        assert!(!is_tab("ego-approve-3"));
        assert!(!is_prompt("ego-browser-3"));
        assert_eq!(plain_function(" notarize ").unwrap(), "notarize");
        assert!(plain_function("").is_err());
        assert!(plain_function("a b").is_err());
        assert!(plain_function(&"x".repeat(65)).is_err());
    }

    #[test]
    fn a_site_on_its_own_port_shows_as_its_name() {
        let p = crate::eo_web::site_port("portshown").expect("a free port");
        let at = u(&format!("http://localhost:{p}/a/b?x=1"));
        assert_eq!(gateway_name(&at).as_deref(), Some("portshown"));
        assert_eq!(shown(&at), "portshown.eo/a/b?x=1");
        assert_eq!(short_name(&at), "portshown.eo");
        assert_eq!(decide(&at, &[]), Nav::Go);
        assert!(gateway_name(&u(&format!("https://localhost:{p}/"))).is_none());
        assert!(gateway_name(&u("http://localhost:3000/")).is_none());
    }

    #[test]
    fn typed_addresses_become_pages_or_searches() {
        assert_eq!(target_for("myshop.eo").unwrap().as_str(), "http://myshop.eo/");
        assert_eq!(target_for("MyShop.eo/about?x=1").unwrap().as_str(), "http://myshop.eo/about?x=1");
        assert_eq!(target_for("google.com").unwrap().as_str(), "https://google.com/");
        assert_eq!(target_for("http://example.org/a").unwrap().as_str(), "http://example.org/a");
        assert_eq!(target_for("localhost:3000").unwrap().as_str(), "http://localhost:3000/");
        assert_eq!(target_for("192.168.1.5:8080/x").unwrap().as_str(), "http://192.168.1.5:8080/x");
        assert_eq!(target_for("ego blockchain").unwrap().as_str(), "https://www.google.com/search?q=ego+blockchain");
        assert_eq!(target_for("rust").unwrap().as_str(), "https://www.google.com/search?q=rust");
        assert_eq!(target_for("v1.2").unwrap().host_str(), Some("www.google.com"));
        assert!(target_for("   ").is_none());
    }

    #[test]
    fn eo_addresses_go_to_the_local_gateway_and_app_pages_stay_closed() {
        let own = vec![u("http://localhost:1420/")];
        let port = crate::eo_web::port();
        assert_eq!(
            decide(&u("http://myshop.eo/shop/a?b=1#c"), &own),
            Nav::Redirect(u(&format!("http://myshop.eo.localhost:{port}/shop/a?b=1#c")))
        );
        assert_eq!(decide(&u("http://www.myshop.eo/"), &own), Nav::Redirect(u(&format!("http://myshop.eo.localhost:{port}/"))));
        assert_eq!(decide(&u(&format!("http://myshop.eo.localhost:{port}/")), &own), Nav::Go);
        assert_eq!(decide(&u("https://google.com/"), &own), Nav::Go);
        assert_eq!(decide(&u("https://tauri.localhost/index.html"), &own), Nav::Stop);
        assert_eq!(decide(&u("tauri://localhost/"), &own), Nav::Stop);
        assert_eq!(decide(&u("http://localhost:1420/#/wallet"), &own), Nav::Stop);
        assert_eq!(decide(&u("file:///C:/Windows/win.ini"), &own), Nav::Stop);
        assert_eq!(decide(&u("javascript:alert(1)"), &own), Nav::Stop);
        assert_eq!(decide(&u("about:blank"), &own), Nav::Go);
        assert_eq!(decide(&u("http://localhost:3000/"), &own), Nav::Go);
        assert_eq!(decide(&start_url(), &own), Nav::Go);
    }

    #[test]
    fn the_title_shows_the_eo_name_not_the_gateway() {
        let port = crate::eo_web::port();
        assert_eq!(shown(&u(&format!("http://myshop.eo.localhost:{port}/"))), "myshop.eo");
        assert_eq!(shown(&u(&format!("http://myshop.eo.localhost:{port}/a/b?x=1"))), "myshop.eo/a/b?x=1");
        assert_eq!(shown(&u("http://myshop.eo.localhost:9/")), "http://myshop.eo.localhost:9");
        assert_eq!(shown(&u("https://google.com/")), "https://google.com");
        assert_eq!(shown(&u("https://google.com/search?q=a")), "https://google.com/search?q=a");
        assert_eq!(shown(&start_url()), "");
        assert_eq!(title(&start_url()), "Ego Browser");
        assert_eq!(short_name(&start_url()), "New tab");
        assert_eq!(short_name(&u("https://www.google.com/search?q=a")), "google.com");
        assert_eq!(short_name(&u(&format!("http://myshop.eo.localhost:{port}/x"))), "myshop.eo");
    }

    #[test]
    fn tab_windows_are_told_apart_from_other_windows() {
        assert_eq!(tab_id(&label(7)), Some(7));
        assert!(is_tab("ego-browser-12"));
        assert!(!is_tab("ego-browser"));
        assert!(!is_tab("main"));
        assert!(!is_tab("ego-browser-x"));
    }

    #[test]
    fn page_messages_need_the_secret() {
        let good = format!("{COMMAND}{{\"t\":{},\"cmd\":\"switch\",\"id\":3}}", js_string(token()));
        let c = command_in(&good).unwrap();
        assert_eq!((c.cmd.as_str(), c.id), ("switch", 3));
        assert!(command_in(&format!("{COMMAND}{{\"t\":\"nope\",\"cmd\":\"close\"}}")).is_none());
        assert!(command_in("https://example.org/").is_none());
        let script = bar_script(5);
        assert!(script.contains(&js_string(token())));
        assert!(!script.contains("__EGO_"));
    }

    #[test]
    fn contract_arguments_match_the_ide_preview() {
        use serde_json::json;
        assert_eq!(contract_args(&json!({"t": "none"})).unwrap(), (String::new(), String::new()));
        assert_eq!(contract_args(&json!(null)).unwrap().0, "");
        let (h, shown) = contract_args(&json!({"t": "text", "v": "hi"})).unwrap();
        assert_eq!((h.as_str(), shown.as_str()), ("6869", "\"hi\""));
        let (h, shown) = contract_args(&json!({"t": "u64", "v": ["1", "256"]})).unwrap();
        assert_eq!(h, "01000000000000000001000000000000");
        assert_eq!(shown, "1, 256");
        assert_eq!(contract_args(&json!({"t": "u64", "v": ["18446744073709551615"]})).unwrap().0, "ffffffffffffffff");
        assert!(contract_args(&json!({"t": "u64", "v": ["-1"]})).is_err());
        assert!(contract_args(&json!({"t": "u64", "v": ["1.5"]})).is_err());
        assert!(contract_args(&json!({"t": "u64", "v": ["18446744073709551616"]})).is_err());
        assert_eq!(contract_args(&json!({"t": "hex", "v": "0xABcd"})).unwrap().0, "abcd");
        assert!(contract_args(&json!({"t": "hex", "v": "abc"})).is_err());
        assert!(contract_args(&json!({"t": "hex", "v": "zz"})).is_err());
        assert!(contract_args(&json!({"t": "text", "v": "x".repeat(17 * 1024)})).is_err());
        assert!(contract_args(&json!({"t": "other"})).is_err());
    }

    #[test]
    fn an_app_file_must_name_a_real_contract() {
        let addr = "ab".repeat(20);
        assert_eq!(app_contract_from(format!("{{\"contract\":\"{}\"}}", addr.to_uppercase()).as_bytes()).unwrap(), addr);
        assert!(app_contract_from(br#"{"contract":"not a contract"}"#).is_err());
        assert!(app_contract_from(br#"{"contract":"abcd"}"#).is_err());
        assert!(app_contract_from(br#"{}"#).is_err());
        assert!(app_contract_from(b"nope").is_err());
    }

    #[test]
    fn page_titles_are_trimmed_and_cleaned() {
        assert_eq!(clean_title("  Hello\u{0007} world  "), "Hello world");
        assert_eq!(clean_title(&"a".repeat(300)).chars().count(), 100);
    }
}
