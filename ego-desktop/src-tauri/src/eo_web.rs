use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use axum::http::{header, HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};

use crate::eo_names::{valid_name, NameRecord, PeerAnswer};
use crate::site_mirror::SiteManifest;

pub const DEFAULT_PORT: u16 = crate::net::EO_WEB_PORT;
const SITE_PORT_FIRST: u16 = 50_000;
const SITE_PORT_LAST: u16 = 59_999;
const SITE_PORT_TRIES: u32 = 32;
pub const SEED_KEY_PREFIX: &str = "ego-eo-seed:";
const CACHE_MAX_BYTES: u64 = 1 << 30;
const CACHE_KEEP_SECS: i64 = 14 * 86_400;
const MANIFEST_FRESH_SECS: i64 = 600;
const MANIFEST_WAIT: Duration = Duration::from_secs(12);
const FILE_WAIT: Duration = Duration::from_secs(20);
const RESEND_AFTER: Duration = Duration::from_secs(4);
const POLL: Duration = Duration::from_millis(200);
const WANT_SECS: i64 = 120;
const MAX_SEEDS: usize = 8;
const SEED_EVERY_SECS: i64 = 1_800;
const SEED_FRESH_SECS: i64 = 3_600;
const UPKEEP_EVERY: Duration = Duration::from_secs(600);
const FETCHES_AT_ONCE: usize = 16;
const NAME_ASK_PEERS: usize = 8;
const NAME_WAIT: Duration = Duration::from_secs(5);
const AGREED_FRESH_SECS: i64 = 600;

static PORT: OnceLock<u16> = OnceLock::new();

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn configured_port() -> u16 {
    std::env::var("EGO_EO_WEB_PORT").ok().and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_PORT)
}

pub fn port() -> u16 {
    *PORT.get().unwrap_or(&configured_port())
}

pub fn host_url(name: &str) -> String {
    format!("http://{name}.eo.localhost:{}/", port())
}

pub fn url(name: &str) -> String {
    if ports_per_site() {
        if let Some(p) = site_port(name) {
            return format!("http://localhost:{p}/");
        }
    }
    host_url(name)
}

pub fn ports_per_site() -> bool {
    cfg!(target_os = "macos") || std::env::var("EGO_EO_SITE_PORTS").is_ok_and(|v| v.trim() == "1")
}

pub fn site_port_range() -> Option<(u16, u16)> {
    ports_per_site().then_some((SITE_PORT_FIRST, SITE_PORT_LAST))
}

fn site_ports() -> &'static Mutex<HashMap<String, u16>> {
    static PORTS: OnceLock<Mutex<HashMap<String, u16>>> = OnceLock::new();
    PORTS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn name_hash(name: &str) -> u32 {
    name.bytes().fold(0x811c_9dc5u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193))
}

fn preferred_port(name: &str, attempt: u32) -> u16 {
    let span = u32::from(SITE_PORT_LAST - SITE_PORT_FIRST) + 1;
    SITE_PORT_FIRST + (name_hash(name).wrapping_add(attempt.wrapping_mul(7_919)) % span) as u16
}

fn bind_site(port: u16) -> Option<Vec<std::net::TcpListener>> {
    let v4 = std::net::TcpListener::bind(std::net::SocketAddr::from(([127, 0, 0, 1], port))).ok()?;
    let mut all = vec![v4];
    match std::net::TcpListener::bind(std::net::SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, port))) {
        Ok(v6) => all.push(v6),
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => return None,
        Err(_) => {}
    }
    Some(all)
}

pub fn site_port(name: &str) -> Option<u16> {
    if !valid_name(name) {
        return None;
    }
    let mut ports = site_ports().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = ports.get(name) {
        return Some(*p);
    }
    for attempt in 0..SITE_PORT_TRIES {
        let p = preferred_port(name, attempt);
        if p == port() || ports.values().any(|&q| q == p) {
            continue;
        }
        let Some(listeners) = bind_site(p) else { continue };
        ports.insert(name.to_string(), p);
        for l in listeners {
            tauri::async_runtime::spawn(serve_site(l, name.to_string(), p));
        }
        return Some(p);
    }
    None
}

pub fn name_for_port(p: u16) -> Option<String> {
    site_ports().lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(_, &q)| q == p).map(|(n, _)| n.clone())
}

fn local_host(host: &str, p: u16) -> bool {
    let Some((h, pp)) = host.rsplit_once(':') else { return false };
    matches!(h.to_ascii_lowercase().as_str(), "localhost" | "127.0.0.1" | "[::1]") && pp == p.to_string()
}

