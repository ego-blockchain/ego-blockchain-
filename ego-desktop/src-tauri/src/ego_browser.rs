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

fn gateway_name(url: &Url) -> Option<String> {
    let host = url.host_str()?.to_ascii_lowercase();
    let rest = host.strip_suffix(".localhost")?;
    if url.port_or_known_default() != Some(crate::eo_web::port()) {
        return None;
    }
    crate::eo_web::name_from_host(rest)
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
    match eo_name(url) {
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

fn push(app: &AppHandle, id: u32) {
    let Some(w) = app.get_window(&label(id)) else { return };
    let (mut state, url) = {
        let t = tabs();
        let url = t.list.iter().find(|x| x.id == id).map(|x| x.url.clone());
        (serde_json::json!({ "active": t.active, "tabs": t.list }), url)
    };
    if let Some(sec) = url.and_then(|u| Url::parse(&u).ok()).and_then(|u| site_security(&u)) {
        state["sec"] = sec;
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
    let window = app.get_window(&label(tab)).ok_or("This tab is closed.")?;
    let me = crate::ledger::Ledger::load().address;
    if me.is_empty() {
        return Err("Open a wallet first.".into());
    }
    let text = format!(
        "{site}.eo wants to save data in Ego storage under your Ego address:

{me}

It can then add, change and delete its own records with your name on them. Other visitors can see records that are not private.

Allow {site}.eo?"
    );
    let allow = tokio::task::spawn_blocking(move || tauri::api::dialog::blocking::ask(Some(&window), "Ego Browser", text)).await.unwrap_or(false);
    if !allow {
        return Err("You didn't allow this site to save data.".into());
    }
    crate::site_db::set_consent(site, true);
    Ok(())
}

async fn db_call(app: &AppHandle, tab: u32, c: Command) -> Result<serde_json::Value, String> {
    let url = tabs().list.iter().find(|t| t.id == tab).map(|t| t.url.clone()).ok_or("This tab is closed.")?;
    let site = Url::parse(&url).ok().and_then(|u| gateway_name(&u)).ok_or("ego.db works on .eo sites only.")?;
    let consented = crate::site_db::consented(&site);
    match c.op.as_str() {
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
    fn page_titles_are_trimmed_and_cleaned() {
        assert_eq!(clean_title("  Hello\u{0007} world  "), "Hello world");
        assert_eq!(clean_title(&"a".repeat(300)).chars().count(), 100);
    }
}