async fn serve_site(listener: std::net::TcpListener, name: String, p: u16) {
    if listener.set_nonblocking(true).is_err() {
        return;
    }
    let app = axum::Router::new().fallback(move |headers: HeaderMap, uri: Uri| {
        let name = name.clone();
        async move {
            let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
            if !local_host(host, p) {
                return page(StatusCode::NOT_FOUND, "Ego sites", "This address only answers on this computer.");
            }
            site_response(&name, &uri).await
        }
    });
    match axum::Server::from_tcp(listener) {
        Ok(b) => {
            if let Err(e) = b.serve(app.into_make_service()).await {
                eprintln!("[EoWeb] the gateway for one site stopped on port {p}: {e}");
            }
        }
        Err(e) => eprintln!("[EoWeb] could not serve a site on port {p}: {e}"),
    }
}

pub fn name_from_host(host: &str) -> Option<String> {
    let host = host.split(':').next()?.trim_end_matches('.').to_ascii_lowercase();
    let host = host.strip_suffix(".localhost").unwrap_or(&host);
    let label = host.strip_suffix(".eo")?;
    let label = label.strip_prefix("www.").unwrap_or(label);
    valid_name(label).then(|| label.to_string())
}

fn root() -> PathBuf {
    crate::ledger::data_dir().join("eo-cache")
}

fn sites_dir() -> PathBuf {
    root().join("sites")
}

fn files_dir() -> PathBuf {
    root().join("files")
}

fn manifest_path(name: &str) -> Option<PathBuf> {
    valid_name(name).then(|| sites_dir().join(format!("{name}.json")))
}

fn valid_cid(cid: &str) -> bool {
    cid.len() == 71 && cid.starts_with("egocid1") && cid[7..].bytes().all(|b| b.is_ascii_hexdigit())
}

fn cached_path(cid: &str) -> Option<PathBuf> {
    valid_cid(cid).then(|| files_dir().join(cid))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Settings {
    share: bool,
}

fn settings_path() -> PathBuf {
    root().join("settings.json")
}

pub fn sharing() -> bool {
    std::fs::read(settings_path())
        .ok()
        .and_then(|b| serde_json::from_slice::<Settings>(&b).ok())
        .map(|s| s.share)
        .unwrap_or(true)
}

pub fn set_sharing(on: bool) -> Result<(), String> {
    let _ = std::fs::create_dir_all(root());
    let bytes = serde_json::to_vec(&Settings { share: on }).map_err(|e| e.to_string())?;
    crate::utils::atomic_write(&settings_path(), &bytes).map_err(|e| e.to_string())?;
    if !on {
        seeds().lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    Ok(())
}

fn want_files() -> &'static Mutex<HashMap<String, i64>> {
    static M: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

fn want_sites() -> &'static Mutex<HashMap<String, (String, i64)>> {
    static M: OnceLock<Mutex<HashMap<String, (String, i64)>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

fn last_check() -> &'static Mutex<HashMap<String, i64>> {
    static M: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

fn used() -> &'static Mutex<HashMap<String, i64>> {
    static M: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

fn seeds() -> &'static Mutex<HashMap<String, (Vec<String>, i64)>> {
    static M: OnceLock<Mutex<HashMap<String, (Vec<String>, i64)>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

fn seeded() -> &'static Mutex<HashMap<String, i64>> {
    static M: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

fn name_asks() -> &'static Mutex<HashMap<String, (i64, HashSet<String>, Vec<PeerAnswer>)>> {
    static M: OnceLock<Mutex<HashMap<String, (i64, HashSet<String>, Vec<PeerAnswer>)>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

fn agreed() -> &'static Mutex<HashMap<String, (Option<NameRecord>, i64)>> {
    static M: OnceLock<Mutex<HashMap<String, (Option<NameRecord>, i64)>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn name_answer(name: &str) -> Option<PeerAnswer> {
    let next = crate::chain_db::latest_block_info().0.saturating_add(1);
    if !valid_name(name) || !crate::eo_names::active_at(next) || !crate::eo_names::complete() || !crate::eo_names::synced() {
        return None;
    }
    let mut a = PeerAnswer {
        name: name.to_string(),
        answerer: crate::ledger::Ledger::load().address,
        record: crate::eo_names::record(name),
        cursor: crate::eo_names::cursor(),
        pubkey: String::new(),
        signature: String::new(),
    };
    if a.answerer.is_empty() {
        return None;
    }
    let (pubkey, signature) = crate::sharding::sign_as_node(&crate::eo_names::answer_bytes(&a))?;
    a.pubkey = pubkey;
    a.signature = signature;
    Some(a)
}

pub fn on_name_answer(a: PeerAnswer) {
    let now = now();
    let mut map = name_asks().lock().unwrap_or_else(|e| e.into_inner());
    let Some((at, asked, got)) = map.get_mut(&a.name) else { return };
    if now - *at > WANT_SECS || !asked.contains(&a.answerer) || got.iter().any(|g| g.answerer == a.answerer) {
        return;
    }
    if crate::eo_names::answer_signed(&a) {
        got.push(a);
    }
}

pub(crate) async fn chain_record(name: &str) -> Result<Option<NameRecord>, String> {
    let n = name.to_string();
    let (complete, local, me, peers) = tokio::task::spawn_blocking(move || {
        (crate::eo_names::complete(), crate::eo_names::record(&n), crate::ledger::Ledger::load().address, crate::p2p::load_peer_cache())
    })
    .await
    .map_err(|e| e.to_string())?;
    if complete {
        return Ok(local);
    }
    let now = now();
    if let Some((rec, at)) = agreed().lock().unwrap_or_else(|e| e.into_inner()).get(name).cloned() {
        if now - at < AGREED_FRESH_SECS {
            return Ok(rec);
        }
    }
    let mut by_addr: HashMap<String, Vec<String>> = HashMap::new();
    for p in peers.into_iter().filter(|p| !p.address.is_empty() && p.address != me && !p.endpoint.is_empty()) {
        by_addr.entry(p.address).or_default().push(p.endpoint);
    }
    let mut addrs: Vec<String> = by_addr.keys().cloned().collect();
    {
        use rand::seq::SliceRandom;
        addrs.shuffle(&mut rand::thread_rng());
    }
    addrs.truncate(NAME_ASK_PEERS);
    if addrs.len() < 2 || me.is_empty() {
        return Err("Not enough other computers are connected yet to confirm who owns this name.".into());
    }
    name_asks()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(name.to_string(), (now, addrs.iter().cloned().collect(), Vec::new()));
    let msg = crate::p2p::P2PMessage::EoNameQuery {
        name: name.to_string(),
        requester_addr: me,
        requester_endpoint: crate::p2p::get_public_endpoint().await,
    };
    for addr in &addrs {
        let eps = by_addr.get(addr).cloned().unwrap_or_default();
        let msg = msg.clone();
        tokio::spawn(async move {
            let _ = crate::p2p::send_message_any(&eps, &msg).await;
        });
    }
    let started = tokio::time::Instant::now();
    let count = || name_asks().lock().unwrap_or_else(|e| e.into_inner()).get(name).map(|(_, _, g)| g.len()).unwrap_or(0);
    while started.elapsed() < NAME_WAIT {
        let n = count();
        if n >= 3 || (n >= 2 && started.elapsed() >= Duration::from_secs(2)) {
            break;
        }
        tokio::time::sleep(POLL).await;
    }
    let got = name_asks().lock().unwrap_or_else(|e| e.into_inner()).get(name).map(|(_, _, g)| g.clone()).unwrap_or_default();
    match crate::eo_names::agree(&got) {
        Some(rec) => {
            agreed().lock().unwrap_or_else(|e| e.into_inner()).insert(name.to_string(), (rec.clone(), now));
            Ok(rec)
        }
        None if got.len() < 2 => Err("Not enough other computers answered to confirm who owns this name. Try again shortly.".into()),
        None => Err("Other computers disagree about this name right now. Try again shortly.".into()),
    }
}

fn fetch_slots() -> &'static tokio::sync::Semaphore {
    static S: OnceLock<tokio::sync::Semaphore> = OnceLock::new();
    S.get_or_init(|| tokio::sync::Semaphore::new(FETCHES_AT_ONCE))
}

fn wanted_recently(map: &Mutex<HashMap<String, i64>>, key: &str, now: i64) -> bool {
    map.lock().unwrap_or_else(|e| e.into_inner()).get(key).is_some_and(|at| now - at < WANT_SECS)
}

pub fn load_cached(name: &str) -> Option<SiteManifest> {
    serde_json::from_slice(&std::fs::read(manifest_path(name)?).ok()?).ok()
}

fn read_cached_file(cid: &str) -> Option<Vec<u8>> {
    std::fs::read(cached_path(cid)?).ok()
}

pub(crate) fn verified_cached_file(cid: &str) -> Option<Vec<u8>> {
    read_cached_file(cid).filter(|d| crate::commands::hosting::cid_of(d) == cid)
}

pub fn has_cached(cid: &str) -> bool {
    cached_path(cid).is_some_and(|p| p.exists())
}

pub fn cached_file(cid: &str) -> Option<Vec<u8>> {
    if !sharing() {
        return None;
    }
    read_cached_file(cid)
}

pub fn store_file(cid: &str, data: &[u8]) -> bool {
    if !wanted_recently(want_files(), cid, now()) {
        return false;
    }
    if data.len() as u64 > crate::site_mirror::MAX_FILE_BYTES || crate::commands::hosting::cid_of(data) != cid {
        return false;
    }
    let Some(path) = cached_path(cid) else { return false };
    let _ = std::fs::create_dir_all(files_dir());
    let ok = path.exists() || crate::utils::atomic_write(&path, data).is_ok();
    if ok {
        want_files().lock().unwrap_or_else(|e| e.into_inner()).remove(cid);
    }
    ok
}

pub fn acceptable(m: &SiteManifest, chain_owner: Option<&str>) -> bool {
    crate::site_mirror::well_formed(m) && crate::site_mirror::signed_by_owner(m) && chain_owner == Some(m.owner.as_str())
}

pub fn accept_manifest(m: SiteManifest) {
    let now = now();
    let asked = want_sites()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&m.name)
        .is_some_and(|(owner, at)| *owner == m.owner && now - at < WANT_SECS);
    if !asked || !acceptable(&m, Some(m.owner.as_str())) {
        return;
    }
    if load_cached(&m.name).is_some_and(|old| old.owner == m.owner && old.updated_at >= m.updated_at) {
        return;
    }
    let Some(path) = manifest_path(&m.name) else { return };
    let _ = std::fs::create_dir_all(sites_dir());
    if let Ok(bytes) = serde_json::to_vec(&m) {
        if crate::utils::atomic_write(&path, &bytes).is_ok() {
            eprintln!("[EoWeb] {}.eo: got its file list ({} files) from the network", m.name, m.files.len());
        }
    }
}

pub fn manifest_to_share(me: &str, owner: &str, name: &str) -> Option<SiteManifest> {
    if me.is_empty() || !valid_name(name) {
        return None;
    }
    if owner == me {
        return crate::site_mirror::own_manifest(me, name);
    }
    crate::site_mirror::held_manifest(owner, name)
        .or_else(|| sharing().then(|| load_cached(name)).flatten().filter(|m| m.owner == owner))
}

pub fn on_seed_record(key: &str, value: &[u8]) {
    let Some(name) = key.strip_prefix(SEED_KEY_PREFIX).filter(|n| valid_name(n)) else { return };
    let Ok(list) = serde_json::from_slice::<Vec<String>>(value) else { return };
    let mut addrs: Vec<String> = Vec::new();
    for a in list.into_iter().filter(|a| crate::eo_names::valid_addr(a)) {
        if !addrs.contains(&a) && addrs.len() < MAX_SEEDS {
            addrs.push(a);
        }
    }
    seeds().lock().unwrap_or_else(|e| e.into_inner()).insert(name.to_string(), (addrs, now()));
}

pub(crate) fn known_seeds(name: &str) -> Vec<String> {
    let now = now();
    seeds()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(name)
        .filter(|(_, at)| now - at < SEED_FRESH_SECS)
        .map(|(a, _)| a.clone())
        .unwrap_or_default()
}

pub(crate) fn ask_seeds(name: &str) {
    if let Some(tx) = crate::p2p::DHT_CMD_TX.get() {
        let _ = tx.try_send(crate::p2p::DhtCommand::GetPeers { key: format!("{SEED_KEY_PREFIX}{name}") });
    }
}

pub fn seed_list(me: &str, known: &[String]) -> Vec<String> {
    let mut out = vec![me.to_string()];
    for a in known {
        if out.len() >= MAX_SEEDS {
            break;
        }
        if !out.contains(a) {
            out.push(a.clone());
        }
    }
    out
}

fn announce_seed(name: &str, me: &str) {
    if me.is_empty() || !sharing() {
        return;
    }
    let now = now();
    {
        let mut map = seeded().lock().unwrap_or_else(|e| e.into_inner());
        if map.get(name).is_some_and(|at| now - at < SEED_EVERY_SECS) {
            return;
        }
        map.insert(name.to_string(), now);
    }
    let list = seed_list(me, &known_seeds(name));
    if let (Some(tx), Ok(value)) = (crate::p2p::DHT_CMD_TX.get(), serde_json::to_vec(&list)) {
        let _ = tx.try_send(crate::p2p::DhtCommand::PutPeer { key: format!("{SEED_KEY_PREFIX}{name}"), value });
    }
}

fn sources(me: &str, owner: &str, name: &str) -> Vec<String> {
    let mut out = vec![owner.to_string()];
    out.extend(crate::chain_db::hosting_plan_hosts(owner));
    out.extend(known_seeds(name));
    let mut seen = HashSet::new();
    out.retain(|a| a != me && !a.is_empty() && seen.insert(a.clone()));
    out
}

fn endpoints_for(peers: &[crate::p2p::PeerEntry], addr: &str) -> Vec<String> {
    let mut eps: Vec<String> = peers.iter().filter(|p| p.address == addr && !p.endpoint.is_empty()).map(|p| p.endpoint.clone()).collect();
    if let Some(ep) = crate::p2p::dht_endpoint(addr) {
        if !eps.contains(&ep) {
            eps.push(ep);
        }
    }
    eps
}

pub(crate) async fn send_all(me: &str, to: &[String], msg: &crate::p2p::P2PMessage, last_try: bool) {
    let peers = tokio::task::spawn_blocking(crate::p2p::load_peer_cache).await.unwrap_or_default();
    for addr in to {
        let eps = endpoints_for(&peers, addr);
        if eps.is_empty() {
            crate::p2p::lookup_dht_endpoint(addr);
        }
        let sent = !eps.is_empty() && crate::p2p::send_message_any(&eps, msg).await.is_ok();
        if !sent && last_try {
            crate::commands::messenger::deposit_in_relay_inbox(me, addr, msg).await;
        }
    }
}

async fn ask_until<T, F>(me: &str, owner: &str, name: &str, msg: crate::p2p::P2PMessage, wait: Duration, mut done: F) -> Option<T>
where
    F: FnMut() -> Option<T>,
{
    let to = tokio::task::spawn_blocking({
        let (me, owner, name) = (me.to_string(), owner.to_string(), name.to_string());
        move || sources(&me, &owner, &name)
    })
    .await
    .unwrap_or_default();
    if to.is_empty() {
        return done();
    }
    send_all(me, &to, &msg, false).await;
    let started = tokio::time::Instant::now();
    let mut resent = false;
    while started.elapsed() < wait {
        if let Some(v) = done() {
            return Some(v);
        }
        if !resent && started.elapsed() >= RESEND_AFTER {
            resent = true;
            let to = tokio::task::spawn_blocking({
                let (me, owner, name) = (me.to_string(), owner.to_string(), name.to_string());
                move || sources(&me, &owner, &name)
            })
            .await
            .unwrap_or(to.clone());
            send_all(me, &to, &msg, true).await;
        }
        tokio::time::sleep(POLL).await;
    }
    done()
}

async fn manifest_for(me: &str, owner: &str, name: &str) -> Option<SiteManifest> {
    let (me_s, owner_s, name_s) = (me.to_string(), owner.to_string(), name.to_string());
    let local = tokio::task::spawn_blocking(move || {
        if owner_s == me_s {
            return (crate::site_mirror::own_manifest(&me_s, &name_s), None);
        }
        (crate::site_mirror::held_manifest(&owner_s, &name_s), load_cached(&name_s).filter(|m| m.owner == owner_s))
    })
    .await
    .unwrap_or((None, None));
    if let (Some(m), _) = local {
        return Some(m);
    }
    let cached = local.1;
    let now = now();
    let stale = {
        let mut map = last_check().lock().unwrap_or_else(|e| e.into_inner());
        let stale = !map.get(name).is_some_and(|at| now - at < MANIFEST_FRESH_SECS);
        if stale {
            map.insert(name.to_string(), now);
        }
        stale
    };
    if !stale && cached.is_some() {
        return cached;
    }
    ask_seeds(name);
    want_sites().lock().unwrap_or_else(|e| e.into_inner()).insert(name.to_string(), (owner.to_string(), now));
    let my_ep = crate::p2p::get_public_endpoint().await;
    let msg = crate::p2p::P2PMessage::SiteManifestRequest {
        owner: owner.to_string(),
        name: name.to_string(),
        requester_addr: me.to_string(),
        requester_endpoint: my_ep,
    };
    if let Some(c) = cached {
        let (me, owner, name) = (me.to_string(), owner.to_string(), name.to_string());
        tokio::spawn(async move {
            let _ = ask_until(&me, &owner, &name, msg, MANIFEST_WAIT, || None::<()>).await;
        });
        return Some(c);
    }
    let (owner_c, name_c) = (owner.to_string(), name.to_string());
    ask_until(me, owner, name, msg, MANIFEST_WAIT, move || load_cached(&name_c).filter(|m| m.owner == owner_c)).await
}

async fn file_for(me: &str, owner: &str, name: &str, cid: &str) -> Option<Vec<u8>> {
    let (me_s, owner_s, cid_s) = (me.to_string(), owner.to_string(), cid.to_string());
    let local = tokio::task::spawn_blocking(move || {
        if owner_s == me_s {
            if let Some(d) = crate::site_mirror::own_file(&me_s, &cid_s) {
                return Some(d);
            }
        }
        crate::site_mirror::held_file(&cid_s).or_else(|| read_cached_file(&cid_s))
    })
    .await
    .ok()
    .flatten();
    if local.is_some() {
        return local;
    }
    let _slot = fetch_slots().acquire().await.ok()?;
    if let Some(d) = read_cached_file(cid) {
        return Some(d);
    }
    want_files().lock().unwrap_or_else(|e| e.into_inner()).insert(cid.to_string(), now());
    let my_ep = crate::p2p::get_public_endpoint().await;
    let msg = crate::p2p::P2PMessage::SiteFileRequest {
        cid: cid.to_string(),
        owner: owner.to_string(),
        requester_addr: me.to_string(),
        requester_endpoint: my_ep,
    };
    let c = cid.to_string();
    let got = ask_until(me, owner, name, msg, FILE_WAIT, move || read_cached_file(&c)).await;
    if got.is_some() {
        announce_seed(name, me);
    }
    got
}

fn page(status: StatusCode, title: &str, body: &str) -> Response {
    let html = format!(
        "<!doctype html><meta charset=utf-8><title>{t}</title><body style=\"font-family:system-ui;background:#0b0f14;color:#e5e7eb;display:flex;align-items:center;justify-content:center;height:100vh;margin:0\"><div style=\"max-width:460px;text-align:center\"><h2>{t}</h2><p style=\"color:#9ca3af\">{b}</p></div></body>",
        t = html_escape(title),
        b = html_escape(body)
    );
    let mut resp = (status, html).into_response();
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    resp
}

fn start_page() -> Response {
    let html = "<!doctype html><meta charset=utf-8><title>New tab</title><body style=\"font-family:system-ui,-apple-system,Segoe UI,sans-serif;background:#0b0f14;color:#e5e7eb;display:flex;align-items:center;justify-content:center;height:calc(100vh - 80px);margin:0\"><div style=\"max-width:520px;text-align:center\"><div style=\"font-size:34px;font-weight:700;letter-spacing:-0.5px\">Ego <span style=\"color:#d2eb2b\">Browser</span></div><p style=\"color:#9ca3af;font-size:15px;line-height:1.6\">Type a .eo name, a web address or a search in the bar above.</p><p style=\"color:#6b7280;font-size:13px\">.eo sites come straight from the computers that keep them.</p></div></body>";
    let mut resp = (StatusCode::OK, html).into_response();
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    resp
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

async fn handler(headers: HeaderMap, uri: Uri) -> Response {
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    let Some(name) = name_from_host(host) else {
        if uri.path() == "/" && host.split(':').next() == Some("localhost") {
            return start_page();
        }
        return page(
            StatusCode::NOT_FOUND,
            "Ego sites",
            &format!("Open an Ego site as http://NAME.eo.localhost:{}/", port()),
        );
    };
    site_response(&name, &uri).await
}

async fn site_response(name: &str, uri: &Uri) -> Response {
    match serve(name, uri.path()).await {
        Ok((bytes, mime)) => {
            let mut resp = (StatusCode::OK, bytes).into_response();
            let h = resp.headers_mut();
            if let Ok(v) = HeaderValue::from_str(&mime) {
                h.insert(header::CONTENT_TYPE, v);
            }
            h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            resp
        }
        Err((status, title, body)) => page(status, &title, &body),
    }
}

pub(crate) type Failure = (StatusCode, String, String);

pub(crate) async fn resolve(name: &str, own_preview: bool) -> Result<(String, String, SiteManifest), Failure> {
    let n = name.to_string();
    let (me, own_site, on, synced) = tokio::task::spawn_blocking(move || {
        let me = crate::ledger::Ledger::load().address;
        let own_site = own_preview && crate::site_mirror::own_manifest(&me, &n).is_some();
        let on = crate::eo_names::active_at(crate::chain_db::latest_block_info().0.saturating_add(1));
        (me, own_site, on, crate::eo_names::synced())
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, "Error".to_string(), e.to_string()))?;
    let rec = if on { chain_record(name).await } else { Ok(None) };
    let now = now();
    let owner = match &rec {
        Ok(Some(r)) if now <= r.expires_at => Some(r.owner.clone()),
        _ => None,
    }
    .or_else(|| own_site.then(|| me.clone()));
    let Some(owner) = owner else {
        let body = if !on {
            ".eo names switch on with a coming Ego Desktop release. Until then only sites published on this computer open here.".to_string()
        } else if let Err(e) = rec {
            e
        } else if synced {
            format!("Nobody owns {name}.eo on the Ego chain right now.")
        } else {
            format!("This computer is still reading .eo names from the chain. Try {name}.eo again shortly.")
        };
        return Err((StatusCode::NOT_FOUND, format!("{name}.eo"), body));
    };
    if me.is_empty() {
        return Err((StatusCode::SERVICE_UNAVAILABLE, format!("{name}.eo"), "Create or open a wallet first.".into()));
    }
    let m = manifest_for(&me, &owner, name).await.ok_or_else(|| {
        (
            StatusCode::GATEWAY_TIMEOUT,
            format!("{name}.eo"),
            "No computer that keeps this site answered yet. It may be offline; try again in a minute.".to_string(),
        )
    })?;
    Ok((me, owner, m))
}

pub(crate) async fn fetch(me: &str, owner: &str, name: &str, cid: &str) -> Option<Vec<u8>> {
    file_for(me, owner, name, cid).await
}

pub(crate) fn read_range(cid: &str, offset: u64, len: usize) -> Option<(u64, Vec<u8>)> {
    use std::io::{Read, Seek, SeekFrom};
    let path = crate::site_mirror::held_path(cid).or_else(|| cached_path(cid).filter(|p| p.exists()))?;
    let mut file = std::fs::File::open(path).ok()?;
    let total = file.metadata().ok()?.len();
    let start = offset.min(total);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::with_capacity(len.min((total - start) as usize));
    file.take(len as u64).read_to_end(&mut buf).ok()?;
    Some((total, buf))
}

async fn serve(name: &str, path: &str) -> Result<(Vec<u8>, String), Failure> {
    let (me, owner, m) = resolve(name, true).await?;
    let f = crate::site_mirror::lookup(&m, path)
        .cloned()
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Not found".to_string(), format!("{path} is not part of {name}.eo.")))?;
    let bytes = file_for(&me, &owner, name, &f.cid).await.ok_or_else(|| {
        (
            StatusCode::GATEWAY_TIMEOUT,
            format!("{name}.eo"),
            format!("{} could not be fetched from the network yet. Try again in a minute.", f.path),
        )
    })?;
    used().lock().unwrap_or_else(|e| e.into_inner()).insert(name.to_string(), now());
    let mime = if f.mime.is_empty() || !f.mime.is_ascii() {
        crate::rpc::mime_from_path(std::path::Path::new(&f.path)).to_string()
    } else {
        f.mime.clone()
    };
    Ok((bytes, mime))
}

fn upkeep(me: &str) {
    let now = now();
    let used_now = used().lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut sites: Vec<(String, i64, SiteManifest)> = Vec::new();
    for entry in std::fs::read_dir(sites_dir()).into_iter().flatten().flatten() {
        let path = entry.path();
        let Some(name) = path.file_stem().and_then(|s| s.to_str()).map(str::to_string) else { continue };
        let Some(m) = load_cached(&name) else {
            let _ = std::fs::remove_file(&path);
            continue;
        };
        let touched = entry.metadata().ok().and_then(|md| md.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
        let last = used_now.get(&name).copied().unwrap_or(touched).max(touched);
        let owner_now = crate::eo_names::owner_of(&name, now);
        let authoritative = crate::eo_names::complete() && crate::eo_names::synced();
        if now - last > CACHE_KEEP_SECS || (authoritative && owner_now.as_deref() != Some(m.owner.as_str())) {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        sites.push((name, last, m));
    }
    sites.sort_by_key(|(_, last, _)| std::cmp::Reverse(*last));
    let mut keep: HashSet<String> = HashSet::new();
    let mut total = 0u64;
    let mut kept_sites = Vec::new();
    for (name, _, m) in sites {
        let size: u64 = m.files.iter().filter(|f| !keep.contains(&f.cid)).map(|f| f.size).sum();
        if total + size > CACHE_MAX_BYTES && !kept_sites.is_empty() {
            if let Some(p) = manifest_path(&name) {
                let _ = std::fs::remove_file(p);
            }
            continue;
        }
        total += size;
        keep.extend(m.files.iter().map(|f| f.cid.clone()));
        kept_sites.push((name, m));
    }
    for entry in std::fs::read_dir(files_dir()).into_iter().flatten().flatten() {
        let cid = entry.file_name().to_string_lossy().to_string();
        if !keep.contains(&cid) && !wanted_recently(want_files(), &cid, now) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    for (name, m) in kept_sites {
        if m.files.iter().all(|f| cached_path(&f.cid).is_some_and(|p| p.exists())) {
            announce_seed(&name, me);
        }
    }
    want_files().lock().unwrap_or_else(|e| e.into_inner()).retain(|_, at| now - *at < WANT_SECS);
    want_sites().lock().unwrap_or_else(|e| e.into_inner()).retain(|_, (_, at)| now - *at < WANT_SECS);
}

pub async fn start() {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], configured_port()));
    let app = axum::Router::new().fallback(handler);
    let server = match axum::Server::try_bind(&addr) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("[EoWeb] could not open the .eo site gateway on {addr}: {e}");
            return;
        }
    };
    let _ = PORT.set(addr.port());
    eprintln!("[EoWeb] .eo sites open at http://NAME.eo.localhost:{}/", addr.port());
    tokio::spawn(async {
        loop {
            tokio::time::sleep(UPKEEP_EVERY).await;
            let _ = tokio::task::spawn_blocking(|| {
                let me = crate::ledger::Ledger::load().address;
                upkeep(&me);
            })
            .await;
        }
    });
    if let Err(e) = server.serve(app.into_make_service()).await {
        eprintln!("[EoWeb] the .eo site gateway stopped: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn site_ports_are_stable_and_answer_only_local_hosts() {
        let a = preferred_port("example", 0);
        assert_eq!(a, preferred_port("example", 0));
        assert!((SITE_PORT_FIRST..=SITE_PORT_LAST).contains(&a));
        assert_ne!(a, preferred_port("example", 1));
        assert!(local_host("localhost:50001", 50001));
        assert!(local_host("127.0.0.1:50001", 50001));
        assert!(local_host("[::1]:50001", 50001));
        assert!(!local_host("evil.example:50001", 50001));
        assert!(!local_host("localhost:50002", 50001));
        assert!(!local_host("localhost", 50001));
    }

    #[test]
    fn a_site_port_maps_back_to_its_name_and_refuses_other_hosts() {
        use std::io::{Read, Write};
        assert!(site_port("ab").is_none());
        let p = site_port("porttest").expect("a free port");
        assert_eq!(site_port("porttest"), Some(p));
        assert_eq!(name_for_port(p).as_deref(), Some("porttest"));
        assert!(name_for_port(port()).is_none());
        let mut s = std::net::TcpStream::connect(("127.0.0.1", p)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        write!(s, "GET / HTTP/1.1
Host: evil.example:{p}
Connection: close

").unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        assert!(out.starts_with("HTTP/1.1 404"), "{out}");
        assert!(out.contains("only answers on this computer"), "{out}");
    }

    #[test]
    fn only_eo_hosts_name_a_site() {
        assert_eq!(name_from_host("myshop.eo.localhost:47401").as_deref(), Some("myshop"));
        assert_eq!(name_from_host("www.myshop.eo.localhost").as_deref(), Some("myshop"));
        assert_eq!(name_from_host("myshop.eo").as_deref(), Some("myshop"));
        assert_eq!(name_from_host("MyShop.EO.localhost:47401").as_deref(), Some("myshop"));
        assert_eq!(name_from_host("myshop.eo.localhost.").as_deref(), Some("myshop"));
        assert!(name_from_host("localhost:47401").is_none());
        assert!(name_from_host("127.0.0.1:47401").is_none());
        assert!(name_from_host("a.b.eo.localhost").is_none());
        assert!(name_from_host("ab.eo.localhost").is_none());
        assert!(name_from_host("myshop.com").is_none());
    }

    #[test]
    fn a_file_list_counts_only_when_the_chain_owner_signed_it() {
        let kp = ego_core::KeyPair::from_bytes(&[5; 32]).unwrap();
        let pk: [u8; 32] = kp.ed25519_public_key().as_bytes()[..32].try_into().unwrap();
        let owner = crate::market_chain::address_of(&pk);
        let mut m = SiteManifest {
            owner: owner.clone(),
            name: "myshop".into(),
            domain: "myshop.eo".into(),
            files: vec![crate::site_mirror::MirrorFile {
                path: "/index.html".into(),
                cid: format!("egocid1{}", hex::encode([1u8; 32])),
                mime: "text/html".into(),
                size: 10,
            }],
            updated_at: 10,
            ..SiteManifest::default()
        };
        m.pubkey = hex::encode(pk);
        m.signature = hex::encode(kp.sign_ed25519(&crate::site_mirror::signing_bytes(&m)).as_bytes());
        assert!(acceptable(&m, Some(&owner)));
        assert!(!acceptable(&m, None), "an unregistered name serves nothing from the network");
        assert!(!acceptable(&m, Some("egot1someoneelse0000000000000000000")), "only the name's owner on chain can publish it");
        let mut forged = m.clone();
        forged.files[0].cid = format!("egocid1{}", hex::encode([2u8; 32]));
        assert!(!acceptable(&forged, Some(&owner)), "a copy holder cannot swap a file");
    }

    #[test]
    fn a_seed_list_starts_with_this_computer_and_stays_short() {
        let others: Vec<String> = (0..20).map(|i| format!("egot1{:0>38}", i)).collect();
        let list = seed_list("egot1me000000000000000000000000000000", &others);
        assert_eq!(list.len(), MAX_SEEDS);
        assert_eq!(list[0], "egot1me000000000000000000000000000000");
        let again = seed_list(&others[0], &others);
        assert_eq!(again.iter().filter(|a| **a == others[0]).count(), 1);
    }

    #[test]
    fn only_real_content_ids_map_to_cache_files() {
        assert!(cached_path(&format!("egocid1{}", hex::encode([3u8; 32]))).is_some());
        assert!(cached_path("egocid1../../secret").is_none());
        assert!(cached_path("egocid1zz").is_none());
    }
}
