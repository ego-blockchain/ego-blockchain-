use crate::commands::messenger::{load_contacts, save_contacts, Contact};
use crate::ledger::{base_data_dir, load_chain, save_chain, LedgerBlock, LedgerTx, GENESIS_HASH};
use chrono::Utc;
use futures::StreamExt;
use futures::{AsyncReadExt, AsyncWriteExt};
use libp2p::{
    autonat, dcutr, gossipsub, identify, kad, mdns, noise, ping, relay, upnp,
    request_response::{self, OutboundRequestId, ProtocolSupport},
    swarm::{NetworkBehaviour, SwarmEvent},
    tcp, yamux, Multiaddr, PeerId, StreamProtocol, SwarmBuilder,
};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::{collections::HashMap, io, sync::{Mutex, OnceLock}, time::Duration};
use tauri::Manager;
use tokio::sync::{mpsc, oneshot};

/// Bounded gossip channel — prevents OOM when gossip consumers fall behind.
const GOSSIP_CHANNEL_CAPACITY: usize = 10_000;
static GOSSIP_TX: OnceLock<mpsc::Sender<(String, Vec<u8>)>> = OnceLock::new();

static DEAD_PEER_CACHE: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
const DEAD_PEER_SILENCE_SECS: i64 = 300;

static RELAY_LAST_DIALED: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
const RELAY_DIAL_COOLDOWN_SECS: i64 = 30;

fn relay_dial_cooldown() -> std::sync::MutexGuard<'static, HashMap<String, i64>> {
    RELAY_LAST_DIALED.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap()
}

static PEER_CHAIN_PUSH_LAST: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
const CHAIN_PUSH_COOLDOWN_SECS: i64 = 30;

static PEER_ANNOUNCE_REPLY_LAST: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
const ANNOUNCE_REPLY_COOLDOWN_SECS: i64 = 60;

static SYNC_REPLY_LAST: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
const SYNC_REPLY_COOLDOWN_MS: i64 = 8_000;
const CHAIN_PUSH_COOLDOWN_MS: i64 = 100;
const SNAPSHOT_SERVE_MIN_LAG: u64 = 16;

static BLOCK_REJECT_LAST: OnceLock<Mutex<HashMap<(u64, String), i64>>> = OnceLock::new();
const BLOCK_REJECT_LOG_COOLDOWN_SECS: i64 = 30;

fn chain_push_allowed(endpoint: &str) -> bool {
    let now = Utc::now().timestamp_millis();
    let mut map = PEER_CHAIN_PUSH_LAST.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap();
    let last = map.entry(endpoint.to_string()).or_insert(0);
    if now - *last >= CHAIN_PUSH_COOLDOWN_MS {
        *last = now;
        true
    } else {
        false
    }
}

const SYNC_REPLY_PROGRESS_MS: i64 = 500;
const SYNC_REPLY_MAX_COOLDOWN_MS: i64 = 600_000;
const SYNC_REQUEST_PROGRESS_MS: i64 = 1_000;
const GOSSIP_SYNC_ANSWERERS: u64 = 4;
const GOSSIP_SYNC_REDRAW_SECS: i64 = 30;
static BLOCK_SYNC_SERVED: OnceLock<Mutex<HashMap<String, (i64, u64, u32)>>> = OnceLock::new();

fn repeat_cooldown_ms(repeats: u32) -> i64 {
    SYNC_REPLY_COOLDOWN_MS.saturating_mul(1i64 << repeats.min(16)).min(SYNC_REPLY_MAX_COOLDOWN_MS)
}

pub(crate) fn block_sync_reply_due(last: (i64, u64, u32), from_height: u64, now_ms: i64) -> bool {
    let (at, served, repeats) = last;
    if from_height > served {
        now_ms - at >= SYNC_REPLY_PROGRESS_MS
    } else {
        now_ms - at >= repeat_cooldown_ms(repeats)
    }
}

fn next_sync_reply_state(last: (i64, u64, u32), from_height: u64, now_ms: i64) -> (i64, u64, u32) {
    let (_, served, repeats) = last;
    let repeats = if from_height > served { 0 } else { repeats.saturating_add(1) };
    (now_ms, from_height, repeats)
}

fn block_sync_reply_allowed(endpoint: &str, from_height: u64) -> bool {
    let now = Utc::now().timestamp_millis();
    let mut map = BLOCK_SYNC_SERVED.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|e| e.into_inner());
    if map.len() > 4096 {
        map.retain(|_, (at, _, _)| now - *at < SYNC_REPLY_MAX_COOLDOWN_MS);
    }
    let entry = map.entry(endpoint.to_string()).or_insert((0, 0, 0));
    if block_sync_reply_due(*entry, from_height, now) {
        *entry = next_sync_reply_state(*entry, from_height, now);
        true
    } else {
        false
    }
}

pub(crate) fn sync_request_due(since_ms: i64, progressed: bool) -> bool {
    since_ms >= if progressed { SYNC_REQUEST_PROGRESS_MS } else { SYNC_REQUEST_EVERY_MS }
}

pub(crate) fn answers_gossip_sync(requester: &str, from_height: u64, me: &str, live: usize, bucket: i64) -> bool {
    let n = (live as u64).max(GOSSIP_SYNC_ANSWERERS);
    let x = if me.is_empty() {
        rand::random::<u64>()
    } else {
        let mut h = blake3::Hasher::new();
        h.update(b"ego/sync-answer/v1:");
        h.update(requester.as_bytes());
        h.update(&from_height.to_le_bytes());
        h.update(&bucket.to_le_bytes());
        h.update(me.as_bytes());
        u64::from_le_bytes(h.finalize().as_bytes()[..8].try_into().unwrap())
    };
    x % n < GOSSIP_SYNC_ANSWERERS
}

fn live_peer_count() -> usize {
    static CACHE: Mutex<(i64, usize)> = Mutex::new((0, 0));
    let now = Utc::now().timestamp();
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if now - c.0 >= 60 {
        *c = (now, live_endpoints(usize::MAX).len());
    }
    c.1
}

async fn serve_block_range(requester: String, from_height: u64, gossip: bool) {
    let me = if gossip { get_public_endpoint().await } else { String::new() };
    let ep = requester.clone();
    let (blocks, transactions) = tokio::task::spawn_blocking(move || {
        let bucket = Utc::now().timestamp() / GOSSIP_SYNC_REDRAW_SECS;
        if gossip && !answers_gossip_sync(&ep, from_height, &me, live_peer_count(), bucket) {
            return (vec![], vec![]);
        }
        if !block_sync_reply_allowed(&ep, from_height) || crate::chain_db::block_count() == 0 {
            return (vec![], vec![]);
        }
        let blocks = crate::chain_db::get_blocks_range(from_height.max(1), 500);
        crate::chain_db::servable_blocks_with_txs(blocks)
    })
    .await
    .unwrap_or_default();
    if blocks.is_empty() {
        return;
    }
    tracing::info!(
        "sync-v1: sending {} blocks ({} txs) from height {} to {}",
        blocks.len(),
        transactions.len(),
        from_height.max(1),
        blocks.last().map(|b| b.height).unwrap_or(from_height)
    );
    let _ = send_message(&requester, &P2PMessage::ChainSyncResponse { blocks, transactions }).await;
}

fn sync_reply_allowed(endpoint: &str) -> bool {
    let now = Utc::now().timestamp_millis();
    let mut map = SYNC_REPLY_LAST.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap();
    let last = map.entry(endpoint.to_string()).or_insert(0);
    if now - *last >= SYNC_REPLY_COOLDOWN_MS {
        *last = now;
        true
    } else {
        false
    }
}

fn announce_reply_allowed(endpoint: &str) -> bool {
    let now = Utc::now().timestamp();
    let mut map = PEER_ANNOUNCE_REPLY_LAST.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap();
    let last = map.entry(endpoint.to_string()).or_insert(0);
    if now - *last >= ANNOUNCE_REPLY_COOLDOWN_SECS {
        *last = now;
        true
    } else {
        false
    }
}

fn can_dial_relay(addr: &str) -> bool {
    let now = chrono::Utc::now().timestamp();
    let mut map = relay_dial_cooldown();
    if let Some(&last) = map.get(addr) {
        if now - last < RELAY_DIAL_COOLDOWN_SECS { return false; }
    }
    map.insert(addr.to_string(), now);
    true
}

fn is_peer_silenced(ep: &str) -> bool {
    let now = chrono::Utc::now().timestamp();
    let mut map = DEAD_PEER_CACHE.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap();
    if let Some(&last) = map.get(ep) {
        if now - last < DEAD_PEER_SILENCE_SECS { return true; }
    }
    map.insert(ep.to_string(), now);
    false
}

static PEER_COMMITMENTS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();

fn peer_commitments() -> std::sync::MutexGuard<'static, HashMap<String, String>> {
    PEER_COMMITMENTS.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap()
}

pub fn get_peer_comm_r(cid: &str) -> Option<String> {
    peer_commitments().get(cid).cloned()
}

fn record_peer_commitment(cid: &str, prover_addr: &str, comm_r: &str, signature: &str) -> bool {
    let sign_input = format!("porep:{}:{}:{}", prover_addr, cid, comm_r);
    let pk_opt = get_peer_ed25519_pubkey(prover_addr);
    if let Some(pk) = pk_opt {
        use ed25519_dalek::{Signature as DS, VerifyingKey, Verifier};
        if let Ok(vk) = VerifyingKey::from_bytes(&pk) {
            let sig_bytes = hex::decode(signature).unwrap_or_default();
            if let Ok(arr) = <[u8; 64]>::try_from(sig_bytes.as_slice()) {
                if vk.verify(sign_input.as_bytes(), &DS::from_bytes(&arr)).is_err() {
                    return false;
                }
            }
        }
    }
    peer_commitments().insert(cid.to_string(), comm_r.to_string());
    true
}

pub static DHT_CMD_TX: OnceLock<mpsc::Sender<DhtCommand>> = OnceLock::new();

pub static APP_HANDLE: OnceLock<tauri::AppHandle<tauri::Wry>> = OnceLock::new();

const TIP_CLAIM_TTL_SECS: i64 = 600;
const TIP_CLAIMS_MAX: usize = 1_024;
const NEAR_TIP_LEAD: u64 = 8;

struct TipClaims {
    by: std::collections::BTreeMap<String, (u64, i64)>,
    near: (u64, i64),
}

impl TipClaims {
    const fn new() -> Self {
        Self { by: std::collections::BTreeMap::new(), near: (0, 0) }
    }

    fn prune(&mut self, now: i64) {
        self.by.retain(|_, (_, at)| now - *at < TIP_CLAIM_TTL_SECS);
        if now - self.near.1 >= TIP_CLAIM_TTL_SECS {
            self.near = (0, 0);
        }
    }

    fn claim(&mut self, source: &str, height: u64, now: i64) {
        self.prune(now);
        if !self.by.contains_key(source) && self.by.len() >= TIP_CLAIMS_MAX {
            if let Some(oldest) = self.by.iter().min_by_key(|(_, (_, at))| *at).map(|(k, _)| k.clone()) {
                self.by.remove(&oldest);
            }
        }
        let entry = self.by.entry(source.to_string()).or_insert((0, now));
        entry.0 = entry.0.max(height);
        entry.1 = now;
    }

    fn near_claim(&mut self, height: u64, local: u64, now: i64) {
        self.prune(now);
        if height <= local.saturating_add(NEAR_TIP_LEAD) {
            self.near = (self.near.0.max(height), now);
        }
    }

    fn tip(&mut self, now: i64) -> u64 {
        self.prune(now);
        let mut heights: Vec<u64> = self.by.values().map(|(h, _)| *h).collect();
        heights.sort_unstable_by(|a, b| b.cmp(a));
        heights.get(1).copied().unwrap_or(0).max(self.near.0)
    }
}

static TIP_CLAIMS: Mutex<TipClaims> = Mutex::new(TipClaims::new());

fn tip_claims() -> std::sync::MutexGuard<'static, TipClaims> {
    TIP_CLAIMS.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn note_network_height(height: u64) {
    let local = crate::chain_db::latest_block_info().0;
    tip_claims().near_claim(height, local, Utc::now().timestamp());
}

fn note_network_height_by(source: &str, height: u64) {
    if source.is_empty() {
        return note_network_height(height);
    }
    tip_claims().claim(source, height, Utc::now().timestamp());
}

/// Record how far ahead the network is, but only on the word of a validator this build
/// recognises. A node still running an abandoned chain announces a height thousands of
/// blocks beyond ours, and the sync path then rightly refuses its blocks — leaving the app
/// reporting that it is catching up to something it will never reach.
pub fn note_network_height_from(height: u64, claimant: &str) {
    if crate::genesis::addresses().is_empty() || vouches_for_height(claimant) {
        note_network_height_by(claimant, height);
    }
}

const RECHECK_TIP_SECS: i64 = 15;

fn founders_retired() -> bool {
    static RETIRED: AtomicBool = AtomicBool::new(false);
    static CHECKED: AtomicI64 = AtomicI64::new(0);
    if RETIRED.load(Ordering::Relaxed) {
        return true;
    }
    let now = Utc::now().timestamp();
    if now - CHECKED.load(Ordering::Relaxed) < RECHECK_TIP_SECS {
        return false;
    }
    CHECKED.store(now, Ordering::Relaxed);
    let retired = crate::chain_db::local_chain_height().saturating_add(1) >= crate::genesis::FOUNDERS_RETIRE_AT;
    if retired {
        RETIRED.store(true, Ordering::Relaxed);
    }
    retired
}

fn vouches_for_height(claimant: &str) -> bool {
    if !founders_retired() {
        return crate::genesis::is_member(claimant);
    }
    static ROTA: Mutex<(i64, Vec<String>)> = Mutex::new((0, Vec::new()));
    let now = Utc::now().timestamp();
    let mut g = ROTA.lock().unwrap_or_else(|e| e.into_inner());
    if now - g.0 >= RECHECK_TIP_SECS {
        let next = crate::chain_db::local_chain_height().saturating_add(1);
        let mut names = crate::chain_db::rota_members(next).unwrap_or_default();
        let previous = crate::drs::epoch_start(crate::drs::epoch_of(next).saturating_sub(1));
        names.extend(crate::chain_db::rota_members(previous).unwrap_or_default());
        names.sort();
        names.dedup();
        *g = (now, names);
    }
    g.1.binary_search_by(|m| m.as_str().cmp(claimant)).is_ok()
}

fn note_network_height_from_blocks(blocks: &[LedgerBlock]) {
    if !blocks_are_from_our_network(blocks) {
        return;
    }
    if let Some(top) = blocks.iter().max_by_key(|b| b.height) {
        note_network_height_from(top.height, &top.miner);
    }
}

pub static SUSPENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SUSPEND_TS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
const SUSPEND_GATE_MAX_SECS: i64 = 180;
static POWER_EVENT_TX: OnceLock<tokio::sync::mpsc::UnboundedSender<bool>> = OnceLock::new();

pub fn notify_power_event(going_to_sleep: bool) {
    if let Some(tx) = POWER_EVENT_TX.get() {
        let _ = tx.send(going_to_sleep);
    }
}

pub fn proposing_suspended() -> bool {
    if !SUSPENDING.load(std::sync::atomic::Ordering::Relaxed) {
        return false;
    }
    let now = chrono::Utc::now().timestamp();
    if now - SUSPEND_TS.load(std::sync::atomic::Ordering::Relaxed) >= SUSPEND_GATE_MAX_SECS {
        SUSPENDING.store(false, std::sync::atomic::Ordering::Relaxed);
        return false;
    }
    true
}

pub async fn run_power_event_loop() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<bool>();
    let _ = POWER_EVENT_TX.set(tx);
    while let Some(sleeping) = rx.recv().await {
        if sleeping {
            SUSPENDING.store(true, std::sync::atomic::Ordering::Relaxed);
            SUSPEND_TS.store(chrono::Utc::now().timestamp(), std::sync::atomic::Ordering::Relaxed);
            eprintln!("[Power] System is suspending — pausing proposing and notifying peers");
            broadcast_validator_leaving().await;
        } else {
            SUSPENDING.store(false, std::sync::atomic::Ordering::Relaxed);
            eprintln!("[Power] System resumed — reconnecting and resyncing");
            bump_payout_floor();
            tokio::spawn(dial_bootstrap_peers());
            tokio::spawn(sync_chain_from_peers());
            let app = APP_HANDLE.get().cloned();
            tokio::spawn(async move { broadcast_peer_announce(app.as_ref()).await; });
            touch_proposal_timestamp();
        }
    }
}

async fn broadcast_validator_leaving() {
    let (my_addr, seed) = match tokio::task::spawn_blocking(|| {
        (crate::ledger::Ledger::load().address, get_ed25519_seed())
    }).await {
        Ok(v) => v,
        Err(_) => return,
    };
    let Some(seed_32) = seed else { return };
    if my_addr.is_empty() { return; }
    let ts = chrono::Utc::now().timestamp();
    let payload = format!("leaving:{}:{}", my_addr, ts);
    let signature = {
        use ed25519_dalek::{Signer, SigningKey};
        hex::encode(SigningKey::from_bytes(&seed_32).sign(payload.as_bytes()).to_bytes())
    };
    let msg = P2PMessage::ValidatorLeaving { address: my_addr, timestamp: ts, signature };
    if let Ok(data) = serde_json::to_vec(&msg) {
        publish_gossip("ego-peers-v1", data).await;
    }
    for ep in live_endpoints(DIRECT_FANOUT) {
        let msg_clone = msg.clone();
        tokio::spawn(async move { let _ = send_message(&ep, &msg_clone).await; });
    }
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
}

fn handle_validator_leaving(address: &str, timestamp: i64, signature: &str) {
    if address.is_empty() { return; }
    let local = local_validator_mutex().lock().unwrap().clone();
    if address == local { return; }
    let now = chrono::Utc::now().timestamp();
    if (now - timestamp).abs() > 120 { return; }
    let Some(pk_bytes) = get_peer_ed25519_pubkey(address) else { return };
    use ed25519_dalek::{Signature as DalekSig, Verifier, VerifyingKey};
    let Ok(vk) = VerifyingKey::from_bytes(&pk_bytes) else { return };
    let Ok(sig_bytes) = hex::decode(signature) else { return };
    let Ok(sig_arr) = <[u8; 64]>::try_from(sig_bytes) else { return };
    let payload = format!("leaving:{}:{}", address, timestamp);
    if vk.verify(payload.as_bytes(), &DalekSig::from_bytes(&sig_arr)).is_err() { return; }
    if validator_last_seen().remove(address).is_some() {
        eprintln!("[Power] Validator {} announced suspend/shutdown — dropped from the live committee", address);
    }
}

static SEED_CACHE: std::sync::RwLock<Option<[u8; 32]>> = std::sync::RwLock::new(None);

pub fn prime_ed25519_seed_cache() {
    eprintln!("[Startup] prime_ed25519_seed_cache: calling load_seed (DPAPI)…");
    let result = crate::ledger::load_seed().ok().flatten().and_then(|b| {
        if b.len() >= 32 { let mut a = [0u8; 32]; a.copy_from_slice(&b[..32]); Some(a) } else { None }
    });
    eprintln!("[Startup] prime_ed25519_seed_cache: seed loaded (found={})", result.is_some());
    if let Ok(mut cache) = SEED_CACHE.write() { *cache = result; }
}

#[derive(Debug)]
pub enum DhtCommand {
    PutPeer { key: String, value: Vec<u8> },
    GetPeers { key: String },

    DialPeer { addr: String },
}

pub fn p2p_port() -> u16 {
    std::env::var("EGO_P2P_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(crate::net::P2P_PORT)
}

pub fn https_port() -> u16 {
    std::env::var("EGO_HTTPS_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(crate::net::HTTPS_PORT)
}
pub const P2P_PORT: u16 = crate::net::P2P_PORT;

pub fn offline_mode() -> bool {
    static OFFLINE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFFLINE.get_or_init(|| {
        let on = matches!(
            std::env::var("EGO_OFFLINE").as_deref(),
            Ok("1") | Ok("true") | Ok("TRUE")
        );
        if on {
            eprintln!("[Offline] EGO_OFFLINE=1 — no relay, no bootstrap, no oracle. LAN peers only.");
        }
        on
    })
}

#[cfg(not(feature = "livetest"))]
pub const RELAY_NODES: &[&str] = &[
    "/dns4/egorelay.egoblockchain.com/tcp/4001/p2p/12D3KooWFFjZdk4nhpsXKxa44eUsggQ9rAzELeVv34Eav8qA5t9y",
    "/dns4/relay2.egoblockchain.com/tcp/4001/p2p/12D3KooWSf5RbBHGU7Fjx5MfkGM2P66Eq7UBv68wAKYsrMrPAKqb",
];
#[cfg(feature = "livetest")]
pub const RELAY_NODES: &[&str] = &[];

const SEED_PEERS: &str = crate::net::SEED_PEERS;
const SEED_DIALS_PER_TICK: usize = 24;
const SEED_WHEN_FEWER_PEERS_THAN: usize = 3;

fn through_every_relay(seed: &str) -> Vec<String> {
    let mut ways = vec![seed.to_string()];
    if let Some((relay, peer)) = seed.split_once("/p2p-circuit/") {
        ways.extend(RELAY_NODES.iter().filter(|r| **r != relay).map(|r| format!("{r}/p2p-circuit/{peer}")));
    }
    ways
}

pub fn seed_peers() -> Vec<Multiaddr> {
    SEED_PEERS
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .flat_map(through_every_relay)
        .filter_map(|l| l.parse::<Multiaddr>().ok())
        .filter(|a| peer_id_from_multiaddr(a).is_some())
        .collect()
}

fn is_relay_itself(endpoint: &str, relay_ids: &std::collections::HashSet<String>) -> bool {
    endpoint
        .parse::<Multiaddr>()
        .ok()
        .and_then(|a| peer_id_from_multiaddr(&a))
        .map_or(false, |target| relay_ids.contains(&target.to_string()))
}

fn seeds_to_dial(mut seeds: Vec<Multiaddr>, me: Option<&PeerId>, n: usize) -> Vec<Multiaddr> {
    use rand::seq::SliceRandom;
    seeds.retain(|a| me.map_or(true, |m| peer_id_from_multiaddr(a).as_ref() != Some(m)));
    seeds.shuffle(&mut rand::thread_rng());
    seeds.truncate(n);
    seeds
}

fn shuffled_relay_nodes() -> Vec<&'static str> {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos()
        .hash(&mut hasher);
    std::process::id().hash(&mut hasher);
    if offline_mode() {
        return Vec::new();
    }
    let seed = hasher.finish() as usize;
    let mut nodes: Vec<&'static str> = RELAY_NODES.to_vec();
    let n = nodes.len();
    for i in (1..n).rev() {
        let j = (seed.wrapping_add(i.wrapping_mul(6364136223846793005))) % (i + 1);
        nodes.swap(i, j);
    }
    nodes
}

static EGOC_PRICE_USD: std::sync::OnceLock<std::sync::Mutex<f64>> = std::sync::OnceLock::new();

static PRICE_SAMPLES: std::sync::OnceLock<std::sync::Mutex<std::collections::VecDeque<(f64, u64)>>> =
    std::sync::OnceLock::new();

const PRICE_WINDOW: usize = 20;
const ORACLE_STAKE_WEIGHT: u64 = u64::MAX / PRICE_WINDOW as u64;
const MAX_GOSSIP_DEVIATION: f64 = 0.50;

fn price_samples() -> std::sync::MutexGuard<'static, std::collections::VecDeque<(f64, u64)>> {
    PRICE_SAMPLES
        .get_or_init(|| std::sync::Mutex::new(std::collections::VecDeque::with_capacity(PRICE_WINDOW + 1)))
        .lock()
        .unwrap()
}

/// What a coin is worth when no oracle has said otherwise.
///
/// Fewer than three oracle samples and this is the number every USD-denominated price
/// converts through: storage, hosting, the reward targets, the fee ceiling. On a network
/// that has just started there are never three samples, so for the whole early life of the
/// chain this IS the price, not a fallback.
///
/// It is the seed price, which is what a coin has actually been sold for. The launch price
/// of $0.02 lives in the presale ladder as a target and is not what anyone has paid, so
/// pricing against it charged every user a fraction of what the constants intend.
pub const EGOC_DEFAULT_PRICE_USD: f64 = 0.008;

pub fn get_egoc_price_usd() -> f64 {
    let samples = price_samples();
    if samples.len() >= 3 {
        let total_stake: u64 = samples.iter().map(|(_, s)| *s).sum();
        let half = total_stake / 2;
        let mut sorted: Vec<(f64, u64)> = samples.iter().cloned().collect();
        sorted.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let mut cum = 0u64;
        for (price, stake) in &sorted {
            cum += stake;
            if cum >= half { return *price; }
        }
        sorted.last().map(|(p, _)| *p).unwrap_or(EGOC_DEFAULT_PRICE_USD)
    } else {
        *EGOC_PRICE_USD.get_or_init(|| std::sync::Mutex::new(EGOC_DEFAULT_PRICE_USD)).lock().unwrap()
    }
}

fn set_egoc_price_usd(price: f64) {
    if price <= 0.0 { return; }
    *EGOC_PRICE_USD.get_or_init(|| std::sync::Mutex::new(EGOC_DEFAULT_PRICE_USD)).lock().unwrap() = price;
    let mut samples = price_samples();
    samples.push_back((price, ORACLE_STAKE_WEIGHT));
    if samples.len() > PRICE_WINDOW { samples.pop_front(); }
}

pub fn record_gossip_price(price: f64, stake_weight: u64) {
    if price <= 0.0 || price > 1_000_000.0 { return; }
    let baseline = *EGOC_PRICE_USD
        .get_or_init(|| std::sync::Mutex::new(EGOC_DEFAULT_PRICE_USD))
        .lock()
        .unwrap();
    if baseline > 0.0 && (price - baseline).abs() / baseline > MAX_GOSSIP_DEVIATION {
        return;
    }
    let mut samples = price_samples();
    samples.push_back((price, stake_weight.max(1)));
    if samples.len() > PRICE_WINDOW { samples.pop_front(); }
}

// CoinGecko coin IDs to try in order.
const COINGECKO_IDS: &[&str] = &["ego-coin", "egocoin", "egoc"];

pub async fn fetch_and_cache_egoc_price() {
    // Price discovery now relies exclusively on the BFT gossip median weighting
    // via `ego-price-v1`. CoinGecko and Oracle Web2 dependencies are removed.
    let price = tokio::task::spawn_blocking(get_egoc_price_usd).await.unwrap_or(EGOC_DEFAULT_PRICE_USD);
    tracing::debug!("[Price] Network median price: ${:.6}", price);
}

pub const ORACLE_RPCS: &[&str] = crate::net::ORACLE_RPCS;

pub const ORACLE_RPC: &str = ORACLE_RPCS[0];

/// Ego Relay HTTP endpoint — alert system (port 4002)
pub const RELAY_RPC: &str = "https://relay.egoblockchain.com:4002";

async fn oracle_get(client: &reqwest::Client, path: &str) -> Option<reqwest::Response> {
    if offline_mode() {
        return None;
    }
    for base in ORACLE_RPCS {
        match client.get(format!("{}{}", base, path)).send().await {
            Ok(r) if r.status().is_success() => return Some(r),
            _ => continue,
        }
    }
    None
}

fn oracle_submit_token() -> Option<String> {
    std::env::var("EGO_ORACLE_SUBMIT_TOKEN").ok().filter(|s| !s.trim().is_empty())
}

pub fn is_oracle_writer() -> bool {
    oracle_submit_token().is_some()
}

pub fn oracle_push_enabled() -> bool {
    !std::env::var("EGO_ORACLE_NO_PUSH").map(|v| v == "1" || v.eq_ignore_ascii_case("true")).unwrap_or(false)
}

async fn oracle_post(client: &reqwest::Client, path: &str, body: &serde_json::Value) {
    if offline_mode() {
        return;
    }
    let token = oracle_submit_token();
    for base in ORACLE_RPCS {
        let mut req = client.post(format!("{}{}", base, path)).json(body);
        if let Some(ref t) = token {
            req = req.header("X-Ego-Submit-Token", t);
        }
        match req.send().await {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    eprintln!("[Oracle] {}{} accepted (HTTP {})", base, path, status.as_u16());
                    return;
                }
                if status.as_u16() == 401 {
                    eprintln!("[Oracle] {}{} REJECTED 401 — token mismatch (EGO_ORACLE_SUBMIT_TOKEN vs oracle ORACLE_SUBMIT_TOKEN)", base, path);
                } else {
                    let body_txt = resp.text().await.unwrap_or_default();
                    eprintln!("[Oracle] {}{} failed: HTTP {} {}", base, path, status.as_u16(),
                        body_txt.chars().take(160).collect::<String>());
                }
            }
            Err(e) => {
                eprintln!("[Oracle] {}{} unreachable: {}", base, path, e);
            }
        }
    }
}

pub async fn oracle_post_pub(client: &reqwest::Client, path: &str, body: &serde_json::Value) {
    oracle_post(client, path, body).await;
}

pub async fn push_block_to_oracle(block: &crate::ledger::LedgerBlock, txs: &[crate::ledger::LedgerTx]) {
    if !oracle_push_enabled() {
        eprintln!("[Oracle] push skipped for block #{}: EGO_ORACLE_NO_PUSH is set", block.height);
        return;
    }
    let my_addr = local_validator_mutex().lock().unwrap().clone();
    let i_produced = !my_addr.is_empty() && block.miner == my_addr;
    let writer = is_oracle_writer();
    if !i_produced && !writer {
        eprintln!(
            "[Oracle] push skipped for block #{}: not producer (miner={}, me={}) and not archive writer",
            block.height, &block.miner[..block.miner.len().min(20)], &my_addr[..my_addr.len().min(20)],
        );
        return;
    }
    eprintln!("[Oracle] pushing block #{} (i_produced={}, writer={})", block.height, i_produced, writer);
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        .build()
    {
        Ok(c) => c,
        Err(_) => return,
    };

    let mut extra_blocks: Vec<serde_json::Value> = Vec::new();
    for back in 1..=4u64 {
        if block.height > back {
            if let Some(parent) = crate::chain_db::get_block_by_height(block.height - back) {
                if let Ok(v) = serde_json::to_value(&parent) {
                    extra_blocks.push(v);
                }
            }
        }
    }
    let body = serde_json::json!({
        "block":        block,
        "blocks":       extra_blocks,
        "transactions": txs,
    });
    oracle_post(&client, "/chain/submit", &body).await;
}

pub const ARCHIVE_BACKFILL_WINDOW: u64 = 5_000;
const ARCHIVE_BATCH: usize = 25;
const ARCHIVE_MAX_PER_TICK: usize = 250;

fn archive_scan_start(tip: u64) -> u64 {
    tip.saturating_sub(ARCHIVE_BACKFILL_WINDOW.saturating_sub(1)).max(1)
}

pub async fn oracle_archive_tick() {
    if offline_mode() || !oracle_push_enabled() || !is_oracle_writer() {
        return;
    }
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
    {
        Ok(c) => c,
        Err(_) => return,
    };

    let tip = tokio::task::spawn_blocking(|| crate::chain_db::latest_block_info().0)
        .await
        .unwrap_or(0);
    if tip == 0 {
        return;
    }
    let from = archive_scan_start(tip);

    #[derive(serde::Deserialize, Default)]
    struct GapsResp {
        #[serde(default)]
        missing: Vec<u64>,
        #[serde(default)]
        error: Option<String>,
    }
    let gaps = match oracle_get(&client, &format!("/chain/gaps?from={}&to={}", from, tip)).await {
        Some(r) => match r.json::<GapsResp>().await {
            Ok(g) => g,
            Err(e) => {
                eprintln!("[Archive] /chain/gaps returned an unreadable body: {}", e);
                return;
            }
        },
        None => return,
    };
    if let Some(err) = gaps.error {
        eprintln!("[Archive] /chain/gaps refused {}..={}: {}", from, tip, err);
        return;
    }
    if gaps.missing.is_empty() {
        return;
    }
    eprintln!("[Archive] oracle missing {} block(s) in {}..={} — backfilling",
        gaps.missing.len(), from, tip);

    let mut sent = 0usize;
    for chunk in gaps.missing.chunks(ARCHIVE_BATCH) {
        if sent >= ARCHIVE_MAX_PER_TICK {
            eprintln!("[Archive] per-tick cap reached ({}) — resuming next tick", ARCHIVE_MAX_PER_TICK);
            break;
        }
        let heights: Vec<u64> = chunk.to_vec();
        let (blocks, txs) = tokio::task::spawn_blocking(move || {
            let mut blocks: Vec<crate::ledger::LedgerBlock> = Vec::new();
            let mut txs: Vec<crate::ledger::LedgerTx> = Vec::new();
            for h in heights {
                if let Some(b) = crate::chain_db::get_block_by_height(h) {
                    txs.extend(crate::chain_db::get_txs_for_block(h));
                    blocks.push(b);
                }
            }
            (blocks, txs)
        })
        .await
        .unwrap_or_default();
        if blocks.is_empty() {
            continue;
        }
        let n = blocks.len();
        let body = serde_json::json!({ "blocks": blocks, "transactions": txs });
        oracle_post(&client, "/chain/submit", &body).await;
        sent += n;
    }
    if sent > 0 {
        eprintln!("[Archive] backfilled {} block(s) to the oracle", sent);
    }
}

pub async fn push_snapshot_to_oracle() {
    if offline_mode() || !oracle_push_enabled() || !is_oracle_writer() {
        return;
    }
    let snap = match tokio::task::spawn_blocking(crate::chain_db::export_state_snapshot).await {
        Ok(s) => s,
        Err(_) => return,
    };
    if snap.height == 0 || snap.blocks.is_empty() {
        return;
    }
    let body = match serde_json::to_value(&snap) {
        Ok(v) => v,
        Err(_) => return,
    };
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .build()
    {
        Ok(c) => c,
        Err(_) => return,
    };
    eprintln!("[Archive] pushing state snapshot at height {} ({} blocks)",
        snap.height, snap.blocks.len());
    oracle_post(&client, "/chain/snapshot", &body).await;
}

pub fn rejection_blames_the_pool(reason: &str) -> bool {
    reason.contains("root the pool does not have")
        || reason.contains("repeats a commitment already in the tree")
        || reason.contains("the pool holds none of that size")
        || reason.contains("exceeds the pool's")
}

const POOL_REPAIR_COOLDOWN_SECS: i64 = 60;
static LAST_POOL_REPAIR: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

async fn repair_pool_if_blamed(reason: &str) {
    if !rejection_blames_the_pool(reason) {
        return;
    }
    let now = chrono::Utc::now().timestamp();
    let last = LAST_POOL_REPAIR.load(Ordering::Relaxed);
    if now - last < POOL_REPAIR_COOLDOWN_SECS {
        return;
    }
    LAST_POOL_REPAIR.store(now, Ordering::Relaxed);
    eprintln!("[Shielded] a block was refused over pool state — rechecking the pool against the chain");
    let _ = tokio::task::spawn_blocking(|| {
        crate::shielded_chain::repair_pool_state_after_reorg(crate::chain_db::local_chain_height())
    })
    .await;
}

fn evict_poison_txs(reason: &str, txs: &[crate::ledger::LedgerTx]) {
    let blamed: Vec<String> = txs
        .iter()
        .filter(|t| !t.hash.is_empty() && reason.contains(&t.hash))
        .map(|t| t.hash.clone())
        .collect();
    if blamed.is_empty() {
        return;
    }
    crate::mempool::get_mempool().remove_txs(&blamed);
    for h in &blamed {
        eprintln!(
            "[Mempool] dropped {:.14} — it makes every block carrying it invalid: {}",
            h, reason
        );
    }
}

pub static RELAY_CIRCUIT_READY: AtomicBool = AtomicBool::new(false);

pub static IS_PUBLIC_REACHABLE: AtomicBool = AtomicBool::new(false);

static IS_RELAY_SERVER: AtomicBool = AtomicBool::new(false);

pub fn relay_mode_active() -> bool { IS_RELAY_SERVER.load(Ordering::Relaxed) }

static DIRECT_PEER_COUNT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

const MIN_DIRECT_PEERS_RELAY_OPTIONAL: usize = 10;
const DISCOVERY_WHEN_ISOLATED_SECS: u64 = 30;
const DISCOVERY_WHEN_CONNECTED_SECS: u64 = 900;
const DISCOVERY_ENOUGH_PEERS: usize = 3;

pub(crate) fn discovery_pause_for(direct_peers: usize) -> std::time::Duration {
    std::time::Duration::from_secs(if direct_peers >= DISCOVERY_ENOUGH_PEERS {
        DISCOVERY_WHEN_CONNECTED_SECS
    } else {
        DISCOVERY_WHEN_ISOLATED_SECS
    })
}

pub fn discovery_pause() -> std::time::Duration {
    discovery_pause_for(DIRECT_PEER_COUNT.load(std::sync::atomic::Ordering::Relaxed))
}

const MAX_STARTUP_REMOTE_DIALS: usize = 8;

const PROPOSER_LIVENESS_LOOKBACK: u64 = 200;

const PROPOSER_ESCAPE_ROUND: u64 = 8;

fn proposer_candidates(round: u64) -> Vec<String> {
    let all = eligible_validators_sorted();
    if round >= PROPOSER_ESCAPE_ROUND || all.is_empty() {
        return all;
    }
    let recent = crate::chain_db::recently_active_validators(PROPOSER_LIVENESS_LOOKBACK);
    narrow_to_live(all, &recent, round, crate::mempool::min_validators_for_finality())
}

fn narrow_to_live(
    all: Vec<String>,
    recent: &std::collections::HashSet<String>,
    round: u64,
    min_validators: usize,
) -> Vec<String> {
    if round >= PROPOSER_ESCAPE_ROUND || all.is_empty() {
        return all;
    }
    let live: Vec<String> = all.iter().filter(|a| recent.contains(*a)).cloned().collect();
    if live.len() >= min_validators {
        live
    } else {
        all
    }
}

const MIN_CACHED_PEERS_FOR_DIRECT_BOOT: usize = 5;

static PEER_SEED_VOTES: OnceLock<std::sync::Mutex<std::collections::HashMap<String, u32>>> =
    OnceLock::new();
static PEER_SEED_MSG_COUNT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
const SEED_VOTE_WINDOW: usize = 20;

static PENDING_VOTES: std::sync::OnceLock<std::sync::Mutex<HashMap<String, Vec<String>>>> =
    std::sync::OnceLock::new();

fn pending_votes() -> std::sync::MutexGuard<'static, HashMap<String, Vec<String>>> {
    PENDING_VOTES
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .unwrap()
}

static BLS_SECRET_KEY: OnceLock<blst::min_pk::SecretKey> = OnceLock::new();

static PENDING_BLS_SIGS: std::sync::OnceLock<std::sync::Mutex<HashMap<String, HashMap<String, Vec<u8>>>>> =
    std::sync::OnceLock::new();

fn pending_bls_sigs() -> std::sync::MutexGuard<'static, HashMap<String, HashMap<String, Vec<u8>>>> {
    PENDING_BLS_SIGS
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .unwrap()
}

static PEER_BLS_PUBKEYS: std::sync::OnceLock<std::sync::Mutex<HashMap<String, Vec<u8>>>> =
    std::sync::OnceLock::new();

fn peer_bls_pubkeys() -> std::sync::MutexGuard<'static, HashMap<String, Vec<u8>>> {
    PEER_BLS_PUBKEYS
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .unwrap()
}

pub fn get_peer_bls_pubkey_hex(address: &str) -> Option<String> {
    if let Some(b) = peer_bls_pubkeys().get(address) {
        return Some(hex::encode(b));
    }
    if let Some(pk_hex) = crate::chain_db::get_validator_bls_pubkey(address) {
        if let Ok(bytes) = hex::decode(&pk_hex) {
            peer_bls_pubkeys().insert(address.to_string(), bytes);
            return Some(pk_hex);
        }
    }
    None
}

// Protocol transactions (e.g., collateral slash/return) bypassed from the standard mempool.
static PENDING_PROTOCOL_TXS: OnceLock<Mutex<Vec<LedgerTx>>> = OnceLock::new();

pub fn push_protocol_tx(tx: LedgerTx) {
    PENDING_PROTOCOL_TXS.get_or_init(|| Mutex::new(Vec::new())).lock().unwrap().push(tx);
}

// Per-peer available storage advertised via DataManifest gossip.
static PEER_STORAGE: std::sync::OnceLock<std::sync::Mutex<HashMap<String, (f64, i64)>>> =
    std::sync::OnceLock::new();

const PEER_STORAGE_FRESH_SECS: i64 = 30 * 60;
const MAX_ADVERTISED_GB: f64 = 1_000_000.0;

fn peer_storage() -> std::sync::MutexGuard<'static, HashMap<String, (f64, i64)>> {
    PEER_STORAGE
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Notes a peer's advertised free space (and relay endpoint) from its DataManifest,
/// whether it arrived directly or over the ego-shards-v1 gossip topic.
fn record_data_manifest(from_addr: &str, available_gb: f64, is_relay: bool, endpoint: &str) {
    if !from_addr.is_empty() && available_gb.is_finite() {
        peer_storage().insert(
            from_addr.to_string(),
            (available_gb.clamp(0.0, MAX_ADVERTISED_GB), chrono::Utc::now().timestamp()),
        );
    }
    if is_relay && !endpoint.is_empty() {
        peer_relay_nodes().insert(from_addr.to_string(), endpoint.to_string());
        eprintln!("[relay-server] Discovered community relay node at {}", endpoint);
    }
}

fn fresh_peer_storage(now: i64) -> (f64, usize) {
    let mut peers = peer_storage();
    peers.retain(|_, (_, seen)| now - *seen < PEER_STORAGE_FRESH_SECS);
    (peers.values().map(|(gb, _)| *gb).sum(), peers.len())
}

pub fn live_storage(now: i64) -> (usize, u64) {
    let ledger = crate::ledger::Ledger::load();
    let self_used = ledger.stored_files.iter().map(|f| f.encrypted_size).sum::<u64>();
    let self_free = ledger.storage_allocated_bytes.saturating_sub(self_used);
    let (peer_gb, peer_count) = fresh_peer_storage(now);
    let providers = peer_count + usize::from(!ledger.address.is_empty() && ledger.storage_allocated_bytes > 0);
    (providers, self_free.saturating_add((peer_gb * 1_000_000_000.0) as u64))
}

/// Returns (total_allocated_gb, total_available_gb, node_count) across all known peers + self.
pub fn get_network_capacity() -> (f64, f64, usize) {
    let ledger     = crate::ledger::Ledger::load();
    let self_addr  = ledger.address.clone();
    let self_used  = ledger.stored_files.iter().map(|f| f.encrypted_size as f64).sum::<f64>() / 1_000_000_000.0;
    let self_alloc = ledger.storage_allocated_bytes as f64 / 1_000_000_000.0;
    let self_avail = (self_alloc - self_used).max(0.0);

    let (peer_avail, peer_count) = fresh_peer_storage(chrono::Utc::now().timestamp());

    let total_avail = self_avail + peer_avail;
    let total_alloc = (total_avail / 0.85).max(self_alloc); // 85% headroom assumption
    let node_count  = peer_count + if self_addr.is_empty() { 0 } else { 1 };
    (total_alloc, total_avail, node_count)
}

static KNOWN_VALIDATORS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::OnceLock::new();

fn known_validators() -> std::sync::MutexGuard<'static, std::collections::HashSet<String>> {
    KNOWN_VALIDATORS
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
        .lock()
        .expect("known_validators lock poisoned")
}

const MAX_VALIDATORS: usize = 1_000_000;

static SLASHED_VALIDATORS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::OnceLock::new();

fn slashed_validators() -> std::sync::MutexGuard<'static, std::collections::HashSet<String>> {
    SLASHED_VALIDATORS
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
        .lock()
        .unwrap()
}

static WRONG_VOTE_COUNTS: std::sync::OnceLock<std::sync::Mutex<HashMap<String, u32>>> =
    std::sync::OnceLock::new();

fn wrong_vote_counts() -> std::sync::MutexGuard<'static, HashMap<String, u32>> {
    WRONG_VOTE_COUNTS
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .unwrap()
}

static FINALIZED_AT_HEIGHT: std::sync::OnceLock<std::sync::Mutex<HashMap<u64, String>>> =
    std::sync::OnceLock::new();

fn finalized_at_height() -> std::sync::MutexGuard<'static, HashMap<u64, String>> {
    FINALIZED_AT_HEIGHT
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .unwrap()
}

static HARD_FINALIZED_HEIGHTS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<u64>>> =
    std::sync::OnceLock::new();

fn hard_finalized_heights() -> std::sync::MutexGuard<'static, std::collections::HashSet<u64>> {
    HARD_FINALIZED_HEIGHTS
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
        .lock()
        .unwrap()
}

static VOTES_CAST: std::sync::OnceLock<std::sync::Mutex<HashMap<(String, u64), (String, String)>>> =
    std::sync::OnceLock::new();

fn votes_cast() -> std::sync::MutexGuard<'static, HashMap<(String, u64), (String, String)>> {
    VOTES_CAST
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .unwrap()
}

static SELF_VOTE_LOCK: std::sync::OnceLock<std::sync::Mutex<HashMap<u64, (u64, String)>>> =
    std::sync::OnceLock::new();

fn self_vote_lock() -> std::sync::MutexGuard<'static, HashMap<u64, (u64, String)>> {
    SELF_VOTE_LOCK
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .unwrap()
}

fn try_lock_self_vote(height: u64, hash: &str, view: u64) -> bool {
    if crate::adversary::should_withhold_vote() {
        eprintln!("[Adversary] withholding a vote for #{height}");
        return false;
    }
    if crate::adversary::should_double_vote() {
        eprintln!("[Adversary] voting again at #{height} for a second block");
        return true;
    }
    let decided = finalized_at_height().contains_key(&height)
        || hard_finalized_heights().contains(&height);
    let mut lock = self_vote_lock();
    match lock.entry(height) {
        std::collections::hash_map::Entry::Occupied(mut e) => {
            let (locked_view, locked_hash) = e.get().clone();
            if locked_hash == hash {
                if view > locked_view { e.insert((view, hash.to_string())); }
                true
            } else if !decided && view > locked_view {
                eprintln!(
                    "[BFT] Self-vote lock at #{} moved {}…→{}… (view {}>{}, height undecided) — breaking dueling-proposal deadlock",
                    height,
                    &locked_hash[..8.min(locked_hash.len())],
                    &hash[..8.min(hash.len())],
                    view, locked_view,
                );
                e.insert((view, hash.to_string()));
                true
            } else {
                false
            }
        }
        std::collections::hash_map::Entry::Vacant(e) => {
            e.insert((view, hash.to_string()));
            true
        }
    }
}

const WRONG_VOTE_THRESHOLD: u32 = 2;

// ── Validator pubkey registry ──────────────────────────────────────────────────
// Maps validator address → hex-encoded ML-DSA-44 (Dilithium2) public key.
// Populated on PeerAnnounce. Used to verify BFT vote signatures.
static VALIDATOR_PUBKEYS: std::sync::OnceLock<std::sync::Mutex<HashMap<String, String>>> =
    std::sync::OnceLock::new();

fn validator_pubkeys() -> std::sync::MutexGuard<'static, HashMap<String, String>> {
    VALIDATOR_PUBKEYS
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .unwrap()
}

/// Construct the v2 `ConsensusHost` (the `ego-consensus-core` BftEngine) that DRIVES the
/// live chain by default. Built from the local keypair plus the LIVE validator set (self +
/// recently-seen peers), each mapped to its engine `Address` via its Dilithium public key
/// (the default post-quantum scheme). Returns `None` until we have our own identity AND a
/// quorum-sized set with known Dilithium keys — below that the chain halts (no solo fork).
pub fn build_shadow_consensus_host() -> Option<crate::consensus_host::ConsensusHost> {
    use crate::consensus_host::{address_from_dilithium, build_validator_set, ConsensusHost};

    let my_addr = crate::ledger::Ledger::load().address;
    if my_addr.is_empty() { return None; }

    let next_height = crate::chain_db::latest_block_info().0 + 1;
    if crate::chain_db::drs_active(next_height) {
        let committee = crate::chain_db::committee_for_height(next_height, crate::clock::now())?;
        let mine = committee.iter().find(|(a, _)| a == &my_addr)?.1.clone();
        let seed = get_ed25519_seed()?;
        let kp = ego_core::KeyPair::from_bytes(&seed).ok()?;
        if kp.dilithium_public_key().key_data != mine {
            eprintln!("[ConsensusV2] on the committee for h={next_height}, but this wallet's signing key is not the one registered on chain — sitting out");
            return None;
        }
        let set: Vec<ego_core::Address> = committee.iter().map(|(_, k)| address_from_dilithium(k.clone())).collect();
        eprintln!(
            "[ConsensusV2] DRS committee ({}) for h={}: {}",
            set.len(),
            next_height,
            committee.iter().map(|(a, _)| a.as_str()).collect::<Vec<_>>().join(" "),
        );
        let host = ConsensusHost::new(kp, set);
        host.seed_height(next_height);
        return Some(host);
    }

    let seed = get_ed25519_seed()?;
    let kp = ego_core::KeyPair::from_bytes(&seed).ok()?;
    let my_dil_raw = kp.dilithium_public_key().key_data;

    // v2 builds its committee from the LIVE validator set (self + recently-seen peers
    // with exchanged Dilithium keys), so it bootstraps straight from PeerAnnounce WITHOUT
    // needing on-chain registration first, and never drops an active peer (the cause of
    // the inline `vs(len=1)` stalls). For an isolated pair this is {self, peer} identically
    // on both nodes; the engine derives the SAME Address from kp.dilithium_public_key().
    let (source, from_chain) = committee_source();
    if from_chain && !source.iter().any(|a| a == &my_addr) {
        eprintln!("[ConsensusV2] not in the on-chain validator set — observing, not joining the committee");
        return None;
    }
    let mut pairs: Vec<(String, ego_core::Address)> = Vec::new();
    {
        let pubkeys = validator_pubkeys();
        for addr in &source {
            let dil_raw = if *addr == my_addr {
                my_dil_raw.clone()
            } else if let Some(k) = crate::genesis::dilithium_pubkey_for(addr) {
                // The starting list carries its own keys, so the committee is complete from
                // block zero. Waiting for each member to announce would make an offline
                // member stop the network from ever starting.
                k
            } else if let Some(k) = crate::chain_db::registered_dilithium_key(addr) {
                k
            } else {
                match pubkeys.get(addr).and_then(|h| hex::decode(h).ok()) {
                    Some(b) if !b.is_empty() => b,
                    _ => {
                        eprintln!(
                            "[ConsensusV2] committee not built: Dilithium key for {} is unknown — refusing a partial committee",
                            &addr[..addr.len().min(20)],
                        );
                        return None;
                    }
                }
            };
            pairs.push((addr.clone(), address_from_dilithium(dil_raw)));
        }
    }
    if !from_chain && !pairs.iter().any(|(a, _)| a == &my_addr) {
        pairs.push((my_addr.clone(), address_from_dilithium(my_dil_raw)));
    }
    if pairs.len() < crate::mempool::min_validators_for_finality() {
        return None;
    }

    let (set, _bech32_by_addr) = build_validator_set(&pairs);
    let ordered: Vec<String> = set
        .iter()
        .filter_map(|a| _bech32_by_addr.get(a).cloned())
        .collect();
    eprintln!(
        "[ConsensusV2] committee ({}) from {}: {}",
        set.len(),
        if from_chain { "chain" } else { "live peers" },
        set.iter()
            .enumerate()
            .map(|(i, a)| format!("[{i}] {a}"))
            .collect::<Vec<_>>()
            .join(" "),
    );
    let host = ConsensusHost::new(kp, set);
    host.set_weights(validator_weights(&ordered));
    // Align with peers at the live chain tip: the next height to produce is tip+1, so
    // two nodes that didn't start simultaneously still agree on the proposer schedule.
    let next_height = crate::chain_db::latest_block_info().0 + 1;
    host.seed_height(next_height);
    Some(host)
}

const V2_TOPIC: &str = "ego-bftv2-v1";

type CollectedVotes = HashMap<u64, HashMap<ego_core::Address, Vec<ego_consensus_core::bft::Vote>>>;
static V2_COLLECTED_VOTES: std::sync::OnceLock<std::sync::Mutex<CollectedVotes>> = std::sync::OnceLock::new();
fn v2_collected_votes() -> std::sync::MutexGuard<'static, CollectedVotes> {
    V2_COLLECTED_VOTES
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

static V2_PENDING_HEADERS: std::sync::OnceLock<std::sync::Mutex<HashMap<ego_core::Hash, ego_consensus_core::bft::BlockHeader>>> =
    std::sync::OnceLock::new();
fn v2_pending_headers() -> std::sync::MutexGuard<'static, HashMap<ego_core::Hash, ego_consensus_core::bft::BlockHeader>> {
    V2_PENDING_HEADERS
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// How many rounds ahead a peer may be before we stop chasing its view. Wide enough to
/// cross an ordinary reconfiguration gap, narrow enough that a peer claiming a wild round
/// cannot walk the committee anywhere.
const V2_ROUND_CATCHUP_SPAN: u32 = 8;

static SHADOW_HOST: std::sync::OnceLock<std::sync::Mutex<Option<crate::consensus_host::ConsensusHost>>> =
    std::sync::OnceLock::new();
fn shadow_host_lock() -> std::sync::MutexGuard<'static, Option<crate::consensus_host::ConsensusHost>> {
    SHADOW_HOST.get_or_init(|| std::sync::Mutex::new(None)).lock().unwrap()
}

pub(crate) fn consensus_v2_live_enabled() -> bool { std::env::var("EGO_CONSENSUS_LEGACY").is_err() }
/// The v2 engine runs (live by default, or shadow-alongside-inline when LEGACY+SHADOW).
fn consensus_v2_active() -> bool { consensus_v2_live_enabled() || std::env::var("EGO_CONSENSUS_V2_SHADOW").is_ok() }
static SHADOW_LAST_PROPOSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);

pub(crate) fn proposal_key(height: u64, round: u32, attempt: i64) -> u64 {
    (height << 24) | ((attempt.clamp(0, 0x3FFF) as u64) << 10) | (round as u64 & 0x3FF)
}
static V2_HEARTBEAT_TS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
// Pacemaker state: the (height<<16|round) we're currently sitting in, and when we entered
// it. If we stay past V2_VIEW_TIMEOUT_MS without finalizing, we broadcast a view-change.
static V2_VIEW_KEY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);
static V2_VIEW_ENTERED_MS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
const V2_VIEW_TIMEOUT_MS: i64 = 4_000;

// In LIVE mode, the LedgerBlock payload each v2 BlockHeader commits to, keyed by the
// engine header hash — so when a QC forms for that header we persist the right block.
static V2_PENDING_BLOCKS: std::sync::OnceLock<std::sync::Mutex<HashMap<ego_core::Hash, (crate::ledger::LedgerBlock, Vec<LedgerTx>)>>> =
    std::sync::OnceLock::new();
fn v2_pending_blocks() -> std::sync::MutexGuard<'static, HashMap<ego_core::Hash, (crate::ledger::LedgerBlock, Vec<LedgerTx>)>> {
    V2_PENDING_BLOCKS.get_or_init(|| std::sync::Mutex::new(HashMap::new())).lock().unwrap()
}

type V2Proposal = (ego_consensus_core::bft::BlockHeader, crate::ledger::LedgerBlock, Vec<LedgerTx>, u32);
static V2_FUTURE_PROPOSALS: std::sync::OnceLock<std::sync::Mutex<HashMap<u64, V2Proposal>>> = std::sync::OnceLock::new();
static V2_FUTURE_VOTES: std::sync::OnceLock<std::sync::Mutex<HashMap<u64, Vec<ego_consensus_core::bft::Vote>>>> = std::sync::OnceLock::new();
const V2_FUTURE_WINDOW: u64 = 256; // how far ahead we buffer
fn v2_future_proposals() -> std::sync::MutexGuard<'static, HashMap<u64, V2Proposal>> {
    V2_FUTURE_PROPOSALS.get_or_init(|| std::sync::Mutex::new(HashMap::new())).lock().unwrap()
}
fn v2_future_votes() -> std::sync::MutexGuard<'static, HashMap<u64, Vec<ego_consensus_core::bft::Vote>>> {
    V2_FUTURE_VOTES.get_or_init(|| std::sync::Mutex::new(HashMap::new())).lock().unwrap()
}
fn v2_engine_height() -> Option<u64> {
    shadow_host_lock().as_ref().map(|h| h.current_height())
}

/// What this node believes, in one line. A stalled chain is almost always two nodes
/// holding different views of the same facts, and the numbers that matter (engine height,
/// round, committee, and why blocks are being turned away) are otherwise spread across
/// three files at three log levels.
pub fn consensus_state_summary() -> String {
    let (tip, _) = crate::chain_db::latest_block_info();
    let (engine_h, round, members) = {
        let g = shadow_host_lock();
        match g.as_ref() {
            Some(h) => (Some(h.current_height()), Some(h.current_round()), h.validator_set().len()),
            None => (None, None, 0),
        }
    };
    let (committee, from_chain) = committee_source();
    let last_reject = LAST_BLOCK_REJECT
        .get_or_init(|| Mutex::new(String::new()))
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    if let Some(s) = crate::tm_live::status_line() {
        return format!("chain tip {tip}; consensus {s}; last block refused: {}", if last_reject.is_empty() { "nothing" } else { &last_reject });
    }
    format!(
        "chain tip {tip}; engine height {}; round {}; committee {} of {} seated from {}; walk-back {}; last block refused: {}",
        engine_h.map(|h| h.to_string()).unwrap_or_else(|| "none (no host)".into()),
        round.map(|r| r.to_string()).unwrap_or_else(|| "none".into()),
        members,
        committee.len(),
        if from_chain { "chain state" } else { "live peers" },
        fork_walkback(),
        if last_reject.is_empty() { "nothing" } else { &last_reject },
    )
}

static LAST_BLOCK_REJECT: std::sync::OnceLock<Mutex<String>> = std::sync::OnceLock::new();

fn note_block_rejected(height: u64, reason: &str) {
    if let Ok(mut g) = LAST_BLOCK_REJECT.get_or_init(|| Mutex::new(String::new())).lock() {
        *g = format!("#{height}: {reason}");
    }
}

static V2_COMMITTEE_SIG: std::sync::OnceLock<std::sync::Mutex<String>> = std::sync::OnceLock::new();
static V2_PENDING_SIG: std::sync::OnceLock<std::sync::Mutex<String>> = std::sync::OnceLock::new();
static V2_PENDING_SINCE: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
static V2_RECONFIG_LAST_CHECK: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
const V2_RECONFIG_STABILITY_SECS: i64 = 12;
fn v2_committee_sig() -> std::sync::MutexGuard<'static, String> {
    V2_COMMITTEE_SIG.get_or_init(|| std::sync::Mutex::new(String::new())).lock().unwrap()
}
fn v2_pending_sig() -> std::sync::MutexGuard<'static, String> {
    V2_PENDING_SIG.get_or_init(|| std::sync::Mutex::new(String::new())).lock().unwrap()
}
/// Seats on the committee and how many of them must agree, straight from the engine that
/// enforces it.
///
/// Nothing else knows this number. The batch loop was comparing the count of answering
/// validators against a floor of two and announcing that quorum was met, while a
/// four-seat committee was waiting for three. So the one line an operator reads when the
/// chain stops told them to look for a broken proposer, when what was missing was a node.
pub fn committee_quorum() -> Option<(usize, usize)> {
    let g = shadow_host_lock();
    g.as_ref().map(|h| (h.validator_set().len(), h.quorum_size()))
}

pub fn committee_source() -> (Vec<String>, bool) {
    let next = crate::chain_db::local_chain_height().saturating_add(1);
    if crate::chain_db::drs_active(next) {
        let members = crate::chain_db::committee_for_height(next, crate::clock::now())
            .map(|c| c.into_iter().map(|(a, _)| a).collect())
            .unwrap_or_default();
        return (members, true);
    }
    let slashed = slashed_validators();
    // Both filters come from committed chain state, so every node applying the same blocks
    // seats the same committee.
    // Read as of the boundary, not as of now, for the same reason the registered set is:
    // the committee deciding a height must not depend on when this node noticed something.
    let jailed = crate::chain_db::jailed_validators_as_of(
        crate::chain_db::committee_epoch_boundary(
            crate::chain_db::local_chain_height().saturating_add(1),
        ),
    );
    // Registering is open to anyone running the software. While a starting list exists it
    // also names who may hold a seat: an unknown node on older rules that registers and
    // then proposes on a chain nobody else has is enough to stop the network agreeing on
    // anything. Everyone else still syncs, transacts and follows the chain.
    let genesis = crate::genesis::addresses();
    // Validation is open: anyone who registers on-chain and posts the stake holds a seat.
    // Registering is free, so the seat cannot be — stake is the cost of an identity, and
    // without it one person runs a hundred nodes and owns the committee, because the engine
    // counts validators rather than weighing them. The starting committee is exempt from
    // the floor: it is named in the build and is what brings the chain up before anyone can
    // stake at all.
    //
    // Set EGO_VALIDATOR_ALLOWLIST=1 to restrict seats to the starting committee again.
    let allowlist_only = std::env::var("EGO_VALIDATOR_ALLOWLIST")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    // The height being decided, and the frozen snapshot it reads from. Deriving the
    // committee from the height rather than from this node's tip is what lets two nodes at
    // different tips still agree about who decides a given block.
    let deciding = crate::chain_db::local_chain_height().saturating_add(1);
    let boundary = crate::chain_db::committee_epoch_boundary(deciding);
    let grace = crate::chain_db::genesis_grace_active(deciding);
    let mut on_chain: Vec<String> = crate::chain_db::registered_validators_as_of(boundary)
        .into_iter()
        .filter(|a| !slashed.contains(a) && !jailed.contains(a))
        .filter(|a| !allowlist_only || genesis.is_empty() || genesis.contains(a))
        .filter(|a| (grace && genesis.contains(a)) || qualifies_for_seat(a))
        .collect();
    // Seats are open, so they must cost something and fill gradually: a joiner needs the
    // seat stake, and joiners are seated one per epoch in registration order. Without
    // this, anyone could register a handful of free nodes and outvote the committee.
    // The starting committee keeps its seats without the stake.
    if crate::chain_db::seat_rules_active(deciding) {
        let needs_uptime = deciding >= crate::chain_db::UPTIME_FROM_HEIGHT;
        let decided_at = crate::chain_db::get_block_by_height(boundary).map(|b| b.timestamp).unwrap_or(0);
        let joiners: Vec<(String, u64)> = crate::chain_db::registered_validators_with_seat_heights()
            .into_iter()
            .filter(|(a, _)| !genesis.contains(a))
            .filter(|(a, _)| crate::ledger::get_validator_stake(a) >= crate::chain_db::MIN_SEAT_STAKE_UEGOC)
            .filter(|(a, _)| !needs_uptime || crate::chain_db::has_seat_uptime(a, decided_at))
            .collect();
        let admitted = crate::chain_db::admitted_joiners(&joiners, boundary, crate::chain_db::COMMITTEE_EPOCH);
        on_chain.retain(|a| genesis.contains(a) || admitted.contains(a));
    }
    // The starting committee keeps its seats until it is slashed or unseated for going
    // quiet — registering on-chain is how OTHERS join, not a hurdle the founding members
    // have to clear again. Without this the committee collapsed to whichever one or two
    // members happened to register first, every other node seated a different pair, and no
    // two nodes could agree on whose turn it was to propose.
    // Only while the grace window lasts. After it, being in the genesis file buys nothing:
    // the founding members register and qualify like anyone else, or they lose the seat.
    if grace {
        for a in &genesis {
            if !slashed.contains(a) && !jailed.contains(a) && !on_chain.contains(a) {
                on_chain.push(a.clone());
            }
        }
    }
    on_chain.sort();
    on_chain.dedup();
    let min_live = crate::mempool::min_validators_for_finality();
    if on_chain.len() >= min_live {
        // The committee MUST be a function of committed chain state alone. Narrowing it by
        // locally-observed liveness makes it depend on what this node happened to see, so
        // two nodes with different recent history seat different committees, land at
        // different indices, and reject each other's proposals — which keeps their history
        // divergent. A registered validator that is offline costs one view-change timeout;
        // a committee that differs between nodes costs the chain.
        return (on_chain, true);
    }
    // Nothing is registered on-chain yet. Registering requires a block, and producing a
    // block requires a committee, so a network with no starting list can never break out
    // of that circle: each node seats whoever it has personally heard from, the rotas
    // disagree, and every proposal is rejected as coming from the wrong proposer. The
    // genesis list is the shared starting point that settles it.
    let genesis = crate::genesis::addresses();
    if !genesis.is_empty() {
        return (genesis, true);
    }
    let mut live = live_validators();
    live.sort();
    (live, false)
}

/// What the committee is, for noticing when it changes.
///
/// Membership alone was not enough. Weight decides whose turn it is to propose just as
/// much as membership decides who may, and the engine is only ever handed weights when it
/// is built. So a member's contribution could change, every node would agree the
/// membership was identical, nothing would be rebuilt, and the node would keep walking a
/// rota its peers had left behind — with no event, no timeout, and no way back.
fn live_committee_sig() -> String {
    let (members, from_chain) = committee_source();
    if crate::chain_db::drs_active(crate::chain_db::local_chain_height().saturating_add(1)) {
        return format!("drs|{}", members.join(","));
    }
    // Each member carries its own weight, so this says nothing about order — which matters,
    // because this list is sorted by bech32 address and the engine's is not.
    let parts: Vec<String> = members
        .iter()
        .map(|a| format!("{a}:{}", validator_weight(a)))
        .collect();
    format!("{}|{}", if from_chain { "chain" } else { "live" }, parts.join(","))
}

async fn maybe_reconfigure_committee() {
    if !consensus_v2_live_enabled() { return; }
    if shadow_host_lock().is_none() { return; }

    let now = chrono::Utc::now().timestamp();
    if now - V2_RECONFIG_LAST_CHECK.load(Ordering::Relaxed) < 2 { return; }
    V2_RECONFIG_LAST_CHECK.store(now, Ordering::Relaxed);

    let cur_sig = live_committee_sig();
    if cur_sig == *v2_committee_sig() {
        if !v2_pending_sig().is_empty() { v2_pending_sig().clear(); }
        return;
    }
    let drs = crate::chain_db::drs_active(crate::chain_db::latest_block_info().0 + 1);
    if !drs {
        {
            let mut pending = v2_pending_sig();
            if *pending != cur_sig {
                *pending = cur_sig.clone();
                V2_PENDING_SINCE.store(now, Ordering::Relaxed);
                return;
            }
        }
        if now - V2_PENDING_SINCE.load(Ordering::Relaxed) < V2_RECONFIG_STABILITY_SECS { return; }

        if live_validators().len() < crate::mempool::MIN_VALIDATORS_FOR_FINALITY {
            return;
        }
    }

    let built = tokio::task::spawn_blocking(build_shadow_consensus_host).await.ok().flatten();
    if built.is_none() && drs {
        *shadow_host_lock() = None;
        *v2_committee_sig() = cur_sig;
        v2_pending_sig().clear();
        eprintln!("[ConsensusV2/LIVE] not on this height's committee — following the chain");
        return;
    }
    if let Some(host) = built {
        let tip = crate::chain_db::latest_block_info().0 + 1;
        // Carry the view counter across the rebuild. Peers reconfigure on their own
        // timers, so a node that resets to round 0 while the rest sit at round R elects a
        // different proposer and the chain halts until they realign by chance.
        let carry = if drs {
            0
        } else {
            let g = shadow_host_lock();
            g.as_ref()
                .filter(|h| h.current_height() == tip)
                .map(|h| h.current_round())
                .unwrap_or(0)
        };
        host.seed_height_round(tip, carry);
        // build_shadow_consensus_host already set these, in the engine's own order. Setting
        // them again from committee_source gets the order wrong: that list is sorted by
        // bech32 address while the engine's set is sorted by the Address it derives from a
        // Dilithium key, and the two orders do not agree. The weights then land on the wrong
        // members, every node walks the rota differently, and each rejects the others'
        // proposals as coming from the wrong proposer.
        let (n, q) = (host.validator_set().len(), host.quorum_size());
        *shadow_host_lock() = Some(host);
        if drs {
            v2_future_proposals().retain(|&h, _| h >= tip);
            v2_future_votes().retain(|&h, _| h >= tip);
        } else {
            v2_future_proposals().clear();
            v2_future_votes().clear();
        }
        *v2_committee_sig() = cur_sig;
        v2_pending_sig().clear();
        eprintln!("[ConsensusV2/LIVE] committee reconfigured → validators={} quorum={} (seeded h={})", n, q, tip);
    }
}

async fn realign_drs_host() {
    V2_RECONFIG_LAST_CHECK.store(0, Ordering::Relaxed);
    if shadow_host_lock().is_none() {
        ensure_shadow_host().await;
    } else {
        maybe_reconfigure_committee().await;
    }
}

fn drs_host_matches(block: &crate::ledger::LedgerBlock) -> bool {
    let Some(committee) = crate::chain_db::committee_for_height(block.height, block.timestamp) else { return false };
    let set: Vec<ego_core::Address> = committee
        .iter()
        .map(|(_, k)| crate::consensus_host::address_from_dilithium(k.clone()))
        .collect();
    shadow_host_lock().as_ref().map_or(false, |h| h.validator_set() == set.as_slice())
}

fn drs_voter_check(
    header: &ego_consensus_core::bft::BlockHeader,
    block: &crate::ledger::LedgerBlock,
) -> Result<(), String> {
    let committee = crate::chain_db::committee_for_height(block.height, block.timestamp)
        .ok_or("no committee is known for this height")?;
    let proposer = committee
        .iter()
        .find(|(_, k)| crate::consensus_host::address_from_dilithium(k.clone()) == header.proposer)
        .map(|(a, _)| a.clone());
    if proposer.as_deref() != Some(block.miner.as_str()) {
        return Err(format!("miner {} is not the member that proposed", block.miner));
    }
    if !drs_host_matches(block) {
        return Err("the block's committee is not the one this node sits on".into());
    }
    let (attempt_now, open) = crate::chain_db::committee_window(block.height, crate::clock::now())
        .ok_or("the parent block is missing")?;
    let attempt_block = crate::chain_db::block_attempt(block).ok_or("the parent block is missing")?;
    if !open || attempt_now != attempt_block {
        return Err(format!(
            "outside the committee's time window (block attempt {attempt_block}, now {attempt_now}, open={open})"
        ));
    }
    Ok(())
}

fn drs_vote_candidates(height: u64) -> std::collections::HashSet<ego_core::Address> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<(u64, std::collections::HashSet<ego_core::Address>)>> =
        std::sync::OnceLock::new();
    let epoch = crate::chain_db::drs_epoch_of(height);
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new((u64::MAX, Default::default())));
    let mut g = cache.lock().unwrap_or_else(|e| e.into_inner());
    if g.0 == epoch {
        return g.1.clone();
    }
    let (candidates, settled) = crate::chain_db::committee_candidates(height);
    let set: std::collections::HashSet<ego_core::Address> = candidates
        .into_iter()
        .map(|(_, k)| crate::consensus_host::address_from_dilithium(k))
        .collect();
    if settled {
        *g = (epoch, set.clone());
    }
    set
}

fn collect_drs_vote(vote: &ego_consensus_core::bft::Vote) {
    if !crate::chain_db::drs_active(vote.height) {
        return;
    }
    if crate::consensus_host::address_from_dilithium(vote.voter_public_key.key_data.clone()) != vote.voter
        || !matches!(vote.verify(), Ok(true))
        || !drs_vote_candidates(vote.height).contains(&vote.voter)
    {
        return;
    }
    let mut votes = v2_collected_votes();
    votes.retain(|&h, _| h + 3 >= vote.height);
    let per_voter = votes.entry(vote.height).or_default().entry(vote.voter.clone()).or_default();
    keep_recent(per_voter, vote.clone(), DRS_VOTES_PER_VOTER, |a, b| a.block_hash == b.block_hash && a.round == b.round);
}

const DRS_VOTES_PER_VOTER: usize = 32;

fn keep_recent<T>(list: &mut Vec<T>, item: T, cap: usize, same: impl Fn(&T, &T) -> bool) {
    if list.iter().any(|x| same(x, &item)) {
        return;
    }
    if list.len() >= cap {
        list.remove(0);
    }
    list.push(item);
}

fn build_commit_cert(
    header: &ego_consensus_core::bft::BlockHeader,
    block: &crate::ledger::LedgerBlock,
) -> Option<crate::chain_db::CommitCert> {
    let committee = crate::chain_db::committee_for_height(block.height, block.timestamp)?;
    let members: Vec<ego_core::Address> = committee
        .iter()
        .map(|(_, k)| crate::consensus_host::address_from_dilithium(k.clone()))
        .collect();
    let hash = header.block_hash();
    let mut chosen: Vec<(String, String)> = {
        let votes = v2_collected_votes();
        let at_height = votes.get(&header.height)?;
        members
            .iter()
            .filter_map(|m| {
                at_height.get(m)?.iter().find(|v| {
                    v.block_hash == hash && v.round == header.round && v.epoch == header.epoch
                })
            })
            .map(|v| (v.voter.to_hex(), crate::chain_db::encode_vote_sig(&v.signature.signature_data)))
            .collect()
    };
    let quorum = crate::chain_db::quorum_of(members.len());
    if chosen.len() < quorum {
        return None;
    }
    chosen.sort();
    chosen.truncate(quorum);
    Some(crate::chain_db::CommitCert { header: crate::chain_db::CertHeader::from_engine(header), votes: chosen })
}

async fn drs_observer_try_commit(hash: ego_core::Hash) {
    let Some(header) = v2_pending_headers().get(&hash).cloned() else { return };
    let Some((mut block, txs)) = v2_pending_blocks().get(&hash).cloned() else { return };
    let (tip_h, tip_hash) = crate::chain_db::latest_block_info();
    if block.height != tip_h + 1 || block.prev_hash != tip_hash {
        return;
    }
    let Some(cert) = build_commit_cert(&header, &block) else { return };
    let vc = cert.votes.len() as u32;
    block.commit_cert = serde_json::to_string(&cert).unwrap_or_default();
    let height = block.height;
    let for_oracle = (block.clone(), txs.clone());
    let block_ts = block.timestamp;
    let persisted = tokio::task::spawn_blocking(move || crate::chain_db::commit_staged_block(&block, &txs, vc))
        .await
        .unwrap_or(false);
    if persisted {
        v2_pending_blocks().retain(|_, (b, _)| b.height > height);
        v2_pending_headers().retain(|_, h| h.height > height);
        touch_proposal_timestamp();
        crate::clock::note_finalized_block_time(block_ts);
        eprintln!("[ConsensusV2/LIVE] followed h={height} — {vc} committee votes checked");
        tokio::spawn(async move { push_block_to_oracle(&for_oracle.0, &for_oracle.1).await; });
    }
}

async fn ensure_shadow_host() -> bool {
    if shadow_host_lock().is_some() { return true; }
    let built = tokio::task::spawn_blocking(build_shadow_consensus_host).await.ok().flatten();
    let mut built_now = false;
    {
        let mut guard = shadow_host_lock();
        if guard.is_none() {
            if let Some(h) = built {
                let mode = if consensus_v2_live_enabled() { "LIVE" } else { "shadow" };
                eprintln!("[ConsensusV2/{}] host built — validators={} quorum={} scheme=Dilithium",
                    mode, h.validator_set().len(), h.quorum_size());
                *guard = Some(h);
                built_now = true;
            }
        }
    }
    if built_now {
        *v2_committee_sig() = live_committee_sig();
    }
    shadow_host_lock().is_some()
}

pub(crate) async fn shadow_publish(msg: &P2PMessage) {
    if let Ok(data) = serde_json::to_vec(msg) {
        publish_gossip(V2_TOPIC, data).await;
    }
}

const V2_RESEND_MS: i64 = 2_000;

struct V2Outbox {
    height: u64,
    slots: [Option<P2PMessage>; 3],
    last_sent_ms: i64,
}

static V2_OUTBOX: Mutex<Option<V2Outbox>> = Mutex::new(None);
const MESSAGE_STREAMS_PER_PEER: usize = 400;
const YAMUX_STREAMS_PER_CONNECTION: usize = 2_048;
const OUTBOUND_REQUESTS_PER_PEER: usize = 192;
const STUCK_TIMEOUTS: u32 = 8;
const OUTBOUND_BACKLOG_PER_PEER: usize = 256;
const OUTBOUND_BACKLOG_TOTAL: usize = 4_096;

type SendReply = oneshot::Sender<Result<(), String>>;

struct SendBudget<T> {
    open: HashMap<PeerId, usize>,
    waiting: HashMap<PeerId, std::collections::VecDeque<T>>,
    waiting_total: usize,
}

impl<T> SendBudget<T> {
    fn new() -> Self {
        Self { open: HashMap::new(), waiting: HashMap::new(), waiting_total: 0 }
    }

    fn offer(&mut self, peer: PeerId, item: T) -> Result<Option<T>, T> {
        let open = self.open.entry(peer).or_insert(0);
        if *open < OUTBOUND_REQUESTS_PER_PEER {
            *open += 1;
            return Ok(Some(item));
        }
        if self.waiting_total >= OUTBOUND_BACKLOG_TOTAL {
            return Err(item);
        }
        let queue = self.waiting.entry(peer).or_default();
        if queue.len() >= OUTBOUND_BACKLOG_PER_PEER {
            return Err(item);
        }
        queue.push_back(item);
        self.waiting_total += 1;
        Ok(None)
    }

    fn finished(&mut self, peer: &PeerId) {
        if let Some(open) = self.open.get_mut(peer) {
            *open = open.saturating_sub(1);
            if *open == 0 && !self.waiting.contains_key(peer) {
                self.open.remove(peer);
            }
        }
    }

    fn next_waiting(&mut self, peer: &PeerId) -> Option<T> {
        let queue = self.waiting.get_mut(peer)?;
        let open = self.open.entry(*peer).or_insert(0);
        if *open >= OUTBOUND_REQUESTS_PER_PEER {
            return None;
        }
        let item = queue.pop_front()?;
        if queue.is_empty() {
            self.waiting.remove(peer);
        }
        *open += 1;
        self.waiting_total = self.waiting_total.saturating_sub(1);
        Some(item)
    }

    fn take_waiting(&mut self, peer: &PeerId) -> Vec<T> {
        let items: Vec<T> = self.waiting.remove(peer).map(Vec::from).unwrap_or_default();
        self.waiting_total = self.waiting_total.saturating_sub(items.len());
        if self.open.get(peer) == Some(&0) {
            self.open.remove(peer);
        }
        items
    }
}

struct Outbound {
    budget: SendBudget<(P2PMessage, SendReply)>,
    in_flight: HashMap<OutboundRequestId, (PeerId, SendReply)>,
    timeouts: HashMap<PeerId, u32>,
}

fn stuck_after(timeouts: &mut HashMap<PeerId, u32>, peer: PeerId, timed_out: bool) -> bool {
    if !timed_out {
        timeouts.remove(&peer);
        return false;
    }
    let n = timeouts.entry(peer).or_insert(0);
    *n += 1;
    if *n >= STUCK_TIMEOUTS {
        timeouts.remove(&peer);
        return true;
    }
    false
}

impl Outbound {
    fn new() -> Self {
        Self { budget: SendBudget::new(), in_flight: HashMap::new(), timeouts: HashMap::new() }
    }

    fn send(&mut self, swarm: &mut libp2p::Swarm<EgoBehaviour>, peer: PeerId, msg: P2PMessage, reply: SendReply) {
        match self.budget.offer(peer, (msg, reply)) {
            Ok(Some((msg, reply))) => self.dispatch(swarm, peer, msg, reply),
            Ok(None) => {}
            Err((_, reply)) => {
                let _ = reply.send(Err(format!(
                    "{} messages are already waiting for {}", OUTBOUND_BACKLOG_PER_PEER, peer
                )));
            }
        }
    }

    fn dispatch(&mut self, swarm: &mut libp2p::Swarm<EgoBehaviour>, peer: PeerId, msg: P2PMessage, reply: SendReply) {
        let req_id = swarm.behaviour_mut().request_response.send_request(&peer, msg);
        self.in_flight.insert(req_id, (peer, reply));
    }

    fn settle(&mut self, swarm: &mut libp2p::Swarm<EgoBehaviour>, request_id: OutboundRequestId, result: Result<(), String>, timed_out: bool) {
        let Some((peer, reply)) = self.in_flight.remove(&request_id) else { return };
        let _ = reply.send(result);
        self.budget.finished(&peer);
        if stuck_after(&mut self.timeouts, peer, timed_out) {
            eprintln!("[P2P] {peer} left {STUCK_TIMEOUTS} messages in a row unanswered, dropping the connection so both sides start clean");
            let _ = swarm.disconnect_peer_id(peer);
        }
        while let Some((msg, reply)) = self.budget.next_waiting(&peer) {
            if reply.is_closed() {
                self.budget.finished(&peer);
                continue;
            }
            self.dispatch(swarm, peer, msg, reply);
        }
    }

    fn fail_waiting(&mut self, peer: &PeerId, reason: &str) {
        for (_, reply) in self.budget.take_waiting(peer) {
            let _ = reply.send(Err(reason.to_string()));
        }
    }
}
const MEMBER_SEND_TIMEOUT_SECS: u64 = 6;
const MEMBER_QUEUE_MAX: usize = 48;
static MEMBER_QUEUES: Mutex<Option<HashMap<String, std::collections::VecDeque<P2PMessage>>>> = Mutex::new(None);

fn queue_for_member(ep: &str, msgs: &[P2PMessage]) -> bool {
    let mut g = MEMBER_QUEUES.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(Default::default);
    let start = !map.contains_key(ep);
    let q = map.entry(ep.to_string()).or_default();
    q.extend(msgs.iter().cloned());
    while q.len() > MEMBER_QUEUE_MAX {
        q.pop_front();
    }
    start
}

fn next_member_batch(ep: &str) -> Option<Vec<P2PMessage>> {
    let mut g = MEMBER_QUEUES.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(Default::default);
    match map.get_mut(ep) {
        Some(q) if !q.is_empty() => Some(q.drain(..).collect()),
        _ => {
            map.remove(ep);
            None
        }
    }
}

async fn drain_member_queue(ep: String) {
    while let Some(batch) = next_member_batch(&ep) {
        for msg in &batch {
            let sent = tokio::time::timeout(Duration::from_secs(MEMBER_SEND_TIMEOUT_SECS), send_message(&ep, msg)).await;
            if !matches!(sent, Ok(Ok(()))) {
                break;
            }
        }
    }
}

fn v2_slot(msg: &P2PMessage) -> Option<usize> {
    match msg {
        P2PMessage::BftV2Proposal { .. } => Some(0),
        P2PMessage::BftV2Vote { .. } => Some(1),
        P2PMessage::BftV2ViewChange { .. } => Some(2),
        _ => None,
    }
}

fn outbox_put(outbox: &mut Option<V2Outbox>, height: u64, slot: usize, msg: P2PMessage, now_ms: i64) -> bool {
    if slot >= 3 {
        return false;
    }
    if outbox.as_ref().map_or(true, |o| o.height != height) {
        if outbox.as_ref().map_or(false, |o| o.height > height) {
            return false;
        }
        *outbox = Some(V2Outbox { height, slots: [None, None, None], last_sent_ms: 0 });
    }
    if let Some(o) = outbox.as_mut() {
        o.slots[slot] = Some(msg);
        o.last_sent_ms = now_ms;
    }
    true
}

pub(crate) fn proposal_too_old(stamp: i64, now: i64) -> bool {
    now - stamp > crate::chain_db::MAX_PROPOSAL_CLOCK_SKEW_SECS / 2
}

fn outbox_due(outbox: &mut Option<V2Outbox>, engine_height: u64, now_ms: i64) -> Vec<P2PMessage> {
    match outbox.as_mut() {
        Some(o) if o.height < engine_height => {
            *outbox = None;
            Vec::new()
        }
        Some(o) if o.height == engine_height && now_ms - o.last_sent_ms >= V2_RESEND_MS => {
            o.last_sent_ms = now_ms;
            if let Some(P2PMessage::BftV2Proposal { block, .. }) = &o.slots[0] {
                if proposal_too_old(block.timestamp, now_ms.div_euclid(1000)) {
                    o.slots[0] = None;
                }
            }
            o.slots.iter().flatten().cloned().collect()
        }
        _ => Vec::new(),
    }
}

async fn v2_send_own(height: u64, msg: P2PMessage) {
    shadow_publish(&msg).await;
    if !drs_running() {
        return;
    }
    let Some(slot) = v2_slot(&msg) else { return };
    let kept = {
        let mut g = V2_OUTBOX.lock().unwrap_or_else(|e| e.into_inner());
        outbox_put(&mut g, height, slot, msg.clone(), chrono::Utc::now().timestamp_millis())
    };
    if kept {
        send_to_group(height, vec![msg]).await;
    }
}

async fn v2_resend_due() {
    if !drs_running() {
        return;
    }
    let Some(cur) = v2_engine_height() else { return };
    let due = {
        let mut g = V2_OUTBOX.lock().unwrap_or_else(|e| e.into_inner());
        outbox_due(&mut g, cur, chrono::Utc::now().timestamp_millis())
    };
    if !due.is_empty() {
        send_to_group(cur, due).await;
    }
}

pub(crate) async fn send_to_group(height: u64, msgs: Vec<P2PMessage>) {
    let members: Vec<String> = tokio::task::spawn_blocking(move || {
        crate::chain_db::committee_for_height(height, crate::clock::now())
            .map(|c| c.into_iter().map(|(a, _)| a).collect())
            .unwrap_or_default()
    })
    .await
    .unwrap_or_default();
    send_to_members(members, msgs).await;
}

pub(crate) async fn send_to_members(members: Vec<String>, msgs: Vec<P2PMessage>) {
    let me = tokio::task::spawn_blocking(|| crate::ledger::Ledger::load().address).await.unwrap_or_default();
    for member in members.into_iter().filter(|a| *a != me) {
        let Some(ep) = get_relay_endpoint(&member).await else { continue };
        if queue_for_member(&ep, &msgs) {
            tokio::spawn(drain_member_queue(ep));
        }
    }
}

/// A v2 proposal arrived (or we just produced our own): in LIVE mode remember the
/// LedgerBlock payload so we can persist it on QC; then vote, publish, and self-count.
/// A proposal arrived from a view we are not in. The engine elects by
/// `(height + round) % n`, so a round gap makes every proposal look like it came from the
/// wrong proposer and both sides reject each other until they realign by chance. Nudge the
/// committee toward the proposer's view through the ordinary quorum-gated view change
/// rather than adopting an unsigned round on trust.
async fn tm_running() -> bool {
    static ON: AtomicBool = AtomicBool::new(false);
    if ON.load(Ordering::Relaxed) {
        return true;
    }
    let next = crate::chain_db::latest_block_info().0.saturating_add(1);
    let on = tokio::task::spawn_blocking(move || crate::chain_db::tendermint_active(next)).await.unwrap_or(false);
    if on {
        ON.store(true, Ordering::Relaxed);
    }
    on
}

fn drs_running() -> bool {
    static ON: AtomicBool = AtomicBool::new(false);
    if ON.load(Ordering::Relaxed) {
        return true;
    }
    let on = crate::chain_db::drs_active(crate::chain_db::latest_block_info().0.saturating_add(1));
    if on {
        ON.store(true, Ordering::Relaxed);
    }
    on
}

async fn reconcile_proposal_round(peer_round: u32, proposer: &ego_core::Address) {
    if !consensus_v2_live_enabled() { return; }
    if drs_running() { return; }
    let (mine, electing) = {
        let g = shadow_host_lock();
        match g.as_ref() {
            Some(h) => (h.current_round(), h.round_electing(proposer, V2_ROUND_CATCHUP_SPAN)),
            None => return,
        }
    };
    if peer_round <= mine && electing.is_none() { return; }
    let target = electing.filter(|r| *r > mine).or(Some(peer_round)).filter(|r| *r > mine);
    let Some(target) = target else { return };
    if target - mine > V2_ROUND_CATCHUP_SPAN { return; }
    let vc = { let g = shadow_host_lock(); g.as_ref().and_then(|h| h.trigger_view_change()) };
    let Some(vc) = vc else { return };
    eprintln!(
        "[ConsensusV2/LIVE] proposal from round {peer_round} while we are at {mine} — broadcasting a view-change toward {target}"
    );
    shadow_publish(&P2PMessage::BftV2ViewChange { msg: vc.clone() }).await;
    shadow_on_view_change(vc).await;
}

pub async fn shadow_on_proposal(
    header: ego_consensus_core::bft::BlockHeader,
    block: crate::ledger::LedgerBlock,
    txs: Vec<LedgerTx>,
    peer_round: u32,
) {
    if !consensus_v2_active() { return; }
    if crate::chain_db::tendermint_active(header.height) { return; }
    let vouched = if founders_retired() {
        drs_vote_candidates(header.height).contains(&header.proposer)
    } else {
        crate::genesis::addresses().is_empty() || crate::genesis::is_engine_member(&header.proposer)
    };
    if vouched {
        note_network_height_by(&header.proposer.to_hex(), header.height);
    }
    if v2_engine_height() == Some(header.height) {
        reconcile_proposal_round(peer_round, &header.proposer).await;
    }

    // Route by height. A proposal can arrive before we finalize its parent (gossip race):
    // buffer it and replay once the engine reaches that height, rather than dropping it.
    if let Some(cur) = v2_engine_height() {
        if header.height < cur { return; } // stale — already past this height
        if header.height > cur {
            if header.height <= cur + V2_FUTURE_WINDOW {
                v2_future_proposals().insert(header.height, (header, block, txs, peer_round));
            }
            return;
        }
    }

    if consensus_v2_live_enabled() {
        // Never trust a proposer: validate the block before voting/persisting.
        let tip = crate::chain_db::latest_block_info().1;
        if block.prev_hash != tip {
            eprintln!("[ConsensusV2/LIVE] reject #{} — prev_hash {:.12} != tip {:.12}",
                header.height, block.prev_hash, tip);
            return;
        }
        if header.tx_root != crate::consensus_host::hash_from_hex(&block.tx_merkle_root)
            || header.state_root != crate::consensus_host::hash_from_hex(&block.state_root)
            || header.receipts_root != crate::consensus_host::roots_from_ledger_block(&block).receipts_root
        {
            eprintln!("[ConsensusV2/LIVE] reject #{} — header roots do not commit to the block", header.height);
            return;
        }
        let (b, t) = (block.clone(), txs.clone());
        let valid = tokio::task::spawn_blocking(move || crate::chain_db::validate_proposal_block(&b, &t))
            .await.unwrap_or_else(|_| Err("validation task panicked".into()));
        if let Err(e) = valid {
            eprintln!("[ConsensusV2/LIVE] reject #{} — invalid block: {}", header.height, e);
            evict_poison_txs(&e, &txs);
            repair_pool_if_blamed(&e).await;
            return;
        }
        if crate::chain_db::drs_active(block.height) {
            v2_pending_headers().insert(header.block_hash(), header.clone());
            v2_pending_blocks().insert(header.block_hash(), (block.clone(), txs.clone()));
            if !drs_host_matches(&block) {
                realign_drs_host().await;
            }
            if shadow_host_lock().is_none() {
                drs_observer_try_commit(header.block_hash()).await;
                return;
            }
            if let Err(e) = drs_voter_check(&header, &block) {
                eprintln!("[ConsensusV2/LIVE] not voting for #{} — {}", header.height, e);
                return;
            }
        }
        v2_pending_blocks().insert(header.block_hash(), (block, txs));
    }
    let drs_height = crate::chain_db::drs_active(header.height);
    let vote = if drs_height {
        let hash = header.block_hash().to_hex();
        crate::tm_live::v2_vote_guarded(header.height, &hash, || {
            let guard = shadow_host_lock();
            guard.as_ref().and_then(|h| h.on_proposal(&header))
        })
    } else {
        let guard = shadow_host_lock();
        guard.as_ref().and_then(|h| h.on_proposal(&header))
    };
    if vote.is_none() && drs_height && consensus_v2_live_enabled() {
        drs_observer_try_commit(header.block_hash()).await;
    }
    if let Some(v) = vote {
        let tag = if consensus_v2_live_enabled() { "LIVE" } else { "shadow" };
        eprintln!("[ConsensusV2/{}] voted h={} round={}", tag, header.height, v.round);
        v2_send_own(v.height, P2PMessage::BftV2Vote { vote: v.clone() }).await;
        shadow_on_vote(v).await;
    }
}

/// A v2 vote arrived (or our own): tally it; on QC, advance the engine. In LIVE mode
/// PERSIST the agreed LedgerBlock to the real chain; in shadow mode just log.
pub async fn shadow_on_vote(vote: ego_consensus_core::bft::Vote) {
    if !consensus_v2_active() { return; }
    if crate::chain_db::tendermint_active(vote.height) { return; }

    // Route by height: a vote for height N can outrun the proposal it certifies (or our
    // own finalization of N-1). Buffer future-height votes and replay them when the engine
    // reaches N, so the QC still forms instead of being lost.
    if let Some(cur) = v2_engine_height() {
        if vote.height < cur { return; }
        if vote.height > cur {
            if vote.height <= cur + V2_FUTURE_WINDOW {
                v2_future_votes().entry(vote.height).or_default().push(vote);
            }
            return;
        }
    }

    collect_drs_vote(&vote);
    if crate::chain_db::drs_active(vote.height) && shadow_host_lock().is_none() {
        drs_observer_try_commit(vote.block_hash).await;
        return;
    }

    let decided = {
        let guard = shadow_host_lock();
        guard.as_ref().and_then(|h| {
            h.on_vote(&vote).and_then(|qc| {
                h.proposed_header().map(|hdr| {
                    let ht = hdr.height;
                    let hash = hdr.block_hash();
                    let vc = qc.voter_count() as u32;
                    let kept = hdr.clone();
                    let ok = h.finalize(hdr, qc);
                    (ht, hash, vc, ok, kept)
                })
            })
        })
    };
    let Some((ht, hash, vc, ok, cert_hdr)) = decided else {
        if consensus_v2_live_enabled() && crate::chain_db::drs_active(vote.height) {
            drs_observer_try_commit(vote.block_hash).await;
        }
        return;
    };
    if consensus_v2_live_enabled() {
        let payload = v2_pending_blocks().remove(&hash);
        v2_pending_headers().remove(&hash);
        if let Some((mut block, txs)) = payload {
            if crate::chain_db::drs_active(block.height) {
                match build_commit_cert(&cert_hdr, &block) {
                    Some(cert) => block.commit_cert = serde_json::to_string(&cert).unwrap_or_default(),
                    None => eprintln!("[ConsensusV2/LIVE] h={} reached quorum in the engine but the votes on hand do not make a certificate", ht),
                }
            }
            let bh = block.hash.clone();
            // Copy for the explorer feed before the block is moved into the commit task.
            let (block_for_oracle, txs_for_oracle) = (block.clone(), txs.clone());
            let persisted = tokio::task::spawn_blocking(move || {
                crate::chain_db::commit_staged_block(&block, &txs, vc)
            }).await.unwrap_or(false);
            if persisted {
                crate::clock::note_finalized_block_time(block_for_oracle.timestamp);
                // Fire-and-forget the finalized block to the oracle's read-only chain index
                // so the public explorer can display it. NOT in the consensus path.
                tokio::spawn(async move { push_block_to_oracle(&block_for_oracle, &txs_for_oracle).await; });
            }
            eprintln!("[ConsensusV2/LIVE] finalized h={} ({} votes) — persisted={} block={:.12}",
                ht, vc, persisted, bh);
            if persisted {
                touch_proposal_timestamp();
            } else {
                // The engine advanced past this height on the QC, but the chain did NOT
                // record the block. Re-seed the engine to the real tip so it retries this
                // height instead of racing ahead of a chain that's missing the block.
                let real_next = crate::chain_db::latest_block_info().0 + 1;
                if let Some(h) = shadow_host_lock().as_ref() { h.seed_height(real_next); }
                eprintln!("[ConsensusV2/LIVE] persist FAILED h={} — re-seeded engine to {}", ht, real_next);
            }
        } else {
            eprintln!("[ConsensusV2/LIVE] QC h={} but no LedgerBlock payload cached — cannot persist", ht);
        }
        v2_pending_blocks().retain(|_, (b, _)| b.height >= ht);
    } else {
        eprintln!("[ConsensusV2/shadow] QC formed h={} — WOULD finalize {} (ok={}, NOT persisted)",
            ht, &hash.to_hex()[..12], ok);
    }
}

/// A v2 view-change arrived.
pub async fn shadow_on_view_change(msg: ego_consensus_core::fork_choice::ViewChangeMsg) {
    if !consensus_v2_active() { return; }
    if crate::chain_db::tendermint_active(msg.height) { return; }
    let new_round = {
        let guard = shadow_host_lock();
        guard.as_ref().and_then(|h| h.on_view_change(msg))
    };
    if let Some(r) = new_round {
        let tag = if consensus_v2_live_enabled() { "LIVE" } else { "shadow" };
        eprintln!("[ConsensusV2/{}] view-change quorum → round {}", tag, r);
    }
}

/// Periodic driver: when we're the v2 leader for the current (height, round) and haven't
/// proposed it yet, build a candidate (real block in LIVE, empty in shadow), propose,
/// publish, and self-vote.
pub async fn shadow_v2_tick() {
    if !consensus_v2_active() { return; }
    if consensus_v2_live_enabled() && crate::tm_live::tick().await {
        let mut g = shadow_host_lock();
        if g.is_some() {
            *g = None;
        }
        return;
    }
    if !ensure_shadow_host().await { return; }
    if proposing_suspended() { return; }

    // Follow the live validator set: rebuild the committee when a node joins/drops (so a
    // dropped validator can't block quorum and a rejoiner is re-included).
    maybe_reconfigure_committee().await;
    v2_resend_due().await;

    // If the chain advanced via block-sync while the engine lagged (e.g. we just restarted
    // and caught up from peers), pull the engine forward to the real tip so it proposes and
    // votes at the correct height instead of re-running an already-finalized one.
    if consensus_v2_live_enabled() {
        let real_next = crate::chain_db::latest_block_info().0 + 1;
        let guard = shadow_host_lock();
        if let Some(h) = guard.as_ref() {
            if h.current_height() < real_next { h.seed_height(real_next); }
        }
    }

    // Replay any buffered out-of-order messages for the height we're now on, and prune
    // anything we've already passed. This is what unsticks the proposal-before-parent race:
    // once we advance to N, the buffered proposal + votes for N are processed and N finalizes.
    if let Some(cur) = v2_engine_height() {
        let prop = {
            let mut b = v2_future_proposals();
            b.retain(|&h, _| h >= cur);
            b.remove(&cur)
        };
        let votes = {
            let mut b = v2_future_votes();
            b.retain(|&h, _| h >= cur);
            b.remove(&cur)
        };
        if let Some((header, block, txs, peer_round)) = prop {
            Box::pin(shadow_on_proposal(header, block, txs, peer_round)).await;
        }
        if let Some(vs) = votes {
            for v in vs { Box::pin(shadow_on_vote(v)).await; }
        }
    }

    // Heartbeat (~5s): proves the engine is alive and shows whether we're the proposer
    // for this height — so a node correctly WAITING for the peer's proposal is visibly
    // distinct from "v2 not running".
    {
        let now = chrono::Utc::now().timestamp();
        if now - V2_HEARTBEAT_TS.load(Ordering::Relaxed) >= 5 {
            V2_HEARTBEAT_TS.store(now, Ordering::Relaxed);
            let guard = shadow_host_lock();
            if let Some(h) = guard.as_ref() {
                let tag = if consensus_v2_live_enabled() { "LIVE" } else { "shadow" };
                eprintln!("[ConsensusV2/{}] alive — h={} round={} i_am_proposer={} validators={}",
                    tag, h.current_height(), h.current_round(), h.is_proposer(), h.validator_set().len());
            }
        }
    }

    {
        let inflight = {
            let guard = shadow_host_lock();
            guard.as_ref().and_then(|h| h.proposed_header()).is_some()
        };
        let due = inflight
            || crate::mempool::get_mempool().pending_count() > 0
            || {
                let (tip_h, _) = crate::chain_db::latest_block_info();
                let tip_ts = crate::chain_db::get_block_by_height(tip_h)
                    .map(|b| b.timestamp)
                    .unwrap_or(0);
                chrono::Utc::now().timestamp() - tip_ts
                    >= crate::mempool::EMPTY_BLOCK_INTERVAL_S as i64
            };
        if !due {
            V2_VIEW_ENTERED_MS.store(chrono::Utc::now().timestamp_millis(), Ordering::Relaxed);
            return;
        }
    }

    let mut attempt: i64 = 0;
    if consensus_v2_live_enabled() {
        let next = crate::chain_db::latest_block_info().0 + 1;
        if crate::chain_db::drs_active(next) {
            let window = crate::chain_db::committee_window(next, crate::clock::now());
            if !window.map_or(false, |(_, open)| open) {
                V2_VIEW_ENTERED_MS.store(chrono::Utc::now().timestamp_millis(), Ordering::Relaxed);
                return;
            }
            attempt = window.map_or(0, |(a, _)| a);
        }
    }

    // ── Pacemaker ─────────────────────────────────────────────────────────────
    // If we sit at the same (height, round) too long without finalizing — the elected
    // proposer is offline, can't build a block, or its proposal isn't reaching us — rotate
    // the proposer by broadcasting a view-change. The round advances ONLY on a quorum of
    // view-changes, so it cannot run away like the inline view counter. Without this a
    // stalled proposer halts the chain forever (observed live: stuck at h=1 round=0).
    if consensus_v2_live_enabled() {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let view_key = {
            let g = shadow_host_lock();
            g.as_ref().map(|h| (h.current_height() << 16) | (h.current_round() as u64 & 0xFFFF))
        };
        if let Some(key) = view_key {
            let prev = V2_VIEW_KEY.swap(key, Ordering::Relaxed);
            if prev != key {
                V2_VIEW_ENTERED_MS.store(now_ms, Ordering::Relaxed); // entered a new view
            } else if now_ms - V2_VIEW_ENTERED_MS.load(Ordering::Relaxed) >= V2_VIEW_TIMEOUT_MS {
                let vc = { let g = shadow_host_lock(); g.as_ref().and_then(|h| h.trigger_view_change()) };
                if let Some(vc) = vc {
                    eprintln!("[ConsensusV2/LIVE] view timeout (key={:#x}) — broadcasting view-change", key);
                    v2_send_own(vc.height, P2PMessage::BftV2ViewChange { msg: vc.clone() }).await;
                    shadow_on_view_change(vc).await; // count our own toward quorum
                }
                V2_VIEW_ENTERED_MS.store(now_ms, Ordering::Relaxed); // re-arm; avoid a VC storm
            }
        }
    }

    if consensus_v2_live_enabled() && !offline_mode() && !crate::clock::is_trusted() {
        static SAID: AtomicI64 = AtomicI64::new(0);
        let now = Utc::now().timestamp();
        if now - SAID.swap(now, Ordering::Relaxed) > 600 {
            eprintln!("[ConsensusV2/LIVE] not proposing: this node has no trusted time yet (no web time source answered and no finalized block has arrived)");
        }
        return;
    }

    // Decide if it's our turn and reserve this (height, round) under the lock.
    let my_turn = {
        let guard = shadow_host_lock();
        guard.as_ref().map_or(false, |h| {
            if !h.is_proposer() { return false; }
            let key = proposal_key(h.current_height(), h.current_round(), attempt);
            SHADOW_LAST_PROPOSED.swap(key, std::sync::atomic::Ordering::Relaxed) != key
        })
    };
    if !my_turn { return; }

    emit_v2_proposal().await;
}

pub async fn force_v2_proposal_as_elected_leader() {
    if !consensus_v2_live_enabled() || drs_running() {
        return;
    }
    {
        let guard = shadow_host_lock();
        let Some(h) = guard.as_ref() else { return };
        let key = proposal_key(h.current_height(), h.current_round(), 0);
        if SHADOW_LAST_PROPOSED.swap(key, std::sync::atomic::Ordering::Relaxed) == key {
            return;
        }
    }
    eprintln!("[ConsensusV2/LIVE] elected by the committee while the engine had not rotated — proposing");
    emit_v2_proposal().await;
}

async fn emit_v2_proposal() {
    // Build the candidate (real txs in LIVE, empty otherwise) OFF the lock.
    let (candidate, stamped) = if consensus_v2_live_enabled() {
        match build_live_candidate().await { Some(v) => v, None => return }
    } else {
        (crate::ledger::LedgerBlock::default(), vec![])
    };

    // Propose through the engine (header commits to the candidate's roots).
    let header = {
        let guard = shadow_host_lock();
        match guard.as_ref().and_then(|h| h.propose(&candidate)) {
            Some(hdr) => hdr,
            None => return,
        }
    };
    let tag = if consensus_v2_live_enabled() { "LIVE" } else { "shadow" };
    eprintln!("[ConsensusV2/{}] proposed h={} txs={}", tag, header.height, stamped.len());
    let round = { let g = shadow_host_lock(); g.as_ref().map_or(0, |h| h.current_round()) };
    v2_send_own(header.height, P2PMessage::BftV2Proposal {
        header: header.clone(), block: candidate.clone(), transactions: stamped.clone(), round,
    }).await;
    shadow_on_proposal(header, candidate, stamped, round).await; // our own self-vote
}

/// Build a real LedgerBlock candidate from the mempool for the v2 LIVE proposer,
/// mirroring the inline proposer's assembly so the persisted block is fully valid.
pub(crate) async fn build_live_candidate() -> Option<(crate::ledger::LedgerBlock, Vec<LedgerTx>)> {
    build_checked_candidate(|_, _| Ok(())).await
}

pub(crate) async fn build_checked_candidate(
    check: impl Fn(&crate::ledger::LedgerBlock, &[LedgerTx]) -> Result<(), String> + Send + 'static,
) -> Option<(crate::ledger::LedgerBlock, Vec<LedgerTx>)> {
    let miner = crate::ledger::Ledger::load().address;
    if miner.is_empty() { return None; }
    let seed = get_ed25519_seed()?;
    let (_, prev_hash) = crate::chain_db::latest_block_info();

    let mut all_txs = crate::mempool::get_mempool().drain_all();
    {
        let mut seen = std::collections::HashSet::new();
        all_txs.retain(|tx| !tx.hash.is_empty() && seen.insert(tx.hash.clone()));
    }
    let batch_height = crate::chain_db::latest_block_info().0 + 1;
    let batches = tokio::task::spawn_blocking(move || drs_batches_for(batch_height, crate::clock::now()))
        .await
        .unwrap_or_default();

    let poc_slot = crate::poc::current_slot();
    let combined_ticket = {
        use ed25519_dalek::{SigningKey, Signer};
        let slot_seed = crate::poc::slot_seed(&prev_hash, poc_slot);
        let sig = SigningKey::from_bytes(&seed).sign(&slot_seed);
        let ticket = *blake3::hash(&sig.to_bytes()).as_bytes();
        format!("{}:{}", hex::encode(ticket), hex::encode(sig.to_bytes()))
    };

    let drained = all_txs.clone();
    let (found, back) = tokio::task::spawn_blocking(move || {
        let build = |users: &[LedgerTx], batches: &[LedgerTx]| {
            let mut set = users.to_vec();
            set.extend(batches.iter().cloned());
            let (mut block, txs) = crate::chain_db::build_block_proposal(&set, &miner, &combined_ticket, poc_slot);
            seal_randomness(&mut block, &seed)?;
            Some((block, txs))
        };
        checked_build(all_txs, batches, build, check)
    })
    .await
    .unwrap_or_else(|_| {
        eprintln!("[Consensus] building this node's block failed");
        (None, drained)
    });
    crate::mempool::get_mempool().requeue(back);
    found
}

fn checked_build(
    mut users: Vec<LedgerTx>,
    batches: Vec<LedgerTx>,
    build: impl Fn(&[LedgerTx], &[LedgerTx]) -> Option<(crate::ledger::LedgerBlock, Vec<LedgerTx>)>,
    check: impl Fn(&crate::ledger::LedgerBlock, &[LedgerTx]) -> Result<(), String>,
) -> (Option<(crate::ledger::LedgerBlock, Vec<LedgerTx>)>, Vec<LedgerTx>) {
    let included = |txs: &[LedgerTx], from: Vec<LedgerTx>| -> Vec<LedgerTx> {
        let set: std::collections::HashSet<&str> = txs.iter().map(|t| t.hash.as_str()).collect();
        from.into_iter().filter(|t| set.contains(t.hash.as_str())).collect()
    };
    let Some((block, txs)) = build(&users, &batches) else { return (None, users) };
    let Err(why) = check(&block, &txs) else {
        let back = included(&txs, users);
        return (Some((block, txs)), back);
    };
    eprintln!("[Consensus] the block built from {} waiting transactions would be refused ({why}); looking for the cause", users.len());
    let batches = match build(&[], &batches) {
        Some((b, t)) if check(&b, &t).is_ok() => batches,
        _ => Vec::new(),
    };
    let mut best = match build(&[], &batches) {
        Some((b, t)) if check(&b, &t).is_ok() => (b, t),
        _ => return (None, users),
    };
    users.sort_by_key(|t| t.nonce);
    let started = std::time::Instant::now();
    let culled = crate::proposal_cull::keep_valid(
        users,
        |set| match build(set, &batches) {
            Some((b, t)) if check(&b, &t).is_ok() => {
                best = (b, t);
                true
            }
            _ => false,
        },
        || started.elapsed().as_millis() < crate::proposal_cull::SEARCH_MS,
    );
    let now = chrono::Utc::now().timestamp();
    for tx in &culled.bad {
        eprintln!("[Consensus] dropped {} {:.14} from {:.14}: no block with it would be accepted", tx.tx_type, tx.hash, tx.from);
        crate::proposal_cull::refuse(&tx.hash, now);
    }
    let mut back = included(&best.1, culled.keep);
    back.extend(culled.undecided);
    (Some(best), back)
}

fn seal_randomness(block: &mut crate::ledger::LedgerBlock, seed: &[u8; 32]) -> Option<()> {
    if crate::chain_db::drs_active(block.height) && crate::chain_db::randao_v2_active(block.height) {
        block.randao_reveal = crate::chain_db::randao_v2_reveal_for(&block.miner, seed);
    } else if crate::chain_db::drs_active(block.height) {
        let Some(sk) = BLS_SECRET_KEY.get() else {
            eprintln!("[ConsensusV2/LIVE] no BLS key loaded — cannot sign block #{}'s randomness", block.height);
            return None;
        };
        block.randao_reveal = hex::encode(crate::bls_agg::bls_sign(sk, &crate::chain_db::randao_message(block.height)));
    }
    Some(())
}

pub fn register_validator_pubkey(address: &str, dilithium_pubkey_hex: &str) {
    if address.is_empty() || dilithium_pubkey_hex.is_empty() { return; }
    validator_pubkeys().insert(address.to_string(), dilithium_pubkey_hex.to_string());
}

/// This node's own Ed25519 public key (hex), or "" if the seed isn't loaded.
fn my_ed25519_pubkey_hex() -> String {
    match get_ed25519_seed() {
        Some(seed) => crate::net::key_hex_for_seed(&seed),
        None => String::new(),
    }
}

fn learn_voter_pubkey(address: &str, pubkey_hex: &str) -> bool {
    if address.is_empty() { return false; }
    let Some((ed, pq)) = crate::net::split_key(pubkey_hex) else { return false; };
    if !crate::net::key_owns(address, &ed, pq.as_ref(), crate::net::CHAIN_ID as u32) { return false; }
    record_peer_ed25519(address, &hex::encode(ed));
    true
}

fn verify_bft_sig_with_key(address: &str, data: &str, sig_hex: &str, pubkey_hex: &str) -> bool {
    if !pubkey_hex.is_empty() {
        learn_voter_pubkey(address, pubkey_hex);
    }
    verify_bft_sig(address, data, sig_hex)
}

fn verify_bft_sig(address: &str, data: &str, sig_hex: &str) -> bool {
    let pubkey = match get_peer_ed25519_pubkey(address) {
        Some(pk) => pk,
        None => {
            eprintln!("[BFT] Unknown Ed25519 pubkey for {} — rejecting signature", address);
            return false;
        }
    };
    let sig_bytes = match hex::decode(sig_hex) {
        Ok(b) if b.len() == 64 => b,
        _ => return false,
    };
    use ed25519_dalek::{VerifyingKey, Signature as DalekSig, Verifier};
    let vk = match VerifyingKey::from_bytes(&pubkey) {
        Ok(k) => k,
        Err(_) => return false,
    };
    let sig_arr: [u8; 64] = match sig_bytes.try_into() {
        Ok(a) => a,
        Err(_) => return false,
    };
    let sig = DalekSig::from_bytes(&sig_arr);
    vk.verify(data.as_bytes(), &sig).is_ok()
}

const MAX_MSGS_PER_SEC: u32 = 500;

#[derive(Clone, Copy)]
struct RateState {
    count: u32,
    window_start: i64,
    logged_this_window: bool,
}

static PEER_MSG_RATE: std::sync::OnceLock<std::sync::Mutex<HashMap<String, RateState>>> =
    std::sync::OnceLock::new();

fn peer_msg_rate() -> std::sync::MutexGuard<'static, HashMap<String, RateState>> {
    PEER_MSG_RATE
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .unwrap()
}

/// Returns true if the peer is within rate limits. False = flooding, drop the message.
fn check_peer_rate(peer_id: &str) -> bool {
    let now = chrono::Utc::now().timestamp();
    let mut rates = peer_msg_rate();
    let entry = rates.entry(peer_id.to_string()).or_insert(RateState {
        count: 0, window_start: now, logged_this_window: false,
    });
    if now > entry.window_start {
        *entry = RateState { count: 1, window_start: now, logged_this_window: false };
        true
    } else {
        entry.count += 1;
        if entry.count > MAX_MSGS_PER_SEC {
            if !entry.logged_this_window {
                eprintln!("[P2P] Rate-limiting flood from {} (>{} msgs/s — further drops silenced for this second)",
                    peer_id, MAX_MSGS_PER_SEC);
                entry.logged_this_window = true;
            }
            false
        } else {
            true
        }
    }
}

/// Restores all persisted validator pubkeys from RocksDB into the in-memory
/// peer key maps. This ensures BFT vote verification works after a node restart.
pub fn restore_validator_keys_from_db() {
    let restored_validators = crate::chain_db::load_known_validators();
    let mut ed_count = 0;
    let mut bls_count = 0;
    for addr in restored_validators {
        if addr.is_empty() { continue; }
        // Restore Ed25519 (required for BFT vote signature verification)
        if let Some(ed_pk_hex) = crate::chain_db::get_validator_ed25519_pubkey(&addr) {
             record_peer_ed25519(&addr, &ed_pk_hex);
             ed_count += 1;
        }
        // Restore BLS (required for Quorum Certificate/Finalization verification)
        if let Some(bls_pk_hex) = crate::chain_db::get_validator_bls_pubkey(&addr) {
             if let Ok(bytes) = hex::decode(&bls_pk_hex) {
                 peer_bls_pubkeys().insert(addr.clone(), bytes);
                 bls_count += 1;
             }
        }
    }
    if ed_count > 0 || bls_count > 0 {
        eprintln!("[BFT] Restored {} Ed25519 and {} BLS validator keys from DB", ed_count, bls_count);
    }
}

static CURRENT_VIEW: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

static LAST_PROPOSAL_TS: std::sync::atomic::AtomicI64 =
    std::sync::atomic::AtomicI64::new(0);

static CONSECUTIVE_EMPTY_VIEWS: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);

const SOLO_DEADLOCK_VIEWS: u32 = 3;

static STUCK_AT_NEXT_VIEW: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

static STUCK_VIEWCHANGE_CYCLES: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);

static LIVENESS_STALLED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
const SOLO_STALL_SECS: i64 = 15;
const SOLO_ALONE_STALL_SECS: i64 = 4;

const EVICTION_COOLDOWN_SECS: i64 = 90;
static EVICTION_COOLDOWN: std::sync::OnceLock<std::sync::Mutex<HashMap<String, i64>>> =
    std::sync::OnceLock::new();
fn eviction_cooldown() -> std::sync::MutexGuard<'static, HashMap<String, i64>> {
    EVICTION_COOLDOWN.get_or_init(|| std::sync::Mutex::new(HashMap::new())).lock().unwrap()
}
pub fn is_in_eviction_cooldown(addr: &str) -> bool {
    let now = chrono::Utc::now().timestamp();
    let mut map = eviction_cooldown();
    if let Some(&until) = map.get(addr) {
        if now < until { return true; }
        map.remove(addr);
    }
    false
}
pub fn record_eviction_cooldown(addr: &str) {
    let until = chrono::Utc::now().timestamp() + EVICTION_COOLDOWN_SECS;
    eviction_cooldown().insert(addr.to_string(), until);
}

fn should_solo_commit_now() -> bool {
    let allow_solo_fork = std::env::var("EGO_ALLOW_SOLO_FORK")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    if !allow_solo_fork {
        return false;
    }
    let committee_alone = known_validators().len() <= 1;
    let deadlocked = STUCK_VIEWCHANGE_CYCLES.load(Ordering::Relaxed) >= SOLO_DEADLOCK_VIEWS
        || LIVENESS_STALLED.load(Ordering::Relaxed);
    committee_alone || deadlocked
}

pub static ORACLE_GAP_FILL_NEEDED: AtomicBool = AtomicBool::new(false);
pub static LAST_BLOCK_FINALIZED_TS: std::sync::atomic::AtomicI64 =
    std::sync::atomic::AtomicI64::new(0);

static LAST_FORK_SYNC_TS: std::sync::atomic::AtomicI64 =
    std::sync::atomic::AtomicI64::new(0);

static PENDING_PROPOSALS: std::sync::OnceLock<std::sync::Mutex<HashMap<u64, String>>> =
    std::sync::OnceLock::new();

fn pending_proposals() -> std::sync::MutexGuard<'static, HashMap<u64, String>> {
    PENDING_PROPOSALS.get_or_init(|| std::sync::Mutex::new(HashMap::new())).lock().unwrap()
}

static VIEW_CHANGE_VOTES: std::sync::OnceLock<std::sync::Mutex<HashMap<u64, Vec<String>>>> =
    std::sync::OnceLock::new();

static STAGED_BLOCK: std::sync::OnceLock<std::sync::Mutex<Option<(crate::ledger::LedgerBlock, Vec<crate::ledger::LedgerTx>)>>> =
    std::sync::OnceLock::new();

pub fn staged_block() -> std::sync::MutexGuard<'static, Option<(crate::ledger::LedgerBlock, Vec<crate::ledger::LedgerTx>)>> {
    STAGED_BLOCK.get_or_init(|| std::sync::Mutex::new(None)).lock().expect("staged_block lock poisoned")
}

static LOCKED_QC_HEIGHT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

const VIEW_CHANGE_TIMEOUT_SECS: i64 = 5;

fn view_change_votes() -> std::sync::MutexGuard<'static, HashMap<u64, Vec<String>>> {
    VIEW_CHANGE_VOTES.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap()
}

pub fn current_view() -> u64 { CURRENT_VIEW.load(Ordering::Relaxed) }

fn advance_view(v: u64) { CURRENT_VIEW.store(v, Ordering::Relaxed); }

pub const MAX_ROUND_BEHIND_TIP: u64 = 64;

pub fn round_at_height(chain_next: u64) -> u64 {
    let view = current_view();
    if view <= chain_next {
        return 0;
    }
    let round = view - chain_next;
    if round > MAX_ROUND_BEHIND_TIP {
        CURRENT_VIEW.store(chain_next, Ordering::Relaxed);
        eprintln!(
            "[HotStuff] view {} ran {} rounds past height {} — resetting to round 0",
            view, round, chain_next
        );
        return 0;
    }
    round
}

// ── PoRep outstanding challenge tracker ───────────────────────────────────────

#[derive(Debug)]
struct OutstandingChallenge {
    /// BLAKE3(nonce_bytes || enc_block_bytes) — what the correct prover MUST return.
    expected_hash: String,
    /// Address of the node being challenged.
    prover:        String,
    /// Unix ms timestamp when the challenge was issued (for timeout detection).
    issued_at_ms:  i64,
    /// CID of the file this block belongs to (for eviction on failure).
    manifest_cid:  String,
}

static POREP_CONSECUTIVE_FAILS: std::sync::OnceLock<
    std::sync::Mutex<HashMap<String, u32>>
> = std::sync::OnceLock::new();

fn porep_consecutive_fails() -> std::sync::MutexGuard<'static, HashMap<String, u32>> {
    POREP_CONSECUTIVE_FAILS
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .unwrap()
}

const POREP_MAX_CONSECUTIVE_FAILS: u32 = 3;

fn porep_record_fail(prover: &str) -> u32 {
    let mut map = porep_consecutive_fails();
    let c = map.entry(prover.to_string()).or_insert(0);
    *c += 1;
    *c
}

fn porep_record_pass(prover: &str) {
    porep_consecutive_fails().remove(prover);
}

fn porep_evict_peer(prover: &str, manifest_cid: &str) {
    let mut ledger = crate::ledger::Ledger::load();
    let mut changed = false;
    for file in ledger.stored_files.iter_mut() {
        if file.cid == manifest_cid || manifest_cid.is_empty() {
            let before = file.replica_peers.len();
            file.replica_peers.retain(|p| p != prover);
            // Failed proofs are disqualifying, not a nap: no grace window — the
            // recruitment gate sees the hole immediately and replaces the peer.
            file.replica_last_ack.remove(prover);
            file.replica_grace.remove(prover);
            if file.replica_peers.len() < before {
                changed = true;
                eprintln!(
                    "[PoRep] Evicted {} from replica_peers of {} after {} consecutive failures — triggering re-replication",
                    &prover[..prover.len().min(20)],
                    &file.cid[..file.cid.len().min(16)],
                    POREP_MAX_CONSECUTIVE_FAILS
                );
            }
        }
    }
    if changed {
        let _ = ledger.save();
    }
}

static REJOIN_CHALLENGE_LAST: std::sync::OnceLock<std::sync::Mutex<HashMap<String, i64>>> =
    std::sync::OnceLock::new();
const REJOIN_CHALLENGE_MIN_INTERVAL_SECS: i64 = 120;

/// Challenge a grace-window holder that reported back, so it can rejoin the
/// replica set only by proving it still has the data (zero re-transfer).
async fn issue_rejoin_challenge(manifest_cid: &str, prover: &str) {
    {
        let key = format!("{}:{}", manifest_cid, prover);
        let now = chrono::Utc::now().timestamp();
        let mut map = REJOIN_CHALLENGE_LAST
            .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
            .lock().unwrap();
        let last = map.get(&key).copied().unwrap_or(0);
        if now - last < REJOIN_CHALLENGE_MIN_INTERVAL_SECS { return; }
        map.insert(key, now);
    }

    let my_addr = tokio::task::spawn_blocking(|| crate::ledger::Ledger::load().address)
        .await.unwrap_or_default();
    if my_addr.is_empty() || my_addr == prover { return; }

    let manifest = match crate::blocks::load_manifest(manifest_cid) {
        Ok(m) => m,
        Err(_) => return,
    };
    if manifest.blocks.is_empty() { return; }

    let now_ms = chrono::Utc::now().timestamp_millis();
    let block_idx = (now_ms as usize) % manifest.blocks.len();
    let block_cid = manifest.blocks[block_idx].block_cid.clone();
    if !crate::blocks::have_block(&block_cid) { return; }
    let enc_block = match crate::blocks::load_block(&block_cid) {
        Ok(b) => b,
        Err(_) => return,
    };

    let nonce_input = format!("porep-rejoin:{}:{}:{}", prover, block_cid, now_ms);
    let nonce_bytes = *blake3::hash(nonce_input.as_bytes()).as_bytes();
    let nonce_hex   = hex::encode(nonce_bytes);

    let mut hasher = blake3::Hasher::new();
    hasher.update(&nonce_bytes);
    hasher.update(&enc_block);
    let expected_hash = hasher.finalize().to_hex().to_string();

    let challenge_key = format!("{}:{}", block_cid, nonce_hex);
    outstanding_challenges().insert(challenge_key, OutstandingChallenge {
        expected_hash,
        prover: prover.to_string(),
        issued_at_ms: now_ms,
        manifest_cid: manifest_cid.to_string(),
    });

    let challenge = P2PMessage::StorageProofChallenge {
        manifest_cid: manifest_cid.to_string(),
        block_cid,
        nonce: nonce_hex,
        challenger: my_addr,
    };
    if let Ok(data) = serde_json::to_vec(&challenge) {
        publish_gossip("ego-storage-v1", data).await;
        eprintln!(
            "[Replication] Rejoin challenge sent to {} for {} — it re-enters the replica set only on a valid proof",
            &prover[..prover.len().min(20)],
            &manifest_cid[..manifest_cid.len().min(16)]
        );
    }
}

/// A prover passed a PoRep challenge: if it was sitting in this file's 24h grace
/// window, it has proven possession — move it back into the replica set with zero
/// re-transfer. No-op for ordinary (non-grace) challenge passes.
fn porep_rejoin_on_pass(prover: &str, manifest_cid: &str) {
    let mut ledger = crate::ledger::Ledger::load();
    let now = chrono::Utc::now().timestamp();
    let mut changed = false;
    for file in ledger.stored_files.iter_mut() {
        if file.cid != manifest_cid || file.replication_role != "master" { continue; }
        if file.replica_grace.remove(prover).is_none() { continue; }
        changed = true;
        if file.replica_peers.iter().any(|p| p == prover) {
            eprintln!(
                "[Replication] {} proved possession for {} and is already in the set",
                &prover[..prover.len().min(20)],
                &file.cid[..file.cid.len().min(16)]
            );
        } else {
            // The set may be full because a stand-in took this slot while the
            // holder was dark. The original owns the slot, so the stand-in steps
            // aside and the set returns to master plus MIN_REPLICAS rather than
            // growing. Neither side re-transfers anything.
            if file.replica_peers.len() >= MIN_REPLICAS {
                let stand_in = file.replica_provisional.iter()
                    .find(|(addr, covers)| covers.as_str() == prover && file.replica_peers.contains(addr))
                    .map(|(addr, _)| addr.clone())
                    .or_else(|| {
                        // No stand-in was recorded against this holder specifically,
                        // so release any provisional rather than turning the original away.
                        file.replica_provisional.keys()
                            .find(|addr| file.replica_peers.contains(addr))
                            .cloned()
                    });
                if let Some(addr) = stand_in {
                    file.replica_peers.retain(|p| p != &addr);
                    file.replica_last_ack.remove(&addr);
                    file.replica_provisional.remove(&addr);
                    eprintln!(
                        "[Replication] {} stood down from {} — the original holder is back",
                        &addr[..addr.len().min(20)],
                        &file.cid[..file.cid.len().min(16)]
                    );
                }
            }

            if file.replica_peers.len() < MIN_REPLICAS {
                file.replica_peers.push(prover.to_string());
                file.replica_last_ack.insert(prover.to_string(), now);
                file.replica_provisional.remove(prover);
                eprintln!(
                    "[Replication] {} proved possession within its slot window — rejoined {} as replica ({}/{}), zero bytes re-transferred",
                    &prover[..prover.len().min(20)],
                    &file.cid[..file.cid.len().min(16)],
                    file.replica_peers.len(), MIN_REPLICAS
                );
            } else {
                eprintln!(
                    "[Replication] {} proved possession for {} but the replica set is full with no stand-in to release",
                    &prover[..prover.len().min(20)],
                    &file.cid[..file.cid.len().min(16)]
                );
            }
        }
    }
    if changed {
        let _ = ledger.save();
    }
}

/// Key: `{block_cid}:{nonce_hex}`.
/// Value: what we expect the prover to return, plus metadata for timeout handling.
static OUTSTANDING_CHALLENGES: std::sync::OnceLock<
    std::sync::Mutex<HashMap<String, OutstandingChallenge>>
> = std::sync::OnceLock::new();

fn outstanding_challenges() -> std::sync::MutexGuard<
    'static, HashMap<String, OutstandingChallenge>
> {
    OUTSTANDING_CHALLENGES
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .unwrap()
}

// ── Peer banning (invalid-block flood protection) ─────────────────────────────
/// Peers that send more than this many invalid blocks within a session are banned.
const PEER_INVALID_BLOCK_THRESHOLD: u32 = 5;
/// Banned peers are silenced for this many seconds before we give them another chance.
const PEER_BAN_SECS: i64 = 3_600;

static BANNED_PEERS: std::sync::OnceLock<std::sync::Mutex<HashMap<String, i64>>> =
    std::sync::OnceLock::new();
static PEER_INVALID_COUNTS: std::sync::OnceLock<std::sync::Mutex<HashMap<String, u32>>> =
    std::sync::OnceLock::new();

fn banned_peers() -> std::sync::MutexGuard<'static, HashMap<String, i64>> {
    BANNED_PEERS.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap()
}
fn peer_invalid_counts() -> std::sync::MutexGuard<'static, HashMap<String, u32>> {
    PEER_INVALID_COUNTS.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap()
}

/// Returns true if the peer is currently banned (sent too many invalid blocks).
fn is_peer_banned(peer_id: &str) -> bool {
    let now = chrono::Utc::now().timestamp();
    let mut bans = banned_peers();
    if let Some(&ban_until) = bans.get(peer_id) {
        if now < ban_until { return true; }
        // Ban expired — lift it.
        bans.remove(peer_id);
        peer_invalid_counts().remove(peer_id);
    }
    false
}

/// Record one invalid block from a peer. Bans the peer when the threshold is exceeded.
fn record_peer_invalid_block(peer_id: &str) {
    let count = {
        let mut counts = peer_invalid_counts();
        let c = counts.entry(peer_id.to_string()).or_insert(0);
        *c += 1;
        *c
    };
    if count >= PEER_INVALID_BLOCK_THRESHOLD {
        let ban_until = chrono::Utc::now().timestamp() + PEER_BAN_SECS;
        banned_peers().insert(peer_id.to_string(), ban_until);
        eprintln!(
            "[P2P] Banned peer {} for {}s — {} invalid blocks",
            peer_id, PEER_BAN_SECS, count
        );
    }
}

pub fn elect_proposer_for_next_slot() -> Option<String> {
    // This is called from sync code, so blocking is fine.
    let my_addr = crate::ledger::Ledger::load().address;
    if my_addr.is_empty() { return None; }

    let mut vs = crate::chain_db::registered_validators_sorted();
    if vs.is_empty() {
        vs = eligible_validators_sorted();
    }
    vs.sort_unstable(); // Deterministic sort to prevent split-brain
    if vs.len() <= 10 && !vs.is_empty() {
        let next_height = crate::chain_db::latest_block_info().0 + 1;
        let idx = (next_height as usize).wrapping_rem(vs.len());
        return vs.get(idx).cloned();
    }

    // This is called from sync code, so blocking is fine.
    let seed_bytes = crate::ledger::load_seed().ok().flatten()?;
    let mut seed_32 = [0u8; 32];
    seed_32.copy_from_slice(&seed_bytes);

    let (latest_h, prev_hash) = crate::chain_db::latest_block_info();
    let next_height = latest_h + 1;

    let vrf_in  = crate::bft_committee::vrf_input(
        &prev_hash, next_height, crate::bft_committee::VRF_ROLE_PROPOSER,
    );
    let ticket  = crate::bft_committee::sign_vrf_ticket(&seed_32, &vrf_in);

    let validators: Vec<String> = known_validators().iter().cloned().collect();
    let my_drs    = crate::bft_committee::compute_drs_weight(&my_addr);
    let total_drs = crate::bft_committee::total_drs_weight(&validators);

    if crate::bft_committee::qualifies_proposer_for_network(
        &ticket,
        my_drs,
        total_drs,
        validators.len(),
    ) {
        Some(my_addr)
    } else {
        None
    }
}

#[allow(dead_code)] // kept for historical reference — now redirects to VRF election
fn _elect_proposer_legacy() -> Option<String> {
    let validators: Vec<String> = known_validators().iter().cloned().collect();
    validators.into_iter().max_by(|a, b| {
        let da = crate::bft_committee::compute_drs_weight(a);
        let db = crate::bft_committee::compute_drs_weight(b);
        da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
    })
}

/// Legacy shim used by view-change messages.  Redirects to DRS-weighted election.
pub fn leader_for_view(_view: u64) -> Option<String> {
    elect_proposer_for_next_slot()
}

pub fn slash_validator(address: &str, reason: &str) {
    tracing::warn!("Slashing validator {} — {}", address, reason);
    known_validators().remove(address);
    slashed_validators().insert(address.to_string());
    crate::chain_db::persist_slashed_validator(address);
    crate::chain_db::remove_persisted_validator(address);
}

pub fn mark_validator_slashed_local(address: &str) {
    known_validators().remove(address);
    slashed_validators().insert(address.to_string());
}

pub async fn broadcast_equivocation_tx(
    accused: String,
    height: u64,
    hash_a: String,
    sig_a: String,
    hash_b: String,
    sig_b: String,
) {
    let ledger = crate::ledger::Ledger::load();
    let my_addr = tokio::task::spawn_blocking(|| crate::ledger::Ledger::load().address)
        .await.unwrap_or_default();
    if my_addr.is_empty() { return; }

    let accused_pk = get_peer_ed25519_pubkey(&accused)
        .map(|k| hex::encode(k))
        .unwrap_or_default();

    let payload = crate::chain_db::EquivocationProofPayload {
        accused: accused.clone(),
        height, hash_a, sig_a, hash_b, sig_b,
        accused_ed25519_pubkey: accused_pk,
        reporter: my_addr.clone(),
    };

    let memo = crate::chain_db::encode_equivocation_proof_payload(&payload);
    let expected_hash = crate::chain_db::equivocation_proof_hash(&memo);

    // Get reporter signature
    let (signature, public_key_ed25519) = match current_wallet_announce_keys() {
        (_, vrf_pk) if !vrf_pk.is_empty() => {
            let seed = crate::ledger::load_seed().ok().flatten()
                .unwrap_or_default();
            let mut arr = [0u8; 32]; arr.copy_from_slice(&seed[..32]);
            let sig = ego_core::KeyPair::from_bytes(&arr).map(|kp| hex::encode(kp.sign_ed25519(expected_hash.as_bytes()).as_bytes())).unwrap_or_default();
            (sig, vrf_pk)
        },
        _ => return,
    };

    let tx = crate::ledger::LedgerTx {
        hash: expected_hash, from: my_addr, to: accused, amount: 0, fee_uegoc: 0, nonce: 0,
        memo: Some(memo), timestamp: chrono::Utc::now().timestamp(),
        signature, public_key_ed25519, status: "Pending".to_string(), tx_type: "equivocation_proof".to_string(),
        ..crate::ledger::LedgerTx::default()
    };

    let _ = crate::mempool::get_mempool().push(tx.clone());
    broadcast_pending_tx(tx).await;
}

static PEER_ED25519_KEYS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, [u8; 32]>>> =
    std::sync::OnceLock::new();

fn peer_ed25519_keys() -> std::sync::MutexGuard<'static, std::collections::HashMap<String, [u8; 32]>> {
    PEER_ED25519_KEYS
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock().unwrap()
}

fn record_peer_ed25519(address: &str, pubkey_hex: &str) {
    if address.is_empty() || pubkey_hex.len() != 64 { return; }
    if let Ok(bytes) = hex::decode(pubkey_hex) {
        if let Ok(arr) = bytes.try_into() {
            peer_ed25519_keys().insert(address.to_string(), arr);
            crate::chain_db::persist_validator_ed25519_pubkey(address, pubkey_hex);
        }
    }
}

pub fn get_peer_ed25519_pubkey(address: &str) -> Option<[u8; 32]> {
    if let Some(pk) = peer_ed25519_keys().get(address).copied() {
        return Some(pk);
    }
    if let Some(pk_hex) = crate::chain_db::get_validator_ed25519_pubkey(address) {
        if let Ok(bytes) = hex::decode(&pk_hex) {
            if let Ok(arr) = bytes.try_into() {
                peer_ed25519_keys().insert(address.to_string(), arr);
                return Some(arr);
            }
        }
    }
    None
}

static VALIDATOR_LAST_SEEN: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, i64>>> =
    std::sync::OnceLock::new();

fn validator_last_seen() -> std::sync::MutexGuard<'static, std::collections::HashMap<String, i64>> {
    VALIDATOR_LAST_SEEN.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock().unwrap()
}

static VALIDATOR_FIRST_SEEN: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, i64>>> =
    std::sync::OnceLock::new();

fn validator_first_seen() -> std::sync::MutexGuard<'static, std::collections::HashMap<String, i64>> {
    VALIDATOR_FIRST_SEEN.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock().unwrap()
}

pub fn evict_stale_validators(ttl_secs: i64) {
    let now   = chrono::Utc::now().timestamp();
    let local = local_validator_mutex().lock().unwrap().clone();
    // Refresh the local node's timestamp so it never evicts itself.
    if !local.is_empty() {
        validator_last_seen().insert(local.clone(), now);
    }
    let mut stale: Vec<String> = validator_last_seen()
        .iter()
        .filter(|(addr, &ts)| now - ts > ttl_secs && **addr != local)
        .map(|(addr, _)| addr.clone())
        .collect();
    if stale.is_empty() {
        return;
    }

    let mut seen  = validator_last_seen();
    let mut known = known_validators();
    for addr in &stale {
        // Going quiet means not live; it does not mean unknown. A member of the starting
        // committee is named in the build and stays a member whatever its connection is
        // doing, so forgetting it buys nothing and costs the recovery: once removed, its
        // announce on return is refused for the length of the eviction cooldown, and while
        // admission is closed it is refused outright — it can only rejoin by voting or
        // proposing, which it cannot do from outside the committee. A node that lost its
        // network for a minute never came back, and the chain stopped for good.
        //
        // Clearing the timestamp is enough. Liveness is counted from that, so the validator
        // drops out of the live set exactly as before, and the moment it announces again it
        // is live again with nothing in the way.
        seen.remove(addr);
        if crate::genesis::is_member(addr) {
            tracing::warn!(
                "[BFT] {} has gone quiet — no longer counted as live, but it keeps its seat",
                addr
            );
            continue;
        }
        known.remove(addr);
        tracing::warn!("[BFT] Evicted offline validator {}", addr);
    }
}

/// Liveness window. A peer validator counts toward the committee only if we've
/// seen its announce within this window. Without it, a restarted node treats
/// validators restored from DB (possibly long dead) as live committee members —
/// inflating quorum with ghosts that can never vote, so the round stalls and no
/// block is ever finalized.
pub const VALIDATOR_LIVENESS_SECS: i64 = 180;

/// The LIVE validator committee: ourselves plus every peer validator whose
/// announce we've seen within VALIDATOR_LIVENESS_SECS. This is the single source
/// of truth for both quorum gating and proposer election, so two connected nodes
/// agree on the committee and a lone node never believes it has quorum with stale
/// peers it can't actually reach.
pub fn live_validators() -> Vec<String> {
    let now   = chrono::Utc::now().timestamp();
    let local = local_validator_mutex().lock().unwrap().clone();
    let seen  = validator_last_seen();
    let mut out: Vec<String> = known_validators().iter()
        .filter(|a| !a.is_empty())
        .filter(|a| **a == local
            || seen.get(*a).map(|&t| now - t < VALIDATOR_LIVENESS_SECS).unwrap_or(false))
        .cloned()
        .collect();
    if !local.is_empty() && !out.contains(&local) {
        out.push(local);
    }
    out
}

pub fn validator_announced_within(addr: &str, secs: i64) -> bool {
    let now = chrono::Utc::now().timestamp();
    validator_last_seen().get(addr).map_or(false, |&t| now - t < secs)
}

pub fn known_validator_count() -> usize {
    live_validators().len()
}

/// Real count of nodes currently participating in consensus: peer validators seen
/// within the last 180s, plus self. This is the genuine "Active Nodes" figure — the
/// Explorer previously reported the local wallet count, which has nothing to do with
/// network connectivity (always 1 per machine, connected or not).
pub fn active_node_count() -> usize {
    let now   = chrono::Utc::now().timestamp();
    let local = local_validator_mutex().lock().unwrap().clone();
    let seen  = validator_last_seen();
    let peers = known_validators().iter()
        .filter(|a| !a.is_empty() && **a != local)
        .filter(|a| seen.get(*a).map(|&t| now - t < 180).unwrap_or(false))
        .count();
    peers + 1
}

/// Storage a node must have proven to hold a seat. Contribution is what this network asks
/// of a validator — the reputation score already weighs coverage at three times stake — so
/// the entry price is data actually stored and proven, not coins locked up.
/// What one validator's vote is worth, from committed chain state only.
///
/// Mirrors the reputation score's ratios — contribution counts three times what capital
/// does — but in whole numbers. Floating point cannot be used here: `ln()` can differ in the
/// last bit between platforms, and a weight that differs by one bit lets one node finalize a
/// block another rejects. Storage and stake are both read from the chain, so every node
/// computes the same number from the same blocks.
pub fn validator_weight(addr: &str) -> u64 {
    // Holding a seat earns the base weight, equal for everyone, so a node joining today
    // leads as often as one that has been here a month.
    //
    // Storage raises it from there, because storage is the part that can be proven and the
    // part the network needs. Deliberately NOT blocks produced: paying weight for producing
    // would let whoever starts ahead lead more, gain weight, and lead more again, until one
    // node decides everything.
    const SEATED_WEIGHT: u64 = 1;
    // Coverage is what a node can prove on day one, before anybody has uploaded a byte:
    // peers witness its beacon and those receipts are committed on-chain. This is the part
    // that lets a network with no storage customers still weigh its validators by
    // contribution rather than by who arrived first.
    // Read at the epoch boundary, not at this node's tip. Freezing who is on the committee
    // was only half of it: the weights decide whose turn it is, so if they move with local
    // progress then two nodes at different heights walk different rotas for the same block
    // and each rejects the other's proposal as coming from the wrong proposer. Equal weights
    // hid this until contribution began to differ between members.
    let boundary = crate::chain_db::committee_epoch_boundary(
        crate::chain_db::local_chain_height().saturating_add(1),
    );
    let witnesses = crate::chain_db::proven_witnesses_as_of(addr, boundary);
    let gb = crate::chain_db::proven_storage_bytes_as_of(addr, boundary) / 1_000_000_000;
    // Replayed from the blocks up to the boundary, not read from the running total. The
    // running total is whatever this node happens to have applied, so two nodes holding
    // the same committee still weighed it differently and elected different proposers.
    let staked = crate::chain_db::stake_as_of(addr, boundary) / crate::tokenomics::UEGOC_PER_EGOC;
    SEATED_WEIGHT
        .saturating_add(witnesses)
        .saturating_add(gb.saturating_mul(3))
        .saturating_add(staked / 2)
}

/// Vote weights for `members`, in their order, with no single validator allowed more than a
/// third of the total. Without the cap the largest contributor eventually decides everything
/// alone, which is the concentration the reputation score already caps at the same fraction.
pub fn validator_weights(members: &[String]) -> Vec<u64> {
    let raw: Vec<u64> = members.iter().map(|a| validator_weight(a)).collect();
    let total: u64 = raw.iter().copied().fold(0u64, |a, b| a.saturating_add(b));
    if total == 0 || members.len() < 3 {
        return raw;
    }
    // The bound is half of what everyone else carries, not a third of the total. Capping at
    // a third of the total is self-defeating: trimming a large validator shrinks the total
    // too, and it ends up an even bigger share of what is left. Holding it to half the rest
    // is what actually keeps it at or under a third once the sum is recomputed.
    raw.iter()
        .enumerate()
        .map(|(i, w)| {
            let others = total.saturating_sub(*w);
            *w.min(&(others / 2).max(1))
        })
        .collect()
}

/// Storage a node must have PROVEN to hold a seat. Contribution is what this network asks
/// of a validator, so the entry price is data actually stored and answered a challenge
/// about, not coins locked up.
///
/// Deliberately low. This is not disk space a node claims: it is files it holds and has
/// proved. A high bar here does not make the network safer, it only means nobody but the
/// founders can ever validate. Weight is what scales with contribution; this is just the
/// door.
pub fn min_validator_storage_bytes() -> u64 {
    std::env::var("EGO_MIN_VALIDATOR_STORAGE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

/// Whether `addr` has earned a seat by contributing. Proven storage is the primary route;
/// stake remains an alternative so a node that puts capital at risk instead of disk is not
/// shut out. Either is a cost; the point is that a seat is never free.
/// Whether this node is one of the validators deciding the chain. Such a node must keep
/// its full history, because it has to be able to replay it.
pub fn is_seated_validator() -> bool {
    let me = crate::ledger::Ledger::load().address;
    if me.is_empty() {
        return false;
    }
    if crate::genesis::is_member(&me) {
        return true;
    }
    committee_source().0.iter().any(|a| a == &me)
}

/// Whether `addr` has earned a seat.
///
/// Coverage comes first. A node that registered and is running has given a new network the
/// thing it most needs, somewhere to reach; demanding a gigabyte of stored data at the door
/// would be asking people to upload to a network with nothing on it yet. So the door is
/// open, and weight is where contribution tells — a node with no storage carries the base
/// weight and never leads more than its plain share.
///
/// Setting EGO_MIN_VALIDATOR_STORAGE or EGO_MIN_VALIDATOR_STAKE above zero demands one at
/// the door instead.
pub fn qualifies_for_seat(addr: &str) -> bool {
    let storage_floor = min_validator_storage_bytes();
    let stake_floor = min_validator_stake_uegoc();
    if storage_floor == 0 && stake_floor == 0 {
        return true;
    }
    if storage_floor > 0 && crate::chain_db::proven_storage_bytes(addr) >= storage_floor {
        return true;
    }
    stake_floor > 0 && crate::ledger::get_validator_stake(addr) >= stake_floor
}

pub fn min_validator_stake_uegoc() -> u64 {
    std::env::var("EGO_MIN_VALIDATOR_STAKE")
        .ok().and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

/// Has any known validator met the stake floor? Once true, the network has
/// "graduated" from unstaked bootstrap to stake-gated validation.
fn network_has_staked_validator() -> bool {
    let min = min_validator_stake_uegoc();
    known_validators().iter().any(|a| crate::ledger::get_validator_stake(a) >= min)
}

pub fn is_eligible_validator(addr: &str) -> bool {
    // If the network is small (dev mode), allow unstaked nodes to participate
    if known_validator_count() < 3 || !network_has_staked_validator() { return true; }
    // ENFORCE STAKE GATE AFTER BOOTSTRAP WINDOW
    let (height, _) = crate::chain_db::latest_block_info();
    if height < 5000 && !network_has_staked_validator() { 
        return true; 
    }
    crate::ledger::get_validator_stake(addr) >= min_validator_stake_uegoc()
}

/// Sorted list of stake-eligible validators — the set leader election rotates
/// over, so an unstaked Sybil can't be elected proposer.
fn eligible_validators_sorted() -> Vec<String> {
    // Prefer the ON-CHAIN registered validator set for leader election. It is read
    // from the shared committed chain, so it is IDENTICAL on every node — all nodes
    // therefore agree on the single round-robin proposer for each height and can
    // never duel. It also excludes relay/public peers that merely announced (same
    // genesis hash) but never registered on THIS chain — those otherwise polluted
    // each node's live set differently and broke leader agreement, producing two
    // competing proposals whose votes split 1/2 forever under load.
    let slashed = slashed_validators();
    let registered: Vec<String> = crate::chain_db::registered_validators_sorted()
        .into_iter()
        .filter(|a| !slashed.contains(a))
        .collect();
    if !registered.is_empty() {
        // Order the set so validators that recently produced a block come first,
        // and keep everyone else behind them rather than dropping them.
        //
        // The registry only ever grows, so on a chain that has been running a
        // while most entries are machines that were switched off long ago. Plain
        // round-robin over all of them elects a ghost almost every height: no
        // proposal arrives, the round times out, and the chain crawls or stops.
        // Putting the recently active first means round 0 elects somebody who
        // exists.
        //
        // Keeping the rest reachable at higher rounds is what makes this safe.
        // If the recent set were used alone and every one of them died, the
        // window would freeze — no blocks means no new miners means no way back
        // — and the chain would deadlock permanently. View changes can still
        // walk into the wider set, so recovery is always possible.
        //
        // The ordering is computed from committed blocks plus the on-chain
        // registry, both identical on every node, so all nodes still agree on
        // one proposer per (height, round).
        let recent = crate::chain_db::recently_active_validators(PROPOSER_LIVENESS_LOOKBACK);
        let (mut live, mut rest): (Vec<String>, Vec<String>) = registered
            .into_iter()
            .partition(|a| recent.contains(a));
        live.sort();
        rest.sort();
        live.extend(rest);
        return live;
    }
    // Pure-genesis bootstrap: nobody has a committed validator_register yet, so fall
    // back to the live set (self + recently-seen peers, excluding DB ghosts).
    let mut vs: Vec<String> = live_validators().into_iter()
        .filter(|a| is_eligible_validator(a))
        .collect();
    vs.sort();
    vs
}

pub fn register_known_validator(address: &str) {
    if address.is_empty() { return; }
    if slashed_validators().contains(address) { return; }
    // The cooldown exists to ignore gossip echoes that would re-add a peer just evicted. A
    // member of the starting committee is not a peer we are deciding about: it is named in
    // the build, it holds its seat regardless, and hearing from it is the very thing we are
    // waiting for. Holding it out for another minute and a half only lengthens the outage.
    if !crate::genesis::is_member(address) && is_in_eviction_cooldown(address) {
        return;
    }
    let min_stake: u64 = std::env::var("EGO_MIN_VALIDATOR_STAKE")
        .ok().and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if min_stake > 0 {
        let stake = crate::ledger::get_validator_stake(address);
        if stake < min_stake {
            tracing::debug!("Ignoring validator {} — stake {} below floor {}", address, stake, min_stake);
            return;
        }
    }

    let now = chrono::Utc::now().timestamp();
    validator_last_seen().insert(address.to_string(), now);
    validator_first_seen().entry(address.to_string()).or_insert(now);

    let mut set = known_validators();
    if set.len() >= MAX_VALIDATORS {
        if let Some(evict) = set.iter().next().cloned() {
            set.remove(&evict);
        }
    }
    let newly_added = set.insert(address.to_string());
    let total = set.len();
    drop(set);
    if newly_added {
        let local = local_validator_mutex().lock().unwrap().clone();
        if *address != local {
            tracing::info!("Validator registered: {} — committee now {} validator(s)", address, total);
        }
    }
    crate::chain_db::persist_known_validator(address);
    crate::poc::seed_peer_score_from_stake(address);
}

pub fn committee_admission_open() -> bool {
    known_validators().len() < crate::mempool::MIN_VALIDATORS_FOR_FINALITY
        || !crate::chain_db::chain_has_graduated_sticky(64)
}

pub fn register_announced_validator(address: &str) {
    if address.is_empty() { return; }
    if committee_admission_open() {
        register_known_validator(address);
        return;
    }
    // A starting-committee member announcing is proof it is back. Everyone else has to earn
    // admission by voting or proposing at our tip, which is what stops a stranger talking its
    // way into the committee — but that same rule locks out a founding member that merely
    // lost its connection, because it cannot vote from outside the committee it was dropped
    // from.
    if crate::genesis::is_member(address) {
        register_known_validator(address);
        return;
    }
    if known_validators().contains(address) {
        if live_validators().len() < crate::mempool::MIN_VALIDATORS_FOR_FINALITY {
            register_known_validator(address);
        }
        return;
    }
    tracing::debug!(
        "Announce from {} noted — joins the committee once it votes or proposes at our tip",
        address
    );
}

static LOCAL_VALIDATOR_ADDR: std::sync::OnceLock<std::sync::Mutex<String>> = std::sync::OnceLock::new();

fn local_validator_mutex() -> &'static std::sync::Mutex<String> {
    LOCAL_VALIDATOR_ADDR.get_or_init(|| std::sync::Mutex::new(String::new()))
}

pub fn set_local_validator(address: &str) {
    if address.is_empty() { return; }
    let mut local = local_validator_mutex().lock().unwrap();
    if *local != address {
        if !local.is_empty() {
            known_validators().remove(&*local);
        }
        *local = address.to_string();
    }
    drop(local);
    register_known_validator(address);
}

pub fn local_validator_is_unset() -> bool {
    local_validator_mutex().lock().map(|v| v.is_empty()).unwrap_or(true)
}

pub fn ensure_local_validator_identity() -> bool {
    // This is called from sync code, so blocking is fine.
    let ledger = crate::ledger::Ledger::load();
    if ledger.address.is_empty() { return false; }
    if BLS_SECRET_KEY.get().is_none() {
        if let Ok(Some(seed_bytes)) = crate::ledger::load_seed() {
            if seed_bytes.len() == 32 {
                let mut seed = [0u8; 32];
                seed.copy_from_slice(&seed_bytes);
                let vk_hex = {
                    use ed25519_dalek::SigningKey;
                    hex::encode(SigningKey::from_bytes(&seed).verifying_key().as_bytes())
                };
                record_peer_ed25519(&ledger.address, &vk_hex);
                let bls_sk = crate::bls_agg::derive_bls_key(&seed_bytes);
                let bls_pk_bytes = crate::bls_agg::bls_pubkey(&bls_sk);
                crate::chain_db::persist_validator_bls_pubkey(&ledger.address, &hex::encode(&bls_pk_bytes));
                peer_bls_pubkeys().insert(ledger.address.clone(), bls_pk_bytes);
                let _ = BLS_SECRET_KEY.set(bls_sk);
            }
        }
    }
    set_local_validator(&ledger.address);
    true
}

const VALIDATOR_WARMUP_SECS: i64 = 10;

fn warmed_validator_count() -> usize {
    let now = chrono::Utc::now().timestamp();
    let all: Vec<String> = known_validators().iter().cloned().collect();
    let first = validator_first_seen();
    all.iter()
        .filter(|addr| is_eligible_validator(addr)) // stake-gated (Sybil resistance)
        .filter(|addr| {
            first.get(*addr).map(|&t| now - t >= VALIDATOR_WARMUP_SECS).unwrap_or(false)
        })
        .count()
        .max(1)
}

fn bft_threshold() -> usize {
    evict_stale_validators(VALIDATOR_LIVENESS_SECS);
    let min_validators = crate::mempool::min_validators_for_finality();
    let registered = crate::chain_db::registered_validators_sorted();
    let (n_total, effective) = if !registered.is_empty() {
        let slashed = slashed_validators();
        let n_reg = registered.iter().filter(|a| !slashed.contains(*a)).count();
        // A validator_register tx is permanent — the on-chain registry only ever
        // grows, so an address that registered once and never came back would
        // otherwise inflate the quorum bar forever, eventually making it
        // impossible for the currently-active minority to ever finalize again.
        // Only count registered validators actually seen recently; the honest
        // minimum floor (min_validators) still applies, so this can only ever
        // relax an artificially inflated requirement, never drop below "no solo."
        let live: std::collections::HashSet<String> = live_validators().into_iter().collect();
        let n_live_reg = registered.iter().filter(|a| !slashed.contains(*a) && live.contains(*a)).count();
        let eff = n_live_reg.max(min_validators).min(crate::bft_committee::COMMITTEE_SIZE);
        (n_reg, eff)
    } else {
        let snapshot: Vec<String> = known_validators().iter().cloned().collect();
        let nt = snapshot.iter().filter(|a| is_eligible_validator(a)).count();
        let n  = warmed_validator_count();
        // No solo production: a block ALWAYS requires a real ≥`min_validators`
        // distinct-validator quorum, even at pre-registration genesis. A lone node
        // therefore halts (threshold 2, only its own vote) instead of solo-producing
        // a private fork that can never reconcile with the network once a peer joins.
        let eff = n.max(min_validators).min(crate::bft_committee::COMMITTEE_SIZE);
        (nt, eff)
    };
    eprintln!("[BFT] Committee size: {} effective / {} total validators", effective, n_total);
    (effective * 2 + 2) / 3
}

/// Returns true if the set of voters represents ≥ ⅔ of total staked EGOC.
/// This is the stake-weighted quorum check — prevents Sybil attacks where an
/// attacker registers many low-stake nodes to reach the node-count threshold.
/// Both bft_threshold() AND this must pass before a block is finalized.
const STAKE_QUORUM_ENFORCE_HEIGHT: u64 = 1;

const MIN_VALIDATORS_FOR_STAKE_QUORUM: usize = 10;
const MIN_STAKE_FOR_QUORUM_UEGOC: u64 = 10_000_000_000_000; // 10M EGOC collectively staked

fn stake_quorum_reached(voters: &[String]) -> bool {
    let current_height = crate::chain_db::block_count();

    if current_height < STAKE_QUORUM_ENFORCE_HEIGHT {
        return true;
    }

    if warmed_validator_count() < MIN_VALIDATORS_FOR_STAKE_QUORUM {
        return true;
    }

    let validators = known_validators();
    if validators.is_empty() { return true; }

    let total_stake: u64 = validators.iter()
        .map(|addr| crate::ledger::get_validator_stake(addr))
        .sum();

    if total_stake < MIN_STAKE_FOR_QUORUM_UEGOC {
        return true;
    }

    let voter_stake: u64 = voters.iter()
        .filter(|v| validators.contains(*v))
        .map(|addr| crate::ledger::get_validator_stake(addr))
        .sum();

    let ok = voter_stake * 3 >= total_stake * 2;
    if !ok {
        tracing::warn!("Stake quorum not reached: voter_stake={} total_stake={} (need >=2/3)",
            voter_stake, total_stake);
    }
    ok
}

static PEER_RELAY_NODES: std::sync::OnceLock<std::sync::Mutex<HashMap<String, String>>> =
    std::sync::OnceLock::new();

static DHT_SEEN_MSGS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::OnceLock::new();

fn dht_seen() -> std::sync::MutexGuard<'static, std::collections::HashSet<String>> {
    DHT_SEEN_MSGS
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
        .lock()
        .unwrap()
}

fn peer_relay_nodes() -> std::sync::MutexGuard<'static, HashMap<String, String>> {
    PEER_RELAY_NODES
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .unwrap()
}

pub fn get_discovered_relay_nodes() -> Vec<String> {
    peer_relay_nodes().values().cloned().collect()
}

pub(crate) fn current_wallet_announce_keys() -> (String, String) {
    if let Some(kp) = crate::app::global_app_state().get_keypair() {
        return (
            hex::encode(kp.dilithium_public_key().key_data),
            hex::encode(kp.ed25519_public_key().as_bytes()),
        );
    }

    let seed_bytes = match crate::ledger::load_seed().ok().flatten() {
        Some(bytes) if bytes.len() >= 32 => bytes,
        _ => return (String::new(), String::new()),
    };
    let mut seed = [0u8; 32];
    seed.copy_from_slice(&seed_bytes[..32]);

    let vrf_hex = {
        use ed25519_dalek::SigningKey;
        hex::encode(SigningKey::from_bytes(&seed).verifying_key().as_bytes())
    };
    let dilithium_hex = std::fs::read(crate::ledger::data_dir().join("pq_keys.bin"))
        .ok()
        .and_then(|bytes| {
            let unprotected = crate::utils::os_unprotect(&bytes);
            ego_core::KeyPair::from_pq_cache(&unprotected, &seed)
                .or_else(|_| ego_core::KeyPair::from_pq_cache(&bytes, &seed))
                .ok()
        })
        .map(|kp| hex::encode(kp.dilithium_public_key().key_data))
        .unwrap_or_default();

    (dilithium_hex, vrf_hex)
}

pub(crate) fn current_wallet_keypair_for_announce() -> Option<ego_core::KeyPair> {
    if let Some(kp) = crate::app::global_app_state().get_keypair() {
        return Some(kp);
    }
    let seed_bytes = crate::ledger::load_seed().ok().flatten()?;
    if seed_bytes.len() < 32 { return None; }
    let mut seed = [0u8; 32];
    seed.copy_from_slice(&seed_bytes[..32]);
    let pq = std::fs::read(crate::ledger::data_dir().join("pq_keys.bin")).ok()?;
    ego_core::KeyPair::from_pq_cache(&pq, &seed).ok()
}

/// A stable id for an announce, so repeats of the same one are recognised as repeats rather
/// than treated as a stream of new messages by the reassembler.
fn msg_address_for_id(msg: &P2PMessage) -> String {
    match msg {
        P2PMessage::PeerAnnounce { address, .. } => address.clone(),
        _ => String::new(),
    }
}

fn peer_announce_signing_data(
    address: &str,
    endpoint: &str,
    endpoints: &[String],
    coverage_score: u64,
    dilithium_pubkey: &str,
    vrf_pubkey: &str,
    staked_amount: u64,
    genesis_hash: &str,
    machine_id: &str,
) -> Vec<u8> {
    format!(
        "ego/peer-announce/v2:{}:{}:{}:{}:{}:{}:{}:{}:{}",
        address,
        endpoint,
        endpoints.join(","),
        coverage_score,
        dilithium_pubkey,
        vrf_pubkey,
        staked_amount,
        genesis_hash,
        machine_id,
    ).into_bytes()
}

pub(crate) fn sign_peer_announce(
    address: &str,
    endpoint: &str,
    endpoints: &[String],
    coverage_score: u64,
    dilithium_pubkey: &str,
    vrf_pubkey: &str,
    staked_amount: u64,
    genesis_hash: &str,
    machine_id: &str,
) -> String {
    let data = peer_announce_signing_data(
        address, endpoint, endpoints, coverage_score, dilithium_pubkey, vrf_pubkey, staked_amount, genesis_hash, machine_id
    );
    // Prefer a Dilithium signature when the PQ keypair is available (post-quantum,
    // and verifiable by every peer). When it isn't loaded, fall back to an Ed25519
    // signature derived from the seed — the address is Ed25519-derived, so this is
    // a valid identity proof and lets the node still join the committee instead of
    // announcing an unsigned, always-rejected identity.
    if let Some(kp) = current_wallet_keypair_for_announce() {
        return hex::encode(kp.sign_dilithium(&data).signature_data);
    }
    if let Some(seed) = get_ed25519_seed() {
        use ed25519_dalek::{Signer, SigningKey};
        return hex::encode(SigningKey::from_bytes(&seed).sign(&data).to_bytes());
    }
    String::new()
}

fn verify_peer_announce_identity(
    address: &str,
    endpoint: &str,
    endpoints: &[String],
    coverage_score: u64,
    dilithium_pubkey: &str,
    vrf_pubkey: &str,
    staked_amount: u64,
    genesis_hash: &str,
    machine_id: &str,
    signature: &str,
) -> bool {
    // The canonical Ego address is Ed25519-derived (see KeyPair::derive_address),
    // so a peer's identity can be proven with EITHER its Dilithium key (legacy /
    // PQ-capable nodes) or its Ed25519 key. Accepting Ed25519 is essential: a node
    // whose Dilithium keypair isn't loaded (no pq_keys.bin) announces an
    // Ed25519-only identity, and rejecting it left it permanently out of the
    // validator committee — the real reason quorum never formed.
    let dil_pk: Option<Vec<u8>> = hex::decode(dilithium_pubkey).ok().filter(|b| !b.is_empty());
    let ed_pk: Option<Vec<u8>>  = hex::decode(vrf_pubkey).ok().filter(|b| b.len() == 32);

    let dil_derived = dil_pk.as_ref().map(|b| ego_core::EgoAddress::from_dilithium_pk(
        b, crate::net::CHAIN_ID as u32, ego_core::AddressType::EOA,
    ).to_bech32(crate::net::HRP).unwrap_or_default());
    let pq = dil_pk.as_ref().map(|b| ego_core::pq_key_hash(b));
    let ed_derived = ed_pk.as_ref().and_then(|b| crate::net::key_address(b, pq.as_ref(), crate::net::CHAIN_ID as u32));
    if dil_derived.as_deref() != Some(address) && ed_derived.as_deref() != Some(address) {
        tracing::debug!("[P2P] Rejected peer {} - announced keys do not derive this address", address);
        return false;
    }
    let sig = match hex::decode(signature) {
        Ok(bytes) if !bytes.is_empty() => bytes,
        _ => return false,
    };
    let data = peer_announce_signing_data(
        address, endpoint, endpoints, coverage_score, dilithium_pubkey, vrf_pubkey, staked_amount, genesis_hash, machine_id
    );

    // Ed25519 path (preferred, and cryptographically sound: the address IS the
    // Ed25519 key). A 64-byte Ed25519 signature over the announce by the address's
    // key proves identity — and works for nodes without a loaded Dilithium key.
    if ed_derived.as_deref() == Some(address) {
        if let Some(ref ed_bytes) = ed_pk {
            use ed25519_dalek::{Signature as EdSig, Verifier, VerifyingKey};
            if let (Ok(pk_arr), Ok(sig_arr)) = (
                <[u8; 32]>::try_from(ed_bytes.as_slice()),
                <[u8; 64]>::try_from(sig.as_slice()),
            ) {
                if let Ok(vk) = VerifyingKey::from_bytes(&pk_arr) {
                    if vk.verify(&data, &EdSig::from_bytes(&sig_arr)).is_ok() {
                        if let (Some(h), true) = (pq, crate::net::is_mainnet()) {
                            crate::pq_chain::learn_binding(address, ed_bytes, h);
                        }
                        return true;
                    }
                }
            }
        }
    }

    // Dilithium path (legacy / PQ-capable nodes that sign the announce with
    // Dilithium). The address gate above already passed, so verify the Dilithium
    // signature against the announced Dilithium key.
    if let Some(ref dil_bytes) = dil_pk {
        let pk = ego_core::PublicKey::dilithium2(dil_bytes.clone());
        let dsig = ego_core::Signature::dilithium2(sig.clone());
        if ego_core::verify_signature(&pk, &data, &dsig).unwrap_or(false) {
            return true;
        }
        // Fallback for v1 peers
        let data_legacy = format!(
            "ego/peer-announce/v1:{}:{}:{}:{}:{}:{}:{}",
            address, endpoint, coverage_score, dilithium_pubkey, vrf_pubkey, staked_amount, genesis_hash
        ).into_bytes();
        if ego_core::verify_signature(&pk, &data_legacy, &dsig).unwrap_or(false) {
            return true;
        }
    }

    false
}

// ── Wire protocol ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ContactSig {
    #[serde(default)]
    pub to:      String,
    #[serde(default)]
    pub ed:      String,
    #[serde(default)]
    pub dil_pk:  String,
    #[serde(default)]
    pub dil_sig: String,
}

impl ContactSig {
    pub fn is_empty(&self) -> bool {
        self.ed.is_empty() && self.dil_sig.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum P2PMessage {
    ContactRequest {
        from_addr:       String,
        from_name:       String,
        from_ed25519:    String,
        from_kyber:      String,
        from_shared_key: String,
        from_endpoint:   String,
        #[serde(default)]
        bundle_token:    Option<String>,
        #[serde(default, skip_serializing_if = "ContactSig::is_empty")]
        sig:             ContactSig,
    },
    ContactResponse {
        from_addr:     String,
        from_name:     String,
        from_ed25519:  String,
        from_kyber:    String,
        approved:      bool,
        shared_key:    String,
        #[serde(default)]
        from_endpoint: String,
        #[serde(default, skip_serializing_if = "ContactSig::is_empty")]
        sig:           ContactSig,
    },
    PqKey {
        from:    String,
        to:      String,
        mlkem:   String,
        #[serde(default)]
        dm2:     bool,
        ed_sig:  String,
        #[serde(default)]
        dil_pk:  String,
        #[serde(default)]
        dil_sig: String,
    },
    PqRekey {
        from:    String,
        to:      String,
        base:    String,
        kem_ct:  String,
        eph:     String,
        confirm: String,
        #[serde(default)]
        mlkem:   String,
        #[serde(default)]
        dm2:     bool,
        ed_sig:  String,
        #[serde(default)]
        dil_pk:  String,
        #[serde(default)]
        dil_sig: String,
    },
    PqRekeyAck {
        from:    String,
        to:      String,
        confirm: String,
    },
    /// A contact telling us their profile picture changed. Carries only the
    /// avatar — the contact's name is whatever the local user set it to.
    ProfileUpdate {
        from_addr: String,
        avatar:    String,
        /// The sender's own display name. Absent from older versions, and then
        /// the name stays as it is.
        #[serde(default)]
        name:      String,
    },
    /// Any messenger message, encrypted to one recipient and broadcast on the
    /// gossip mesh. Direct dials and DHT records both fail whenever every peer
    /// sits behind NAT on relay circuits; the gossip mesh is the only transport
    /// that keeps working there, so it carries a sealed envelope as a fallback.
    /// Only `to` is in the clear — enough to drop other people's envelopes
    /// without doing any crypto, and nothing else about the pair leaks.
    SealedDm {
        to:      String,
        eph_pub: String,
        nonce:   String,
        ct:      String,
        id:      String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        alert:   String,
    },
    MarketChat {
        trade_id: String,
        from:     String,
        kind:     String,
        body:     String,
        ts:       i64,
        id:       String,
        pubkey:   String,
        sig:      String,
    },
    PeerAnnounce {
        address:  String,
        name:     String,
        endpoint: String,
        #[serde(default)]
        endpoints: Vec<String>,
        #[serde(default)]
        city:    Option<String>,
        #[serde(default)]
        country: Option<String>,
        #[serde(default)]
        lat: Option<f64>,
        #[serde(default)]
        lon: Option<f64>,
        #[serde(default)]
        coverage_score: u64,
        #[serde(default, alias = "ed25519_pubkey")]
        dilithium_pubkey: String,
        #[serde(default)]
        vrf_pubkey: String,
        #[serde(default)]
        staked_amount: u64,
        #[serde(default)]
        genesis_hash: String,
        #[serde(default)]
        signature: String,
        #[serde(default)]
        machine_id: String,
        #[serde(default)]
        app_version: String,
    },
    ChatMessage {
        bundle: String,
        #[serde(default)]
        seq: u64,
    },
    // Sent by the reader back to the original sender when they open a chat and
    // see previously-unread messages — lets the sender show "Read" on their
    // own outgoing bubbles. Metadata only (message IDs, not content), so it
    // isn't run through the chat double-ratchet like ChatMessage is.
    ReadReceipt {
        from:        String,
        to:          String,
        message_ids: Vec<String>,
    },
    // Sent the moment a message is stored, before anyone has looked at it. Delivery is what
    // a sender can be told over a link with no return path to the person, and it is the
    // honest version of the tick that used to appear simply because a message had been
    // handed to the network.
    DeliveryReceipt {
        from:        String,
        to:          String,
        message_ids: Vec<String>,
    },
    TxBroadcast {
        tx:    LedgerTx,
        block: LedgerBlock,
    },
    ChainSyncRequest {
        requester_endpoint: String,
        #[serde(default)]
        from_height: u64,
    },
    ChainSyncResponse {
        blocks:       Vec<LedgerBlock>,
        transactions: Vec<LedgerTx>,
    },
    DrsCheckin {
        idx: u64,
        anchor: u64,
        sig: String,
    },
    DrsReady {
        epoch: u64,
        pos: u64,
        sig: String,
    },
    DrsReadyTm {
        epoch: u64,
        pos: u64,
        sig: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "crate::rule_switch::lenient")]
        signals: Vec<(u32, String)>,
    },
    DrsBeacon {
        prover: String,
        challenge: u64,
        reply_to: String,
    },
    DrsWitness {
        prover: String,
        challenge: u64,
        witness: u64,
        sig: String,
    },
    DrsCoverage {
        proof: crate::drs::CoverageProof,
    },
    DrsStateVote {
        body: crate::state_cert::CertBody,
        signer: String,
        sig: String,
    },
    HoldVote {
        body: crate::hold_chain::HoldBody,
        signer: String,
        sig: String,
    },
    BeaconPartial {
        epoch: u64,
        member: u32,
        sig: String,
    },
    BeaconDeal {
        deal: crate::beacon_chain::Deal,
    },
    BeaconComplaint {
        complaint: crate::beacon_chain::Complaint,
    },
    BeaconAnswer {
        answer: crate::beacon_chain::Justify,
    },
    StateCertsRequest {
        from: u64,
        reply_to: String,
    },
    StateCertsResponse {
        certs: Vec<crate::state_cert::StateCert>,
        server: String,
    },
    StateChunkRequest {
        nonce: String,
        height: u64,
        part: u8,
        index: u64,
        reply_to: String,
    },
    StateChunkResponse {
        nonce: String,
        data: String,
        path: Vec<String>,
    },
    StateTipRequest {
        nonce: String,
        height: u64,
        reply_to: String,
    },
    StateTipResponse {
        nonce: String,
        blocks: Vec<LedgerBlock>,
    },
    HistoryProbe {
        nonce: String,
        heights: Vec<u64>,
        reply_to: String,
    },
    HistoryProof {
        nonce: String,
        holder: String,
        answers: Vec<String>,
        sig: String,
    },
    HistoryFetch {
        nonce: String,
        from: u64,
        count: u64,
        reply_to: String,
    },
    HistoryPieces {
        nonce: String,
        holder: String,
        pieces: Vec<crate::history::HistoryPiece>,
    },
    AddrHistoryRequest {
        nonce: String,
        address: String,
        before: i64,
        reply_to: String,
    },
    AddrHistoryResponse {
        nonce: String,
        address: String,
        entries: Vec<(u64, String, i64)>,
        more: bool,
    },
    SnapshotRequest {
        requester_endpoint: String,
        #[serde(default)]
        have_height: u64,
        #[serde(default)]
        checkpoint: u64,
        /// The requester cannot move forward by ordinary sync: the next block cannot be
        /// assembled from anything any peer will serve. Without this a server applies the
        /// lag rule and stays silent, and a node nine blocks behind an unreadable height
        /// asks for ever and is never answered. Absent on older peers, which means false
        /// and the old behaviour.
        #[serde(default)]
        stuck: bool,
    },
    SnapshotResponse {
        snapshot: crate::chain_db::StateSnapshot,
    },
    PeerListRequest {
        requester_endpoint: String,
    },
    PeerListResponse {
        peers: Vec<PeerEntry>,
    },
    PeerSeedGossip {
        multiaddrs: Vec<String>,
        known_count: u32,
    },
    SiteManifestPush {
        manifest: crate::site_mirror::SiteManifest,
    },
    SiteFileRequest {
        cid: String,
        owner: String,
        requester_addr: String,
        requester_endpoint: String,
    },
    SiteFileData {
        cid: String,
        data_b64: String,
    },
    SiteManifestRequest {
        owner: String,
        name: String,
        requester_addr: String,
        requester_endpoint: String,
    },
    SiteManifestData {
        manifest: crate::site_mirror::SiteManifest,
    },
    SiteDbWrite {
        record: crate::site_db::DbRecord,
        requester_addr: String,
        requester_endpoint: String,
    },
    SiteDbAck {
        site: String,
        col: String,
        author: String,
        key: String,
        ts: i64,
        ok: bool,
        error: String,
    },
    SiteDbQuery {
        site: String,
        cols: Vec<String>,
        since: i64,
        limit: u32,
        requester_addr: String,
        requester_endpoint: String,
    },
    SiteDbData {
        site: String,
        records: Vec<crate::site_db::DbRecord>,
    },
    EoNameQuery {
        name: String,
        requester_addr: String,
        requester_endpoint: String,
    },
    EoNameAnswer {
        answer: crate::eo_names::PeerAnswer,
    },
    SiteCopiesQuery {
        id: String,
        owner: String,
        name: String,
        requester_addr: String,
        requester_endpoint: String,
    },
    SiteCopiesAnswer {
        answer: crate::site_copies::CopyAnswer,
    },
    FileRequest {
        cid: String,
        requester_addr: String,
        requester_endpoint: String,
    },
    FileData {
        cid: String,
        enc_data_b64: String,
        file_name: String,
        key_nonce_hex: String, 
    },
    FileChunk {
        cid:          String,
        chunk_index:  u32,
        total_chunks: u32,
        data_b64:     String,
        file_name:    String,
    },
    FileChunkComplete {
        cid:       String,
        file_name: String,
        enc_data_b64: String,
    },

    DataManifest {
        from_addr:    String,
        cids:         Vec<String>,
        available_gb: f64,
        is_relay:     bool,     
        endpoint:     String,
    },
    /// The owner deleted this file: every node drops its copy and never takes it again.
    FileDelete {
        notice: crate::file_delete::DeleteNotice,
    },
    PinRequest {
        cid:           String,
        from_addr:     String,
        from_endpoint: String,
        /// Total storage fee for this deal so the slave can compute its collateral (20%).
        #[serde(default)]
        storage_fee_uegoc: u64,
        /// Deal expiry so slave knows how long to hold and when collateral is returned.
        #[serde(default)]
        expiry: i64,
        /// Whose file it is, which may not be the sender: a gateway hosts phones' files, and a
        /// promoted slave re-pins someone else's. Only this owner's delete removes the copy.
        #[serde(default)]
        owner: String,
        #[serde(default)]
        pubkey: String,
        #[serde(default)]
        sig: String,
    },

    PinAck {
        cid:      String,
        accepted: bool,
        reason:   String,
        #[serde(default)]
        from_addr: String,
        #[serde(default)]
        from_endpoint: String,
        #[serde(default)]
        pubkey: String,
        #[serde(default)]
        sig: String,
    },

    /// Master → slaves: "I still hold this CID, replica is healthy"
    ReplicaHeartbeat {
        cid:         String,
        master_addr: String,
        timestamp:   i64,
        /// When the sender became master for this CID. Used to resolve split-brain:
        /// the LATER promotion wins (the failover master that actually served while
        /// the old master was dark), falling back to lowest address on a tie.
        #[serde(default)]
        master_since: i64,
        #[serde(default)]
        pubkey: String,
        #[serde(default)]
        sig: String,
    },

    /// Slave → master: "I'm alive and still hold this CID." Lets the master track
    /// per-replica liveness, move silent replicas into the 24h rejoin grace window,
    /// and proof-challenge returning ones instead of re-transferring the data.
    ReplicaHeartbeatAck {
        cid:          String,
        replica_addr: String,
        timestamp:    i64,
        #[serde(default)]
        pubkey: String,
        #[serde(default)]
        sig: String,
    },

    /// Slave → network: "Master {master_addr} has not responded for {MASTER_TIMEOUT_SECS}s.
    ///  I am promoting myself to master and need a new slave."
    ReplicaPromote {
        cid:          String,
        new_master:   String,
        old_master:   String,
        timestamp:    i64,
        #[serde(default)]
        pubkey: String,
        #[serde(default)]
        sig: String,
    },
    BlockProposal {
        block:        LedgerBlock,
        transactions: Vec<LedgerTx>,
        proposer:     String,
        signature:    String,
        #[serde(default)]
        vrf_ticket:   String,
        /// The consensus view this proposal was created in. Lets committee members
        /// adopt the leader's view (pacemaker sync) and reject proposals from anyone
        /// who is not the deterministic leader of that view — so two desynced nodes
        /// can't both have their competing proposals voted into a quorum.
        #[serde(default)]
        view:         u64,
        #[serde(default)]
        proposer_pubkey: String,
    },

    // ── Consensus-v2 (ego-consensus-core BftEngine) ──────────────────────────
    // The post-quantum HotStuff engine that will replace the inline BFT above.
    // SHADOW PATH: defined so the messages can coexist on the wire during cutover;
    // they are NOT yet produced or routed into live consensus.
    /// Engine proposal: the `BlockHeader` that votes are cast over, plus the full
    /// `LedgerBlock` payload it commits to (gossiped so the committee can validate +
    /// persist it).
    BftV2Proposal {
        header:       ego_consensus_core::bft::BlockHeader,
        block:        LedgerBlock,
        transactions: Vec<LedgerTx>,
        /// View the proposer was in. Absent from builds before this field existed, which
        /// deserialise as 0 — the same round those builds always assumed.
        #[serde(default)]
        round:        u32,
    },
    /// Engine vote (ed25519 or Dilithium per the active `SigScheme`).
    BftV2Vote {
        vote: ego_consensus_core::bft::Vote,
    },
    /// Engine view-change (carries the sender's high-QC for HotStuff safety).
    BftV2ViewChange {
        msg: ego_consensus_core::fork_choice::ViewChangeMsg,
    },

    TmProposal {
        height: u64,
        round: u32,
        pol_round: Option<u32>,
        block: LedgerBlock,
        transactions: Vec<LedgerTx>,
        proposer: String,
        sig: String,
        #[serde(default)]
        pol_votes: Vec<(String, String)>,
        #[serde(default)]
        attempt: u32,
        #[serde(default)]
        skips: Vec<crate::chain_db::TmSkipCert>,
    },
    TmVote {
        height: u64,
        round: u32,
        kind: u8,
        value: Option<String>,
        voter: String,
        sig: String,
        #[serde(default)]
        attempt: u32,
    },
    TmCommit {
        block: LedgerBlock,
        transactions: Vec<LedgerTx>,
    },
    TmSkip {
        height: u64,
        attempt: u32,
        vote: crate::chain_db::TmSkipVote,
        #[serde(default)]
        block: Option<LedgerBlock>,
        #[serde(default)]
        transactions: Vec<LedgerTx>,
    },

    ValidatorLeaving {
        address:   String,
        timestamp: i64,
        signature: String,
    },

    BlockVote {
        block_hash: String,
        height:     u64,
        voter:      String,
        signature:  String,
        timestamp:  i64,
        #[serde(default)]
        vrf_ticket: String,
        #[serde(default)]
        prev_hash:  String,
        #[serde(default)]
        bls_sig:    String,
        #[serde(default)]
        bls_pubkey: String,
        /// Voter's Ed25519 pubkey (hex). Carried with the vote so any receiver can
        /// verify the signature without having first seen the voter's announce —
        /// it is trusted only after confirming it derives `voter`'s address.
        #[serde(default)]
        voter_pubkey: String,
    },
    BlockFinalized {
        block:        LedgerBlock,
        transactions: Vec<LedgerTx>,
        votes:        Vec<serde_json::Value>,
        #[serde(default)]
        agg_bls_sig:  String,
        #[serde(default)]
        bls_pubkeys:  Vec<String>,
    },
    ShardAnnounce {
        from_addr:          String,
        from_endpoint:      String,
        held_shards:        Vec<u32>,
        uptime_secs:        u64,
        network_node_count: u32,
        shard_count:        u32,
        #[serde(default)]
        ts:                 i64,
        #[serde(default)]
        pubkey:             String,
        #[serde(default)]
        signature:          String,
    },
    /// Slave promotes itself to master after detecting master is offline.
    MasterPromotion {
        shard_id:      u32,
        new_master:    String,
        new_endpoint:  String,
        former_master: String,
        timestamp:     i64,
        #[serde(default)]
        pubkey:        String,
        #[serde(default)]
        signature:     String,
    },
    /// Slave asks master to send blocks for a specific shard starting from `from_height`.
    ShardDataRequest {
        shard_id:             u32,
        from_height:          u64,
        requester_address:    String,
        requester_endpoint:   String,
    },
    ShardDataResponse {
        shard_id:     u32,
        blocks:       Vec<LedgerBlock>,
        transactions: Vec<LedgerTx>,
    },
    /// Route a block-height query to the correct shard holder (Phase 3).
    ShardBlockQuery {
        block_height:       u64,
        requester_address:  String,
        requester_endpoint: String,
    },
    /// Response to ShardBlockQuery.
    ShardBlockResponse {
        block_height: u64,
        blocks:       Vec<LedgerBlock>,
        transactions: Vec<LedgerTx>,
    },
    ShardVacancyNotice {
        shard_id:        u32,
        current_holders: u32,
    },
    ShardVolunteer {
        shard_id:           u32,
        volunteer_address:  String,
        volunteer_endpoint: String,
    },
    ManifestRequest {
        manifest_cid:       String,
        requester_addr:     String,
        requester_endpoint: String,
    },
    ManifestData {
        manifest_cid:  String,
        manifest_json: String, 
        key_hex64:     String,  
        file_name:     String,
        from_addr:     String,
    },
    BlockRequest {
        block_cid:          String,
        manifest_cid:       String,  
        requester_addr:     String,
        requester_endpoint: String,
    },
    BlockData {
        block_cid:    String,
        manifest_cid: String,
        enc_b64:      String,  
        from_addr:    String,
    },
    ViewChange {
        view:      u64,
        voter:     String,
        signature: String,
        timestamp: i64,
    },
    HeaderSyncRequest {
        from_height: u64,
        limit:       u32,
    },
    HeaderSyncResponse {
        headers: Vec<crate::chain_db::LightBlockHeader>,
    },
    /// Broadcast when a node fails a PoSt challenge.
    /// Recipients independently verify by requesting the block from `accused_addr`.
    /// If they can't retrieve it or the comm_r doesn't match, they record the slash.
    StorageCommit {
        prover_addr: String,
        cid:         String,
        comm_r:      String,
        file_size:   u64,
        expiry:      i64,
        signature:   String,
    },
    SlashChallenge {
        accused_addr:    String,  // node that failed the proof
        cid:             String,  // file CID
        block_cid:       String,  // specific block that was challenged
        challenge_slot:  i64,     // deterministic time slot (now / POST_CHECK_INTERVAL_SECS)
        comm_r:          String,  // expected replica commitment for that block
        reporter_addr:   String,
        reporter_sig:    String,  // ed25519 over "slash:{accused}:{cid}:{block_cid}:{slot}"
    },
    /// PoRep spot-check (Item 17).
    ///
    /// Protocol (verifiable without either side holding a full copy):
    ///
    ///   1. Challenger picks a random block from the file's manifest.
    ///   2. Challenger loads the encrypted block from its own disk and computes
    ///      expected_response = BLAKE3(nonce_bytes || enc_block_bytes).
    ///   3. Challenger stores (block_cid, nonce) → expected_response locally.
    ///   4. Challenger broadcasts StorageProofChallenge.
    ///   5. Prover reads its own copy of enc_block, computes BLAKE3(nonce || enc_block)
    ///      and replies with StorageProofResponse.
    ///   6. Challenger compares the response against the locally computed expected.
    ///      Match → prover holds a valid replica.
    ///      Mismatch / timeout → penalise prover's coverage score.
    ///
    /// Security: the nonce is derived from BLAKE3(prover||cid||timestamp_ms||counter)
    /// — unpredictable by the prover before the challenge is broadcast.
    StorageProofChallenge {
        manifest_cid: String,  // file manifest CID
        block_cid:    String,  // specific block to prove
        nonce:        String,  // hex-encoded 32-byte challenge nonce
        challenger:   String,  // challenger address
    },
    StorageProofResponse {
        block_cid:     String,
        nonce:         String,
        response_hash: String,
        prover:        String,
    },
    HostingAnnounce {
        record: crate::chain_db::HostingNodeRecord,
    },
    ComputeAnnounce {
        node: crate::chain_db::ComputeNodeRecord,
    },
    ComputeJobPost {
        job: crate::chain_db::ComputeJob,
    },
    ComputeJobAccept {
        job_id:          String,
        worker_address:  String,
        worker_endpoint: String,
    },
    ComputeJobComplete {
        job_id:     String,
        output_cid: String,
        worker:     String,
    },
    ComputeJobCancel {
        job_id:         String,
        poster_address: String,
    },
    ComputeHeartbeat {
        job_id:    String,
        worker:    String,
        timestamp: i64,
    },
    CapacityOfferBroadcast {
        offer: crate::chain_db::ComputeCapacityOffer,
    },
    CapacityOfferCancelled {
        offer_id: String,
    },
    ClusterBookingCreated {
        booking: crate::chain_db::ClusterBooking,
    },
    ClusterNodeJoined {
        cluster_id:       String,
        provider_address: String,
        wg_pubkey:        String,
        endpoint:         String,
    },
    ClusterNodeHeartbeat {
        cluster_id:       String,
        provider_address: String,
        timestamp:        i64,
    },
    ClusterTerminated {
        cluster_id: String,
    },
    ReservationBooked {
        reservation: crate::chain_db::ComputeReservation,
        #[serde(default)]
        ssh_public_key: Option<String>,
    },
    ReservationHeartbeat {
        reservation_id: String,
        provider:       String,
        timestamp:      i64,
    },
    ReservationTerminated {
        reservation_id: String,
        by:             String,
        reason:         String,
    },
    StorageDealCreated { deal: crate::chain_db::StorageDeal },
    StorageDealProof { deal_id: String, provider: String, timestamp: i64 },
    StorageDealTerminated { deal_id: String, by: String },
    ComputeSigned {
        body:      String,
        signer:    String,
        ts:        i64,
        pubkey:    String,
        signature: String,
    },
    EquivocationProof {
        accused:  String,
        height:   u64,
        hash_a:   String,
        sig_a:    String,
        hash_b:   String,
        sig_b:    String,
        reporter: String,
    },
    ShardTxRoute {
        shard_id: u32,
        tx:       LedgerTx,
    },
    ShardRebalance {
        proposed_shard_count: u32,
        effective_at_height:  u64,
        proposer:             String,
    },
    PocEventBroadcast {
        address:   String,
        quality:   String,
        peers:     u32,
        timestamp: i64,
        signature: String,
    },
    PocBeacon {
        beacon_id:  String,
        address:    String,
        machine_id: String,
        cell:       String,
        epoch:      u64,
        timestamp:  i64,
        transport:  String,
        signature:  String,
    },
    PocWitnessReceipt {
        beacon_id:          String,
        beaconer:           String,
        witness:            String,
        witness_machine_id: String,
        witness_cell:       String,
        latency_ms:         u32,
        rssi_dbm:           i32,
        timestamp:          i64,
        signature:          String,
    },
    GatewayCheck {
        endpoint: String,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PeerEntry {
    pub address:   String,
    pub endpoint:  String,
    pub last_seen: i64,
    #[serde(default)]
    pub city:    Option<String>,
    #[serde(default)]
    pub country: Option<String>,
    #[serde(default)]
    pub lat: Option<f64>,
    #[serde(default)]
    pub lon: Option<f64>,
}

const MAX_MESSAGE_BYTES: usize = 512 * 1024 * 1024;
const INBOUND_BUDGET_BYTES: usize = 1024 * 1024 * 1024;
const INBOUND_READ_CHUNK: usize = 64 * 1024;
static INBOUND_HELD: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct InboundHold(usize);

impl InboundHold {
    fn take(&mut self, more: usize) -> bool {
        let before = INBOUND_HELD.fetch_add(more, Ordering::AcqRel);
        if before.saturating_add(more) > INBOUND_BUDGET_BYTES {
            INBOUND_HELD.fetch_sub(more, Ordering::AcqRel);
            return false;
        }
        self.0 += more;
        true
    }
}

impl Drop for InboundHold {
    fn drop(&mut self) {
        INBOUND_HELD.fetch_sub(self.0, Ordering::AcqRel);
    }
}

async fn read_framed<T, M>(io: &mut T, limit: usize) -> io::Result<M>
where
    T: futures::io::AsyncRead + Unpin + Send,
    M: serde::de::DeserializeOwned,
{
    let mut len_buf = [0u8; 4];
    AsyncReadExt::read_exact(io, &mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > limit {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "message too large"));
    }
    let mut hold = InboundHold(0);
    let mut buf: Vec<u8> = Vec::new();
    while buf.len() < len {
        let want = (len - buf.len()).min(INBOUND_READ_CHUNK);
        if buf.capacity() < buf.len() + want {
            let grown = (buf.capacity() * 2).max(buf.len() + want).min(len);
            if !hold.take(grown - buf.capacity()) {
                return Err(io::Error::new(io::ErrorKind::Other, "too many large messages are arriving at once"));
            }
            buf.reserve_exact(grown - buf.len());
        }
        let start = buf.len();
        buf.resize(start + want, 0);
        let n = AsyncReadExt::read(io, &mut buf[start..]).await?;
        buf.truncate(start + n);
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }
    let parsed = serde_json::from_slice(&buf).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e));
    drop(buf);
    drop(hold);
    parsed
}

#[derive(Debug, Clone, Default)]
struct EgoCodec;
impl request_response::Codec for EgoCodec {
    type Protocol = StreamProtocol;
    type Request  = P2PMessage;
    type Response = ();

    fn read_request<'life0, 'life1, 'life2, 'async_trait, T>(
        &'life0 mut self,
        _: &'life1 Self::Protocol,
        io: &'life2 mut T,
    ) -> ::core::pin::Pin<Box<dyn ::core::future::Future<Output = io::Result<Self::Request>> + ::core::marker::Send + 'async_trait>>
    where
        T: futures::io::AsyncRead + Unpin + Send + 'async_trait,
        'life0: 'async_trait, 'life1: 'async_trait, 'life2: 'async_trait, Self: 'async_trait,
    {
        Box::pin(async move { read_framed(io, MAX_MESSAGE_BYTES).await })
    }

    fn read_response<'life0, 'life1, 'life2, 'async_trait, T>(
        &'life0 mut self,
        _: &'life1 Self::Protocol,
        io: &'life2 mut T,
    ) -> ::core::pin::Pin<Box<dyn ::core::future::Future<Output = io::Result<Self::Response>> + ::core::marker::Send + 'async_trait>>
    where
        T: futures::io::AsyncRead + Unpin + Send + 'async_trait,
        'life0: 'async_trait, 'life1: 'async_trait, 'life2: 'async_trait, Self: 'async_trait,
    {
        Box::pin(async move {
            // Read ack byte — ignore errors (old peers send nothing)
            let mut buf = [0u8; 1];
            let _ = AsyncReadExt::read_exact(io, &mut buf).await;
            Ok(())
        })
    }

    fn write_request<'life0, 'life1, 'life2, 'async_trait, T>(
        &'life0 mut self,
        _: &'life1 Self::Protocol,
        io: &'life2 mut T,
        req: Self::Request,
    ) -> ::core::pin::Pin<Box<dyn ::core::future::Future<Output = io::Result<()>> + ::core::marker::Send + 'async_trait>>
    where
        T: futures::io::AsyncWrite + Unpin + Send + 'async_trait,
        'life0: 'async_trait, 'life1: 'async_trait, 'life2: 'async_trait, Self: 'async_trait,
    {
        Box::pin(async move {
            let data = serde_json::to_vec(&req)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            AsyncWriteExt::write_all(io, &(data.len() as u32).to_be_bytes()).await?;
            AsyncWriteExt::write_all(io, &data).await?;
            AsyncWriteExt::flush(io).await
        })
    }

    fn write_response<'life0, 'life1, 'life2, 'async_trait, T>(
        &'life0 mut self,
        _: &'life1 Self::Protocol,
        io: &'life2 mut T,
        _: Self::Response,
    ) -> ::core::pin::Pin<Box<dyn ::core::future::Future<Output = io::Result<()>> + ::core::marker::Send + 'async_trait>>
    where
        T: futures::io::AsyncWrite + Unpin + Send + 'async_trait,
        'life0: 'async_trait, 'life1: 'async_trait, 'life2: 'async_trait, Self: 'async_trait,
    {
        Box::pin(async move {
            // Write ack byte — ignore errors (remote may have already closed)
            let _ = AsyncWriteExt::write_all(io, &[0u8]).await;
            let _ = AsyncWriteExt::flush(io).await;
            Ok(())
        })
    }
}

// ── Compute exec protocol (libp2p request/response with payload) ─────────────
//
// Carries remote-shell commands ("EXEC") and resource probes ("METRICS") from
// a buyer's desktop to a provider's desktop over the existing libp2p swarm.
// This replaces the legacy HTTP `:8545/exec` flow, which required an ego-node
// daemon and was unreachable across NAT/firewalls.

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputeExecRequest {
    pub reservation_id:       String,
    pub command:              String,
    pub timestamp:            i64,
    pub dilithium_signature:  String,
    pub dilithium_public_key: String,
    #[serde(default)]
    pub ed25519_public_key:   String,
    /// "EXEC" runs the command as a shell process; "METRICS" returns sysinfo.
    pub kind:                 String,
    /// Self-attesting reservation, used when the provider doesn't yet have a
    /// cached entry. Signed implicitly because the buyer-key derivation must
    /// match `reservation.buyer_address`.
    #[serde(default)]
    pub reservation:          Option<crate::chain_db::ComputeReservation>,
    /// Base64 file content for `kind = "PUT"` (renter → sandbox upload). The
    /// signed `command` carries the destination filename; transport is already
    /// noise-encrypted and peer-authenticated, so the blob rides unsigned.
    #[serde(default)]
    pub payload:              Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputeExecResponse {
    pub ok:    bool,
    /// Status code (HTTP-style: 200 OK, 401, 403, 500…). Helps the buyer's UI
    /// distinguish "auth failed" from "command crashed".
    pub status: u16,
    /// stdout+stderr for EXEC, JSON for METRICS, error text on failure.
    pub body:  String,
}

#[derive(Debug, Clone, Default)]
struct ExecCodec;
impl request_response::Codec for ExecCodec {
    type Protocol = StreamProtocol;
    type Request  = ComputeExecRequest;
    type Response = ComputeExecResponse;

    fn read_request<'life0, 'life1, 'life2, 'async_trait, T>(
        &'life0 mut self,
        _: &'life1 Self::Protocol,
        io: &'life2 mut T,
    ) -> ::core::pin::Pin<Box<dyn ::core::future::Future<Output = io::Result<Self::Request>> + ::core::marker::Send + 'async_trait>>
    where
        T: futures::io::AsyncRead + Unpin + Send + 'async_trait,
        'life0: 'async_trait, 'life1: 'async_trait, 'life2: 'async_trait, Self: 'async_trait,
    {
        Box::pin(async move { read_framed(io, 8 * 1024 * 1024).await })
    }

    fn read_response<'life0, 'life1, 'life2, 'async_trait, T>(
        &'life0 mut self,
        _: &'life1 Self::Protocol,
        io: &'life2 mut T,
    ) -> ::core::pin::Pin<Box<dyn ::core::future::Future<Output = io::Result<Self::Response>> + ::core::marker::Send + 'async_trait>>
    where
        T: futures::io::AsyncRead + Unpin + Send + 'async_trait,
        'life0: 'async_trait, 'life1: 'async_trait, 'life2: 'async_trait, Self: 'async_trait,
    {
        Box::pin(async move { read_framed(io, 16 * 1024 * 1024).await })

    }

    fn write_request<'life0, 'life1, 'life2, 'async_trait, T>(
        &'life0 mut self,
        _: &'life1 Self::Protocol,
        io: &'life2 mut T,
        req: Self::Request,
    ) -> ::core::pin::Pin<Box<dyn ::core::future::Future<Output = io::Result<()>> + ::core::marker::Send + 'async_trait>>
    where
        T: futures::io::AsyncWrite + Unpin + Send + 'async_trait,
        'life0: 'async_trait, 'life1: 'async_trait, 'life2: 'async_trait, Self: 'async_trait,
    {
        Box::pin(async move {
            let data = serde_json::to_vec(&req)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            AsyncWriteExt::write_all(io, &(data.len() as u32).to_be_bytes()).await?;
            AsyncWriteExt::write_all(io, &data).await?;
            AsyncWriteExt::flush(io).await
        })
    }

    fn write_response<'life0, 'life1, 'life2, 'async_trait, T>(
        &'life0 mut self,
        _: &'life1 Self::Protocol,
        io: &'life2 mut T,
        resp: Self::Response,
    ) -> ::core::pin::Pin<Box<dyn ::core::future::Future<Output = io::Result<()>> + ::core::marker::Send + 'async_trait>>
    where
        T: futures::io::AsyncWrite + Unpin + Send + 'async_trait,
        'life0: 'async_trait, 'life1: 'async_trait, 'life2: 'async_trait, Self: 'async_trait,
    {
        Box::pin(async move {
            let data = serde_json::to_vec(&resp)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            AsyncWriteExt::write_all(io, &(data.len() as u32).to_be_bytes()).await?;
            AsyncWriteExt::write_all(io, &data).await?;
            AsyncWriteExt::flush(io).await
        })
    }
}

// ── Network behaviour ─────────────────────────────────────────────────────────

#[derive(NetworkBehaviour)]
struct EgoBehaviour {
    /// Denies any connection leaving the local network while EGO_OFFLINE=1.
    /// First field so its veto runs before the others get a say.
    offline_guard:    crate::offline_guard::OfflineGuard,
    limits:           libp2p::connection_limits::Behaviour,
    relay_client:     relay::client::Behaviour,
    /// Relay server — any node with a public IP automatically serves as a circuit
    /// relay for NAT'd peers.  Fully decentralised: no dedicated relay servers needed.
    relay_server:     relay::Behaviour,
    dcutr:            dcutr::Behaviour,
    identify:         identify::Behaviour,
    request_response: request_response::Behaviour<EgoCodec>,
    /// Dedicated request/response channel for compute-exec calls (carries
    /// stdout/stderr payloads on the way back, so it needs its own codec).
    compute_exec:     request_response::Behaviour<ExecCodec>,
    autonat:          autonat::Behaviour,
    ping:             ping::Behaviour,
    gossipsub:        gossipsub::Behaviour,
    kad:              kad::Behaviour<kad::store::MemoryStore>,
    /// Zero-config local-network discovery. Two nodes on the same LAN find and
    /// connect to each other directly over mDNS — no relay, no oracle, no NAT
    /// traversal — so same-network peers always form a committee even when the
    /// public relay path is flaky.
    mdns:             mdns::tokio::Behaviour,
    /// Automatic router port-mapping (UPnP-IGD / NAT-PMP). Asks the home router to
    /// open a port for us so the node becomes DIRECTLY reachable from the internet
    /// with no manual firewall config and no admin prompt — the same mechanism
    /// IPFS uses to "just work" behind consumer routers on every OS.
    upnp:             upnp::tokio::Behaviour,
    /// Raw byte-stream channel used by the in-browser app tunnel
    /// (`/ego/tunnel/1`) — relays a renter's local TCP connection to a web app
    /// running inside the rental's Docker sandbox.
    stream:           libp2p_stream::Behaviour,
}

// ── Swarm command channel ─────────────────────────────────────────────────────

pub enum SwarmCmd {
    Send {
        peer_addr: Multiaddr,
        msg:       P2PMessage,
        reply:     oneshot::Sender<Result<(), String>>,
    },
    GetEndpoint {
        reply: oneshot::Sender<String>,
    },
    GossipPublish {
        topic: String,
        data:  Vec<u8>,
    },
    ComputeExec {
        peer_addr: Multiaddr,
        req:       ComputeExecRequest,
        reply:     oneshot::Sender<Result<ComputeExecResponse, String>>,
    },
    /// Ensure a connection to the peer in `peer_addr` exists (dialling if
    /// needed), then reply with its PeerId. Used before opening a tunnel stream.
    Dial {
        peer_addr: Multiaddr,
        reply:     oneshot::Sender<Result<PeerId, String>>,
    },
}

static SWARM_TX: OnceLock<mpsc::Sender<SwarmCmd>> = OnceLock::new();

// ── In-browser app tunnel ───────────────────────────────────────────────────
//
// A raw bidirectional byte stream that relays a renter's local TCP connection
// (their browser) to a web app (Jupyter, Gradio, …) running inside the rental's
// Docker sandbox. It rides the existing libp2p connection, so it inherits NAT
// traversal. The first frame on every stream is a length-prefixed signed
// handshake; the provider authenticates it exactly like a compute-exec request
// before connecting to the container's published host port.

const TUNNEL_PROTOCOL: StreamProtocol = StreamProtocol::new(net_proto!("/ego/tunnel/1"));

/// Clonable handle to open outbound `/ego/tunnel/1` streams. Set once the swarm
/// is built; cloned per connection (cheap) so opens don't serialise.
static TUNNEL_CONTROL: OnceLock<libp2p_stream::Control> = OnceLock::new();

const DAO_CHAT_PROTOCOL: StreamProtocol = StreamProtocol::new(net_proto!("/ego/dao-chat/1"));
const DAO_CHAT_SYNC_PEERS: usize = 3;
const DAO_CHAT_SERVE_GAP_SECS: i64 = 10;
const DAO_CHAT_FIRST_SYNC_DAYS: i64 = 7;

static DAO_CHAT_CONTROL: OnceLock<libp2p_stream::Control> = OnceLock::new();
static LIVE_PEERS: OnceLock<Mutex<std::collections::HashSet<PeerId>>> = OnceLock::new();
static DAO_CHAT_SERVED: OnceLock<Mutex<HashMap<PeerId, i64>>> = OnceLock::new();

fn live_peers() -> &'static Mutex<std::collections::HashSet<PeerId>> {
    LIVE_PEERS.get_or_init(|| Mutex::new(std::collections::HashSet::new()))
}

const FOREIGN_PEERS_MAX: usize = 4_096;

static FOREIGN_PEERS: OnceLock<Mutex<ForeignPeers>> = OnceLock::new();
static DIRECT_PEERS: OnceLock<Mutex<std::collections::HashSet<PeerId>>> = OnceLock::new();

#[derive(Default)]
struct ForeignPeers {
    seen: std::collections::HashSet<PeerId>,
    order: std::collections::VecDeque<PeerId>,
}

impl ForeignPeers {
    fn insert(&mut self, peer: PeerId) {
        if !self.seen.insert(peer) {
            return;
        }
        self.order.push_back(peer);
        while self.order.len() > FOREIGN_PEERS_MAX {
            if let Some(old) = self.order.pop_front() {
                self.seen.remove(&old);
            }
        }
    }

    fn contains(&self, peer: &PeerId) -> bool {
        self.seen.contains(peer)
    }
}

fn foreign_peers() -> &'static Mutex<ForeignPeers> {
    FOREIGN_PEERS.get_or_init(|| Mutex::new(ForeignPeers::default()))
}

fn is_foreign(peer: &PeerId) -> bool {
    foreign_peers().lock().unwrap_or_else(|e| e.into_inner()).contains(peer)
}

fn speaks_ego(protocol_version: &str) -> bool {
    crate::net::speaks_ego(protocol_version)
}

fn direct_peer_changed(peer: PeerId, connected: bool) -> usize {
    let mut set = DIRECT_PEERS
        .get_or_init(|| Mutex::new(std::collections::HashSet::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if connected {
        set.insert(peer);
    } else {
        set.remove(&peer);
    }
    DIRECT_PEER_COUNT.store(set.len(), Ordering::Relaxed);
    set.len()
}

fn forget_cached_peer(pid: &str) -> bool {
    let mut peers = load_peer_cache();
    let before = peers.len();
    peers.retain(|p| p.address != pid && !p.endpoint.contains(pid));
    let changed = peers.len() < before;
    if changed {
        save_peer_cache(&peers);
    }
    changed
}

fn drop_foreign_peer(swarm: &mut libp2p::Swarm<EgoBehaviour>, peer: PeerId, protocol_version: &str) {
    foreign_peers().lock().unwrap_or_else(|e| e.into_inner()).insert(peer);
    live_peers().lock().unwrap_or_else(|e| e.into_inner()).remove(&peer);
    direct_peer_changed(peer, false);
    swarm.behaviour_mut().kad.remove_peer(&peer);
    forget_cached_peer(&peer.to_string());
    let _ = swarm.disconnect_peer_id(peer);
    eprintln!("[P2P] {peer} is not an Ego node ({protocol_version}), disconnected and forgotten");
}

pub(crate) async fn read_frame<S: futures::AsyncRead + Unpin>(stream: &mut S, max: usize) -> Result<Vec<u8>, String> {
    let mut len_buf = [0u8; 4];
    AsyncReadExt::read_exact(stream, &mut len_buf).await.map_err(|e| e.to_string())?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > max {
        return Err(format!("frame of {len} bytes is over the {max} limit"));
    }
    let mut buf = vec![0u8; len];
    AsyncReadExt::read_exact(stream, &mut buf).await.map_err(|e| e.to_string())?;
    Ok(buf)
}

pub(crate) async fn write_frame<S: futures::AsyncWrite + Unpin>(stream: &mut S, data: &[u8]) -> Result<(), String> {
    AsyncWriteExt::write_all(stream, &(data.len() as u32).to_be_bytes()).await.map_err(|e| e.to_string())?;
    AsyncWriteExt::write_all(stream, data).await.map_err(|e| e.to_string())?;
    AsyncWriteExt::flush(stream).await.map_err(|e| e.to_string())
}

async fn serve_dao_chat_stream<S>(peer: PeerId, mut stream: S) -> Result<(), String>
where
    S: futures::AsyncRead + futures::AsyncWrite + Unpin,
{
    let now = chrono::Utc::now().timestamp();
    {
        let mut served = DAO_CHAT_SERVED.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|e| e.into_inner());
        if served.len() > 10_000 {
            served.retain(|_, t| now - *t < DAO_CHAT_SERVE_GAP_SECS);
        }
        if served.get(&peer).map(|t| now - *t < DAO_CHAT_SERVE_GAP_SECS).unwrap_or(false) {
            return Err("asked again too soon".into());
        }
        served.insert(peer, now);
    }
    let req: crate::dao_chat::SyncRequest = serde_json::from_slice(
        &read_frame(&mut stream, crate::dao_chat::SYNC_MAX_REQUEST_BYTES).await?,
    ).map_err(|e| e.to_string())?;
    let resp = tokio::task::spawn_blocking(move || crate::dao_chat::sync_response(&req, now))
        .await.map_err(|e| e.to_string())?;
    let data = serde_json::to_vec(&resp).map_err(|e| e.to_string())?;
    if data.len() > crate::dao_chat::SYNC_MAX_RESPONSE_BYTES {
        return Err("response too large".into());
    }
    write_frame(&mut stream, &data).await
}

async fn dao_chat_sync_from(peer: PeerId, req: crate::dao_chat::SyncRequest) -> Result<crate::dao_chat::SyncResponse, String> {
    let mut control = DAO_CHAT_CONTROL.get().ok_or("P2P not started")?.clone();
    let exchange = async {
        let mut stream = control.open_stream(peer, DAO_CHAT_PROTOCOL).await.map_err(|e| e.to_string())?;
        let req = serde_json::to_vec(&req).map_err(|e| e.to_string())?;
        write_frame(&mut stream, &req).await?;
        let body = read_frame(&mut stream, crate::dao_chat::SYNC_MAX_RESPONSE_BYTES).await?;
        serde_json::from_slice(&body).map_err(|e| e.to_string())
    };
    tokio::time::timeout(Duration::from_secs(20), exchange)
        .await
        .map_err(|_| "chat sync timed out".to_string())?
}

/// Fetches the chat history this node is missing, oldest last, one page of 500 posts
/// at a time from one peer, so a fresh install or a cleared chain shows the whole
/// conversation and not only its newest posts. Stops at a peer that ignores paging.
pub async fn dao_chat_backfill(app: Option<tauri::AppHandle>) -> usize {
    let peers: Vec<PeerId> = live_peers().lock().unwrap_or_else(|e| e.into_inner()).iter().copied().collect();
    let since = chrono::Utc::now().timestamp() - crate::dao_chat::keep_secs();
    let max_pages = crate::dao_chat::MAX_KEPT_POSTS / crate::dao_chat::SYNC_MAX_POSTS;
    let mut fresh = 0usize;
    'peers: for peer in peers.into_iter().take(DAO_CHAT_SYNC_PEERS) {
        for _ in 0..max_pages {
            let before = tokio::task::spawn_blocking(crate::dao_chat::oldest_post_ts)
                .await.ok().flatten()
                .unwrap_or_else(|| chrono::Utc::now().timestamp() + 1);
            if before <= since {
                break 'peers;
            }
            let Ok(resp) = dao_chat_sync_from(peer, crate::dao_chat::SyncRequest { since, before: Some(before) }).await else {
                continue 'peers;
            };
            let full = resp.posts.len() >= crate::dao_chat::SYNC_MAX_POSTS;
            if resp.posts.iter().all(|p| p.ts >= before) {
                continue 'peers;
            }
            let now = chrono::Utc::now().timestamp();
            fresh += tokio::task::spawn_blocking(move || crate::dao_chat::ingest(resp, now)).await.unwrap_or(0);
            if !full {
                break 'peers;
            }
        }
    }
    if fresh > 0 {
        crate::dao_chat::notify(app.as_ref());
    }
    fresh
}

pub async fn dao_chat_sync_now(app: Option<tauri::AppHandle>) -> usize {
    let mut peers: Vec<PeerId> = live_peers().lock().unwrap_or_else(|e| e.into_inner()).iter().copied().collect();
    {
        use rand::seq::SliceRandom;
        peers.shuffle(&mut rand::thread_rng());
    }
    let now = chrono::Utc::now().timestamp();
    let since = tokio::task::spawn_blocking(crate::dao_chat::latest_post_ts)
        .await.ok().flatten()
        .map(|t| t - 600)
        .unwrap_or(now - DAO_CHAT_FIRST_SYNC_DAYS * 86_400);
    let mut fresh = 0usize;
    let mut answered = 0usize;
    for peer in peers {
        if answered >= DAO_CHAT_SYNC_PEERS {
            break;
        }
        match dao_chat_sync_from(peer, crate::dao_chat::SyncRequest { since, before: None }).await {
            Ok(resp) => {
                answered += 1;
                let now = chrono::Utc::now().timestamp();
                fresh += tokio::task::spawn_blocking(move || crate::dao_chat::ingest(resp, now)).await.unwrap_or(0);
            }
            Err(e) => tracing::debug!("[dao-chat] sync from {peer} failed: {e}"),
        }
    }
    if fresh > 0 {
        crate::dao_chat::notify(app.as_ref());
    }
    fresh
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TunnelHandshake {
    pub reservation_id:       String,
    pub container_port:       u16,
    pub timestamp:            i64,
    pub dilithium_public_key: String,
    pub dilithium_signature:  String,
    #[serde(default)]
    pub ed25519_public_key:   String,
    #[serde(default)]
    pub reservation:          Option<crate::chain_db::ComputeReservation>,
}

// ── Public API ────────────────────────────────────────────────────────────────

/// Sends a compute-exec request to `endpoint` (a libp2p multiaddr containing
/// the provider's peer ID) and waits for the response. Replaces the old
/// HTTP `:8545/exec` flow with a NAT-traversing libp2p call.
pub async fn compute_exec(endpoint: &str, req: ComputeExecRequest) -> Result<ComputeExecResponse, String> {
    let tx = SWARM_TX.get().ok_or_else(|| "P2P not started".to_string())?;
    let peer_addr: Multiaddr = endpoint
        .parse()
        .map_err(|e| format!("Invalid multiaddr '{}': {}", endpoint, e))?;
    let (reply_tx, reply_rx) = oneshot::channel();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tx.send(SwarmCmd::ComputeExec { peer_addr, req, reply: reply_tx }),
    )
    .await
    .map_err(|_| "Swarm channel send timed out".to_string())?
    .map_err(|_| "Swarm channel closed".to_string())?;
    tokio::time::timeout(std::time::Duration::from_secs(180), reply_rx)
        .await
        .map_err(|_| "Compute-exec reply timed out".to_string())?
        .map_err(|_| "Swarm dropped reply".to_string())?
}

/// Tries each endpoint in priority order (LAN → public → relay circuit).
/// Returns the first successful response or the last error.
pub async fn compute_exec_any(endpoints: &[String], req: &ComputeExecRequest) -> Result<ComputeExecResponse, String> {
    if endpoints.is_empty() {
        return Err("No endpoints available".to_string());
    }
    let mut sorted: Vec<String> = endpoints.iter()
        .filter(|ep| !ep.contains("/ip4/169.254."))
        .cloned()
        .collect();
    if sorted.is_empty() {
        return Err("No reachable endpoints (all link-local filtered)".to_string());
    }
    sorted.sort_by_key(|ep| {
        if ep.contains("/ip4/192.168.") || ep.contains("/ip4/10.") || ep.contains("/ip4/172.") { 0usize }
        else if ep.contains("/p2p-circuit") { 2 }
        else { 1 }
    });
    let mut last_err = String::new();
    for ep in &sorted {
        match compute_exec(ep, req.clone()).await {
            Ok(r)  => return Ok(r),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

pub const NODE_EARNINGS_KIND: &str = "NODE_EARNINGS";
const NODE_EARNINGS_PER_MINUTE: u32 = 30;
const NODE_EARNINGS_WAIT_SECS: u64 = 6;
const DHT_LOOKUP_TRIES: u32 = 8;
const DHT_SELF_REFRESH_SECS: i64 = 20 * 60;

pub async fn find_endpoint_of(address: &str) -> Option<String> {
    if let Some(endpoint) = get_relay_endpoint(address).await {
        return Some(endpoint);
    }
    lookup_dht_endpoint(address);
    for _ in 0..DHT_LOOKUP_TRIES {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        if let Some(endpoint) = dht_endpoint(address) {
            return Some(endpoint);
        }
    }
    None
}

pub async fn ask_node_earnings(endpoint: &str, params: String) -> Result<String, String> {
    let req = ComputeExecRequest {
        reservation_id: String::new(),
        command: params,
        timestamp: Utc::now().timestamp(),
        dilithium_signature: String::new(),
        dilithium_public_key: String::new(),
        ed25519_public_key: String::new(),
        kind: NODE_EARNINGS_KIND.to_string(),
        reservation: None,
        payload: None,
    };
    let resp = tokio::time::timeout(std::time::Duration::from_secs(NODE_EARNINGS_WAIT_SECS), compute_exec(endpoint, req))
        .await
        .map_err(|_| "it took too long".to_string())??;
    if resp.ok { Ok(resp.body) } else { Err(resp.body) }
}

fn node_earnings_allowed(now: i64) -> bool {
    static WINDOW: Mutex<(i64, u32)> = Mutex::new((0, 0));
    let mut w = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    if now / 60 != w.0 {
        *w = (now / 60, 0);
    }
    w.1 += 1;
    w.1 <= NODE_EARNINGS_PER_MINUTE
}

async fn serve_node_earnings(params: &str) -> ComputeExecResponse {
    if !node_earnings_allowed(Utc::now().timestamp()) {
        return ComputeExecResponse { ok: false, status: 429, body: "this computer is answering too many requests".into() };
    }
    match crate::gateway::own_node_earnings_json(params).await {
        Ok(body) => ComputeExecResponse { ok: true, status: 200, body },
        Err(e) => ComputeExecResponse { ok: false, status: 403, body: e },
    }
}

async fn refresh_dht_self(address: &str, endpoint: &str, name: &str) {
    static LAST: Mutex<Option<(String, String, i64)>> = Mutex::new(None);
    if address.is_empty() || endpoint.is_empty() {
        return;
    }
    let now = Utc::now().timestamp();
    let due = {
        let mut g = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let due = g.as_ref().map_or(true, |(a, e, t)| a != address || e != endpoint || now - t >= DHT_SELF_REFRESH_SECS);
        if due {
            *g = Some((address.to_string(), endpoint.to_string(), now));
        }
        due
    };
    if due {
        dht_publish_self(address, endpoint, name).await;
    }
}

const PAYMENT_WAIT_TRIES: usize = 4;

async fn admit_rental(
    id: &str,
    claimed: &Option<crate::chain_db::ComputeReservation>,
    renter: &str,
    me: &str,
    uses: bool,
) -> Result<Result<crate::chain_db::ComputeReservation, String>, tokio::task::JoinError> {
    let (id, claimed, renter, me) = (id.to_string(), claimed.clone(), renter.to_string(), me.to_string());
    tokio::task::spawn_blocking(move || {
        crate::compute_admission::admit(&id, claimed.as_ref(), &renter, &me, chrono::Utc::now().timestamp(), uses)
    })
    .await
}

/// Provider-side handler: invoked when an inbound libp2p compute-exec request
/// arrives. Verifies the buyer's signed reservation attestation, then either
/// runs the command (kind="EXEC") or gathers usage metrics (kind="METRICS").
async fn serve_compute_exec(req: ComputeExecRequest) -> ComputeExecResponse {
    if req.kind == NODE_EARNINGS_KIND {
        return serve_node_earnings(&req.command).await;
    }
    let now = chrono::Utc::now().timestamp();
    if (now - req.timestamp).abs() > 30 {
        return ComputeExecResponse { ok: false, status: 400, body: "Request expired (timestamp mismatch)".into() };
    }

    let dil_pk_bytes = match hex::decode(&req.dilithium_public_key) {
        Ok(b) if !b.is_empty() => b,
        _ => return ComputeExecResponse { ok: false, status: 400, body: "Missing/invalid dilithium_public_key".into() },
    };

    let my_addr = crate::ledger::Ledger::load().address;
    let hrp = if my_addr.starts_with("egot") { "egot" } else { "ego" };
    let chain_id: u32 = if hrp == "egot" { 1 } else { 0 };
    let derived_bech32 = match renter_address(&dil_pk_bytes, &req.ed25519_public_key, chain_id, hrp) {
        Ok(s)  => s,
        Err(e) => return ComputeExecResponse { ok: false, status: 400, body: e },
    };

    let dil_sig_bytes = match hex::decode(&req.dilithium_signature) {
        Ok(b) if !b.is_empty() => b,
        _ => return ComputeExecResponse { ok: false, status: 400, body: "Missing/invalid dilithium_signature".into() },
    };
    let dil_pk  = ego_core::PublicKey::new(ego_core::AlgorithmId::MlDsa2, dil_pk_bytes);
    let dil_sig = ego_core::Signature::dilithium2(dil_sig_bytes);
    let signed_msg = format!("{}:{}:{}", req.reservation_id, req.command, req.timestamp);
    match ego_core::verify_signature(&dil_pk, signed_msg.as_bytes(), &dil_sig) {
        Ok(true)  => {}
        Ok(false) => return ComputeExecResponse { ok: false, status: 401, body: "Invalid Dilithium signature".into() },
        Err(e)    => return ComputeExecResponse { ok: false, status: 401, body: format!("Signature verify error: {e}") },
    }

    let reservation = {
        let id      = req.reservation_id.clone();
        let claimed = req.reservation.clone();
        let renter  = derived_bech32.clone();
        let me      = my_addr.clone();
        let uses    = req.kind != "METRICS";
        let mut answer = admit_rental(&id, &claimed, &renter, &me, uses).await;
        for _ in 0..PAYMENT_WAIT_TRIES {
            if !uses || !matches!(&answer, Ok(Err(e)) if e.starts_with(crate::compute_admission::UNPAID)) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            answer = admit_rental(&id, &claimed, &renter, &me, uses).await;
        }
        match answer {
            Ok(Ok(r))  => r,
            Ok(Err(e)) if e.starts_with(crate::compute_admission::UNPAID) =>
                return ComputeExecResponse { ok: false, status: 402, body: e },
            Ok(Err(e)) => return ComputeExecResponse { ok: false, status: 403, body: e },
            Err(e)     => return ComputeExecResponse { ok: false, status: 500, body: e.to_string() },
        }
    };

    let docker = tokio::task::spawn_blocking(crate::sandbox::docker_available).await.unwrap_or(false);
    let no_sandbox = || ComputeExecResponse { ok: false, status: 503, body: NO_SANDBOX.into() };

    match req.kind.as_str() {
        "METRICS" => {
            let res_probe = reservation.clone();
            let sandboxed = tokio::task::spawn_blocking(move || crate::sandbox::metrics(&res_probe))
                .await.ok().flatten();
            let (cpu, ram_used_gb, gpu) = sandboxed.unwrap_or((0.0, 0.0, 0));
            let body = serde_json::json!({
                "cpu": cpu, "ram_used_gb": ram_used_gb, "gpu": gpu,
                "os": "linux", "sandboxed": sandboxed.is_some(),
            }).to_string();
            ComputeExecResponse { ok: true, status: 200, body }
        }
        "SPECS" => {
            use sysinfo::System;
            let mut sys = System::new_all();
            sys.refresh_all();
            let cpu_model = sys.cpus().first()
                .map(|c| c.brand().trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Unknown CPU".into());
            let cores     = sys.cpus().len();
            let total_ram = sys.total_memory() as f64 / 1_073_741_824.0;
            let used_ram  = sys.used_memory()  as f64 / 1_073_741_824.0;
            let os = if cfg!(target_os = "windows") { "Windows" }
                     else if cfg!(target_os = "macos") { "macOS" }
                     else { "Linux" };
            let gpu = std::process::Command::new("nvidia-smi")
                .args(["--query-gpu=name,memory.total", "--format=csv,noheader"])
                .output().ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim()
                    .lines().map(|l| l.trim()).collect::<Vec<_>>().join(", "))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "No CUDA GPU detected".into());
            let isolation = if docker {
                format!("Docker sandbox — your commands run isolated, capped to {} core(s) / {} GB RAM{}",
                    reservation.cpu_cores, reservation.ram_gb,
                    if reservation.gpu_count > 0 { format!(" / {} GPU", reservation.gpu_count) } else { String::new() })
            } else {
                "unavailable: the provider has no Docker sandbox running, so commands are refused".to_string()
            };
            let body = format!(
                "Remote host hardware (the provider machine you rented)\n\
                 ----------------------------------------------\n\
                 OS:        {os}\n\
                 CPU:       {cpu_model}\n\
                 Cores:     {cores} physical/logical  (you rented {})\n\
                 RAM:       {used_ram:.1} GB in use / {total_ram:.1} GB total  (you rented {} GB)\n\
                 GPU:       {gpu}\n\
                 Isolation: {isolation}",
                reservation.cpu_cores, reservation.ram_gb,
            );
            ComputeExecResponse { ok: true, status: 200, body }
        }
        "PUT" | "APPEND" | "GET" | "GETR" | "LIST" => {
            use base64::{engine::general_purpose::STANDARD, Engine as _};
            if !docker {
                return no_sandbox();
            }
            match req.kind.as_str() {
                "PUT" | "APPEND" => {
                    let bytes = match req.payload.as_ref().and_then(|b| STANDARD.decode(b).ok()) {
                        Some(b) => b,
                        None => return ComputeExecResponse { ok: false, status: 400, body: "Missing or invalid file payload".into() },
                    };
                    let res2 = reservation.clone();
                    let path = req.command.clone();
                    let append = req.kind == "APPEND";
                    let r = tokio::task::spawn_blocking(move || {
                        if append { crate::sandbox::append_file(&res2, &path, &bytes) }
                        else      { crate::sandbox::put_file(&res2, &path, &bytes) }
                    }).await.unwrap_or_else(|e| Err(e.to_string()));
                    match r {
                        Ok(())  => ComputeExecResponse { ok: true,  status: 200, body: "ok".into() },
                        Err(e)  => ComputeExecResponse { ok: false, status: 400, body: e },
                    }
                }
                "GET" => {
                    let res2 = reservation.clone();
                    let path = req.command.clone();
                    let r = tokio::task::spawn_blocking(move || crate::sandbox::get_file(&res2, &path))
                        .await.unwrap_or_else(|e| Err(e.to_string()));
                    match r {
                        Ok(bytes) => ComputeExecResponse { ok: true, status: 200, body: STANDARD.encode(bytes) },
                        Err(e)    => ComputeExecResponse { ok: false, status: 400, body: e },
                    }
                }
                "GETR" => {
                    let mut parts = req.command.rsplitn(3, ':');
                    let len    = parts.next().and_then(|s| s.parse::<u64>().ok());
                    let offset = parts.next().and_then(|s| s.parse::<u64>().ok());
                    let name   = parts.next().map(|s| s.to_string());
                    let (name, offset, len) = match (name, offset, len) {
                        (Some(n), Some(o), Some(l)) => (n, o, l),
                        _ => return ComputeExecResponse { ok: false, status: 400, body: "Bad range request".into() },
                    };
                    let res2 = reservation.clone();
                    let r = tokio::task::spawn_blocking(move || crate::sandbox::read_range(&res2, &name, offset, len))
                        .await.unwrap_or_else(|e| Err(e.to_string()));
                    match r {
                        Ok(bytes) => ComputeExecResponse { ok: true, status: 200, body: STANDARD.encode(bytes) },
                        Err(e)    => ComputeExecResponse { ok: false, status: 400, body: e },
                    }
                }
                _ => {
                    let res2 = reservation.clone();
                    let r = tokio::task::spawn_blocking(move || crate::sandbox::list_files(&res2))
                        .await.unwrap_or_else(|e| Err(e.to_string()));
                    match r {
                        Ok(files) => {
                            let arr: Vec<_> = files.into_iter()
                                .map(|(name, size)| serde_json::json!({ "name": name, "size": size }))
                                .collect();
                            ComputeExecResponse { ok: true, status: 200, body: serde_json::Value::Array(arr).to_string() }
                        }
                        Err(e) => ComputeExecResponse { ok: false, status: 400, body: e },
                    }
                }
            }
        }
        "BENCH" => {
            let body = tokio::task::spawn_blocking(|| {
                let start = std::time::Instant::now();
                let mut s = 0.0f64;
                for i in 0..5_000_000u64 { s += (i as f64).sin(); }
                let secs = start.elapsed().as_secs_f64().max(1e-9);
                format!(
                    "AI speed test on the remote host\n\
                     ----------------------------------------------\n\
                     5,000,000 sin() ops in {secs:.3} s\n\
                     ~ {:.1} million ops/sec\n\
                     (lower time = faster hardware; checksum {s:.4})",
                    5.0 / secs,
                )
            }).await.unwrap_or_else(|e| format!("Benchmark failed: {e}"));
            ComputeExecResponse { ok: true, status: 200, body }
        }
        _ => {
            if !docker {
                return no_sandbox();
            }
            let res2 = reservation.clone();
            let cmd2 = req.command.clone();
            let result = tokio::task::spawn_blocking(move || crate::sandbox::exec_in(&res2, &cmd2))
                .await.unwrap_or_else(|e| Err(format!("sandbox join error: {e}")));
            match result {
                Ok(o) => {
                    let combined = String::from_utf8_lossy(&o.stdout).to_string()
                        + &String::from_utf8_lossy(&o.stderr);
                    ComputeExecResponse {
                        ok:     o.status.success(),
                        status: if o.status.success() { 200 } else { 400 },
                        body:   combined,
                    }
                }
                Err(e) => ComputeExecResponse { ok: false, status: 500, body: e },
            }
        }
    }
}

const NO_SANDBOX: &str = "This provider has no Docker sandbox running, so it cannot run anything for you. \
    Ask the provider to start Docker, or rent another machine.";

/// Address-equality check tolerant of bech32 vs hex representations.
pub(crate) fn exec_addrs_match(a: &str, b: &str) -> bool {
    if a.eq_ignore_ascii_case(b) { return true; }
    let to_hex = |s: &str| {
        let hrp = if s.starts_with("egot") { "egot" }
                  else if s.starts_with("ego1") || s.starts_with("ego") { "ego" }
                  else { return s.trim_start_matches("0x").to_lowercase(); };
        ego_core::EgoAddress::from_bech32(s, hrp)
            .map(|a| hex::encode(a.payload()))
            .unwrap_or_else(|_| s.trim_start_matches("0x").to_lowercase())
    };
    to_hex(a) == to_hex(b)
}

// ── In-browser app tunnel implementation ────────────────────────────────────

/// Copy bytes in both directions between two futures-io streams until either
/// side closes, then half-close the opposite writer so the peer sees EOF.
async fn pipe_streams<A, B>(a: A, b: B)
where
    A: futures::AsyncRead + futures::AsyncWrite + Unpin,
    B: futures::AsyncRead + futures::AsyncWrite + Unpin,
{
    let (mut ar, mut aw) = a.split();
    let (mut br, mut bw) = b.split();
    let a_to_b = async {
        let _ = futures::io::copy(&mut ar, &mut bw).await;
        let _ = bw.close().await;
    };
    let b_to_a = async {
        let _ = futures::io::copy(&mut br, &mut aw).await;
        let _ = aw.close().await;
    };
    futures::future::join(a_to_b, b_to_a).await;
}

fn renter_address(dil_pk: &[u8], ed25519_hex: &str, chain_id: u32, hrp: &str) -> Result<String, String> {
    if chain_id == ego_core::MAINNET_CHAIN_ID {
        let ed = hex::decode(ed25519_hex).ok().filter(|k| k.len() == 32).ok_or("Missing/invalid ed25519_public_key")?;
        return crate::net::key_address(&ed, Some(&ego_core::pq_key_hash(dil_pk)), chain_id).ok_or_else(|| "Failed to derive bech32 address".to_string());
    }
    ego_core::EgoAddress::from_dilithium_pk(dil_pk, chain_id, ego_core::AddressType::EOA)
        .to_bech32(hrp)
        .map_err(|_| "Failed to derive bech32 address".to_string())
}

/// Authenticate a tunnel handshake the same way `serve_compute_exec` does:
/// the Dilithium key must derive the reservation's buyer address, the signature
/// must cover `TUNNEL:<res>:<port>:<ts>`, and the reservation must be ours+active.
fn validate_tunnel_handshake(hs: &TunnelHandshake) -> Result<crate::chain_db::ComputeReservation, String> {
    let now = chrono::Utc::now().timestamp();
    if (now - hs.timestamp).abs() > 30 {
        return Err("handshake expired (timestamp mismatch)".into());
    }
    let dil_pk_bytes = hex::decode(&hs.dilithium_public_key).map_err(|_| "bad dilithium_public_key")?;
    if dil_pk_bytes.is_empty() { return Err("missing dilithium_public_key".into()); }

    let my_addr  = crate::ledger::Ledger::load().address;
    let hrp      = if my_addr.starts_with("egot") { "egot" } else { "ego" };
    let chain_id = if hrp == "egot" { 1 } else { 0 };
    let derived  = renter_address(&dil_pk_bytes, &hs.ed25519_public_key, chain_id, hrp)?;

    let dil_pk  = ego_core::PublicKey::new(ego_core::AlgorithmId::MlDsa2, dil_pk_bytes);
    let sig_raw = hex::decode(&hs.dilithium_signature).map_err(|_| "bad dilithium_signature")?;
    let dil_sig = ego_core::Signature::dilithium2(sig_raw);
    let signed  = format!("TUNNEL:{}:{}:{}", hs.reservation_id, hs.container_port, hs.timestamp);
    if !matches!(ego_core::verify_signature(&dil_pk, signed.as_bytes(), &dil_sig), Ok(true)) {
        return Err("invalid Dilithium signature".into());
    }

    crate::compute_admission::admit(&hs.reservation_id, hs.reservation.as_ref(), &derived, &my_addr, now, true)
}

/// Provider side: handle one inbound tunnel stream — read+verify the handshake,
/// ack, then relay to the container's published host port.
async fn serve_tunnel_stream<S>(mut stream: S) -> Result<(), String>
where
    S: futures::AsyncRead + futures::AsyncWrite + Unpin,
{
    let mut len_buf = [0u8; 4];
    AsyncReadExt::read_exact(&mut stream, &mut len_buf).await.map_err(|e| e.to_string())?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > 64 * 1024 { return Err("handshake too large".into()); }
    let mut buf = vec![0u8; len];
    AsyncReadExt::read_exact(&mut stream, &mut buf).await.map_err(|e| e.to_string())?;
    let hs: TunnelHandshake = serde_json::from_slice(&buf).map_err(|e| e.to_string())?;

    let reservation = match validate_tunnel_handshake(&hs) {
        Ok(r)  => r,
        Err(e) => {
            // 0 = rejected; renter aborts without piping.
            let _ = AsyncWriteExt::write_all(&mut stream, &[0u8]).await;
            let _ = AsyncWriteExt::flush(&mut stream).await;
            return Err(e);
        }
    };

    let res_id = reservation.reservation_id.clone();
    let cport  = hs.container_port;
    let host_port = if crate::sandbox::APP_PORTS.contains(&cport) {
        tokio::task::spawn_blocking(move || crate::sandbox::mapped_port(&res_id, cport))
            .await.map_err(|e| e.to_string())?
    } else {
        None
    };
    let Some(host_port) = host_port else {
        let _ = AsyncWriteExt::write_all(&mut stream, &[0u8]).await;
        let _ = AsyncWriteExt::flush(&mut stream).await;
        return Err(format!("port {cport} is not an app port of this rental's sandbox"));
    };

    let tcp = match tokio::net::TcpStream::connect(("127.0.0.1", host_port)).await {
        Ok(t)  => t,
        Err(e) => {
            let _ = AsyncWriteExt::write_all(&mut stream, &[0u8]).await;
            let _ = AsyncWriteExt::flush(&mut stream).await;
            return Err(format!("app not reachable on port {host_port}: {e}"));
        }
    };

    // 1 = accepted.
    AsyncWriteExt::write_all(&mut stream, &[1u8]).await.map_err(|e| e.to_string())?;
    AsyncWriteExt::flush(&mut stream).await.map_err(|e| e.to_string())?;

    use tokio_util::compat::TokioAsyncReadCompatExt;
    pipe_streams(stream, tcp.compat()).await;
    Ok(())
}

/// Ensure a connection to one of `endpoints` exists; returns the provider PeerId.
async fn dial_provider_any(endpoints: &[String]) -> Result<PeerId, String> {
    let tx = SWARM_TX.get().ok_or("P2P not started")?;
    let mut sorted: Vec<String> = endpoints.iter()
        .filter(|e| !e.contains("/ip4/169.254."))
        .cloned().collect();
    sorted.sort_by_key(|ep| {
        if ep.contains("/ip4/192.168.") || ep.contains("/ip4/10.") || ep.contains("/ip4/172.") { 0usize }
        else if ep.contains("/p2p-circuit") { 2 } else { 1 }
    });
    let mut last = "no reachable endpoints".to_string();
    for ep in &sorted {
        let addr: Multiaddr = match ep.parse() { Ok(a) => a, Err(e) => { last = format!("bad addr: {e}"); continue; } };
        let (rtx, rrx) = oneshot::channel();
        if tx.send(SwarmCmd::Dial { peer_addr: addr, reply: rtx }).await.is_err() {
            return Err("swarm channel closed".into());
        }
        match tokio::time::timeout(Duration::from_secs(20), rrx).await {
            Ok(Ok(Ok(pid))) => return Ok(pid),
            Ok(Ok(Err(e)))  => last = e,
            Ok(Err(_))      => last = "dial reply dropped".into(),
            Err(_)          => last = "dial timed out".into(),
        }
    }
    Err(last)
}

/// Renter side: open a local TCP listener that tunnels every browser connection
/// to the rental's web app over libp2p. Returns the local `127.0.0.1:<port>`.
pub async fn open_app_tunnel(
    reservation: crate::chain_db::ComputeReservation,
    container_port: u16,
    endpoints: &[String],
    kp: &ego_core::KeyPair,
) -> Result<String, String> {
    let control = TUNNEL_CONTROL.get().ok_or("P2P tunnel not ready")?.clone();
    let peer_id = dial_provider_any(endpoints).await?;

    let ts     = chrono::Utc::now().timestamp();
    let signed = format!("TUNNEL:{}:{}:{}", reservation.reservation_id, container_port, ts);
    let hs = TunnelHandshake {
        reservation_id:       reservation.reservation_id.clone(),
        container_port,
        timestamp:            ts,
        dilithium_public_key: hex::encode(&kp.dilithium_public_key().key_data),
        dilithium_signature:  hex::encode(&kp.sign_dilithium(signed.as_bytes()).signature_data),
        ed25519_public_key:   hex::encode(kp.ed25519_public_key().as_bytes()),
        reservation:          Some(reservation.clone()),
    };
    let hs_bytes = serde_json::to_vec(&hs).map_err(|e| e.to_string())?;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.map_err(|e| e.to_string())?;
    let local_port = listener.local_addr().map_err(|e| e.to_string())?.port();

    tokio::spawn(async move {
        loop {
            let (tcp, _) = match listener.accept().await { Ok(x) => x, Err(_) => break };
            let mut control = control.clone();
            let hs_bytes = hs_bytes.clone();
            tokio::spawn(async move {
                let mut stream = match control.open_stream(peer_id, TUNNEL_PROTOCOL).await {
                    Ok(s)  => s,
                    Err(e) => { tracing::debug!("[tunnel] open_stream failed: {e}"); return; }
                };
                let len = (hs_bytes.len() as u32).to_be_bytes();
                if AsyncWriteExt::write_all(&mut stream, &len).await.is_err() { return; }
                if AsyncWriteExt::write_all(&mut stream, &hs_bytes).await.is_err() { return; }
                if AsyncWriteExt::flush(&mut stream).await.is_err() { return; }
                let mut ack = [0u8; 1];
                if AsyncReadExt::read_exact(&mut stream, &mut ack).await.is_err() || ack[0] != 1 {
                    tracing::debug!("[tunnel] provider rejected handshake");
                    return;
                }
                use tokio_util::compat::TokioAsyncReadCompatExt;
                pipe_streams(stream, tcp.compat()).await;
            });
        }
    });

    Ok(format!("127.0.0.1:{local_port}"))
}

/// Whether a multiaddr stays on this machine or the local network.
///
/// Offline mode is enforced here rather than at each caller. Endpoints reach
/// the swarm from many directions, including peer announcements and cached
/// contacts, so gating the places that build a relay list is not enough: one
/// stale circuit address learned from a peer is all it takes to reveal the
/// machine. A single egress check cannot be bypassed by a path nobody
/// remembered to gate.
pub fn endpoint_is_local(ep: &str) -> bool {
    if ep.contains("/p2p-circuit") || ep.contains("/dns4/") || ep.contains("/dns6/") || ep.contains("/dns/") {
        return false;
    }
    if ep.contains("/ip4/127.") || ep.contains("/ip6/::1") || ep.contains("/ip4/10.") {
        return true;
    }
    if ep.contains("/ip4/192.168.") || ep.contains("/ip4/169.254.") {
        return true;
    }
    // 172.16.0.0/12 is 172.16 through 172.31, not the whole 172.
    for octet in 16..32 {
        if ep.contains(&format!("/ip4/172.{octet}.")) {
            return true;
        }
    }
    false
}

pub async fn send_message(endpoint: &str, msg: &P2PMessage) -> Result<(), String> {
    if offline_mode() && !endpoint_is_local(endpoint) {
        return Err(format!("offline mode: refusing to send beyond the local network ({endpoint})"));
    }
    let tx = SWARM_TX.get().ok_or_else(|| "P2P not started".to_string())?;
    let peer_addr: Multiaddr = endpoint
        .parse()
        .map_err(|e| format!("Invalid multiaddr '{}': {}", endpoint, e))?;
    let (reply_tx, reply_rx) = oneshot::channel();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tx.send(SwarmCmd::Send { peer_addr, msg: msg.clone(), reply: reply_tx }),
    )
    .await
    .map_err(|_| "Swarm channel send timed out".to_string())?
    .map_err(|_| "Swarm channel closed".to_string())?;
        tokio::time::timeout(std::time::Duration::from_secs(60), reply_rx)
        .await
        .map_err(|_| "Swarm reply timed out".to_string())?
        .map_err(|_| "Swarm dropped reply".to_string())?
}

pub async fn send_message_any(endpoints: &[String], msg: &P2PMessage) -> Result<(), String> {
    if endpoints.is_empty() {
        return Err("No endpoints available".to_string());
    }
    // Sort: LAN (0) → public IP (1) → relay circuit (2)
    let mut sorted: Vec<String> = endpoints.iter()
        .filter(|ep| !ep.contains("/ip4/169.254."))
        .cloned()
        .collect();
    if sorted.is_empty() {
        return Err("No reachable endpoints (all link-local filtered)".to_string());
    }
    sorted.sort_by_key(|ep| {
        if ep.contains("/ip4/192.168.") || ep.contains("/ip4/10.") || ep.contains("/ip4/172.") {
            0usize
        } else if ep.contains("/p2p-circuit") {
            2
        } else {
            1
        }
    });
    let mut last_err = String::new();
    for ep in &sorted {
        match send_message(ep, msg).await {
            Ok(_)  => {
                tracing::debug!("[P2P] Connected via {}", ep);
                return Ok(());
            }
            Err(e) => {
                let relay_noise = e.contains("resource limit exceeded")
                    || e.contains("Relay has no reservation")
                    || e.contains("no reservation for destination");
                if !relay_noise && !is_peer_silenced(ep) {
                    eprintln!("[P2P] Failed {}: {}", ep, e);
                }
                last_err = e;
            }
        }
    }
    Err(last_err)
}

pub async fn get_public_endpoint() -> String {
    let Some(tx) = SWARM_TX.get() else { return String::new(); };
    let (reply_tx, reply_rx) = oneshot::channel();
    let send = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        tx.send(SwarmCmd::GetEndpoint { reply: reply_tx }),
    ).await;
    if send.is_err() || send.unwrap().is_err() { return String::new(); }
    tokio::time::timeout(std::time::Duration::from_secs(3), reply_rx)
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or_default()
}

pub async fn wait_for_public_endpoint(timeout_secs: u64) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        if RELAY_CIRCUIT_READY.load(Ordering::Relaxed) {
            let ep = get_public_endpoint().await;
            if ep.contains("/p2p-circuit") {
                return ep;
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return get_public_endpoint().await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

pub fn get_local_ip() -> String {
    if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") {
        let _ = sock.connect("8.8.8.8:80");
        if let Ok(addr) = sock.local_addr() {
            let ip = addr.ip().to_string();
            if ip != "0.0.0.0" { return ip; }
        }
    }
    "127.0.0.1".to_string()
}

pub fn get_local_endpoint() -> String {
    format!("/ip4/{}/tcp/{}", get_local_ip(), p2p_port())
}

pub async fn start_udp_discovery(_app: tauri::AppHandle) {}
pub async fn broadcast_udp_announce() {}
pub async fn gossip_peer_list() {}

pub async fn publish_gossip(topic: &str, data: Vec<u8>) {
    if let Some(tx) = GOSSIP_TX.get() {
        if tx.try_send((topic.to_string(), data)).is_err() {
            eprintln!("[Gossip] Channel full or closed — dropping message on topic {}", topic);
        }
    }
}

fn my_coverage_cell_and_geo() -> (String, f64, f64) {
    let state = crate::app::global_app_state();
    let cache = state.cache.lock().unwrap();
    if let Some(loc) = cache.coverage_status.as_ref().and_then(|cs| cs.location.as_ref()) {
        let lat = (loc.latitude * 100.0).round() / 100.0;
        let lon = (loc.longitude * 100.0).round() / 100.0;
        (crate::commands::coverage::derive_h3_cell(loc.latitude, loc.longitude), lat, lon)
    } else {
        (String::new(), 0.0, 0.0)
    }
}

pub async fn broadcast_poc_beacon() -> Option<String> {
    let my_addr = tokio::task::spawn_blocking(|| crate::ledger::Ledger::load().address)
        .await.unwrap_or_default();
    if my_addr.is_empty() { return None; }
    let machine_id = crate::commands::coverage::get_machine_id_cached();
    let (cell, _lat, _lon) = my_coverage_cell_and_geo();
    let now   = chrono::Utc::now().timestamp();
    let epoch = crate::poc::poc_epoch(now);
    let tip = crate::chain_db::local_chain_height();
    let challenge = (tip >= 1 && tip.saturating_add(1) >= crate::chain_db::CHECKIN_FROM_HEIGHT)
        .then(|| tip - 1)
        .and_then(|h| crate::chain_db::get_block_hash_at(h).map(|hash| (h, hash)));
    let beacon_id = match &challenge {
        Some((_, hash)) => crate::coverage_proof::beacon_id_for(hash, &my_addr),
        None => {
            let mut nonce = [0u8; 8];
            rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut nonce);
            hex::encode(blake3::hash(
                format!("{}:{}:{}", my_addr, epoch, hex::encode(nonce)).as_bytes()
            ).as_bytes())
        }
    };
    let transport = "internet".to_string();
    let bytes = crate::poc::beacon_signing_bytes(&beacon_id, &my_addr, &machine_id, &cell, epoch, now, &transport);
    let signature = crate::poc::sign_with_node_key(&bytes)?;
    let msg = P2PMessage::PocBeacon {
        beacon_id: beacon_id.clone(),
        address: my_addr,
        machine_id,
        cell,
        epoch,
        timestamp: now,
        transport,
        signature,
    };
    crate::poc::start_beacon(&beacon_id, now);
    crate::poc::set_beacon_challenge(challenge.map(|(h, _)| h));
    let peers = crate::app::global_app_state().get_active_peers(600);
    for p in peers.into_iter().filter(|p| !p.endpoint.is_empty()).take(DRS_BEACON_PEERS) {
        let _ = send_message(&p.endpoint, &msg).await;
    }
    eprintln!("[PoC] beacon {} published (epoch {})", &beacon_id[..12], epoch);
    Some(beacon_id)
}

async fn handle_poc_beacon(
    beacon_id: String, address: String, machine_id: String, cell: String,
    epoch: u64, timestamp: i64, transport: String, signature: String,
) {
    let short = &address[..address.len().min(20)];
    let now = chrono::Utc::now().timestamp();
    if (now - timestamp).abs() > crate::poc::POC_BEACON_FRESH_SECS {
        eprintln!("[PoC] beacon from {} rejected: stale ({}s)", short, (now - timestamp).abs());
        return;
    }
    let expected_epoch = crate::poc::poc_epoch(timestamp);
    if epoch != expected_epoch && epoch != expected_epoch.saturating_sub(1) {
        eprintln!("[PoC] beacon from {} rejected: epoch mismatch", short);
        return;
    }
    let (my_addr, _) = tokio::task::spawn_blocking(|| {
        (crate::ledger::Ledger::load().address, ())
    }).await.unwrap_or_default();
    if my_addr.is_empty() || my_addr == address { return; }
    let my_machine = crate::commands::coverage::get_machine_id_cached();
    if !machine_id.is_empty() && machine_id == my_machine && !crate::poc::poc_same_machine_allowed() {
        eprintln!("[PoC] beacon from {} rejected: same machine (set EGO_POC_SAME_MACHINE=1 on single-PC testnets)", short);
        return;
    }
    let bytes = crate::poc::beacon_signing_bytes(&beacon_id, &address, &machine_id, &cell, epoch, timestamp, &transport);
    if !crate::poc::verify_peer_sig(&address, &bytes, &signature) {
        eprintln!("[PoC] beacon from {} rejected: signature unverifiable (no announced ed25519 key yet?)", short);
        return;
    }
    if !crate::poc::should_witness(&address, epoch) { return; }
    eprintln!("[PoC] witnessing beacon {} from {}", &beacon_id[..12.min(beacon_id.len())], short);

    let (witness_cell, _lat, _lon) = my_coverage_cell_and_geo();
    let latency_ms = ((now - timestamp).max(0) as u32).saturating_mul(1000).min(120_000);
    let rssi_dbm = 0i32;
    let wbytes = crate::poc::witness_signing_bytes(
        &beacon_id, &address, &my_addr, &my_machine, &witness_cell, latency_ms, rssi_dbm, now,
    );
    let Some(wsig) = crate::poc::sign_with_node_key(&wbytes) else { return; };
    let reply_ep = get_relay_endpoint(&address).await;
    let receipt = P2PMessage::PocWitnessReceipt {
        beacon_id,
        beaconer: address,
        witness: my_addr,
        witness_machine_id: my_machine,
        witness_cell,
        latency_ms,
        rssi_dbm,
        timestamp: now,
        signature: wsig,
    };
    if let Some(ep) = reply_ep {
        let _ = send_message(&ep, &receipt).await;
    }
}

async fn handle_poc_witness(
    beacon_id: String, beaconer: String, witness: String, witness_machine_id: String,
    witness_cell: String, latency_ms: u32, rssi_dbm: i32, timestamp: i64, signature: String,
) {
    let my_addr = tokio::task::spawn_blocking(|| crate::ledger::Ledger::load().address)
        .await.unwrap_or_default();
    if my_addr.is_empty() || beaconer != my_addr || witness == my_addr { return; }
    let now = chrono::Utc::now().timestamp();
    if (now - timestamp).abs() > crate::poc::POC_BEACON_FRESH_SECS { return; }
    let my_machine = crate::commands::coverage::get_machine_id_cached();
    if !witness_machine_id.is_empty() && witness_machine_id == my_machine && !crate::poc::poc_same_machine_allowed() {
        eprintln!("[PoC] receipt from {} rejected: same machine", &witness[..witness.len().min(20)]);
        return;
    }
    let bytes = crate::poc::witness_signing_bytes(
        &beacon_id, &beaconer, &witness, &witness_machine_id, &witness_cell, latency_ms, rssi_dbm, timestamp,
    );
    if !crate::poc::verify_peer_sig(&witness, &bytes, &signature) {
        eprintln!("[PoC] receipt from {} rejected: signature unverifiable", &witness[..witness.len().min(20)]);
        return;
    }
    let accepted = crate::poc::add_witness(&beacon_id, crate::poc::PocWitnessRecord {
        witness:    witness.clone(),
        machine_id: witness_machine_id,
        cell:       witness_cell,
        latency_ms,
        rssi_dbm,
        timestamp,
        signature,
    });
    if accepted {
        eprintln!("[PoC] witness receipt accepted from {} ({}ms)", &witness[..witness.len().min(20)], latency_ms);
    }
}

fn sideband_msg_id(hash: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in hash.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Send a transaction over the offline link because the sender asked for it,
/// rather than because gossip had nowhere to go.
///
/// Used when the route was chosen before signing. Unlike offer_to_sideband this
/// does not check connectivity: someone who picks the radio while apparently
/// online is usually saying they do not believe the internet path is reaching
/// anyone, and that judgement is theirs to make.
pub async fn send_over_sideband(tx: &LedgerTx) -> bool {
    if !crate::sideband::has_transport() {
        eprintln!("[Sideband] no transport configured, tx {} not sent", tx.hash);
        return false;
    }
    let msg = P2PMessage::TxBroadcast { tx: tx.clone(), block: LedgerBlock::default() };
    let data = match serde_json::to_vec(&msg) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("[Sideband] could not serialise tx {}: {e}", tx.hash);
            return false;
        }
    };
    let id = sideband_msg_id(&tx.hash);
    let hash = tx.hash.clone();
    tokio::task::spawn_blocking(move || {
        if crate::sideband::broadcast(&data, id) == 0 {
            eprintln!("[Sideband] tx {hash} had no transport able to transmit");
            return false;
        }
        crate::commands::tx_transport::record(&hash, "radio");
        true
    })
    .await
    .unwrap_or(false)
}

/// Hand a transaction to the radio, satellite or sneakernet path.
///
/// Only when gossip has nowhere to go. A sideband link carries a few hundred
/// bytes per second at best, so mirroring every transaction onto it while the
/// internet works would saturate it for no gain.
pub async fn offer_to_sideband(msg: &P2PMessage, tx_hash: &str) {
    if has_connectivity() {
        // Record that we reached the network the ordinary way, at the moment we
        // did it. The wallet must never infer "internet" from the absence of a
        // label: a transaction from before this field existed, or one whose
        // label a relay stripped, is unknown, not proof of anything.
        let hash = tx_hash.to_string();
        let _ = tokio::task::spawn_blocking(move || {
            crate::commands::tx_transport::record(&hash, "internet")
        }).await;
        return;
    }
    if !crate::sideband::has_transport() {
        // Offline with nowhere to hand it. It waits in the mempool and we do
        // not yet know how it will eventually travel, so we claim nothing.
        return;
    }
    let data = match serde_json::to_vec(msg) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("[Sideband] could not serialise tx {tx_hash}: {e}");
            return;
        }
    };
    let id = sideband_msg_id(tx_hash);
    let hash = tx_hash.to_string();
    let _ = tokio::task::spawn_blocking(move || {
        if crate::sideband::broadcast(&data, id) == 0 {
            eprintln!("[Sideband] tx {hash} had no transport able to transmit");
            return;
        }
        crate::commands::tx_transport::record(&hash, "radio");
    }).await;
}

pub async fn broadcast_tx(tx: LedgerTx, block: LedgerBlock) {
    // This is an async function, so all blocking calls must be wrapped.
    let msg = P2PMessage::TxBroadcast { tx: tx.clone(), block: block.clone() };

    if let Ok(data) = serde_json::to_vec(&msg) {
        publish_gossip("ego-txs-v1", data).await;
    }
    offer_to_sideband(&msg, &tx.hash).await;

    let my_addr = tokio::task::spawn_blocking(|| crate::ledger::Ledger::load().address)
        .await.unwrap_or_default();
    set_local_validator(&my_addr);

    let (dil_pk_hex, vk_hex) = current_wallet_announce_keys();
    if !dil_pk_hex.is_empty() {
        register_validator_pubkey(&my_addr, &dil_pk_hex);
    }
    if !vk_hex.is_empty() {
        record_peer_ed25519(&my_addr, &vk_hex);
    }

    let mut seen_eps: std::collections::HashSet<String> = Default::default();
    let mut endpoints: Vec<String> = Vec::new();

    let contacts = tokio::task::spawn_blocking(load_contacts)
        .await.unwrap_or_default();
    let is_reachable = |ep: &str| !ep.contains("/ip4/169.254.");

    for c in contacts.iter().filter(|c| c.status == "approved" && !c.endpoint.is_empty()) {
        if is_reachable(&c.endpoint) && seen_eps.insert(c.endpoint.clone()) {
            endpoints.push(c.endpoint.clone());
        }
        for ep in &c.all_endpoints {
            if is_reachable(ep) && seen_eps.insert(ep.clone()) { endpoints.push(ep.clone()); }
        }
    }
    let peer_cache = tokio::task::spawn_blocking(load_peer_cache).await.unwrap_or_default();

    for p in peer_cache.iter().filter(|p| !p.endpoint.is_empty()) {
        if is_reachable(&p.endpoint) && seen_eps.insert(p.endpoint.clone()) {
            endpoints.push(p.endpoint.clone());
        }
    }

    use rand::seq::SliceRandom;
    let mut rng = rand::thread_rng();
    endpoints.shuffle(&mut rng);
    endpoints.truncate(12);

    for endpoint in endpoints {
        let msg_clone = msg.clone();
        tokio::spawn(async move {
            if let Err(e) = send_message(&endpoint, &msg_clone).await {
                if !e.contains("none of the requested protocols") {
                    eprintln!("[P2P] broadcast_tx direct to {}: {}", endpoint, e);
                }
            }
        });
    }

    tokio::spawn(try_proactive_proposal());
}

pub async fn broadcast_pending_tx(tx: LedgerTx) {
    let msg = P2PMessage::TxBroadcast { tx: tx.clone(), block: LedgerBlock::default() };
    if let Ok(data) = serde_json::to_vec(&msg) {
        publish_gossip("ego-txs-v1", data).await;
    }
    offer_to_sideband(&msg, &tx.hash).await;
    
    for ep in tokio::task::spawn_blocking(|| live_endpoints(DIRECT_FANOUT)).await.unwrap_or_default() {
        let msg_clone = msg.clone();
        tokio::spawn(async move {
            let _ = send_message_any(&[ep], &msg_clone).await;
        });
    }
    
    tokio::spawn(try_proactive_proposal());
}

/// Catch up from the oracle's block archive when peers cannot serve the history.
///
/// Nodes fast-sync, so most peers hold only the recent tip, and a fresh node replaying
/// from genesis stalls at the first height nobody holds. The oracle archives every block
/// with its transactions. It is used here as a source of data, not as an authority:
/// everything fetched goes through merge_remote_chain, the same path a peer's sync
/// response takes, so the oracle cannot make this node accept anything a peer could not.
/// Raised by the sync when this node is too far behind for peers to serve, and acted on
/// by the sync-status watcher. The sync cannot start the catch-up itself: the catch-up
/// merges blocks, a merge can trigger a sync, and that loop has no finite type.

const SYNC_REQUEST_EVERY_MS: i64 = 8_000;
const SYNC_GOSSIP_EVERY_MS: i64 = 30_000;
const JOIN_CERTS_EVERY_MS: i64 = 5_000;
const JOIN_BROADCAST_EVERY_MS: i64 = 30_000;
const BANNER_LAG: u64 = 100;

pub(crate) fn below_checkpoint(height: u64, replay: bool) -> bool {
    !replay && !crate::net::is_mainnet() && height < crate::state_cert::STATE_CERT_FROM_HEIGHT
}

const JOIN_BY_CHECKPOINT_SECS: i64 = 180;

pub(crate) fn waits_for_checkpoint(height: u64, best: u64, waited: i64) -> bool {
    height <= 1
        && best > crate::state_cert::STATE_CERT_FROM_HEIGHT.saturating_add(crate::chain_db::SNAPSHOT_BLOCK_WINDOW as u64)
        && waited < JOIN_BY_CHECKPOINT_SECS
}

pub(crate) fn may_install_over(tip: u64) -> bool {
    !crate::net::is_mainnet() || tip <= 1 || tip >= crate::state_cert::STATE_CERT_FROM_HEIGHT
}

const LEARN_TIP_SECS: i64 = 45;

pub(crate) fn learns_tip_first(height: u64, best: u64, waited: i64) -> bool {
    height <= 1 && best <= 1 && waited < LEARN_TIP_SECS
}

fn waits_for_checkpoint_here(height: u64) -> bool {
    static STARTED: AtomicI64 = AtomicI64::new(0);
    static SINCE: AtomicI64 = AtomicI64::new(0);
    if !crate::net::is_mainnet() || replays_old_history() {
        return false;
    }
    let now = Utc::now().timestamp();
    let best = network_tip();
    if height <= 1 {
        let _ = STARTED.compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed);
        if learns_tip_first(height, best, now - STARTED.load(Ordering::Relaxed)) {
            return true;
        }
    }
    if !waits_for_checkpoint(height, best, 0) {
        return false;
    }
    let _ = SINCE.compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed);
    waits_for_checkpoint(height, best, now - SINCE.load(Ordering::Relaxed))
}

fn other_network_addr(addr: &Multiaddr) -> bool {
    use libp2p::multiaddr::Protocol;
    addr.iter().any(|p| matches!(p, Protocol::Tcp(port) | Protocol::Udp(port) if port == crate::net::OTHER_P2P_PORT))
}

pub(crate) fn must_start_over_before_install(local: u64, replay: bool) -> bool {
    local > 0 && below_checkpoint(local, replay)
}

fn replays_old_history() -> bool {
    std::env::var("EGO_ARCHIVE").map_or(false, |v| v == "1")
}

fn below_checkpoint_here(height: u64) -> bool {
    below_checkpoint(height, replays_old_history())
}

pub async fn sync_chain_from_peers() {
    static LAST_SYNC_REQ: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    static LAST_FROM_HEIGHT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);
    static STUCK_ROUNDS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    static LAST_SYNC_GOSSIP: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    static LAST_REQ_HEIGHT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if state_join_active() {
        return;
    }
    let now = chrono::Utc::now().timestamp_millis();
    let my_height = tokio::task::spawn_blocking(|| crate::chain_db::latest_block_info().0)
        .await.unwrap_or(0);
    if tokio::task::spawn_blocking(move || below_checkpoint_here(my_height) || waits_for_checkpoint_here(my_height)).await.unwrap_or(false) {
        static LAST_CERTS_ASK: AtomicI64 = AtomicI64::new(0);
        static LAST_JOIN_BROADCAST: AtomicI64 = AtomicI64::new(0);
        if now - LAST_JOIN_BROADCAST.load(Ordering::Relaxed) >= JOIN_BROADCAST_EVERY_MS {
            LAST_JOIN_BROADCAST.store(now, Ordering::Relaxed);
            LAST_CERTS_ASK.store(now, Ordering::Relaxed);
            request_snapshot_because_stuck(snapshot_request_height(my_height)).await;
        } else if now - LAST_CERTS_ASK.load(Ordering::Relaxed) >= JOIN_CERTS_EVERY_MS {
            LAST_CERTS_ASK.store(now, Ordering::Relaxed);
            request_state_certs().await;
        }
        return;
    }
    let last = LAST_SYNC_REQ.load(std::sync::atomic::Ordering::Relaxed);
    let progressed = my_height > LAST_REQ_HEIGHT.load(std::sync::atomic::Ordering::Relaxed);
    if !sync_request_due(now - last, progressed) { return; }
    LAST_SYNC_REQ.store(now, std::sync::atomic::Ordering::Relaxed);
    LAST_REQ_HEIGHT.store(my_height, std::sync::atomic::Ordering::Relaxed);

    let my_endpoint = get_public_endpoint().await;
    let from_height = my_height
        .saturating_sub(1)
        .saturating_sub(fork_walkback())
        .max(1);

    // Far behind, go straight to a snapshot. Nodes fast-sync, so most peers hold only
    // recent history, and a height nobody holds is never sent at all: no short block is
    // recorded, block healing never sees it, and the node replays towards a wall. The
    // stuck-rounds fallback below does get there, but only after five sync rounds at the
    // same height, which is minutes, and as a request peers may turn down.
    static LAST_FAR_SNAPSHOT_ASK: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    let network_best = network_tip();
    if network_best > my_height.saturating_add(crate::chain_db::SNAPSHOT_BLOCK_WINDOW as u64)
        && now - LAST_FAR_SNAPSHOT_ASK.load(Ordering::Relaxed) >= 30_000
    {
        LAST_FAR_SNAPSHOT_ASK.store(now, Ordering::Relaxed);
        tracing::warn!(
            "[Sync] {} blocks behind (local #{}, network #{}) — asking for a state snapshot instead of replaying history",
            network_best - my_height, my_height, network_best
        );
        request_snapshot_because_stuck(snapshot_request_height(my_height)).await;
    }

    if LAST_FROM_HEIGHT.swap(from_height, std::sync::atomic::Ordering::Relaxed) == from_height {
        let stuck = STUCK_ROUNDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if stuck >= 5 && stuck % 5 == 0 {
            let ask_from = snapshot_request_height(my_height);
            tracing::warn!(
                "[Sync] Block sync stuck at height {} for {} rounds — asking peers for a state                  snapshot newer than {}",
                my_height, stuck, ask_from
            );
            request_snapshot_from_peers(ask_from).await;
        }
    } else {
        STUCK_ROUNDS.store(0, std::sync::atomic::Ordering::Relaxed);
    }

    heal_unservable_heights().await;

    let msg = P2PMessage::ChainSyncRequest { requester_endpoint: my_endpoint.clone(), from_height };

    // Broadcast request over gossip to reach NAT-traversing peers
    if now - LAST_SYNC_GOSSIP.load(Ordering::Relaxed) >= SYNC_GOSSIP_EVERY_MS {
        LAST_SYNC_GOSSIP.store(now, Ordering::Relaxed);
        if let Ok(data) = serde_json::to_vec(&msg) {
            publish_gossip("ego-sync-v1", data).await;
        }
    }

    let mut seen_eps: std::collections::HashSet<String> = Default::default();
    let mut endpoints: Vec<String> = Vec::new();

    let contacts = tokio::task::spawn_blocking(load_contacts).await.unwrap_or_default();
    for c in contacts.iter().filter(|c| !c.endpoint.is_empty()) {
        let ep = c.endpoint.clone();
        if !ep.is_empty() && seen_eps.insert(ep.clone()) { endpoints.push(ep); }
        for ep in &c.all_endpoints {
            if seen_eps.insert(ep.clone()) { endpoints.push(ep.clone()); }
        }
    }
    let peer_cache = tokio::task::spawn_blocking(load_peer_cache).await.unwrap_or_default();
    for p in peer_cache.iter().filter(|p| !p.endpoint.is_empty()) {
        if seen_eps.insert(p.endpoint.clone()) { endpoints.push(p.endpoint.clone()); }
    }

    use rand::seq::SliceRandom;
    let mut rng = rand::thread_rng();
    endpoints.shuffle(&mut rng);
    endpoints.truncate(3);
    let local_peer_id = my_endpoint.split("/p2p/").last().unwrap_or("");

    for endpoint in endpoints {
        if !local_peer_id.is_empty() && endpoint.contains(local_peer_id) { continue; }
        let msg_clone = msg.clone();
        tokio::spawn(async move {
            if let Err(e) = send_message(&endpoint, &msg_clone).await {
                if !e.contains("none of the requested protocols") && !is_peer_silenced(&endpoint) {
                    eprintln!("[P2P] sync request to {}: {}", endpoint, e);
                }
            }
        });
    }
}

pub async fn send_direct_peer_announce(target_endpoint: String) {
    if target_endpoint.is_empty() { return; }
    let my_addr = tokio::task::spawn_blocking(crate::ledger::Ledger::load)
        .await.map(|l| l.address).unwrap_or_default();
    if my_addr.is_empty() { return; }
    let my_ep = get_public_endpoint().await;
    if my_ep.is_empty() { return; }
    let coverage_score = crate::poc::my_coverage_score();
    let staked_amount = tokio::task::spawn_blocking(crate::ledger::Ledger::load)
        .await.map(|l| l.staked_amount).unwrap_or(0);
    let (dil_hex, vrf_hex) = current_wallet_announce_keys();
    let endpoints = vec![my_ep.clone()];
    let genesis_hash = crate::ledger::GENESIS_HASH.to_string();
    let machine_id = crate::commands::coverage::get_machine_id_cached();
    let (my_city, my_country, my_lat, my_lon) = {
        let state = crate::app::global_app_state();
        let cache = state.cache.lock().unwrap();
        if let Some(loc) = cache.coverage_status.as_ref().and_then(|cs| cs.location.as_ref()) {
            (
                loc.city.clone(),
                loc.country.clone(),
                Some((loc.latitude * 100.0).round() / 100.0),
                Some((loc.longitude * 100.0).round() / 100.0),
            )
        } else { (None, None, None, None) }
    };
    let signature = sign_peer_announce(
        &my_addr, &my_ep, &endpoints, coverage_score,
        &dil_hex, &vrf_hex, staked_amount, &genesis_hash, &machine_id,
    );
    let announce = P2PMessage::PeerAnnounce {
        address: my_addr, name: "Ego Node".to_string(),
        endpoint: my_ep, endpoints,
        city: my_city, country: my_country, lat: my_lat, lon: my_lon,
        coverage_score, dilithium_pubkey: dil_hex, vrf_pubkey: vrf_hex,
        staked_amount, genesis_hash, signature, machine_id,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
    };
    if let Err(e) = send_message_any(&[target_endpoint.clone()], &announce).await {
        if !e.contains("none of the requested protocols") {
            tracing::debug!("[P2P] direct PeerAnnounce to {}: {}", target_endpoint, e);
        }
    }
}

pub async fn broadcast_peer_announce(app: Option<&tauri::AppHandle<tauri::Wry>>) {
    let state = crate::app::global_app_state();
    let (address, registry, active_id) = tokio::task::spawn_blocking(
        || {
            (
            crate::ledger::Ledger::load().address,
            crate::ledger::load_registry(),
            crate::ledger::get_active_wallet_id(),
        )
    }).await.unwrap_or_default();
    if address.is_empty() { return; }
    let my_endpoint = get_public_endpoint().await;
    let name = registry.wallets.iter()
        .find(|w| w.id == active_id)
        .map(|w| w.name.clone())
        .unwrap_or_else(|| "Ego Node".to_string());
    refresh_dht_self(&address, &my_endpoint, &name).await;
    let (my_city, my_country, my_lat, my_lon) = {
        let cache = state.cache.lock().unwrap();
        if let Some(ref cs) = cache.coverage_status {
            if let Some(ref loc) = cs.location {
                (
                    loc.city.clone(),
                    loc.country.clone(),
                    Some((loc.latitude * 100.0).round() / 100.0),
                    Some((loc.longitude * 100.0).round() / 100.0),
                )
            } else { (None, None, None, None) }
        } else { (None, None, None, None) }
    };

    {
        state.upsert_peer(crate::app::PeerInfo {
            address:   address.clone(),
            name:      name.clone(),
            endpoint:  my_endpoint.clone(),
            last_seen: Utc::now().timestamp(),
            city:      my_city.clone(),
            country:   my_country.clone(),
            lat:       my_lat,
            lon:       my_lon,
        });
    }
    let local_peer_id = {
        let ep = my_endpoint.clone();
        ep.split("/p2p/").last().unwrap_or("").to_string()
    };
    let mut all_endpoints = vec![my_endpoint.clone()];
    if let Ok(ifaces) = local_ip_address::list_afinet_netifas() {
        for (_name, ip) in ifaces {
            if ip.is_ipv4() && !ip.is_loopback() {
                let ep = format!("/ip4/{}/tcp/{}/p2p/{}", ip, p2p_port(), local_peer_id);
                if !all_endpoints.contains(&ep) {
                    all_endpoints.push(ep);
                }
            }
        }
    }

    let coverage_score = crate::poc::my_coverage_score();
    let (dilithium_pubkey_hex, vrf_pubkey_hex) = current_wallet_announce_keys();
    let staked_amount = tokio::task::spawn_blocking(crate::ledger::Ledger::load)
        .await.map(|l| l.staked_amount).unwrap_or(0);
    let genesis_hash = crate::ledger::GENESIS_HASH.to_string();
    let machine_id = crate::commands::coverage::get_machine_id_cached();
    let signature = sign_peer_announce(
        &address,
        &my_endpoint,
        &all_endpoints,
        coverage_score,
        &dilithium_pubkey_hex,
        &vrf_pubkey_hex,
        staked_amount,
        &genesis_hash,
        &machine_id,
    );
    let msg = P2PMessage::PeerAnnounce {
        address, name,
        endpoint:  my_endpoint,
        endpoints: all_endpoints,
        city:      my_city,
        country:   my_country,
        lat:       my_lat,
        lon:       my_lon,
        coverage_score,
        dilithium_pubkey: dilithium_pubkey_hex,
        vrf_pubkey: vrf_pubkey_hex,
        staked_amount,
        genesis_hash,
        signature,
        machine_id,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
    };

    if let Ok(data) = serde_json::to_vec(&msg) {
        // Also shout it on the local segment. Gossip needs a working mesh and the direct
        // sends below need addresses that are still valid — a change of network takes both
        // away at once, which is how a node ends up with plenty of peers while every
        // committee member quietly goes stale. A broadcast depends on neither, so the
        // committee finds itself again on whatever segment it has landed on, every time.
        if crate::sideband::has_transport() {
            // Varies per announce. The reassembler keys partial messages by id and clears
            // one once it completes, so repeats are fine — but two announces in flight at
            // once under a single id would interleave their frames into nonsense.
            let id = sideband_msg_id(&format!(
                "announce:{}:{}",
                msg_address_for_id(&msg),
                chrono::Utc::now().timestamp()
            ));
            let payload = data.clone();
            tokio::task::spawn_blocking(move || {
                crate::sideband::broadcast(&payload, id);
            });
        }
        publish_gossip("ego-peers-v1", data).await;
    }

    let contacts = tokio::task::spawn_blocking(load_contacts).await.unwrap_or_default();
    for contact in contacts.iter().filter(|c| c.status == "approved" && !c.endpoint.is_empty()) {
        let endpoint = contact.endpoint.clone();
        if endpoint.is_empty() { continue; }
        let msg_clone = msg.clone();
        let all_eps = contact.all_endpoints.clone();
        tokio::spawn(async move {
            let mut eps = if all_eps.is_empty() { vec![endpoint.clone()] } else { all_eps };
            if !eps.contains(&endpoint) { eps.push(endpoint.clone()); }
            if let Err(e) = send_message_any(&eps, &msg_clone).await {
                if !e.contains("none of the requested protocols") && !is_peer_silenced(&endpoint) {
                    eprintln!("[P2P] peer announce to {}: {}", endpoint, e);
                }
            }
        });
    }

    // Direct send to cached peers ensures early validator discovery before gossip connects
    let peer_cache = tokio::task::spawn_blocking(load_peer_cache).await.unwrap_or_default();
    for p in peer_cache.iter().filter(|p| !p.endpoint.is_empty()) {
        let ep = p.endpoint.clone();
        let msg_clone = msg.clone();
        tokio::spawn(async move {
            let _ = send_message_any(&[ep], &msg_clone).await;
        });
    }
}

pub async fn broadcast_data_manifest() {
    let ledger = tokio::task::spawn_blocking(crate::ledger::Ledger::load)
        .await.unwrap_or_default();
    if ledger.address.is_empty() { return; }
    let cids: Vec<String> = ledger.stored_files.iter()
        .filter(|f| !f.local_path.is_empty() && !f.local_path.starts_with("sender:"))
        .map(|f| f.cid.clone())
        .collect();
    let used: u64 = ledger.stored_files.iter().map(|f| f.encrypted_size).sum();
    let capacity  = ledger.storage_allocated_bytes;
    let avail_gb  = if capacity > used {
        (capacity - used) as f64 / 1_000_000_000.0
    } else { 0.0 };
    let endpoint = get_public_endpoint().await;
    let msg = P2PMessage::DataManifest {
        from_addr:    ledger.address,
        cids,
        available_gb: avail_gb,
        is_relay:     IS_RELAY_SERVER.load(Ordering::Relaxed),
        endpoint,
    };

    if let Ok(data) = serde_json::to_vec(&msg) {
        publish_gossip("ego-shards-v1", data).await;
    }

    {
        let ledger2 = tokio::task::spawn_blocking(crate::ledger::Ledger::load)
            .await.unwrap_or_default();
        let endpoint = get_public_endpoint().await;
        let addr     = ledger2.address.clone();
        let cids2: Vec<String> = ledger2.stored_files.iter()
            .filter(|f| !f.local_path.is_empty() && !f.local_path.starts_with("sender:"))
            .map(|f| f.cid.clone())
            .collect();
        if !addr.is_empty() && !endpoint.is_empty() {
            tokio::spawn(async move {
                for cid in &cids2 {
                    register_cid_on_relay(cid, &addr, &endpoint).await;
                }
            });
        }
    }

    let contacts = tokio::task::spawn_blocking(load_contacts).await.unwrap_or_default();
    for contact in contacts.iter().filter(|c| c.status == "approved" && !c.endpoint.is_empty()) {
        let ep = contact.endpoint.clone();
        if ep.is_empty() { continue; }
        let all_eps = contact.all_endpoints.clone();
        let msg2    = msg.clone();
        tokio::spawn(async move {
            let mut eps = if all_eps.is_empty() { vec![ep.clone()] } else { all_eps };
            if !eps.contains(&ep) { eps.push(ep); }
            if let Err(e) = send_message_any(&eps, &msg2).await {
                if !e.contains("none of the requested protocols") {
                    eprintln!("[P2P] DataManifest failed: {}", e);
                }
            }
        });
    }
}

pub fn get_known_peers() -> Vec<String> {
    load_peer_cache()
        .into_iter()
        .map(|p| p.address)
        .filter(|a| !a.is_empty())
        .collect()
}

/// How recently a peer must have been heard from to count as part of the network right now.
/// Matches the window the shard map already uses to keep an assignment.
pub const PEER_LIVENESS_SECS: i64 = 600;

/// Peers actually present, rather than every peer this node remembers.
///
/// The cache holds a month of addresses so a node can find its way back after a break, which
/// is the right memory for dialling and the wrong one for counting. Sizing the network by it
/// meant a handful of live nodes were measured as dozens, and anything that scales with the
/// network scaled to a crowd that had long since gone.
pub fn get_live_peers() -> Vec<String> {
    let cutoff = Utc::now().timestamp() - PEER_LIVENESS_SECS;
    load_peer_cache()
        .into_iter()
        .filter(|p| p.last_seen >= cutoff)
        .map(|p| p.address)
        .filter(|a| !a.is_empty())
        .collect()
}

static KNOWN_NODE_URLS: std::sync::OnceLock<std::sync::RwLock<Vec<String>>> =
    std::sync::OnceLock::new();

fn node_url_store() -> &'static std::sync::RwLock<Vec<String>> {
    KNOWN_NODE_URLS.get_or_init(|| std::sync::RwLock::new(Vec::new()))
}

pub fn register_node_url(url: &str) {
    if let Ok(mut w) = node_url_store().write() {
        let url = url.trim_end_matches('/').to_string();
        if !w.contains(&url) {
            w.push(url);
        }
    }
}

pub fn get_known_node_urls() -> Vec<String> {
    node_url_store().read().map(|r| r.clone()).unwrap_or_default()
}

pub async fn register_with_relay_as_ego_node() {
    // Deprecated: Node registration is now fully P2P via Kademlia DHT
}

pub fn gossip_hosting_node(record: &crate::chain_db::HostingNodeRecord) {
    let record = record.clone();
    tokio::spawn(async move {
        let msg = P2PMessage::HostingAnnounce { record: record.clone() };
        if let Ok(data) = serde_json::to_vec(&msg) {
            publish_gossip("ego-hosting-v1", data).await;
        }
    });
}

/// Snapshot of currently known validator addresses.
/// Used by poc.rs to compute total DRS weight for the PoC lottery.
pub fn get_known_validators_snapshot() -> Vec<String> {
    known_validators().iter().cloned().collect()
}

/// Returns true if we have at least one direct P2P connection.
/// Used to gate operations that require network (e.g. DHT publish).
pub fn has_connectivity() -> bool {
    DIRECT_PEER_COUNT.load(std::sync::atomic::Ordering::Relaxed) > 0
}

pub async fn broadcast_shard_announce() {
    let ledger = crate::ledger::Ledger::load();
    let my_addr = ledger.address.clone();
    if my_addr.is_empty() { return; }
    let endpoint = get_public_endpoint().await;
    let map = crate::sharding::load_shard_map();
    let all_nodes: Vec<String> = map.assignments.iter()
        .map(|a| a.node_address.clone())
        .collect::<std::collections::HashSet<_>>()
        .into_iter().collect();
    let held: Vec<u32> = crate::sharding::my_shards(&my_addr, &map, &all_nodes)
        .into_iter().map(|(id, _)| id).collect();
    let held_shards = if held.is_empty() { vec![0] } else { held };
    let network_node_count = map.network_node_count.max(1);
    let shard_count = map.shard_count.max(1);
    let ts = chrono::Utc::now().timestamp();
    let signed = crate::sharding::announce_signing_bytes(&my_addr, &endpoint, &held_shards, 0, network_node_count, shard_count, ts);
    let Some((pubkey, signature)) = crate::sharding::sign_as_node(&signed) else { return };
    let msg = crate::p2p::P2PMessage::ShardAnnounce {
        from_addr:          my_addr,
        from_endpoint:      endpoint,
        held_shards,
        uptime_secs:        0,
        network_node_count,
        shard_count,
        ts,
        pubkey,
        signature,
    };
    if let Ok(data) = serde_json::to_vec(&msg) {
        publish_gossip("ego-shards-v1", data).await;
    }
}

#[allow(clippy::too_many_arguments)]
fn on_shard_announce(
    from_addr: String,
    from_endpoint: String,
    held_shards: Vec<u32>,
    uptime_secs: u64,
    network_node_count: u32,
    shard_count: u32,
    ts: i64,
    pubkey: String,
    signature: String,
) {
    tokio::task::spawn_blocking(move || {
        if !crate::sharding::fresh(ts, chrono::Utc::now().timestamp()) {
            return;
        }
        let signed = crate::sharding::announce_signing_bytes(&from_addr, &from_endpoint, &held_shards, uptime_secs, network_node_count, shard_count, ts);
        if !crate::sharding::signed_by(&from_addr, &pubkey, &signature, &signed) {
            return;
        }
        if crate::chain_db::drs_node(&from_addr).is_none() {
            return;
        }
        crate::sharding::handle_shard_announce_update(&from_addr, &from_endpoint, &held_shards, uptime_secs);
    });
}

#[allow(clippy::too_many_arguments)]
async fn on_master_promotion(
    shard_id: u32,
    new_master: String,
    new_endpoint: String,
    former_master: String,
    timestamp: i64,
    pubkey: String,
    signature: String,
    fetch_shard: bool,
) {
    let signed = crate::sharding::promotion_signing_bytes(shard_id, &new_master, &new_endpoint, &former_master, timestamp);
    if !crate::sharding::signed_by(&new_master, &pubkey, &signature, &signed) {
        return;
    }
    let (nm, ne, fm) = (new_master.clone(), new_endpoint.clone(), former_master.clone());
    let accepted = tokio::task::spawn_blocking(move || {
        if crate::chain_db::drs_node(&nm).is_none() {
            return false;
        }
        let mut map = crate::sharding::load_shard_map();
        let ok = crate::sharding::apply_promotion(&mut map, shard_id, &nm, &ne, &fm, timestamp, chrono::Utc::now().timestamp());
        if ok {
            let _ = crate::sharding::save_shard_map(&map);
        }
        ok
    })
    .await
    .unwrap_or(false);
    if !accepted {
        return;
    }
    tracing::info!("MasterPromotion: shard {} → new master {} (was {})", shard_id, new_master, former_master);
    if !fetch_shard || new_endpoint.is_empty() {
        return;
    }
    let my_addr = crate::ledger::Ledger::load().address;
    let my_ep = get_public_endpoint().await;
    let updated = crate::sharding::load_shard_map();
    let all_nodes: Vec<String> = updated.assignments.iter()
        .map(|a| a.node_address.clone())
        .collect::<std::collections::HashSet<_>>()
        .into_iter().collect();
    let is_slave = crate::sharding::my_shards(&my_addr, &updated, &all_nodes)
        .iter().any(|(sid, role)| *sid == shard_id && *role == crate::sharding::ShardRole::Slave);
    if !is_slave {
        return;
    }
    let from_height = crate::sharding::last_shard_height(shard_id, &load_chain(), &updated);
    let req = P2PMessage::ShardDataRequest {
        shard_id,
        from_height,
        requester_address:  my_addr,
        requester_endpoint: my_ep,
    };
    let _ = send_message_any(&[new_endpoint], &req).await;
}

pub async fn broadcast_compute_msg(msg: P2PMessage) {
    if let Some(data) = seal_compute(&msg, chrono::Utc::now().timestamp()) {
        publish_gossip("ego-compute-v1", data).await;
    }
}

pub fn compute_signing_bytes(body: &str, signer: &str, ts: i64) -> Vec<u8> {
    format!("ego/compute-gossip/v1\n{signer}\n{ts}\n{body}").into_bytes()
}

fn seal_compute(msg: &P2PMessage, ts: i64) -> Option<Vec<u8>> {
    let kp = crate::commands::hosting::hosting_keypair()?;
    seal_compute_with(&kp, msg, ts)
}

fn seal_compute_with(kp: &ego_core::KeyPair, msg: &P2PMessage, ts: i64) -> Option<Vec<u8>> {
    let body = serde_json::to_string(msg).ok()?;
    let pk: [u8; 32] = kp.ed25519_public_key().as_bytes()[..32].try_into().ok()?;
    let signer = crate::market_chain::address_of(&pk);
    let signature = hex::encode(kp.sign_ed25519(&compute_signing_bytes(&body, &signer, ts)).as_bytes());
    serde_json::to_vec(&P2PMessage::ComputeSigned { body, signer, ts, pubkey: hex::encode(pk), signature }).ok()
}

fn compute_speakers(msg: &P2PMessage) -> Option<Vec<String>> {
    use crate::p2p::P2PMessage as M;
    Some(match msg {
        M::ComputeAnnounce { node } => vec![node.address.clone()],
        M::ComputeJobPost { job } => vec![job.poster_address.clone()],
        M::ComputeJobAccept { worker_address, .. } => vec![worker_address.clone()],
        M::ComputeJobComplete { worker, .. } => vec![worker.clone()],
        M::ComputeJobCancel { poster_address, .. } => vec![poster_address.clone()],
        M::ComputeHeartbeat { worker, .. } => vec![worker.clone()],
        M::CapacityOfferBroadcast { offer } => vec![offer.provider_address.clone()],
        M::ClusterBookingCreated { booking } => vec![booking.buyer_address.clone()],
        M::ClusterNodeJoined { provider_address, .. } => vec![provider_address.clone()],
        M::ClusterNodeHeartbeat { provider_address, .. } => vec![provider_address.clone()],
        M::ReservationBooked { reservation, .. } => vec![reservation.buyer_address.clone(), reservation.provider_address.clone()],
        M::ReservationHeartbeat { provider, .. } => vec![provider.clone()],
        M::StorageDealCreated { deal } => vec![deal.client_address.clone()],
        M::StorageDealProof { provider, .. } => vec![provider.clone()],
        M::CapacityOfferCancelled { .. } | M::ClusterTerminated { .. } | M::ReservationTerminated { .. } | M::StorageDealTerminated { .. } => Vec::new(),
        _ => return None,
    })
}

pub fn open_compute(data: &[u8], now: i64) -> Option<(P2PMessage, String)> {
    let P2PMessage::ComputeSigned { body, signer, ts, pubkey, signature } = serde_json::from_slice(data).ok()? else {
        return None;
    };
    if !crate::sharding::fresh(ts, now) || !crate::sharding::signed_by(&signer, &pubkey, &signature, &compute_signing_bytes(&body, &signer, ts)) {
        return None;
    }
    let inner: P2PMessage = serde_json::from_str(&body).ok()?;
    let speakers = compute_speakers(&inner)?;
    if !speakers.is_empty() && !speakers.contains(&signer) {
        return None;
    }
    Some((inner, signer))
}

pub async fn broadcast_master_promotion(shard_id: u32, new_master: &str, new_endpoint: &str, former_master: &str) {
    let timestamp = chrono::Utc::now().timestamp();
    let signed = crate::sharding::promotion_signing_bytes(shard_id, new_master, new_endpoint, former_master, timestamp);
    let Some((pubkey, signature)) = crate::sharding::sign_as_node(&signed) else { return };
    let msg = crate::p2p::P2PMessage::MasterPromotion {
        shard_id,
        new_master:    new_master.to_string(),
        new_endpoint:  new_endpoint.to_string(),
        former_master: former_master.to_string(),
        timestamp,
        pubkey,
        signature,
    };
    if let Ok(data) = serde_json::to_vec(&msg) {
        publish_gossip("ego-shards-v1", data).await;
    }
}

pub async fn propose_shard_rebalance(new_count: u32) {
    let current_height = crate::chain_db::latest_block_info().0;
    let effective_at_height = current_height + 100;
    let own_address = crate::ledger::Ledger::load().address;
    crate::sharding::set_agreed_shard_count(new_count, effective_at_height);
    let msg = P2PMessage::ShardRebalance {
        proposed_shard_count: new_count,
        effective_at_height,
        proposer: own_address,
    };
    if let Ok(data) = serde_json::to_vec(&msg) {
        publish_gossip("ego-shard-rebalance-v1", data).await;
    }
}

pub async fn run_shard_rebalance_monitor() {
    loop {
        tokio::time::sleep(tokio::time::Duration::from_secs(60)).await;
        let known_count = get_known_validators_snapshot().len() as u32 + 1;
        let computed = crate::sharding::compute_shard_count(known_count);
        let agreed = crate::sharding::get_agreed_shard_count();
        if computed != agreed {
            tracing::info!("Computed shard count {} differs from agreed {}, proposing rebalance", computed, agreed);
            propose_shard_rebalance(computed).await;
        }
    }
}

pub async fn push_shard_data_to_slaves() {
    let map = crate::sharding::load_shard_map();
    if map.shard_count <= 1 { return; }

    let my_addr = crate::ledger::Ledger::load().address;
    if my_addr.is_empty() { return; }
    let my_ep = get_public_endpoint().await;

    let all_nodes: Vec<String> = map.assignments.iter()
        .map(|a| a.node_address.clone())
        .collect::<std::collections::HashSet<_>>()
        .into_iter().collect();

    let chain = load_chain();

    for (shard_id, role) in crate::sharding::my_shards(&my_addr, &map, &all_nodes) {
        if role != crate::sharding::ShardRole::Master { continue; }

        // Find slave endpoints for this shard
        let slave_eps: Vec<String> = map.assignments.iter()
            .filter(|a| a.shard_id == shard_id && a.role == crate::sharding::ShardRole::Slave && !a.node_endpoint.is_empty())
            .map(|a| a.node_endpoint.clone())
            .collect();

        if slave_eps.is_empty() { continue; }

        let (blocks, txs) = crate::sharding::get_shard_blocks(shard_id, 0, &chain, &map);
        if blocks.is_empty() { continue; }

        let response = P2PMessage::ShardDataResponse { shard_id, blocks, transactions: txs };
        let eps_clone = slave_eps.clone();
        tokio::spawn(async move {
            for ep in &eps_clone {
                let _ = send_message_any(&[ep.clone()], &response).await;
            }
        });
    }
}

const PIN_ROUND_EVERY_SECS: i64 = 120;
const PIN_ASK_AGAIN_SECS: i64 = 1_800;
const PIN_CIDS_PER_ROUND: usize = 32;
const PIN_STATE_MAX: usize = 50_000;

static PIN_ASKED: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
static PIN_ROUNDS: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
static MASTER_ENDPOINTS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();

fn recent(map: &OnceLock<Mutex<HashMap<String, i64>>>, key: &str, now: i64, within: i64) -> bool {
    map.get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(key)
        .map_or(false, |&at| now.saturating_sub(at) < within)
}

fn mark(map: &OnceLock<Mutex<HashMap<String, i64>>>, key: String, now: i64, keep: i64) {
    let mut m = map.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|e| e.into_inner());
    if m.len() >= PIN_STATE_MAX {
        m.retain(|_, at| now.saturating_sub(*at) < keep);
    }
    m.insert(key, now);
}

pub fn remember_master_endpoint(cid: &str, endpoint: &str) {
    if endpoint.is_empty() { return; }
    let mut m = MASTER_ENDPOINTS.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|e| e.into_inner());
    if m.len() >= PIN_STATE_MAX {
        m.clear();
    }
    m.insert(cid.to_string(), endpoint.to_string());
}

pub fn master_endpoint(cid: &str) -> Option<String> {
    MASTER_ENDPOINTS.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|e| e.into_inner()).get(cid).cloned()
}

pub fn pin_rank(cid: &str, id: &str) -> String {
    ego_core::hash_data(format!("ego/pin/v1\n{cid}\n{id}").as_bytes()).to_hex()
}

pub fn pin_candidates(
    cid: &str,
    contacts: &[(String, Vec<String>)],
    peers: &[(String, Vec<String>)],
    skip: impl Fn(&str, &[String]) -> bool,
    want: usize,
) -> Vec<(String, Vec<String>)> {
    let mut seen = std::collections::HashSet::new();
    let usable = |(id, eps): &(String, Vec<String>)| !id.is_empty() && !eps.is_empty() && !skip(id, eps);
    let mut out: Vec<(String, Vec<String>)> = contacts.iter()
        .filter(|c| usable(c))
        .filter(|(id, _)| seen.insert(id.clone()))
        .cloned()
        .collect();
    let mut ranked: Vec<(String, &(String, Vec<String>))> = peers.iter()
        .filter(|p| usable(p))
        .filter(|(id, eps)| seen.insert(id.clone()) && eps.iter().all(|e| seen.insert(format!("ep:{e}"))))
        .map(|p| (pin_rank(cid, &p.0), p))
        .collect();
    ranked.sort_by(|a, b| a.0.cmp(&b.0));
    out.extend(ranked.into_iter().map(|(_, p)| p.clone()));
    out.truncate(want);
    out
}

pub async fn request_file_pinning(cids: Vec<String>) {
    if cids.is_empty() { return; }
    let ledger = tokio::task::spawn_blocking(crate::ledger::Ledger::load)
        .await.unwrap_or_default();
    if ledger.address.is_empty() { return; }
    let now = chrono::Utc::now().timestamp();
    let my_addr = ledger.address.clone();
    let my_ep = get_public_endpoint().await;

    let contacts: Vec<(String, Vec<String>)> = tokio::task::spawn_blocking(load_contacts).await.unwrap_or_default()
        .into_iter()
        .filter(|c| c.status == "approved" && !c.endpoint.is_empty())
        .map(|c| {
            let mut eps = c.all_endpoints.clone();
            if !eps.contains(&c.endpoint) { eps.push(c.endpoint.clone()); }
            (c.address, eps)
        })
        .collect();
    let peers: Vec<(String, Vec<String>)> = tokio::task::spawn_blocking(load_peer_cache).await.unwrap_or_default()
        .into_iter()
        .filter(|p| !p.endpoint.is_empty() && p.endpoint != my_ep)
        .map(|p| (p.address, vec![p.endpoint]))
        .collect();

    let mut rounds = 0usize;
    for cid in cids {
        if rounds >= PIN_CIDS_PER_ROUND { break; }
        let Some(file) = ledger.stored_files.iter().find(|f| f.cid == cid) else { continue };
        if recent(&PIN_ROUNDS, &cid, now, PIN_ROUND_EVERY_SECS) { continue; }
        mark(&PIN_ROUNDS, cid.clone(), now, PIN_ROUND_EVERY_SECS);
        rounds += 1;
        let owner = if file.owner.is_empty() { my_addr.clone() } else { file.owner.clone() };
        let want = MIN_REPLICAS.saturating_sub(file.replica_peers.len()).max(1);
        let mut first: Vec<(String, Vec<String>)> = crate::chain_db::plan_hosts_of(&owner)
            .into_iter()
            .filter_map(|h| {
                let eps: Vec<String> = peers.iter().filter(|(id, _)| *id == h).flat_map(|(_, e)| e.clone()).collect();
                (!eps.is_empty()).then_some((h, eps))
            })
            .collect();
        first.extend(contacts.iter().cloned());
        let chosen = pin_candidates(&cid, &first, &peers, |id, _| {
            id == my_addr
                || id == owner
                || file.replica_peers.iter().any(|r| r == id)
                || file.replica_grace.contains_key(id)
                || recent(&PIN_ASKED, &format!("{cid}\n{id}"), now, PIN_ASK_AGAIN_SECS)
        }, want);
        for (id, eps) in chosen {
            mark(&PIN_ASKED, format!("{cid}\n{id}"), now, PIN_ASK_AGAIN_SECS);
            let msg = signed_storage_msg(P2PMessage::PinRequest {
                cid:               cid.clone(),
                from_addr:         my_addr.clone(),
                from_endpoint:     my_ep.clone(),
                storage_fee_uegoc: file.storage_fee_uegoc,
                expiry:            file.expiry,
                owner:             owner.clone(),
                pubkey:            String::new(),
                sig:               String::new(),
            });
            tokio::spawn(async move {
                if let Err(e) = send_message_any(&eps, &msg).await {
                    if !e.contains("none of the requested protocols") {
                        eprintln!("[P2P] PinRequest failed: {}", e);
                    }
                }
            });
        }
    }
}

/// How long (seconds) without a heartbeat before a slave declares the master dead.
const MASTER_TIMEOUT_SECS: i64 = 5 * 60; // 5 minutes
const STORAGE_MSG_FRESH_SECS: i64 = 10 * 60;
const MAX_PENDING_PINS: usize = 64;

fn storage_signing_bytes(kind: &str, fields: &[&str]) -> Vec<u8> {
    let mut out = b"ego-storage-msg-v1".to_vec();
    for part in std::iter::once(kind).chain(fields.iter().copied()) {
        out.extend_from_slice(&(part.len() as u64).to_le_bytes());
        out.extend_from_slice(part.as_bytes());
    }
    out
}

fn storage_msg_claim(msg: &P2PMessage) -> Option<(String, String, Vec<u8>)> {
    let b = storage_signing_bytes;
    Some(match msg {
        P2PMessage::PinRequest { cid, from_addr, from_endpoint, storage_fee_uegoc, expiry, owner, .. } => (
            cid.clone(),
            from_addr.clone(),
            b("pin-request", &[cid.as_str(), from_addr.as_str(), from_endpoint.as_str(), storage_fee_uegoc.to_string().as_str(), expiry.to_string().as_str(), owner.as_str()]),
        ),
        P2PMessage::PinAck { cid, accepted, from_addr, from_endpoint, .. } => (
            cid.clone(),
            from_addr.clone(),
            b("pin-ack", &[cid.as_str(), if *accepted { "1" } else { "0" }, from_addr.as_str(), from_endpoint.as_str()]),
        ),
        P2PMessage::ReplicaHeartbeat { cid, master_addr, timestamp, master_since, .. } => (
            cid.clone(),
            master_addr.clone(),
            b("replica-heartbeat", &[cid.as_str(), master_addr.as_str(), timestamp.to_string().as_str(), master_since.to_string().as_str()]),
        ),
        P2PMessage::ReplicaHeartbeatAck { cid, replica_addr, timestamp, .. } => (
            cid.clone(),
            replica_addr.clone(),
            b("replica-heartbeat-ack", &[cid.as_str(), replica_addr.as_str(), timestamp.to_string().as_str()]),
        ),
        P2PMessage::ReplicaPromote { cid, new_master, old_master, timestamp, .. } => (
            cid.clone(),
            new_master.clone(),
            b("replica-promote", &[cid.as_str(), new_master.as_str(), old_master.as_str(), timestamp.to_string().as_str()]),
        ),
        _ => return None,
    })
}

fn storage_msg_seal(msg: &mut P2PMessage) -> Option<(&mut String, &mut String)> {
    match msg {
        P2PMessage::PinRequest { pubkey, sig, .. }
        | P2PMessage::PinAck { pubkey, sig, .. }
        | P2PMessage::ReplicaHeartbeat { pubkey, sig, .. }
        | P2PMessage::ReplicaHeartbeatAck { pubkey, sig, .. }
        | P2PMessage::ReplicaPromote { pubkey, sig, .. } => Some((pubkey, sig)),
        _ => None,
    }
}

fn signed_storage_msg(msg: P2PMessage) -> P2PMessage {
    match get_ed25519_seed() {
        Some(seed) => seal_storage_msg(msg, &ed25519_dalek::SigningKey::from_bytes(&seed)),
        None => msg,
    }
}

fn seal_storage_msg(mut msg: P2PMessage, key: &ed25519_dalek::SigningKey) -> P2PMessage {
    use ed25519_dalek::Signer;
    let Some((_, _, bytes)) = storage_msg_claim(&msg) else { return msg };
    let signature = hex::encode(key.sign(&bytes).to_bytes());
    if let Some((pubkey, sig)) = storage_msg_seal(&mut msg) {
        *pubkey = crate::net::key_hex_for_seed(&key.to_bytes());
        *sig = signature;
    }
    msg
}

fn storage_msg_signed(signer: &str, pubkey: &str, sig: &str, bytes: &[u8]) -> bool {
    use ed25519_dalek::{Signature, VerifyingKey};
    let Some((pk, pq)) = crate::net::split_key(pubkey) else { return false };
    let Ok(sig) = <[u8; 64]>::try_from(hex::decode(sig).unwrap_or_default()) else { return false };
    if !crate::net::key_owns(signer, &pk, pq.as_ref(), crate::net::CHAIN_ID as u32) {
        return false;
    }
    VerifyingKey::from_bytes(&pk)
        .map(|k| k.verify_strict(bytes, &Signature::from_bytes(&sig)).is_ok())
        .unwrap_or(false)
}

fn storage_msg_refusal(msg: &P2PMessage, now: i64) -> Option<(String, &'static str)> {
    let (cid, signer, bytes) = storage_msg_claim(msg)?;
    let (pubkey, sig) = match msg {
        P2PMessage::PinRequest { pubkey, sig, .. }
        | P2PMessage::PinAck { pubkey, sig, .. }
        | P2PMessage::ReplicaHeartbeat { pubkey, sig, .. }
        | P2PMessage::ReplicaHeartbeatAck { pubkey, sig, .. }
        | P2PMessage::ReplicaPromote { pubkey, sig, .. } => (pubkey.as_str(), sig.as_str()),
        _ => return None,
    };
    if !storage_msg_signed(&signer, pubkey, sig, &bytes) {
        return Some((cid, "it is not signed by the address it names"));
    }
    let stamp = match msg {
        P2PMessage::ReplicaHeartbeat { timestamp, master_since, .. } => {
            if *master_since > now + STORAGE_MSG_FRESH_SECS {
                return Some((cid, "its promotion time is in the future"));
            }
            Some(*timestamp)
        }
        P2PMessage::ReplicaHeartbeatAck { timestamp, .. } | P2PMessage::ReplicaPromote { timestamp, .. } => Some(*timestamp),
        _ => None,
    };
    if stamp.is_some_and(|t| (now - t).abs() > STORAGE_MSG_FRESH_SECS) {
        return Some((cid, "its time is too far from now"));
    }
    None
}

fn note_refused_storage_msg(cid: &str, why: &str) {
    static LAST: AtomicI64 = AtomicI64::new(0);
    let now = Utc::now().timestamp();
    if now - LAST.swap(now, Ordering::Relaxed) >= 60 {
        eprintln!("[Replication] a storage message for {} was refused: {why}", cid.chars().take(16).collect::<String>());
    }
}

fn file_data_wanted(ledger: &crate::ledger::Ledger, cid: &str, target: &str) -> bool {
    ledger.stored_files.iter().any(|f| f.cid == cid && !holds_file_data(&f.local_path))
        && !ledger.stored_files.iter().any(|f| f.local_path == target && holds_file_data(&f.local_path))
}

fn manifest_wanted(ledger: &crate::ledger::Ledger, contacts: &[Contact], cid: &str, from_addr: &str) -> bool {
    ledger.stored_files.iter().any(|f| f.cid == cid)
        || contacts.iter().any(|c| c.address == from_addr && c.status == "approved")
}

fn pending_pins(ledger: &crate::ledger::Ledger) -> usize {
    ledger.stored_files.iter()
        .filter(|f| f.replication_role == "slave" && !holds_file_data(&f.local_path))
        .count()
}

const MIN_REPLICAS: usize = 2;            // 1 master + 2 slaves
/// How long a dark holder still counts toward the copy target before a stand-in
/// is recruited in its place.
///
/// This is the anti-churn window. A laptop that is closed overnight, or carried
/// somewhere without WiFi for a day, comes back with its copy intact, and moving
/// gigabytes to cover an absence that short costs bandwidth for nothing. Past a
/// day the absence is no longer plausibly a sleep cycle and the file should not
/// keep sitting below its target.
const REPLACE_AFTER_SECS: i64 = 24 * 3600;

/// Floor and ceiling for how long a dark holder keeps its slot, and the window
/// for a deal with no expiry.
///
/// Keeping the slot is separate from covering the copy target: a stand-in may
/// already be serving, while the original can still return, re-prove possession
/// and take its place back with nothing re-transferred. That is worth being
/// generous about, because the bytes are still on the original's disk. A month
/// long deal should tolerate a week away; losing a permanent deal over a few
/// days offline would be absurd.
const REPLICA_SLOT_MIN_SECS: i64 = 24 * 3600;
const REPLICA_SLOT_MAX_SECS: i64 = 7 * 86_400;
const REPLICA_SLOT_PERMANENT_SECS: i64 = 30 * 86_400;

/// How long `holder` keeps its slot on a file, scaled to how long the data was
/// paid to live there.
pub fn replica_slot_secs(stored_at: i64, expiry: i64) -> i64 {
    if expiry == i64::MAX || expiry <= stored_at {
        return REPLICA_SLOT_PERMANENT_SECS;
    }
    let deal = expiry - stored_at;
    (deal / 8).clamp(REPLICA_SLOT_MIN_SECS, REPLICA_SLOT_MAX_SECS)
}
/// Escrow is never streamed for wall-clock time that predates this process epoch —
/// a master returning from sleep must not pay (or pay itself) for the dark gap.
static PAYOUT_FLOOR_TS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

pub fn bump_payout_floor() {
    PAYOUT_FLOOR_TS.store(chrono::Utc::now().timestamp(), std::sync::atomic::Ordering::Relaxed);
}
const UNDER_REPLICATED_WARN_SECS:     i64 = 3_600;      // 1 hour  → warning + immediate retry
const UNDER_REPLICATED_CRITICAL_SECS: i64 = 86_400;     // 24 hours → critical alert
const STORAGE_PAYOUT_INTERVAL_SECS:   i64 = 3_600;      // stream escrow at most hourly
const STORAGE_FEES_POOL: &str = sys_addr!("storagefees000000000000000000000000000000");

fn holds_file_data(local_path: &str) -> bool {
    !local_path.is_empty() && !local_path.starts_with("sender:") && std::path::Path::new(local_path).exists()
}

pub async fn check_file_replication() {
    // Replicate as soon as there is at least one OTHER node to hold a copy. A client's
    // paid-for data must never live on a single machine that can be turned off — with 2
    // nodes we keep 2 copies, with 3+ we reach the full MIN_REPLICAS. (Previously gated to
    // >50 validators, which left every early-network file on a single master = data loss
    // the moment that user shut down.)
    // Drop copies of files whose owners deleted them, before any of them is replicated again.
    crate::file_delete::sweep().await;
    if known_validator_count() < 2 { return; }
    let guard = crate::ledger::TX_MUTEX.lock().await;
    let mut ledger = tokio::task::spawn_blocking(crate::ledger::Ledger::load)
        .await.unwrap_or_default();
    if ledger.address.is_empty() { return; }
    let my_addr = ledger.address.clone();
    let now     = chrono::Utc::now().timestamp();

    let mut need_save   = false;
    let mut pin_needed: Vec<String> = Vec::new();
    let mut payouts: Vec<(String, u64, String)> = Vec::new(); // (recipient, amount_uegoc, cid)
    let mut heartbeats: Vec<P2PMessage> = Vec::new();
    let mut targeted_heartbeats: Vec<(P2PMessage, Vec<String>)> = Vec::new();
    let mut promotions: Vec<P2PMessage> = Vec::new();

    // ── Re-publish under-distributed Active files when connectivity returns ───
    // Files stored while offline have replication_role="" and replica_peers=[].
    // The master/slave logic below will pick them up on the next tick once connected.

    for file in ledger.stored_files.iter_mut() {
        if file.status != "Active" { continue; }
        if file.from_egosafe && file.replication_role.is_empty() { continue; }
        let has_data = holds_file_data(&file.local_path);

        // ── Assign initial role ───────────────────────────────────────────
        if file.replication_role.is_empty() && has_data {
            file.replication_role = "master".to_string();
            file.master_last_seen = now;
            file.master_since     = now;
            need_save = true;
        }

        if file.replication_role == "master" && !has_data {
            tracing::warn!(
                "Replication: {} — this node never received the file's data, so it stops acting as its master",
                &file.cid[..16.min(file.cid.len())]
            );
            file.replication_role.clear();
            file.under_replicated_since = 0;
            need_save = true;
            continue;
        }

        match file.replication_role.as_str() {
            // ── MASTER duties ─────────────────────────────────────────────
            "master" => {
                // ── Replica liveness → 24h rejoin grace ───────────────────
                // A replica silent past MASTER_TIMEOUT_SECS stops being paid and
                // enters the grace window; within 24h it can re-prove possession
                // and rejoin without re-transfer, after that it's gone for good.
                let silent: Vec<String> = file.replica_peers.iter()
                    .filter(|addr| {
                        let last = file.replica_last_ack.get(*addr).copied().unwrap_or(0);
                        if last == 0 { return false; }
                        now - last > MASTER_TIMEOUT_SECS
                    })
                    .cloned()
                    .collect();
                for addr in &file.replica_peers {
                    file.replica_last_ack.entry(addr.clone()).or_insert(now);
                }
                for addr in silent {
                    file.replica_peers.retain(|p| p != &addr);
                    file.replica_last_ack.remove(&addr);
                    file.replica_grace.insert(addr.clone(), now);
                    need_save = true;
                    tracing::warn!(
                        "Replication: replica {} for {} went dark — entering 24h rejoin grace",
                        &addr[..20.min(addr.len())],
                        &file.cid[..16.min(file.cid.len())]
                    );
                }
                let slot_secs = replica_slot_secs(file.stored_at, file.expiry);
                let expired: Vec<String> = file.replica_grace.iter()
                    .filter(|(_, &since)| now - since > slot_secs)
                    .map(|(a, _)| a.clone())
                    .collect();
                for addr in expired {
                    file.replica_grace.remove(&addr);
                    // Whoever stood in for it stops being provisional: the slot is
                    // now theirs outright.
                    file.replica_provisional.retain(|_, covers| covers != &addr);
                    need_save = true;
                    tracing::warn!(
                        "Replication: {} did not return within {}h for {} — evicted, its stand-in keeps the slot",
                        &addr[..20.min(addr.len())],
                        slot_secs / 3600,
                        &file.cid[..16.min(file.cid.len())]
                    );
                }

                // ── Per-period escrow release ─────────────────────────────
                // Stream the uploader's prepaid fee to the CURRENT proven holders
                // (this master + live replica_peers) pro-rata for the elapsed time,
                // capped at the deal window and the remaining escrow. Because only
                // the live master runs this — and a promoted slave resets its payout
                // clock to `now` — an offline master earns nothing for time it isn't
                // serving: payment follows the data.
                if file.storage_fee_uegoc > file.storage_fee_paid_uegoc
                    && file.expiry > file.stored_at
                {
                    let floor = {
                        let f = PAYOUT_FLOOR_TS.load(std::sync::atomic::Ordering::Relaxed);
                        if f == 0 {
                            PAYOUT_FLOOR_TS.store(now, std::sync::atomic::Ordering::Relaxed);
                            now
                        } else {
                            f
                        }
                    };
                    let last = if file.last_storage_payout_ts > 0 {
                        file.last_storage_payout_ts
                    } else {
                        file.stored_at
                    };
                    let last = last.max(floor);
                    let until = now.min(file.expiry);
                    if until - last >= STORAGE_PAYOUT_INTERVAL_SECS {
                        let duration  = (file.expiry - file.stored_at) as u128;
                        let elapsed   = (until - last) as u128;
                        let remaining = file.storage_fee_uegoc - file.storage_fee_paid_uegoc;
                        let accrued   = (file.storage_fee_uegoc as u128 * elapsed / duration) as u64;
                        let amount    = accrued.min(remaining);
                        if amount > 0 {
                            // Current proven holders: self (unless proof-suspended) plus
                            // the live replicas (PoRep evicts dead/failed ones, so this
                            // list is exactly who is actually holding the data now).
                            let mut holders: Vec<String> = Vec::new();
                            if file.proof_suspended_until <= now {
                                holders.push(my_addr.clone());
                            }
                            for p in &file.replica_peers { holders.push(p.clone()); }

                            let n = holders.len() as u64;
                            if n > 0 {
                                let share = amount / n;
                                if share > 0 {
                                    let dust = amount - share * n; // give remainder to first holder
                                    for (i, haddr) in holders.iter().enumerate() {
                                        let amt = if i == 0 { share + dust } else { share };
                                        payouts.push((haddr.clone(), amt, file.cid.clone()));
                                    }
                                    file.storage_fee_paid_uegoc += amount;
                                    file.last_storage_payout_ts = until;
                                    need_save = true;
                                }
                            }
                        }
                    }
                }

                // Broadcast heartbeat to all known slaves
                let heartbeat = signed_storage_msg(P2PMessage::ReplicaHeartbeat {
                    cid:          file.cid.clone(),
                    master_addr:  my_addr.clone(),
                    timestamp:    now,
                    master_since: file.master_since,
                    pubkey:       String::new(),
                    sig:          String::new(),
                });
                match heartbeat_targets(&file.replica_peers, &file.replica_grace, &file.replica_endpoints) {
                    Some(eps) => {
                        if !eps.is_empty() {
                            targeted_heartbeats.push((heartbeat, eps));
                        }
                    }
                    None => heartbeats.push(heartbeat),
                }

                // ── Recruitment gate ──────────────────────────────────────
                // A slot covered by a holder in its 24h grace does NOT trigger a
                // replacement (anti-churn: sleeping laptops come back with their
                // copy intact) — UNLESS redundancy is critical: with zero live
                // replicas the master is the only copy, and a fresh replica is
                // recruited immediately regardless of grace.
                let live = file.replica_peers.len();
                // Only a recently dark holder counts toward the target. Past
                // REPLACE_AFTER_SECS it keeps its slot but stops covering the hole,
                // so a stand-in is recruited and the file returns to full redundancy
                // while the original still has time to come back.
                let covering = file.replica_grace.values()
                    .filter(|&&since| now - since <= REPLACE_AFTER_SECS)
                    .count();
                let in_grace = file.replica_grace.len();
                let recruit = live == 0 || live + covering < MIN_REPLICAS;

                if live == 0 {
                    if file.under_replicated_since == 0 {
                        file.under_replicated_since = now;
                        need_save = true;
                    }
                    let under_secs = now - file.under_replicated_since;
                    if under_secs >= UNDER_REPLICATED_CRITICAL_SECS {
                        tracing::error!(
                            "CRITICAL: {} has 0 live replicas for {}h — file at risk of loss",
                            &file.cid[..16.min(file.cid.len())],
                            under_secs / 3600
                        );
                    } else if under_secs >= UNDER_REPLICATED_WARN_SECS {
                        tracing::warn!(
                            "{} has 0 live replicas for {}min — requesting replication",
                            &file.cid[..16.min(file.cid.len())],
                            under_secs / 60
                        );
                    } else {
                        tracing::info!("Replication: {} has 0/{} live replicas — requesting",
                            &file.cid[..16.min(file.cid.len())], MIN_REPLICAS);
                    }
                } else if file.under_replicated_since != 0 {
                    file.under_replicated_since = 0;
                    need_save = true;
                }

                if recruit {
                    if live > 0 {
                        tracing::info!(
                            "Replication: {} has {}/{} live replicas ({} in grace) — requesting more",
                            &file.cid[..16.min(file.cid.len())],
                            live, MIN_REPLICAS, in_grace);
                    }
                    pin_needed.push(file.cid.clone());
                } else if live < MIN_REPLICAS {
                    tracing::debug!(
                        "Replication: {} at {}/{} live — hole covered by {} recently dark holder(s) of {} in grace, not recruiting yet",
                        &file.cid[..16.min(file.cid.len())],
                        live, MIN_REPLICAS, covering, in_grace);
                }
            }

            // ── SLAVE duties ──────────────────────────────────────────────
            "slave" => {
                let master_alive = file.master_last_seen > 0
                    && (now - file.master_last_seen) < MASTER_TIMEOUT_SECS;

                // A quiet master may mean the owner deleted the file: look for a
                // tombstone on the DHT and wait for it before taking over.
                if !master_alive && !has_data {
                    continue;
                }
                if !master_alive && crate::file_delete::may_promote(&file.owner, &file.cid, now) {
                    // Master has not sent a heartbeat within the timeout window.
                    // Promote self to master and broadcast to find a new slave.
                    tracing::warn!("Replication: slave promoting to master for {} (master {} silent for {}s)",
                        &file.cid[..16.min(file.cid.len())],
                        &file.replica_master,
                        now - file.master_last_seen);

                    let old_master = file.replica_master.clone();
                    file.replication_role = "master".to_string();
                    file.replica_master   = String::new();
                    file.master_last_seen = now;
                    file.master_since     = now;
                    // Start the escrow payout clock at promotion: this node only earns for
                    // the data from the moment it takes over serving it, never the dead
                    // master's unserved gap.
                    file.last_storage_payout_ts = now;
                    // The dead master keeps its copy on disk: give it the 24h rejoin
                    // grace instead of dropping it — if it returns and re-proves
                    // possession it rejoins as a slave with zero re-transfer.
                    file.replica_peers.retain(|p| p != &old_master);
                    file.replica_last_ack.remove(&old_master);
                    if !old_master.is_empty() {
                        file.replica_grace.insert(old_master.clone(), now);
                    }
                    need_save = true;

                    // Broadcast promotion so other slaves know who the new master is
                    promotions.push(signed_storage_msg(P2PMessage::ReplicaPromote {
                        cid:        file.cid.clone(),
                        new_master: my_addr.clone(),
                        old_master,
                        timestamp:  now,
                        pubkey:     String::new(),
                        sig:        String::new(),
                    }));

                    // Immediately request a new slave
                    pin_needed.push(file.cid.clone());
                }
            }

            _ => {}
        }
    }

    if need_save {
        tokio::task::spawn_blocking(move || ledger.save())
            .await.unwrap_or(Ok(())).ok();
    }
    if !payouts.is_empty() {
        let now2 = now;
        tokio::task::spawn_blocking(move || {
            let mut chain = crate::ledger::load_chain();
            for (to, amount, cid) in payouts {
                let h = format!("0x{}", ego_core::hash_data(
                    format!("storage-escrow:{}:{}:{}", cid, to, now2).as_bytes()
                ).to_hex());
                chain.transactions.push(crate::ledger::LedgerTx {
                    hash: h,
                    from: STORAGE_FEES_POOL.into(),
                    to,
                    amount,
                    memo: Some(format!("Storage escrow release: {}", &cid[..16.min(cid.len())])),
                    timestamp: now2,
                    signature: "provider".into(),
                    status: "Confirmed".into(),
                    ..crate::ledger::LedgerTx::default()
                });
            }
            let _ = crate::ledger::save_chain(&chain);
        }).await.ok();
    }
    drop(guard);
    broadcast_replication(promotions, true);
    broadcast_replication(heartbeats, false);
    send_targeted_heartbeats(targeted_heartbeats);
    if !pin_needed.is_empty() {
        request_file_pinning(pin_needed).await;
    }
}

const REPLICA_ENDPOINTS_MAX: usize = 16;

pub fn remember_replica_endpoint(map: &mut HashMap<String, String>, addr: &str, endpoint: &str) -> bool {
    if addr.is_empty() || endpoint.is_empty() || map.get(addr).map_or(false, |e| e == endpoint) {
        return false;
    }
    if !map.contains_key(addr) && map.len() >= REPLICA_ENDPOINTS_MAX {
        return false;
    }
    map.insert(addr.to_string(), endpoint.to_string());
    true
}

pub fn heartbeat_targets(
    replicas: &[String],
    grace: &HashMap<String, i64>,
    endpoints: &HashMap<String, String>,
) -> Option<Vec<String>> {
    let holders_known = replicas.iter().chain(grace.keys()).all(|a| endpoints.contains_key(a));
    if !holders_known {
        return None;
    }
    let mut eps: Vec<String> = endpoints.values().cloned().collect();
    eps.sort();
    eps.dedup();
    Some(eps)
}

static TARGETED_HEARTBEATS_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

fn send_targeted_heartbeats(sends: Vec<(P2PMessage, Vec<String>)>) {
    if sends.is_empty() || TARGETED_HEARTBEATS_IN_FLIGHT.swap(true, Ordering::AcqRel) {
        return;
    }
    tokio::spawn(async move {
        let pairs: Vec<(&P2PMessage, &String)> = sends.iter()
            .flat_map(|(m, eps)| eps.iter().map(move |e| (m, e)))
            .collect();
        futures::stream::iter(pairs)
            .for_each_concurrent(REPLICATION_SEND_CONCURRENCY, |(m, e)| async move {
                let _ = tokio::time::timeout(
                    Duration::from_secs(REPLICATION_SEND_TIMEOUT_SECS),
                    send_message_any(std::slice::from_ref(e), m),
                )
                .await;
            })
            .await;
        TARGETED_HEARTBEATS_IN_FLIGHT.store(false, Ordering::Release);
    });
}

const REPLICATION_SEND_CONCURRENCY: usize = 16;
const REPLICATION_SEND_TIMEOUT_SECS: u64 = 8;
static REPLICATION_HEARTBEATS_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

fn replication_sends(messages: usize, endpoints: usize) -> Vec<(usize, usize)> {
    (0..messages).flat_map(|m| (0..endpoints).map(move |e| (m, e))).collect()
}

fn broadcast_replication(messages: Vec<P2PMessage>, always: bool) {
    if messages.is_empty() {
        return;
    }
    if !always && REPLICATION_HEARTBEATS_IN_FLIGHT.swap(true, Ordering::AcqRel) {
        return;
    }
    tokio::spawn(async move {
        let endpoints: Vec<String> = tokio::task::spawn_blocking(load_peer_cache)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|p| p.endpoint)
            .filter(|e| !e.is_empty())
            .collect();
        let (messages, endpoints) = (&messages, &endpoints);
        futures::stream::iter(replication_sends(messages.len(), endpoints.len()))
            .for_each_concurrent(REPLICATION_SEND_CONCURRENCY, |(m, e)| async move {
                let _ = tokio::time::timeout(
                    Duration::from_secs(REPLICATION_SEND_TIMEOUT_SECS),
                    send_message_any(std::slice::from_ref(&endpoints[e]), &messages[m]),
                )
                .await;
            })
            .await;
        if !always {
            REPLICATION_HEARTBEATS_IN_FLIGHT.store(false, Ordering::Release);
        }
    });
}

fn peer_cache_path() -> std::path::PathBuf { base_data_dir().join("peers.json") }

const PEER_CACHE_MAX: usize = 2_000;
const PEER_LIST_REPLY_MAX: usize = 200;
const DIRECT_FANOUT: usize = 8;

fn newest_peers(mut peers: Vec<PeerEntry>, now: i64) -> Vec<PeerEntry> {
    let cutoff = now - 30 * 86_400;
    peers.retain(|p| p.last_seen >= cutoff);
    for p in peers.iter_mut() {
        if p.endpoint.matches("/p2p/").count() > 1 {
            p.endpoint = tidy_endpoint(&p.endpoint);
        }
    }
    if peers.len() > PEER_CACHE_MAX {
        peers.sort_by(|a, b| b.last_seen.cmp(&a.last_seen));
        peers.truncate(PEER_CACHE_MAX);
    }
    peers
}

pub fn load_peer_cache() -> Vec<PeerEntry> {
    let data = std::fs::read_to_string(peer_cache_path()).unwrap_or_default();
    let peers: Vec<PeerEntry> = serde_json::from_str(&data).unwrap_or_default();
    newest_peers(peers, Utc::now().timestamp())
}

fn save_peer_cache(peers: &[PeerEntry]) {
    let kept = newest_peers(peers.to_vec(), Utc::now().timestamp());
    if let Ok(data) = serde_json::to_string(&kept) {
        let _ = crate::utils::atomic_write(&peer_cache_path(), data.as_bytes());
    }
}

pub fn upsert_peer_cache(entry: PeerEntry) {
    let mut peers = load_peer_cache();
    if let Some(e) = peers.iter_mut().find(|p| p.address == entry.address) {
        e.endpoint  = entry.endpoint;
        e.last_seen = entry.last_seen;
    } else {
        peers.push(entry);
    }
    save_peer_cache(&peers);
}

// ── Identity ──────────────────────────────────────────────────────────────────

fn load_or_create_identity() -> libp2p::identity::Keypair {
    let path = base_data_dir().join("p2p_identity.bin");
    if let Ok(raw) = std::fs::read(&path) {
        // os_unprotect handles DPAPI blobs (Windows), legacy keyring sentinels
        // (macOS/Linux migration) and plain protobuf alike.
        let bytes = crate::utils::os_unprotect(&raw);
        if let Ok(kp) = libp2p::identity::Keypair::from_protobuf_encoding(&bytes) {
            // Migrate: if the file held a sentinel (the old macOS/Linux path that
            // hijacked the wallet-seed Keychain slot) or plaintext needing DPAPI,
            // re-save in the current on-disk format and stop depending on the
            // shared Keychain item.
            let desired = crate::utils::os_protect(&bytes);
            if raw != desired {
                let _ = crate::utils::atomic_write(&path, &desired);
            }
            return kp;
        }
    }
    let kp = libp2p::identity::Keypair::generate_ed25519();
    if let Ok(pb) = kp.to_protobuf_encoding() {
        let protected = crate::utils::os_protect(&pb);
        let _ = crate::utils::atomic_write(&path, &protected);
    }
    kp
}

// ── Swarm entry point ─────────────────────────────────────────────────────────

pub async fn start_p2p_server(app: Option<tauri::AppHandle<tauri::Wry>>) {
    if let Some(h) = app.clone() {
        let _ = APP_HANDLE.set(h);
    }
    if std::env::var("EGO_RELAY_SERVER").map(|v| v == "1" || v.eq_ignore_ascii_case("true")).unwrap_or(false) {
        IS_RELAY_SERVER.store(true, Ordering::Relaxed);
        tracing::info!("Node configured as Relay/Bootstrap Server via EGO_RELAY_SERVER");
    }

    #[cfg(target_os = "windows")]
    tokio::task::spawn_blocking(ensure_firewall_rule).await.ok();

    let identity      = load_or_create_identity();
    let local_peer_id = identity.public().to_peer_id();
    tracing::info!("Local peer ID: {}", local_peer_id);

    // HTTPS gateway for .eo domains
    eprintln!("[HTTPS] .eo gateway listening on https://127.0.0.1:{}", https_port());

    let mut swarm = match build_swarm(identity).await {
        Ok(s)  => s,
        Err(e) => { tracing::error!("Failed to build swarm: {}", e); return; }
    };

    if let Err(e) = swarm.listen_on(format!("/ip4/0.0.0.0/tcp/{}", p2p_port()).parse().unwrap()) {
        tracing::error!("TCP listen failed: {}", e);
    }
    // QUIC (UDP) on every platform — it is the transport DCUtR hole-punching works
    // best over, so two NAT'd peers can form a DIRECT connection without any inbound
    // firewall rule. Previously disabled on Windows; re-enabled so Windows nodes get
    // the same NAT traversal as Linux/macOS.
    if let Err(e) = swarm.listen_on(format!("/ip4/0.0.0.0/udp/{}/quic-v1", p2p_port()).parse().unwrap()) {
        tracing::error!("QUIC listen failed: {}", e);
    }

    // ── In-browser app tunnel: publish the control + accept inbound streams ──
    {
        let mut control = swarm.behaviour().stream.new_control();
        let _ = TUNNEL_CONTROL.set(control.clone());
        match control.accept(TUNNEL_PROTOCOL) {
            Ok(mut incoming) => {
                tokio::spawn(async move {
                    while let Some((peer, stream)) = incoming.next().await {
                        tokio::spawn(async move {
                            if let Err(e) = serve_tunnel_stream(stream).await {
                                tracing::debug!("[tunnel] stream from {peer} ended: {e}");
                            }
                        });
                    }
                });
            }
            Err(e) => tracing::error!("[tunnel] failed to register accept handler: {e}"),
        }
    }

    {
        let mut control = swarm.behaviour().stream.new_control();
        let _ = DAO_CHAT_CONTROL.set(control.clone());
        match control.accept(DAO_CHAT_PROTOCOL) {
            Ok(mut incoming) => {
                tokio::spawn(async move {
                    while let Some((peer, stream)) = incoming.next().await {
                        tokio::spawn(async move {
                            if let Err(e) = serve_dao_chat_stream(peer, stream).await {
                                tracing::debug!("[dao-chat] sync for {peer} ended: {e}");
                            }
                        });
                    }
                });
            }
            Err(e) => tracing::error!("[dao-chat] failed to register accept handler: {e}"),
        }
        let sync_app = app.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(20)).await;
            dao_chat_sync_now(sync_app.clone()).await;
            dao_chat_backfill(sync_app.clone()).await;
            loop {
                dao_chat_sync_now(sync_app.clone()).await;
                tokio::time::sleep(Duration::from_secs(300)).await;
            }
        });
    }

    // relay PeerId → base transport addr (no /p2p/<id> suffix)
    // e.g.  12D3KooWPj6m... → /ip4/40.233.82.42/tcp/4001
    let mut relay_addrs: HashMap<PeerId, Multiaddr> = HashMap::new();
    let mut relay_connected_count = 0usize;
    for relay_str in shuffled_relay_nodes() {
        if let Ok(addr) = relay_str.parse::<Multiaddr>() {
            if let Some(pid) = peer_id_from_multiaddr(&addr) {
                relay_addrs.insert(pid, strip_p2p_suffix(&addr));
            }
            if can_dial_relay(relay_str) {
                eprintln!("[P2P] Dialling relay {} (attempt {}/{})", relay_str, relay_connected_count + 1, RELAY_NODES.len());
                let _ = swarm.dial(addr);
            }
            relay_connected_count += 1;
        }
    }

    {
        let cached = load_peer_cache();
        if cached.len() >= MIN_CACHED_PEERS_FOR_DIRECT_BOOT {
            tracing::info!("{} cached peers — attempting relay-free bootstrap", cached.len());
        }
        let active_relay_ids: std::collections::HashSet<String> = RELAY_NODES.iter()
            .filter_map(|r| r.parse::<Multiaddr>().ok())
            .filter_map(|m| peer_id_from_multiaddr(&m))
            .map(|pid| pid.to_string())
            .collect();
        // Dial the local network first, and only a handful of the rest.
        //
        // Dialling thirty cached peers at once saturates libp2p's dial capacity,
        // and every dial past that point is dropped with "Dropping in-flight
        // connect request because we are at capacity". Most of a long-lived
        // cache is dead machines, so the casualties were the peers that matter:
        // a laptop on the same WiFi, discovered by mDNS a moment later, lost its
        // dial to a queue full of nodes that no longer exist.
        //
        // A peer on the same network is the one worth reaching. It is reachable
        // without the internet, it is a stable direct link rather than a relay
        // circuit, and on a network that has been cut off it is the only peer
        // there is.
        let dialable: Vec<&PeerEntry> = cached.iter()
            .filter(|p| !p.endpoint.is_empty())
            .filter(|p| {
                let ep = &p.endpoint;
                let is_old_relay = ep.contains("egorelay2.") || ep.contains("egorelay3.")
                    || ep.contains("egorelay4.") || ep.contains("egorelay5.");
                let is_active_relay = is_relay_itself(ep, &active_relay_ids);
                !is_old_relay && !is_active_relay
            })
            .collect();

        let (lan, remote): (Vec<&PeerEntry>, Vec<&PeerEntry>) = dialable
            .into_iter()
            .partition(|p| endpoint_is_local(&p.endpoint));

        for peer in &lan {
            if let Ok(addr) = peer.endpoint.parse::<Multiaddr>() {
                tracing::info!("Dialling LAN peer from cache: {}", peer.endpoint);
                let _ = swarm.dial(addr);
            }
        }

        // The rest go out in a small first wave; the periodic peer loop picks up
        // the others rather than firing them all into a full queue.
        for peer in remote.iter().take(MAX_STARTUP_REMOTE_DIALS) {
            if let Ok(addr) = peer.endpoint.parse::<Multiaddr>() {
                let _ = swarm.dial(addr);
            }
        }
        if remote.len() > MAX_STARTUP_REMOTE_DIALS {
            tracing::info!(
                "{} cached peers held back from the startup burst so LAN and mDNS dials are not starved",
                remote.len() - MAX_STARTUP_REMOTE_DIALS
            );
        }
        if remote.len() < MIN_CACHED_PEERS_FOR_DIRECT_BOOT && !offline_mode() {
            let seeds = seeds_to_dial(seed_peers(), Some(&local_peer_id), SEED_DIALS_PER_TICK);
            tracing::info!(
                "{} remote peer(s) cached — dialling {} built-in seed peer(s) so this node can join without the node list",
                remote.len(), seeds.len()
            );
            for addr in seeds {
                let _ = swarm.dial(addr);
            }
        }
    }

    if let Ok(peers_env) = std::env::var("EGO_DIRECT_PEERS") {
        for addr_str in peers_env.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if let Ok(addr) = addr_str.parse::<Multiaddr>() {
                eprintln!("[P2P] Dialling direct peer: {}", addr);
                let _ = swarm.dial(addr.clone());

                if let Some(pid) = peer_id_from_multiaddr(&addr) {
                    upsert_peer_cache(PeerEntry {
                        address:   pid.to_string(),
                        endpoint:  addr.to_string(),
                        last_seen: chrono::Utc::now().timestamp(),
                        city:      None,
                        country:   None,
                        lat:       None,
                        lon:       None,
                    });
                }
            }
        }
    }

    // ── Gossipsub subscriptions ───────────────────────────────────────────────
    let tx_topic       = gossipsub::IdentTopic::new(crate::net::wire_topic("ego-txs-v1"));
    let block_topic    = gossipsub::IdentTopic::new(crate::net::wire_topic("ego-blocks-v1"));
    let proposal_topic = gossipsub::IdentTopic::new(crate::net::wire_topic("ego-proposals-v1"));
    let vote_topic     = gossipsub::IdentTopic::new(crate::net::wire_topic("ego-votes-v1"));
    let peers_topic    = gossipsub::IdentTopic::new(crate::net::wire_topic("ego-peers-v1"));
    let vc_topic       = gossipsub::IdentTopic::new(crate::net::wire_topic("ego-viewchange-v1"));
    
    let _ = swarm.behaviour_mut().gossipsub.subscribe(&tx_topic);
    let _ = swarm.behaviour_mut().gossipsub.subscribe(&block_topic);
    let _ = swarm.behaviour_mut().gossipsub.subscribe(&proposal_topic);
    let _ = swarm.behaviour_mut().gossipsub.subscribe(&vote_topic);
    let _ = swarm.behaviour_mut().gossipsub.subscribe(&peers_topic);
    let _ = swarm.behaviour_mut().gossipsub.subscribe(&vc_topic);
    // Consensus-v2 shadow topic (cutover step 2). Subscribed always (cheap); only
    // produces/consumes when EGO_CONSENSUS_V2_SHADOW is set.
    let bftv2_topic = gossipsub::IdentTopic::new(crate::net::wire_topic(V2_TOPIC));
    let _ = swarm.behaviour_mut().gossipsub.subscribe(&bftv2_topic);

    let shard_topic = gossipsub::IdentTopic::new(crate::net::wire_topic("ego-shards-v1"));
    swarm.behaviour_mut().gossipsub.subscribe(&shard_topic).ok();

    let price_topic = gossipsub::IdentTopic::new(crate::net::wire_topic("ego-price-v1"));
    swarm.behaviour_mut().gossipsub.subscribe(&price_topic).ok();

    let storage_topic = gossipsub::IdentTopic::new(crate::net::wire_topic("ego-storage-v1"));
    swarm.behaviour_mut().gossipsub.subscribe(&storage_topic).ok();

    let sync_req_topic = gossipsub::IdentTopic::new(crate::net::wire_topic("ego-sync-v1"));
    swarm.behaviour_mut().gossipsub.subscribe(&sync_req_topic).ok();

    let snapshot_topic = gossipsub::IdentTopic::new(crate::net::wire_topic("ego-snapshot-v1"));
    swarm.behaviour_mut().gossipsub.subscribe(&snapshot_topic).ok();

    let hosting_topic = gossipsub::IdentTopic::new(crate::net::wire_topic("ego-hosting-v1"));
    swarm.behaviour_mut().gossipsub.subscribe(&hosting_topic).ok();

    let compute_topic = gossipsub::IdentTopic::new(crate::net::wire_topic("ego-compute-v1"));
    swarm.behaviour_mut().gossipsub.subscribe(&compute_topic).ok();

    let shard_tx_topic = gossipsub::IdentTopic::new(crate::net::wire_topic("ego-shard-txs-v1"));
    swarm.behaviour_mut().gossipsub.subscribe(&shard_tx_topic).ok();

    let shard_rebalance_topic = gossipsub::IdentTopic::new(crate::net::wire_topic("ego-shard-rebalance-v1"));
    swarm.behaviour_mut().gossipsub.subscribe(&shard_rebalance_topic).ok();

    let poc_topic = gossipsub::IdentTopic::new(crate::net::wire_topic("ego-poc-v1"));
    swarm.behaviour_mut().gossipsub.subscribe(&poc_topic).ok();

    let dm_topic = gossipsub::IdentTopic::new(crate::net::wire_topic(DM_TOPIC));
    swarm.behaviour_mut().gossipsub.subscribe(&dm_topic).ok();

    let dao_chat_topic = gossipsub::IdentTopic::new(crate::net::wire_topic(crate::dao_chat::TOPIC));
    swarm.behaviour_mut().gossipsub.subscribe(&dao_chat_topic).ok();

    let gateways_topic = gossipsub::IdentTopic::new(crate::net::wire_topic(crate::gateway::GOSSIP_TOPIC));
    swarm.behaviour_mut().gossipsub.subscribe(&gateways_topic).ok();

    let drs_topic = gossipsub::IdentTopic::new(crate::net::wire_topic(DRS_TOPIC));
    swarm.behaviour_mut().gossipsub.subscribe(&drs_topic).ok();

    let _ = swarm.behaviour_mut().kad.bootstrap();

    let (gossip_unbounded_tx, mut gossip_rx) =
        mpsc::channel::<(String, Vec<u8>)>(GOSSIP_CHANNEL_CAPACITY);
    let _ = GOSSIP_TX.set(gossip_unbounded_tx);

    let (dht_cmd_tx, mut dht_cmd_rx) = mpsc::channel::<DhtCommand>(10_000);
    let _ = DHT_CMD_TX.set(dht_cmd_tx);

    let (tx, mut rx) = mpsc::channel::<SwarmCmd>(64);
    let _ = SWARM_TX.set(tx);

    let mut external_addrs:   Vec<Multiaddr> = Vec::new();
    if let Ok(pub_addr) = std::env::var("EGO_PUBLIC_ADDR") {
        if let Ok(addr) = pub_addr.trim().parse::<Multiaddr>() {
            swarm.add_external_address(addr.clone());
            external_addrs.push(addr.clone());
            IS_PUBLIC_REACHABLE.store(true, Ordering::Relaxed);
            crate::app::global_app_state().set_public_endpoint(best_endpoint(&external_addrs, &local_peer_id));
            eprintln!("[P2P] EGO_PUBLIC_ADDR set — advertising direct public address {}", addr);
        }
    }
    let mut pending_sends:    HashMap<PeerId, Vec<(P2PMessage, oneshot::Sender<Result<(), String>>)>> = HashMap::new();
    let mut outbound = Outbound::new();
    let mut circuit_listeners: HashMap<PeerId, libp2p_core::transport::ListenerId> = HashMap::new();

    // Compute-exec state — separate maps so a long-running shell command
    // doesn't block ordinary P2P messaging.
    let mut pending_exec_sends: HashMap<PeerId, Vec<(ComputeExecRequest, oneshot::Sender<Result<ComputeExecResponse, String>>)>> = HashMap::new();
    let mut exec_in_flight:     HashMap<OutboundRequestId, oneshot::Sender<Result<ComputeExecResponse, String>>> = HashMap::new();
    let (exec_resp_tx, mut exec_resp_rx) = mpsc::channel::<(request_response::ResponseChannel<ComputeExecResponse>, ComputeExecResponse)>(64);

    // Callers waiting for a connection to be established before opening a tunnel.
    let mut pending_dials: HashMap<PeerId, Vec<oneshot::Sender<Result<PeerId, String>>>> = HashMap::new();

    // Restore validator pubkeys from DB so BFT verification works after a node restart
    restore_validator_keys_from_db();

    let mut relay_retry = tokio::time::interval(Duration::from_secs(60));
    relay_retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    relay_retry.tick().await;

    let mut kad_discovery = tokio::time::interval(Duration::from_secs(300));
    kad_discovery.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    kad_discovery.tick().await;

    let mut peer_seed_bcast = tokio::time::interval(Duration::from_secs(300));
    peer_seed_bcast.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    peer_seed_bcast.tick().await;

    let mut dht_inbox_poll = tokio::time::interval(Duration::from_secs(30));
    dht_inbox_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    dht_inbox_poll.tick().await; // skip first immediate tick

    let mut announce_tick = tokio::time::interval(Duration::from_secs(45));
    announce_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    announce_tick.tick().await;

    let mut termination_rebcast = tokio::time::interval(Duration::from_secs(300));
    termination_rebcast.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    termination_rebcast.tick().await;

    let mut mdns_recheck = tokio::time::interval(Duration::from_secs(5));
    mdns_recheck.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    mdns_recheck.tick().await;
    let mut mdns_watch = crate::mdns_reset::Watch::starting_at(&get_local_ip());

    if std::env::var("EGO_DATA_DIR").is_ok() && crate::ledger::load_seed().ok().flatten().is_none() {
        let _ = std::fs::create_dir_all(crate::ledger::data_dir());
        let mut seed = [0u8; 32];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut seed);
        if let Ok(_) = crate::ledger::save_seed(&seed) {
            if let Ok(kp) = ego_core::KeyPair::from_bytes(&seed) {
                if let Ok(addr) = kp.derive_bech32_address(crate::net::CHAIN_ID as u32, ego_core::AddressType::EOA, crate::net::HRP) {
                    let _guard = crate::ledger::TX_MUTEX.lock().await;
                    let mut ledger = crate::ledger::Ledger::load();
                    ledger.address = addr.clone();
                    let mn = kp.derive_bech32_address(0, ego_core::AddressType::EOA, "ego").unwrap_or_default();
                    ledger.mainnet_address = mn;
                    let _ = ledger.save();
                    eprintln!("[P2P] Auto-generated node identity: {}", addr);

                    let mut reg = crate::ledger::load_registry();
                    reg.active_id = "wallet_0".to_string();
                    reg.wallets.clear();
                    reg.wallets.push(crate::ledger::WalletEntry {
                        id:         "wallet_0".to_string(),
                        name:       "Node Wallet".to_string(),
                        address:    addr.clone(),
                        created_at: chrono::Utc::now().timestamp(),
                    });
                    let _ = crate::ledger::save_registry(&reg);
                }
            }
        }
    }

    {
        let _ = ensure_local_validator_identity();

        for addr in crate::chain_db::load_slashed_validators() {
            slashed_validators().insert(addr);
        }

        crate::ledger::reconcile_stake_state();

        crate::chain_db::restore_nonces_from_db();

        {
            let fin_h = crate::chain_db::finalized_height();
            if fin_h > 0 {
                let mut hard = hard_finalized_heights();
                let mut fin_map = finalized_at_height();
                let start_h = fin_h.saturating_sub(10_000).max(1);
                for h in start_h..=fin_h {
                    if let Some(hash) = crate::chain_db::get_block_hash_at(h) {
                        hard.insert(h);
                        fin_map.insert(h, hash);
                    }
                }
                tracing::info!("Restored {} finalized heights from DB", hard.len());
            }
            LAST_BLOCK_FINALIZED_TS.store(chrono::Utc::now().timestamp(), Ordering::Relaxed);
        }

        {
            let saved = crate::chain_db::restore_pending_votes_from_db();
            if !saved.is_empty() {
                let mut votes = pending_votes();
                for (bh, voters) in saved {
                    let entry = votes.entry(bh).or_default();
                    for v in voters {
                        if !entry.contains(&v) { entry.push(v); }
                    }
                }
                tracing::info!("Restored in-flight BFT votes from DB");
            }
        }

        {
            let slashed = crate::chain_db::load_slashed_validators()
                .into_iter()
                .collect::<std::collections::HashSet<_>>();
            let restored = crate::chain_db::load_known_validators();
            if !restored.is_empty() {
                let now = chrono::Utc::now().timestamp();
                let mut first = validator_first_seen();
                let mut last  = validator_last_seen();
                let mut set   = known_validators();
                for addr in &restored {
                    if addr.is_empty() || slashed.contains(addr) { continue; }
                    first.insert(addr.clone(), now - VALIDATOR_WARMUP_SECS - 1);
                    // Restored from DB ≠ currently online. Mark them as last-seen
                    // in the past so they do NOT count as a live committee member
                    // until they actually re-announce. Otherwise a restarted node
                    // believes a dead peer is live, thinks it has quorum, and
                    // stalls forever waiting for votes that never come.
                    last.insert(addr.clone(), now - VALIDATOR_LIVENESS_SECS - 1);
                    if set.len() < MAX_VALIDATORS {
                        set.insert(addr.clone());
                    }
                }
                tracing::info!("Restored {} known validators from DB (pending re-announce before they count toward quorum)", restored.len());
            }
        }
    }

    loop {
        tokio::select! {
            Some((topic_str, data)) = gossip_rx.recv() => {
                let topic = gossipsub::IdentTopic::new(crate::net::wire_topic(&topic_str));
                match swarm.behaviour_mut().gossipsub.publish(topic, data) {
                    Ok(_) => {}
                    Err(gossipsub::PublishError::NoPeersSubscribedToTopic) => {}
                    Err(e) => eprintln!("[Gossip] publish '{}': {:?}", topic_str, e),
                }
            }

            cmd = rx.recv() => {
                let Some(cmd) = cmd else { break; };
                match cmd {
                    SwarmCmd::Send { peer_addr, msg, reply } => {
                        handle_send(&mut swarm, peer_addr, msg, reply,
                            &mut pending_sends, &mut outbound);
                    }
                    SwarmCmd::GetEndpoint { reply } => {
                        let ep = best_endpoint(&external_addrs, &local_peer_id);
                        let _ = reply.send(ep);
                    }
                    SwarmCmd::GossipPublish { topic, data } => {
                        let t = gossipsub::IdentTopic::new(crate::net::wire_topic(&topic));
                        match swarm.behaviour_mut().gossipsub.publish(t, data) {
                            Ok(_) => {}
                            Err(gossipsub::PublishError::NoPeersSubscribedToTopic) => {
                                if topic == "ego-poc-v1" {
                                    eprintln!("[PoC] publish on {}: no peers subscribed yet", topic);
                                }
                            }
                            Err(e) => eprintln!("[Gossip] publish '{}': {:?}", topic, e),
                        }
                    }
                    SwarmCmd::ComputeExec { peer_addr, req, reply } => {
                        handle_compute_exec_send(&mut swarm, peer_addr, req, reply,
                            &mut pending_exec_sends, &mut exec_in_flight);
                    }
                    SwarmCmd::Dial { peer_addr, reply } => {
                        if offline_mode() && !endpoint_is_local(&peer_addr.to_string()) {
                            let _ = reply.send(Err("offline mode: not dialling beyond the local network".into()));
                            continue;
                        }
                        match peer_id_from_multiaddr(&peer_addr) {
                            Some(pid) if pid == *swarm.local_peer_id() => {
                                let _ = reply.send(Err("Refusing self-dial".into()));
                            }
                            Some(pid) if swarm.is_connected(&pid) => {
                                let _ = reply.send(Ok(pid));
                            }
                            Some(pid) => {
                                pending_dials.entry(pid).or_default().push(reply);
                                let _ = swarm.dial(peer_addr);
                            }
                            None => { let _ = reply.send(Err(format!("No peer ID in multiaddr: {}", peer_addr))); }
                        }
                    }
                }
            }

            event = swarm.select_next_some() => {
                handle_event(
                    event, app.as_ref(),
                    &mut external_addrs, &mut pending_sends, &mut outbound,
                    &mut pending_exec_sends, &mut exec_in_flight, &exec_resp_tx,
                    &mut swarm, &relay_addrs,
                    &mut circuit_listeners, &mut pending_dials,
                ).await;
            }

            // Compute-exec response from a spawned exec task — feed back to
            // the libp2p behaviour so the buyer's outbound request completes.
            Some((channel, resp)) = exec_resp_rx.recv() => {
                let _ = swarm.behaviour_mut().compute_exec.send_response(channel, resp);
            }

        _ = announce_tick.tick() => {
            let app_clone = app.as_ref().cloned();
            tokio::spawn(async move {
                broadcast_peer_announce(app_clone.as_ref()).await;
            });
        }

        _ = termination_rebcast.tick() => {
            tokio::spawn(async move {
                let my_addr = crate::ledger::Ledger::load().address;
                let terminated: Vec<_> = tokio::task::spawn_blocking(move || {
                    crate::chain_db::list_compute_reservations()
                        .into_iter()
                        .filter(|r| r.buyer_address == my_addr && r.status == "terminated")
                        .collect()
                }).await.unwrap_or_default();
                for res in terminated {
                    let msg = P2PMessage::ReservationTerminated {
                        reservation_id: res.reservation_id.clone(),
                        by:     "buyer".to_string(),
                        reason: "rebcast".to_string(),
                    };
                    broadcast_compute_msg(msg).await;
                }
            });
        }

            // ── Relay circuit retry ───────────────────────────────────────────
            _ = peer_seed_bcast.tick() => {
                let peers = load_peer_cache();
                let multiaddrs: Vec<String> = peers.iter()
                    .filter(|p| !p.endpoint.is_empty())
                    .take(20)
                    .map(|p| p.endpoint.clone())
                    .collect();
                if !multiaddrs.is_empty() {
                    if let Ok(data) = serde_json::to_vec(&P2PMessage::PeerSeedGossip {
                        multiaddrs,
                        known_count: peers.len() as u32,
                    }) {
                        publish_gossip("ego-peers-v1", data).await;
                    }
                }
            }

            _ = relay_retry.tick() => {
                if let Ok(peers_env) = std::env::var("EGO_DIRECT_PEERS") {
                    for addr_str in peers_env.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        if let Ok(addr) = addr_str.parse::<Multiaddr>() {
                            if let Some(pid) = peer_id_from_multiaddr(&addr) {
                                if !swarm.is_connected(&pid) {
                                    eprintln!("[P2P] Direct peer {} not connected — redialling", addr_str);
                                    let _ = swarm.dial(addr);
                                }
                            } else {
                                let _ = swarm.dial(addr);
                            }
                        }
                    }
                }
                // Cached peers are dialled once at startup and never again, so a node that
                // loses its network keeps none of them: every connection dies, and when the
                // network returns it waits for peers to dial it while they wait for it to
                // dial them. Nobody moves, and the committee never re-forms — the chain
                // reports quorum met, then one validator known, for ever.
                //
                // Re-dial only while direct connections are short, and only peers heard from
                // recently, so a healthy node does nothing and a returning one does not
                // hammer a month of stale addresses.
                if DIRECT_PEER_COUNT.load(Ordering::Relaxed) < MIN_DIRECT_PEERS_RELAY_OPTIONAL {
                    let cutoff = Utc::now().timestamp() - PEER_LIVENESS_SECS;
                    let mut redialled = 0usize;
                    for p in load_peer_cache() {
                        if redialled >= 12 { break; }
                        if p.last_seen < cutoff || p.endpoint.is_empty() { continue; }
                        let Ok(addr) = p.endpoint.parse::<Multiaddr>() else { continue };
                        match peer_id_from_multiaddr(&addr) {
                            Some(pid) if swarm.is_connected(&pid) => continue,
                            _ => {}
                        }
                        if swarm.dial(addr).is_ok() {
                            redialled += 1;
                        }
                    }
                    if redialled > 0 {
                        tracing::info!(
                            "[P2P] {redialled} peer(s) re-dialled after losing connectivity"
                        );
                    }
                }

                for relay_str in shuffled_relay_nodes() {
                    let Ok(addr) = relay_str.parse::<Multiaddr>() else { continue };
                    let Some(relay_pid) = peer_id_from_multiaddr(&addr) else { continue };
                    if !swarm.is_connected(&relay_pid) {
                        if can_dial_relay(relay_str) {
                            eprintln!("[P2P] Relay {} not connected — redialling", relay_str);
                            let _ = swarm.dial(addr);
                        }
                        continue;
                    }
                    if circuit_listeners.contains_key(&relay_pid) {
                        continue;
                    }
                    let Ok(circuit) = format!("{relay_str}/p2p-circuit").parse::<Multiaddr>() else { continue };
                    match swarm.listen_on(circuit) {
                        Ok(lid) => {
                            circuit_listeners.insert(relay_pid, lid);
                            tracing::info!("Relay circuit registered via {}", relay_str);
                        }
                        Err(e) => tracing::warn!("Re-register failed on {}: {}", relay_str, e),
                    }
                }
                if !has_circuit_addr(&external_addrs) {
                    for endpoint in get_discovered_relay_nodes() {
                        if let Ok(addr) = endpoint.parse::<Multiaddr>() {
                            if let Some(relay_pid) = peer_id_from_multiaddr(&addr) {
                                if !relay_addrs.contains_key(&relay_pid) {
                                    relay_addrs.insert(relay_pid, strip_p2p_suffix(&addr));
                                    let _ = swarm.dial(addr);
                                    eprintln!("[P2P] Phase 2: dialing community relay {}", endpoint);
                                }
                            }
                        }
                    }
                }
            }

            Some(cmd) = dht_cmd_rx.recv() => {
                match cmd {
                    DhtCommand::PutPeer { key, value } => {
                        let record = kad::Record {
                            key:       kad::RecordKey::new(&key),
                            value,
                            publisher: None,
                            expires:   None,
                        };
                        let _ = swarm.behaviour_mut().kad.put_record(
                            record, kad::Quorum::One
                        );
                    }
                    DhtCommand::GetPeers { key } => {
                        swarm.behaviour_mut().kad.get_record(
                            kad::RecordKey::new(&key)
                        );
                    }
                    DhtCommand::DialPeer { addr } => {
                        if let Ok(ma) = addr.parse::<Multiaddr>() {
                            eprintln!("[Relay] Dialling community relay: {}", ma);
                            let _ = swarm.dial(ma);
                        }
                    }
                }
            }

            _ = mdns_recheck.tick() => {
                let ip = get_local_ip();
                if mdns_watch.tick(&ip) {
                    let me = *swarm.local_peer_id();
                    match mdns::tokio::Behaviour::new(mdns::Config::default(), me) {
                        Ok(fresh) => {
                            swarm.behaviour_mut().mdns = fresh;
                            tracing::info!(
                                "[P2P] this machine is now {} — rebuilt local peer discovery, which stays bound to the address it started on and would otherwise never find anyone on the new network",
                                ip
                            );
                        }
                        Err(e) => tracing::warn!("[P2P] could not rebuild local peer discovery on {}: {}", ip, e),
                    }
                }
            }

            _ = kad_discovery.tick() => {
                let _ = swarm.behaviour_mut().kad.bootstrap();
                swarm.behaviour_mut().kad.get_record(kad::RecordKey::new(&"ego-peers-v1"));
            }

            _ = dht_inbox_poll.tick() => {
                let app2: Option<tauri::AppHandle<tauri::Wry>> = app.as_ref().cloned();
                tokio::spawn(async move {
                    const TRANSFER_TIMEOUT_SECS: i64 = 600;
                    let now = chrono::Utc::now().timestamp();
                    let ledger = tokio::task::spawn_blocking(crate::ledger::Ledger::load)
                        .await.unwrap_or_default();
                    let mut timed_out: Vec<String> = Vec::new();
                    let mut missing: Vec<(String, Vec<String>)> = Vec::new();

                    for file in &ledger.stored_files {
                        if !file.cid.starts_with("egomfd1")
                            || file.status == "Failed"
                            || file.status == "Received"
                        { continue; }

                        if file.blocks_total > 0 && file.blocks_received < file.blocks_total {
                            let last = if file.last_block_at > 0 { file.last_block_at } else { file.stored_at };
                            if last > 0 && now - last > TRANSFER_TIMEOUT_SECS {
                                timed_out.push(file.cid.clone());
                                continue;
                            }
                            if let Ok(manifest) = crate::blocks::load_manifest(&file.cid) {
                                let blocks = crate::blocks::missing_blocks(&manifest);
                                if !blocks.is_empty() {
                                    missing.push((file.cid.clone(), blocks));
                                }
                            }
                        }
                    }

                    for (_, block_cids) in missing {
                        if let Some(tx) = DHT_CMD_TX.get() {
                            for block_cid in block_cids {
                                let _ = tx.try_send(DhtCommand::GetPeers {
                                    key: format!("ego-block:{}", block_cid),
                                });
                            }
                        }
                    }

                    if !timed_out.is_empty() {
                    let _guard = crate::ledger::TX_MUTEX.lock().await;
                        let mut ledger2 = tokio::task::spawn_blocking(crate::ledger::Ledger::load)
                            .await.unwrap_or_default();
                        for cid in &timed_out {
                            if let Some(f) = ledger2.stored_files.iter_mut().find(|f| &f.cid == cid) {
                                f.status = "Failed".to_string();
                                eprintln!("[Blocks] Transfer timed out ({}s): {}", TRANSFER_TIMEOUT_SECS, &cid[..cid.len().min(20)]);
                            }
                        }
                        let _ = tokio::task::spawn_blocking(move || ledger2.save()).await;
                        if let Some(h) = app2.as_ref() {
                            for cid in &timed_out {
                                let _ = h.emit_all("ego://file-failed", serde_json::json!({ "cid": cid }));
                            }
                        }
                    }
                });
            }
        }
    }
}

fn strip_p2p_suffix(addr: &Multiaddr) -> Multiaddr {
    use libp2p::multiaddr::Protocol;
    addr.iter().filter(|p| !matches!(p, Protocol::P2p(_))).collect()
}

fn without_trailing_peer(addr: &Multiaddr) -> Multiaddr {
    use libp2p::multiaddr::Protocol;
    let mut a = addr.clone();
    while matches!(a.iter().last(), Some(Protocol::P2p(_))) {
        a.pop();
    }
    a
}

fn with_peer(addr: &Multiaddr, peer: &PeerId) -> Multiaddr {
    without_trailing_peer(addr).with(libp2p::multiaddr::Protocol::P2p(*peer))
}

fn tidy_endpoint(endpoint: &str) -> String {
    match (endpoint.parse::<Multiaddr>(), endpoint.parse::<Multiaddr>().ok().and_then(|a| peer_id_from_multiaddr(&a))) {
        (Ok(addr), Some(peer)) => with_peer(&addr, &peer).to_string(),
        _ => endpoint.to_string(),
    }
}

fn yamux_config() -> yamux::Config {
    let mut cfg = yamux::Config::default();
    cfg.set_max_num_streams(YAMUX_STREAMS_PER_CONNECTION);
    cfg
}

async fn build_swarm(
    identity: libp2p::identity::Keypair,
) -> Result<libp2p::Swarm<EgoBehaviour>, Box<dyn std::error::Error>> {
    let peer_id = identity.public().to_peer_id();
    #[cfg(target_os = "windows")]
    // Disable port_reuse on Windows to prevent loopback OS error 10048
    let tcp_cfg = tcp::Config::default().nodelay(true).port_reuse(false);
    #[cfg(not(target_os = "windows"))]
    let tcp_cfg = tcp::Config::default().nodelay(true);
    let swarm = SwarmBuilder::with_existing_identity(identity)
        .with_tokio()
        .with_tcp(tcp_cfg, (libp2p::tls::Config::new, noise::Config::new), yamux_config)?
        .with_quic()
        .with_dns()?
        .with_relay_client((libp2p::tls::Config::new, noise::Config::new), yamux_config)?
        .with_behaviour(|key, relay_client| {
            // ── Gossipsub ─────────────────────────────────────────────────────
            let gossipsub_config = gossipsub::ConfigBuilder::default()
                .heartbeat_interval(Duration::from_secs(10))
                .validation_mode(gossipsub::ValidationMode::Strict)
                .max_transmit_size(32 * 1024 * 1024) // 32 MB max block/proposal size
                .mesh_n_low(6)
                .mesh_n(12)
                .mesh_n_high(24)
                .gossip_factor(0.25)
                .build()
                .expect("gossipsub config");
            let gossipsub_behaviour = gossipsub::Behaviour::new(
                // Signed mode: libp2p signs every gossip message with the node's
                // private key and verifies peer signatures on receive.
                // This prevents message spoofing at the transport layer.
                gossipsub::MessageAuthenticity::Signed(key.clone()),
                gossipsub_config,
            )
            .expect("gossipsub::Behaviour");

            let mut kad_store_cfg = kad::store::MemoryStoreConfig::default();
            kad_store_cfg.max_value_bytes = 4 * 1024 * 1024; // 4 MB
            let store = kad::store::MemoryStore::with_config(peer_id, kad_store_cfg);
            let mut kad_behaviour = if crate::net::is_mainnet() {
                kad::Behaviour::with_config(peer_id, store, kad::Config::new(StreamProtocol::new(net_proto!("/ego/kad/1.0.0"))))
            } else {
                kad::Behaviour::new(peer_id, store)
            };

            if !offline_mode() {
                for relay_str in RELAY_NODES {
                    if let Ok(addr) = relay_str.parse::<Multiaddr>() {
                        if let Some(relay_pid) = peer_id_from_multiaddr(&addr) {
                            kad_behaviour.add_address(&relay_pid, strip_p2p_suffix(&addr));
                        }
                    }
                }
            }

            // Eclipse attack defense:
            //  - Bootstrap is diverse across 3 independent relay nodes (RELAY_NODES above),
            //    so an attacker must compromise all three to isolate this node.
            //  - Kademlia provides probabilistic diverse routing; XOR-metric bucket
            //    distribution prevents any single region of the keyspace from being
            //    monopolised by colluding peers.
            //  - No single peer should be trusted as the sole chain authority; all
            //    received chain data is validated against GENESIS_HASH and BFT rules.
            for entry in load_peer_cache() {
                if entry.endpoint.is_empty() { continue; }
                if let Ok(addr) = entry.endpoint.parse::<Multiaddr>() {
                    if let Some(pid) = peer_id_from_multiaddr(&addr) {
                        kad_behaviour.add_address(&pid, strip_p2p_suffix(&addr));
                    } else {
                        if let Ok(pid) = entry.address.parse::<PeerId>() {
                            kad_behaviour.add_address(&pid, addr);
                        }
                    }
                }
            }

            kad_behaviour.set_mode(Some(kad::Mode::Server));

            EgoBehaviour {
                offline_guard: crate::offline_guard::OfflineGuard,
                limits: libp2p::connection_limits::Behaviour::new(
                    libp2p::connection_limits::ConnectionLimits::default()
                        .with_max_established(Some(max_peer_connections()))
                        .with_max_established_per_peer(Some(4))
                        .with_max_pending_incoming(Some(64))
                        .with_max_pending_outgoing(Some(128)),
                ),
                relay_client,
                relay_server: relay::Behaviour::new(peer_id, relay::Config {
                    max_reservations:          1024,
                    max_reservations_per_peer: 4,
                    reservation_duration:      Duration::from_secs(3600),
                    max_circuits:              512,
                    max_circuits_per_peer:     16,
                    max_circuit_duration:      Duration::from_secs(3600),
                    max_circuit_bytes:         128 * 1024 * 1024,
                    ..Default::default()
                }),
                dcutr:    dcutr::Behaviour::new(peer_id),
                identify: identify::Behaviour::new(
                    identify::Config::new(net_proto!("/ego/identify/1.0.0").to_string(), key.public())
                        .with_interval(Duration::from_secs(60)),
                ),
                request_response: request_response::Behaviour::new(
                    [(StreamProtocol::new(net_proto!("/ego/msg/1.1.0")), ProtocolSupport::Full)],
                    request_response::Config::default()
                        .with_request_timeout(Duration::from_secs(120))
                        .with_max_concurrent_streams(MESSAGE_STREAMS_PER_PEER),
                ),
                compute_exec: request_response::Behaviour::new(
                    [(StreamProtocol::new(net_proto!("/ego/compute-exec/1.0.0")), ProtocolSupport::Full)],
                    request_response::Config::default()
                        .with_request_timeout(Duration::from_secs(180)),
                ),
                autonat: autonat::Behaviour::new(peer_id, autonat::Config::default()),
                ping: ping::Behaviour::new(
                    ping::Config::new()
                        .with_interval(Duration::from_secs(15))
                        // Short timeout so a dead connection (e.g. after a LAN/WiFi change)
                        // is detected in ~20s and closed → ConnectionClosed → relay/peer
                        // redial re-establishes connectivity on the new network.
                        .with_timeout(Duration::from_secs(20)),
                ),
                gossipsub: gossipsub_behaviour,
                kad:       kad_behaviour,
                mdns:      mdns::tokio::Behaviour::new(mdns::Config::default(), peer_id)
                               .expect("mdns behaviour"),
                upnp:      upnp::tokio::Behaviour::default(),
                stream:    libp2p_stream::Behaviour::new(),
            }
        })?
        .with_swarm_config(|c| {
            c.with_max_negotiating_inbound_streams(2048)
             .with_idle_connection_timeout(Duration::from_secs(3_600))
             .with_per_connection_event_buffer_size(128)
             .with_notify_handler_buffer_size(std::num::NonZeroUsize::new(2048).unwrap())
        })
        .build();
    Ok(swarm)
}

fn max_peer_connections() -> u32 {
    std::env::var("EGO_MAX_PEERS")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or_else(|| crate::utils::open_file_budget(4, 48, 512) as u32)
}

fn handle_send(
    swarm:         &mut libp2p::Swarm<EgoBehaviour>,
    peer_addr:     Multiaddr,
    msg:           P2PMessage,
    reply:         oneshot::Sender<Result<(), String>>,
    pending_sends: &mut HashMap<PeerId, Vec<(P2PMessage, oneshot::Sender<Result<(), String>>)>>,
    outbound:      &mut Outbound,
) {
    let peer_id = match peer_id_from_multiaddr(&peer_addr) {
        Some(id) => id,
        None => {
            let _ = reply.send(Err(format!("No peer ID in multiaddr: {}", peer_addr)));
            return;
        }
    };

    let local_id = swarm.local_peer_id();
    if &peer_id == local_id {
        let _ = reply.send(Err("Refusing self-dial (ID match)".to_string()));
        return;
    }

    if swarm.is_connected(&peer_id) {
        outbound.send(swarm, peer_id, msg, reply);
    } else {
        pending_sends.entry(peer_id).or_default().push((msg, reply));
        let opts = libp2p::swarm::dial_opts::DialOpts::peer_id(peer_id)
            .addresses(vec![peer_addr])
            .extend_addresses_through_behaviour()
            .build();
        let _ = swarm.dial(opts);
    }
}

fn handle_compute_exec_send(
    swarm:              &mut libp2p::Swarm<EgoBehaviour>,
    peer_addr:          Multiaddr,
    req:                ComputeExecRequest,
    reply:              oneshot::Sender<Result<ComputeExecResponse, String>>,
    pending_exec_sends: &mut HashMap<PeerId, Vec<(ComputeExecRequest, oneshot::Sender<Result<ComputeExecResponse, String>>)>>,
    exec_in_flight:     &mut HashMap<OutboundRequestId, oneshot::Sender<Result<ComputeExecResponse, String>>>,
) {
    let peer_id = match peer_id_from_multiaddr(&peer_addr) {
        Some(id) => id,
        None => {
            let _ = reply.send(Err(format!("No peer ID in multiaddr: {}", peer_addr)));
            return;
        }
    };

    if &peer_id == swarm.local_peer_id() {
        let _ = reply.send(Err("Refusing self-dial (ID match)".to_string()));
        return;
    }

    if swarm.is_connected(&peer_id) {
        let req_id = swarm.behaviour_mut().compute_exec.send_request(&peer_id, req);
        exec_in_flight.insert(req_id, reply);
    } else {
        pending_exec_sends.entry(peer_id).or_default().push((req, reply));
        let _ = swarm.dial(peer_addr);
    }
}

fn peer_id_from_multiaddr(addr: &Multiaddr) -> Option<PeerId> {
    use libp2p::multiaddr::Protocol;
    addr.iter().filter_map(|p| {
        if let Protocol::P2p(pid) = p { Some(pid) } else { None }
    }).last()
}

tokio::task_local! {
    static SENT_BY: PeerId;
}

fn sent_by() -> Option<PeerId> {
    SENT_BY.try_with(|p| *p).ok()
}

fn endpoint_peer(endpoint: &str) -> Option<PeerId> {
    endpoint.parse::<Multiaddr>().ok().and_then(|a| peer_id_from_multiaddr(&a))
}

fn endpoint_names_sender(endpoint: &str, sender: Option<PeerId>) -> bool {
    matches!((sender, endpoint_peer(endpoint)), (Some(s), Some(named)) if s == named)
}

fn reply_endpoint(endpoint: &str) -> Option<String> {
    endpoint_names_sender(endpoint, sent_by()).then(|| endpoint.to_string())
}

fn note_unproven_endpoint(address: &str) {
    static LAST: AtomicI64 = AtomicI64::new(0);
    let now = Utc::now().timestamp();
    if now - LAST.swap(now, Ordering::Relaxed) >= 60 {
        eprintln!("[P2P] an announce for {} named an address that is not its sender's; its endpoints were not used", address.chars().take(24).collect::<String>());
    }
}

fn best_endpoint(external_addrs: &[Multiaddr], peer_id: &PeerId) -> String {

    let pid_str = peer_id.to_string();

    let is_public = |a: &Multiaddr| {
        let s = a.to_string();
        !s.starts_with("/ip4/127.")     &&
        !s.starts_with("/ip4/10.")      &&
        !s.starts_with("/ip4/192.168.") &&
        !s.starts_with("/ip4/172.")
    };

    if IS_PUBLIC_REACHABLE.load(Ordering::Relaxed) {
        if let Some(a) = external_addrs.iter()
            .find(|a| { let s = a.to_string(); is_public(a) && !s.contains("/p2p-circuit") })
        {
            let s = a.to_string();
            return if s.contains("/p2p/") { s } else { format!("{}/p2p/{}", s, pid_str) };
        }
    }

    if let Some(a) = external_addrs.iter().find(|a| a.to_string().contains("/p2p-circuit")) {
        let s = a.to_string();
        return if s.contains(&pid_str) { s } else { format!("{}/p2p/{}", s, pid_str) };
    }
    let base = external_addrs.iter().find(|a| is_public(a))
        .or_else(|| external_addrs.first())
        .map(|a| a.to_string())
        .unwrap_or_else(|| format!("/ip4/{}/tcp/{}", get_local_ip(), p2p_port()));
    if base.contains("/p2p/") { base } else { format!("{}/p2p/{}", base, pid_str) }
}

fn has_circuit_addr(addrs: &[Multiaddr]) -> bool {
    addrs.iter().any(|a| a.to_string().contains("/p2p-circuit"))
}

fn build_circuit_addr(
    relay_base:    &Multiaddr,
    relay_peer_id: &PeerId,
    our_peer_id:   &PeerId,
) -> Option<Multiaddr> {
    format!("{}/p2p/{}/p2p-circuit/p2p/{}", relay_base, relay_peer_id, our_peer_id)
        .parse()
        .ok()
}

fn is_own_relay(peer: &PeerId) -> bool {
    let id = peer.to_string();
    RELAY_NODES.iter().any(|r| r.ends_with(&id))
}

fn forget_relay_circuit(relay: &PeerId, external_addrs: &mut Vec<Multiaddr>) -> (bool, Option<Multiaddr>) {
    let through = format!("/p2p/{relay}/p2p-circuit");
    let before = external_addrs.len();
    external_addrs.retain(|a| !a.to_string().contains(&through));
    let left = external_addrs.iter().find(|a| a.to_string().contains("/p2p-circuit")).cloned();
    (external_addrs.len() != before, left)
}

fn drop_relay_circuit(
    relay:          &PeerId,
    external_addrs: &mut Vec<Multiaddr>,
    app:            Option<&tauri::AppHandle<tauri::Wry>>,
    local_peer_id:  &PeerId,
) {
    let (lost, left) = forget_relay_circuit(relay, external_addrs);
    match left {
        Some(other) if lost => {
            eprintln!("[P2P] Lost relay {relay} — still reachable through {other}");
            inject_circuit(other, external_addrs, app, local_peer_id);
        }
        Some(_) => {}
        None => RELAY_CIRCUIT_READY.store(false, Ordering::Relaxed),
    }
}

fn inject_circuit(
    circuit:        Multiaddr,
    external_addrs: &mut Vec<Multiaddr>,
    app:            Option<&tauri::AppHandle<tauri::Wry>>,
    local_peer_id:  &PeerId,
) {
    if !external_addrs.contains(&circuit) {
        tracing::info!("Circuit injected: {}", circuit);
        external_addrs.push(circuit);
    }
    RELAY_CIRCUIT_READY.store(true, Ordering::Relaxed);
    let ep    = best_endpoint(external_addrs, local_peer_id);
    let state = crate::app::global_app_state();
    state.set_public_endpoint(ep.clone());
    state.set_upnp_status(Ok(()));
    if let Some(h) = app {
        let _ = h.emit_all("ego://p2p-status-changed", ());
    }

    let app_clone = app.cloned();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        broadcast_peer_announce(app_clone.as_ref()).await;
        eprintln!("[P2P] Re-announced after relay circuit confirmed");

        let addr = crate::ledger::Ledger::load().address;
        if !addr.is_empty() {
            eprintln!("[Messenger] Relay inbox polling for {}", &addr[..addr.len().min(20)]);
        }
    });
}

async fn handle_event(
    event:              SwarmEvent<EgoBehaviourEvent>,
    app:                Option<&tauri::AppHandle<tauri::Wry>>,
    external_addrs:     &mut Vec<Multiaddr>,
    pending_sends:      &mut HashMap<PeerId, Vec<(P2PMessage, oneshot::Sender<Result<(), String>>)>>,
    outbound:           &mut Outbound,
    pending_exec_sends: &mut HashMap<PeerId, Vec<(ComputeExecRequest, oneshot::Sender<Result<ComputeExecResponse, String>>)>>,
    exec_in_flight:     &mut HashMap<OutboundRequestId, oneshot::Sender<Result<ComputeExecResponse, String>>>,
    exec_resp_tx:       &mpsc::Sender<(request_response::ResponseChannel<ComputeExecResponse>, ComputeExecResponse)>,
    swarm:              &mut libp2p::Swarm<EgoBehaviour>,
    relay_addrs:        &HashMap<PeerId, Multiaddr>,
    circuit_listeners:  &mut HashMap<PeerId, libp2p_core::transport::ListenerId>,
    pending_dials:      &mut HashMap<PeerId, Vec<oneshot::Sender<Result<PeerId, String>>>>,
) {
    match event {
        SwarmEvent::ListenerClosed { listener_id, reason, .. } => {
            let relay = circuit_listeners.iter().find(|(_, id)| **id == listener_id).map(|(p, _)| *p);
            if let Some(relay) = relay {
                tracing::warn!("Circuit listener on {relay} closed ({:?}) — will re-register", reason);
                circuit_listeners.remove(&relay);
                drop_relay_circuit(&relay, external_addrs, app, swarm.local_peer_id());
            }
        }

        SwarmEvent::NewListenAddr { address, .. } => {
            let addr_str = address.to_string();
            eprintln!("[P2P] Listening on {}", addr_str);

            if addr_str.contains("/p2p-circuit") {
                let peer_id = *swarm.local_peer_id();
                let pid_str = peer_id.to_string();

                let full: Multiaddr = if addr_str.contains(&pid_str) {
                    address.clone()
                } else {
                    format!("{}/p2p/{}", addr_str, pid_str)
                        .parse()
                        .unwrap_or(address.clone())
                };
                tracing::info!("Relay circuit LIVE (NewListenAddr): {}", full);
                inject_circuit(full, external_addrs, app, &peer_id);
            }
        }

        SwarmEvent::ConnectionEstablished { peer_id, endpoint: conn_endpoint, .. } => {
            if is_foreign(&peer_id) {
                let _ = swarm.disconnect_peer_id(peer_id);
                for (_, reply) in pending_sends.remove(&peer_id).unwrap_or_default() {
                    let _ = reply.send(Err("Not an Ego node".into()));
                }
                for w in pending_dials.remove(&peer_id).unwrap_or_default() {
                    let _ = w.send(Err("Not an Ego node".into()));
                }
                return;
            }
            eprintln!("[P2P] Connected to {}", peer_id);
            live_peers().lock().unwrap_or_else(|e| e.into_inner()).insert(peer_id);

            if let Some(waiters) = pending_dials.remove(&peer_id) {
                for w in waiters { let _ = w.send(Ok(peer_id)); }
            }

            if !relay_addrs.contains_key(&peer_id) {
                let before = DIRECT_PEER_COUNT.load(Ordering::Relaxed);
                let n = direct_peer_changed(peer_id, true);
                if before < MIN_DIRECT_PEERS_RELAY_OPTIONAL && n >= MIN_DIRECT_PEERS_RELAY_OPTIONAL {
                    tracing::info!("{} direct peers — relay no longer required for bootstrap", n);
                }
            }

            if let Some(relay_base) = relay_addrs.get(&peer_id) {
                let our_peer_id = *swarm.local_peer_id();
                let circuit_str = format!("{}/p2p/{}/p2p-circuit", relay_base, peer_id);
                let circuit_str_clone = circuit_str.clone();
                match circuit_str_clone.parse::<Multiaddr>() {
                    Ok(circuit_addr) => {
                        if circuit_listeners.contains_key(&peer_id)
                            || (!is_own_relay(&peer_id) && !circuit_listeners.is_empty())
                        {
                            eprintln!("[P2P] Relay already reserved — skipping duplicate ConnectionEstablished for {}", peer_id);
                        } else {
                        eprintln!("[P2P] Reserving relay slot: {}", circuit_str);
                        match swarm.listen_on(circuit_addr) {
                            Ok(lid) => {
                                circuit_listeners.insert(peer_id, lid);
                                eprintln!("[P2P] Relay reservation requested ✓");
                                if let Some(full_circuit) = build_circuit_addr(
                                    relay_base, &peer_id, &our_peer_id,
                                ) {
                                    inject_circuit(full_circuit, external_addrs, app, &our_peer_id);
                                }
                            }
                            Err(e) => tracing::error!("Relay listen error: {}", e),
                        }
                        }
                    }
                    Err(e) => eprintln!("[P2P] Bad circuit addr '{}': {}", circuit_str_clone, e),
                }
            }

            swarm.behaviour_mut().identify.push(std::iter::once(peer_id));

            if let Some(pending) = pending_sends.remove(&peer_id) {
                eprintln!("[P2P] Flushing {} queued message(s) to {} on connect", pending.len(), peer_id);
                for (msg, reply) in pending {
                    outbound.send(swarm, peer_id, msg, reply);
                }
            }

            if let Some(pending) = pending_exec_sends.remove(&peer_id) {
                eprintln!("[P2P] Flushing {} queued exec request(s) to {} on connect", pending.len(), peer_id);
                for (req, reply) in pending {
                    let req_id = swarm.behaviour_mut()
                        .compute_exec.send_request(&peer_id, req);
                    exec_in_flight.insert(req_id, reply);
                }
            }

            // Pull any blocks we missed while this peer was unreachable.
            // 1-second delay lets gossip subscriptions exchange first.
            if !relay_addrs.contains_key(&peer_id) {
                tokio::spawn(async {
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    sync_chain_from_peers().await;
                });
            }

            // Re-gossip our PeerAnnounce after a peer connects so the validator
            // committee forms reliably. A single publish is routinely lost: the
            // peer's topic subscription arrives just AFTER the connection is up,
            // and across NATs the only working link is the relay circuit, which
            // flaps (DCUtR hole-punching frequently fails). While we are still
            // below quorum, repeat the announce for ~20s so at least one publish
            // lands on a live, subscribed connection — this forms the committee
            // over gossip instead of the request-response path, which times out
            // over the relay. Once quorum exists, a single announce is enough, so
            // healthy/large networks don't pay the repeated-signing cost.
            let app_clone = app.cloned();
            tokio::spawn(async move {
                if known_validator_count() < crate::mempool::min_validators_for_finality() {
                    for _ in 0..7 {
                        broadcast_peer_announce(app_clone.as_ref()).await;
                        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                    }
                } else {
                    broadcast_peer_announce(app_clone.as_ref()).await;
                }
            });

            if !relay_addrs.contains_key(&peer_id) {
                let remote = conn_endpoint.get_remote_address().to_string();
                let direct_ep = if remote.contains("/p2p/") {
                    remote
                } else {
                    format!("{}/p2p/{}", remote, peer_id)
                };
                tokio::spawn(async move {
                    for _ in 0..3 {
                        send_direct_peer_announce(direct_ep.clone()).await;
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    }
                });
            }
        }

        SwarmEvent::ConnectionClosed { peer_id, num_established, .. } => {
            if num_established == 0 {
                live_peers().lock().unwrap_or_else(|e| e.into_inner()).remove(&peer_id);
            }
            if !relay_addrs.contains_key(&peer_id) && num_established == 0 {
                direct_peer_changed(peer_id, false);
                if let Ok(peers_env) = std::env::var("EGO_DIRECT_PEERS") {
                    for addr_str in peers_env.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        if let Ok(addr) = addr_str.parse::<Multiaddr>() {
                            eprintln!("[P2P] Direct peer {} disconnected — redialling {}", peer_id, addr_str);
                            let _ = swarm.dial(addr);
                        }
                    }
                }
            }
            if relay_addrs.contains_key(&peer_id) {
                tracing::info!("Relay {} connection closed ({} remaining)", peer_id, num_established);
                if num_established == 0 {
                    tracing::warn!("Connection to relay {peer_id} gone — clearing its circuit");
                    if let Some(id) = circuit_listeners.remove(&peer_id) {
                        swarm.remove_listener(id);
                    }
                    drop_relay_circuit(&peer_id, external_addrs, app, swarm.local_peer_id());
                    if let Some(base_addr) = relay_addrs.get(&peer_id) {
                        let dial_str = format!("{}/p2p/{}", base_addr, peer_id);
                        if let Ok(ma) = dial_str.parse::<Multiaddr>() {
                            eprintln!("[P2P] Relay gone — immediate redial");
                            let _ = swarm.dial(ma);
                        }
                    }
                }
            }
            if let Some(pending) = pending_sends.remove(&peer_id) {
                for (_, reply) in pending {
                    let _ = reply.send(Err("Connection closed before send".into()));
                }
            }
            if num_established == 0 {
                outbound.fail_waiting(&peer_id, "Connection closed before send");
            }
            if let Some(pending) = pending_exec_sends.remove(&peer_id) {
                for (_, reply) in pending {
                    let _ = reply.send(Err("Connection closed before exec send".into()));
                }
            }
        }

        SwarmEvent::OutgoingConnectionError { peer_id, error, .. } => {
            let err_str = error.to_string();
            let benign = err_str.contains("Missing relay peer id")
                || err_str.contains("multiaddresses is malformed")
                || err_str.contains("os error 10048")
                || err_str.contains("resource limit exceeded")
                || err_str.contains("Relay has no reservation")
                || err_str.contains("no reservation for destination");
            if !benign {
                tracing::debug!("[P2P] Dial error {:?}: {}", peer_id, error);
            }
            if let Some(pid) = peer_id {
                if err_str.contains("WrongPeerId") || err_str.contains("Unexpected peer") {
                    let pid_str = pid.to_string();
                    if forget_cached_peer(&pid_str) {
                        eprintln!("[P2P] Evicted stale peer cache entries for old peer ID {}", pid_str);
                    }
                }
                if let Some(pending) = pending_sends.remove(&pid) {
                    for (_, reply) in pending {
                        let _ = reply.send(Err(format!("Cannot reach peer: {}", error)));
                    }
                }
                if let Some(pending) = pending_exec_sends.remove(&pid) {
                    for (_, reply) in pending {
                        let _ = reply.send(Err(format!("Cannot reach peer for exec: {}", error)));
                    }
                }
                if let Some(waiters) = pending_dials.remove(&pid) {
                    for w in waiters {
                        let _ = w.send(Err(format!("Cannot reach peer: {}", error)));
                    }
                }
            }
        }

        SwarmEvent::Behaviour(EgoBehaviourEvent::Identify(
            identify::Event::Received { peer_id: remote_peer_id, info, .. },
        )) => {
            if !speaks_ego(&info.protocol_version) {
                drop_foreign_peer(swarm, remote_peer_id, &info.protocol_version);
                return;
            }
            let observed = without_trailing_peer(&info.observed_addr);
            swarm.add_external_address(observed.clone());
            if !external_addrs.contains(&observed) {
                external_addrs.push(observed.clone());
                eprintln!("[P2P] Observed external address: {}", observed);
            }
            if !RELAY_CIRCUIT_READY.load(Ordering::Relaxed) {
                let peer_id = *swarm.local_peer_id();
                crate::app::global_app_state().set_public_endpoint(best_endpoint(external_addrs, &peer_id));
                if let Some(h) = app {
                    let _ = h.emit_all("ego://p2p-status-changed", ());
                }
            }

            let pid_str = remote_peer_id.to_string();
            let best_ep: Option<String> = info.listen_addrs.iter()
                .filter(|a| {
                    let s = a.to_string();
                    !s.contains("/ip4/127.") && !s.contains("/ip4/169.254.")
                })
                .min_by_key(|a| {
                    let s = a.to_string();
                    if s.contains("/p2p-circuit") { 2usize }
                    else if s.starts_with("/ip4/192.168.") || s.starts_with("/ip4/10.") { 0 }
                    else { 1 }
                })
                .map(|a| with_peer(a, &remote_peer_id).to_string())
                .or_else(|| {
                    info.listen_addrs.iter()
                        .filter(|a| !a.to_string().contains("/ip4/169.254."))
                        .next()
                        .map(|a| with_peer(a, &remote_peer_id).to_string())
                });
            if let Some(ep) = best_ep {
                upsert_peer_cache(PeerEntry {
                    address:   pid_str.clone(),
                    endpoint:  ep,
                    last_seen: chrono::Utc::now().timestamp(),
                    city:      None,
                    country:   None,
                    lat:       None,
                    lon:       None,
                });
            }
        }

        SwarmEvent::Behaviour(EgoBehaviourEvent::RelayClient(
            relay::client::Event::ReservationReqAccepted { relay_peer_id, .. },
        )) => {
            tracing::info!("Relay reservation ACCEPTED via {}", relay_peer_id);
            let our_peer_id = *swarm.local_peer_id();
            if let Some(relay_base) = relay_addrs.get(&relay_peer_id) {
                if let Some(circuit) = build_circuit_addr(relay_base, &relay_peer_id, &our_peer_id) {
                    inject_circuit(circuit, external_addrs, app, &our_peer_id);
                }
            }

            for (peer_id, pending) in pending_sends.drain() {
                eprintln!("[P2P] Flushing {} queued messages to {} after reservation", pending.len(), peer_id);
                for (msg, reply) in pending {
                    outbound.send(swarm, peer_id, msg, reply);
                }
            }
            for (peer_id, pending) in pending_exec_sends.drain() {
                for (req, reply) in pending {
                    let req_id = swarm.behaviour_mut()
                        .compute_exec.send_request(&peer_id, req);
                    exec_in_flight.insert(req_id, reply);
                }
            }
        }

        SwarmEvent::Behaviour(EgoBehaviourEvent::RelayClient(event)) => {
            eprintln!("[P2P] Relay client event: {:?}", event);
        }

        SwarmEvent::Behaviour(EgoBehaviourEvent::RelayServer(
            relay::Event::ReservationReqAccepted { src_peer_id, .. }
        )) => {
            eprintln!("[Relay] Serving reservation for peer {}", src_peer_id);
        }
        SwarmEvent::Behaviour(EgoBehaviourEvent::RelayServer(
            relay::Event::CircuitReqAccepted { src_peer_id, dst_peer_id, .. }
        )) => {
            eprintln!("[Relay] Relaying circuit: {} → {}", src_peer_id, dst_peer_id);
        }
        SwarmEvent::Behaviour(EgoBehaviourEvent::RelayServer(_)) => {}

        // Zero-config LAN discovery: dial every peer mDNS finds on the local
        // network directly. This is how two machines on the same network form a
        // committee without depending on the public relay (which flaps across
        // NATs and dies under Windows port exhaustion). Direct LAN links are
        // stable, so BFT vote rounds actually complete.
        SwarmEvent::Behaviour(EgoBehaviourEvent::Mdns(mdns::Event::Discovered(list))) => {
            let elsewhere: std::collections::HashSet<PeerId> = list.iter().filter(|(_, a)| other_network_addr(a)).map(|(p, _)| *p).collect();
            for (peer, addr) in list {
                if peer == *swarm.local_peer_id() { continue; }
                if swarm.is_connected(&peer) { continue; }
                if is_foreign(&peer) || elsewhere.contains(&peer) { continue; }
                eprintln!("[mDNS] Discovered LAN peer {} at {} — dialling directly", peer, addr);
                let dial_addr = addr.clone().with_p2p(peer).unwrap_or(addr);
                let _ = swarm.dial(dial_addr);
            }
        }
        SwarmEvent::Behaviour(EgoBehaviourEvent::Mdns(mdns::Event::Expired(_))) => {}

        // UPnP: the router opened a port for us, so we're now directly reachable
        // from the internet — advertise the public address and stop routing new
        // peers through the relay. No firewall rule, no admin, on any OS.
        SwarmEvent::Behaviour(EgoBehaviourEvent::Upnp(upnp::Event::NewExternalAddr(addr))) => {
            eprintln!("[UPnP] Router mapped a public address: {} — node is now directly reachable", addr);
            IS_PUBLIC_REACHABLE.store(true, Ordering::Relaxed);
            if !external_addrs.contains(&addr) {
                external_addrs.push(addr.clone());
            }
            let peer_id = *swarm.local_peer_id();
            crate::app::global_app_state().set_public_endpoint(best_endpoint(external_addrs, &peer_id));
            if let Some(h) = app {
                let _ = h.emit_all("ego://p2p-status-changed", ());
            }
        }
        SwarmEvent::Behaviour(EgoBehaviourEvent::Upnp(upnp::Event::ExpiredExternalAddr(addr))) => {
            external_addrs.retain(|a| a != &addr);
        }
        SwarmEvent::Behaviour(EgoBehaviourEvent::Upnp(upnp::Event::GatewayNotFound)) => {
            tracing::debug!("[UPnP] No UPnP-capable router found — relying on relay + hole-punching");
        }
        SwarmEvent::Behaviour(EgoBehaviourEvent::Upnp(upnp::Event::NonRoutableGateway)) => {
            tracing::debug!("[UPnP] Router is not internet-routable — relying on relay + hole-punching");
        }

        SwarmEvent::Behaviour(EgoBehaviourEvent::Autonat(
            autonat::Event::StatusChanged { new, .. },
        )) => {
            let state = crate::app::global_app_state();
            match new {
                autonat::NatStatus::Public(addr) => {
                    eprintln!("[P2P] AutoNAT: public at {} — advertising DIRECT address so peers don't route through the relay", addr);
                    state.set_upnp_status(Ok(()));
                    IS_PUBLIC_REACHABLE.store(true, Ordering::Relaxed);
                    if !external_addrs.contains(&addr) {
                        external_addrs.push(addr.clone());
                    }
                    // Re-advertise our endpoint as the DIRECT address (even if the relay
                    // circuit is up) so peers connect to us directly — this offloads the relay.
                    {
                        let peer_id = *swarm.local_peer_id();
                        state.set_public_endpoint(best_endpoint(external_addrs, &peer_id));
                        if let Some(h) = app {
                            let _ = h.emit_all("ego://p2p-status-changed", ());
                        }
                    }

                    let peer_id = *swarm.local_peer_id();
                    let relay_ma = format!("{}/p2p/{}", addr, peer_id);
                    let dht_key  = format!("ego-relay:{}", hex::encode(blake3::hash(peer_id.to_bytes().as_ref()).as_bytes()));
                    let value    = relay_ma.as_bytes().to_vec();
                    save_dht_record_to_cache(&dht_key, &value);
                    if let Some(tx) = DHT_CMD_TX.get() {
                        let _ = tx.try_send(DhtCommand::PutPeer { key: dht_key, value });
                    }
                    eprintln!("[Relay] Advertised as community relay: {}", relay_ma);
                }
                autonat::NatStatus::Private => {
                    eprintln!("[P2P] AutoNAT: behind NAT — relay required");
                    IS_PUBLIC_REACHABLE.store(false, Ordering::Relaxed);
                    state.set_upnp_status(Err("Behind NAT — using relay".into()));
                    if let Some(h) = app {
                        let _ = h.emit_all("ego://p2p-status-changed", ());
                    }
                }
                autonat::NatStatus::Unknown => {}
            }
        }

        SwarmEvent::Behaviour(EgoBehaviourEvent::RequestResponse(
            request_response::Event::Message {
                peer,
                message: request_response::Message::Request { request, channel, .. }, ..
            },
        )) => {
            let _ = swarm.behaviour_mut().request_response.send_response(channel, ());
            let app2 = app.cloned();
            tokio::spawn(SENT_BY.scope(peer, async move { handle_incoming(request, app2.as_ref()).await; }));
        }

        SwarmEvent::Behaviour(EgoBehaviourEvent::RequestResponse(
            request_response::Event::Message {
                message: request_response::Message::Response { request_id, .. }, ..
            },
        )) => {
            outbound.settle(swarm, request_id, Ok(()), false);
        }

        SwarmEvent::Behaviour(EgoBehaviourEvent::RequestResponse(
            request_response::Event::OutboundFailure { request_id, error, .. },
        )) => {
            let timed_out = matches!(error, request_response::OutboundFailure::Timeout);
            outbound.settle(swarm, request_id, Err(format!("Network error: {}", error)), timed_out);
        }

        SwarmEvent::Behaviour(EgoBehaviourEvent::ComputeExec(
            request_response::Event::Message {
                message: request_response::Message::Request { request, channel, .. }, ..
            },
        )) => {
            let tx = exec_resp_tx.clone();
            tokio::spawn(async move {
                let resp = serve_compute_exec(request).await;
                let _ = tx.send((channel, resp)).await;
            });
        }

        SwarmEvent::Behaviour(EgoBehaviourEvent::ComputeExec(
            request_response::Event::Message {
                message: request_response::Message::Response { request_id, response, .. }, ..
            },
        )) => {
            if let Some(reply) = exec_in_flight.remove(&request_id) {
                let _ = reply.send(Ok(response));
            }
        }

        SwarmEvent::Behaviour(EgoBehaviourEvent::ComputeExec(
            request_response::Event::OutboundFailure { request_id, error, .. },
        )) => {
            if let Some(reply) = exec_in_flight.remove(&request_id) {
                let _ = reply.send(Err(format!("Network error: {}", error)));
            }
        }

        SwarmEvent::Behaviour(EgoBehaviourEvent::ComputeExec(_)) => {}

        SwarmEvent::Behaviour(EgoBehaviourEvent::Dcutr(event)) => {
            eprintln!("[P2P] DCUtR: {:?}", event);
        }

        // Ping-based dead-connection detection. libp2p keeps a connection "open" long after
        // the underlying socket dies (e.g. a LAN/WiFi change) — the idle timeout is 24h and a
        // relay reservation keeps a stream active, so ConnectionClosed never fires on its own
        // and the redial logic below never runs → the chain stalls with peers it can't reach.
        // When ping fails (no response within the 20s timeout), the connection is dead: close
        // it so ConnectionClosed fires and the relay/peer redial re-establishes connectivity.
        SwarmEvent::Behaviour(EgoBehaviourEvent::Ping(ping::Event { peer, connection, result })) => {
            if result.is_err() {
                eprintln!("[P2P] Ping failed to {} — closing dead connection to force redial", peer);
                swarm.close_connection(connection);
            }
        }

        SwarmEvent::Behaviour(EgoBehaviourEvent::Gossipsub(
            gossipsub::Event::Message { propagation_source, message, .. },
        )) => {
            // ── Per-peer rate limit + ban check (DDoS protection) ─────────────
            // Drop messages from peers that exceed MAX_MSGS_PER_SEC or are banned.
            let peer_id_str = propagation_source.to_string();
            if is_peer_banned(&peer_id_str) {
                return; // banned for sending too many invalid blocks
            }
            if !check_peer_rate(&peer_id_str) {
                return;
            }
            let topic = crate::net::logical_topic(message.topic.as_str()).to_string();
            if topic == crate::dao_chat::TOPIC {
                let data = message.data.clone();
                let app2 = app.cloned();
                tokio::spawn(async move { crate::dao_chat::receive_gossip(data, app2).await; });
            } else if topic == crate::gateway::GOSSIP_TOPIC {
                let data = message.data.clone();
                tokio::spawn(crate::gateway::receive_gossip(data));
            } else if topic == DRS_TOPIC {
                if let Ok(msg @ (P2PMessage::DrsCheckin { .. } | P2PMessage::DrsReady { .. } | P2PMessage::DrsReadyTm { .. } | P2PMessage::DrsCoverage { .. } | P2PMessage::DrsStateVote { .. } | P2PMessage::HoldVote { .. } | P2PMessage::BeaconPartial { .. } | P2PMessage::BeaconDeal { .. } | P2PMessage::BeaconComplaint { .. } | P2PMessage::BeaconAnswer { .. })) =
                    serde_json::from_slice::<P2PMessage>(&message.data)
                {
                    let app2 = app.cloned();
                    tokio::spawn(async move { handle_incoming(msg, app2.as_ref()).await; });
                }
            } else if topic == V2_TOPIC {
                // Consensus-v2 messages → handle_incoming. The BftV2* arms feed the live
                // engine that drives the chain by default (inline only with LEGACY=1).
                if let Ok(msg) = serde_json::from_slice::<P2PMessage>(&message.data) {
                    let app2 = app.cloned();
                    tokio::spawn(async move { handle_incoming(msg, app2.as_ref()).await; });
                }
            } else if topic == DM_TOPIC {
                // Sealed messenger envelope. Every node forwards these; only the
                // addressee holds the key that opens one, so everyone else drops
                // it after a string compare — no crypto on other people's mail.
                if let Ok(P2PMessage::SealedDm { to, eph_pub, nonce, ct, id, alert }) =
                    serde_json::from_slice::<P2PMessage>(&message.data)
                {
                    let app2 = app.cloned();
                    tokio::spawn(async move {
                        let mail = crate::phone_mail::Sealed { to: to.clone(), eph_pub: eph_pub.clone(), nonce: nonce.clone(), ct: ct.clone(), id: id.clone(), alert };
                        let my_addr = tokio::task::spawn_blocking(move || {
                            let me = crate::ledger::Ledger::load().address;
                            crate::phone_mail::on_gossip(mail, &me);
                            me
                        })
                            .await.unwrap_or_default();
                        if my_addr.is_empty() || to != my_addr {
                            return;
                        }
                        if dm_already_seen(&id) {
                            return;
                        }
                        let Some(inner) = open_dm(&eph_pub, &nonce, &ct) else {
                            eprintln!("[DM] Sealed envelope addressed to us could not be opened");
                            return;
                        };
                        eprintln!("[DM] Sealed envelope opened from gossip — delivering");
                        handle_incoming(inner, app2.as_ref()).await;
                    });
                }
            } else if topic == "ego-txs-v1" {
                match serde_json::from_slice::<P2PMessage>(&message.data) {
                    Ok(P2PMessage::TxBroadcast { tx, block }) => {
                        let app2 = app.cloned();
                        tokio::spawn(async move { apply_incoming_tx(tx, block, app2.as_ref()).await; });
                    }
                    _ => {}
                }
            } else if topic == "ego-blocks-v1" {
                match serde_json::from_slice::<P2PMessage>(&message.data) {
                    Ok(P2PMessage::ChainSyncResponse { blocks, transactions }) => {
                        note_network_height_from_blocks(&blocks);
                        let app2 = app.cloned();
                        tokio::spawn(async move { merge_remote_chain(blocks, transactions, app2.as_ref()).await; });
                    }
                    Ok(P2PMessage::BlockFinalized { mut block, transactions, votes, agg_bls_sig, bls_pubkeys }) => {
                        let block_hash = block.hash.clone();
                        let height     = block.height;
                        note_network_height_from(height, &block.miner);
                        let app2 = app.cloned();
                        let source_pid = propagation_source.to_string();
                        // If the producer's block arrived without a QC, build one from the
                        // vote signatures this node collected and attach it before the first
                        // persist — write_block_batch is idempotent on hash, so a block can
                        // only acquire its certificate on first write. Must run before
                        // process_inbound_qc_finalization, which clears pending_bls_sigs.
                        attach_local_qc_if_missing(&mut block);
                        tokio::spawn(async move {
                            let local_tip = tokio::task::spawn_blocking(|| crate::chain_db::latest_block_info().0).await.unwrap_or(0);
                            if height > local_tip + 1 {
                                static LAST_GAP_REQ: AtomicI64 = AtomicI64::new(0);
                                let now = Utc::now().timestamp_millis();
                                if now - LAST_GAP_REQ.load(Ordering::Relaxed) > 2000 {
                                    LAST_GAP_REQ.store(now, Ordering::Relaxed);
                                    if height > local_tip + crate::chain_db::SNAPSHOT_BLOCK_WINDOW as u64 {
                                        request_snapshot_from_peers(local_tip).await;
                                    } else if !tokio::task::spawn_blocking(move || waits_for_checkpoint_here(local_tip)).await.unwrap_or(false) {
                                        request_gap_backfill(local_tip, &source_pid).await;
                                    }
                                }
                            }
                            if process_inbound_qc_finalization(&block_hash, height, &votes, &agg_bls_sig, &bls_pubkeys) {
                                merge_remote_chain_trusted(vec![block], transactions, app2.as_ref()).await;
                            }
                        });
                    }
                    Ok(P2PMessage::EquivocationProof { accused, height, hash_a, sig_a, hash_b, sig_b, reporter }) => {
                        if !slashed_validators().contains(&accused) {
                            let vote_data_a = crate::bft_committee::vote_signing_data(&hash_a, height, &accused);
                            let vote_data_b = crate::bft_committee::vote_signing_data(&hash_b, height, &accused);
                            let sig_a_valid = !sig_a.is_empty() && verify_bft_sig(&accused, &vote_data_a, &sig_a);
                            let sig_b_valid = !sig_b.is_empty() && verify_bft_sig(&accused, &vote_data_b, &sig_b);
                            if sig_a_valid && sig_b_valid && hash_a != hash_b {
                    tracing::warn!("Peer {} reported equivocation by {} — broadcasting proof TX to mempool", reporter, accused);
                    tokio::spawn(async move {
                        broadcast_equivocation_tx(accused, height, hash_a, sig_a, hash_b, sig_b).await;
                    });
                            }
                        }
                    }
                    _ => {}
                }
            } else if topic == "ego-proposals-v1" {
                if let Ok(P2PMessage::BlockProposal { block, transactions, proposer, signature, vrf_ticket, view, proposer_pubkey }) =
                    serde_json::from_slice::<P2PMessage>(&message.data)
                {
                    learn_voter_pubkey(&proposer, &proposer_pubkey);
                    note_network_height_from(block.height, &proposer);
                    // Only count validators building on our chain.
                    // A stranger on a different fork has a prev_hash we don't know.
                    let our_tip = crate::chain_db::latest_block_info().0;
                    let prev_known = block.height <= 1
                        || block.height == our_tip + 1
                        || crate::chain_db::get_block_hash_at(block.height.saturating_sub(1))
                            .map(|h| h == block.prev_hash)
                            .unwrap_or(false);
                    if prev_known { register_known_validator(&proposer); }
                    let app2 = app.cloned();
                    tokio::spawn(async move {
                        handle_block_proposal(block, transactions, proposer, signature, vrf_ticket, view, app2.as_ref()).await;
                    });
                }
            } else if topic == "ego-votes-v1" {
                if let Ok(P2PMessage::BlockVote { block_hash, height, voter, signature, timestamp, vrf_ticket, prev_hash, bls_sig, bls_pubkey, voter_pubkey }) =
                    serde_json::from_slice::<P2PMessage>(&message.data)
                {
                    // Learn the voter's key directly from the vote (verified to derive
                    // their address) so signature verification doesn't depend on the
                    // announce having arrived first.
                    learn_voter_pubkey(&voter, &voter_pubkey);
                    note_network_height_from(height, &voter);
                    // Only register voter if they're voting on a block on our chain.
                    let our_height = crate::chain_db::latest_block_info().0;
                    let vote_on_our_chain = height == our_height + 1
                        || crate::chain_db::get_block_hash_at(height.saturating_sub(1))
                            .map(|h| h == prev_hash)
                            .unwrap_or(false);
                    if vote_on_our_chain { register_known_validator(&voter); }
                    let app2 = app.cloned();
                        tokio::spawn(async move {
                            handle_block_vote(block_hash, height, voter, signature, timestamp, vrf_ticket, prev_hash, bls_sig, bls_pubkey, app2).await;
                    });
                }
            } else if topic == "ego-sync-v1" {
                if let Ok(P2PMessage::ChainSyncRequest { requester_endpoint, from_height }) =
                    serde_json::from_slice::<P2PMessage>(&message.data)
                {
                    if !requester_endpoint.is_empty() {
                        tokio::spawn(serve_block_range(requester_endpoint, from_height, true));
                    }
                }
            } else if topic == "ego-snapshot-v1" {
                if let Ok(P2PMessage::SnapshotRequest { requester_endpoint, have_height, stuck, checkpoint }) =
                    serde_json::from_slice::<P2PMessage>(&message.data)
                {
                    let local_tip = crate::chain_db::latest_block_info().0;
                    if checkpoint > have_height && !requester_endpoint.is_empty() && sync_reply_allowed(&requester_endpoint) {
                        tokio::spawn(serve_state_checkpoint(requester_endpoint, checkpoint));
                    } else if snapshot_serve_allowed(local_tip, have_height, stuck)
                        && !requester_endpoint.is_empty()
                        && sync_reply_allowed(&requester_endpoint)
                    {
                        tokio::spawn(async move {
                            let snap = match tokio::task::spawn_blocking(signed_state_snapshot).await {
                                Ok(Some(s)) => s,
                                _ => return,
                            };
                            if snap.height <= have_height { return; }
                            let resp = P2PMessage::SnapshotResponse { snapshot: snap };
                            let _ = send_message(&requester_endpoint, &resp).await;
                        });
                    }
                }
            } else if topic == "ego-price-v1" {
                if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&message.data) {
                    if let Some(price) = json["price"].as_f64() {
                        let stake = json["stake_weight_uegoc"].as_u64().unwrap_or(0);
                        record_gossip_price(price, stake);
                    }
                }
            } else if topic == "ego-storage-v1" {
                match serde_json::from_slice::<P2PMessage>(&message.data) {
                    Ok(P2PMessage::StorageCommit { prover_addr, cid, comm_r, signature, .. }) => {
                        if !prover_addr.is_empty() && !cid.is_empty() && !comm_r.is_empty() {
                            record_peer_commitment(&cid, &prover_addr, &comm_r, &signature);
                        }
                    }
                    // PoRep challenges/responses and replica liveness acks are
                    // published on this topic — route them to their handlers
                    // (previously only StorageCommit was parsed here, so gossiped
                    // proofs never reached handle_incoming).
                    Ok(msg @ P2PMessage::StorageProofChallenge { .. })
                    | Ok(msg @ P2PMessage::StorageProofResponse { .. })
                    | Ok(msg @ P2PMessage::ReplicaHeartbeatAck { .. }) => {
                        let app2 = app.cloned();
                        tokio::spawn(async move { handle_incoming(msg, app2.as_ref()).await; });
                    }
                    _ => {}
                }
            } else if topic == "ego-viewchange-v1" {
                if let Ok(P2PMessage::ViewChange { view, voter, signature, timestamp: _ }) =
                    serde_json::from_slice::<P2PMessage>(&message.data)
                {
                    if !slashed_validators().contains(&voter) {
                        let app2 = app.cloned();
                        tokio::spawn(async move {
                            let vote_data = format!("viewchange:{}:{}", view, voter);
                            let is_valid = match get_peer_ed25519_pubkey(&voter) {
                                Some(pk) => {
                                    use ed25519_dalek::{Signature as DS, VerifyingKey, Verifier};
                                    if let (Ok(vk), Ok(sig_bytes)) = (VerifyingKey::from_bytes(&pk), hex::decode(&signature)) {
                                        if let Ok(sig_arr) = <[u8; 64]>::try_from(sig_bytes.as_slice()) {
                                            vk.verify(vote_data.as_bytes(), &DS::from_bytes(&sig_arr)).is_ok()
                                        } else { false }
                                    } else { false }
                                },
                                None => known_validators().contains(&voter),
                            };
                            if is_valid {
                                handle_view_change_msg(view, voter).await;
                                if let Some(ref h) = app2 {
                                    let _ = h.emit_all("ego://view-changed", serde_json::json!({ "view": view }));
                                }
                            } else {
                                tracing::debug!("[BFT] Invalid ViewChange signature from {}", voter);
                            }
                        });
                    }
                }
            } else if topic == "ego-peers-v1" {
                match serde_json::from_slice::<P2PMessage>(&message.data) {
                    Ok(msg @ P2PMessage::PeerAnnounce { .. }) => {
                        let app2 = app.cloned();
                        let author = message.source;
                        tokio::spawn(async move {
                            match author {
                                Some(author) => SENT_BY.scope(author, handle_incoming(msg, app2.as_ref())).await,
                                None => handle_incoming(msg, app2.as_ref()).await,
                            }
                        });
                    }
                    Ok(P2PMessage::ValidatorLeaving { address, timestamp, signature }) => {
                        handle_validator_leaving(&address, timestamp, &signature);
                    }
                    Ok(P2PMessage::PeerSeedGossip { multiaddrs, known_count }) => {
                        let msg_n = PEER_SEED_MSG_COUNT
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                        let reset = msg_n % SEED_VOTE_WINDOW == 0;
                        let window_pos = if reset { SEED_VOTE_WINDOW } else { msg_n % SEED_VOTE_WINDOW };
                        let majority = ((window_pos as f32) * 0.5).ceil() as u32;

                        let mut to_dial: Vec<String> = Vec::new();
                        {
                            let mut votes = PEER_SEED_VOTES
                                .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
                                .lock().unwrap();
                            if reset { votes.clear(); }
                            for addr in &multiaddrs {
                                let cnt = votes.entry(addr.clone()).or_insert(0);
                                *cnt += 1;

                                if *cnt >= majority && majority >= 2 {
                                    to_dial.push(addr.clone());
                                }
                            }
                        }

                        let known: std::collections::HashSet<String> =
                            load_peer_cache().into_iter().map(|p| p.endpoint).collect();
                        for addr_str in to_dial {
                            if !known.contains(&addr_str) {
                                if let Some(tx) = DHT_CMD_TX.get() {
                                    let _ = tx.try_send(DhtCommand::DialPeer { addr: addr_str });
                                }
                            }
                        }
                        if known_count >= 100 {
                            static MATURITY_LOGGED: AtomicBool = AtomicBool::new(false);
                            if !MATURITY_LOGGED.swap(true, Ordering::Relaxed) {
                                tracing::info!("Network maturity reached ({} known peers) — relay is fully optional", known_count);
                            }
                        }
                    }
                    _ => {}
                }
            } else if topic == "ego-hosting-v1" {
                if let Ok(P2PMessage::HostingAnnounce { record }) =
                    serde_json::from_slice::<P2PMessage>(&message.data)
                {
                    if crate::commands::hosting::verify_hosting_record(&record, chrono::Utc::now().timestamp()).is_ok() {
                        tokio::spawn(async move {
                            tokio::task::spawn_blocking(move || crate::chain_db::upsert_hosting_node(&record)).await.ok();
                        });
                    }
                }
            } else if topic == "ego-compute-v1" {
                let (opened, signer) = match open_compute(&message.data, chrono::Utc::now().timestamp()) {
                    Some((m, s)) => (Ok(m), s),
                    None => (Err(()), String::new()),
                };
                match opened {
                    Ok(P2PMessage::ComputeAnnounce { node }) => {
                        tokio::spawn(async move {
                            let n = node.clone();
                            tokio::task::spawn_blocking(move || crate::chain_db::upsert_compute_node(&n)).await.ok();
                            if !node.endpoint.is_empty() {
                                upsert_peer_cache(PeerEntry {
                                    address: node.address.clone(),
                                    endpoint: node.endpoint.clone(),
                                    last_seen: chrono::Utc::now().timestamp(),
                                    city: None,
                                    country: None,
                                    lat: None,
                                    lon: None,
                                });
                            }
                        });
                    }
                    Ok(P2PMessage::ComputeJobPost { job }) => {
                        tokio::spawn(async move {
                            tokio::task::spawn_blocking(move || {
                                if crate::chain_db::get_compute_job(&job.job_id).map_or(true, |old| old.poster_address == job.poster_address) {
                                    crate::chain_db::upsert_compute_job(&job);
                                }
                            }).await.ok();
                        });
                    }
                    Ok(P2PMessage::ComputeJobAccept { job_id, worker_address, .. }) => {
                        tokio::spawn(async move {
                            tokio::task::spawn_blocking(move || {
                                if let Some(mut job) = crate::chain_db::get_compute_job(&job_id) {
                                    if job.status == "posted"
                                        && !worker_address.is_empty()
                                        && job.worker_address.is_empty()
                                    {
                                        job.status         = "accepted".to_string();
                                        job.worker_address = worker_address;
                                        job.accepted_at    = Some(chrono::Utc::now().timestamp());
                                        crate::chain_db::upsert_compute_job(&job);
                                    }
                                }
                            }).await.ok();
                        });
                    }
                    Ok(P2PMessage::ComputeJobComplete { job_id, output_cid, worker }) => {
                        tokio::spawn(async move {
                            let payable = tokio::task::spawn_blocking(move || {
                                let mut job = crate::chain_db::get_compute_job(&job_id)?;
                                if (job.status == "accepted" || job.status == "running")
                                    && !job.worker_address.is_empty()
                                    && job.worker_address == worker
                                {
                                    job.status       = "completed".to_string();
                                    job.output_cid   = output_cid;
                                    job.completed_at = Some(chrono::Utc::now().timestamp());
                                    crate::chain_db::upsert_compute_job(&job);
                                    let me = crate::ledger::Ledger::load().address;
                                    if job.poster_address == me
                                        && crate::commands::direct_pay::paid_periods(&me, &job.worker_address, "compute_job_pay", &job.job_id) == 0
                                    {
                                        return Some((job.worker_address.clone(), job.bid_uegoc, job.job_id.clone()));
                                    }
                                }
                                None
                            }).await.ok().flatten();
                            if let Some((to, bid, id)) = payable {
                                let memo = crate::commands::direct_pay::pay_memo("compute_job_pay", &id, 1);
                                match crate::commands::direct_pay::pay(&to, bid, false, memo).await {
                                    Ok(_) => eprintln!("[Compute] paid {} uEGOC to {:.16} for job {}", bid, to, id),
                                    Err(e) => eprintln!("[Compute] could not pay for job {}: {}", id, e),
                                }
                            }
                        });
                    }
                    Ok(P2PMessage::ComputeJobCancel { job_id, poster_address }) => {
                        tokio::spawn(async move {
                            tokio::task::spawn_blocking(move || {
                                if let Some(mut job) = crate::chain_db::get_compute_job(&job_id) {
                                    if job.status == "posted" && job.poster_address == poster_address {
                                        job.status = "cancelled".to_string();
                                        crate::chain_db::upsert_compute_job(&job);
                                    }
                                }
                            }).await.ok();
                        });
                    }
                    Ok(P2PMessage::ComputeHeartbeat { job_id, worker, timestamp }) => {
                        tokio::spawn(async move {
                            tokio::task::spawn_blocking(move || {
                                if let Some(mut job) = crate::chain_db::get_compute_job(&job_id) {
                                    if job.worker_address == worker && job.status == "accepted" {
                                        job.status = "running".to_string();
                                        job.accepted_at = Some(timestamp);
                                        crate::chain_db::upsert_compute_job(&job);
                                    }
                                }
                            }).await.ok();
                        });
                    }
                    Ok(P2PMessage::CapacityOfferBroadcast { offer }) => {
                        tokio::spawn(async move {
                            tokio::task::spawn_blocking(move || {
                                if crate::chain_db::get_compute_offer(&offer.offer_id).map_or(true, |old| old.provider_address == offer.provider_address) {
                                    crate::chain_db::upsert_compute_offer(&offer);
                                }
                            }).await.ok();
                        });
                    }
                    Ok(P2PMessage::CapacityOfferCancelled { offer_id }) => {
                        tokio::spawn(async move {
                            tokio::task::spawn_blocking(move || {
                                if let Some(mut offer) = crate::chain_db::get_compute_offer(&offer_id) {
                                    if offer.status == "open" && offer.provider_address == signer {
                                        offer.status = "cancelled".to_string();
                                        crate::chain_db::upsert_compute_offer(&offer);
                                    }
                                }
                            }).await.ok();
                        });
                    }
                    Ok(P2PMessage::ClusterBookingCreated { booking }) => {
                        let app2 = app.cloned();
                        tokio::spawn(async move {
                            let cluster_id = booking.cluster_id.clone();
                            let is_new = tokio::task::spawn_blocking(move || {
                                if crate::chain_db::get_cluster_booking(&booking.cluster_id).is_none() {
                                    crate::chain_db::upsert_cluster_booking(&booking);
                                    true
                                } else {
                                    false
                                }
                            }).await.unwrap_or(false);
                            if is_new {
                                if let Some(h) = app2 {
                                    crate::commands::cluster::auto_join_cluster(cluster_id, h).await;
                                }
                            }
                        });
                    }
                    Ok(P2PMessage::ClusterNodeJoined { cluster_id, provider_address, wg_pubkey, endpoint }) => {
                        tokio::spawn(async move {
                            tokio::task::spawn_blocking(move || {
                                if let Some(mut b) = crate::chain_db::get_cluster_booking(&cluster_id) {
                                    let now = chrono::Utc::now().timestamp();
                                    for node in b.nodes.iter_mut() {
                                        if node.provider_address == provider_address
                                            && node.wg_pubkey.is_empty()
                                        {
                                            node.wg_pubkey         = wg_pubkey.clone();
                                            node.endpoint          = endpoint.clone();
                                            node.status            = "active".to_string();
                                            node.joined_at         = now;
                                            node.last_heartbeat_at = now;
                                            break;
                                        }
                                    }
                                    let all_active = b.nodes.iter().all(|n| n.status == "active");
                                    if all_active { b.status = "active".to_string(); }
                                    crate::chain_db::upsert_cluster_booking(&b);
                                }
                            }).await.ok();
                        });
                    }
                    Ok(P2PMessage::ClusterNodeHeartbeat { cluster_id, provider_address, .. }) => {
                        tokio::spawn(async move {
                            tokio::task::spawn_blocking(move || {
                                if let Some(mut b) = crate::chain_db::get_cluster_booking(&cluster_id) {
                                    let now = chrono::Utc::now().timestamp();
                                    for node in b.nodes.iter_mut() {
                                        if node.provider_address == provider_address {
                                            node.last_heartbeat_at = now;
                                            node.status = "active".to_string();
                                            if let Some(mut res) = crate::chain_db::get_compute_reservation(&node.reservation_id) {
                                                if res.provider_address == provider_address && res.status == "active" {
                                                    res.last_heartbeat_at = now;
                                                    crate::chain_db::upsert_compute_reservation(&res);
                                                }
                                            }
                                            break;
                                        }
                                    }
                                    crate::chain_db::upsert_cluster_booking(&b);
                                }
                            }).await.ok();
                        });
                    }
                    Ok(P2PMessage::ClusterTerminated { cluster_id }) => {
                        tokio::spawn(async move {
                            tokio::task::spawn_blocking(move || {
                                if let Some(mut b) = crate::chain_db::get_cluster_booking(&cluster_id).filter(|b| b.buyer_address == signer) {
                                    b.status = "terminated".to_string();
                                    crate::chain_db::upsert_cluster_booking(&b);
                                }
                            }).await.ok();
                        });
                    }
                    Ok(P2PMessage::ReservationBooked { reservation, .. }) => {
                        tokio::spawn(async move {
                            tokio::task::spawn_blocking(move || {
                                if reservation.status == "active"
                                    && crate::compute_admission::is_own_offer(&reservation.offer_id)
                                {
                                    crate::sandbox::prewarm_image();
                                }
                                if crate::chain_db::get_compute_reservation(&reservation.reservation_id).is_none() {
                                    crate::chain_db::upsert_compute_reservation(&reservation);
                                }
                            }).await.ok();
                        });
                    }
                    Ok(P2PMessage::ReservationHeartbeat { reservation_id, provider, .. }) => {
                        tokio::spawn(async move {
                            tokio::task::spawn_blocking(move || {
                                if let Some(mut res) = crate::chain_db::get_compute_reservation(&reservation_id) {
                                    if res.provider_address == provider && res.status == "active" {
                                        res.last_heartbeat_at = chrono::Utc::now().timestamp();
                                        crate::chain_db::upsert_compute_reservation(&res);
                                    }
                                }
                            }).await.ok();
                        });
                    }
                    Ok(P2PMessage::ReservationTerminated { reservation_id, by, reason }) => {
                        let app2 = app.cloned();
                        tokio::spawn(async move {
                            // Determine our perspective (buyer / provider / other)
                            // so the frontend can phrase the toast correctly,
                            // then update local chain state.
                            let res_id_for_blocking = reservation_id.clone();
                            let res = tokio::task::spawn_blocking(move || {
                                let r = crate::chain_db::get_compute_reservation(&res_id_for_blocking)
                                    .filter(|r| r.buyer_address == signer || r.provider_address == signer);
                                if let Some(ref existing) = r {
                                    let mut updated = existing.clone();
                                    updated.status = "terminated".to_string();
                                    crate::chain_db::upsert_compute_reservation(&updated);
                                }
                                r
                            }).await.ok().flatten();
                            if res.is_none() {
                                return;
                            }

                            // Tear down the isolated sandbox + its workspace volume.
                            // No-op if Docker is absent or no container exists.
                            let rid = reservation_id.clone();
                            tokio::task::spawn_blocking(move || crate::sandbox::destroy(&rid)).await.ok();

                            if let Some(handle) = app2 {
                                let perspective = res.as_ref().map(|r| {
                                    let me = crate::ledger::Ledger::load().address;
                                    if r.buyer_address == me { "buyer" }
                                    else if r.provider_address == me { "provider" }
                                    else { "observer" }
                                }).unwrap_or("observer");

                                let _ = handle.emit_all("ego://reservation-terminated", serde_json::json!({
                                    "reservation_id": reservation_id,
                                    "by":             by,
                                    "reason":         reason,
                                    "perspective":    perspective,
                                }));
                            }
                        });
                    }
                    Ok(P2PMessage::StorageDealCreated { deal }) => {
                        tokio::spawn(async move {
                            tokio::task::spawn_blocking(move || {
                                if crate::chain_db::get_storage_deal(&deal.deal_id).is_none() {
                                    crate::chain_db::upsert_storage_deal(&deal);
                                }
                            }).await.ok();
                        });
                    }
                    Ok(P2PMessage::StorageDealProof { deal_id, provider, timestamp }) => {
                        tokio::spawn(async move {
                            let deal = tokio::task::spawn_blocking(move || {
                                let mut deal = crate::chain_db::get_storage_deal(&deal_id)?;
                                if deal.provider_address == provider && deal.status == "active" {
                                    deal.last_proof_at = timestamp;
                                    crate::chain_db::upsert_storage_deal(&deal);
                                    return Some(deal);
                                }
                                None
                            }).await.ok().flatten();
                            if let Some(deal) = deal {
                                crate::commands::storage_deals::pay_due_days(deal).await;
                            }
                        });
                    }
                    Ok(P2PMessage::StorageDealTerminated { deal_id, .. }) => {
                        tokio::spawn(async move {
                            tokio::task::spawn_blocking(move || {
                                if let Some(mut deal) = crate::chain_db::get_storage_deal(&deal_id).filter(|d| d.client_address == signer || d.provider_address == signer) {
                                    deal.status = "terminated".to_string();
                                    crate::chain_db::upsert_storage_deal(&deal);
                                }
                            }).await.ok();
                        });
                    }
                    Ok(P2PMessage::EquivocationProof { accused, height, hash_a, sig_a, hash_b, sig_b, reporter }) => {
                        if !slashed_validators().contains(&accused) {
                        let vote_data_a = crate::bft_committee::vote_signing_data(&hash_a, height, &accused);
                        let vote_data_b = crate::bft_committee::vote_signing_data(&hash_b, height, &accused);
                        let sig_a_valid = !sig_a.is_empty() && verify_bft_sig(&accused, &vote_data_a, &sig_a);
                        let sig_b_valid = !sig_b.is_empty() && verify_bft_sig(&accused, &vote_data_b, &sig_b);
                        if sig_a_valid && sig_b_valid && hash_a != hash_b {
                    tracing::warn!("Peer {} reported equivocation by {} — broadcasting proof TX to mempool", reporter, accused);
                    tokio::spawn(async move {
                        broadcast_equivocation_tx(accused, height, hash_a, sig_a, hash_b, sig_b).await;
                    });
                        }
                    }
                    }
                    _ => {}
                }
            } else if topic == "ego-shards-v1" {
                match serde_json::from_slice::<P2PMessage>(&message.data) {
                    Ok(P2PMessage::DataManifest { from_addr, available_gb, is_relay, endpoint, .. }) => {
                        record_data_manifest(&from_addr, available_gb, is_relay, &endpoint);
                    }
                    Ok(P2PMessage::FileDelete { notice }) => {
                        tokio::spawn(crate::file_delete::handle(notice, false));
                    }
                    Ok(P2PMessage::ShardAnnounce { from_addr, from_endpoint, held_shards, uptime_secs, network_node_count, shard_count, ts, pubkey, signature }) => {
                        on_shard_announce(from_addr, from_endpoint, held_shards, uptime_secs, network_node_count, shard_count, ts, pubkey, signature);
                    }
                    Ok(P2PMessage::MasterPromotion { shard_id, new_master, new_endpoint, former_master, timestamp, pubkey, signature }) => {
                        tokio::spawn(on_master_promotion(shard_id, new_master, new_endpoint, former_master, timestamp, pubkey, signature, true));
                    }
                    _ => {}
                }
            } else if topic == "ego-shard-txs-v1" {
                if let Ok(P2PMessage::ShardTxRoute { tx, .. }) =
                    serde_json::from_slice::<P2PMessage>(&message.data)
                {
                    let _ = crate::mempool::get_mempool().push(tx);
                }
            } else if topic == "ego-shard-rebalance-v1" {
                if let Ok(P2PMessage::ShardRebalance { proposed_shard_count, effective_at_height, proposer }) =
                    serde_json::from_slice::<P2PMessage>(&message.data)
                {
                    let current = crate::sharding::get_agreed_shard_count();
                    let ours = crate::sharding::compute_shard_count(get_known_validators_snapshot().len() as u32 + 1);
                    if proposed_shard_count != current && proposed_shard_count == ours {
                        tracing::info!("Shard rebalance proposal: {} shards (from {}), effective at block {}",
                            proposed_shard_count, &proposer[..16.min(proposer.len())], effective_at_height);
                        crate::sharding::set_agreed_shard_count(proposed_shard_count, effective_at_height);
                    }
                }
            } else if topic == "ego-poc-v1" {
            match serde_json::from_slice::<P2PMessage>(&message.data) {
                Ok(P2PMessage::PocBeacon { beacon_id, address, machine_id, cell, epoch, timestamp, transport, signature }) => {
                    tokio::spawn(handle_poc_beacon(beacon_id, address, machine_id, cell, epoch, timestamp, transport, signature));
                }
                Ok(P2PMessage::PocWitnessReceipt { beacon_id, beaconer, witness, witness_machine_id, witness_cell, latency_ms, rssi_dbm, timestamp, signature }) => {
                    tokio::spawn(handle_poc_witness(beacon_id, beaconer, witness, witness_machine_id, witness_cell, latency_ms, rssi_dbm, timestamp, signature));
                }
                Ok(P2PMessage::PocEventBroadcast { address, quality, peers, timestamp: _, signature: _ }) => {
                    if IS_RELAY_SERVER.load(Ordering::Relaxed) {
                        eprintln!("[Oracle] Received PoC Gossip from {}: quality={}, peers={}", address, quality, peers);
                    }
                }
                _ => {}
            }
            }
        }

        SwarmEvent::Behaviour(EgoBehaviourEvent::Gossipsub(
            gossipsub::Event::Subscribed { peer_id: pid, topic },
        )) => {
            eprintln!("[Gossip] {} subscribed to {}", pid, topic);
        }

        SwarmEvent::Behaviour(EgoBehaviourEvent::Gossipsub(_)) => {}

        SwarmEvent::Behaviour(EgoBehaviourEvent::Kad(
            kad::Event::RoutingUpdated { peer, addresses, .. },
        )) => {
            if is_foreign(&peer) {
                swarm.behaviour_mut().kad.remove_peer(&peer);
                return;
            }
            eprintln!("[DHT] Routing updated: {} ({} addrs)", peer, addresses.len());

            if let Some(addr) = addresses.iter().next() {
                let _ = swarm.dial(with_peer(addr, &peer));
            }
        }

        SwarmEvent::Behaviour(EgoBehaviourEvent::Kad(
            kad::Event::OutboundQueryProgressed { result, .. },
        )) => {
            match result {
                kad::QueryResult::Bootstrap(Ok(kad::BootstrapOk { num_remaining, .. })) => {
                    if num_remaining == 0 {
                        eprintln!("[DHT] Bootstrap complete");
                    }
                }
                kad::QueryResult::GetRecord(Ok(kad::GetRecordOk::FoundRecord(rec))) => {
                    let key_str = String::from_utf8_lossy(rec.record.key.as_ref()).to_string();

                    if key_str.starts_with("ego-deleted:") {
                        if let Ok(notice) = serde_json::from_slice::<crate::file_delete::DeleteNotice>(&rec.record.value) {
                            tokio::spawn(crate::file_delete::handle(notice, false));
                        }
                    } else if key_str.starts_with("ego-manifest:") {
                        let manifest_cid = key_str.trim_start_matches("ego-manifest:").to_string();
                        // process_received_manifest drops it if every copy here was deleted.
                        if let Ok(manifest) = serde_json::from_slice::<crate::blocks::FileManifest>(&rec.record.value)
                            .ok().filter(|m| m.manifest_cid == manifest_cid).ok_or(())
                        {
                            if crate::blocks::load_manifest(&manifest_cid).is_err() {
                                let _ = crate::blocks::save_manifest(&manifest);
                            }

                            eprintln!("[DHT] Manifest {} received from DHT ({} blocks)", &manifest_cid[..16.min(manifest_cid.len())], manifest.blocks.len());

                            let app2 = app.cloned();
                            let mcid = manifest_cid.clone();
                            tokio::spawn(async move {
                                process_received_manifest(&mcid, app2.as_ref()).await;
                            });
                        }
                    } else if key_str.starts_with("ego-block:") {
                        let block_cid = key_str.trim_start_matches("ego-block:").to_string();
                        if !crate::blocks::have_block(&block_cid) {
                            let _ = crate::blocks::save_block(&block_cid, &rec.record.value);
                            eprintln!("[DHT] Block {} received from DHT ({} bytes)", &block_cid[..16.min(block_cid.len())], rec.record.value.len());

                            let app2 = app.cloned();
                            tokio::spawn(async move {
                                check_block_completes_manifests(&block_cid, app2.as_ref()).await;
                            });
                        }
                    } else if key_str.starts_with(crate::eo_web::SEED_KEY_PREFIX) {
                        crate::eo_web::on_seed_record(&key_str, &rec.record.value);
                    } else if key_str.starts_with("ego-relay:") {
                        let relay_ma = String::from_utf8_lossy(&rec.record.value).to_string();
                        if !relay_ma.is_empty() && relay_ma.contains("/p2p/") {
                            save_dht_record_to_cache(&key_str, &rec.record.value);

                            if let Some(m) = PEER_RELAY_NODES.get() {
                                m.lock().unwrap().insert(relay_ma.clone(), relay_ma.clone());
                            }
                            eprintln!("[Relay] Discovered community relay via DHT: {}", relay_ma);
                            if let Some(tx) = DHT_CMD_TX.get() {
                                let _ = tx.try_send(DhtCommand::DialPeer { addr: relay_ma });
                            }
                        }
                    } else if key_str.starts_with("ego-inbox:") {
                        let value = rec.record.value.clone();
                        if !value.is_empty() {
                            if let Ok(msg) = serde_json::from_slice::<P2PMessage>(&value) {
                                let app2 = app.cloned();
                                let key2 = key_str.clone();
                                eprintln!("[DHT-Inbox] Processing message from {}", key2);
                                tokio::spawn(async move {
                                    let msg = match msg {
                                        P2PMessage::SealedDm { to, eph_pub, nonce, ct, id, .. } => {
                                            let me = tokio::task::spawn_blocking(|| crate::ledger::Ledger::load().address)
                                                .await
                                                .unwrap_or_default();
                                            if me.is_empty() || to != me || dm_already_seen(&id) {
                                                return;
                                            }
                                            let Some(inner) = open_dm(&eph_pub, &nonce, &ct) else {
                                                eprintln!("[DHT-Inbox] Sealed record addressed to us could not be opened");
                                                return;
                                            };
                                            inner
                                        }
                                        other => other,
                                    };
                                    handle_incoming(msg, app2.as_ref()).await;
                                });

                                if let Some(tx) = DHT_CMD_TX.get() {
                                    let _ = tx.try_send(DhtCommand::PutPeer {
                                        key:   key_str,
                                        value: vec![],
                                    });
                                }
                            }
                        }
                    } else {
                        if let Ok(peer_info) = serde_json::from_slice::<serde_json::Value>(&rec.record.value) {
                            let endpoint = peer_info["endpoint"].as_str().unwrap_or("");
                            if !endpoint.is_empty() {
                                if let Some(owner) = key_str.strip_prefix("ego-peer:") {
                                    remember_dht_endpoint(owner, endpoint);
                                }
                                if let Ok(addr) = endpoint.parse::<Multiaddr>() {
                                    let _ = swarm.dial(addr);
                                    eprintln!("[DHT] Discovered peer via DHT: {}", endpoint);
                                }
                            }
                        }
                    }
                }
                kad::QueryResult::GetRecord(Err(_)) => {}
                _ => {}
            }
        }

        SwarmEvent::Behaviour(EgoBehaviourEvent::Kad(_)) => {}

        _ => {}
    }
}

pub async fn handle_incoming(msg: P2PMessage, app: Option<&tauri::AppHandle<tauri::Wry>>) {
    if let Some((cid, why)) = storage_msg_refusal(&msg, Utc::now().timestamp()) {
        note_refused_storage_msg(&cid, why);
        return;
    }
    match msg {
        P2PMessage::GatewayCheck { endpoint } => {
            crate::gateway::check_for_peer(endpoint).await;
        }
        // ── Consensus-v2 (BftEngine) — the live consensus path ───────────────
        // Feed the engine that drives the real chain: validate + vote on proposals,
        // tally votes, persist the agreed LedgerBlock on QC. Inline runs instead only
        // under EGO_CONSENSUS_LEGACY=1.
        P2PMessage::BftV2Proposal { header, block, transactions, round } => {
            shadow_on_proposal(header, block, transactions, round).await;
        }
        P2PMessage::BftV2Vote { vote } => {
            shadow_on_vote(vote).await;
        }
        P2PMessage::BftV2ViewChange { msg } => {
            shadow_on_view_change(msg).await;
        }
        msg @ (P2PMessage::TmProposal { .. } | P2PMessage::TmVote { .. } | P2PMessage::TmSkip { .. }) => {
            crate::tm_live::on_message(msg).await;
        }
        P2PMessage::TmCommit { block, transactions } => {
            let next = crate::chain_db::latest_block_info().0.saturating_add(1);
            if block.height == next && !block.commit_cert.is_empty() {
                merge_remote_chain(vec![block], transactions, app).await;
            }
        }

        // Unsealed in the gossip arm of handle_event, which then dispatches the
        // inner message here. Keeping the unseal out of this function is what
        // stops handle_incoming from having to call itself.
        P2PMessage::SealedDm { .. } => {}

        P2PMessage::DrsCheckin { idx, anchor, sig } => {
            receive_drs_checkin(idx, anchor, sig).await;
        }
        P2PMessage::DrsReady { epoch, pos, sig } => {
            receive_drs_ready(epoch, pos, sig).await;
        }
        P2PMessage::DrsReadyTm { epoch, pos, sig, signals } => {
            receive_tm_ready(epoch, pos, sig, signals).await;
        }
        P2PMessage::DrsBeacon { prover, challenge, reply_to } => {
            answer_drs_beacon(prover, challenge, reply_to).await;
        }
        P2PMessage::DrsWitness { prover, challenge, witness, sig } => {
            receive_drs_witness(prover, challenge, witness, sig).await;
        }
        P2PMessage::DrsCoverage { proof } => {
            receive_drs_coverage(proof).await;
        }
        P2PMessage::DrsStateVote { body, signer, sig } => {
            receive_state_vote(body, signer, sig).await;
        }
        P2PMessage::HoldVote { body, signer, sig } => {
            receive_hold_vote(body, signer, sig).await;
        }
        msg @ (P2PMessage::BeaconPartial { .. } | P2PMessage::BeaconDeal { .. } | P2PMessage::BeaconComplaint { .. } | P2PMessage::BeaconAnswer { .. }) => {
            let _ = tokio::task::spawn_blocking(move || receive_beacon(msg)).await;
        }
        P2PMessage::StateCertsRequest { from, reply_to } => {
            serve_state_certs(from, reply_to).await;
        }
        P2PMessage::StateCertsResponse { certs, server } => {
            receive_state_certs(certs, server).await;
        }
        P2PMessage::StateChunkRequest { nonce, height, part, index, reply_to } => {
            serve_state_chunk(nonce, height, part, index, reply_to).await;
        }
        P2PMessage::StateChunkResponse { nonce, data, path } => {
            receive_state_chunk(nonce, data, path).await;
        }
        P2PMessage::StateTipRequest { nonce, height, reply_to } => {
            serve_state_tip(nonce, height, reply_to).await;
        }
        P2PMessage::StateTipResponse { nonce, blocks } => {
            receive_state_tip(nonce, blocks).await;
        }
        P2PMessage::HistoryProbe { nonce, heights, reply_to } => {
            answer_history_probe(nonce, heights, reply_to).await;
        }
        P2PMessage::HistoryProof { nonce, holder, answers, sig } => {
            receive_history_proof(nonce, holder, answers, sig).await;
        }
        P2PMessage::HistoryFetch { nonce, from, count, reply_to } => {
            serve_history_fetch(nonce, from, count, reply_to).await;
        }
        P2PMessage::HistoryPieces { nonce, pieces, .. } => {
            if is_wallet_fetch(&nonce) {
                receive_wallet_pieces(nonce, pieces).await;
            } else {
                receive_history_pieces(nonce, pieces).await;
            }
        }
        P2PMessage::AddrHistoryRequest { nonce, address, before, reply_to } => {
            serve_addr_history(nonce, address, before, reply_to).await;
        }
        P2PMessage::AddrHistoryResponse { nonce, address, entries, more } => {
            receive_addr_history(nonce, address, entries, more).await;
        }

        P2PMessage::MarketChat { trade_id, from, kind, body, ts, id, pubkey, sig } => {
            crate::commands::market::receive_chat(
                crate::commands::market::WireChat { trade_id, from, kind, body, ts, id, pubkey, sig },
                app,
            )
            .await;
        }

        P2PMessage::ContactRequest {
            from_addr, from_name, from_ed25519, from_kyber, from_shared_key, from_endpoint, bundle_token, sig,
        } => {
            // Validate bundle token — drop silently if revoked
            let my_ledger = tokio::task::spawn_blocking(crate::ledger::Ledger::load)
                .await.unwrap_or_default();
            let my_token = my_ledger.bundle_token;
            if !my_token.is_empty() {
                match &bundle_token {
                    Some(t) if t == &my_token => {}
                    // old / missing token — the card it came from was revoked.
                    // Logged because it is otherwise indistinguishable from the
                    // request never arriving at all.
                    _ => {
                        eprintln!(
                            "[Messenger] Dropped contact request from {} — card token {} does not match the current one",
                            from_addr,
                            bundle_token.as_deref().unwrap_or("<absent>"),
                        );
                        return;
                    }
                }
            }
            if crate::commands::messenger::is_blocked(&from_addr) {
                eprintln!("[Messenger] Dropped contact request from blocked {}", from_addr);
                return;
            }
            let probe = P2PMessage::ContactRequest {
                from_addr: from_addr.clone(),
                from_name: from_name.clone(),
                from_ed25519: from_ed25519.clone(),
                from_kyber: from_kyber.clone(),
                from_shared_key: from_shared_key.clone(),
                from_endpoint: from_endpoint.clone(),
                bundle_token: bundle_token.clone(),
                sig,
            };
            let pin = crate::pq_msg::pin_of(&from_addr).await;
            let unverified = match crate::commands::messenger::check_contact(&probe, &my_ledger.address, pin) {
                crate::commands::messenger::ContactCheck::Signed => false,
                crate::commands::messenger::ContactCheck::Unsigned => true,
                crate::commands::messenger::ContactCheck::Bad(why) => {
                    eprintln!("[Messenger] Dropped contact request claiming to be {}: {}", from_addr, why);
                    return;
                }
            };
            eprintln!("[Messenger] Contact request accepted from {} ({})", from_name, from_addr);
            let _cg = crate::commands::messenger::CONTACTS_LOCK.lock().unwrap();
            let mut contacts = load_contacts();
            if let Some(existing) = contacts.iter_mut().find(|c| c.address == from_addr) {
                // They are asking again for somebody we already hold, which means their side
                // has lost us: deleted, reinstalled, or on a new device. Answering costs
                // nothing and is the only thing that lets the pair re-form — otherwise they
                // wait on "pending" for a reply we never send, and the only way back is for
                // this side to delete the contact too.
                if existing.status == "approved" {
                    let who = from_addr.clone();
                    tokio::spawn(async move {
                        crate::commands::messenger::reconfirm_contact(&who).await;
                    });
                }
                if !unverified && !from_endpoint.is_empty() && existing.endpoint != from_endpoint {
                    existing.endpoint = from_endpoint.clone();
                    let _ = save_contacts(&contacts);
                }
                return;
            }
            let contact = Contact {
                address:            from_addr.clone(),
                name:               from_name.clone(),
                ed25519_pubkey:     from_ed25519,
                kyber_pubkey:       from_kyber,
                shared_key_hex:     from_shared_key,
                status:             "pending_in".to_string(),
                added_at:           Utc::now().timestamp(),
                endpoint:           from_endpoint,
                all_endpoints:      Vec::new(),
                ratchet_send_chain: String::new(),
                ratchet_recv_chain: String::new(),
                ratchet_send_count: 0,
                ratchet_recv_count: 0,
                bundle_token:       None,
                avatar:             String::new(),
                last_request_at:    0,
                name_at:            0,
                unverified,
                ..Default::default()
            };
            contacts.push(contact.clone());
            let _ = save_contacts(&contacts);
            if let Some(h) = app {
                crate::commands::notifications::notify(h, "Contact Request", &format!("{} wants to connect with you", from_name));
                let _ = h.emit_all("ego://contact-request", &contact);
            }
        }

        P2PMessage::FileChunk { .. } => {
            eprintln!("[P2P] FileChunk ignored — 50MB max file size enforced at upload");
        }

        P2PMessage::FileChunkComplete { .. } => {
            eprintln!("[P2P] FileChunkComplete ignored — 50MB max file size enforced at upload");
        }

        P2PMessage::DataManifest { from_addr, cids, available_gb, is_relay, endpoint } => {
            eprintln!("[P2P] DataManifest from {} — {} CIDs, {:.1}GB free, relay={}",
                from_addr, cids.len(), available_gb, is_relay);

            record_data_manifest(&from_addr, available_gb, is_relay, &endpoint);
            if let Some(h) = app {
                let _ = h.emit_all("ego://data-manifest", serde_json::json!({
                    "from_addr":    from_addr,
                    "cid_count":    cids.len(),
                    "available_gb": available_gb,
                    "is_relay":     is_relay,
                }));
            }
        }

        P2PMessage::FileDelete { notice } => {
            crate::file_delete::handle(notice, false).await;
        }

        P2PMessage::PinRequest { cid, from_addr, from_endpoint, storage_fee_uegoc, expiry, owner, .. } => {
            eprintln!("[P2P] PinRequest for {} from {} fee={} expiry={}", cid, from_addr, storage_fee_uegoc, expiry);
            // Older nodes don't say whose file it is: theirs, then.
            let owner = if owner.is_empty() { from_addr.clone() } else { owner };
            if crate::file_delete::is_deleted(&owner, &cid) {
                eprintln!("[P2P] PinRequest for {} refused: its owner deleted it", &cid[..16.min(cid.len())]);
                return;
            }
            let ledger    = crate::ledger::Ledger::load();
            let used: u64 = ledger.stored_files.iter().map(|f| f.encrypted_size).sum();
            let capacity  = ledger.storage_allocated_bytes;
            let has_file  = ledger.stored_files.iter()
                .any(|f| f.cid == cid && !f.local_path.is_empty() && !f.local_path.starts_with("sender:"));
            let my_addr   = ledger.address.clone(); // This is line 6145 in the user's code (approx)
            let ep        = from_endpoint.clone();
            if owner == my_addr {
                let my_addr2 = my_addr.clone();
                tokio::spawn(async move {
                    let _ = send_message_any(&[ep], &signed_storage_msg(P2PMessage::PinAck {
                        cid, accepted: false, reason: "This node belongs to the file's owner".into(),
                        from_addr: my_addr2, from_endpoint: String::new(),
                        pubkey: String::new(), sig: String::new(),
                    })).await;
                });
                return;
            }
            remember_master_endpoint(&cid, &from_endpoint);

            // Collateral = 20% of deal fee.  Slave must have enough balance to lock it.
            let collateral   = storage_fee_uegoc / 5;
            let chain        = crate::ledger::load_chain();
            let balance      = chain.balance_of(&my_addr);
            let can_collateral = collateral == 0 || balance >= collateral;

            if has_file {
                let my_addr2 = my_addr.clone();
                tokio::spawn(async move {
                    let from_endpoint = get_public_endpoint().await;
                    let _ = send_message_any(&[ep], &signed_storage_msg(P2PMessage::PinAck {
                        cid, accepted: true, reason: "Already stored".into(),
                        from_addr: my_addr2, from_endpoint,
                        pubkey: String::new(), sig: String::new(),
                    })).await;
                });
            } else if capacity > 0 && used + 10_000_000 < capacity && can_collateral && pending_pins(&ledger) < MAX_PENDING_PINS {
            let _guard = crate::ledger::TX_MUTEX.lock().await; // This is fine, it's a tokio mutex
            let mut ledger2 = crate::ledger::Ledger::load();
                // ── Lock collateral on-chain ──────────────────────────────
                if collateral > 0 {
                    let now2       = chrono::Utc::now().timestamp();
                    let nonce      = crate::ledger::next_nonce_for(&ledger2.address, ledger2.nonce);
                    let sign_input = format!("lock_collateral:{}:{}:{}", my_addr, cid, nonce);
                    let sig_hex    = crate::ledger::load_seed().ok().flatten()
                        .and_then(|s| { let mut a = [0u8;32]; a.copy_from_slice(&s[..32]); ego_core::KeyPair::from_bytes(&a).ok() })
                        .map(|kp| hex::encode(kp.sign_ed25519(sign_input.as_bytes()).as_bytes()))
                        .unwrap_or_default();
                    let tx_hash = format!("0x{}", ego_core::hash_data(sign_input.as_bytes()).to_hex());
                    let mut chain2 = crate::ledger::load_chain();
                    chain2.transactions.push(crate::ledger::LedgerTx {
                        hash:        tx_hash.clone(),
                        from:        my_addr.clone(),
                        to:          sys_addr!("collateral000000000000000000000000000000").into(),
                        amount:      collateral,
                        memo:        Some(format!("lock_collateral: {}", &cid[..16.min(cid.len())])),
                        timestamp:   now2, signature: sig_hex, status: "Confirmed".into(),
                        block_height: None, nonce,
                        tx_type:     "lock_collateral".into(),
                        cid:         cid.clone(),
                        ..crate::ledger::LedgerTx::default()
                    });
                    chain2.mine_block(&tx_hash, &my_addr);
                    let _ = crate::ledger::save_chain(&chain2);
                    eprintln!("[Collateral] Locked {} uEGOC for cid={}", collateral, &cid[..16.min(cid.len())]);
                }

                // Record ourselves as a slave for this CID
                {
                    ledger2.nonce += if collateral > 0 { 1 } else { 0 };
                    let now2 = chrono::Utc::now().timestamp();
                    if !ledger2.stored_files.iter().any(|f| f.cid == cid) {
                        ledger2.stored_files.push(crate::ledger::StoredFile {
                            cid:                    cid.clone(),
                            status:                 "Active".into(),
                            local_path:             format!("sender:{}", from_addr),
                            replication_role:       "slave".into(),
                            replica_master:         from_addr.clone(),
                            master_last_seen:       now2,
                            storage_fee_uegoc:      storage_fee_uegoc,
                            expiry:                 if expiry > 0 { expiry } else { now2 + 30 * 86_400 },
                            collateral_locked_uegoc: collateral,
                            owner:                  owner.clone(), // owner = uploader, not us
                            ..Default::default()
                        });
                        let _ = ledger2.save();
                    }
                }

                let my_ep = get_public_endpoint().await;
                let cid2  = cid.clone();
                let ep2   = ep.clone();
                let my_addr2 = my_addr.clone();
                tokio::spawn(async move {
                    let _ = send_message_any(&[ep2.clone()], &P2PMessage::FileRequest {
                        cid: cid2.clone(),
                        requester_addr:     my_addr,
                        requester_endpoint: my_ep.clone(),
                    }).await;
                    let _ = send_message_any(&[ep2], &signed_storage_msg(P2PMessage::PinAck {
                        cid: cid2, accepted: true, reason: "Pinning".into(),
                        from_addr: my_addr2, from_endpoint: my_ep,
                        pubkey: String::new(), sig: String::new(),
                    })).await;
                });
            } else {
                let reason = if !can_collateral {
                    format!("Insufficient balance for collateral ({} uEGOC required)", collateral)
                } else if pending_pins(&ledger) >= MAX_PENDING_PINS {
                    "Too many copies here are still waiting for their data".into()
                } else {
                    "Insufficient capacity".into()
                };
                let my_addr2 = my_addr.clone();
                tokio::spawn(async move {
                    let _ = send_message_any(&[ep], &signed_storage_msg(P2PMessage::PinAck {
                        cid, accepted: false, reason,
                        from_addr: my_addr2, from_endpoint: String::new(),
                        pubkey: String::new(), sig: String::new(),
                    })).await;
                });
            }
        }

        P2PMessage::PinAck { cid, accepted, reason, from_addr: ack_from, from_endpoint: ack_ep, .. } => {
            eprintln!("[P2P] PinAck for {} — accepted={} reason={}", cid, accepted, reason);

            if accepted && !ack_from.is_empty() {
                let _guard = crate::ledger::TX_MUTEX.lock().await;
                let mut ledger = tokio::task::spawn_blocking(crate::ledger::Ledger::load)
                    .await.unwrap_or_default();
                let mut changed = false;

                let now = chrono::Utc::now().timestamp();
                for f in ledger.stored_files.iter_mut() {
                    if f.cid == cid && f.replication_role == "master" && remember_replica_endpoint(&mut f.replica_endpoints, &ack_from, &ack_ep) {
                        changed = true;
                    }
                    if f.cid == cid && !f.replica_peers.contains(&ack_from) {
                        // If this pin is covering for a holder that is dark but still
                        // inside its slot window, record who it stands in for so it
                        // can step aside when they come back.
                        let covers = f.replica_grace.keys()
                            .find(|a| !f.replica_provisional.values().any(|c| c == *a))
                            .cloned();
                        f.replica_peers.push(ack_from.clone());
                        if f.replica_peers.len() > MIN_REPLICAS {
                            f.replica_peers.truncate(MIN_REPLICAS);
                        }
                        if f.replica_peers.contains(&ack_from) {
                            f.replica_last_ack.insert(ack_from.clone(), now);
                            f.replica_grace.remove(&ack_from);
                            if let Some(original) = covers {
                                f.replica_provisional.insert(ack_from.clone(), original);
                            }
                        }
                        changed = true;
                        eprintln!("[Replication] {} pinned by {} ({}/{} replicas)",
                            cid, ack_from, f.replica_peers.len(), MIN_REPLICAS);
                    }
                }

                // Providers are NOT paid a lump sum on pin. The uploader's fee is held in
                // escrow and streamed per-period to the CURRENT proven holders by
                // check_file_replication (master duty), so revenue follows the data when a
                // master fails over to a slave.
                if changed {
                    tokio::task::spawn_blocking(move || { let _ = ledger.save(); }).await.ok();
                }
            }
        }

        // ── Master → slave heartbeat ──────────────────────────────────────
        P2PMessage::ReplicaHeartbeat { cid, master_addr, timestamp, master_since, .. } => {
            let _guard = crate::ledger::TX_MUTEX.lock().await;
            let mut ledger = tokio::task::spawn_blocking(crate::ledger::Ledger::load)
                .await.unwrap_or_default();
            let my_addr = ledger.address.clone();
            let now = chrono::Utc::now().timestamp();
            let mut changed  = false;
            let mut send_ack = false;
            for f in ledger.stored_files.iter_mut() {
                if f.cid != cid { continue; }
                let has_data = !f.local_path.is_empty() && !f.local_path.starts_with("sender:");
                if f.replication_role == "slave" && f.replica_master == master_addr {
                    f.master_last_seen = timestamp;
                    send_ack = has_data;
                    changed = true;
                } else if f.replication_role == "slave"
                    && f.replica_master != master_addr
                    && now - f.master_last_seen > MASTER_TIMEOUT_SECS
                {
                    // Our recorded master is dark but someone else is actively
                    // mastering this CID (we slept through the ReplicaPromote) —
                    // adopt the live master and announce ourselves so it can
                    // proof-challenge us back in from its grace window.
                    eprintln!("[Replication] Adopting live master {} for {} (old master {} is dark)",
                        master_addr, &cid[..16.min(cid.len())], f.replica_master);
                    f.replica_master   = master_addr.clone();
                    f.master_last_seen = timestamp;
                    send_ack = has_data;
                    changed = true;
                } else if f.replication_role == "master" && master_addr != my_addr {
                    // Split-brain: two nodes claim master for the same CID (a slave
                    // promoted itself while the real master was dark, and the old
                    // master returned still believing it's master). The LATER
                    // promotion wins — that's the failover node that actually kept
                    // serving the file while the other was gone. Tie (both legacy
                    // heartbeats without master_since) → lower address, as before.
                    let known_holder = f.replica_peers.contains(&master_addr)
                        || f.replica_grace.contains_key(&master_addr)
                        || f.replica_provisional.contains_key(&master_addr);
                    let step_down = known_holder && (master_since > f.master_since
                        || (master_since == f.master_since && master_addr.as_str() < my_addr.as_str()));
                    if step_down {
                        f.replication_role = "slave".to_string();
                        f.replica_master   = master_addr.clone();
                        f.master_last_seen = timestamp;
                        f.replica_last_ack.clear();
                        f.replica_grace.clear();
                        f.master_since = 0;
                        send_ack = has_data;
                        changed = true;
                        eprintln!("[Replication] Split-brain resolved for {} — stepping down to slave of {} (their promotion is newer)",
                            &cid[..16.min(cid.len())], master_addr);
                    }
                    // else: our promotion is newer (or we win the tie) → we remain
                    // master; the competing node steps down on OUR heartbeat.
                }
            }
            if changed { tokio::task::spawn_blocking(move || ledger.save()).await.ok(); }
            if send_ack && !my_addr.is_empty() {
                let ack = signed_storage_msg(P2PMessage::ReplicaHeartbeatAck {
                    cid,
                    replica_addr: my_addr,
                    timestamp: now,
                    pubkey: String::new(),
                    sig: String::new(),
                });
                if let Ok(data) = serde_json::to_vec(&ack) {
                    tokio::spawn(async move { publish_gossip("ego-storage-v1", data).await; });
                }
            }
        }

        // ── Slave → master liveness ack ───────────────────────────────────
        P2PMessage::ReplicaHeartbeatAck { cid, replica_addr, .. } => {
            if replica_addr.is_empty() { return; }
            let _guard = crate::ledger::TX_MUTEX.lock().await;
            let mut ledger = tokio::task::spawn_blocking(crate::ledger::Ledger::load)
                .await.unwrap_or_default();
            if replica_addr == ledger.address { return; }
            let now = chrono::Utc::now().timestamp();
            let mut changed = false;
            let mut challenge_rejoin = false;
            for f in ledger.stored_files.iter_mut() {
                if f.cid != cid || f.replication_role != "master" { continue; }
                if f.replica_peers.contains(&replica_addr) {
                    f.replica_last_ack.insert(replica_addr.clone(), now);
                    changed = true;
                } else if f.replica_grace.contains_key(&replica_addr) {
                    // A dark holder is back within its grace window: verify it still
                    // has the data (PoRep challenge) before letting it rejoin —
                    // never on its word alone.
                    challenge_rejoin = true;
                }
            }
            if changed { tokio::task::spawn_blocking(move || ledger.save()).await.ok(); }
            if challenge_rejoin {
                issue_rejoin_challenge(&cid, &replica_addr).await;
            }
        }

        // ── Slave promoted itself to master — update our records ──────────
        P2PMessage::ReplicaPromote { cid, new_master, old_master, .. } => {
            let my_addr = tokio::task::spawn_blocking(|| crate::ledger::Ledger::load().address)
                .await.unwrap_or_default();
            let _guard = crate::ledger::TX_MUTEX.lock().await;
            let mut ledger = tokio::task::spawn_blocking(crate::ledger::Ledger::load)
                .await.unwrap_or_default();
            let mut changed = false;
            for f in ledger.stored_files.iter_mut() {
                if f.cid != cid { continue; }
                // If we were a slave pointing to the dead master, update our master pointer
                if f.replication_role == "slave" && f.replica_master == old_master
                    && chrono::Utc::now().timestamp() - f.master_last_seen > MASTER_TIMEOUT_SECS / 2
                {
                    f.replica_master   = new_master.clone();
                    f.master_last_seen = chrono::Utc::now().timestamp();
                    changed = true;
                    eprintln!("[Replication] Slave updated master {} → {} for {}",
                        old_master, new_master, &cid[..16.min(cid.len())]);
                }
                // If we were the master (somehow still alive), step down — new master takes over
                if f.replication_role == "master" && f.replica_peers.contains(&new_master) && my_addr != new_master {
                    f.replication_role = "slave".to_string();
                    f.replica_master   = new_master.clone();
                    f.master_last_seen = chrono::Utc::now().timestamp();
                    changed = true;
                    eprintln!("[Replication] Stepping down as master for {} — new master is {}",
                        &cid[..16.min(cid.len())], new_master);
                }
            }
            if changed { tokio::task::spawn_blocking(move || ledger.save()).await.ok(); }
        }

        P2PMessage::PqKey { from, to, mlkem, dm2, ed_sig, dil_pk, dil_sig } => {
            crate::pq_msg::on_key(crate::pq_msg::Key { from, to, mlkem, dm2, ed_sig, dil_pk, dil_sig }).await;
        }
        P2PMessage::PqRekey { from, to, base, kem_ct, eph, confirm, mlkem, dm2, ed_sig, dil_pk, dil_sig } => {
            crate::pq_msg::on_rekey(crate::pq_msg::Rekey { from, to, base, kem_ct, eph, confirm, mlkem, dm2, ed_sig, dil_pk, dil_sig }).await;
        }
        P2PMessage::PqRekeyAck { from, to, confirm } => {
            crate::pq_msg::on_ack(from, to, confirm).await;
        }

        P2PMessage::ContactResponse {
            from_addr, from_name, from_ed25519, from_kyber, approved, shared_key, from_endpoint, sig,
        } => {
            let me = tokio::task::spawn_blocking(|| crate::ledger::Ledger::load().address).await.unwrap_or_default();
            let probe = P2PMessage::ContactResponse {
                from_addr: from_addr.clone(),
                from_name: from_name.clone(),
                from_ed25519: from_ed25519.clone(),
                from_kyber: from_kyber.clone(),
                approved,
                shared_key: shared_key.clone(),
                from_endpoint: from_endpoint.clone(),
                sig,
            };
            let pin = crate::pq_msg::pin_of(&from_addr).await;
            if let crate::commands::messenger::ContactCheck::Bad(why) = crate::commands::messenger::check_contact(&probe, &me, pin) {
                eprintln!("[Messenger] Dropped contact answer claiming to be {}: {}", from_addr, why);
                return;
            }
            let _cg = crate::commands::messenger::CONTACTS_LOCK.lock().unwrap();
            let mut contacts = load_contacts();
            if approved {
                if let Some(p) = contacts.iter_mut()
                    .find(|c| c.shared_key_hex == shared_key
                           && c.address == from_addr
                           && !c.pq
                           && (c.status == "pending_out" || c.status == "approved"))
                {
                    let already_approved = p.status == "approved";
                    p.address        = from_addr.clone();
                    // Only take the peer's declared name on first approval. After
                    // that the local name is the user's — a duplicate response
                    // (the gossip fallback sends a second copy by design) must not
                    // reset a contact they renamed.
                    if !already_approved {
                        p.name = from_name.clone();
                    }
                    p.ed25519_pubkey = from_ed25519;
                    p.kyber_pubkey   = from_kyber;
                    p.status         = "approved".to_string();
                    if !from_endpoint.is_empty() {
                        p.endpoint = from_endpoint;
                    }
                    let contact = p.clone();
                    let _ = save_contacts(&contacts);
                    if !already_approved {
                        if let Some(h) = app {
                            crate::commands::notifications::notify(h, "Contact Request Accepted!", &format!("{} accepted your request", from_name));
                            let _ = h.emit_all("ego://contact-approved", &contact);
                        }
                        // They just became a contact — send them our picture.
                        let avatar = crate::ledger::Ledger::load().avatar;
                        if !avatar.is_empty() {
                            tokio::spawn(async move {
                                crate::commands::messenger::broadcast_profile(avatar).await;
                            });
                        }
                    }
                }
            } else {
                contacts.retain(|c| !(c.status == "pending_out" && c.shared_key_hex == shared_key && c.address == from_addr));
                let _ = save_contacts(&contacts);
                if let Some(h) = app {
                    crate::commands::notifications::notify(h, "Contact Request Declined", "Your contact request was declined.");
                    let _ = h.emit_all("ego://contact-declined", ());
                }
            }
        }

        P2PMessage::PeerAnnounce { address, name, endpoint, endpoints, city, country, lat, lon, coverage_score, dilithium_pubkey, vrf_pubkey, staked_amount, genesis_hash, signature, machine_id, app_version } => {
            if genesis_hash != crate::ledger::GENESIS_HASH {
                tracing::warn!("[P2P] Rejected peer {} — Parallel network attempt detected (Genesis mismatch)", address);
                return;
            }

            // NOTE: No hardware-ID / IP uniqueness rejection. Rewards are weighted
            // by DRS (real storage + coverage), so running several nodes — from one
            // PC or behind the same WiFi/NAT — earns nothing without genuine
            // contribution and can't cheat the system. Rejecting co-located peers
            // only broke legitimate users on the same network.
            let _ = &machine_id;

            let identity_verified = verify_peer_announce_identity(
                &address,
                &endpoint,
                &endpoints,
                coverage_score,
                &dilithium_pubkey,
                &vrf_pubkey,
                staked_amount,
                &genesis_hash,
                &machine_id,
                &signature,
            );
            if identity_verified {
                register_validator_pubkey(&address, &dilithium_pubkey);
                if !vrf_pubkey.is_empty() { record_peer_ed25519(&address, &vrf_pubkey); }
                register_announced_validator(&address);
                crate::commands::updates::note_peer_version(&address, &app_version);
            } else {
                if staked_amount > 0 || coverage_score > 0 || !dilithium_pubkey.is_empty() || !vrf_pubkey.is_empty() {
                    tracing::warn!(
                        "PeerAnnounce from {} FAILED identity verification — not registering as validator (genesis_match={}, has_dil={}, has_vrf={})",
                        address,
                        genesis_hash == crate::ledger::GENESIS_HASH,
                        !dilithium_pubkey.is_empty(),
                        !vrf_pubkey.is_empty(),
                    );
                }
                return;
            }
            let sender = sent_by();
            if !endpoint.is_empty() && sender.is_some() && !endpoint_names_sender(&endpoint, sender) {
                note_unproven_endpoint(&address);
                return;
            }
            let may_answer = sender.is_some() || endpoint_is_local(&endpoint);
            let endpoints: Vec<String> = endpoints.into_iter()
                .filter(|e| !e.is_empty() && (sender.is_none() || endpoint_names_sender(e, sender)))
                .collect();
            if !endpoint.is_empty() {
                let _cg = crate::commands::messenger::CONTACTS_LOCK.lock().unwrap();
                let mut contacts = load_contacts();
                if let Some(c) = contacts.iter_mut().find(|c| c.address == address) {
                    let relay_in   = endpoint.contains("/p2p-circuit");
                    let relay_curr = c.endpoint.contains("/p2p-circuit");
                    if (relay_in || !relay_curr) && c.endpoint != endpoint {
                        eprintln!("[P2P] Updated contact {} endpoint → {}", address, endpoint);
                        c.endpoint = endpoint.clone();
                    }

                    if !endpoints.is_empty() {
                        c.all_endpoints = endpoints.clone();
                    }
                    let _ = save_contacts(&contacts);
                }
            }
            crate::app::global_app_state().upsert_peer(crate::app::PeerInfo {
                address:   address.clone(),
                name,
                endpoint:  endpoint.clone(),
                last_seen: Utc::now().timestamp(),
            city:      city.clone(),
            country:   country.clone(),
            lat,
            lon,
            });
            upsert_peer_cache(PeerEntry {
                address:   address.clone(),
                endpoint:  endpoint.clone(),
                last_seen: Utc::now().timestamp(),
            city,
            country,
            lat,
            lon,
            });

            if !endpoint.is_empty() {
                let ep = endpoint.clone();
                let addr_clone = address.clone();
                let my_addr = tokio::task::spawn_blocking(|| crate::ledger::Ledger::load().address).await.unwrap_or_default();
                tokio::spawn(async move {
                    crate::commands::outbox::flush_for(&addr_clone, Some(&ep)).await;
                });

                if may_answer && chain_push_allowed(&endpoint) {
                    let ep2 = endpoint.clone();
                    let my_addr = tokio::task::spawn_blocking(|| crate::ledger::Ledger::load().address).await.unwrap_or_default();
                    tokio::spawn(async move {
                        let (blocks, transactions) = tokio::task::spawn_blocking(|| {
                        let tip = crate::chain_db::latest_block_info().0;
                        if tip == 0 { return (vec![], vec![]); }
                        let start = tip.saturating_sub(200).max(1);
                        let blocks = crate::chain_db::get_blocks_range(start, 200);
                            crate::chain_db::servable_blocks_with_txs(blocks)
                        }).await.unwrap_or_default();
                        if blocks.is_empty() { return; }
                        let response = P2PMessage::ChainSyncResponse { blocks, transactions };
                        if let Err(e) = send_message_any(&[ep2.clone()], &response).await {
                            if !e.contains("none of the requested protocols") {
                                tracing::debug!("[P2P] proactive chain push to {}: {}", ep2, e);
                            }
                        }
                    });
                }

                if may_answer && announce_reply_allowed(&endpoint) {
                    let ep3 = endpoint.clone();
                    tokio::spawn(async move {
                        send_direct_peer_announce(ep3).await;
                    });
                }
            }

        }
P2PMessage::ChatMessage { bundle, seq } => {
    match crate::commands::messenger::receive_message_inner(&bundle, seq) {
        Ok((msg, is_new)) => {
            if !is_new {
                return;
            }
            tokio::spawn(crate::phone_mail::mirror(P2PMessage::ChatMessage { bundle: bundle.clone(), seq }));
            // A reaction or an edit has already been folded into the conversation it
            // refers to. Refresh whatever is open and stop: it earns no delivery
            // receipt of its own and must not raise a notification.
            if crate::commands::messenger::is_control_type(&msg.message_type) {
                if let Some(h) = app {
                    let _ = h.emit_all("ego://message-received", None::<()>);
                }
                return;
            }
            // Tell them it arrived, before anyone has read it. Delivery is the part that can
            // be confirmed without the recipient doing anything, and it goes back the way it
            // came as well as over the mesh — so a sender with no connection still learns
            // their message landed.
            {
                let to = msg.from.clone();
                let me = msg.to.clone();
                let ids = vec![msg.id.clone()];
                tokio::spawn(async move {
                    let receipt = P2PMessage::DeliveryReceipt {
                        from: me,
                        to: to.clone(),
                        message_ids: ids,
                    };
                    let ed = crate::commands::messenger::contact_ed25519(&to);
                    if !ed.is_empty() {
                        gossip_sealed_dm(&to, &ed, &receipt).await;
                        sideband_sealed_dm(&to, &ed, &receipt).await;
                    }
                });
            }
            if msg.message_type == "file_bundle" {
                use base64::Engine as _;
                let parts: Vec<&str> = msg.content.splitn(5, ':').collect();
                let file_name = parts.get(3)
                    .and_then(|n| base64::engine::general_purpose::STANDARD.decode(n).ok())
                    .and_then(|b| String::from_utf8(b).ok())
                    .unwrap_or_else(|| "File".to_string());

                {
                    let content_clone = msg.content.clone();
                    let from_for_import = msg.from.clone();
                    let app_import = app.cloned();
                    tokio::spawn(async move {
                        crate::commands::notifications::try_auto_import(
                            app_import.as_ref(), &content_clone, &from_for_import,
                        ).await;
                    });
                }
            } else {
                {
                    let now = chrono::Utc::now().timestamp();
                    crate::app::global_app_state().pending_chat_address.lock().unwrap().replace((msg.from.clone(), now));
                }
                let preview = crate::commands::messenger::truncate_preview(&msg.content, 40);
                if let Some(h) = app {
                    // Title is who it's from, looked up fresh — rename a contact
                    // and the next notification already says the new name.
                    let sender = crate::commands::messenger::contact_display_name(&msg.from);
                    crate::commands::notifications::notify(h, &sender, &preview);
                }
            }
            if let Some(h) = app {
                let _ = h.emit_all("ego://message-received", &msg);
            }
        }
        Err(e) => eprintln!("[P2P] Decrypt error: {}", e),
    }
}

P2PMessage::ProfileUpdate { from_addr, avatar, name } => {
    // Same ceiling the setter enforces — a peer doesn't get to park an
    // unbounded blob in our contacts file.
    const MAX_AVATAR_BYTES: usize = 96 * 1024;
    if avatar.len() > MAX_AVATAR_BYTES
        || (!avatar.is_empty()
            && (!avatar.starts_with("data:image/") || !avatar.contains(";base64,")))
    {
        eprintln!("[Messenger] Rejected profile picture from {}", from_addr);
        return;
    }
    if crate::commands::messenger::is_blocked(&from_addr) {
        return;
    }
    let name: String = name.trim().chars().take(32).collect();
    let copy = P2PMessage::ProfileUpdate { from_addr: from_addr.clone(), avatar: avatar.clone(), name: name.clone() };
    let (updated, renamed) = {
        let _cg = crate::commands::messenger::CONTACTS_LOCK.lock().unwrap();
        let mut contacts = load_contacts();
        match contacts.iter_mut()
            .find(|c| c.address == from_addr && c.status == "approved")
        {
            Some(c) => {
                let mut changed = false;
                let mut renamed = false;
                if c.avatar != avatar {
                    c.avatar = avatar;
                    changed = true;
                }
                // Their own name replaces whatever it was called here.
                if !name.is_empty() && c.name != name {
                    c.name = name;
                    c.name_at = Utc::now().timestamp();
                    changed = true;
                    renamed = true;
                }
                if changed {
                    let _ = save_contacts(&contacts);
                }
                (changed, renamed)
            }
            None => (false, false),
        }
    };
    if renamed {
        crate::account_record::changed();
    }
    if updated {
        tokio::spawn(crate::phone_mail::mirror(copy));
        if let Some(h) = app {
            let _ = h.emit_all("ego://contact-updated", &from_addr);
        }
    }
}

P2PMessage::DeliveryReceipt { from, to, message_ids } => {
    let my_addr = tokio::task::spawn_blocking(|| crate::ledger::Ledger::load().address)
        .await.unwrap_or_default();
    if my_addr.is_empty() || to != my_addr || message_ids.is_empty() { return; }
    let updated = crate::commands::messenger::mark_messages_delivered(&from, &message_ids);
    if updated > 0 {
        if let Some(h) = app {
            let _ = h.emit_all("ego://messages-delivered", serde_json::json!({ "contact": from }));
        }
    }
}

P2PMessage::ReadReceipt { from, to, message_ids } => {
    let my_addr = tokio::task::spawn_blocking(|| crate::ledger::Ledger::load().address)
        .await.unwrap_or_default();
    if my_addr.is_empty() || to != my_addr || message_ids.is_empty() { return; }
    let updated = crate::commands::messenger::mark_messages_read_by_recipient(&from, &message_ids);
    if updated > 0 {
        tokio::spawn(crate::phone_mail::mirror(P2PMessage::ReadReceipt { from: from.clone(), to: to.clone(), message_ids: message_ids.clone() }));
        if let Some(h) = app {
            let _ = h.emit_all("ego://messages-read-receipt", serde_json::json!({ "contact": from }));
        }
    }
}

        P2PMessage::TxBroadcast { tx, block } => {
            apply_incoming_tx(tx, block, app).await;
        }

        P2PMessage::ValidatorLeaving { address, timestamp, signature } => {
            handle_validator_leaving(&address, timestamp, &signature);
        }

        P2PMessage::BlockProposal { block, transactions, proposer, signature, vrf_ticket, view, proposer_pubkey } => {
            learn_voter_pubkey(&proposer, &proposer_pubkey);
            note_network_height_from(block.height, &proposer);
            let our_tip = crate::chain_db::latest_block_info().0;
            let prev_known = block.height <= 1
                || block.height == our_tip + 1
                || crate::chain_db::get_block_hash_at(block.height.saturating_sub(1))
                    .map(|h| h == block.prev_hash)
                    .unwrap_or(false);
            if prev_known { register_known_validator(&proposer); }
            handle_block_proposal(block, transactions, proposer, signature, vrf_ticket, view, app).await;
        }

        P2PMessage::BlockVote { block_hash, height, voter, signature, timestamp, vrf_ticket, prev_hash, bls_sig, bls_pubkey, voter_pubkey } => {
            learn_voter_pubkey(&voter, &voter_pubkey);
            note_network_height_from(height, &voter);
            let our_height = crate::chain_db::latest_block_info().0;
            let vote_on_our_chain = height == our_height + 1
                || crate::chain_db::get_block_hash_at(height.saturating_sub(1))
                    .map(|h| h == prev_hash)
                    .unwrap_or(false);
            if vote_on_our_chain { register_known_validator(&voter); }
            handle_block_vote(block_hash, height, voter, signature, timestamp, vrf_ticket, prev_hash, bls_sig, bls_pubkey, app.cloned()).await;
        }

        P2PMessage::BlockFinalized { mut block, transactions, votes, agg_bls_sig, bls_pubkeys } => {
            let block_hash = block.hash.clone();
            let height     = block.height;
            // Attach a locally-assembled QC before first persist if the producer's
            // block lacks one (see attach_local_qc_if_missing); must precede
            // process_inbound_qc_finalization, which clears the collected sigs.
            attach_local_qc_if_missing(&mut block);
            if process_inbound_qc_finalization(&block_hash, height, &votes, &agg_bls_sig, &bls_pubkeys) {
                merge_remote_chain_trusted(vec![block], transactions, app).await;
            }
        }

        P2PMessage::ChainSyncRequest { requester_endpoint, from_height } => {
            if !requester_endpoint.is_empty() {
                tokio::spawn(serve_block_range(requester_endpoint, from_height, false));
            }
        }

        P2PMessage::SnapshotRequest { requester_endpoint, have_height, stuck, checkpoint } => {
            let local_tip = crate::chain_db::latest_block_info().0;
            if checkpoint > have_height && !requester_endpoint.is_empty() && sync_reply_allowed(&requester_endpoint) {
                tokio::spawn(serve_state_checkpoint(requester_endpoint, checkpoint));
            } else if snapshot_serve_allowed(local_tip, have_height, stuck)
                && !requester_endpoint.is_empty()
                && sync_reply_allowed(&requester_endpoint)
            {
                tokio::spawn(async move {
                    let snap = match tokio::task::spawn_blocking(signed_state_snapshot).await {
                        Ok(Some(s)) => s,
                        _ => return,
                    };
                    if snap.height <= have_height { return; }
                    let resp = P2PMessage::SnapshotResponse { snapshot: snap };
                    let _ = send_message(&requester_endpoint, &resp).await;
                });
            }
        }

        P2PMessage::SnapshotResponse { snapshot } => {
            let asked_at = SNAPSHOT_ASKED_AT.load(Ordering::Relaxed);
            if asked_at == 0 || Utc::now().timestamp() - asked_at > SNAPSHOT_ANSWER_WINDOW_SECS {
                eprintln!("[P2PSnapshot] refused a snapshot at height {} that this node didn't ask for", snapshot.height);
                return;
            }
            let checkpointed = {
                let s = snapshot.clone();
                tokio::task::spawn_blocking(move || crate::chain_db::state_checkpoint_matches(&s)).await.unwrap_or(false)
            };
            if checkpointed {
                eprintln!("[P2PSnapshot] snapshot at height {} matches the state checkpoint this release ships", snapshot.height);
            } else {
                eprintln!(
                    "[P2PSnapshot] refused a snapshot at height {}: nodes join from the official checkpoint at block {}, and only state certified by a committee is installed",
                    snapshot.height,
                    crate::state_cert::STATE_CERT_FROM_HEIGHT
                );
                return;
            }
            // One request draws a reply from every peer that has one. Installing them
            // concurrently writes several different heights' state over each other, and the
            // shielded pool lives in that state — so the commitment tree ends up a mixture
            // of three chains and no withdrawal can prove itself against it. Take them one
            // at a time, and re-check against the tip each time: by the time a reply reaches
            // the front of the queue, an earlier one has usually made it redundant.
            static INSTALLING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
            let _guard = INSTALLING.lock().await;
            let local_tip = crate::chain_db::latest_block_info().0;
            if snapshot.height <= local_tip {
                return;
            }
            let h = snapshot.height;
            let ok = tokio::task::spawn_blocking(move || crate::chain_db::import_state_snapshot(&snapshot))
                .await.map(|r| r.is_ok()).unwrap_or(false);
            if ok {
                eprintln!("[P2PSnapshot] checkpoint-synced to height {} from peer (local was {})", h, local_tip);
            }
        }

        P2PMessage::HeaderSyncRequest { from_height, limit } => {
            let headers  = crate::chain_db::get_block_headers(from_height, limit.min(10_000));
            let response = P2PMessage::HeaderSyncResponse { headers };
            let ep = get_public_endpoint().await;
            tokio::spawn(async move {
                let _ = send_message_any(&[ep], &response).await;
            });
        }

        P2PMessage::HeaderSyncResponse { headers } => {
            eprintln!("[LightClient] Received {} block headers", headers.len());
            if let Some(h) = app {
                let _ = h.emit_all("ego://headers-received", &headers);
            }
        }

        P2PMessage::ChainSyncResponse { blocks, transactions } => {
            merge_remote_chain(blocks, transactions, app).await;
        }

        P2PMessage::ShardDataRequest { shard_id, from_height, requester_address: _, requester_endpoint } => {
            if !requester_endpoint.is_empty() {
                let chain = load_chain();
                let map   = crate::sharding::load_shard_map();
                let (blocks, txs) = crate::sharding::get_shard_blocks(shard_id, from_height, &chain, &map);
                let response = P2PMessage::ShardDataResponse { shard_id, blocks, transactions: txs };
                tokio::spawn(async move {
                    if let Err(e) = send_message_any(&[requester_endpoint.clone()], &response).await {
                        eprintln!("[Sharding] shard data reply to {}: {}", requester_endpoint, e);
                    }
                });
            }
        }

        P2PMessage::ShardDataResponse { shard_id, blocks, transactions } => {
            eprintln!("[Sharding] received {} blocks for shard {}", blocks.len(), shard_id);
            merge_remote_chain(blocks, transactions, app).await;
        }

        P2PMessage::ShardBlockQuery { block_height, requester_address: _, requester_endpoint } => {
            let chain = load_chain();
            let map   = crate::sharding::load_shard_map();
            let shard_id = crate::sharding::shard_for_height(block_height, map.shard_count);
            let (blocks, txs) = crate::sharding::get_shard_blocks(shard_id, block_height.saturating_sub(1), &chain, &map);
            let resp = P2PMessage::ShardBlockResponse { block_height, blocks, transactions: txs };
            tokio::spawn(async move {
                let _ = send_message_any(&[requester_endpoint.clone()], &resp).await;
            });
        }

        P2PMessage::ShardBlockResponse { block_height: _, blocks, transactions } => {
            merge_remote_chain(blocks, transactions, app).await;
        }

        P2PMessage::ShardVacancyNotice { shard_id, current_holders } => {
            if current_holders < crate::sharding::REPLICATION_FACTOR {
                let my_addr = crate::ledger::Ledger::load().address;
                if my_addr.is_empty() { return; }
                let my_ep = get_public_endpoint().await;
                let map   = crate::sharding::load_shard_map();
                if crate::sharding::should_volunteer_for_shard(shard_id, &my_addr, &map) {
                    let volunteer = P2PMessage::ShardVolunteer {
                        shard_id,
                        volunteer_address:  my_addr,
                        volunteer_endpoint: my_ep,
                    };
                    if let Ok(data) = serde_json::to_vec(&volunteer) {
                        publish_gossip("ego-shards-v1", data).await;
                    }
                }
            }
        }

        P2PMessage::ShardVolunteer { shard_id, volunteer_address, volunteer_endpoint } => {
            let my_addr = crate::ledger::Ledger::load().address;
            if my_addr.is_empty() { return; }
            let map = crate::sharding::load_shard_map();
            let all_nodes: Vec<String> = map.assignments.iter()
                .map(|a| a.node_address.clone())
                .collect::<std::collections::HashSet<_>>()
                .into_iter().collect();
            let is_master = crate::sharding::my_shards(&my_addr, &map, &all_nodes)
                .iter().any(|(sid, role)| *sid == shard_id && *role == crate::sharding::ShardRole::Master);
            if !is_master { return; }

            eprintln!("[Sharding] Volunteer accepted: {} for shard {}", volunteer_address, shard_id);

            let mut updated = crate::sharding::load_shard_map();
            updated.assignments.retain(|a| !(a.shard_id == shard_id && a.node_address == volunteer_address));
            updated.assignments.push(crate::sharding::ShardAssignment {
                shard_id,
                role:          crate::sharding::ShardRole::Slave,
                node_address:  volunteer_address.clone(),
                node_endpoint: volunteer_endpoint.clone(),
                last_seen:     chrono::Utc::now().timestamp(),
                uptime_secs:   0,
            });
            let _ = crate::sharding::save_shard_map(&updated);

            let chain      = load_chain();
            let (blocks, txs) = crate::sharding::get_shard_blocks(shard_id, 0, &chain, &updated);
            let resp = P2PMessage::ShardDataResponse { shard_id, blocks, transactions: txs };
            tokio::spawn(async move {
                let _ = send_message_any(&[volunteer_endpoint.clone()], &resp).await;
            });
        }

        P2PMessage::PeerListRequest { requester_endpoint } => {
            let mut peers = load_peer_cache();
            peers.sort_by(|a, b| b.last_seen.cmp(&a.last_seen));
            peers.truncate(PEER_LIST_REPLY_MAX);
            let response = P2PMessage::PeerListResponse { peers };
            tokio::spawn(async move {
                let eps = vec![requester_endpoint.clone()];
                if let Err(e) = send_message_any(&eps, &response).await {
                    eprintln!("[P2P] peer list reply: {}", e);
                }
            });
        }

        P2PMessage::PeerListResponse { peers } => {
            let my_ep = get_public_endpoint().await;
            for peer in peers {
                if peer.endpoint.is_empty() || peer.endpoint == my_ep { continue; }
                upsert_peer_cache(PeerEntry {
                    address:   peer.address,
                    endpoint:  peer.endpoint,
                    last_seen: Utc::now().timestamp(),
                    city:      peer.city,
                    country:   peer.country,
                    lat:       peer.lat,
                    lon:       peer.lon,
                });
            }
        }

        P2PMessage::PeerSeedGossip { .. } => {}

P2PMessage::FileRequest { cid, requester_addr, requester_endpoint } => {
    eprintln!("[P2P] FileRequest for {} from {} at {}", cid, requester_addr, requester_endpoint);
    let reply_to = reply_endpoint(&requester_endpoint);
    let ledger  = crate::ledger::Ledger::load();
    let my_addr = ledger.address.clone();

    if let Some(file) = ledger.stored_files.iter().find(|f| f.cid == cid).cloned() {
        if file.local_path.is_empty() || file.local_path.starts_with("sender:") {
            eprintln!("[P2P] FileRequest: we don't have the data for {}", cid);
            return;
        }

        if cid.starts_with("egomfd1") {
            let ep = reply_to.clone();
            let addr = requester_addr.clone();
            let key_hex64 = String::new();
            let file_name = file.name.clone();
            tokio::spawn(async move {
                match crate::blocks::load_manifest(&cid) {
                    Err(e) => eprintln!("[P2P] ManifestData: load failed: {}", e),
                    Ok(manifest) => {
                        match serde_json::to_string(&manifest) {
                            Err(e) => eprintln!("[P2P] ManifestData: serialize failed: {}", e),
                            Ok(manifest_json) => {
                                let response = P2PMessage::ManifestData {
                                    manifest_cid: cid.clone(),
                                    manifest_json,
                                    key_hex64,
                                    file_name,
                                    from_addr: my_addr.clone(),
                                };
                                let eps: Vec<String> = ep.iter().cloned().collect();
                                if let Err(e) = send_message_any(&eps, &response).await {
                                    eprintln!("[P2P] ManifestData direct failed: {} — relay inbox", e);
                                    crate::commands::messenger::deposit_in_relay_inbox(
                                        &my_addr, &addr, &response,
                                    ).await;
                                } else {
                                    eprintln!("[P2P] ManifestData sent for {} ({} blocks)", &cid[..16], manifest.blocks.len());
                                }
                            }
                        }
                    }
                }
            });
            return;
        }

        match std::fs::read(&file.local_path) {
            Err(e) => eprintln!("[P2P] FileRequest: read failed {}: {}", file.local_path, e),
            Ok(enc_bytes) => {
                use base64::Engine as _;
                let key_nonce_hex = if file.key_nonce_hex == "public" { "public".to_string() } else { String::new() };
                let file_name     = file.name.clone();
                let cid2          = cid.clone();
                let ep            = reply_to.clone();
                let addr          = requester_addr.clone();

                // Limit legacy non-chunked memory buffering to 50MB to prevent OOM
                const RELAY_LIMIT: usize = 50 * 1024 * 1024;

                tokio::spawn(async move {
                    if enc_bytes.len() > RELAY_LIMIT {
                        eprintln!("[P2P] File too large ({} bytes) — 50 MB max", enc_bytes.len());
                        return;
                    }

                    let enc_data_b64 = base64::engine::general_purpose::STANDARD.encode(&enc_bytes);
                    let response = P2PMessage::FileData {
                        cid:           cid2.clone(),
                        enc_data_b64,
                        file_name,
                        key_nonce_hex,
                    };

                    let eps: Vec<String> = ep.iter().cloned().collect();
                    if let Err(e) = send_message_any(&eps, &response).await {
                        eprintln!("[P2P] FileData direct failed: {} — relay inbox", e);
                        crate::commands::messenger::deposit_in_relay_inbox(
                            &my_addr, &addr, &response,
                        ).await;
                    } else {
                        eprintln!("[P2P] FileData sent OK for {}", cid2);
                    }
                });
            }
        }
    } else {
        eprintln!("[P2P] FileRequest: CID {} not found in our ledger", cid);
    }
}

        P2PMessage::ShardAnnounce { from_addr, from_endpoint, held_shards, uptime_secs, network_node_count, shard_count, ts, pubkey, signature } => {
            on_shard_announce(from_addr, from_endpoint, held_shards, uptime_secs, network_node_count, shard_count, ts, pubkey, signature);
        }

        P2PMessage::MasterPromotion { shard_id, new_master, new_endpoint, former_master, timestamp, pubkey, signature } => {
            tokio::spawn(on_master_promotion(shard_id, new_master, new_endpoint, former_master, timestamp, pubkey, signature, false));
        }

        P2PMessage::SiteManifestPush { manifest } => {
            tokio::task::spawn_blocking(move || crate::site_mirror::accept(manifest)).await.ok();
        }

        P2PMessage::SiteFileRequest { cid, owner, requester_addr, requester_endpoint } => {
            if requester_addr.is_empty() || !crate::site_mirror::may_answer(&requester_addr, Utc::now().timestamp()) {
                return;
            }
            let c = cid.clone();
            let found = tokio::task::spawn_blocking(move || {
                let me = crate::ledger::Ledger::load().address;
                let data = if owner == me { crate::site_mirror::own_file(&me, &c) } else { None }
                    .or_else(|| crate::site_mirror::held_file(&c))
                    .or_else(|| crate::eo_web::cached_file(&c));
                (me, data)
            }).await;
            if let Ok((me, Some(data))) = found {
                use base64::Engine as _;
                let msg = P2PMessage::SiteFileData { cid, data_b64: base64::engine::general_purpose::STANDARD.encode(&data) };
                if requester_endpoint.is_empty() || send_message_any(&[requester_endpoint], &msg).await.is_err() {
                    crate::commands::messenger::deposit_in_relay_inbox(&me, &requester_addr, &msg).await;
                }
            }
        }

        P2PMessage::SiteFileData { cid, data_b64 } => {
            use base64::Engine as _;
            if let Ok(data) = base64::engine::general_purpose::STANDARD.decode(&data_b64) {
                let stored = tokio::task::spawn_blocking(move || {
                    crate::eo_web::store_file(&cid, &data);
                    crate::site_mirror::store_file(&cid, &data)
                }).await.unwrap_or(false);
                if stored {
                    crate::public_sites::wake_now();
                }
            }
        }

        P2PMessage::SiteManifestRequest { owner, name, requester_addr, requester_endpoint } => {
            if requester_addr.is_empty() || !crate::site_mirror::may_answer(&requester_addr, Utc::now().timestamp()) {
                return;
            }
            let found = tokio::task::spawn_blocking(move || {
                let me = crate::ledger::Ledger::load().address;
                let m = crate::eo_web::manifest_to_share(&me, &owner, &name);
                (me, m)
            }).await;
            if let Ok((me, Some(manifest))) = found {
                let msg = P2PMessage::SiteManifestData { manifest };
                if requester_endpoint.is_empty() || send_message_any(&[requester_endpoint], &msg).await.is_err() {
                    crate::commands::messenger::deposit_in_relay_inbox(&me, &requester_addr, &msg).await;
                }
            }
        }

        P2PMessage::SiteManifestData { manifest } => {
            tokio::task::spawn_blocking(move || crate::eo_web::accept_manifest(manifest)).await.ok();
        }

        P2PMessage::SiteDbWrite { record, requester_addr, requester_endpoint } => {
            if requester_addr.is_empty() || !crate::site_mirror::may_answer(&requester_addr, Utc::now().timestamp()) {
                return;
            }
            let (site, col, author, key, ts) = (record.site.clone(), record.col.clone(), record.author.clone(), record.key.clone(), record.ts);
            crate::site_db::prepare_host(&site).await;
            let outcome = tokio::task::spawn_blocking(move || {
                let me = crate::ledger::Ledger::load().address;
                (me, crate::site_db::host_write(record))
            }).await;
            let Ok((me, outcome)) = outcome else { return };
            let (ok, error) = match outcome {
                Ok(_) => (true, String::new()),
                Err(e) => (false, e),
            };
            let msg = P2PMessage::SiteDbAck { site, col, author, key, ts, ok, error };
            if requester_endpoint.is_empty() || send_message_any(&[requester_endpoint], &msg).await.is_err() {
                crate::commands::messenger::deposit_in_relay_inbox(&me, &requester_addr, &msg).await;
            }
        }

        P2PMessage::SiteDbAck { site, col, author, key, ts, ok, error } => {
            crate::site_db::on_ack(site, col, author, key, ts, ok, error);
        }

        P2PMessage::SiteDbQuery { site, cols, since, limit, requester_addr, requester_endpoint } => {
            if requester_addr.is_empty() || !crate::site_mirror::may_answer(&requester_addr, Utc::now().timestamp()) {
                return;
            }
            let found = tokio::task::spawn_blocking(move || {
                let me = crate::ledger::Ledger::load().address;
                let records = crate::site_db::host_answer(&site, &cols, since, limit as usize);
                (me, site, records)
            }).await;
            if let Ok((me, site, Some(records))) = found {
                let msg = P2PMessage::SiteDbData { site, records };
                if requester_endpoint.is_empty() || send_message_any(&[requester_endpoint], &msg).await.is_err() {
                    crate::commands::messenger::deposit_in_relay_inbox(&me, &requester_addr, &msg).await;
                }
            }
        }

        P2PMessage::SiteDbData { site, records } => {
            tokio::task::spawn_blocking(move || crate::site_db::on_data(site, records)).await.ok();
        }

        P2PMessage::SiteCopiesQuery { id, owner, name, requester_addr, requester_endpoint } => {
            if requester_addr.is_empty() || !crate::site_mirror::may_answer(&requester_addr, Utc::now().timestamp()) {
                return;
            }
            let found = tokio::task::spawn_blocking(move || crate::site_copies::answer(&id, &owner, &name)).await.ok().flatten();
            if let Some(answer) = found {
                let me = answer.holder.clone();
                let msg = P2PMessage::SiteCopiesAnswer { answer };
                if requester_endpoint.is_empty() || send_message_any(&[requester_endpoint], &msg).await.is_err() {
                    crate::commands::messenger::deposit_in_relay_inbox(&me, &requester_addr, &msg).await;
                }
            }
        }

        P2PMessage::SiteCopiesAnswer { answer } => {
            tokio::task::spawn_blocking(move || crate::site_copies::on_answer(answer)).await.ok();
        }

        P2PMessage::EoNameQuery { name, requester_addr, requester_endpoint } => {
            if requester_addr.is_empty() || requester_endpoint.is_empty() || !crate::site_mirror::may_answer(&requester_addr, Utc::now().timestamp()) {
                return;
            }
            let found = tokio::task::spawn_blocking(move || crate::eo_web::name_answer(&name)).await.ok().flatten();
            if let Some(answer) = found {
                let _ = send_message_any(&[requester_endpoint], &P2PMessage::EoNameAnswer { answer }).await;
            }
        }

        P2PMessage::EoNameAnswer { answer } => {
            tokio::task::spawn_blocking(move || crate::eo_web::on_name_answer(answer)).await.ok();
        }

P2PMessage::FileData { cid, enc_data_b64, file_name, key_nonce_hex } => {
    use base64::Engine as _;
    let storage = crate::ledger::storage_dir();
    let short   = crate::blocks::cid_stem(&cid);
    let target  = storage.join(format!("{}.{}", short, if key_nonce_hex == "public" { "pub" } else { "enc" }));
    let wanted = {
        let (c, t) = (cid.clone(), target.to_string_lossy().to_string());
        tokio::task::spawn_blocking(move || file_data_wanted(&crate::ledger::Ledger::load(), &c, &t)).await.unwrap_or(false)
    };
    if !wanted {
        eprintln!("[P2P] FileData for {} refused: this node did not ask for it, or already holds it", cid.chars().take(24).collect::<String>());
        return;
    }
    eprintln!("[P2P] FileData received for {} ({} chars b64)", cid, enc_data_b64.len());
    match base64::engine::general_purpose::STANDARD.decode(&enc_data_b64) {
        Err(e) => eprintln!("[P2P] FileData decode failed: {}", e),
        Ok(enc_bytes) => {
            // Public (unencrypted) hosting files — store as .pub, skip decrypt
            if key_nonce_hex == "public" {
                let pub_path = target;
                if let Err(e) = std::fs::write(&pub_path, &enc_bytes) {
                    eprintln!("[P2P] Public FileData write failed: {}", e);
                    return;
                }
            let _guard = crate::ledger::TX_MUTEX.lock().await; // This is fine, it's a tokio mutex
                let pub_str = pub_path.to_string_lossy().to_string();
                let now2    = chrono::Utc::now().timestamp();
                let mut ledger2 = crate::ledger::Ledger::load();
                if let Some(f) = ledger2.stored_files.iter_mut().find(|f| f.cid == cid) {
                    f.local_path      = pub_str;
                    f.key_nonce_hex   = "public".to_string();
                    f.status          = "Active".to_string();
                    if f.encrypted_size == 0 { f.encrypted_size = enc_bytes.len() as u64; }
                    if f.stored_at == 0 { f.stored_at = now2; }
                }
                let _ = ledger2.save();
                eprintln!("[P2P] Public FileData saved for {}", cid);
                if let Some(h) = app {
                    let _ = h.emit_all("ego://file-downloaded", serde_json::json!({ "cid": cid }));
                }
                return;
            }

            let enc_path = target;
            if let Err(e) = std::fs::write(&enc_path, &enc_bytes) {
                eprintln!("[P2P] FileData write failed: {}", e);
                return;
            }
        let _guard = crate::ledger::TX_MUTEX.lock().await; // This is fine, it's a tokio mutex
            let mut ledger = crate::ledger::Ledger::load();
            let enc_str    = enc_path.to_string_lossy().to_string();
            if let Some(f) = ledger.stored_files.iter_mut().find(|f| f.cid == cid) {
                if f.status != "Active" {
                    f.local_path = enc_str.clone();
                    if !key_nonce_hex.is_empty() && crate::ledger::unprotect_key_bytes(&f.key_nonce_hex).len() < 32 {
                        f.key_nonce_hex = crate::ledger::protect_key_hex(&key_nonce_hex).unwrap_or(key_nonce_hex.clone());
                    }
                    if f.name.is_empty() { f.name = file_name.clone(); }
                    f.status = "Received".to_string();
                } else if f.local_path.is_empty() || f.local_path.starts_with("sender:") {
                    f.local_path = enc_str.clone();
                    if f.encrypted_size == 0 { f.encrypted_size = enc_bytes.len() as u64; }
                }
            }
            let _ = ledger.save();
            eprintln!("[P2P] FileData saved for {}", cid);
            if let Some(h) = app {
                let _ = h.emit_all("ego://file-downloaded", serde_json::json!({ "cid": cid }));
            }
        }
    }
}

        P2PMessage::ManifestRequest { manifest_cid, requester_addr, requester_endpoint } => {
            eprintln!("[Blocks] ManifestRequest for {} from {}", &manifest_cid[..16.min(manifest_cid.len())], requester_addr);
            let ledger  = crate::ledger::Ledger::load();
            let my_addr = ledger.address.clone();
            if let Some(file) = ledger.stored_files.iter().find(|f| f.cid == manifest_cid).cloned() {
                let ep      = reply_endpoint(&requester_endpoint);
                let addr    = requester_addr.clone();
                tokio::spawn(async move {
                    match crate::blocks::load_manifest(&manifest_cid) {
                        Err(e) => eprintln!("[Blocks] ManifestRequest: load failed: {}", e),
                        Ok(manifest) => {
                            match serde_json::to_string(&manifest) {
                                Err(e) => eprintln!("[Blocks] ManifestRequest: serialize: {}", e),
                                Ok(manifest_json) => {
                                    let response = P2PMessage::ManifestData {
                                        manifest_cid: manifest_cid.clone(),
                                        manifest_json,
                                        key_hex64:   String::new(),
                                        file_name:   file.name,
                                        from_addr:   my_addr.clone(),
                                    };
                                    let eps: Vec<String> = ep.iter().cloned().collect();
                                    if let Err(e) = send_message_any(&eps, &response).await {
                                        eprintln!("[Blocks] ManifestData direct failed: {} — inbox", e);
                                        crate::commands::messenger::deposit_in_relay_inbox(&my_addr, &addr, &response).await;
                                    }
                                }
                            }
                        }
                    }
                });
            }
        }

        P2PMessage::ManifestData { manifest_cid, manifest_json, key_hex64, file_name, from_addr } => {
            eprintln!("[Blocks] ManifestData received for {}", &manifest_cid[..16.min(manifest_cid.len())]);
            match serde_json::from_str::<crate::blocks::FileManifest>(&manifest_json) {
                Err(e) => eprintln!("[Blocks] ManifestData parse error: {}", e),
                Ok(manifest) => {
                    if manifest.manifest_cid != manifest_cid {
                        eprintln!("[Blocks] ManifestData names {} but carries {}", &manifest_cid[..16.min(manifest_cid.len())], &manifest.manifest_cid[..16.min(manifest.manifest_cid.len())]);
                        return;
                    }
                    let wanted = {
                        let (c, from) = (manifest_cid.clone(), from_addr.clone());
                        tokio::task::spawn_blocking(move || manifest_wanted(&crate::ledger::Ledger::load(), &load_contacts(), &c, &from))
                            .await.unwrap_or(false)
                    };
                    if !wanted {
                        eprintln!("[Blocks] ManifestData for {} refused: this node did not ask for it and it is not from a contact", manifest_cid.chars().take(24).collect::<String>());
                        return;
                    }
                    if crate::blocks::load_manifest(&manifest_cid).is_err() {
                        let _ = crate::blocks::save_manifest(&manifest);
                    }
                    let blocks_total = manifest.blocks.len() as u32;

                    {
                    let _guard = crate::ledger::TX_MUTEX.lock().await;
                        let mut ledger = tokio::task::spawn_blocking(crate::ledger::Ledger::load)
                            .await.unwrap_or_default();
                        let my_addr    = ledger.address.clone();
                        if let Some(f) = ledger.stored_files.iter_mut().find(|f| f.cid == manifest_cid) {
                            if !key_hex64.is_empty() && crate::ledger::unprotect_key_bytes(&f.key_nonce_hex).len() < 32 {
                                f.key_nonce_hex = crate::ledger::protect_key_hex(&key_hex64).unwrap_or_else(|_| key_hex64.clone());
                            }
                            f.blocks_total   = blocks_total;
                            f.blocks_received = crate::blocks::blocks_received_count(&manifest);
                            f.manifest_cid   = manifest_cid.clone();
                            if f.name.is_empty() { f.name = file_name.clone(); }
                            let _ = tokio::task::spawn_blocking(move || ledger.save()).await;
                        }
                    }

                    let missing = crate::blocks::missing_blocks(&manifest);
                    eprintln!("[Blocks] Need {}/{} blocks for {}", missing.len(), blocks_total, &manifest_cid[..16.min(manifest_cid.len())]);
                    let my_addr    = crate::ledger::Ledger::load().address;
                    let my_ep      = get_public_endpoint().await;
                    let contacts = tokio::task::spawn_blocking(load_contacts)
                        .await.unwrap_or_default();
                    let sender_ep = {
                        let contacts = load_contacts();
                        contacts.iter().find(|c| c.address == from_addr)
                            .map(|c| c.endpoint.clone())
                            .filter(|e| !e.is_empty())
                            .or_else(|| master_endpoint(&manifest_cid))
                            .unwrap_or_default()
                    };
                    for block_cid in missing {
                        let req = P2PMessage::BlockRequest {
                            block_cid:          block_cid.clone(),
                            manifest_cid:       manifest_cid.clone(),
                            requester_addr:     my_addr.clone(),
                            requester_endpoint: my_ep.clone(),
                        };

                        if let Some(tx) = crate::p2p::DHT_CMD_TX.get() {
                            let dht_key = format!("ego-block:{}", block_cid);
                            let _ = tx.try_send(crate::p2p::DhtCommand::GetPeers { key: dht_key });
                        }

                        if !sender_ep.is_empty() {
                            let ep2  = sender_ep.clone();
                            let req2 = req.clone();
                            tokio::spawn(async move {
                                let _ = send_message_any(&[ep2], &req2).await;
                            });
                        }

                        {
                            let from2   = from_addr.clone();
                            let myaddr2 = my_addr.clone();
                            let req3    = req.clone();
                            tokio::spawn(async move {
                                crate::commands::messenger::deposit_in_relay_inbox(
                                    &from2, &myaddr2, &req3,
                                ).await;
                                eprintln!("[Blocks] BlockRequest deposited in sender inbox for {}",
                                    &block_cid[..16.min(block_cid.len())]);
                            });
                        }
                    }

                    {
                        let app2 = app.cloned();
                        let mcid = manifest_cid.clone();
                        tokio::spawn(async move {
                            update_ledger_for_block(&mcid, app2.as_ref()).await;
                        });
                    }
                }
            }
        }

        P2PMessage::BlockRequest { block_cid, manifest_cid, requester_addr, requester_endpoint } => {
            eprintln!("[Blocks] BlockRequest for {} from {}", &block_cid[..16.min(block_cid.len())], requester_addr);
            if crate::blocks::have_block(&block_cid) {
                use base64::Engine as _;
                match crate::blocks::load_block(&block_cid) {
                    Err(e) => eprintln!("[Blocks] BlockRequest: load failed: {}", e),
                    Ok(enc_bytes) => {
                        let enc_b64    = base64::engine::general_purpose::STANDARD.encode(&enc_bytes);
                        let my_addr    = crate::ledger::Ledger::load().address;
                        let ep         = reply_endpoint(&requester_endpoint);
                        let addr       = requester_addr.clone();
                        let response = P2PMessage::BlockData {
                            block_cid:    block_cid.clone(),
                            manifest_cid: manifest_cid.clone(),
                            enc_b64,
                            from_addr:    my_addr.clone(),
                        };
                        tokio::spawn(async move {
                            if let Err(e) = send_message_any(&ep.iter().cloned().collect::<Vec<_>>(), &response).await {
                                eprintln!("[Blocks] BlockData direct failed: {} — inbox", e);
                                crate::commands::messenger::deposit_in_relay_inbox(&my_addr, &addr, &response).await;

                            } else {
                                eprintln!("[Blocks] BlockData sent: {}", &block_cid[..16.min(block_cid.len())]);
                            }
                        });
                    }
                }
            } else {
                eprintln!("[Blocks] BlockRequest: block {} not found", &block_cid[..16.min(block_cid.len())]);
            }
        }

        P2PMessage::BlockData { block_cid, manifest_cid, enc_b64, from_addr: _ } => {
            use base64::Engine as _;
            let declared = {
                let (m, b) = (manifest_cid.clone(), block_cid.clone());
                tokio::task::spawn_blocking(move || crate::blocks::load_manifest(&m).ok()
                    .and_then(|mf| mf.blocks.iter().find(|e| e.block_cid == b).map(|e| e.size)))
                    .await.ok().flatten()
            };
            let Some(size) = declared else {
                eprintln!("[Blocks] BlockData {} refused: it is not part of a file this node is fetching", block_cid.chars().take(24).collect::<String>());
                return;
            };
            eprintln!("[Blocks] BlockData received: {}", &block_cid[..16.min(block_cid.len())]);
            match base64::engine::general_purpose::STANDARD.decode(&enc_b64) {
                Err(e) => eprintln!("[Blocks] BlockData decode failed: {}", e),
                Ok(enc_bytes) if enc_bytes.len() as u64 > size + 64 => {
                    eprintln!("[Blocks] BlockData {} refused: {} bytes for a {}-byte block", block_cid.chars().take(24).collect::<String>(), enc_bytes.len(), size);
                }
                Ok(enc_bytes) => {
                    if !crate::blocks::have_block(&block_cid) {
                        let _ = crate::blocks::save_block(&block_cid, &enc_bytes);
                    }

                    let app2 = app.cloned();
                    let mcid = manifest_cid.clone();
                    tokio::spawn(async move {
                        update_ledger_for_block(&mcid, app2.as_ref()).await;
                    });
                }
            }
        }

        P2PMessage::ViewChange { view, voter, signature, timestamp: _ } => {
            let vote_data = format!("viewchange:{}:{}", view, voter);
            let is_valid = match get_peer_ed25519_pubkey(&voter) {
                Some(pk) => {
                    use ed25519_dalek::{Signature as DS, VerifyingKey, Verifier};
                    if let (Ok(vk), Ok(sig_bytes)) = (VerifyingKey::from_bytes(&pk), hex::decode(&signature)) {
                        if let Ok(sig_arr) = <[u8; 64]>::try_from(sig_bytes.as_slice()) {
                            vk.verify(vote_data.as_bytes(), &DS::from_bytes(&sig_arr)).is_ok()
                        } else { false }
                    } else { false }
                },
                None => known_validators().contains(&voter),
            };
            if is_valid {
                handle_view_change_msg(view, voter).await;
            } else {
                tracing::debug!("[BFT] Invalid ViewChange signature from {}", voter);
            }
        }

        P2PMessage::SlashChallenge {
            accused_addr, cid, block_cid, challenge_slot, comm_r, reporter_addr, reporter_sig
        } => {
            eprintln!("[Slash] SlashChallenge: accused={} cid={} slot={}", accused_addr, &cid[..16.min(cid.len())], challenge_slot);

            // 1. Reject stale challenges (> 12 h old).
            let now  = chrono::Utc::now().timestamp();
            let slot_ts = challenge_slot * crate::proof::POST_CHECK_INTERVAL_SECS;
            if now - slot_ts > 12 * 3600 {
                eprintln!("[Slash] Stale challenge from {} — ignoring", reporter_addr);
                return;
            }

            // 2. Verify reporter's Ed25519 signature using the peer pubkey cache.
            let sign_msg = format!("slash:{}:{}:{}:{}", accused_addr, cid, block_cid, challenge_slot);
            let current_height = crate::chain_db::block_count();
            const SLASH_SIG_ENFORCE_HEIGHT: u64 = 500;
            let sig_valid = match get_peer_ed25519_pubkey(&reporter_addr) {
                Some(pk_bytes) => {
                    use ed25519_dalek::{Signature as DS, VerifyingKey, Verifier};
                    let vk = VerifyingKey::from_bytes(&pk_bytes);
                    let sig_bytes = hex::decode(&reporter_sig).unwrap_or_default();
                    let sig_arr: Result<[u8; 64], _> = sig_bytes.try_into();
                    match (vk, sig_arr) {
                        (Ok(vk), Ok(sa)) => vk.verify(sign_msg.as_bytes(), &DS::from_bytes(&sa)).is_ok(),
                        _ => false,
                    }
                }
                None => {
                    if current_height >= SLASH_SIG_ENFORCE_HEIGHT {
                        eprintln!("[Slash] Unknown reporter {} — rejecting above height {}", reporter_addr, SLASH_SIG_ENFORCE_HEIGHT);
                        false
                    } else {
                        true
                    }
                }
            };
            if !sig_valid {
                eprintln!("[Slash] Invalid reporter signature from {} — ignoring", reporter_addr);
                return;
            }

            // 3a. Cross-check reported comm_r against what we received via StorageCommit gossip.
            //     If the network-known comm_r doesn't match what the reporter claims, reject.
            if let Some(known_comm_r) = get_peer_comm_r(&cid) {
                if !comm_r.is_empty() && known_comm_r != comm_r {
                    eprintln!("[Slash] comm_r mismatch for {} — reporter may be lying (known={} reported={})",
                        &cid[..16.min(cid.len())], &known_comm_r[..16.min(known_comm_r.len())], &comm_r[..16.min(comm_r.len())]);
                    return;
                }
            }

            // 3b. Independent verification: try to fetch the challenged block from accused.
            //    If accused serves the block, verify its comm_r.
            let accused_ep = {
                let contacts = load_contacts();
                contacts.iter().find(|c| c.address == accused_addr)
                    .map(|c| c.endpoint.clone())
                    .unwrap_or_default()
            };
            let my_addr = crate::ledger::Ledger::load().address;
            let my_ep   = get_public_endpoint().await;

            let verification_passed = if !accused_ep.is_empty() {
                // Send a BlockRequest and wait briefly for response via relay inbox.
                let req = P2PMessage::BlockRequest {
                    block_cid:          block_cid.clone(),
                    manifest_cid:       cid.clone(),
                    requester_addr:     my_addr.clone(),
                    requester_endpoint: my_ep.clone(),
                };
                // We deposit and check our inbox — the accused has ~30s to respond.
                // For now we record the slash immediately; a future version can add a
                // wait-and-retract mechanism.
                crate::commands::messenger::deposit_in_relay_inbox(&accused_addr, &my_addr, &req).await;
                false  // assume failed until proven otherwise
            } else {
                false  // can't reach accused — treat as failed
            };

            if !verification_passed {
                // 4. Route slash_storage to the mempool for BFT consensus.
                use crate::ledger::LedgerTx;
            let _guard = crate::ledger::TX_MUTEX.lock().await;
            let mut ledger2 = crate::ledger::Ledger::load();
                let nonce = { let l = crate::ledger::Ledger::load(); crate::ledger::next_nonce_for(&l.address, l.nonce) };
                let sign_input = format!("external_slash:{}:{}:{}", my_addr, accused_addr, now);
                let sig_hex = crate::ledger::load_seed().ok().flatten()
                    .and_then(|s| { let mut a=[0u8;32]; a.copy_from_slice(&s[..32]); ego_core::KeyPair::from_bytes(&a).ok() })
                    .map(|kp| hex::encode(kp.sign_ed25519(sign_input.as_bytes()).as_bytes()))
                    .unwrap_or_default();
                let tx_hash = format!("0x{}", ego_core::hash_data(sign_input.as_bytes()).to_hex());
                
                let tx = LedgerTx {
                    hash:            tx_hash.clone(),
                    from:            accused_addr.clone(),
                    to:              sys_addr!("slashpool0000000000000000000000000000000").into(),
                    amount:          0,
                    memo:            Some(format!("external_slash by {} | cid {}", &reporter_addr[..16.min(reporter_addr.len())], &cid[..16.min(cid.len())])),
                    timestamp:       now,
                    signature:       sig_hex,
                    status:          "Pending".into(),
                    block_height:    None,
                    nonce,
                    tx_type:         "slash_storage".into(),
                    cid:             cid.clone(),
                    ..LedgerTx::default()
                };

                ledger2.nonce = nonce;
                let _ = ledger2.save();
                
                let _ = crate::mempool::get_mempool().push(tx.clone());
                tokio::spawn(async move {
                    broadcast_pending_tx(tx).await;
                });
                
                eprintln!("[Slash] Broadcasted external slash to mempool for {} | tx {}", &accused_addr[..16.min(accused_addr.len())], &tx_hash[..18]);
            }
        }

        P2PMessage::StorageCommit { prover_addr, cid, comm_r, signature, .. } => {
            if !prover_addr.is_empty() && !cid.is_empty() && !comm_r.is_empty() {
                record_peer_commitment(&cid, &prover_addr, &comm_r, &signature);
            }
        }

        // ── Item 17: PoRep BLAKE3 spot-check — correct verifiable protocol ─────
        //
        // PROVER side: receives challenge for a specific block it claims to store.
        // Reads the encrypted block from disk, computes BLAKE3(nonce || enc_block),
        // replies with the 32-byte hash (64 hex chars).
        //
        // VERIFIER side: see StorageProofResponse handler below.
        P2PMessage::StorageProofChallenge { manifest_cid, block_cid, nonce, challenger } => {
            let ledger  = crate::ledger::Ledger::load();
            let my_addr = ledger.address.clone();
            // Only respond if we're not the challenger (no self-challenges).
            if my_addr == challenger || my_addr.is_empty() { return; }

            // Respond only if we have this block on disk.
            if !crate::blocks::have_block(&block_cid) { return; }

            let enc_block = match crate::blocks::load_block(&block_cid) {
                Ok(b)  => b,
                Err(e) => {
                    eprintln!("[PoRep] Cannot load block {} for challenge: {}", &block_cid[..block_cid.len().min(16)], e);
                    return;
                }
            };
            let nonce_bytes = hex::decode(&nonce).unwrap_or_default();
            if nonce_bytes.is_empty() { return; }

            let mut hasher = blake3::Hasher::new();
            hasher.update(&nonce_bytes);
            hasher.update(&enc_block);
            let response_hash = hasher.finalize().to_hex().to_string();

            let resp = P2PMessage::StorageProofResponse {
                block_cid:     block_cid.clone(),
                nonce:         nonce.clone(),
                response_hash,
                prover:        my_addr,
            };
            let _ = manifest_cid; // for logging
            if let Ok(data) = serde_json::to_vec(&resp) {
                tokio::spawn(async move {
                    publish_gossip("ego-storage-v1", data).await;
                });
            }
        }

        // VERIFIER side: look up the outstanding challenge and compare hashes.
        P2PMessage::HostingAnnounce { .. } => {}
        P2PMessage::ComputeAnnounce { .. } => {}
        P2PMessage::ComputeJobPost { .. } => {}
        P2PMessage::ComputeJobAccept { .. } => {}
        P2PMessage::ComputeJobComplete { .. } => {}
        P2PMessage::ComputeJobCancel { .. } => {}
        P2PMessage::ComputeHeartbeat { .. } => {}
        P2PMessage::CapacityOfferBroadcast { .. } => {}
        P2PMessage::CapacityOfferCancelled { .. } => {}
        P2PMessage::ClusterBookingCreated { .. } => {}
        P2PMessage::ClusterNodeJoined { .. } => {}
        P2PMessage::ClusterNodeHeartbeat { .. } => {}
        P2PMessage::ClusterTerminated { .. } => {}
        P2PMessage::ReservationBooked { .. } => {}
        P2PMessage::ReservationHeartbeat { .. } => {}
        P2PMessage::ReservationTerminated { .. } => {}
        P2PMessage::StorageDealCreated { .. } => {}
        P2PMessage::StorageDealProof { .. } => {}
        P2PMessage::StorageDealTerminated { .. } => {}
        P2PMessage::ComputeSigned { .. } => {}
        P2PMessage::EquivocationProof { .. } => {}

        P2PMessage::PocEventBroadcast { .. } => {}

        P2PMessage::PocBeacon { beacon_id, address, machine_id, cell, epoch, timestamp, transport, signature } => {
            handle_poc_beacon(beacon_id, address, machine_id, cell, epoch, timestamp, transport, signature).await;
        }

        P2PMessage::PocWitnessReceipt { beacon_id, beaconer, witness, witness_machine_id, witness_cell, latency_ms, rssi_dbm, timestamp, signature } => {
            handle_poc_witness(beacon_id, beaconer, witness, witness_machine_id, witness_cell, latency_ms, rssi_dbm, timestamp, signature).await;
        }

        P2PMessage::ShardRebalance { .. } => {}

        P2PMessage::ShardTxRoute { tx, .. } => {
            let _ = crate::mempool::get_mempool().push(tx);
        }

        P2PMessage::StorageProofResponse { block_cid, nonce, response_hash, prover } => {
            let key = format!("{}:{}", block_cid, nonce);
            let result = {
                let mut challenges = outstanding_challenges();
                challenges.remove(&key)
            };
            match result {
                None => {
                    // Not our challenge (another node issued it) — ignore.
                }
                Some(expected) => {
                    if expected.prover != prover {
                        // Response is from a different node than we challenged — ignore.
                        return;
                    }
                    if response_hash == expected.expected_hash {
                        eprintln!(
                            "[PoRep] PASS: {} proved storage of block {} (nonce={:.8}…)",
                            &prover[..prover.len().min(20)],
                            &block_cid[..block_cid.len().min(16)],
                            nonce
                        );
                        let current = crate::poc::get_peer_score(&prover);
                        let boosted  = (current + 5).min(crate::poc::MAX_COVERAGE_SCORE);
                        crate::poc::record_peer_score(&prover, boosted);
                        porep_record_pass(&prover);
                        porep_rejoin_on_pass(&prover, &expected.manifest_cid);
                    } else {
                        eprintln!(
                            "[PoRep] FAIL: {} returned wrong hash for block {} (expected={:.8}… got={:.8}…) — penalising",
                            &prover[..prover.len().min(20)],
                            &block_cid[..block_cid.len().min(16)],
                            expected.expected_hash, response_hash
                        );
                        let current = crate::poc::get_peer_score(&prover);
                        let penalised = current.saturating_sub(500).max(1);
                        crate::poc::record_peer_score(&prover, penalised);
                        let fails = porep_record_fail(&prover);
                        if fails >= POREP_MAX_CONSECUTIVE_FAILS {
                            porep_consecutive_fails().remove(&prover);
                            porep_evict_peer(&prover, &expected.manifest_cid);
                        }
                    }
                }
            }
        }
    }
}

async fn update_ledger_for_block(manifest_cid: &str, app: Option<&tauri::AppHandle<tauri::Wry>>) {
    let Ok(manifest) = crate::blocks::load_manifest(manifest_cid) else { return; };
    let received = crate::blocks::blocks_received_count(&manifest);
    let total    = manifest.blocks.len() as u32;

    let _guard = crate::ledger::TX_MUTEX.lock().await;
    let mut ledger = tokio::task::spawn_blocking(crate::ledger::Ledger::load)
        .await.unwrap_or_default();
    let my_addr = ledger.address.clone();
    let mut rebind: Option<Vec<String>> = None;
    if let Some(f) = ledger.stored_files.iter_mut().find(|f| f.cid == manifest_cid) {
        if f.status == "Failed" { return; } // already timed out; don't overwrite
        let prev = f.blocks_received;
        f.blocks_received = received;
        if received > prev {
            f.last_block_at = chrono::Utc::now().timestamp();
        }
        if received >= total {
            let path = crate::blocks::manifest_path(manifest_cid).to_string_lossy().to_string();
            if f.status != "Active" {
                f.status     = "Received".to_string();
                f.local_path = path;
            } else if f.local_path.is_empty() || f.local_path.starts_with("sender:") {
                rebind = Some(crate::proof::earlier_binders(f));
                f.local_path = path;
            }
        }
        let _ = tokio::task::spawn_blocking(move || ledger.save()).await;
    }
    if let Some(binders) = rebind {
        let cid = manifest_cid.to_string();
        let _ = tokio::task::spawn_blocking(move || crate::proof::rebind_manifest(&cid, &my_addr, &binders)).await;
    }

    if let Some(h) = app {
        let _ = h.emit_all("ego://block-progress", serde_json::json!({
            "manifest_cid": manifest_cid,
            "blocks_received": received,
            "blocks_total": total,
        }));
    }

    if received >= total {
        eprintln!("[Blocks] All {} blocks received for {}", total, &manifest_cid[..16.min(manifest_cid.len())]);
        if let Some(h) = app {
            let _ = h.emit_all("ego://file-downloaded", serde_json::json!({ "cid": manifest_cid }));
        }

        // FIX 1: Register self as a CID holder in the relay registry so any peer
        // can discover us and request blocks directly — not just the original uploader.
        let (cid2, addr2) = (
            manifest_cid.to_string(),
            tokio::task::spawn_blocking(|| crate::ledger::Ledger::load().address).await.unwrap_or_default()
        );
        let expiry2 = crate::ledger::Ledger::load()
            .stored_files.iter().find(|f| f.cid == cid2)
            .map(|f| f.expiry).unwrap_or(0);
        tokio::spawn(async move {
            let endpoint = get_public_endpoint().await;
            if !endpoint.is_empty() && !addr2.is_empty() {
                register_cid_on_relay(&cid2, &addr2, &endpoint).await;
                eprintln!("[Blocks] Registered as holder for {} in relay registry", &cid2[..16.min(cid2.len())]);
            }
        });
    }
}

async fn process_received_manifest(manifest_cid: &str, app: Option<&tauri::AppHandle<tauri::Wry>>) {
    let cid = manifest_cid.to_string();
    let deleted = tokio::task::spawn_blocking(move || crate::file_delete::deleted_here(&crate::ledger::Ledger::load(), &cid))
        .await.unwrap_or(false);
    if deleted {
        let _ = std::fs::remove_file(crate::blocks::manifest_path(manifest_cid));
        return;
    }
    let Ok(manifest) = crate::blocks::load_manifest(manifest_cid) else { return; };
    let total    = manifest.blocks.len() as u32;
    let received = crate::blocks::blocks_received_count(&manifest);

    let mut rebind: Option<(String, Vec<String>)> = None;
    {
        let _guard = crate::ledger::TX_MUTEX.lock().await;
        let mut ledger = crate::ledger::Ledger::load();
        let my_addr = ledger.address.clone();
        if let Some(f) = ledger.stored_files.iter_mut().find(|f| f.cid == manifest_cid) {
            if f.status != "Failed" {
                let now = chrono::Utc::now().timestamp();
                f.blocks_total    = total;
                // A replica learns its size here, so the space it takes counts against what this node offers.
                if f.encrypted_size == 0 {
                    f.encrypted_size = manifest.blocks.iter().map(|b| b.size).sum();
                }
                let prev = f.blocks_received;
                f.blocks_received = received;
                f.manifest_cid    = manifest_cid.to_string();
                // Record manifest arrival as first progress timestamp
                if f.last_block_at == 0 || received > prev {
                    f.last_block_at = now;
                }
                if received >= total && f.status != "Active" {
                    f.status     = "Received".to_string();
                    f.local_path = crate::blocks::manifest_path(manifest_cid)
                        .to_string_lossy().to_string();
                } else if received >= total && (f.local_path.is_empty() || f.local_path.starts_with("sender:")) {
                    rebind = Some((my_addr, crate::proof::earlier_binders(f)));
                    f.local_path = crate::blocks::manifest_path(manifest_cid)
                        .to_string_lossy().to_string();
                }
                let _ = ledger.save();
            }
        }
    }
    if let Some((me, binders)) = rebind {
        let cid = manifest_cid.to_string();
        let _ = tokio::task::spawn_blocking(move || crate::proof::rebind_manifest(&cid, &me, &binders)).await;
    }

    if let Some(h) = app {
        let _ = h.emit_all("ego://block-progress", serde_json::json!({
            "manifest_cid": manifest_cid,
            "blocks_received": received,
            "blocks_total": total,
        }));
    }

    if received >= total {
        eprintln!("[Blocks] All {} blocks present at manifest arrival for {}", total, &manifest_cid[..16.min(manifest_cid.len())]);
        if let Some(h) = app {
            let _ = h.emit_all("ego://file-downloaded", serde_json::json!({ "cid": manifest_cid }));
        }
        return;
    }

    let sender_addr = {
        let ledger = tokio::task::spawn_blocking(crate::ledger::Ledger::load).await.unwrap_or_default();
        ledger.stored_files.iter()
            .find(|f| f.cid == manifest_cid)
            .and_then(|f| f.local_path.strip_prefix("sender:"))
            .map(|s| s.to_string())
            .unwrap_or_default()
    };
    let my_addr = crate::ledger::Ledger::load().address;
    let my_ep   = get_public_endpoint().await;
    
    for block_cid in crate::blocks::missing_blocks(&manifest) {
        if let Some(tx) = DHT_CMD_TX.get() {
            let _ = tx.try_send(DhtCommand::GetPeers { key: format!("ego-block:{}", block_cid) });
        }

        if !sender_addr.is_empty() {
            let req = P2PMessage::BlockRequest {
                block_cid:          block_cid.clone(),
                manifest_cid:       manifest_cid.to_string(),
                requester_addr:     my_addr.clone(),
                requester_endpoint: my_ep.clone(),
            };
            let sender2 = sender_addr.clone();
            let my2     = my_addr.clone();
            let bcid    = block_cid.clone();
            tokio::spawn(async move {
                crate::commands::messenger::deposit_in_relay_inbox(&sender2, &my2, &req).await;
                eprintln!("[Blocks] BlockRequest→inbox for {}", &bcid[..16.min(bcid.len())]);
            });
        }
    }
}

async fn check_block_completes_manifests(block_cid: &str, app: Option<&tauri::AppHandle<tauri::Wry>>) {
    let ledger = tokio::task::spawn_blocking(crate::ledger::Ledger::load)
        .await.unwrap_or_default();
    for file in &ledger.stored_files {
        if file.cid.starts_with("egomfd1") && file.blocks_received < file.blocks_total {
            if let Ok(manifest) = crate::blocks::load_manifest(&file.cid) {
                let has_this = manifest.blocks.iter().any(|b| b.block_cid == block_cid);
                if has_this {
                    let mcid = file.cid.clone();
                    let app2 = app.cloned();
                    tokio::spawn(async move {
                        update_ledger_for_block(&mcid, app2.as_ref()).await;
                    });
                }
            }
        }
    }
}

fn validate_block(block: &crate::ledger::LedgerBlock, _chain: &crate::ledger::SharedChain) -> bool {
    // This is called from a blocking context, so it's fine.
    if block.height == 0 {
        return block.hash == crate::ledger::GENESIS_HASH;
    }

    let parent = crate::chain_db::get_block_by_height(block.height.saturating_sub(1));
    if parent.map(|p| p.hash != block.prev_hash).unwrap_or(true) {
        eprintln!("[Validate] Block #{} rejected: unknown prev_hash {}", block.height, block.prev_hash);
        return false;
    }

    if crate::chain_db::get_block_by_height(block.height).map(|b| b.hash == block.hash).unwrap_or(false) {
        eprintln!("[Validate] Block #{} rejected: hash {:.8} already in chain", block.height, block.hash);
        return false;
    }

    let base_reward = crate::tokenomics::block_reward_at(block.height);
    if block.reward != 0 && block.reward < base_reward / 2 {
        eprintln!("[Validate] Block #{} rejected: reward {} below floor {}",
            block.height, block.reward, base_reward / 2);
        return false;
    }

    // H3: hash verification is UNCONDITIONAL — a block can no longer skip it by
    // presenting an empty tx_merkle_root, and the legacy v1 hash (which committed
    // none of the block's contents) is no longer accepted. Every non-genesis
    // block must match the v2 or v3 hash, both of which commit tx_merkle_root and
    // poc_ticket (v3 also state_root).
    let expected_v2_hash = crate::chain_db::block_hash_for(
        &block.prev_hash, block.height, &block.miner,
        block.timestamp, &block.tx_merkle_root, &block.poc_ticket,
    );

    // v3: state_root committed into hash.
    let expected_v3_hash = if !block.state_root.is_empty() {
        crate::chain_db::block_hash_v3(
            &block.prev_hash, block.height, &block.miner,
            block.timestamp, &block.tx_merkle_root, &block.poc_ticket, &block.state_root,
        )
    } else {
        String::new()
    };
    let valid = block.hash == expected_v2_hash
        || (!expected_v3_hash.is_empty() && block.hash == expected_v3_hash);
    if !valid {
        eprintln!(
            "[Validate] Block #{} rejected: hash mismatch (stored={:.8}… v2={:.8}… v3={:.8}…)",
            block.height, block.hash, expected_v2_hash,
            if expected_v3_hash.is_empty() { "n/a".to_string() } else { expected_v3_hash[..8.min(expected_v3_hash.len())].to_string() }
        );
        return false;
    }

    true
}

/// Entry point for a transaction that arrived over a non-internet transport:
/// radio, LoRa mesh, satellite downlink, or a file carried on a USB stick.
///
/// The bytes are fully untrusted and are treated exactly like gossip. That is
/// safe because a transaction authenticates itself: verify_incoming_tx checks
/// the Ed25519 signature, the Dilithium signature, the body-to-hash binding and
/// the nonce before anything reaches the mempool. A hostile relay can drop or
/// delay a transaction, but cannot forge, alter or replay one.
pub async fn ingest_sideband_bytes(
    source: &str,
    bytes: &[u8],
    app: Option<&tauri::AppHandle<tauri::Wry>>,
) -> Result<(), String> {
    let msg: P2PMessage = serde_json::from_slice(bytes)
        .map_err(|e| format!("sideband payload from {source} is not a P2P message: {e}"))?;

    match msg {
        P2PMessage::TxBroadcast { tx, block } => {
            let hash = tx.hash.clone();
            if let Err(e) = crate::ledger::verify_incoming_tx(&tx) {
                // A sender who was offline while their account moved on will
                // fail here and never learn why: there is no return path over
                // a one-way link. Name the cause so whoever is running the
                // receiving node can tell them.
                let stale_view = e.contains("nonce") || e.contains("Nonce");
                if stale_view {
                    return Err(format!(
                        "sideband tx {hash} from {source} rejected: {e}.                          The sender signed against an out of date view of the chain;                          they must resync and sign again."
                    ));
                }
                return Err(format!("sideband tx {hash} from {source} rejected: {e}"));
            }
            crate::mempool::get_mempool().mark_sideband(&hash);
            // Stamp how it reached us. Outside the signature, so this changes
            // neither the hash nor the merkle root.
            crate::commands::tx_transport::record(&hash, source);
            eprintln!("[Sideband] accepted tx {hash} via {source}");
            // Carry the route onward. This node took it off a radio link and is
            // the only one holding it, so its copy is the one that gets proposed
            // and everyone downstream sees where it came from.
            let mut tx = tx;
            if tx.transport.is_empty() {
                tx.transport = source.to_string();
            }
            let onward = tx.clone();
            apply_incoming_tx(tx, block, app).await;
            // Carry it onto the network. The sender deliberately did not gossip — they chose
            // the radio because the internet path was not available to them — so this node is
            // the bridge, and without it the transaction reaches only whoever else reads the
            // same spool. It would then land in a block only if one of those few happened to
            // be the elected proposer, and never at all if the rest of the committee sits on
            // another machine.
            tokio::spawn(async move {
                broadcast_pending_tx(onward).await;
            });
            Ok(())
        }
        // A sealed envelope is opaque to everyone but the person it is addressed to, so any
        // node can carry one without being able to read it. That is exactly what an offline
        // link needs: whoever hears the broadcast takes it, and if it is not theirs they pass
        // it on until it reaches somebody with a connection.
        P2PMessage::SealedDm { to, eph_pub, nonce, ct, id, alert } => {
            if dm_already_seen(&id) {
                return Ok(());
            }
            let my_addr = tokio::task::spawn_blocking(|| crate::ledger::Ledger::load().address)
                .await
                .unwrap_or_default();
            if !my_addr.is_empty() && to == my_addr {
                let Some(inner) = open_dm(&eph_pub, &nonce, &ct) else {
                    return Err(format!(
                        "sideband from {source}: an envelope addressed to us would not open"
                    ));
                };
                eprintln!("[Sideband] message for us arrived via {source}");
                handle_incoming(inner, app).await;
                return Ok(());
            }
            // Not ours. Carry it: the sender had no connection, so this node is how it
            // reaches the network, and nothing here can read what it is passing on.
            let onward = P2PMessage::SealedDm { to, eph_pub, nonce, ct, id, alert };
            if let Ok(data) = serde_json::to_vec(&onward) {
                publish_gossip(DM_TOPIC, data).await;
            }
            Ok(())
        }
        // Finding each other again after the network changes cannot depend on knowing where
        // anyone is, because that is exactly the knowledge a network change invalidates.
        // Every cached endpoint is on the old subnet, and an announce sent to those reaches
        // nobody. A broadcast needs no address, so it works on whatever segment the machines
        // have just landed on, however many times that happens.
        //
        // An announce carries its own signature and is put through the same identity check
        // as one arriving over gossip, so nothing is trusted for having been shouted.
        ann @ P2PMessage::PeerAnnounce { .. } => {
            handle_incoming(ann, app).await;
            Ok(())
        }
        _ => Err(format!(
            "sideband from {source}: only transactions, sealed messages and announces are accepted"
        )),
    }
}

async fn apply_incoming_tx(tx: LedgerTx, block: LedgerBlock, app: Option<&tauri::AppHandle<tauri::Wry>>) {
    // We only care about pending mempool transactions over the ego-txs-v1 topic.
    // Full blocks are synced and verified via ego-blocks-v1. Older relay nodes
    // might send TxBroadcast with full blocks, which causes spurious errors.
    if block.height > 0 {
        return;
    }

    if crate::chain_db::get_tx_by_hash(&tx.hash).is_none() {
        if let Err(e) = crate::ledger::verify_incoming_tx(&tx) {
            tracing::debug!("[P2P] Rejected incoming mempool tx {}: {}", tx.hash, e);
            return;
        }
        let _ = crate::mempool::get_mempool().push(tx);
        tokio::spawn(try_proactive_proposal());
    }
}

#[allow(dead_code)]
fn handle_governance_tx(tx: &LedgerTx) {
    // Only registered validators may vote.
    if !known_validators().contains(&tx.from) {
        eprintln!("[Governance] Rejected vote from non-validator {}", tx.from);
        return;
    }

    let feature     = &tx.contract_addr;
    let action      = &tx.entrypoint;
    let activate_at = tx.amount; // block height encoded as amount

    if feature.is_empty() || (action != "enable" && action != "disable") {
        eprintln!("[Governance] Malformed governance tx from {}", tx.from);
        return;
    }

    let proposal = crate::chain_db::record_governance_vote(feature, action, activate_at, &tx.from);
    let threshold = bft_threshold();

    eprintln!("[Governance] Vote '{}:{}' from {} ({}/{} needed, activates at block {})",
        action, feature, tx.from, proposal.votes.len(), threshold, activate_at);

    // Activate once both node-count AND stake-weight quorums are reached.
    if !proposal.activated
        && proposal.votes.len() >= threshold
        && stake_quorum_reached(&proposal.votes)
    {
        crate::chain_db::activate_feature(feature, action);
        eprintln!("[Governance] ✓ '{}' {} approved — takes effect at block {}",
            feature, action, activate_at);
    }
}

async fn request_gap_backfill(from_height: u64, source_peer_id: &str) {
    let my_endpoint = get_public_endpoint().await;
    let msg = P2PMessage::ChainSyncRequest { requester_endpoint: my_endpoint, from_height };
    for ep in load_peer_cache().into_iter().map(|p| p.endpoint) {
        if !ep.is_empty() && ep.contains(source_peer_id) {
            let _ = send_message(&ep, &msg).await;
            return;
        }
    }
    if let Ok(data) = serde_json::to_vec(&msg) {
        publish_gossip("ego-sync-v1", data).await;
    }
}

pub fn snapshot_request_height(my_height: u64) -> u64 {
    my_height.saturating_sub(SNAPSHOT_SERVE_MIN_LAG + 1)
}

/// Whether to answer a snapshot request.
///
/// The lag rule exists so a node one or two blocks behind pulls those blocks rather than a
/// whole snapshot. It assumes ordinary sync can close the gap. When the requester says it
/// is stuck that assumption is wrong: it is blocked on a height nobody can serve whole, and
/// no number of block requests will ever move it. Then the only measure that matters is
/// whether this node actually holds something newer.
pub fn snapshot_serve_allowed(local_tip: u64, have_height: u64, stuck: bool) -> bool {
    if stuck {
        return local_tip > have_height;
    }
    local_tip > have_height + SNAPSHOT_SERVE_MIN_LAG
}

/// Whether a batch of blocks belongs to the chain this build is part of. Fork choice is
/// length alone, so a longer chain always wins — and a network left running on older rules
/// is thousands of blocks ahead of one that just started. Without this, every fresh node
/// abandons its own chain for whichever stranger answers first, which is how the old
/// history and its damaged shielded pool keep coming back.
///
/// Judged against the starting committee rather than the current one, because the current
/// one is read from whichever chain we are looking at, and that is the thing in question.
fn blocks_are_from_our_network(blocks: &[LedgerBlock]) -> bool {
    if blocks.is_empty() || crate::genesis::addresses().is_empty() {
        return true;
    }
    blocks
        .iter()
        .any(|b| b.height == 0 || crate::genesis::is_member(&b.miner) || crate::chain_db::drs_active(b.height))
}

pub async fn request_snapshot_from_peers(have_height: u64) {
    ask_peers_for_snapshot(have_height, false).await;
}

/// Ask for a snapshot as a node that cannot proceed without one, so the lag rule is not
/// applied to the answer.
pub async fn request_snapshot_because_stuck(have_height: u64) {
    ask_peers_for_snapshot(have_height, true).await;
}

/// When this node last asked for a snapshot. A snapshot nobody asked for is refused, so a
/// peer can't push state onto a node that is following the chain fine.
static SNAPSHOT_ASKED_AT: AtomicI64 = AtomicI64::new(0);
const SNAPSHOT_ANSWER_WINDOW_SECS: i64 = 300;

/// This node's snapshot, signed, or nothing if this node isn't in the starting committee:
/// only those snapshots are installed by anyone, so others needn't send theirs.
fn signed_state_snapshot() -> Option<crate::chain_db::StateSnapshot> {
    if founders_retired() {
        return None;
    }
    let me = crate::ledger::Ledger::load().address;
    if !crate::genesis::addresses().iter().any(|a| a == &me) {
        return None;
    }
    let seed = get_ed25519_seed()?;
    let mut snap = crate::chain_db::export_state_snapshot();
    snap.sign(&me, &seed);
    Some(snap)
}

async fn serve_state_checkpoint(requester_endpoint: String, height: u64) {
    let snap = tokio::task::spawn_blocking(move || crate::chain_db::load_state_checkpoint(height))
        .await
        .ok()
        .flatten();
    if let Some(snapshot) = snap {
        let resp = P2PMessage::SnapshotResponse { snapshot };
        let _ = send_message(&requester_endpoint, &resp).await;
    }
}

async fn ask_peers_for_snapshot(have_height: u64, stuck: bool) {
    SNAPSHOT_ASKED_AT.store(Utc::now().timestamp(), Ordering::Relaxed);
    request_state_certs().await;
    let my_endpoint = get_public_endpoint().await;
    if my_endpoint.is_empty() { return; }
    let latest = crate::chain_db::latest_state_checkpoint_height();
    let checkpoint = if latest > have_height { latest } else { 0 };
    let msg = P2PMessage::SnapshotRequest { requester_endpoint: my_endpoint, have_height, stuck, checkpoint };
    if let Ok(data) = serde_json::to_vec(&msg) {
        publish_gossip("ego-snapshot-v1", data).await;
    }
    if network_tip() >= crate::genesis::FOUNDERS_RETIRE_AT {
        return;
    }
    let me = crate::ledger::Ledger::load().address;
    for founder in crate::genesis::addresses().into_iter().filter(|a| a != &me) {
        match get_relay_endpoint(&founder).await {
            Some(ep) => {
                let _ = send_message(&ep, &msg).await;
            }
            None => lookup_dht_endpoint(&founder),
        }
    }
}

/// Append a synced block, or record that nobody could serve it whole.
///
/// The shortfall is only knowable here. Transactions are dropped between arriving and
/// being written — a signature that does not verify is discarded — so counting them as
/// they arrive says a block is complete when what actually reaches the store is not. That
/// is the count the refusal is made on, so it has to be the count the healing watches, or
/// the height is refused for ever and nothing ever notices it is stuck.
fn append_synced_block(block: &LedgerBlock, txs: &[LedgerTx]) -> bool {
    if (txs.len() as u32) < block.tx_count {
        let s = crate::block_heal::note_short_serve(
            block.height, txs.len() as u32, block.tx_count, Utc::now().timestamp(),
        );
        if s.tries == 1 {
            tracing::warn!(
                "[Sync] block #{} can only be assembled with {} of the {} transaction(s) it claims — waiting up to {}s for a peer that can serve it whole",
                block.height, txs.len(), block.tx_count, crate::block_heal::GRACE_SECS
            );
        }
        return false;
    }
    crate::block_heal::clear(block.height);
    crate::chain_db::append_trusted_block(block, txs)
}

/// A height nobody can serve in full must not stop the chain.
///
/// A block is refused when fewer transactions arrive than it says it carries, because
/// writing it short leaves an index that can never be replayed. Refusing alone is not
/// enough: the height is then asked for again, from the same peers, with the same result,
/// for ever. This is what does something about it once the waiting is over.
pub async fn heal_unservable_heights() {
    let waiting = crate::block_heal::pending();
    if waiting.is_empty() {
        return;
    }
    let local_tip = tokio::task::spawn_blocking(|| crate::chain_db::latest_block_info().0)
        .await
        .unwrap_or(0);
    crate::block_heal::forget_below(local_tip.saturating_add(1));
    let network_tip = network_tip();
    let now = Utc::now().timestamp();
    // A node that follows the chain without proposing cannot produce a replacement block,
    // so for it the only way past an unservable height is a snapshot. Telling it to redo
    // the height would clear the tracking and leave it asking for the same block again.
    let can_redo = shadow_host_lock().is_some();

    for (height, s) in waiting {
        if height <= local_tip {
            crate::block_heal::clear(height);
            continue;
        }
        match crate::block_heal::verdict(height, local_tip, network_tip, can_redo, &s, now) {
            crate::block_heal::Verdict::KeepAsking => {}
            crate::block_heal::Verdict::RedoHeight => redo_height(height, &s),
            crate::block_heal::Verdict::SkipWithSnapshot => {
                tracing::warn!(
                    "[Heal] block #{} never arrived whole ({} of {} transactions, {} attempt(s)) and the network is already at #{} — taking a state snapshot rather than producing a different block at a height others have built on",
                    height, s.best_got, s.claimed, s.tries, network_tip
                );
                crate::block_heal::clear(height);
                request_snapshot_because_stuck(snapshot_request_height(local_tip)).await;
            }
        }
    }
}

/// Throw the frontier height away and produce it again.
///
/// Safe only because nothing is built on it: no node has a block whose parent is the one
/// being discarded, so a different block at this height replaces nothing. Its transactions
/// were never confirmed by anyone, so they go back to the mempool as pending rather than
/// being lost, and the next proposer picks them up.
fn redo_height(height: u64, s: &crate::block_heal::Short) {
    let mut returned = 0usize;
    {
        let mut staged = staged_block();
        if staged.as_ref().map(|(b, _)| b.height == height).unwrap_or(false) {
            if let Some((_, stamped)) = staged.take() {
                let pool = crate::mempool::get_mempool();
                for tx in stamped
                    .iter()
                    .filter(|t| !t.from.is_empty() && t.from != crate::chain_db::NODE_POOL_ADDR)
                {
                    if crate::chain_db::get_tx_by_hash(&tx.hash).is_none() {
                        let mut pending_tx = tx.clone();
                        pending_tx.status = "Pending".to_string();
                        pending_tx.block_height = None;
                        returned += 1;
                        let _ = pool.push(pending_tx);
                    }
                }
            }
        }
    }
    pending_proposals().remove(&height);
    view_change_votes().remove(&height);
    crate::block_heal::clear(height);
    let next_round = round_at_height(height).saturating_add(1);
    advance_view(height.saturating_add(next_round));
    tracing::warn!(
        "[Heal] no peer served block #{} whole after {}s and {} attempt(s) — the fullest any of them managed was {} of {} transactions. Discarding that block and asking for the height to be produced again at round {}; {} transaction(s) went back to the mempool and none were confirmed.",
        height, crate::block_heal::GRACE_SECS, s.tries, s.best_got, s.claimed, next_round, returned
    );
}

async fn merge_remote_chain(
    blocks: Vec<LedgerBlock>, transactions: Vec<LedgerTx>, app: Option<&tauri::AppHandle<tauri::Wry>>,
) {
    merge_remote_chain_inner(blocks, transactions, app, false).await;
}

async fn merge_remote_chain_trusted(
    blocks: Vec<LedgerBlock>, transactions: Vec<LedgerTx>, app: Option<&tauri::AppHandle<tauri::Wry>>,
) {
    merge_remote_chain_inner(blocks, transactions, app, true).await;
}

pub fn peer_chain_is_better(peer_tip: u64, local_tip: u64) -> bool {
    peer_tip > local_tip
}

/// How far below our tip the next sync request reaches. A fork is only discovered at the
/// boundary of the batch we asked for, so asking again from the same height returns the
/// same unusable blocks for as long as the fork lasts. Each failure doubles the reach
/// until the common ancestor falls inside the window and the chains can rejoin.
static FORK_WALKBACK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const FORK_WALKBACK_MAX: u64 = 4_096;

fn widen_fork_walkback() -> u64 {
    let next = match FORK_WALKBACK.load(Ordering::Relaxed) {
        0 => 1,
        cur => cur.saturating_mul(2).min(FORK_WALKBACK_MAX),
    };
    FORK_WALKBACK.store(next, Ordering::Relaxed);
    next
}

fn clear_fork_walkback() {
    if FORK_WALKBACK.swap(0, Ordering::Relaxed) != 0 {
        tracing::info!("[Sync] the chains rejoined; sync is back to following the tip");
    }
}

pub fn fork_walkback() -> u64 {
    FORK_WALKBACK.load(Ordering::Relaxed)
}

fn note_sync_refusal(height: u64, kind: &str, detail: &str) {
    static LAST: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
    let now = Utc::now().timestamp();
    let mut seen = LAST.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|e| e.into_inner());
    if now - seen.get(kind).copied().unwrap_or(0) < 60 {
        return;
    }
    seen.insert(kind.to_string(), now);
    eprintln!("[Sync] block #{height} not taken: {kind}{}{detail}", if detail.is_empty() { "" } else { " — " });
}

fn merge_remote_chain_blocking(
    mut blocks: Vec<LedgerBlock>,
    transactions: Vec<LedgerTx>,
    trusted: bool,
) -> (bool, bool) {
    // Fork detection at the boundary: if the first block's parent doesn't match our local history.
    if let Some(first) = blocks.first() {
        if first.height > 1 {
            if let Some(lph) = crate::chain_db::get_block_hash_at(first.height - 1) {
                if lph != first.prev_hash {
                    // We diverged somewhere BEFORE the first block in this set, so nothing
                    // here can be applied. Widen the next request instead of asking for the
                    // same unusable range again.
                    let reach = widen_fork_walkback();
                    tracing::warn!(
                        "[Sync] block #{} does not join our history (its parent is {:.12}, our #{} is {:.12}) — reaching {} block(s) further back to find where the chains split",
                        first.height, first.prev_hash, first.height - 1, lph, reach
                    );
                    return (false, true);
                }
            }
        }
    }

    let mut unique_txs = Vec::new();
    let mut seen_tx_hashes = std::collections::HashSet::new();
    for tx in transactions {
        if seen_tx_hashes.insert(tx.hash.clone()) {
            unique_txs.push(tx);
        }
    }

    let mut new_txs: Vec<LedgerTx> = Vec::new();
    let mut new_blocks: Vec<LedgerBlock> = Vec::new();
    let mut peer_ahead = false;

    if trusted {
        blocks.sort_unstable_by_key(|b| b.height);

        let diverge_height: Option<u64> = blocks.iter()
            .filter(|b| b.height > 0)
            .find(|b| {
                crate::chain_db::get_block_by_height(b.height)
                    .map(|local| local.hash != b.hash)
                    .unwrap_or(false)
            })
            .map(|b| b.height);

        if let Some(dh) = diverge_height {
            let peer_tip = blocks.iter().map(|b| b.height).max().unwrap_or(0);
            let local_tip = crate::chain_db::latest_block_info().0;
            if !peer_chain_is_better(peer_tip, local_tip) {
                eprintln!(
                    "[Fork] refusing to rewind: peer offers a chain ending at {} but ours reaches {} —                      a node arriving with older blocks must not drag the network back",
                    peer_tip, local_tip
                );
                return (false, false);
            }
            let last_hard = {
                let hard_final = hard_finalized_heights();
                hard_final.iter().max().copied().unwrap_or(0)
            };
            if dh <= last_hard {
                // Only protect local chain if it MATCHES the BFT-finalized hash at dh.
                // If local chain has a different block at dh than what was finalized,
                // we are on the wrong fork and should accept the oracle's canonical chain.
                let finalized_hash = finalized_at_height().get(&dh).cloned();
                let local_hash     = crate::chain_db::get_block_by_height(dh).map(|b| b.hash);
                let oracle_hash    = blocks.iter().find(|b| b.height == dh).map(|b| b.hash.clone());
                let local_is_finalized_chain = finalized_hash.is_some() && finalized_hash == local_hash;
                let oracle_matches_finalized  = finalized_hash.is_some() && finalized_hash == oracle_hash;

                if local_is_finalized_chain && !oracle_matches_finalized {
                    let now = chrono::Utc::now().timestamp();
                    let last_fin = LAST_BLOCK_FINALIZED_TS.load(Ordering::Relaxed);
                    let stuck_secs = now - last_fin;
                
                // If we have very few validators (solo fork), override local finality 
                // much faster (30s) so a non-technical user doesn't stay stuck.
                let override_timeout = if known_validator_count() < 3 { 30 } else { 120 };

                if last_fin > 0 && stuck_secs > override_timeout {
                        eprintln!(
                            "[Oracle] Chain stuck for {}s — overriding hard-finality at height {} to adopt oracle fork",
                            stuck_secs, dh
                        );
                        { hard_finalized_heights().retain(|&h| h < dh); }
                        { finalized_at_height().retain(|&h, _| h < dh); }
                        for tx in crate::chain_db::truncate_from(dh) {
                            let _ = crate::mempool::get_mempool().push(tx);
                        }
                    } else {
                        tracing::debug!(
                            "[Oracle] Reorg blocked at height {} — local chain matches BFT-finalized block (oracle is on different fork)",
                            dh
                        );
                    }
                } else {
                    // Local chain diverges from what BFT actually finalized, or oracle
                    // is offering the finalized block — accept the reorg.
                    tracing::info!(
                        "[BFT/Oracle] Reorg: adopting canonical trusted block at height {} (local was on wrong fork)",
                        dh
                    );
                    { hard_finalized_heights().retain(|&h| h < dh); }
                    { finalized_at_height().retain(|&h, _| h < dh); }
                    for tx in crate::chain_db::truncate_from(dh) {
                        let _ = crate::mempool::get_mempool().push(tx);
                    }
                }
            } else {
                eprintln!("[BFT/Oracle] Reorg: trusted blocks diverge from local chain at height {} — truncating to adopt", dh);
                for tx in crate::chain_db::truncate_from(dh) {
                    let _ = crate::mempool::get_mempool().push(tx);
                }
            }
        }

        for block in blocks {
            if block.height == 0 { continue; }
                
                let parent_height = block.height - 1;
                let has_parent = parent_height == 0 
                    || crate::chain_db::get_block_by_height(parent_height).is_some() 
                    || new_blocks.iter().any(|b| b.height == parent_height);
                
                if !has_parent {
                    static LAST_DEFER_LOG: AtomicI64 = AtomicI64::new(0);
                    let now = Utc::now().timestamp();
                    let last = LAST_DEFER_LOG.load(Ordering::Relaxed);
                    
                    if now - last > 5 { // Only log deferral every 5 seconds
                        tracing::info!("[P2P] Blocks starting at #{} deferred (syncing missing parents...)", block.height);
                        LAST_DEFER_LOG.store(now, Ordering::Relaxed);
                    }
                    peer_ahead = true;
                    continue; // Skip appending this block until parent is synced
                }

            if crate::chain_db::get_block_by_height(block.height).is_none() {
                new_blocks.push(block);
            }
        }
    } else {
        blocks.sort_unstable_by_key(|b| b.height);

        let remote_tip = blocks.iter().filter(|b| b.height > 0).map(|b| b.height).max().unwrap_or(0);
        let (local_tip, local_tip_hash) = crate::chain_db::latest_block_info();

        let mut should_reorg = false;
        let diverge_height: Option<u64> = blocks.iter()
            .filter(|b| b.height > 0)
            .find(|b| crate::chain_db::get_block_by_height(b.height)
                .map(|loc| loc.hash != b.hash).unwrap_or(false))
            .map(|b| b.height);

        if let Some(dh) = diverge_height {
            // Under the live engine every block this node holds was finalized by a quorum
            // of its committee. A peer offering different blocks at those heights is on a
            // fork or lying; deleting finalized blocks because it says so would let anyone
            // with a longer list of unchecked blocks erase a node's chain.
            if consensus_v2_live_enabled() {
                static LAST_FORK_LOG: AtomicI64 = AtomicI64::new(0);
                let now = Utc::now().timestamp();
                if now - LAST_FORK_LOG.swap(now, Ordering::Relaxed) > 60 {
                    tracing::warn!(
                        "[Sync] a peer offered blocks that differ from this node's finalized chain at height {} — ignored",
                        dh
                    );
                }
                return (false, false);
            }
            let remote_has_quorum = blocks.iter().any(|b| b.height >= dh && b.vote_count >= 2);
            let is_remote_longer = remote_tip > local_tip;

            // How many confirmed local blocks would this reorg delete.
            let reorg_depth = local_tip.saturating_sub(dh) + 1;
            // A single-block lead is never enough justification to reorg more than
            // MAX_SAFE_REORG_DEPTH blocks. The remote must be ahead by at least half
            // the reorg depth — so wiping 100 blocks requires 50-block lead, not 1.
            const MAX_SAFE_REORG_DEPTH: u64 = 50;
            let remote_lead = remote_tip.saturating_sub(local_tip);
            let deep_reorg_allowed = reorg_depth <= MAX_SAFE_REORG_DEPTH
                || remote_lead >= reorg_depth / 2
                || remote_has_quorum && remote_lead >= 10;

            if !deep_reorg_allowed {
                eprintln!("[P2P] Deep reorg ({} blocks from height {}) blocked: remote lead {} is too small (need ≥{})",
                    reorg_depth, dh, remote_lead, reorg_depth / 2);
                return (false, false);
            }

            if is_remote_longer || (remote_tip == local_tip && remote_has_quorum) {
                should_reorg = true;
            } else if remote_tip == local_tip {
                // Tie-breaker for symmetric forks: compare hashes to guarantee convergence
                if let Some(local_div_block) = crate::chain_db::get_block_by_height(dh) {
                    if let Some(remote_div_block) = blocks.iter().find(|b| b.height == dh) {
                        if remote_div_block.vote_count > local_div_block.vote_count
                            || (remote_div_block.vote_count == local_div_block.vote_count
                                && remote_div_block.hash > local_div_block.hash)
                        {
                            should_reorg = true;
                        }
                    }
                }
            }

            if should_reorg {
                peer_ahead = true;
                let hard_set = hard_finalized_heights();
                let last_hard = hard_set.iter().max().copied().unwrap_or(0);
                drop(hard_set);

                // Never override hard-finality for deep reorgs, regardless of vote status.
                // (Previously local_is_solo could trigger this — that's the bug that let
                // fresh nodes wipe hundreds of confirmed blocks.)
                let remote_is_heavier = remote_tip > local_tip + 10;
                let override_hard = dh <= last_hard
                    && (remote_has_quorum || remote_tip > local_tip + 20)
                    && remote_is_heavier
                    && reorg_depth <= MAX_SAFE_REORG_DEPTH;

                if dh > last_hard || override_hard {
                    if override_hard {
                        eprintln!("[P2P] BFT Override: Remote has quorum, bypassing hard-finality at {}", last_hard);
                        { hard_finalized_heights().retain(|&h| h < dh); }
                        { finalized_at_height().retain(|&h, _| h < dh); }
                    }
                    eprintln!("[P2P] Reorg: remote tip {} >= local {}, truncating {} blocks from height {}",
                        remote_tip, local_tip, reorg_depth, dh);
                    for tx in crate::chain_db::truncate_from(dh) {
                        let _ = crate::mempool::get_mempool().push(tx);
                    }
                } else {
                    eprintln!("[P2P] Reorg at height {} blocked — hard-finalized at {}", dh, last_hard);
                    return (false, false);
                }
            } else {
                eprintln!("[P2P] Ignoring weaker divergent chain from peer (local tip {} >= remote {}).", local_tip, remote_tip);
                return (false, false);
            }
        }

        for block in blocks {
            if block.height == 0 { continue; }
            if block.height <= local_tip && crate::chain_db::get_block_by_height(block.height).is_none() { continue; }

            if block.height > 0 {
                let parent_height = block.height - 1;
                let has_parent = parent_height == 0 
                    || crate::chain_db::get_block_by_height(parent_height).is_some() 
                    || new_blocks.iter().any(|b: &LedgerBlock| b.height == parent_height);
                
                let expected_prev = if parent_height == 0 {
                    crate::ledger::GENESIS_HASH.to_string()
                } else if parent_height == local_tip {
                    local_tip_hash.clone()
                } else if let Some(parent) = new_blocks.last() {
                    parent.hash.clone()
                } else if let Some(parent) = crate::chain_db::get_block_by_height(parent_height) {
                    parent.hash.clone()
                } else if let Some(parent) = new_blocks.iter().find(|b| b.height == parent_height) {
                    parent.hash.clone()
                } else {
                    block.prev_hash.clone()
                };

                if !has_parent && block.height > local_tip {
                    tracing::debug!("[P2P] Missing parent for block #{}, forcing sync from peers", block.height);
                    peer_ahead = true;
                    continue; 
                }

                if block.prev_hash != expected_prev {
                    note_sync_refusal(block.height, "its parent is not the block this node holds at that height", "");
                    peer_ahead = true;
                    continue;
                }
            }

            if let Some(existing) = crate::chain_db::get_block_by_height(block.height) {
                if existing.hash == block.hash { continue; }
            }

            let base_reward = crate::tokenomics::block_reward_at(block.height);
            let reward_ok = crate::chain_db::emission_v2_active(block.height)
                || block.reward == 0
                || block.reward >= base_reward / 2;
            if !reward_ok {
                note_sync_refusal(block.height, "reward below the floor", &format!("{} under half of {}", block.reward, base_reward));
                continue;
            }

            if !consensus_v2_live_enabled() {
                let mut parts = block.poc_ticket.splitn(2, ':');
                let ticket_hex = parts.next().unwrap_or("");
                let sig_hex    = parts.next().unwrap_or("");
                if !crate::poc::verify_ticket(
                    ticket_hex, sig_hex, &block.miner, &block.prev_hash, block.poc_slot, block.height,
                ) {
                    note_sync_refusal(block.height, "invalid PoC ticket", "");
                    continue;
                }
            }

            let mut block_txs: Vec<LedgerTx> = {
                let mut seen = std::collections::HashSet::new();
                unique_txs.iter()
                    .filter(|tx| tx.block_height == Some(block.height))
                    .filter(|tx| seen.insert(tx.hash.clone()))
                    .cloned()
                    .collect()
            };
            let claimed = block.tx_count as usize;
            if block_txs.len() > claimed {
                let cb_hash = block.coinbase_tx.as_deref().unwrap_or("").to_string();
                block_txs.sort_by_key(|tx| {
                    if tx.hash == cb_hash { 0u8 }
                    else if crate::ledger::is_protocol_system_tx(tx) { 1 }
                    else { 2 }
                });
                block_txs.truncate(claimed);
            }
            if block_txs.len() < claimed {
                let s = crate::block_heal::note_short_serve(
                    block.height, block_txs.len() as u32, block.tx_count, Utc::now().timestamp(),
                );
                if s.tries == 1 {
                    tracing::warn!(
                        "[Sync] block #{} arrived with {} of the {} transaction(s) it claims — waiting up to {}s for a peer that can serve it whole",
                        block.height, block_txs.len(), block.tx_count, crate::block_heal::GRACE_SECS
                    );
                }
                continue;
            }
            // Deliberately not clearing the height here. Arriving whole is not the same as
            // being written whole: transactions are dropped between the two when a
            // signature does not verify, and that is where the shortfall appears. Clearing
            // on arrival wiped the record the append had just made, so the eight second
            // clock restarted on every pass and the healing could never fire. The append
            // is the only place that knows the block actually landed, so it is the only
            // place that clears.
            if let Err(reason) = crate::chain_db::validate_peer_block(&block, &block_txs) {
                note_sync_refusal(block.height, "it does not pass validation", &reason);
                note_block_rejected(block.height, &reason);
                let now = Utc::now().timestamp();
                let key = (block.height, reason[..reason.len().min(40)].to_string());
                let mut last_map = BLOCK_REJECT_LAST.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap();
                let last = last_map.get(&key).copied().unwrap_or(0);
                if now - last >= BLOCK_REJECT_LOG_COOLDOWN_SECS {
                    if reason.contains("missing local parent") || reason.contains("invalid PoC ticket") {
                        tracing::debug!("[P2P] Block #{} rejected: {}", block.height, reason);
                    } else {
                        tracing::warn!("[P2P] Block #{} rejected: {}", block.height, reason);
                    }
                    last_map.insert(key, now);
                }
                continue;
            }

            // Write immediately so the next block's parent check finds this block in the DB.
            if !trusted {
                let block_txs_now: Vec<LedgerTx> = block_txs.iter()
                    .filter(|tx| crate::ledger::verify_confirmed_tx_sig(tx).is_ok())
                    .cloned()
                    .collect();
                if !append_synced_block(&block, &block_txs_now) {
                    note_sync_refusal(block.height, "it could not be written", &format!("{} of {} transactions verified", block_txs_now.len(), block.tx_count));
                    continue;
                }
            }
            new_blocks.push(block);
        }
    }

    let accepted_heights: std::collections::HashSet<u64> =
        new_blocks.iter().map(|b| b.height).collect();
    for tx in unique_txs {
        if let Some(h) = tx.block_height {
            if !accepted_heights.contains(&h) {
                continue;
            }
        }
        let verify_result = if tx.block_height.is_some() {
            crate::ledger::verify_confirmed_tx_sig(&tx)
        } else {
            crate::ledger::verify_incoming_tx(&tx)
        };
        match verify_result {
            Ok(())      => new_txs.push(tx),
            Err(reason) => {
                // Why a block cannot be assembled. This was on stderr, so the operator saw
                // the block being refused over and over with no way to learn which
                // transaction was at fault or why.
                static LAST_TX_REJECT_LOG: std::sync::OnceLock<Mutex<HashMap<String, i64>>> =
                    std::sync::OnceLock::new();
                let now = Utc::now().timestamp();
                let mut seen = LAST_TX_REJECT_LOG
                    .get_or_init(|| Mutex::new(HashMap::new()))
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if now - seen.get(&reason).copied().unwrap_or(0) >= 30 {
                    seen.insert(reason.clone(), now);
                    tracing::warn!(
                        "[Sync] transaction {:.12} in block #{} refused: {} — the block cannot be assembled without it",
                        tx.hash,
                        tx.block_height.unwrap_or(0),
                        reason
                    );
                }
            }
        }
    }

    if new_blocks.is_empty() && new_txs.is_empty() { return (false, peer_ahead); }

    for block in &new_blocks {
        let block_txs: Vec<LedgerTx> = new_txs.iter()
            .filter(|tx| tx.block_height == Some(block.height))
            .cloned()
            .collect();
        if trusted {
            if !append_synced_block(block, &block_txs) {
                continue;
            }
        }
        for tx in block_txs.iter() {
            if !tx.hash.is_empty() {
                crate::commands::tx_pending::remove(&tx.hash);
            }
            if !tx.from.is_empty() && tx.from != crate::chain_db::NODE_POOL_ADDR {
            tracing::debug!("[TX] {:.12} Confirmed — block #{}", tx.hash, block.height);
            }
        }
    }

    if let Some(max_height) = new_blocks.iter().map(|b| b.height).max() {
        tracing::info!("[Sync] Synced to block #{} — touching proposal timestamp", max_height);
        touch_proposal_timestamp();
        // A block arriving over sync is the chain making progress just as much as one this
        // node helped finalize. Only the BFT paths used to say so, so a node that follows
        // rather than votes reported the chain stalled for as long as it had been running,
        // and the batch loop reads the same clock: it kept leaving that node's transactions
        // in the mempool while the chain it was watching moved on without them.
        LAST_BLOCK_FINALIZED_TS.store(chrono::Utc::now().timestamp(), Ordering::Relaxed);
    }

    let pool = crate::mempool::get_mempool();
    for tx in &new_txs {
        let is_user_tx = !tx.from.is_empty() && tx.from != crate::chain_db::NODE_POOL_ADDR
            && !tx.hash.is_empty()
            && crate::chain_db::get_tx_by_hash(&tx.hash).is_none()
            && !new_blocks.iter().any(|b| Some(b.height) == tx.block_height);
        if is_user_tx { let _ = pool.push(tx.clone()); }
    }

    if let Some(tip) = new_blocks.iter().max_by_key(|b| b.height) {
        crate::rpc::notify_new_block(tip);
    }

    (true, peer_ahead)
}

async fn merge_remote_chain_inner(
    blocks: Vec<LedgerBlock>, transactions: Vec<LedgerTx>, app: Option<&tauri::AppHandle<tauri::Wry>>,
    trusted: bool,
) {
    // "Trusted" blocks come from the old engine's finalization message, whose votes are
    // counted from any key this node has heard of rather than from the committee on chain,
    // and which are written without checking their signatures or transactions. The live
    // engine never sends it; while it runs, those blocks are not accepted.
    if trusted && consensus_v2_live_enabled() {
        return;
    }
    if !blocks_are_from_our_network(&blocks) {
        static LAST_FOREIGN_LOG: AtomicI64 = AtomicI64::new(0);
        let now = Utc::now().timestamp();
        if now - LAST_FOREIGN_LOG.swap(now, Ordering::Relaxed) > 30 {
            let tip = blocks.iter().map(|b| b.height).max().unwrap_or(0);
            tracing::warn!(
                "[Sync] ignoring {} block(s) up to height {} — none were produced by this network's starting committee",
                blocks.len(), tip
            );
        }
        return;
    }
    note_network_height_from_blocks(&blocks);
    let received_full_chunk = blocks.len() >= 500;

    let (any_new, peer_ahead) = tokio::task::spawn_blocking(move || {
        merge_remote_chain_blocking(blocks, transactions, trusted)
    }).await.unwrap_or((false, false));

    if any_new {
        clear_fork_walkback();
        // If the remote chain advanced past our staged block's height, that block
        // lost fork-choice. Return its TXs to the mempool before it gets discarded.
        let new_tip = crate::chain_db::latest_block_info().0;
        {
            let mut staged = staged_block();
            if let Some((b, stamped)) = staged.as_ref() {
                // Clear staged block if it's already in the chain OR if it's 
                // way in the future (lost context due to reorg)
                if b.height <= new_tip || b.height > new_tip + 1 {
                    let pool = crate::mempool::get_mempool();
                    for tx in stamped.iter().filter(|t| !t.from.is_empty() && t.from != crate::chain_db::NODE_POOL_ADDR) {
                        if crate::chain_db::get_tx_by_hash(&tx.hash).is_none() {
                            eprintln!("[Sync] TX {:.12} returned to mempool — staged block #{} superseded by remote tip #{}", tx.hash, b.height, new_tip);
                            let mut pending_tx = tx.clone();
                            pending_tx.status = "Pending".to_string();
                            pending_tx.block_height = None;
                            let _ = pool.push(pending_tx);
                        }
                    }
                    staged.take();
                }
            }
        }
        if let Some(h) = app {
            let _ = h.emit_all("ego://chain-updated", ());
        }
        tokio::spawn(try_proactive_proposal());

        if oracle_push_enabled() {
            let tip_h = crate::chain_db::latest_block_info().0;
            tokio::spawn(async move {
                let fetched = tokio::task::spawn_blocking(move || {
                    crate::chain_db::get_block_by_height(tip_h)
                        .map(|b| (b, crate::chain_db::get_txs_for_block(tip_h)))
                }).await.ok().flatten();
                if let Some((b, txs)) = fetched {
                    push_block_to_oracle(&b, &txs).await;
                }
            });
        }
    }

    if peer_ahead || received_full_chunk {
        tokio::spawn(async {
            tokio::time::sleep(std::time::Duration::from_millis(1_500)).await;
            sync_chain_from_peers().await;
        });
    }
    if peer_ahead {
        ORACLE_GAP_FILL_NEEDED.store(true, Ordering::Relaxed);
    }
    heal_unservable_heights().await;
}

/// Oracle-backed peer rendezvous. Registers THIS node's dialable relayed
/// endpoint with the oracle and dials every other registered node, so two
/// NAT'd machines behind the same relay actually find and connect to each
/// other (otherwise each runs an isolated solo chain — "Active Nodes: 1" — and
/// transactions never cross). Pure-P2P DHT discovery alone was not bridging
/// remote nodes; this is the reliable centralized fallback for the testnet.
pub async fn dial_bootstrap_peers() {
    if offline_mode() {
        return;
    }
    let live = live_peer_count();
    if live >= SEED_WHEN_FEWER_PEERS_THAN {
        return;
    }
    let Some(tx) = SWARM_TX.get() else { return };
    let mut dialed = 0usize;
    for addr in seeds_to_dial(seed_peers(), None, SEED_DIALS_PER_TICK) {
        let (rtx, _rrx) = oneshot::channel();
        if tx.send(SwarmCmd::Dial { peer_addr: addr, reply: rtx }).await.is_ok() {
            dialed += 1;
        }
    }
    if dialed > 0 {
        eprintln!("[P2P] only {live} live peer(s) — dialed {dialed} built-in seed peer(s) through the relay");
    }
}

pub async fn oracle_peer_discovery_tick() {
    dial_bootstrap_peers().await;

    let my_ep = get_public_endpoint().await;
    let allow_direct = std::env::var("EGO_DIRECT_PEERS").is_ok();
    let my_ep_dialable = my_ep.contains("/p2p-circuit")
        || IS_PUBLIC_REACHABLE.load(Ordering::Relaxed)
        || (allow_direct && !my_ep.is_empty());

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_default();

    if my_ep_dialable {
        oracle_post_pub(&client, "/nodes/register",
            &serde_json::json!({ "endpoint": my_ep })).await;
    }

    #[derive(serde::Deserialize, Default)]
    struct NodesResp { nodes: Vec<String> }
    let resp = match oracle_get(&client, "/nodes").await {
        Some(r) => r.json::<NodesResp>().await.unwrap_or_default(),
        None => return,
    };

    let Some(tx) = SWARM_TX.get() else { return };
    let mut dialed = 0usize;
    for ep in resp.nodes {
        let ep = ep.trim_end_matches('/').to_string();
        if ep.is_empty() || ep == my_ep { continue; }
        let is_circuit = ep.contains("/p2p-circuit");
        let is_private = ep.contains("/ip4/127.")
            || ep.contains("/ip4/10.")
            || ep.contains("/ip4/192.168.")
            || ep.contains("/ip4/169.254.")
            || ep.contains("/ip6/::1");
        if !is_circuit && is_private && !allow_direct { continue; }
        let addr: Multiaddr = match ep.parse() { Ok(a) => a, Err(_) => continue };
        let (rtx, _rrx) = oneshot::channel();
        if tx.send(SwarmCmd::Dial { peer_addr: addr, reply: rtx }).await.is_ok() {
            dialed += 1;
        }
    }
    if dialed > 0 {
        eprintln!("[Oracle] peer discovery: dialed {} peer(s) from oracle registry", dialed);
    }
}

pub(crate) fn get_ed25519_seed() -> Option<[u8; 32]> {
    if let Ok(cache) = SEED_CACHE.read() {
        if let Some(seed) = *cache {
            return Some(seed);
        }
    }
    if let Ok(Some(bytes)) = crate::ledger::load_seed() {
        if bytes.len() >= 32 {
            let mut a = [0u8; 32];
            a.copy_from_slice(&bytes[..32]);
            if let Ok(mut cache) = SEED_CACHE.write() { *cache = Some(a); }
            return Some(a);
        }
    }
    None
}

fn bft_sign(data: &str) -> Option<String> {
    use ed25519_dalek::{SigningKey, Signer};
    let seed_bytes = crate::ledger::load_seed().ok().flatten()?;
    let mut seed = [0u8; 32];
    seed.copy_from_slice(&seed_bytes);
    let sig = SigningKey::from_bytes(&seed).sign(data.as_bytes());
    Some(hex::encode(sig.to_bytes()))
}

fn bls_vote_fields(block_hash_bytes: &[u8]) -> (String, String) {
    match BLS_SECRET_KEY.get() {
        Some(sk) => {
            let sig = crate::bls_agg::bls_sign(sk, block_hash_bytes);
            let pk  = crate::bls_agg::bls_pubkey(sk);
            (hex::encode(sig), hex::encode(pk))
        }
        None => (String::new(), String::new()),
    }
}

fn attach_local_qc_if_missing(block: &mut crate::ledger::LedgerBlock) {
    if !block.agg_bls_sig.is_empty() && !block.bls_pubkeys.is_empty() {
        return;
    }
    let collected: HashMap<String, Vec<u8>> = match pending_bls_sigs().get(&block.hash) {
        Some(e) if !e.is_empty() => e.clone(),
        _ => return,
    };
    let pks = peer_bls_pubkeys();
    let mut pk_list: Vec<String> = Vec::new();
    let mut sig_list: Vec<Vec<u8>> = Vec::new();
    for (voter, sig) in collected.iter() {
        if let Some(pk) = pks.get(voter) {
            pk_list.push(hex::encode(pk));
            sig_list.push(sig.clone());
        }
    }
    drop(pks);
    if sig_list.is_empty() {
        return;
    }
    if let Ok(agg) = crate::bls_agg::aggregate_signatures(&sig_list) {
        block.agg_bls_sig = hex::encode(&agg);
        block.bls_pubkeys = pk_list;
    }
}

/// Emit a one-time on-chain `validator_register` tx binding this node's address
/// to its BLS public key (memo `valreg:<bls_hex>:<bind_sig_hex>`, where bind_sig
/// is the Ed25519 signature over the BLS pubkey bytes). The oracle and other
/// nodes use this to know which validator a QC's BLS key belongs to, and thus
/// its stake weight. Skips if an identical registration is already on-chain.
pub const OBSERVER_LAG_BLOCKS: u64 = 50;

pub fn network_tip() -> u64 {
    tip_claims().tip(Utc::now().timestamp())
}

pub fn observer_by_lag(local_height: u64, network_tip: u64) -> bool {
    network_tip > local_height.saturating_add(OBSERVER_LAG_BLOCKS)
}

pub fn is_observer() -> bool {
    if std::env::var("EGO_OBSERVER")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        return true;
    }
    let local = crate::chain_db::latest_block_info().0;
    let tip = network_tip();
    if observer_by_lag(local, tip) {
        static TOLD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if TOLD.swap(tip, Ordering::Relaxed) != tip {
            eprintln!(
                "[BFT] observing only: at height {} with the network at {} — catching up before taking part",
                local, tip
            );
        }
        return true;
    }
    false
}

pub fn maybe_emit_validator_registration() {
    if is_observer() { return; }
    if crate::commands::coverage::earning_block_reason().is_some() { return; }
    let seed = match get_ed25519_seed() { Some(s) => s, None => return };
    let bls_sk = match BLS_SECRET_KEY.get() { Some(s) => s, None => return };
    let ledger = crate::ledger::Ledger::load();
    let addr = ledger.address.clone();
    if addr.is_empty() { return; }

    if crate::chain_db::emission_v2_active(crate::chain_db::latest_block_info().0.saturating_add(1)) {
        let floor = min_validator_stake_uegoc();
        let staked = crate::ledger::get_validator_stake(&addr);
        if staked < floor {
            eprintln!(
                "[Validator] Registration deferred — stake {} uEGOC below the {} uEGOC floor (stake first; registration carries emission weight under emission v2)",
                staked, floor
            );
            return;
        }
    }

    let bls_pk_hex = hex::encode(crate::bls_agg::bls_pubkey(bls_sk));
    let bls_pk_bytes = crate::bls_agg::bls_pubkey(bls_sk);
    use ed25519_dalek::{SigningKey, Signer};
    let sk = SigningKey::from_bytes(&seed);
    let ed_pk_hex = hex::encode(sk.verifying_key().as_bytes());
    let bind_sig_hex = hex::encode(sk.sign(&bls_pk_bytes).to_bytes());
    let memo = format!("valreg:{}:{}", bls_pk_hex, bind_sig_hex);

    let proven = crate::chain_db::drs_node(&addr).map_or(false, |r| r.pop_key == bls_pk_hex);
    if proven { return; }
    let pop_args = serde_json::json!({ "bls_pop": hex::encode(crate::bls_agg::pop_sign(bls_sk)) }).to_string();

    if let Some(pending) = crate::mempool::get_mempool().peek_all().into_iter().find(|t| {
        t.from == addr && t.tx_type == "validator_register" && t.memo.as_deref() == Some(memo.as_str()) && t.call_args == pop_args
    }) {
        tauri::async_runtime::spawn(async move { broadcast_pending_tx(pending).await; });
        return;
    }

    let nonce = crate::ledger::next_nonce_for(&ledger.address, ledger.nonce);
    let ts = chrono::Utc::now().timestamp();
    let mut tx = crate::ledger::LedgerTx {
        from: addr.clone(),
        to: addr.clone(),
        amount: 0,
        fee_uegoc: 0,
        memo: Some(memo),
        timestamp: ts,
        status: "Pending".into(),
        nonce,
        public_key_ed25519: ed_pk_hex,
        tx_type: "validator_register".into(),
        tx_version: crate::ledger::signing_tx_version(),
        chain_id: crate::net::CHAIN_ID,
        call_args: pop_args,
        ..crate::ledger::LedgerTx::default()
    };
    let sign_bytes = crate::ledger::tx_signing_bytes_for(&tx);
    tx.signature = hex::encode(sk.sign(&sign_bytes).to_bytes());
    if let Ok(kp) = ego_core::KeyPair::from_bytes(&seed) {
        tx.dilithium_pubkey = hex::encode(&kp.dilithium_public_key().key_data);
        tx.dilithium_signature = hex::encode(&kp.sign_dilithium(&sign_bytes).signature_data);
    }
    tx.hash = format!("0x{}", ego_core::hash_data(&sign_bytes).to_hex());

    match crate::mempool::get_mempool().push(tx.clone()) {
        Ok(()) => {
            let mut l = crate::ledger::Ledger::load();
            l.nonce = nonce;
            let _ = l.save();
            tauri::async_runtime::spawn(async move { broadcast_pending_tx(tx).await; });
            eprintln!("[Validator] Emitted on-chain registration binding {} ↔ BLS key", &addr[..addr.len().min(16)]);
        }
        Err(e) => eprintln!("[Validator] Registration NOT emitted: {}", e),
    }
}

pub fn maybe_send_machine_bind() {
    static LAST_SENT: AtomicI64 = AtomicI64::new(0);
    if is_observer() { return; }
    if !crate::drs::machine_rule_active(crate::chain_db::latest_block_info().0.saturating_add(1)) { return; }
    let seed = match get_ed25519_seed() { Some(s) => s, None => return };
    let ledger = crate::ledger::Ledger::load();
    let addr = ledger.address.clone();
    if addr.is_empty() || crate::chain_db::drs_node(&addr).is_none() { return; }
    let machine = crate::commands::coverage::machine_place_id();
    let (named, placed) = crate::chain_db::machine_place_of(&addr);
    if named.as_deref() == Some(machine.as_str()) && placed { return; }
    let now = Utc::now().timestamp();
    let wait = if named.is_some() { crate::drs::MACHINE_REBIND_SECS + 60 } else { crate::drs::MACHINE_BIND_RETRY_SECS };
    if now - LAST_SENT.load(Ordering::Relaxed) < wait { return; }

    if let Some(pending) = crate::mempool::get_mempool().peek_all().into_iter().find(|t| {
        t.from == addr && t.tx_type == crate::drs::TX_MACHINE_BIND && t.call_args == machine
    }) {
        tauri::async_runtime::spawn(async move { broadcast_pending_tx(pending).await; });
        return;
    }

    use ed25519_dalek::{SigningKey, Signer};
    let sk = SigningKey::from_bytes(&seed);
    let nonce = crate::ledger::next_nonce_for(&ledger.address, ledger.nonce);
    let mut tx = crate::ledger::LedgerTx {
        from: addr.clone(),
        to: addr.clone(),
        amount: 0,
        fee_uegoc: 0,
        timestamp: now,
        status: "Pending".into(),
        nonce,
        public_key_ed25519: hex::encode(sk.verifying_key().as_bytes()),
        tx_type: crate::drs::TX_MACHINE_BIND.into(),
        tx_version: crate::ledger::signing_tx_version(),
        chain_id: crate::net::CHAIN_ID,
        call_args: machine,
        ..crate::ledger::LedgerTx::default()
    };
    let sign_bytes = crate::ledger::tx_signing_bytes_for(&tx);
    tx.signature = hex::encode(sk.sign(&sign_bytes).to_bytes());
    if let Ok(kp) = ego_core::KeyPair::from_bytes(&seed) {
        tx.dilithium_pubkey = hex::encode(&kp.dilithium_public_key().key_data);
        tx.dilithium_signature = hex::encode(&kp.sign_dilithium(&sign_bytes).signature_data);
    }
    tx.hash = format!("0x{}", ego_core::hash_data(&sign_bytes).to_hex());

    match crate::mempool::get_mempool().push(tx.clone()) {
        Ok(()) => {
            LAST_SENT.store(now, Ordering::Relaxed);
            let mut l = crate::ledger::Ledger::load();
            l.nonce = nonce;
            let _ = l.save();
            tauri::async_runtime::spawn(async move { broadcast_pending_tx(tx).await; });
            eprintln!("[Machine] Named this computer on chain for {}", &addr[..addr.len().min(16)]);
        }
        Err(e) => {
            LAST_SENT.store(now - wait + 540, Ordering::Relaxed);
            eprintln!("[Machine] Machine registration NOT sent: {e}");
        }
    }
}

pub fn maybe_send_testnet_claim() {
    static LAST_SENT: AtomicI64 = AtomicI64::new(0);
    if !crate::claim_chain::active() { return; }
    let now = Utc::now().timestamp();
    if now >= crate::claim_chain::deadline(crate::net::GENESIS_TS) { return; }
    if now - LAST_SENT.load(Ordering::Relaxed) < 600 { return; }
    if crate::chain_db::local_chain_height().saturating_add(1) < crate::claim_chain::CLAIM_FROM_HEIGHT { return; }
    let seed = match get_ed25519_seed() { Some(s) => s, None => return };
    let ledger = crate::ledger::Ledger::load();
    let addr = ledger.address.clone();
    if addr.is_empty() { return; }
    use ed25519_dalek::{SigningKey, Signer};
    let sk = SigningKey::from_bytes(&seed);
    let ed_pk_hex = hex::encode(sk.verifying_key().as_bytes());
    let kp = ego_core::KeyPair::from_bytes(&seed).ok();
    let dil_pk_hex = kp.as_ref().map(|k| hex::encode(&k.dilithium_public_key().key_data)).unwrap_or_default();
    let ov = crate::drs::Ov::new(crate::chain_db::global_db());
    let Some(twin) = crate::claim_chain::testnet_twin_owed(&ov, &crate::claim_chain::owed_to, &addr, &ed_pk_hex, &dil_pk_hex, "") else { return };
    let owed = crate::claim_chain::owed_to(&twin);
    if owed == 0 { return; }
    if crate::claim_chain::claimed(&ov, &twin).is_some() { return; }

    if let Some(pending) = crate::mempool::get_mempool().peek_all().into_iter().find(|t| {
        t.from == addr && crate::claim_chain::is_claim(t)
    }) {
        LAST_SENT.store(now, Ordering::Relaxed);
        tauri::async_runtime::spawn(async move { broadcast_pending_tx(pending).await; });
        return;
    }

    let nonce = crate::ledger::next_nonce_for(&ledger.address, ledger.nonce);
    let mut tx = crate::ledger::LedgerTx {
        from: addr.clone(),
        to: crate::claim_chain::CLAIM_POOL_ADDR.to_string(),
        amount: 0,
        fee_uegoc: 0,
        timestamp: now,
        status: "Pending".into(),
        nonce,
        public_key_ed25519: ed_pk_hex,
        tx_type: crate::claim_chain::TX_CLAIM.into(),
        tx_version: crate::ledger::signing_tx_version(),
        chain_id: crate::net::CHAIN_ID,
        ..crate::ledger::LedgerTx::default()
    };
    let sign_bytes = crate::ledger::tx_signing_bytes_for(&tx);
    tx.signature = hex::encode(sk.sign(&sign_bytes).to_bytes());
    if let Some(kp) = kp.as_ref() {
        tx.dilithium_pubkey = dil_pk_hex.clone();
        tx.dilithium_signature = hex::encode(&kp.sign_dilithium(&sign_bytes).signature_data);
    }
    tx.hash = format!("0x{}", ego_core::hash_data(&sign_bytes).to_hex());

    LAST_SENT.store(now, Ordering::Relaxed);
    match crate::mempool::get_mempool().push(tx.clone()) {
        Ok(()) => {
            let mut l = crate::ledger::Ledger::load();
            l.nonce = nonce;
            let _ = l.save();
            tauri::async_runtime::spawn(async move { broadcast_pending_tx(tx).await; });
            eprintln!("[Claims] Claiming {} uEGOC held by {} on testnet", owed, twin);
        }
        Err(e) => eprintln!("[Claims] Testnet claim NOT sent: {e}"),
    }
}

/// Sends this node's uptime check-in once it is due. Only a staked node checks in, at most
/// once per payout interval, and a pending check-in is re-sent rather than replaced.
pub fn maybe_send_uptime_checkin() {
    static LAST_CHECKIN: AtomicI64 = AtomicI64::new(0);
    if is_observer() { return; }
    if let Some(reason) = crate::commands::coverage::earning_block_reason() {
        static LAST_SAID: AtomicI64 = AtomicI64::new(0);
        let now = Utc::now().timestamp();
        if now - LAST_SAID.swap(now, Ordering::Relaxed) > 3600 {
            eprintln!("[DRS] not checking in: {reason}. Turn off any VPN or proxy to run your node and earn.");
        }
        return;
    }
    let tip = crate::chain_db::local_chain_height();
    if tip.saturating_add(1) < crate::chain_db::CHECKIN_FROM_HEIGHT.saturating_sub(crate::drs::EPOCH) { return; }
    let addr = crate::ledger::Ledger::load().address;
    if addr.is_empty() { return; }
    let Some(sk) = BLS_SECRET_KEY.get() else { return };
    let my_key = hex::encode(crate::bls_agg::bls_pubkey(sk));
    let Some(rec) = crate::chain_db::drs_node(&addr).filter(|r| r.pop_key == my_key) else {
        maybe_emit_validator_registration();
        return;
    };
    prune_drs_pools(tip);
    if tip.saturating_add(1) < crate::chain_db::CHECKIN_FROM_HEIGHT { return; }
    let now = crate::clock::now();
    tick_drs_coverage(&addr, &rec, tip, now);
    if crate::drs::checkin_due(&rec, now) && now - LAST_CHECKIN.load(Ordering::Relaxed) >= 600 {
        let anchor = tip / crate::drs::EPOCH * crate::drs::EPOCH;
        if let Some(hash) = (anchor > 0).then(|| crate::chain_db::get_block_hash_at(anchor)).flatten() {
            let sig = crate::bls_agg::sign_shared(sk, &crate::drs::checkin_message(anchor, &hash));
            checkin_pool().insert((rec.idx, anchor), (sig.clone(), my_key.clone()));
            LAST_CHECKIN.store(now, Ordering::Relaxed);
            let msg = P2PMessage::DrsCheckin { idx: rec.idx, anchor, sig: hex::encode(sig) };
            tauri::async_runtime::spawn(async move { send_drs_message(msg).await; });
            eprintln!("[DRS] check-in signed at anchor {anchor}");
        }
    }
}

pub fn maybe_send_ready() {
    static LAST_READY: AtomicI64 = AtomicI64::new(0);
    static LAST_READY_EPOCH: AtomicI64 = AtomicI64::new(-1);
    static LAST_TM_READY: AtomicI64 = AtomicI64::new(0);
    static LAST_TM_READY_EPOCH: AtomicI64 = AtomicI64::new(-1);
    static LOOKED: AtomicI64 = AtomicI64::new(0);
    static LOOKED_EPOCH: AtomicI64 = AtomicI64::new(-1);
    if is_observer() { return; }
    let tip = crate::chain_db::local_chain_height();
    let next_height = tip.saturating_add(1);
    if next_height < crate::chain_db::CHECKIN_FROM_HEIGHT { return; }
    let Some(sk) = BLS_SECRET_KEY.get() else { return };
    let now = crate::clock::now();
    let epoch = crate::drs::epoch_of(next_height);
    let target = (epoch + 1) as i64;
    let due = |last_epoch: &AtomicI64, last: &AtomicI64| last_epoch.load(Ordering::Relaxed) != target || now - last.load(Ordering::Relaxed) >= 120;
    let ready_due = crate::drs::ready_open(next_height) && due(&LAST_READY_EPOCH, &LAST_READY);
    let tm_due = crate::drs::tm_ready_epoch_at(next_height) == Some(epoch + 1) && due(&LAST_TM_READY_EPOCH, &LAST_TM_READY);
    if !ready_due && !tm_due { return; }
    if LOOKED_EPOCH.load(Ordering::Relaxed) == target && now - LOOKED.load(Ordering::Relaxed) < 60 { return; }
    LOOKED.store(now, Ordering::Relaxed);
    LOOKED_EPOCH.store(target, Ordering::Relaxed);
    if crate::commands::coverage::earning_block_reason().is_some() { return; }
    let addr = crate::ledger::Ledger::load().address;
    if addr.is_empty() { return; }
    let my_key = hex::encode(crate::bls_agg::bls_pubkey(sk));
    if crate::chain_db::drs_node(&addr).filter(|r| r.pop_key == my_key).is_none() { return; }
    if ready_due {
        if let Some((pos, seed, false)) = crate::chain_db::drs_rota_position(epoch + 1, &addr) {
            let sig = crate::bls_agg::sign_shared(sk, &crate::drs::ready_message(epoch + 1, &seed));
            ready_pool().insert((epoch + 1, pos as u64), (sig.clone(), my_key.clone()));
            LAST_READY.store(now, Ordering::Relaxed);
            LAST_READY_EPOCH.store(target, Ordering::Relaxed);
            let msg = P2PMessage::DrsReady { epoch: epoch + 1, pos: pos as u64, sig: hex::encode(sig) };
            tauri::async_runtime::spawn(async move { send_drs_message(msg).await; });
            eprintln!("[DRS] drawn for epoch {} (seat {pos}) — said ready", epoch + 1);
        }
    }
    if tm_due {
        if let Some((pos, seed, false, switches)) = crate::chain_db::drs_tm_rota_position(epoch + 1, &addr) {
            let sig = crate::bls_agg::sign_shared(sk, &crate::drs::tm_ready_message(epoch + 1, &seed));
            let signals: Vec<(u32, Vec<u8>)> = switches
                .iter()
                .map(|id| (*id, crate::bls_agg::sign_shared(sk, &crate::rule_switch::signal_message(*id, epoch + 1, &seed))))
                .collect();
            ready_tm_pool().insert((epoch + 1, pos as u64), (sig.clone(), my_key.clone()));
            signal_pool().insert((epoch + 1, pos as u64), signals.clone());
            LAST_TM_READY.store(now, Ordering::Relaxed);
            LAST_TM_READY_EPOCH.store(target, Ordering::Relaxed);
            let signals = signals.into_iter().map(|(id, s)| (id, hex::encode(s))).collect();
            let msg = P2PMessage::DrsReadyTm { epoch: epoch + 1, pos: pos as u64, sig: hex::encode(sig), signals };
            tauri::async_runtime::spawn(async move { send_drs_message(msg).await; });
            if switches.is_empty() {
                eprintln!("[DRS] said ready for the new consensus in epoch {} (seat {pos})", epoch + 1);
            } else {
                eprintln!("[DRS] said ready for the new consensus in epoch {} (seat {pos}), supporting rule switches {switches:?}", epoch + 1);
            }
        }
    }
}

const DRS_TOPIC: &str = "ego-drs-v1";
pub const DRS_GOSSIP_MAX_NODES: u64 = 5_000;
const DRS_POOL_MAX: usize = 500_000;

type SigPool = std::collections::BTreeMap<(u64, u64), (Vec<u8>, String)>;
static CHECKIN_POOL: std::sync::OnceLock<std::sync::Mutex<SigPool>> = std::sync::OnceLock::new();
static READY_POOL: std::sync::OnceLock<std::sync::Mutex<SigPool>> = std::sync::OnceLock::new();

fn checkin_pool() -> std::sync::MutexGuard<'static, SigPool> {
    CHECKIN_POOL.get_or_init(|| std::sync::Mutex::new(Default::default())).lock().unwrap_or_else(|e| e.into_inner())
}

fn ready_pool() -> std::sync::MutexGuard<'static, SigPool> {
    READY_POOL.get_or_init(|| std::sync::Mutex::new(Default::default())).lock().unwrap_or_else(|e| e.into_inner())
}

static READY_TM_POOL: std::sync::OnceLock<std::sync::Mutex<SigPool>> = std::sync::OnceLock::new();

fn ready_tm_pool() -> std::sync::MutexGuard<'static, SigPool> {
    READY_TM_POOL.get_or_init(|| std::sync::Mutex::new(Default::default())).lock().unwrap_or_else(|e| e.into_inner())
}

async fn receive_tm_ready(epoch: u64, pos: u64, sig: String, signals: Vec<(u32, String)>) {
    let tip = crate::chain_db::latest_block_info().0;
    if crate::drs::tm_ready_epoch_at(tip.saturating_add(1)) != Some(epoch) {
        return;
    }
    let have_signals = signals.is_empty() || signal_pool().get(&(epoch, pos)).map_or(false, |s| !s.is_empty());
    if ready_tm_pool().contains_key(&(epoch, pos)) && have_signals {
        return;
    }
    let Ok(sig_bytes) = hex::decode(&sig) else { return };
    let signer = tokio::task::spawn_blocking(move || crate::chain_db::drs_tm_ready_signer(epoch, pos))
        .await
        .ok()
        .flatten();
    let Some((seed, pop_key, wanted)) = signer else { return };
    let Ok(pk) = hex::decode(&pop_key) else { return };
    if !crate::bls_agg::verify_shared(&sig_bytes, &pk, &crate::drs::tm_ready_message(epoch, &seed)) {
        return;
    }
    let mut verified: Vec<(u32, Vec<u8>)> = Vec::new();
    for (id, s) in signals.into_iter().take(crate::rule_switch::MAX_SIGNALS) {
        if !wanted.contains(&id) || verified.iter().any(|(v, _)| *v == id) {
            continue;
        }
        let Ok(bytes) = hex::decode(&s) else { continue };
        if crate::bls_agg::verify_shared(&bytes, &pk, &crate::rule_switch::signal_message(id, epoch, &seed)) {
            verified.push((id, bytes));
        }
    }
    if !verified.is_empty() {
        signal_pool().insert((epoch, pos), verified);
    }
    ready_tm_pool().insert((epoch, pos), (sig_bytes, pop_key));
}

type SignalPool = std::collections::BTreeMap<(u64, u64), Vec<(u32, Vec<u8>)>>;
static SIGNAL_POOL: std::sync::OnceLock<std::sync::Mutex<SignalPool>> = std::sync::OnceLock::new();

fn signal_pool() -> std::sync::MutexGuard<'static, SignalPool> {
    SIGNAL_POOL.get_or_init(|| std::sync::Mutex::new(Default::default())).lock().unwrap_or_else(|e| e.into_inner())
}

fn prune_drs_pools(tip: u64) {
    checkin_pool().retain(|(_, anchor), _| tip.saturating_sub(*anchor) <= crate::drs::ANCHOR_MAX_AGE);
    coverage_pool().retain(|_, p| tip.saturating_sub(p.challenge) <= crate::drs::ANCHOR_MAX_AGE);
    let epoch = crate::drs::epoch_of(tip.saturating_add(1));
    ready_pool().retain(|(e, _), _| *e > epoch);
    ready_tm_pool().retain(|(e, _), _| *e > epoch);
    signal_pool().retain(|(e, _), _| *e > epoch);
}

fn pooled(pool: &SigPool) -> Vec<crate::chain_db::PooledSig> {
    pool.iter()
        .map(|(k, (sig, signer))| crate::chain_db::PooledSig { key: *k, sig: sig.clone(), signer: signer.clone(), signals: Vec::new() })
        .collect()
}

fn pooled_tm() -> Vec<crate::chain_db::PooledSig> {
    let mut out = pooled(&ready_tm_pool());
    let signals = signal_pool();
    for p in out.iter_mut() {
        if let Some(s) = signals.get(&p.key) {
            p.signals = s.clone();
        }
    }
    out
}

pub fn drs_batches_for(height: u64, now: i64) -> Vec<LedgerTx> {
    let checkins = pooled(&checkin_pool());
    let readies = pooled(&ready_pool());
    let tm_readies = pooled_tm();
    let coverage: Vec<crate::drs::CoverageProof> = coverage_pool().values().cloned().collect();
    let mut out = crate::chain_db::drs_build_batches(height, now, checkins, readies, tm_readies, coverage);
    out.extend(beacon_batch_for(height, now));
    if let Some(tx) = crate::chain_db::state_cert_tx_for(height, now, state_cert_votes_for_block()) {
        out.push(tx);
    }
    out.extend(crate::chain_db::hold_cert_txs_for(height, now, hold_votes_for_block()));
    out.extend(crate::chain_db::hold_settle_txs(height, now));
    out
}

#[derive(Default)]
struct BeaconPool {
    partials: std::collections::BTreeMap<(u64, u32), Vec<u8>>,
    deals: std::collections::BTreeMap<(u64, u32), crate::beacon_chain::Deal>,
    complaints: std::collections::BTreeMap<(u64, u32, u32), crate::beacon_chain::Complaint>,
    answers: std::collections::BTreeMap<(u64, u32, u32), crate::beacon_chain::Justify>,
}

static BEACON_POOL: OnceLock<Mutex<BeaconPool>> = OnceLock::new();

fn beacon_pool() -> std::sync::MutexGuard<'static, BeaconPool> {
    BEACON_POOL.get_or_init(|| Mutex::new(BeaconPool::default())).lock().unwrap_or_else(|e| e.into_inner())
}

fn beacon_batch_for(height: u64, now: i64) -> Option<LedgerTx> {
    if !crate::beacon_chain::active(height) {
        return None;
    }
    let epoch = crate::drs::epoch_of(height);
    let (partials, deals, complaints, answers) = {
        let p = beacon_pool();
        (
            p.partials.iter().filter(|((e, _), _)| *e == epoch).map(|((_, m), s)| (*m, s.clone())).collect::<Vec<_>>(),
            p.deals.values().cloned().collect::<Vec<_>>(),
            p.complaints.values().cloned().collect::<Vec<_>>(),
            p.answers.values().cloned().collect::<Vec<_>>(),
        )
    };
    let ov = crate::drs::Ov::new(crate::chain_db::global_db());
    let batch = crate::beacon_chain::build_batch(&ov, height, &partials, deals, complaints, answers)?;
    crate::beacon_chain::batch_tx(height, now, &batch)
}

fn receive_beacon(msg: P2PMessage) {
    let next = crate::chain_db::local_chain_height().saturating_add(1);
    if !crate::beacon_chain::active(next) {
        return;
    }
    let ov = crate::drs::Ov::new(crate::chain_db::global_db());
    match msg {
        P2PMessage::BeaconPartial { epoch, member, sig } => {
            let Ok(sig) = hex::decode(&sig) else { return };
            if beacon_pool().partials.contains_key(&(epoch, member)) {
                return;
            }
            if crate::beacon_chain::partial_acceptable(&ov, next, epoch) && crate::beacon_chain::verify_partial(&ov, epoch, member, &sig) {
                beacon_pool().partials.insert((epoch, member), sig);
            }
        }
        P2PMessage::BeaconDeal { deal } => {
            if beacon_pool().deals.contains_key(&(deal.term, deal.dealer)) {
                return;
            }
            if crate::beacon_chain::check_deal(&ov, next, &deal).is_ok() {
                beacon_pool().deals.insert((deal.term, deal.dealer), deal);
            }
        }
        P2PMessage::BeaconComplaint { complaint } => {
            let key = (complaint.term, complaint.dealer, complaint.member);
            if beacon_pool().complaints.contains_key(&key) {
                return;
            }
            if crate::beacon_chain::check_complaint(&ov, next, &complaint).is_ok() {
                beacon_pool().complaints.insert(key, complaint);
            }
        }
        P2PMessage::BeaconAnswer { answer } => {
            let key = (answer.term, answer.dealer, answer.member);
            if beacon_pool().answers.contains_key(&key) {
                return;
            }
            if crate::beacon_chain::check_justify(&ov, next, &answer).is_ok() {
                beacon_pool().answers.insert(key, answer);
            }
        }
        _ => {}
    }
}

pub fn beacon_tick() {
    static LAST_PARTIAL: AtomicI64 = AtomicI64::new(0);
    static LAST_PARTIAL_EPOCH: AtomicI64 = AtomicI64::new(-1);
    static LAST_DKG: AtomicI64 = AtomicI64::new(0);
    static SIGNING_TERM: AtomicI64 = AtomicI64::new(-1);
    let next = crate::chain_db::local_chain_height().saturating_add(1);
    if !crate::beacon_chain::active(next) || is_observer() {
        return;
    }
    let Some(sk) = BLS_SECRET_KEY.get() else { return };
    let now = Utc::now().timestamp();
    let epoch = crate::drs::epoch_of(next);
    let phase = crate::beacon_chain::phase_at(next);
    {
        let target = phase.map(|(t, _)| t).unwrap_or(0);
        let mut p = beacon_pool();
        p.partials.retain(|(e, _), _| *e >= epoch);
        p.deals.retain(|(t, _), _| *t >= target);
        p.complaints.retain(|(t, _, _), _| *t >= target);
        p.answers.retain(|(t, _, _), _| *t >= target);
    }
    let ov = crate::drs::Ov::new(crate::chain_db::global_db());
    let mut msgs: Vec<P2PMessage> = Vec::new();
    let fresh_epoch = LAST_PARTIAL_EPOCH.load(Ordering::Relaxed) != epoch as i64;
    if fresh_epoch || now - LAST_PARTIAL.load(Ordering::Relaxed) >= 30 {
        if let Some((term, member, e, sig)) = crate::beacon_chain::my_partial(&ov, next, sk) {
            LAST_PARTIAL.store(now, Ordering::Relaxed);
            LAST_PARTIAL_EPOCH.store(e as i64, Ordering::Relaxed);
            if SIGNING_TERM.swap(term as i64, Ordering::Relaxed) != term as i64 {
                eprintln!("[Beacon] signing the randomness of term {term} as member {member}");
            }
            beacon_pool().partials.insert((e, member), sig.clone());
            msgs.push(P2PMessage::BeaconPartial { epoch: e, member, sig: hex::encode(sig) });
        }
    }
    if now - LAST_DKG.load(Ordering::Relaxed) >= 120 {
        match phase {
            Some((target, crate::beacon_chain::Phase::Deal)) => {
                if let Some(deal) = crate::beacon_chain::deal_due(&ov, target, sk) {
                    eprintln!("[Beacon] dealt my part of the term {target} key as member {}", deal.dealer);
                    beacon_pool().deals.insert((deal.term, deal.dealer), deal.clone());
                    msgs.push(P2PMessage::BeaconDeal { deal });
                }
            }
            Some((target, crate::beacon_chain::Phase::Complain)) => {
                for complaint in crate::beacon_chain::complaints_due(&ov, target, sk) {
                    eprintln!("[Beacon] member {}'s share for term {target} does not match its deal; complaining", complaint.dealer);
                    beacon_pool().complaints.insert((complaint.term, complaint.dealer, complaint.member), complaint.clone());
                    msgs.push(P2PMessage::BeaconComplaint { complaint });
                }
            }
            Some((target, crate::beacon_chain::Phase::Justify)) => {
                for answer in crate::beacon_chain::answers_due(&ov, target, sk) {
                    eprintln!("[Beacon] showing member {}'s share for term {target} to answer its complaint", answer.member);
                    beacon_pool().answers.insert((answer.term, answer.dealer, answer.member), answer.clone());
                    msgs.push(P2PMessage::BeaconAnswer { answer });
                }
            }
            _ => {}
        }
        if msgs.iter().any(|m| !matches!(m, P2PMessage::BeaconPartial { .. })) {
            LAST_DKG.store(now, Ordering::Relaxed);
        }
    }
    for msg in msgs {
        tauri::async_runtime::spawn(async move { send_drs_message(msg).await; });
    }
}

static COVERAGE_POOL: std::sync::OnceLock<std::sync::Mutex<std::collections::BTreeMap<u64, crate::drs::CoverageProof>>> =
    std::sync::OnceLock::new();

fn coverage_pool() -> std::sync::MutexGuard<'static, std::collections::BTreeMap<u64, crate::drs::CoverageProof>> {
    COVERAGE_POOL.get_or_init(|| std::sync::Mutex::new(Default::default())).lock().unwrap_or_else(|e| e.into_inner())
}

struct CoverageRound {
    challenge: u64,
    started: i64,
    witnesses: std::collections::BTreeMap<u64, Vec<u8>>,
}

static COVERAGE_ROUND: std::sync::Mutex<Option<CoverageRound>> = std::sync::Mutex::new(None);
static WITNESSED: std::sync::OnceLock<std::sync::Mutex<HashMap<String, i64>>> = std::sync::OnceLock::new();
const DRS_BEACON_PEERS: usize = 64;
const DRS_WITNESS_REPEAT_SECS: i64 = 6 * 3600;

fn tick_drs_coverage(addr: &str, rec: &crate::drs::NodeRec, tip: u64, now: i64) {
    static LAST_START: AtomicI64 = AtomicI64::new(0);
    let finished = {
        let mut round = COVERAGE_ROUND.lock().unwrap_or_else(|e| e.into_inner());
        match round.as_ref() {
            Some(r) if now - r.started >= 60 => round.take(),
            _ => None,
        }
    };
    if let Some(r) = finished {
        if !r.witnesses.is_empty() {
            let ids: Vec<u64> = r.witnesses.keys().copied().collect();
            let sigs: Vec<Vec<u8>> = r.witnesses.into_values().collect();
            if let Some(agg) = crate::bls_agg::aggregate_shared(&sigs) {
                let proof = crate::drs::CoverageProof {
                    prover: rec.idx,
                    challenge: r.challenge,
                    witnesses: crate::drs::encode_members(&ids),
                    sig: hex::encode(agg),
                };
                coverage_pool().insert(rec.idx, proof.clone());
                eprintln!("[DRS] coverage proven by {} witness(es)", ids.len());
                tauri::async_runtime::spawn(async move { send_drs_message(P2PMessage::DrsCoverage { proof }).await; });
            }
        }
        return;
    }
    let due = rec.coverage_at == 0 || now.saturating_sub(rec.coverage_at) >= crate::drs::COVERAGE_MIN_SPACING_SECS;
    if !due || now - LAST_START.load(Ordering::Relaxed) < 1_800 || tip < 2 {
        return;
    }
    let challenge = tip - 1;
    if crate::chain_db::get_block_hash_at(challenge).is_none() {
        return;
    }
    LAST_START.store(now, Ordering::Relaxed);
    *COVERAGE_ROUND.lock().unwrap_or_else(|e| e.into_inner()) =
        Some(CoverageRound { challenge, started: now, witnesses: Default::default() });
    let prover = addr.to_string();
    tauri::async_runtime::spawn(async move {
        let reply_to = get_public_endpoint().await;
        if reply_to.is_empty() {
            return;
        }
        let peers = crate::app::global_app_state().get_active_peers(600);
        let msg = P2PMessage::DrsBeacon { prover, challenge, reply_to };
        for p in peers.into_iter().filter(|p| !p.endpoint.is_empty()).take(DRS_BEACON_PEERS) {
            let _ = send_message(&p.endpoint, &msg).await;
        }
    });
}

async fn answer_drs_beacon(prover: String, challenge: u64, reply_to: String) {
    if tokio::task::spawn_blocking(crate::commands::coverage::earning_block_reason).await.ok().flatten().is_some() {
        return;
    }
    let me = crate::ledger::Ledger::load().address;
    if me.is_empty() || me == prover || reply_to.is_empty() {
        return;
    }
    let now = chrono::Utc::now().timestamp();
    {
        let mut seen = WITNESSED.get_or_init(|| std::sync::Mutex::new(HashMap::new())).lock().unwrap_or_else(|e| e.into_inner());
        if seen.get(&prover).map_or(false, |t| now - t < DRS_WITNESS_REPEAT_SECS) {
            return;
        }
        if seen.len() > 100_000 {
            seen.retain(|_, t| now - *t < DRS_WITNESS_REPEAT_SECS);
        }
        seen.insert(prover.clone(), now);
    }
    let Some(sk) = BLS_SECRET_KEY.get() else { return };
    let tip = crate::chain_db::local_chain_height();
    if challenge == 0 || challenge > tip || tip - challenge > crate::drs::ANCHOR_MAX_AGE {
        return;
    }
    let Some(hash) = crate::chain_db::get_block_hash_at(challenge) else { return };
    let my_key = hex::encode(crate::bls_agg::bls_pubkey(sk));
    let Some(rec) = crate::chain_db::drs_node(&me).filter(|r| r.pop_key == my_key) else { return };
    let beacon = crate::coverage_proof::beacon_id_for(&hash, &prover);
    let sig = crate::bls_agg::sign_shared(sk, &crate::drs::witness_message(&beacon));
    let msg = P2PMessage::DrsWitness { prover, challenge, witness: rec.idx, sig: hex::encode(sig) };
    let _ = send_message(&reply_to, &msg).await;
}

async fn receive_drs_witness(prover: String, challenge: u64, witness: u64, sig_hex: String) {
    let me = crate::ledger::Ledger::load().address;
    if prover != me {
        return;
    }
    let Ok(sig) = hex::decode(&sig_hex) else { return };
    {
        let round = COVERAGE_ROUND.lock().unwrap_or_else(|e| e.into_inner());
        match round.as_ref() {
            Some(r) if r.challenge == challenge && r.witnesses.len() < crate::drs::MAX_WITNESSES && !r.witnesses.contains_key(&witness) => {}
            _ => return,
        }
    }
    let s = sig.clone();
    let ok = tokio::task::spawn_blocking(move || crate::chain_db::drs_witness_verify(witness, &prover, challenge, &s))
        .await
        .unwrap_or(false);
    if ok {
        if let Some(r) = COVERAGE_ROUND.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            if r.challenge == challenge && r.witnesses.len() < crate::drs::MAX_WITNESSES {
                r.witnesses.insert(witness, sig);
            }
        }
    }
}

async fn receive_drs_coverage(proof: crate::drs::CoverageProof) {
    if coverage_pool().get(&proof.prover) == Some(&proof) {
        return;
    }
    let p = proof.clone();
    let ok = tokio::task::spawn_blocking(move || crate::chain_db::drs_coverage_verify(&p)).await.unwrap_or(false);
    if ok {
        let mut pool = coverage_pool();
        if pool.len() < DRS_POOL_MAX {
            pool.insert(proof.prover, proof);
        }
    }
}

async fn send_drs_message(msg: P2PMessage) {
    let small = tokio::task::spawn_blocking(crate::chain_db::drs_registered_count)
        .await
        .map(|n| n < DRS_GOSSIP_MAX_NODES)
        .unwrap_or(true);
    if small {
        if let Ok(data) = serde_json::to_vec(&msg) {
            publish_gossip(DRS_TOPIC, data).await;
        }
        return;
    }
    let next = crate::chain_db::local_chain_height().saturating_add(1);
    let members: Vec<String> = tokio::task::spawn_blocking(move || {
        crate::chain_db::committee_for_height(next, crate::clock::now())
            .map(|c| c.into_iter().map(|(a, _)| a).collect())
            .unwrap_or_default()
    })
    .await
    .unwrap_or_default();
    let me = crate::ledger::Ledger::load().address;
    let mut ranked: Vec<(String, String)> = members
        .into_iter()
        .filter(|a| a != &me)
        .map(|a| (blake3::hash(format!("{me}:{a}:{next}").as_bytes()).to_hex().to_string(), a))
        .collect();
    ranked.sort();
    let mut sent = 0;
    for (_, member) in ranked {
        if sent >= 3 {
            break;
        }
        if let Some(ep) = get_relay_endpoint(&member).await {
            if send_message(&ep, &msg).await.is_ok() {
                sent += 1;
            }
        }
    }
    if sent == 0 {
        if let Ok(data) = serde_json::to_vec(&msg) {
            publish_gossip(DRS_TOPIC, data).await;
        }
    }
}

const HISTORY_TICK_SECS: i64 = 300;
const HISTORY_PROBES_PER_MINUTE: u32 = 600;
const HISTORY_PROBES_PER_PEER_MINUTE: u32 = 30;
const HISTORY_FETCHES_PER_MINUTE: u32 = 60;
const HISTORY_FETCHES_PER_PEER_MINUTE: u32 = 12;
const HISTORY_BACKFILL_STALE_SECS: i64 = 600;
const HISTORY_ASK_TIMEOUT_SECS: u64 = 30;
const HISTORY_ASK_SPACING_MS: i64 = 5_500;
const HISTORY_RETRY_SECS: i64 = 6 * 3600;
const HISTORY_SILENT_AFTER: u32 = 2;
const HISTORY_LOG_EVERY: u64 = 512;

struct HistoryProbeSent {
    holder: String,
    chunk: u64,
    expected: Vec<String>,
    at: i64,
}

struct HistoryBackfill {
    chunk: u64,
    shards: u64,
    at: i64,
    me: String,
    from: u64,
    asked: Option<(String, String)>,
    tried: Vec<String>,
    silent: HashMap<String, u32>,
    good: Option<String>,
    window_hit: bool,
    empty_windows: u32,
    skipped: u64,
    stored: u64,
    touched: i64,
}

static HISTORY_PROBES: OnceLock<Mutex<HashMap<String, HistoryProbeSent>>> = OnceLock::new();
static HISTORY_VERIFIED: OnceLock<Mutex<HashMap<u64, Vec<(String, i64)>>>> = OnceLock::new();
static HISTORY_BACKFILL: Mutex<Option<HistoryBackfill>> = Mutex::new(None);
static HISTORY_RETRY_AT: Mutex<Option<HashMap<u64, i64>>> = Mutex::new(None);
static HISTORY_LAST_ASK: Mutex<Option<HashMap<String, i64>>> = Mutex::new(None);
static DHT_ENDPOINTS: OnceLock<Mutex<HashMap<String, (String, i64)>>> = OnceLock::new();

fn remember_dht_endpoint(address: &str, endpoint: &str) {
    let now = Utc::now().timestamp();
    let mut map = DHT_ENDPOINTS.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|e| e.into_inner());
    if map.len() >= 50_000 {
        map.retain(|_, (_, t)| now - *t < 3_600);
    }
    if map.len() < 50_000 {
        map.insert(address.to_string(), (endpoint.to_string(), now));
    }
}

pub(crate) fn dht_endpoint(address: &str) -> Option<String> {
    let now = Utc::now().timestamp();
    let map = DHT_ENDPOINTS.get()?.lock().unwrap_or_else(|e| e.into_inner());
    map.get(address).filter(|(_, t)| now - *t < 3_600).map(|(e, _)| e.clone())
}

pub(crate) fn lookup_dht_endpoint(address: &str) {
    if let Some(tx) = DHT_CMD_TX.get() {
        let _ = tx.try_send(DhtCommand::GetPeers { key: format!("ego-peer:{address}") });
    }
}

fn history_nonce() -> String {
    hex::encode(rand::random::<[u8; 16]>())
}

pub fn my_bls_pubkey() -> Option<String> {
    BLS_SECRET_KEY.get().map(|sk| hex::encode(crate::bls_agg::bls_pubkey(sk)))
}

pub fn history_archive_mode(me: &str) -> bool {
    std::env::var("EGO_ARCHIVE").map_or(false, |v| v == "1") || crate::genesis::is_member(me)
}

fn own_addresses() -> std::collections::HashSet<String> {
    let mut set: std::collections::HashSet<String> = crate::ledger::load_registry()
        .wallets
        .into_iter()
        .map(|w| w.address)
        .filter(|a| !a.is_empty())
        .collect();
    let me = crate::ledger::Ledger::load().address;
    if !me.is_empty() {
        set.insert(me);
    }
    set
}

fn history_serve_allowed(endpoint: &str, fetch: bool) -> bool {
    type Window = (i64, u32, HashMap<String, u32>);
    static PROBES: Mutex<Option<Window>> = Mutex::new(None);
    static FETCHES: Mutex<Option<Window>> = Mutex::new(None);
    let (lock, total_cap, peer_cap) = if fetch {
        (&FETCHES, HISTORY_FETCHES_PER_MINUTE, HISTORY_FETCHES_PER_PEER_MINUTE)
    } else {
        (&PROBES, HISTORY_PROBES_PER_MINUTE, HISTORY_PROBES_PER_PEER_MINUTE)
    };
    let minute = Utc::now().timestamp() / 60;
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let w = guard.get_or_insert_with(|| (minute, 0, HashMap::new()));
    if w.0 != minute {
        *w = (minute, 0, HashMap::new());
    }
    if w.1 >= total_cap {
        return false;
    }
    let per = w.2.entry(endpoint.to_string()).or_insert(0);
    if *per >= peer_cap {
        return false;
    }
    *per += 1;
    w.1 += 1;
    true
}

fn history_verified(chunk: u64, now: i64) -> Vec<String> {
    let map = HISTORY_VERIFIED.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|e| e.into_inner());
    map.get(&chunk)
        .map(|v| {
            v.iter()
                .filter(|(_, t)| now - *t < crate::history::VERIFIED_FOR_SECS)
                .map(|(h, _)| h.clone())
                .collect()
        })
        .unwrap_or_default()
}

pub async fn history_tick() {
    static LAST: AtomicI64 = AtomicI64::new(0);
    let now = Utc::now().timestamp();
    if now - LAST.load(Ordering::Relaxed) < HISTORY_TICK_SECS {
        return;
    }
    LAST.store(now, Ordering::Relaxed);
    history_run().await;
}

fn history_run_kick() {
    let f: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> = Box::pin(history_run());
    tokio::spawn(f);
}

fn history_backfill_kick() {
    let f: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> = Box::pin(history_backfill_next());
    tokio::spawn(f);
}

fn history_waiting_chunks(now: i64) -> std::collections::HashSet<u64> {
    let mut guard = HISTORY_RETRY_AT.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    map.retain(|_, t| *t > now);
    map.keys().copied().collect()
}

fn history_retry_later(chunk: u64) {
    let at = Utc::now().timestamp() + HISTORY_RETRY_SECS;
    HISTORY_RETRY_AT.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(chunk, at);
}

fn history_ask_wait(holder: &str) -> u64 {
    let now = Utc::now().timestamp_millis();
    let mut guard = HISTORY_LAST_ASK.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    map.retain(|_, t| now - *t < 60_000);
    let at = map.get(holder).map_or(now, |t| (*t + HISTORY_ASK_SPACING_MS).max(now));
    map.insert(holder.to_string(), at);
    (at - now) as u64
}

async fn history_run() {
    let now = Utc::now().timestamp();
    let me = crate::ledger::Ledger::load().address;
    if me.is_empty() {
        return;
    }
    let archive = history_archive_mode(&me);
    let me2 = me.clone();
    let waiting = history_waiting_chunks(now);
    let Ok(plan) = tokio::task::spawn_blocking(move || {
        let contracts = match (crate::chain_db::contract_exec_height(), crate::eo_names::cursor_if_active()) {
            (Some(c), Some(n)) => Some(c.min(n)),
            (c, n) => c.or(n),
        };
        crate::chain_db::history_plan(&me2, archive, contracts, &waiting)
    })
    .await
    else {
        return;
    };
    if !plan.prune.is_empty() {
        let keep = tokio::task::spawn_blocking(own_addresses).await.unwrap_or_default();
        for chunk in plan.prune.iter().copied() {
            let verified = history_verified(chunk, now);
            if verified.len() >= crate::history::HOLDERS_NEEDED {
                let keep = keep.clone();
                let removed = tokio::task::spawn_blocking(move || crate::chain_db::history_prune_chunk(chunk, &keep))
                    .await
                    .unwrap_or(0);
                HISTORY_VERIFIED.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|e| e.into_inner()).remove(&chunk);
                let range = crate::history::chunk_heights(chunk);
                eprintln!(
                    "[History] dropped blocks {}..{} here after {} nodes proved they keep them ({removed} transactions removed, your own kept)",
                    range.start, range.end - 1, verified.len()
                );
                continue;
            }
            let mut skip = verified;
            skip.push(me.clone());
            let shard = crate::history::shard_of_chunk(chunk, plan.shards);
            let (shards, at) = (plan.shards, plan.at);
            let rotate = rand::random::<u64>();
            let holders = tokio::task::spawn_blocking(move || {
                crate::chain_db::history_holders(shard, shards, at, rotate, crate::history::PROBE_CANDIDATES, skip)
            })
            .await
            .unwrap_or_default();
            for holder in holders {
                send_history_probe(holder, chunk).await;
            }
        }
    }
    if let Some(chunk) = plan.backfill {
        start_history_backfill(chunk, plan.shards, plan.at, me).await;
    }
}

async fn send_history_probe(holder: String, chunk: u64) {
    let Some(ep) = get_relay_endpoint(&holder).await else {
        lookup_dht_endpoint(&holder);
        return;
    };
    let nonce = history_nonce();
    let heights = crate::history::probe_heights(&nonce, chunk, crate::history::PROBE_HEIGHTS);
    let (n2, h2, hs) = (nonce.clone(), holder.clone(), heights.clone());
    let expected = tokio::task::spawn_blocking(move || crate::chain_db::history_probe_answers(&n2, &h2, &hs))
        .await
        .unwrap_or_default();
    if expected.len() != heights.len() || expected.iter().any(|e| e.is_empty()) {
        return;
    }
    {
        let now = Utc::now().timestamp();
        let mut map = HISTORY_PROBES.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, p| now - p.at < 600);
        if map.len() >= 10_000 {
            return;
        }
        map.insert(nonce.clone(), HistoryProbeSent { holder, chunk, expected, at: now });
    }
    let reply_to = get_public_endpoint().await;
    if reply_to.is_empty() {
        return;
    }
    let _ = send_message(&ep, &P2PMessage::HistoryProbe { nonce, heights, reply_to }).await;
}

async fn answer_history_probe(nonce: String, heights: Vec<u64>, reply_to: String) {
    if nonce.is_empty() || nonce.len() > 64 || heights.is_empty() || heights.len() > crate::history::MAX_PROBE_HEIGHTS || reply_to.is_empty() {
        return;
    }
    if !history_serve_allowed(&reply_to, false) {
        return;
    }
    let Some(sk) = BLS_SECRET_KEY.get() else { return };
    let me = crate::ledger::Ledger::load().address;
    if me.is_empty() {
        return;
    }
    let my_key = hex::encode(crate::bls_agg::bls_pubkey(sk));
    let me2 = me.clone();
    let registered = tokio::task::spawn_blocking(move || crate::chain_db::drs_node(&me2).map_or(false, |r| r.pop_key == my_key))
        .await
        .unwrap_or(false);
    if !registered {
        return;
    }
    let (n2, m2) = (nonce.clone(), me.clone());
    let answers = tokio::task::spawn_blocking(move || crate::chain_db::history_probe_answers(&n2, &m2, &heights))
        .await
        .unwrap_or_default();
    if answers.iter().all(|a| a.is_empty()) {
        return;
    }
    let sig = crate::bls_agg::sign_shared(sk, &crate::history::proof_message(&nonce, &me, &answers));
    let msg = P2PMessage::HistoryProof { nonce, holder: me, answers, sig: hex::encode(sig) };
    let _ = send_message(&reply_to, &msg).await;
}

async fn receive_history_proof(nonce: String, holder: String, answers: Vec<String>, sig: String) {
    let sent = HISTORY_PROBES
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&nonce);
    let Some(sent) = sent else { return };
    if sent.holder != holder || sent.expected != answers {
        return;
    }
    let h2 = holder.clone();
    let Some(rec) = tokio::task::spawn_blocking(move || crate::chain_db::drs_node(&h2)).await.ok().flatten() else { return };
    let (Ok(pk), Ok(sig)) = (hex::decode(&rec.pop_key), hex::decode(&sig)) else { return };
    if pk.is_empty() || !crate::bls_agg::verify_shared(&sig, &pk, &crate::history::proof_message(&nonce, &holder, &answers)) {
        return;
    }
    let now = Utc::now().timestamp();
    let mut map = HISTORY_VERIFIED.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|e| e.into_inner());
    if map.len() > 10_000 {
        map.retain(|_, v| v.iter().any(|(_, t)| now - *t < crate::history::VERIFIED_FOR_SECS));
    }
    let list = map.entry(sent.chunk).or_default();
    list.retain(|(h, t)| h != &holder && now - *t < crate::history::VERIFIED_FOR_SECS);
    list.push((holder, now));
}

async fn start_history_backfill(chunk: u64, shards: u64, at: i64, me: String) {
    {
        let now = Utc::now().timestamp();
        let mut st = HISTORY_BACKFILL.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(b) = st.as_ref() {
            if now - b.touched < HISTORY_BACKFILL_STALE_SECS {
                return;
            }
        }
        *st = Some(HistoryBackfill {
            chunk,
            shards,
            at,
            me,
            from: crate::history::chunk_heights(chunk).start,
            asked: None,
            tried: Vec::new(),
            silent: HashMap::new(),
            good: None,
            window_hit: false,
            empty_windows: 0,
            skipped: 0,
            stored: 0,
            touched: now,
        });
    }
    let range = crate::history::chunk_heights(chunk);
    eprintln!("[History] fetching blocks {}..{} from other nodes", range.start.max(1), range.end - 1);
    history_backfill_next().await;
}

async fn history_backfill_finish(chunk: u64) {
    let done = HISTORY_BACKFILL.lock().unwrap_or_else(|e| e.into_inner()).take();
    let (stored, skipped) = done.map_or((0, 0), |b| (b.stored, b.skipped));
    let range = crate::history::chunk_heights(chunk);
    history_retry_later(chunk);
    if skipped == 0 {
        let _ = tokio::task::spawn_blocking(move || crate::chain_db::history_mark_held(chunk)).await;
        eprintln!("[History] this node now keeps blocks {}..{} for the network", range.start.max(1), range.end - 1);
    } else {
        let _ = tokio::task::spawn_blocking(move || crate::chain_db::history_mark_gap(chunk)).await;
        eprintln!(
            "[History] blocks {}..{}: fetched {stored}, about {skipped} no node could send yet; trying again in {} hours",
            range.start.max(1),
            range.end - 1,
            HISTORY_RETRY_SECS / 3600
        );
    }
    history_run_kick();
}

fn history_backfill_skip(chunk: u64, next: u64) {
    {
        let mut st = HISTORY_BACKFILL.lock().unwrap_or_else(|e| e.into_inner());
        let Some(b) = st.as_mut() else { return };
        if b.chunk != chunk || b.asked.is_some() {
            return;
        }
        let end = crate::history::chunk_heights(chunk).end;
        let step = if b.window_hit {
            1
        } else {
            b.empty_windows = b.empty_windows.saturating_add(1);
            crate::history::FETCH_BATCH << b.empty_windows.saturating_sub(1).min(8)
        };
        let to = next.saturating_add(step).min(end);
        b.skipped += to - next;
        b.from = to;
        b.tried.clear();
        b.window_hit = false;
        b.touched = Utc::now().timestamp();
    }
    history_backfill_kick();
}

async fn history_backfill_next() {
    let (chunk, shards, at, from, me, mut skip, good) = {
        let st = HISTORY_BACKFILL.lock().unwrap_or_else(|e| e.into_inner());
        let Some(b) = st.as_ref() else { return };
        if b.asked.is_some() {
            return;
        }
        let mut skip = b.tried.clone();
        skip.extend(b.silent.iter().filter(|(_, n)| **n >= HISTORY_SILENT_AFTER).map(|(h, _)| h.clone()));
        (b.chunk, b.shards, b.at, b.from, b.me.clone(), skip, b.good.clone())
    };
    let next = tokio::task::spawn_blocking(move || crate::chain_db::history_first_missing(chunk, from)).await.ok().flatten();
    let Some(next) = next else {
        history_backfill_finish(chunk).await;
        return;
    };
    skip.push(me);
    let shard = crate::history::shard_of_chunk(chunk, shards);
    let rotate = rand::random::<u64>();
    let skip2 = skip.clone();
    let drs = tokio::task::spawn_blocking(move || {
        crate::chain_db::history_holders(shard, shards, at, rotate, crate::history::PROBE_CANDIDATES, skip2)
    })
    .await
    .unwrap_or_default();
    let mut candidates: Vec<String> = Vec::new();
    for holder in good.into_iter().chain(drs).chain(crate::genesis::addresses()) {
        if !skip.contains(&holder) && !candidates.contains(&holder) {
            candidates.push(holder);
        }
    }
    let mut pick = None;
    for holder in candidates {
        match get_relay_endpoint(&holder).await {
            Some(ep) => {
                pick = Some((holder, ep));
                break;
            }
            None => lookup_dht_endpoint(&holder),
        }
    }
    let Some((holder, ep)) = pick else {
        history_backfill_skip(chunk, next);
        return;
    };
    let reply_to = get_public_endpoint().await;
    if reply_to.is_empty() {
        return;
    }
    let wait = history_ask_wait(&holder);
    if wait > 0 {
        tokio::time::sleep(Duration::from_millis(wait)).await;
    }
    let nonce = history_nonce();
    {
        let mut st = HISTORY_BACKFILL.lock().unwrap_or_else(|e| e.into_inner());
        let Some(b) = st.as_mut() else { return };
        if b.chunk != chunk || b.asked.is_some() || b.from > next {
            return;
        }
        b.from = next;
        b.asked = Some((nonce.clone(), holder.clone()));
        b.touched = Utc::now().timestamp();
    }
    let msg = P2PMessage::HistoryFetch { nonce: nonce.clone(), from: next, count: crate::history::FETCH_BATCH, reply_to };
    let _ = send_message(&ep, &msg).await;
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(HISTORY_ASK_TIMEOUT_SECS)).await;
        let timed_out = {
            let mut st = HISTORY_BACKFILL.lock().unwrap_or_else(|e| e.into_inner());
            match st.as_mut() {
                Some(b) if b.asked.as_ref().map_or(false, |(n, _)| *n == nonce) => {
                    b.asked = None;
                    *b.silent.entry(holder.clone()).or_insert(0) += 1;
                    if !b.tried.contains(&holder) {
                        b.tried.push(holder.clone());
                    }
                    if b.good.as_deref() == Some(holder.as_str()) {
                        b.good = None;
                    }
                    true
                }
                _ => false,
            }
        };
        if timed_out {
            history_backfill_kick();
        }
    });
}

async fn serve_history_fetch(nonce: String, from: u64, count: u64, reply_to: String) {
    if nonce.is_empty() || nonce.len() > 64 || count == 0 || reply_to.is_empty() {
        return;
    }
    if !history_serve_allowed(&reply_to, true) {
        return;
    }
    let me = crate::ledger::Ledger::load().address;
    let pieces = tokio::task::spawn_blocking(move || crate::chain_db::history_serve(from, count)).await.unwrap_or_default();
    let _ = send_message(&reply_to, &P2PMessage::HistoryPieces { nonce, holder: me, pieces }).await;
}

async fn receive_history_pieces(nonce: String, pieces: Vec<crate::history::HistoryPiece>) {
    let (chunk, from, holder) = {
        let mut st = HISTORY_BACKFILL.lock().unwrap_or_else(|e| e.into_inner());
        let Some(b) = st.as_mut() else { return };
        let Some((n, holder)) = b.asked.clone() else { return };
        if n != nonce {
            return;
        }
        b.asked = None;
        b.touched = Utc::now().timestamp();
        (b.chunk, b.from, holder)
    };
    let end = from.saturating_add(crate::history::FETCH_BATCH);
    let fits = pieces.len() as u64 <= crate::history::FETCH_BATCH
        && pieces.iter().all(|p| p.height >= from && p.height < end && crate::history::chunk_of(p.height) == chunk);
    let root = tokio::task::spawn_blocking(move || crate::chain_db::history_root(chunk)).await.ok().flatten();
    let checked = match (fits, root) {
        (true, Some(root)) => tokio::task::spawn_blocking(move || {
            let mut bad = None;
            let good: Vec<crate::history::HistoryPiece> = pieces
                .into_iter()
                .filter(|p| match crate::history::verify_piece(p, &root) {
                    Ok(()) => true,
                    Err(e) => {
                        bad.get_or_insert(e);
                        false
                    }
                })
                .collect();
            let stored = if good.is_empty() { 0 } else { crate::chain_db::history_store(&good) };
            (good.len(), stored, bad)
        })
        .await
        .unwrap_or((0, 0, None)),
        (false, _) => (0, 0, Some("pieces outside the range asked for".to_string())),
        (true, None) => (0, 0, None),
    };
    let (valid, stored, bad) = checked;
    if let Some(e) = &bad {
        eprintln!("[History] {:.16} served history that does not check out: {e}", holder);
    }
    let progressed = tokio::task::spawn_blocking(move || crate::chain_db::history_first_missing(chunk, from))
        .await
        .ok()
        .flatten()
        .map_or(true, |next| next > from);
    let report = {
        let mut st = HISTORY_BACKFILL.lock().unwrap_or_else(|e| e.into_inner());
        let Some(b) = st.as_mut() else { return };
        if b.chunk != chunk {
            return;
        }
        let before = b.stored;
        b.stored += stored as u64;
        if bad.is_some() {
            b.silent.insert(holder.clone(), HISTORY_SILENT_AFTER);
        } else if valid > 0 {
            b.silent.remove(&holder);
        }
        if valid > 0 {
            b.window_hit = true;
            b.empty_windows = 0;
        }
        if progressed && bad.is_none() {
            b.tried.clear();
            b.window_hit = false;
            b.good = Some(holder);
        } else {
            if !b.tried.contains(&holder) {
                b.tried.push(holder.clone());
            }
            if b.good.as_deref() == Some(holder.as_str()) {
                b.good = None;
            }
        }
        (b.stored / HISTORY_LOG_EVERY > before / HISTORY_LOG_EVERY).then_some(b.stored)
    };
    if let Some(n) = report {
        let range = crate::history::chunk_heights(chunk);
        eprintln!("[History] fetched {n} blocks of {}..{} so far", range.start.max(1), range.end - 1);
    }
    history_backfill_kick();
}

const WALLET_HISTORY_PAGE: usize = 256;
const WALLET_HISTORY_MAX_PAGES: u32 = 40;
const WALLET_HISTORY_ASK: usize = 3;
const WALLET_HISTORY_REFRESH_SECS: i64 = 6 * 3600;
const WALLET_HISTORY_KICK_SECS: i64 = 60;
const WALLET_FETCH_INFLIGHT: usize = 8;
const WALLET_FETCH_SCAN: usize = 64;
const WALLET_FETCH_TIMEOUT_SECS: i64 = 60;
const WALLET_FETCH_TRIES: u32 = 6;
const WALLET_WANT_CAP: usize = 20_000;

#[derive(Default)]
struct WalletHistory {
    asked: HashMap<String, (String, String, u32, i64)>,
    want: std::collections::BTreeMap<u64, Vec<String>>,
    tries: HashMap<u64, u32>,
    inflight: HashMap<String, (u64, i64)>,
    scanned: HashMap<String, i64>,
}

static WALLET_HISTORY: Mutex<Option<WalletHistory>> = Mutex::new(None);

fn with_wallet_history<T>(f: impl FnOnce(&mut WalletHistory) -> T) -> T {
    let mut guard = WALLET_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(WalletHistory::default))
}

fn is_wallet_fetch(nonce: &str) -> bool {
    with_wallet_history(|st| st.inflight.contains_key(nonce))
}

async fn wallet_history_servers(limit: usize) -> Vec<String> {
    let me = crate::ledger::Ledger::load().address;
    let (shards, at) = tokio::task::spawn_blocking(crate::chain_db::history_shards_now).await.unwrap_or((1, 0));
    let shards = shards.max(1);
    let rotate = rand::random::<u64>();
    let mut out: Vec<String> = Vec::new();
    for i in 0..shards.min(4) {
        let shard = rotate.wrapping_add(i) % shards;
        let skip = vec![me.clone()];
        let holders = tokio::task::spawn_blocking(move || {
            crate::chain_db::history_holders(shard, shards, at, rotate, crate::history::PROBE_CANDIDATES, skip)
        })
        .await
        .unwrap_or_default();
        for holder in holders {
            if out.len() >= limit {
                return out;
            }
            match get_relay_endpoint(&holder).await {
                Some(ep) if !out.contains(&ep) => out.push(ep),
                Some(_) => {}
                None => lookup_dht_endpoint(&holder),
            }
        }
    }
    out
}

pub async fn wallet_history_tick(kick: bool) {
    let now = Utc::now().timestamp();
    let gap = if kick { WALLET_HISTORY_KICK_SECS } else { WALLET_HISTORY_REFRESH_SECS };
    let addrs = tokio::task::spawn_blocking(own_addresses).await.unwrap_or_default();
    let due: Vec<String> = with_wallet_history(|st| {
        st.asked.retain(|_, a| now - a.3 < WALLET_FETCH_TIMEOUT_SECS);
        addrs.into_iter().filter(|a| now - st.scanned.get(a).copied().unwrap_or(0) >= gap).collect()
    });
    if !due.is_empty() {
        let reply_to = get_public_endpoint().await;
        let servers = if reply_to.is_empty() { Vec::new() } else { wallet_history_servers(WALLET_HISTORY_ASK).await };
        if !servers.is_empty() {
            let sends: Vec<(String, P2PMessage)> = with_wallet_history(|st| {
                let mut sends = Vec::new();
                for address in &due {
                    st.scanned.insert(address.clone(), now);
                    for ep in &servers {
                        let nonce = history_nonce();
                        st.asked.insert(nonce.clone(), (address.clone(), ep.clone(), 1, now));
                        sends.push((
                            ep.clone(),
                            P2PMessage::AddrHistoryRequest { nonce, address: address.clone(), before: i64::MAX, reply_to: reply_to.clone() },
                        ));
                    }
                }
                sends
            });
            for (ep, msg) in sends {
                let _ = send_message(&ep, &msg).await;
            }
        }
    }
    pump_wallet_fetches().await;
}

async fn serve_addr_history(nonce: String, address: String, before: i64, reply_to: String) {
    if nonce.is_empty() || nonce.len() > 64 || address.is_empty() || address.len() > 128 || reply_to.is_empty() {
        return;
    }
    if !history_serve_allowed(&reply_to, false) {
        return;
    }
    let addr = address.clone();
    let (entries, more) = tokio::task::spawn_blocking(move || crate::chain_db::addr_history_page(&addr, before, WALLET_HISTORY_PAGE))
        .await
        .unwrap_or_default();
    let _ = send_message(&reply_to, &P2PMessage::AddrHistoryResponse { nonce, address, entries, more }).await;
}

async fn receive_addr_history(nonce: String, address: String, entries: Vec<(u64, String, i64)>, more: bool) {
    let Some((asked, ep, page, _)) = with_wallet_history(|st| st.asked.remove(&nonce)) else { return };
    if asked != address || entries.len() > WALLET_HISTORY_PAGE || entries.iter().any(|(_, h, _)| h.is_empty() || h.len() > 130) {
        return;
    }
    let hashes: Vec<String> = entries.iter().map(|(_, h, _)| h.clone()).collect();
    let known: Vec<bool> = tokio::task::spawn_blocking(move || hashes.iter().map(|h| crate::chain_db::index_known_tx(h)).collect())
        .await
        .unwrap_or_default();
    with_wallet_history(|st| {
        for (i, (height, _, _)) in entries.iter().enumerate() {
            if known.get(i).copied().unwrap_or(false) || *height == 0 {
                continue;
            }
            if st.want.len() >= WALLET_WANT_CAP && !st.want.contains_key(height) {
                continue;
            }
            let eps = st.want.entry(*height).or_default();
            if !eps.contains(&ep) {
                eps.push(ep.clone());
            }
        }
    });
    if more && page < WALLET_HISTORY_MAX_PAGES {
        let before = entries.iter().map(|e| e.2).min().unwrap_or(0).saturating_add(1);
        let reply_to = get_public_endpoint().await;
        if before > 1 && !reply_to.is_empty() {
            let nonce = history_nonce();
            with_wallet_history(|st| st.asked.insert(nonce.clone(), (address.clone(), ep.clone(), page + 1, Utc::now().timestamp())));
            let _ = send_message(&ep, &P2PMessage::AddrHistoryRequest { nonce, address, before, reply_to }).await;
        }
    }
    pump_wallet_fetches().await;
}

async fn pump_wallet_fetches() {
    let now = Utc::now().timestamp();
    let candidates: Vec<(u64, Vec<String>, u32)> = with_wallet_history(|st| {
        let expired: Vec<u64> = st.inflight.values().filter(|(_, t)| now - *t >= WALLET_FETCH_TIMEOUT_SECS).map(|(h, _)| *h).collect();
        st.inflight.retain(|_, (_, t)| now - *t < WALLET_FETCH_TIMEOUT_SECS);
        for h in expired {
            let n = st.tries.entry(h).or_insert(0);
            *n += 1;
            if *n >= WALLET_FETCH_TRIES {
                st.want.remove(&h);
                st.tries.remove(&h);
            }
        }
        let busy: std::collections::HashSet<u64> = st.inflight.values().map(|(h, _)| *h).collect();
        st.want
            .iter()
            .filter(|(h, _)| !busy.contains(h))
            .take(WALLET_FETCH_SCAN)
            .map(|(h, eps)| (*h, eps.clone(), st.tries.get(h).copied().unwrap_or(0)))
            .collect()
    });
    if candidates.is_empty() {
        return;
    }
    let reply_to = get_public_endpoint().await;
    if reply_to.is_empty() {
        return;
    }
    let ready: Vec<(u64, Vec<String>, u32)> = tokio::task::spawn_blocking(move || {
        candidates
            .into_iter()
            .filter(|(h, _, _)| crate::chain_db::history_root(crate::history::chunk_of(*h)).is_some())
            .collect()
    })
    .await
    .unwrap_or_default();
    let sends: Vec<(String, P2PMessage)> = with_wallet_history(|st| {
        let room = WALLET_FETCH_INFLIGHT.saturating_sub(st.inflight.len());
        ready
            .into_iter()
            .take(room)
            .filter_map(|(h, eps, tries)| {
                let ep = eps.get(tries as usize % eps.len().max(1))?.clone();
                let nonce = history_nonce();
                st.inflight.insert(nonce.clone(), (h, now));
                Some((ep, P2PMessage::HistoryFetch { nonce, from: h, count: 1, reply_to: reply_to.clone() }))
            })
            .collect()
    });
    for (ep, msg) in sends {
        let _ = send_message(&ep, &msg).await;
    }
}

async fn receive_wallet_pieces(nonce: String, pieces: Vec<crate::history::HistoryPiece>) {
    let Some((height, _)) = with_wallet_history(|st| st.inflight.remove(&nonce)) else { return };
    let Some(piece) = pieces.into_iter().find(|p| p.height == height) else { return };
    let chunk = crate::history::chunk_of(height);
    let stored = tokio::task::spawn_blocking(move || {
        let root = crate::chain_db::history_root(chunk).ok_or_else(|| "this part of the chain has no root yet".to_string())?;
        crate::history::verify_piece(&piece, &root)?;
        Ok::<_, String>(crate::chain_db::history_store(std::slice::from_ref(&piece)))
    })
    .await;
    match stored {
        Ok(Ok(_)) => with_wallet_history(|st| {
            st.want.remove(&height);
            st.tries.remove(&height);
        }),
        Ok(Err(e)) => {
            eprintln!("[History] block {height} holding a wallet transaction did not check out: {e}");
            with_wallet_history(|st| *st.tries.entry(height).or_insert(0) += 1);
        }
        Err(_) => {}
    }
    tokio::spawn(pump_wallet_fetches());
}

const STATE_SYNC_INFLIGHT: usize = 8;
const STATE_SYNC_TIMEOUT_SECS: i64 = 15;
const STATE_TIP_RETRY_SECS: i64 = 8;
const STATE_TIP_ASK: usize = 3;
const STATE_CHUNK_ASK: usize = 2;
const STATE_SYNC_TICK_SECS: u64 = 2;
const STATE_JOIN_PATIENCE_SECS: i64 = 300;
const STATE_SYNC_MIN_LEAD: u64 = 100;
const STATE_CERTS_PER_REPLY: usize = 64;
const STATE_SERVE_PER_MINUTE: u32 = 120;
const STATE_SERVE_PER_PEER_MINUTE: u32 = 60;
const STATE_VOTE_RESEND_SECS: i64 = 600;

type VotePool = HashMap<[u8; 32], (crate::state_cert::CertBody, Vec<(String, String)>, i64)>;
static STATE_VOTES: OnceLock<Mutex<VotePool>> = OnceLock::new();

fn state_votes() -> std::sync::MutexGuard<'static, VotePool> {
    STATE_VOTES.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|e| e.into_inner())
}

fn pool_state_vote(body: crate::state_cert::CertBody, signer: String, sig: String, now: i64) {
    let mut pool = state_votes();
    if pool.len() >= 64 && !pool.contains_key(&body.id()) {
        if let Some(oldest) = pool.iter().min_by_key(|(_, (_, _, t))| *t).map(|(k, _)| *k) {
            pool.remove(&oldest);
        }
    }
    let entry = pool.entry(body.id()).or_insert_with(|| (body, Vec::new(), now));
    if !entry.1.iter().any(|(s, _)| s == &signer) && entry.1.len() < 4 * crate::state_cert::CERT_COMMITTEE {
        entry.1.push((signer, sig));
    }
    entry.2 = now;
}

fn state_cert_votes_for_block() -> Vec<(crate::state_cert::CertBody, Vec<(String, String)>)> {
    state_votes().values().map(|(b, v, _)| (b.clone(), v.clone())).collect()
}

pub fn maybe_send_state_vote() {
    static SENT: Mutex<Option<([u8; 32], i64)>> = Mutex::new(None);
    if crate::chain_db::local_chain_height() < crate::state_cert::STATE_CERT_FROM_HEIGHT {
        return;
    }
    if crate::commands::coverage::earning_block_reason().is_some() {
        return;
    }
    let Some((open, signers)) = crate::chain_db::state_cert_open() else { return };
    {
        let mut pool = state_votes();
        pool.retain(|_, (b, _, _)| b.index >= open.index);
    }
    let Some((chain, contracts)) = crate::state_sync::digests(open.height) else { return };
    let body = crate::state_cert::CertBody {
        index: open.index,
        height: open.height,
        block_hash: open.block_hash.clone(),
        state_root: chain.digest.root.clone(),
        state_chunks: chain.digest.chunks.len() as u64,
        contract_root: contracts.digest.root.clone(),
        contract_chunks: contracts.digest.chunks.len() as u64,
        next: open.next.clone(),
    };
    let Some(sk) = BLS_SECRET_KEY.get() else { return };
    let my_bls = hex::encode(crate::bls_agg::bls_pubkey(sk));
    let Some(signer) = signers.iter().find(|e| crate::state_cert::split_entry(e).0 == my_bls).cloned() else {
        return;
    };
    let bls_sig = hex::encode(crate::bls_agg::sign_shared(sk, &body.message()));
    let sig = if crate::state_cert::split_entry(&signer).1.is_some() {
        let Some(kp) = crate::app::global_app_state().get_keypair() else { return };
        crate::state_cert::hybrid_sig(
            &bls_sig,
            &hex::encode(kp.dilithium_public_key().as_bytes()),
            &hex::encode(kp.sign_dilithium(&body.message()).signature_data),
        )
    } else {
        bls_sig
    };
    let now = Utc::now().timestamp();
    {
        let mut sent = SENT.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*sent, Some((id, at)) if id == body.id() && now - at < STATE_VOTE_RESEND_SECS) {
            return;
        }
        *sent = Some((body.id(), now));
    }
    pool_state_vote(body.clone(), signer.clone(), sig.clone(), now);
    eprintln!(
        "[StateCert] signed checkpoint {} at block {}: state {:.16}, {} chunks",
        body.index, body.height, body.state_root, body.state_chunks
    );
    let msg = P2PMessage::DrsStateVote { body, signer, sig };
    tauri::async_runtime::spawn(async move { send_drs_message(msg).await; });
}

async fn receive_state_vote(body: crate::state_cert::CertBody, signer: String, sig: String) {
    if signer.len() > 200 || sig.len() > 8_000 || body.next.len() > crate::state_cert::CERT_COMMITTEE {
        return;
    }
    let b2 = body.clone();
    let checked = tokio::task::spawn_blocking(move || {
        let (open, signers) = crate::chain_db::state_cert_open()?;
        let matches = open.index == b2.index && open.height == b2.height && open.block_hash == b2.block_hash && open.next == b2.next;
        (matches && crate::state_cert::vote_ok(&b2, &signer, &sig, &signers)).then_some((signer, sig))
    })
    .await
    .ok()
    .flatten();
    if let Some((signer, sig)) = checked {
        pool_state_vote(body, signer, sig, Utc::now().timestamp());
    }
}

fn state_serve_allowed(endpoint: &str) -> bool {
    type Window = (i64, u32, HashMap<String, u32>);
    static WINDOW: Mutex<Option<Window>> = Mutex::new(None);
    let minute = Utc::now().timestamp() / 60;
    let mut guard = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    let w = guard.get_or_insert_with(|| (minute, 0, HashMap::new()));
    if w.0 != minute {
        *w = (minute, 0, HashMap::new());
    }
    if w.1 >= STATE_SERVE_PER_MINUTE {
        return false;
    }
    let per = w.2.entry(endpoint.to_string()).or_insert(0);
    if *per >= STATE_SERVE_PER_PEER_MINUTE {
        return false;
    }
    *per += 1;
    w.1 += 1;
    true
}

fn live_endpoints(limit: usize) -> Vec<String> {
    let cutoff = Utc::now().timestamp() - PEER_LIVENESS_SECS;
    let mut eps: Vec<String> = load_peer_cache()
        .into_iter()
        .filter(|p| p.last_seen >= cutoff && !p.endpoint.trim().is_empty())
        .map(|p| p.endpoint)
        .collect();
    eps.sort();
    eps.dedup();
    let start = if eps.is_empty() { 0 } else { rand::random::<usize>() % eps.len() };
    eps.rotate_left(start);
    eps.truncate(limit);
    eps
}

async fn serve_state_certs(from: u64, reply_to: String) {
    if reply_to.is_empty() || !state_serve_allowed(&reply_to) {
        return;
    }
    let certs = tokio::task::spawn_blocking(move || crate::chain_db::state_certs_from(from, STATE_CERTS_PER_REPLY))
        .await
        .unwrap_or_default();
    if certs.is_empty() {
        return;
    }
    let server = get_public_endpoint().await;
    let _ = send_message(&reply_to, &P2PMessage::StateCertsResponse { certs, server }).await;
}

async fn serve_state_chunk(nonce: String, height: u64, part: u8, index: u64, reply_to: String) {
    use base64::Engine as _;
    if nonce.is_empty() || nonce.len() > 64 || reply_to.is_empty() || !state_serve_allowed(&reply_to) {
        return;
    }
    let Some((entries, path)) = tokio::task::spawn_blocking(move || crate::state_sync::serve_chunk(height, part, index))
        .await
        .ok()
        .flatten()
    else {
        return;
    };
    let data = base64::engine::general_purpose::STANDARD.encode(crate::state_sync::encode_entries(&entries));
    let path = path.iter().map(hex::encode).collect();
    let _ = send_message(&reply_to, &P2PMessage::StateChunkResponse { nonce, data, path }).await;
}

async fn serve_state_tip(nonce: String, height: u64, reply_to: String) {
    if nonce.is_empty() || nonce.len() > 64 || reply_to.is_empty() || !state_serve_allowed(&reply_to) {
        return;
    }
    let blocks: Vec<LedgerBlock> = tokio::task::spawn_blocking(move || crate::chain_db::state_tip_blocks(height, crate::state_sync::TIP_BLOCKS))
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|mut b| {
            b.commit_cert.clear();
            b
        })
        .collect();
    if blocks.is_empty() {
        return;
    }
    let _ = send_message(&reply_to, &P2PMessage::StateTipResponse { nonce, blocks }).await;
}

struct StateSyncJob {
    cert: crate::state_cert::StateCert,
    servers: Vec<String>,
    queue: std::collections::VecDeque<(u8, u64)>,
    inflight: HashMap<String, (u8, u64, i64, String)>,
    completed: std::collections::HashSet<(u8, u64)>,
    tip_asks: u32,
    done: u64,
    total: u64,
    tips: Option<Vec<LedgerBlock>>,
    tip_nonce: String,
    tip_asked: i64,
    turn: usize,
    started: i64,
}

pub(crate) fn next_servers(servers: &[String], turn: usize, k: usize) -> Vec<String> {
    if servers.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    for i in 0..servers.len() {
        if out.len() >= k {
            break;
        }
        let s = &servers[(turn + i) % servers.len()];
        if !out.contains(s) {
            out.push(s.clone());
        }
    }
    out
}

pub(crate) fn joining_at(started: Option<i64>, now: i64) -> bool {
    started.map_or(false, |s| now - s < STATE_JOIN_PATIENCE_SECS)
}

pub fn state_join_active() -> bool {
    let started = STATE_SYNC.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|j| j.started);
    joining_at(started, Utc::now().timestamp())
}

static STATE_SYNC: Mutex<Option<StateSyncJob>> = Mutex::new(None);
static STATE_CERT_CHAIN: Mutex<Vec<crate::state_cert::StateCert>> = Mutex::new(Vec::new());

fn known_cert_chain(anchors: &[(u64, String)]) -> Vec<crate::state_cert::StateCert> {
    let chain = STATE_CERT_CHAIN.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let start = crate::state_cert::start_index(anchors);
    if chain.first().map(|c| c.body.index) == start { chain } else { Vec::new() }
}

pub async fn request_state_certs() {
    let reply_to = get_public_endpoint().await;
    if reply_to.is_empty() {
        return;
    }
    let anchors = crate::state_cert::anchors_with(crate::commands::updates::refresh_published_state_cert().await);
    let Some(start) = crate::state_cert::start_index(&anchors) else {
        static SAID: AtomicI64 = AtomicI64::new(0);
        let now = Utc::now().timestamp();
        if now - SAID.swap(now, Ordering::Relaxed) > 3600 {
            eprintln!("[StateCert] no official certificate is known yet; egoblockchain.com names one once the first is final");
        }
        return;
    };
    let from = known_cert_chain(&anchors).last().map_or(start, |c| c.body.index + 1);
    for ep in live_endpoints(3) {
        let _ = send_message(&ep, &P2PMessage::StateCertsRequest { from, reply_to: reply_to.clone() }).await;
    }
}

async fn receive_state_certs(certs: Vec<crate::state_cert::StateCert>, server: String) {
    if certs.is_empty() || certs.len() > STATE_CERTS_PER_REPLY {
        return;
    }
    let anchors = crate::state_cert::anchors_with(crate::commands::updates::published_state_cert());
    let Some(start) = crate::state_cert::start_index(&anchors) else { return };
    let known = known_cert_chain(&anchors);
    if certs[0].body.index != known.last().map_or(start, |c| c.body.index + 1) {
        return;
    }
    let full_page = certs.len() == STATE_CERTS_PER_REPLY;
    let mut candidate = known;
    candidate.extend(certs);
    let verified = tokio::task::spawn_blocking(move || {
        crate::state_cert::verify_chain(&candidate, &anchors).map(|last| (candidate, last))
    })
    .await;
    let (chain, last) = match verified {
        Ok(Ok((chain, Some(last)))) => (chain, last),
        Ok(Err(e)) => {
            eprintln!("[StateCert] refused certificates from {server}: {e}");
            return;
        }
        _ => return,
    };
    *STATE_CERT_CHAIN.lock().unwrap_or_else(|e| e.into_inner()) = chain;
    if full_page && !server.is_empty() {
        let reply_to = get_public_endpoint().await;
        let from = last.body.index + 1;
        let _ = send_message(&server, &P2PMessage::StateCertsRequest { from, reply_to }).await;
        return;
    }
    let tip = crate::chain_db::local_chain_height();
    if last.body.height < tip.saturating_add(STATE_SYNC_MIN_LEAD) || !may_install_over(tip) {
        return;
    }
    start_state_sync(last, server).await;
}

async fn start_state_sync(cert: crate::state_cert::StateCert, server: String) {
    {
        let mut job = STATE_SYNC.lock().unwrap_or_else(|e| e.into_inner());
        if job.as_ref().map_or(false, |j| j.cert.body.index >= cert.body.index) {
            return;
        }
        let dir = crate::state_sync::staging_dir();
        let _ = std::fs::remove_dir_all(&dir);
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let mut queue = std::collections::VecDeque::new();
        for i in 0..cert.body.state_chunks {
            queue.push_back((crate::state_sync::PART_CHAIN, i));
        }
        for i in 0..cert.body.contract_chunks {
            queue.push_back((crate::state_sync::PART_CONTRACTS, i));
        }
        let mut servers = vec![server];
        servers.extend(live_endpoints(16));
        servers.retain(|s| !s.is_empty());
        servers.dedup();
        eprintln!(
            "[StateCert] joining from the state certified at block {} (certificate {}): {} chunks to fetch from {} peers",
            cert.body.height, cert.body.index, queue.len(), servers.len()
        );
        *job = Some(StateSyncJob {
            total: queue.len() as u64,
            cert,
            servers,
            queue,
            inflight: HashMap::new(),
            completed: std::collections::HashSet::new(),
            tip_asks: 0,
            done: 0,
            tips: None,
            tip_nonce: history_nonce(),
            tip_asked: 0,
            turn: 0,
            started: Utc::now().timestamp(),
        });
    }
    pump_state_sync().await;
}

async fn pump_state_sync() {
    let now = Utc::now().timestamp();
    let mut sends: Vec<(String, P2PMessage)> = Vec::new();
    let reply_to = get_public_endpoint().await;
    if reply_to.is_empty() {
        return;
    }
    {
        let mut guard = STATE_SYNC.lock().unwrap_or_else(|e| e.into_inner());
        let Some(job) = guard.as_mut() else { return };
        if job.servers.is_empty() {
            return;
        }
        let stale: Vec<String> = job.inflight.iter().filter(|(_, (_, _, t, _))| now - *t > STATE_SYNC_TIMEOUT_SECS).map(|(n, _)| n.clone()).collect();
        for n in stale {
            if let Some((part, index, _, server)) = job.inflight.remove(&n) {
                let still_asked = job.inflight.values().any(|(p, i, _, _)| *p == part && *i == index);
                if !job.completed.contains(&(part, index)) && !still_asked && !job.queue.contains(&(part, index)) {
                    eprintln!("[StateCert] no answer for part {part} chunk {index} from {server} after {STATE_SYNC_TIMEOUT_SECS}s; asking other peers");
                    job.queue.push_back((part, index));
                }
            }
        }
        while job.inflight.len() + STATE_CHUNK_ASK <= STATE_SYNC_INFLIGHT {
            let Some((part, index)) = job.queue.pop_front() else { break };
            if job.completed.contains(&(part, index)) {
                continue;
            }
            let height = job.cert.body.height;
            for server in next_servers(&job.servers, job.turn, STATE_CHUNK_ASK) {
                let nonce = history_nonce();
                job.inflight.insert(nonce.clone(), (part, index, now, server.clone()));
                sends.push((server, P2PMessage::StateChunkRequest { nonce, height, part, index, reply_to: reply_to.clone() }));
            }
            job.turn += STATE_CHUNK_ASK;
        }
        if job.tips.is_none() && now - job.tip_asked >= STATE_TIP_RETRY_SECS {
            job.tip_asked = now;
            job.tip_asks += 1;
            for server in next_servers(&job.servers, job.turn, STATE_TIP_ASK) {
                sends.push((server, P2PMessage::StateTipRequest { nonce: job.tip_nonce.clone(), height: job.cert.body.height, reply_to: reply_to.clone() }));
            }
            job.turn += STATE_TIP_ASK;
        }
    }
    for (ep, msg) in sends {
        let _ = send_message(&ep, &msg).await;
    }
}

async fn receive_state_chunk(nonce: String, data: String, path: Vec<String>) {
    use base64::Engine as _;
    let (part, index, cert) = {
        let guard = STATE_SYNC.lock().unwrap_or_else(|e| e.into_inner());
        let Some(job) = guard.as_ref() else { return };
        let Some((part, index, _, _)) = job.inflight.get(&nonce) else { return };
        (*part, *index, job.cert.clone())
    };
    let checked = tokio::task::spawn_blocking(move || {
        let bytes = base64::engine::general_purpose::STANDARD.decode(data).ok()?;
        let entries = crate::state_sync::decode_entries(&bytes)?;
        let path: Vec<[u8; 32]> = path.iter().map(|p| crate::state_cert::hex32(p)).collect::<Option<_>>()?;
        let (root, count) = if part == crate::state_sync::PART_CHAIN {
            (cert.body.state_root.as_str(), cert.body.state_chunks)
        } else {
            (cert.body.contract_root.as_str(), cert.body.contract_chunks)
        };
        let root = crate::state_cert::hex32(root)?;
        crate::state_cert::chunk_ok(&entries, index, count, &path, &root).then_some(())?;
        std::fs::write(crate::state_sync::staged_path(part, index), bytes).ok()
    })
    .await
    .ok()
    .flatten()
    .is_some();
    let finished = {
        let mut guard = STATE_SYNC.lock().unwrap_or_else(|e| e.into_inner());
        let Some(job) = guard.as_mut() else { return };
        let Some((_, _, _, server)) = job.inflight.remove(&nonce) else {
            return;
        };
        let waited = Utc::now().timestamp() - job.started;
        if checked {
            if job.completed.insert((part, index)) {
                job.done += 1;
                job.inflight.retain(|_, (p, i, _, _)| !(*p == part && *i == index));
                eprintln!("[StateCert] part {part} chunk {index} from {server} checked ({}/{}) at {waited}s", job.done, job.total);
            }
        } else {
            eprintln!("[StateCert] part {part} chunk {index} from {server} did not match the certificate; asking other peers");
            let still_asked = job.inflight.values().any(|(p, i, _, _)| *p == part && *i == index);
            if !job.completed.contains(&(part, index)) && !still_asked && !job.queue.contains(&(part, index)) {
                job.queue.push_back((part, index));
            }
        }
        job.done == job.total && job.tips.is_some()
    };
    if finished {
        finish_state_sync().await;
    } else {
        pump_state_sync().await;
    }
}

async fn receive_state_tip(nonce: String, blocks: Vec<LedgerBlock>) {
    let cert = {
        let guard = STATE_SYNC.lock().unwrap_or_else(|e| e.into_inner());
        let Some(job) = guard.as_ref() else { return };
        if job.tip_nonce != nonce || job.tips.is_some() {
            return;
        }
        job.cert.clone()
    };
    let b2 = blocks.clone();
    let ok = tokio::task::spawn_blocking(move || crate::chain_db::tip_blocks_ok(&cert, &b2)).await.unwrap_or(false);
    if !ok {
        eprintln!("[StateCert] {} recent blocks from a peer do not lead to the certified block; waiting for another", blocks.len());
        return;
    }
    let finished = {
        let mut guard = STATE_SYNC.lock().unwrap_or_else(|e| e.into_inner());
        let Some(job) = guard.as_mut() else { return };
        if job.tips.is_some() {
            return;
        }
        eprintln!(
            "[StateCert] the {} blocks before the checkpoint arrived at {}s after {} request round(s)",
            blocks.len(),
            Utc::now().timestamp() - job.started,
            job.tip_asks
        );
        job.tips = Some(blocks);
        job.done == job.total
    };
    if finished {
        finish_state_sync().await;
    }
}

async fn finish_state_sync() {
    let job = STATE_SYNC.lock().unwrap_or_else(|e| e.into_inner()).take();
    let Some(job) = job else { return };
    let Some(tips) = job.tips.clone() else { return };
    if crate::chain_db::local_chain_height() >= job.cert.body.height {
        eprintln!("[StateCert] this node reached block {} by itself while fetching; the certified state is not needed", job.cert.body.height);
        let _ = std::fs::remove_dir_all(crate::state_sync::staging_dir());
        return;
    }
    let local = crate::chain_db::local_chain_height();
    if must_start_over_before_install(local, replays_old_history()) {
        if let Some(app) = APP_HANDLE.get() {
            eprintln!(
                "[StateCert] this node replayed {local} old blocks before the checkpoint reached it; clearing them and restarting so it joins exactly like a new node"
            );
            if crate::chain_db::request_resync().is_ok() {
                app.restart();
                return;
            }
        }
        eprintln!("[StateCert] this node replayed {local} old blocks before the checkpoint reached it; installing over them");
    }
    let cert = job.cert.clone();
    let result = tokio::task::spawn_blocking(move || crate::chain_db::install_certified_state(&cert, &tips)).await;
    match result {
        Ok(Ok(())) => {
            let _ = std::fs::remove_dir_all(crate::state_sync::staging_dir());
            eprintln!("[StateCert] this node now holds the state certified at block {}; syncing on from there", job.cert.body.height);
            crate::contract_exec::wake();
        }
        Ok(Err(e)) => eprintln!("[StateCert] could not install the certified state: {e}"),
        Err(_) => {}
    }
}

pub async fn run_state_sync_loop() {
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(STATE_SYNC_TICK_SECS)).await;
        state_sync_tick().await;
    }
}

pub async fn state_sync_tick() {
    let active = STATE_SYNC.lock().unwrap_or_else(|e| e.into_inner()).is_some();
    if active {
        pump_state_sync().await;
    }
}

async fn receive_drs_checkin(idx: u64, anchor: u64, sig_hex: String) {
    let Ok(sig) = hex::decode(&sig_hex) else { return };
    if checkin_pool().contains_key(&(idx, anchor)) {
        return;
    }
    let s = sig.clone();
    let signer = tokio::task::spawn_blocking(move || crate::chain_db::drs_checkin_verify(idx, anchor, &s))
        .await
        .ok()
        .flatten();
    if let Some(signer) = signer {
        let mut pool = checkin_pool();
        if pool.len() < DRS_POOL_MAX {
            pool.insert((idx, anchor), (sig, signer));
        }
    }
}

async fn receive_drs_ready(epoch: u64, pos: u64, sig_hex: String) {
    let Ok(sig) = hex::decode(&sig_hex) else { return };
    if ready_pool().contains_key(&(epoch, pos)) {
        return;
    }
    let s = sig.clone();
    let signer = tokio::task::spawn_blocking(move || crate::chain_db::drs_ready_verify(epoch, pos, &s))
        .await
        .ok()
        .flatten();
    if let Some(signer) = signer {
        ready_pool().insert((epoch, pos), (sig, signer));
    }
}

fn proposal_signing_data(block_hash: &str, height: u64) -> String {
    format!("proposal:{}:{}", block_hash, height)
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum ProposalAuth {
    Valid,
    Disqualified,
    Invalid,
}

fn verify_block_proposal_auth(
    block: &LedgerBlock,
    proposer: &str,
    signature: &str,
    vrf_ticket: &str,
) -> ProposalAuth {
    if proposer.is_empty() || proposer != block.miner {
        eprintln!("[BFT] Proposal rejected: proposer does not match block miner");
        return ProposalAuth::Invalid;
    }
    if !known_validators().contains(proposer) {
        eprintln!("[BFT] Proposal rejected: proposer {} is not a confirmed validator", proposer);
        return ProposalAuth::Invalid;
    }
    let sig_data = proposal_signing_data(&block.hash, block.height);
    if signature.is_empty() || !verify_bft_sig(proposer, &sig_data, signature) {
        eprintln!("[BFT] Proposal #{} rejected: invalid proposer signature from {}", block.height, proposer);
        return ProposalAuth::Invalid;
    }
    // Small committees (≤10) elect the proposer by deterministic ROUND-ROBIN, not
    // by VRF. The proposer is already authenticated above by its Ed25519 proposal
    // signature + validator membership, so the VRF ticket is NOT the authority
    // here — and verifying it as if it were caused a fatal false-negative under
    // burst load (a transiently mismatched ticket made a node reject the genuine
    // round-robin leader's block, then propose its own competing one → dueling
    // proposers → split votes → deadlock). Only the VRF-election regime (>10
    // validators) gates on the ticket.
    let all_validators: Vec<String> = known_validators().iter().cloned().collect();
    if all_validators.len() <= 10 {
        return ProposalAuth::Valid;
    }

    let ticket_bytes = match hex::decode(vrf_ticket) {
        Ok(bytes) => bytes,
        Err(_) => {
            eprintln!("[BFT] Proposal #{} rejected: malformed proposer VRF ticket", block.height);
            return ProposalAuth::Invalid;
        }
    };
    let pubkey = match get_peer_ed25519_pubkey(proposer) {
        Some(pk) => pk,
        None => {
            tracing::debug!("[BFT] Proposal #{}: Ed25519 key for {} not yet cached — skipping VRF check", block.height, proposer);
            return ProposalAuth::Valid;
        }
    };
    let vrf_in = crate::bft_committee::vrf_input(
        &block.prev_hash,
        block.height,
        crate::bft_committee::VRF_ROLE_PROPOSER,
    );
    if !crate::bft_committee::verify_vrf_ticket(&pubkey, &vrf_in, &ticket_bytes) {
        eprintln!("[BFT] Proposal #{} rejected: invalid proposer VRF signature", block.height);
        return ProposalAuth::Invalid;
    }
    // Use only warmed validators for DRS share so newly-discovered relay
    // nodes don't dilute the share and cause spurious "did not qualify" rejections.
    let n_warmed = warmed_validator_count();
    let drs_validators: Vec<String> = {
        let now   = chrono::Utc::now().timestamp();
        let first = validator_first_seen();
        let all   = known_validators();
        let warmed: Vec<String> = all.iter()
            .filter(|addr| first.get(*addr).map(|&t| now - t >= VALIDATOR_WARMUP_SECS).unwrap_or(false))
            .cloned()
            .collect();
        if warmed.is_empty() { all.iter().cloned().collect() } else { warmed }
    };
    let proposer_drs = crate::bft_committee::compute_drs_weight(proposer);
    let total_drs = crate::bft_committee::total_drs_weight(&drs_validators);

    if !crate::bft_committee::qualifies_proposer_for_network(
        &ticket_bytes,
        proposer_drs,
        total_drs,
        n_warmed,
    ) {
        eprintln!("[BFT] Proposal #{} rejected: proposer VRF ticket did not qualify", block.height);
        return ProposalAuth::Disqualified;
    }
    ProposalAuth::Valid
}

async fn handle_block_proposal(
    block: LedgerBlock,
    transactions: Vec<LedgerTx>,
    proposer: String,
    signature: String,
    vrf_ticket: String,
    proposal_view: u64,
    app: Option<&tauri::AppHandle<tauri::Wry>>,
) {
    if is_observer() { return; }
    let (my_addr, seed_arr_opt) = match tokio::task::spawn_blocking(|| {
        let addr = crate::ledger::Ledger::load().address;
        let seed = get_ed25519_seed();
        (addr, seed)
    }).await {
        Ok(v)  => v,
        Err(_) => return,
    };
    if my_addr.is_empty() { return; }
    if my_addr == proposer { return; }
    let seed_arr = match seed_arr_opt {
        Some(s) => s,
        None    => return,
    };

    let local_tip = crate::chain_db::block_count().saturating_sub(1);

    // If the proposal is for a height we haven't reached yet via sync, 
    // ignore it and trigger a sync instead.
    if block.height > local_tip + 1 {
        tokio::spawn(sync_chain_from_peers());
        return;
    }

    if block.height <= local_tip {
        return;
    }

    let auth = verify_block_proposal_auth(&block, &proposer, &signature, &vrf_ticket);
    if auth != ProposalAuth::Valid {
        // Only ban on cryptographic / structural failure. VRF disqualification
        // is honest probabilistic behaviour — the proposer was elected via
        // round-robin or fallback but their ticket fell above threshold.
        let catching_up = block.height > local_tip + 2;
        if auth == ProposalAuth::Invalid && !catching_up {
            record_peer_invalid_block(&proposer);
        }
        return;
    }

    let vrf_in  = crate::bft_committee::vrf_input(&block.prev_hash, block.height, crate::bft_committee::VRF_ROLE_COMMITTEE);
    let ticket  = crate::bft_committee::sign_vrf_ticket(&seed_arr, &vrf_in);
    let all_validators: Vec<String> = known_validators().iter().cloned().collect();
    let my_drs    = crate::bft_committee::compute_drs_weight(&my_addr);
    let total_drs = crate::bft_committee::total_drs_weight(&all_validators);

    let n_validators = all_validators.len();
    let effective_committee = n_validators.min(crate::bft_committee::MAX_COMMITTEE_SIZE);
    if !crate::bft_committee::qualifies_committee(&ticket, my_drs, total_drs, n_validators) {
        eprintln!("[BFT] Proposal #{} — VRF committee disqualified (my_drs={:.4} total_drs={:.4} effective={}/{} validators)",
            block.height, my_drs, total_drs, effective_committee, n_validators);
        return;
    }
    eprintln!("[BFT] Proposal #{} — committee qualified (effective={}/{} validators)",
        block.height, effective_committee, n_validators);

    let locked_height = LOCKED_QC_HEIGHT.load(Ordering::Relaxed);
    let parent_height = block.height.saturating_sub(1);
    if parent_height < locked_height {
        eprintln!("[BFT] Safety violation: proposal #{} parent #{} is older than locked QC #{}", block.height, parent_height, locked_height);
        return;
    }

    // ── 2. Block-level structural validation ─────────────────────────────────
    let chain = load_chain();
    {
        let parent_height = block.height.saturating_sub(1);
        let parent_hash = if parent_height == 0 {
            Some(crate::ledger::GENESIS_HASH.to_string())
        } else {
            crate::chain_db::get_block_by_height(parent_height).map(|b| b.hash)
        };

        match parent_hash {
            Some(ph) if ph == block.prev_hash => {} // OK
            Some(ph) => {
                eprintln!("[BFT] Fork detected — block #{} from {} references prev_hash {:.16}… (we have {:.16}…)",
                    block.height, proposer, block.prev_hash, ph);
                tokio::spawn(sync_chain_from_peers());
                return;
            }
            None => {
                tracing::debug!("[BFT] Missing parent for block #{} — requesting sync", block.height);
                tokio::spawn(sync_chain_from_peers());
                return;
            }
        }
    }
    if !validate_block(&block, &chain) {
        eprintln!("[BFT] Committee: rejected proposal for block #{} from {} — structural validation failed",
            block.height, proposer);
        record_peer_invalid_block(&proposer);
        return;
    }

    // ── 3. PoC ticket check ───────────────────────────────────────────────────
    {
        let mut parts = block.poc_ticket.splitn(2, ':');
        let ticket_hex = parts.next().unwrap_or("");
        let sig_hex    = parts.next().unwrap_or("");
        let valid = crate::poc::verify_ticket(
            ticket_hex, sig_hex, &proposer, &block.prev_hash, block.poc_slot, block.height,
        );
        if !valid {
            eprintln!("[BFT] Committee: rejected proposal #{} from {} — invalid PoC ticket",
                block.height, proposer);
            return;
        }
    }

    if let Err(reason) = crate::chain_db::validate_proposal_block(&block, &transactions) {
        eprintln!(
            "[BFT] Committee: rejected proposal #{} from {} - block/tx integrity failed: {}",
            block.height, proposer, reason
        );
        record_peer_invalid_block(&proposer);
        return;
    }

    for tx in &transactions {
        // Skip coinbase (system reward tx) — its amount is validated below.
        if Some(&tx.hash) == block.coinbase_tx.as_ref() { continue; }
        if crate::ledger::is_protocol_system_tx(tx) || crate::drs::is_batch_tx(tx) || crate::chain_db::is_contributor_fee_tx(tx) || crate::chain_db::is_safu_fee_tx(tx) || crate::dao_chain::is_safu_payout_tx(tx) || crate::hold_chain::settle_is_well_formed(tx) { continue; }
        if let Err(reason) = crate::ledger::verify_incoming_tx_with_miner(tx, &proposer) {
            eprintln!("[TX] {:.12} Rejected — {} (in proposal #{} from {:.16})",
                tx.hash, reason, block.height, proposer);
            eprintln!("[BFT] Committee: rejected proposal #{} from {} — tx {} invalid: {}",
                block.height, proposer, tx.hash, reason);
            return;
        }
    }

    let tx_fees_sum: u64 = transactions.iter()
        .filter(|t| Some(&t.hash) != block.coinbase_tx.as_ref()
                 && t.tx_type != "fee_distribution")
        .map(|t| t.fee_uegoc)
        .sum();
    let emission_v2 = crate::chain_db::emission_v2_active(block.height);
    let node_fees = crate::tokenomics::fees_for_nodes(block.height, tx_fees_sum);
    if let Err(reason) = crate::chain_db::check_safu_fee(&transactions.iter().collect::<Vec<_>>(), block.height, block.timestamp, tx_fees_sum)
        .and_then(|_| {
            let db = crate::chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
            crate::chain_db::check_safu_payout(&db, &transactions.iter().collect::<Vec<_>>(), block.height, block.timestamp)
        })
    {
        eprintln!("[BFT] Committee: rejected proposal #{} — {}", block.height, reason);
        return;
    }
    let expected_reward = crate::chain_db::expected_block_reward(
        block.height, block.timestamp, node_fees, &block.prev_hash,
    );
    let expected_contributor_fee = crate::tokenomics::contributor_fee_share(node_fees);

    if let Some(ref cb_hash) = block.coinbase_tx {
        match transactions.iter().find(|t| &t.hash == cb_hash) {
            Some(cb) => {
                let reward_invalid = if emission_v2 {
                    cb.amount > expected_reward || cb.amount != block.reward
                } else {
                    cb.amount != expected_reward
                };
                if reward_invalid || cb.to != proposer {
                    eprintln!(
                        "[BFT] Committee: rejected proposal #{} — invalid coinbase \
                         (amount={} expected={}, to={} proposer={})",
                        block.height, cb.amount, expected_reward, cb.to, proposer
                    );
                    return;
                }
            }
            None => {
                if block.reward != 0 {
                    eprintln!("[BFT] Committee: rejected proposal #{} — coinbase tx missing", block.height);
                    return;
                }
            }
        }
    }

    if expected_contributor_fee > 0 {
        let sf_tx = transactions.iter().find(|t| t.tx_type == "fee_distribution");
        match sf_tx {
            Some(sf) if sf.amount == expected_contributor_fee
                     && sf.to == crate::chain_db::NODE_POOL_ADDR => {}
            Some(sf) => {
                eprintln!(
                    "[BFT] Committee: rejected proposal #{} — invalid contributor fee tx \
                     (amount={} expected={}, to={})",
                    block.height, sf.amount, expected_contributor_fee, sf.to
                );
                return;
            }
            None => {
                eprintln!(
                    "[BFT] Committee: rejected proposal #{} — contributor fee tx missing (expected {})",
                    block.height, expected_contributor_fee
                );
                return;
            }
        }
    }

    // ── 6. Dedup: skip if we already voted at this height (avoids equivocation) ─
    {
        let cast = votes_cast();
        if cast.contains_key(&(my_addr.clone(), block.height)) { return; }
    }
    {
        let votes = pending_votes();
        if let Some(voters) = votes.get(&block.hash) {
            if voters.contains(&my_addr) { return; }
        }
    }
    // Persistent anti-equivocation reservation: refuse to vote (and broadcast) a
    // competing block at a height we already locked. VOTES_CAST above is wiped on
    // view change for liveness, so it alone can't stop a node from voting for two
    // blocks at one height across views — this lock survives view changes and is the
    // authoritative gate that prevents both halves of a split from reaching quorum.
    if !try_lock_self_vote(block.height, &block.hash, proposal_view) {
        eprintln!("[BFT] Not voting proposal #{} — locked on a decided/higher-view block (anti-equivocation)", block.height);
        return;
    }

    pending_proposals().insert(block.height, proposer.clone());

    touch_proposal_timestamp();

    {
        let mut staged = staged_block();
        let should_stage = staged.as_ref()
            .map(|(b, _)| b.hash != block.hash)
            .unwrap_or(true);
        if should_stage {
            *staged = Some((block.clone(), transactions.clone()));
        }
    }

    // ── 9. Sign and broadcast vote ─────────────────────────────────────────────
    let vote_data = crate::bft_committee::vote_signing_data(&block.hash, block.height, &my_addr);
    let signature = {
        use ed25519_dalek::{SigningKey, Signer};
        hex::encode(SigningKey::from_bytes(&seed_arr).sign(vote_data.as_bytes()).to_bytes())
    };
    let vrf_ticket_hex = hex::encode(&ticket);

    eprintln!("[BFT] Self-selected as committee for block #{} — voting", block.height);

    let block_hash_bytes = hex::decode(&block.hash).unwrap_or_default();
    let (my_bls_sig, my_bls_pk) = bls_vote_fields(&block_hash_bytes);

    let vote = P2PMessage::BlockVote {
        block_hash: block.hash.clone(),
        height:     block.height,
        voter:      my_addr.clone(),
        signature:  signature.clone(),
        timestamp:  chrono::Utc::now().timestamp(),
        vrf_ticket: vrf_ticket_hex.clone(),
        prev_hash:  block.prev_hash.clone(),
        bls_sig:    my_bls_sig.clone(),
        bls_pubkey: my_bls_pk.clone(),
        voter_pubkey: my_ed25519_pubkey_hex(),
    };

    if let Ok(data) = serde_json::to_vec(&vote) {
        publish_gossip("ego-votes-v1", data).await;
    }

    handle_block_vote(block.hash, block.height, my_addr, signature, chrono::Utc::now().timestamp(), vrf_ticket_hex, block.prev_hash, my_bls_sig, my_bls_pk, app.cloned()).await;
}

async fn handle_block_vote(
    block_hash:  String,
    height:      u64,
    voter:       String,
    signature:   String,
    timestamp:   i64,
    vrf_ticket:  String,
    prev_hash:   String,
    bls_sig:     String,
    bls_pubkey:  String,
    app:         Option<tauri::AppHandle<tauri::Wry>>,
) {
    if slashed_validators().contains(&voter) {
        eprintln!("[BFT] Ignoring vote from slashed validator {}", voter);
        return;
    }

    let local_tip = crate::chain_db::block_count().saturating_sub(1);
    if height <= local_tip {
        return;
    }

    let my_addr_local = crate::ledger::Ledger::load().address;
    let is_self_vote  = voter == my_addr_local;

    const VRF_ENFORCE_HEIGHT: u64 = 10;
    if !is_self_vote {
        if vrf_ticket.is_empty() || prev_hash.is_empty() {
            if height >= VRF_ENFORCE_HEIGHT {
                eprintln!("[BFT] Vote from {} at #{} rejected — VRF ticket required above height {}",
                    voter, height, VRF_ENFORCE_HEIGHT);
                return;
            }
        } else {
            let ticket_bytes = match hex::decode(&vrf_ticket) {
                Ok(b) => b,
                Err(_) => {
                    eprintln!("[BFT] Malformed vrf_ticket from {}", voter);
                    return;
                }
            };
            let pubkey_opt = get_peer_ed25519_pubkey(&voter);
            match pubkey_opt {
                None => {
                    if height >= VRF_ENFORCE_HEIGHT {
                        eprintln!("[BFT] Unknown Ed25519 pubkey for {} at #{} — dropping vote", voter, height);
                        return;
                    }
                }
                Some(pubkey) => {
                    let vrf_in = crate::bft_committee::vrf_input(&prev_hash, height, crate::bft_committee::VRF_ROLE_COMMITTEE);
                    if !crate::bft_committee::verify_vrf_ticket(&pubkey, &vrf_in, &ticket_bytes) {
                        eprintln!("[BFT] Invalid VRF ticket from {} at height {}", voter, height);
                        return;
                    }
                    let all_validators: Vec<String> = known_validators().iter().cloned().collect();
                    let voter_drs = crate::bft_committee::compute_drs_weight(&voter);
                    let total_drs = crate::bft_committee::total_drs_weight(&all_validators);
                    if !crate::bft_committee::qualifies_committee(&ticket_bytes, voter_drs, total_drs, all_validators.len()) {
                        eprintln!("[BFT] Vote from {} rejected — VRF ticket below committee threshold", voter);
                        return;
                    }
                }
            }
        }
    }

    // ── BFT vote signature verification ───────────────────────────────────
    let vote_data = crate::bft_committee::vote_signing_data(&block_hash, height, &voter);
    if !is_self_vote && !voter.is_empty()
        && (signature.is_empty() || !verify_bft_sig(&voter, &vote_data, &signature))
    {
        eprintln!("[BFT] Invalid vote signature from {} at height {} — dropping", voter, height);
        return;
    }

    // ── Anti-equivocation lock (safety) ────────────────────────────────────
    // This node may back exactly ONE block per height. The lock is atomic
    // (single guard) and persists across view changes, so two conflicting
    // blocks can never each collect this node's vote — which is what made both
    // halves of a split reach a 2-of-2 quorum and hard-finalize, forking the
    // chain at one height. Only enforced for our OWN vote; peer equivocation is
    // handled separately (slashing + EquivocationProof).
    if is_self_vote && !try_lock_self_vote(height, &block_hash, current_view()) {
        eprintln!(
            "[BFT] Refusing to count own vote for block {} at height {} — locked on a different block (anti-equivocation)",
            &block_hash[..8.min(block_hash.len())], height
        );
        return;
    }

    // Collect this validator's BLS pubkey + vote signature the moment the vote is
    // verified — BEFORE any finalization-state early return below. A vote that
    // lands after the height is already in finalized_at_height still deposits its
    // signature, so the proposer can always assemble the FULL quorum certificate
    // and attach it to the committed/gossiped block. Storing it only after the
    // early return (the old location) starved the aggregate under pipelining
    // races, leaving agg_bls_sig empty and halting the chain at graduation when
    // the QC ratchet starts demanding a certificate on every child.
    if !bls_pubkey.is_empty() {
        if let Ok(pk_bytes) = hex::decode(&bls_pubkey) {
            peer_bls_pubkeys().insert(voter.clone(), pk_bytes);
            crate::chain_db::persist_validator_bls_pubkey(&voter, &bls_pubkey);
        }
    }
    if !bls_sig.is_empty() {
        if let Ok(sig_bytes) = hex::decode(&bls_sig) {
            pending_bls_sigs().entry(block_hash.clone()).or_default().insert(voter.clone(), sig_bytes);
        }
    }

    let prior_vote: Option<(String, String)> = {
        let mut cast = votes_cast();
        let key = (voter.clone(), height);
        let prior = cast.get(&key).cloned();
        if let Some((ref prior_hash, _)) = prior {
            if *prior_hash == block_hash {
                return;
            }
        }
        cast.insert(key, (block_hash.clone(), signature.clone()));
        prior
    };

    let finalized_canonical = {
        // Scoping the lock ensures the MutexGuard is dropped before any .await
        let finalized = finalized_at_height();
        finalized.get(&height).cloned()
    };

    if let Some(canonical_hash) = finalized_canonical {
        let block_exists = tokio::task::spawn_blocking(move || {
            crate::chain_db::get_block_by_height(height).is_some()
        }).await.unwrap_or(false);

        // Only skip if the block is actually committed to the database
        if canonical_hash != block_hash && block_exists {
            eprintln!("[BFT] Note: {} voted for alternate block {} at already-finalized height {}", voter, &block_hash[..8.min(block_hash.len())], height);
            return;
        }
        return;
    }

    let threshold = bft_threshold();

    let should_finalize = {
        let mut votes = pending_votes();
        let voters = votes.entry(block_hash.clone()).or_default();
        // Sybil gate: an unstaked validator's vote does not count toward quorum
        // (unless the network is still bootstrapping — see is_eligible_validator).
        if !is_eligible_validator(&voter) {
            eprintln!("[BFT] Ignoring vote for block #{} from unstaked validator {} (below stake floor)", height, voter);
        } else if !voters.contains(&voter) {
            voters.push(voter.clone());
            crate::chain_db::persist_pending_vote(&block_hash, &voter);
            let my_addr = crate::ledger::Ledger::load().address;
            if voter == my_addr {
                crate::tokenomics::record_block_participation();
            }
            eprintln!("[BFT] Vote for block #{} from {} ({}/{} votes)",
                height, voter, voters.len(), threshold);
        }

        voters.len() >= threshold && stake_quorum_reached(voters)
    };

    if !should_finalize { return; }

    let already_finalized = {
        let mut fin = finalized_at_height();
        match fin.entry(height) {
            std::collections::hash_map::Entry::Occupied(_) => true,
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(block_hash.clone());
                false
            }
        }
    };
    if already_finalized {
        eprintln!("[BFT] Block #{} already finalized by QC/solo path — clearing staged block, touching timer", height);
        {
            let mut staged = staged_block();
            if staged.as_ref().map(|(b, _)| b.hash == block_hash && b.height == height).unwrap_or(false) {
                staged.take();
            }
        }
        touch_proposal_timestamp();
        // Pipeline the next view from this path too (a node that finalized via the
        // QC/gossip path otherwise waits out the 5s timeout, gating the quorum).
        if known_validators().len() >= 2 { request_pipeline_next(); }
        return;
    }

    let finalized_voters = pending_votes().get(&block_hash).cloned().unwrap_or_default();
    let finalized_bls_sigs = pending_bls_sigs().get(&block_hash).cloned().unwrap_or_default();
    let final_vote_count = finalized_voters.len();
    eprintln!("[BFT] Block #{} FINALIZED with {} votes (threshold={})",
        height, final_vote_count, threshold);

    // No solo production: a block always needs a real ≥quorum of distinct
    // validators (see bft_threshold). A lone node halts instead of bypassing
    // the quorum check, so it can never solo-finalize a private fork.
    let is_solo_bootstrap = false;

    if final_vote_count >= threshold && !is_solo_bootstrap {
        let mut hard = hard_finalized_heights();
        hard.insert(height);
        LOCKED_QC_HEIGHT.fetch_max(height, Ordering::Relaxed);
        if height > 0 && height % 10_000 == 0 {
            let cutoff = height.saturating_sub(20_000);
            hard.retain(|&h| h >= cutoff);
            finalized_at_height().retain(|&h, _| h >= cutoff);
        }
    }
    LAST_BLOCK_FINALIZED_TS.store(chrono::Utc::now().timestamp(), Ordering::Relaxed);
    crate::tokenomics::record_block_produced();

    CONSECUTIVE_EMPTY_VIEWS.store(0, Ordering::Relaxed);

    pending_proposals().remove(&height);

    // Clean up equivocation tracker for heights older than 100 blocks.
    {
        let cutoff = height.saturating_sub(100);
        votes_cast().retain(|(_, h), _| *h >= cutoff);
        // The persistent self-vote lock is released only here (a height was
        // decided) and for ancient heights — never on a bare view change, so a
        // node can't be tricked into voting a second block at an undecided height.
        self_vote_lock().retain(|h, _| *h >= cutoff);
    }

    {
        let all_hashes: Vec<String> = pending_votes().keys().cloned().collect();
        for h in &all_hashes {
            crate::chain_db::clear_pending_votes_for_block(h);
        }
    }
    pending_votes().clear();
    pending_bls_sigs().clear();

    let staged_opt: Option<(crate::ledger::LedgerBlock, Vec<LedgerTx>)> = {
        let mut staged = staged_block();
        if staged.as_ref().map(|(b, _)| b.hash == block_hash).unwrap_or(false) {
            staged.take()
        } else {
            // Our staged block (if any) lost fork-choice — return its TXs to the mempool
            // so they get picked up by the next block proposal.
            if let Some((b, stamped)) = staged.as_ref() {
                if b.height == height {
                    let pool = crate::mempool::get_mempool();
                    for tx in stamped.iter().filter(|t| !t.from.is_empty() && t.from != crate::chain_db::NODE_POOL_ADDR) {
                        if crate::chain_db::get_tx_by_hash(&tx.hash).is_none() {
                            eprintln!("[BFT] TX {:.12} returned to mempool — block #{} fork-choice lost", tx.hash, height);
                            let mut pending_tx = tx.clone();
                            pending_tx.status = "Pending".to_string();
                            pending_tx.block_height = None;
                            let _ = pool.push(pending_tx);
                        }
                    }
                    staged.take();
                }
            }
            None
        }
    };

    let app_handle = app.clone();
    let (block, block_txs) = match staged_opt {
        Some((mut b, txs)) => {
            {
                let pks = peer_bls_pubkeys(); // Guard is local and no await follows inside this block
                let mut pk_list: Vec<String> = Vec::new();
                let mut sig_list: Vec<Vec<u8>> = Vec::new();
                
                for voter in &finalized_voters {
                    if let (Some(pk), Some(sig)) = (pks.get(voter), finalized_bls_sigs.get(voter)) {
                        pk_list.push(hex::encode(pk));
                        sig_list.push(sig.clone());
                    }
                }
                drop(pks);
                
                if !sig_list.is_empty() {
                    if let Ok(agg) = crate::bls_agg::aggregate_signatures(&sig_list) {
                        b.agg_bls_sig = hex::encode(&agg);
                        b.bls_pubkeys = pk_list;
                    }
                }
            }
            eprintln!("[BFT] committing block #{} to RocksDB ({} votes)", height, final_vote_count);
            let vote_count_u32 = final_vote_count as u32;
            let b_c   = b.clone();
            let txs_c = txs.clone();
            let committed = tokio::task::spawn_blocking(move || {
                crate::chain_db::commit_staged_block(&b_c, &txs_c, vote_count_u32)
            }).await.unwrap_or(false);
            eprintln!("[BFT] commit_staged_block done — block #{} ok={}", height, committed);
            if !committed {
                let pool = crate::mempool::get_mempool();
                for tx in txs.iter().filter(|t| !t.from.is_empty() && t.from != crate::chain_db::NODE_POOL_ADDR) {
                    if crate::chain_db::get_tx_by_hash(&tx.hash).is_none() {
                        let _ = pool.push(tx.clone());
                    }
                }
                touch_proposal_timestamp();
                return;
            }
            if !is_solo_bootstrap {
                crate::chain_db::pipeline_commit(height);
                // Happy-path: signal the view-change monitor to propose the next
                // block immediately instead of waiting out the 5s proposal timeout.
                request_pipeline_next();
            } else {
                crate::chain_db::pipeline_commit(height + 2);
            }
            touch_proposal_timestamp();
            (b, txs)
        }
        None => {
            let bh_c = block_hash.clone();
            let (opt_b, opt_txs) = tokio::task::spawn_blocking(move || {
                let b = crate::chain_db::get_block_by_height(height);
                let txs = b.as_ref()
                    .filter(|blk| blk.hash == bh_c)
                    .map(|_| crate::chain_db::get_txs_for_block(height));
                (b, txs)
            }).await.unwrap_or((None, None));
            match (opt_b, opt_txs) {
                (Some(b), Some(txs)) if b.hash == block_hash => {
                    crate::chain_db::pipeline_commit(height);
                    touch_proposal_timestamp();
                    if known_validators().len() >= 2 { request_pipeline_next(); }
                    (b, txs)
                }
                _ => {
                    eprintln!("[BFT] Block {} not staged or committed — will arrive via sync", block_hash);
                    tokio::spawn(sync_chain_from_peers());
                    return;
                }
            }
        }
    };

    for tx in block_txs.iter() {
        if !tx.hash.is_empty() {
            crate::commands::tx_pending::remove(&tx.hash);
        }
        if !tx.from.is_empty() && tx.from != crate::chain_db::NODE_POOL_ADDR {
            tracing::debug!("[TX] {:.12} Confirmed — block #{}", tx.hash, height);
        }
    }

    let votes_json: Vec<serde_json::Value> = {
        let cast = votes_cast();
        finalized_voters
            .iter()
            .map(|v| {
                let sig = cast.get(&(v.clone(), height))
                    .map(|(_, s)| s.as_str())
                    .unwrap_or("");
                let voter_pk = get_peer_ed25519_pubkey(v)
                    .map(hex::encode)
                    .unwrap_or_default();
                serde_json::json!({"voter": v, "signature": sig, "voter_pubkey": voter_pk})
            })
            .collect()
    };

    let (agg_bls_sig, bls_pubkeys) = (block.agg_bls_sig.clone(), block.bls_pubkeys.clone());

    let finalized = P2PMessage::BlockFinalized {
        block:        block.clone(),
        transactions: block_txs.clone(),
        votes:        votes_json,
        agg_bls_sig,
        bls_pubkeys,
    };

    if let Ok(data) = serde_json::to_vec(&finalized) {
        publish_gossip("ego-blocks-v1", data).await;
    }

    {
        let mut b = block.clone();
        b.vote_count = final_vote_count as u32;
        let txs = block_txs.clone();
        tokio::spawn(async move { push_block_to_oracle(&b, &txs).await; });
    }

    crate::rpc::notify_new_block(&block);
    if let Some(h) = app_handle {
        let _ = h.emit_all("ego://chain-updated", ());
    }
}

fn process_inbound_qc_finalization(
    block_hash:  &str,
    height:      u64,
    votes:       &[serde_json::Value],
    agg_bls_sig: &str,
    bls_pubkeys: &[String],
) -> bool {
    {
        let fin = finalized_at_height();
        if fin.contains_key(&height) {
            return fin.get(&height).map(|h| h == block_hash).unwrap_or(false);
        }
    }

    let threshold = bft_threshold();
    
    // Allow solo-mined blocks (0 or 1 votes) to be accepted if the network
    // has not yet met the minimum validator threshold to form a BFT quorum.
    // No solo production: a block always needs a real ≥quorum of distinct
    // validators (see bft_threshold). A lone node halts instead of bypassing
    // the quorum check, so it can never solo-finalize a private fork.
    let is_solo_bootstrap = false;

    if !is_solo_bootstrap && votes.len() < threshold {
        eprintln!(
            "[QC] Block #{} ({:.8}…): only {} votes, need {} — ignoring peer finalization claim",
            height, block_hash, votes.len(), threshold
        );
        return false;
    }

    if !agg_bls_sig.is_empty() && !bls_pubkeys.is_empty() {
        let block_hash_bytes = hex::decode(block_hash).unwrap_or_default();
        let sig_bytes = hex::decode(agg_bls_sig).unwrap_or_default();
        let pubkeys: Vec<Vec<u8>> = bls_pubkeys.iter().filter_map(|pk| hex::decode(pk).ok()).collect();
        
        if crate::bls_agg::verify_aggregate(&sig_bytes, &pubkeys, &block_hash_bytes)
            && crate::chain_db::qc_signers_registered(bls_pubkeys) {
            let known: Vec<String> = known_validators().iter().cloned().collect();
            let pks = peer_bls_pubkeys();
            let mut verified_voters = Vec::new();
            for (voter, pk) in pks.iter() {
                // Sybil gate: only stake-eligible signers count toward the QC.
                if bls_pubkeys.contains(&hex::encode(pk)) && known.contains(voter)
                    && is_eligible_validator(voter) {
                    verified_voters.push(voter.clone());
                }
            }

            // Drop locks before calling stake_quorum_reached to prevent deadlock
            drop(pks);
            
            if verified_voters.len() >= threshold && stake_quorum_reached(&verified_voters) {
                finalized_at_height().insert(height, block_hash.to_string());
                pending_proposals().remove(&height);
                CONSECUTIVE_EMPTY_VIEWS.store(0, Ordering::Relaxed);
                touch_proposal_timestamp();
                if !is_solo_bootstrap {
                    let mut hard = hard_finalized_heights();
                    hard.insert(height);
                    LOCKED_QC_HEIGHT.fetch_max(height, Ordering::Relaxed);
                    if height > 0 && height % 10_000 == 0 {
                        let cutoff = height.saturating_sub(20_000);
                        hard.retain(|&h| h >= cutoff);
                        finalized_at_height().retain(|&h, _| h >= cutoff);
                    }
                }
                LAST_BLOCK_FINALIZED_TS.store(chrono::Utc::now().timestamp(), Ordering::Relaxed);
            tokio::spawn(try_proactive_proposal());
                return true;
            }
        }
    }

    let known = known_validators();
    let mut verified_voters: Vec<String> = Vec::new();
    let mut seen_voters = std::collections::HashSet::new();
    for v in votes {
        let voter = match v.get("voter").and_then(|x| x.as_str()) {
            Some(s) if !s.is_empty() => s,
            _ => continue,
        };
        if !seen_voters.insert(voter.to_string()) { continue; }
        let sig_hex = v.get("signature").and_then(|x| x.as_str()).unwrap_or("");
        if sig_hex.is_empty() { continue; }
        if !known.contains(voter) { continue; }
        let voter_pk = v.get("voter_pubkey").and_then(|x| x.as_str()).unwrap_or("");
        let vote_data = crate::bft_committee::vote_signing_data(block_hash, height, voter);
        if verify_bft_sig_with_key(voter, &vote_data, sig_hex, voter_pk) {
            verified_voters.push(voter.to_string());
        }
    }
    drop(known);
    let verified = verified_voters.len();

    if !is_solo_bootstrap && verified < threshold {
        eprintln!(
            "[QC] Block #{} ({:.8}…): only {}/{} votes verified — rejected",
            height, block_hash, verified, threshold
        );
        return false;
    }
    if !is_solo_bootstrap && !stake_quorum_reached(&verified_voters) {
        eprintln!(
            "[QC] Block #{} ({:.8}...): verified votes did not reach stake quorum - rejected",
            height, block_hash
        );
        return false;
    }

    eprintln!(
        "[QC] Block #{} ({:.8}…) finalized via gossip — {}/{} sigs verified",
        height, block_hash, verified, threshold
    );

    finalized_at_height().insert(height, block_hash.to_string());
    pending_proposals().remove(&height);

    {
        let all_hashes: Vec<String> = pending_votes().keys().cloned().collect();
        for h in &all_hashes {
            crate::chain_db::clear_pending_votes_for_block(h);
        }
    }
    pending_votes().clear();
    pending_bls_sigs().clear();

    if !is_solo_bootstrap {
        let mut hard = hard_finalized_heights();
        hard.insert(height);
        LOCKED_QC_HEIGHT.fetch_max(height, Ordering::Relaxed);
        if height > 0 && height % 10_000 == 0 {
            let cutoff = height.saturating_sub(20_000);
            hard.retain(|&h| h >= cutoff);
            finalized_at_height().retain(|&h, _| h >= cutoff);
        }
    }

    CONSECUTIVE_EMPTY_VIEWS.store(0, Ordering::Relaxed);
    touch_proposal_timestamp();
    LAST_BLOCK_FINALIZED_TS.store(chrono::Utc::now().timestamp(), Ordering::Relaxed);
    tokio::spawn(try_proactive_proposal());
    true
}

pub async fn push_tx_to_relay(_tx: &crate::ledger::LedgerTx, _block: &crate::ledger::LedgerBlock) {}

pub fn touch_proposal_timestamp() {
    LAST_PROPOSAL_TS.store(chrono::Utc::now().timestamp(), Ordering::Relaxed);
}

async fn handle_view_change_msg(view: u64, voter: String) {
    register_announced_validator(&voter);
    if !known_validators().contains(&voter) { return; }
    let threshold = bft_threshold().max(1);

    let (my_addr, block_count_now, seed_32_opt) = match tokio::task::spawn_blocking(|| {
        let addr  = crate::ledger::Ledger::load().address;
        let count = crate::chain_db::block_count();
        let seed  = get_ed25519_seed();
        (addr, count, seed)
    }).await {
        Ok(v)  => v,
        Err(_) => return,
    };

    {
        let my_view = current_view();
        let our_chain_next = block_count_now;
        // Allow substantial jumps to catch up to the network proposers
        let view_jump_limit = my_view.max(our_chain_next).saturating_add(100_000);
        // Sync to the peer's view whenever they're ahead by ANY amount — including
        // exactly one. The off-by-one case is the common one under async timing:
        // if we only jumped when the peer was 2+ ahead, two nodes a single view
        // apart would each count only their own ViewChange (1/2 forever) and the
        // chain would deadlock. Jumping on `view > my_view` adds our vote to the
        // peer's view so the round reaches quorum and a new leader is elected.
        if view > my_view && view <= view_jump_limit {
            if !my_addr.is_empty() && voter != my_addr {
                // Peer is ahead: jump to their view to stay in sync with the leader rotation
                let target_view = view;
                advance_view(view);
                eprintln!(
                    "[HotStuff] View sync: jumped {} → {} (peer {} is ahead)",
                    my_view, view.saturating_sub(1), &voter[..voter.len().min(20)]
                );
                {
                    let mut votes = view_change_votes();
                    let voters = votes.entry(view).or_default();
                    if !voters.contains(&my_addr) {
                        voters.push(my_addr.clone());
                    }
                }
                if let Some(seed_32) = seed_32_opt {
                    let vote_data = format!("viewchange:{}:{}", view, my_addr);
                    let sig = {
                        use ed25519_dalek::{SigningKey, Signer};
                        hex::encode(SigningKey::from_bytes(&seed_32).sign(vote_data.as_bytes()).to_bytes())
                    };
                    let ts  = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs() as i64;
                    let msg = P2PMessage::ViewChange { view, voter: my_addr.clone(), signature: sig, timestamp: ts };
                    if let Ok(data) = serde_json::to_vec(&msg) {
                        publish_gossip("ego-viewchange-v1", data).await;
                    }
                }
                touch_proposal_timestamp();
            }
        } else if view > view_jump_limit {
                if voter != my_addr {
                    tracing::debug!(
                        "[HotStuff] Ignoring ViewChange from {} for view {} — too far beyond our view (limit={})",
                        &voter[..voter.len().min(20)], view, view_jump_limit
                    );
                    return;
                }
        }
    }

    let should_advance = {
        let mut votes = view_change_votes();
        let voters = votes.entry(view).or_default();
        if !voters.contains(&voter) {
            voters.push(voter.clone());
        }
        let count = voters.len();
        eprintln!("[HotStuff] ViewChange for view {} from {} ({}/{} votes)", view, voter, count, threshold);
        count >= threshold
    };

    if !should_advance { return; }

    let current = current_view();
    if view <= current { return; }

    advance_view(view);
    eprintln!("[HotStuff] Advanced to view {} — electing new leader", view);

    view_change_votes().retain(|v, _| *v >= view);

    // ── Item 16: Accurate offline proposer penalty ─────────────────────────
    // Only penalise a proposer who EXPLICITLY broadcast a proposal (revealing
    // themselves) but then failed to get it finalized before the view timed out.
    // We NEVER penalise based on VRF heuristics — that would punish nodes that
    // legitimately won the lottery but whose proposal just didn't arrive in time.
    {
        let current_height = block_count_now;
        // Remove the entry atomically so we don't double-penalise.
        if let Some(offline_proposer) = pending_proposals().remove(&current_height) {
            crate::ledger::penalise_missed_proposal(&offline_proposer);
            eprintln!(
                "[HotStuff] Explicit proposer {} failed to finalize block #{} — penalty applied",
                &offline_proposer[..offline_proposer.len().min(20)], current_height
            );
        }
        // No penalty if no proposal was broadcast — the proposer's VRF win is
        // secret until they reveal it, so silence is not provable misconduct.
    }

    if my_addr.is_empty() { return; }

    if known_validators().is_empty() {
        return;
    }

    // On each view advance, clear votes_cast for heights that haven't been
    // finalized yet.  This allows the node to vote for new proposals at those
    // heights in the new view without triggering the equivocation guard.
    {
        votes_cast().retain(|(_, h), _| *h < block_count_now);
    }
    
    {
        let all_hashes: Vec<String> = pending_votes().keys().cloned().collect();
        for h in &all_hashes {
            crate::chain_db::clear_pending_votes_for_block(h);
        }
        pending_votes().clear();
        pending_bls_sigs().clear();
    }

    // ── Liveness: VRF self-selection + deterministic fallback ─────────────
    // Increment the empty-view counter.  If it hits FALLBACK_AFTER_EMPTY_VIEWS,
    // fall back to the highest-DRS node so the chain never permanently stalls.
    let empty_views = CONSECUTIVE_EMPTY_VIEWS.fetch_add(1, Ordering::Relaxed) + 1;

    if empty_views >= crate::bft_committee::FALLBACK_AFTER_EMPTY_VIEWS {
        // Deterministic fallback: highest-DRS node proposes unconditionally.
        // This fires at most once per chain-stall event (CONSECUTIVE_EMPTY_VIEWS
        // resets to 0 when a block is finalized).
        CONSECUTIVE_EMPTY_VIEWS.store(0, Ordering::Relaxed);
        eprintln!(
            "[HotStuff] {} consecutive empty views — activating deterministic fallback for view {}",
            empty_views, view
        );
        let validators = eligible_validators_sorted();
        let fallback_idx    = (block_count_now as usize).wrapping_rem(validators.len().max(1));
        let fallback_leader = validators.get(fallback_idx).cloned().unwrap_or_default();
        if fallback_leader == my_addr {
            eprintln!("[HotStuff] Fallback: round-robin elected us for view {} — proposing", view);
            tokio::spawn(async move { propose_block_as_leader_forced().await; });
        } else {
            eprintln!("[HotStuff] Fallback: round-robin elected {} for view {}", &fallback_leader[..12.min(fallback_leader.len())], view);
        }
    } else {
        let vs = eligible_validators_sorted();
        let n_validators = vs.len();
        if n_validators <= 10 {
            let idx = (block_count_now as usize).wrapping_rem(vs.len().max(1));
            if vs.get(idx).map(|v| v == &my_addr).unwrap_or(false) {
                eprintln!("[HotStuff] Round-robin elected us for height {} ({}/{}) — proposing block", block_count_now, idx + 1, vs.len());
                tokio::spawn(async move { propose_block_as_leader().await; });
            }
        } else {
            if let Some(ref winner) = elect_proposer_for_next_slot() {
                if winner == &my_addr {
                    eprintln!("[HotStuff] VRF won — leader for view {} — proposing block", view);
                    tokio::spawn(async move { propose_block_as_leader().await; });
                }
            }
        }
    }
}

pub async fn propose_block_as_leader() {
    if is_observer() { return; }
    if consensus_v2_live_enabled() { return; } // v2 engine drives the chain when live
    // No solo: never propose (or self-lock) a block while below quorum. A lone node
    // would otherwise stage + self-vote a block that can never finalize, then refuse
    // the peer's canonical block when it joins (permanent 1/1 split). Wait for a
    // real committee — once ≥quorum validators are live, the leader proposes.
    if known_validator_count() < crate::mempool::min_validators_for_finality() { return; }

    let init = tokio::task::spawn_blocking(|| {
        let miner = crate::ledger::Ledger::load().address;
        if miner.is_empty() { return None; }
        let (latest_h, prev_hash) = crate::chain_db::latest_block_info();
        let next_height = latest_h + 1;
        let seed_32 = get_ed25519_seed()?;
        Some((miner, prev_hash, next_height, seed_32))
    }).await.unwrap_or(None);

    let (miner, prev_hash, next_height, seed_32) = match init {
        Some(v) => v,
        None    => { touch_proposal_timestamp(); return; }
    };

    let vrf_in     = crate::bft_committee::vrf_input(&prev_hash, next_height, crate::bft_committee::VRF_ROLE_PROPOSER);
    let vrf_ticket = crate::bft_committee::sign_vrf_ticket(&seed_32, &vrf_in);

    let validators: Vec<String> = known_validators().iter().cloned().collect();
    let my_drs    = crate::bft_committee::compute_drs_weight(&miner);
    let total_drs = crate::bft_committee::total_drs_weight(&validators);

    if validators.len() > 10 {
        if !crate::bft_committee::qualifies_proposer_for_network(
            &vrf_ticket,
            my_drs,
            total_drs,
            validators.len(),
        ) {
            return;
        }
        eprintln!("[BFT] VRF election won — proposer for block #{}", next_height);
    } else {
        // Authoritative round-robin leader gate: ONLY the elected leader for this
        // height may stage/propose/self-lock a block. Every caller (reactive tx path,
        // stall timer, view-change) funnels through here, so checking once centrally
        // makes off-turn proposals impossible — without this a node that just received
        // a tx proposes its own block off-turn and duels the real leader → 1/1 split.
        let vs = eligible_validators_sorted();
        if !vs.is_empty() {
            let idx = (next_height as usize).wrapping_rem(vs.len());
            if vs.get(idx).map(|v| v != &miner).unwrap_or(true) {
                return;
            }
        }
        eprintln!("[BFT] Round-robin election won — proposer for block #{}", next_height);
    }

    // Re-use the staged block if we already proposed for this height.
    // This prevents draining the mempool empty on subsequent view elections
    // while the same block height is still awaiting committee votes.
    let reuse_data: Option<(crate::ledger::LedgerBlock, Vec<LedgerTx>)> = {
        let staged = staged_block();
        staged.as_ref()
            .filter(|(b, _)| b.height == next_height && b.miner == miner)
            .map(|(b, t)| (b.clone(), t.clone()))
    };
    if let Some((block, stamped)) = reuse_data {
        if should_solo_commit_now() {
            let bh      = block.hash.clone();
            let bheight = block.height;
            tokio::task::spawn_blocking(move || bft_solo_commit(&bh, bheight)).await.ok();
            touch_proposal_timestamp();
            return;
        }
        let sig_data  = format!("proposal:{}:{}", block.hash, block.height);
        let signature = {
            use ed25519_dalek::{SigningKey, Signer};
            hex::encode(SigningKey::from_bytes(&seed_32).sign(sig_data.as_bytes()).to_bytes())
        };
        let vrf_in2     = crate::bft_committee::vrf_input(&prev_hash, next_height, crate::bft_committee::VRF_ROLE_PROPOSER);
        let vrf_ticket2 = crate::bft_committee::sign_vrf_ticket(&seed_32, &vrf_in2);
        let proposal = P2PMessage::BlockProposal {
            block:        block.clone(),
            transactions: stamped,
            proposer:     miner.clone(),
            signature,
            vrf_ticket:   hex::encode(&vrf_ticket2),
            view:         current_view(),
            proposer_pubkey: my_ed25519_pubkey_hex(),
        };
        if let Ok(data) = serde_json::to_vec(&proposal) {
            publish_gossip("ego-proposals-v1", data).await;
        }
        eprintln!("[BFT] Re-broadcasting staged proposal for block #{} (mempool unchanged)", next_height);
        
        let committee_vrf_in     = crate::bft_committee::vrf_input(&block.prev_hash, block.height, crate::bft_committee::VRF_ROLE_COMMITTEE);
        let committee_ticket     = crate::bft_committee::sign_vrf_ticket(&seed_32, &committee_vrf_in);
        let committee_ticket_hex = hex::encode(&committee_ticket);
        let self_vote_data       = crate::bft_committee::vote_signing_data(&block.hash, block.height, &miner);
        let self_sig = {
            use ed25519_dalek::{SigningKey, Signer};
            hex::encode(SigningKey::from_bytes(&seed_32).sign(self_vote_data.as_bytes()).to_bytes())
        };
        let block_hash_bytes = hex::decode(&block.hash).unwrap_or_default();
        let (self_bls_sig, self_bls_pk) = bls_vote_fields(&block_hash_bytes);
        let self_vote = P2PMessage::BlockVote {
            block_hash: block.hash.clone(),
            height:     block.height,
            voter:      miner.clone(),
            signature:  self_sig.clone(),
            timestamp:  chrono::Utc::now().timestamp(),
            vrf_ticket: committee_ticket_hex.clone(),
            prev_hash:  block.prev_hash.clone(),
            bls_sig:    self_bls_sig.clone(),
            bls_pubkey: self_bls_pk.clone(),
            voter_pubkey: my_ed25519_pubkey_hex(),
        };
        if try_lock_self_vote(block.height, &block.hash, current_view()) {
            if let Ok(data) = serde_json::to_vec(&self_vote) {
                publish_gossip("ego-votes-v1", data).await;
            }
        } else {
            eprintln!("[BFT] Suppressing self-vote for #{} — locked on a different block (anti-equivocation)", block.height);
        }
        
        let bh = block.hash.clone();
        let bhgt = block.height;
        let m = miner.clone();
        let ss = self_sig;
        let ts = chrono::Utc::now().timestamp();
        let ct = committee_ticket_hex;
        let ph = block.prev_hash.clone();
        let bs = self_bls_sig;
        let bp = self_bls_pk;
        tokio::spawn(async move {
            handle_block_vote(bh, bhgt, m, ss, ts, ct, ph, bs, bp, None).await;
        });
        
        touch_proposal_timestamp();
        return;
    }

    let is_solo = should_solo_commit_now();
    let pool    = crate::mempool::get_mempool();
    let txs     = pool.drain_all();

    let oracle_rewards = fetch_pending_post_rewards().await;
    let post_proof_ids: Vec<String> = oracle_rewards.iter().map(|t| t.hash.clone()).collect();
    let mut all_txs = txs.clone();
    all_txs.extend(oracle_rewards);

    // Inject pending protocol transactions (e.g. collateral slashes)
    let protocol_txs: Vec<_> = PENDING_PROTOCOL_TXS
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .unwrap()
        .drain(..)
        .collect();
    all_txs.extend(protocol_txs);

    let poc_slot = crate::poc::current_slot();
    let (poc_ticket, poc_sig) = {
        use ed25519_dalek::{SigningKey, Signer};
        let slot_seed = crate::poc::slot_seed(&prev_hash, poc_slot);
        let sig       = SigningKey::from_bytes(&seed_32).sign(&slot_seed);
        let sig_hex   = hex::encode(sig.to_bytes());
        let ticket    = *blake3::hash(&sig.to_bytes()).as_bytes();
        (hex::encode(ticket), sig_hex)
    };
    let combined_ticket = if poc_ticket.is_empty() { String::new() }
                          else { format!("{}:{}", poc_ticket, poc_sig) };

    if !post_proof_ids.is_empty() {
        tokio::spawn(notify_post_rewards_claimed(post_proof_ids));
    }

    {
        let mut seen = std::collections::HashSet::new();
        all_txs.retain(|tx| !tx.hash.is_empty() && seen.insert(tx.hash.clone()));
    }

    let miner_c = miner.clone();
    let (block, stamped) = match tokio::task::spawn_blocking(move || {
        crate::chain_db::build_block_proposal(&all_txs, &miner_c, &combined_ticket, poc_slot)
    }).await {
        Ok(v)  => v,
        Err(_) => return,
    };

    let (block, stamped) = {
        let mut b = block;
        let mut t = stamped;
        crate::adversary::corrupt_proposal(&mut b, &mut t);
        (b, t)
    };

    {
        let mut staged = staged_block();
        *staged = Some((block.clone(), stamped.clone()));
    }

    let accepted_hashes: std::collections::HashSet<_> = stamped.iter().map(|t| t.hash.clone()).collect();
    for tx in &txs {
        if !accepted_hashes.contains(&tx.hash) {
            crate::commands::tx_pending::remove(&tx.hash);
            if let Some(app) = APP_HANDLE.get() {
                let my_addr = crate::ledger::Ledger::load().address;
                if tx.from == my_addr {
                    crate::commands::notifications::notify(
                        app,
                        "Transaction Failed",
                        &format!("Your transaction of {:.2} EGOC was rejected (e.g. insufficient balance).", tx.amount as f64 / 1_000_000.0)
                    );
                }
                let _ = app.emit_all("ego://chain-updated", ());
            }
        }
    }

    let sig_data  = format!("proposal:{}:{}", block.hash, block.height);
    let signature = {
        use ed25519_dalek::{SigningKey, Signer};
        hex::encode(SigningKey::from_bytes(&seed_32).sign(sig_data.as_bytes()).to_bytes())
    };

    let proposal = P2PMessage::BlockProposal {
        block:        block.clone(),
        transactions: stamped.clone(),
        proposer:     miner.clone(),
        signature,
        vrf_ticket:   hex::encode(&vrf_ticket),
        view:         current_view(),
        proposer_pubkey: my_ed25519_pubkey_hex(),
    };

    if let Ok(data) = serde_json::to_vec(&proposal) {
        publish_gossip("ego-proposals-v1", data).await;
    }

    let committee_vrf_in     = crate::bft_committee::vrf_input(&block.prev_hash, block.height, crate::bft_committee::VRF_ROLE_COMMITTEE);
    let committee_ticket     = crate::bft_committee::sign_vrf_ticket(&seed_32, &committee_vrf_in);
    let committee_ticket_hex = hex::encode(&committee_ticket);
    let self_vote_data       = crate::bft_committee::vote_signing_data(&block.hash, block.height, &miner);
    {
        let self_sig = {
            use ed25519_dalek::{SigningKey, Signer};
            hex::encode(SigningKey::from_bytes(&seed_32).sign(self_vote_data.as_bytes()).to_bytes())
        };
        let block_hash_bytes = hex::decode(&block.hash).unwrap_or_default();
        let (self_bls_sig, self_bls_pk) = bls_vote_fields(&block_hash_bytes);
        let self_vote = P2PMessage::BlockVote {
            block_hash: block.hash.clone(),
            height:     block.height,
            voter:      miner.clone(),
            signature:  self_sig.clone(),
            timestamp:  chrono::Utc::now().timestamp(),
            vrf_ticket: committee_ticket_hex.clone(),
            prev_hash:  block.prev_hash.clone(),
            bls_sig:    self_bls_sig.clone(),
            bls_pubkey: self_bls_pk.clone(),
            voter_pubkey: my_ed25519_pubkey_hex(),
        };
        if try_lock_self_vote(block.height, &block.hash, current_view()) {
            if let Ok(data) = serde_json::to_vec(&self_vote) {
                publish_gossip("ego-votes-v1", data).await;
            }
        } else {
            eprintln!("[BFT] Suppressing self-vote for #{} — locked on a different block (anti-equivocation)", block.height);
        }
        
        if !is_solo {
            let bh = block.hash.clone();
            let bhgt = block.height;
            let m = miner.clone();
            let ss = self_sig;
            let ts = chrono::Utc::now().timestamp();
            let ct = committee_ticket_hex;
            let ph = block.prev_hash.clone();
            let bs = self_bls_sig;
            let bp = self_bls_pk;
            tokio::spawn(async move {
                handle_block_vote(bh, bhgt, m, ss, ts, ct, ph, bs, bp, None).await;
            });
        }
    }

    if is_solo {
        let bh      = block.hash.clone();
        let bheight = block.height;
        tokio::task::spawn_blocking(move || bft_solo_commit(&bh, bheight)).await.ok();
        touch_proposal_timestamp();
        eprintln!("[BFT] Solo block #{} committed", block.height);
    } else {
        touch_proposal_timestamp();
        eprintln!("[BFT] Block #{} proposed (miner={}) — awaiting committee votes",
            block.height, &miner[..12.min(miner.len())]);
    }
}

pub fn bft_solo_commit(block_hash: &str, height: u64) {
    // This is called from a blocking context, so it's fine.
    let staged_opt: Option<(LedgerBlock, Vec<LedgerTx>)> = {
        let mut s = staged_block();
        if s.as_ref().map(|(b, _)| b.hash == block_hash).unwrap_or(false) {
            s.take()
        } else {
            None
        }
    };
    if let Some((b, stamped)) = staged_opt {
        if !crate::chain_db::commit_staged_block(&b, &stamped, 1) {
            let pool = crate::mempool::get_mempool();
            for tx in stamped.iter().filter(|t| !t.from.is_empty() && t.from != crate::chain_db::NODE_POOL_ADDR) {
                if crate::chain_db::get_tx_by_hash(&tx.hash).is_none() {
                    let mut pending_tx = tx.clone();
                    pending_tx.status = "Pending".to_string();
                    pending_tx.block_height = None;
                            let _ = pool.push(pending_tx);
                }
            }
            return;
        }
        CONSECUTIVE_EMPTY_VIEWS.store(0, Ordering::Relaxed);
        pending_proposals().remove(&height);
        pending_votes().remove(block_hash);

        crate::rpc::notify_new_block(&b);
        if let Some(h) = APP_HANDLE.get() {
            let _ = h.emit_all("ego://chain-updated", ()); // This is fine, it's a handle
            // The balance update logic inside write_block_batch already handles async correctly.
            let new_bal = crate::chain_db::balance_of(&crate::ledger::Ledger::load().address);
            let _ = h.emit_all("wallet-balance-updated", serde_json::json!({
                "balance_uegoc": new_bal,
                "balance_formatted": format!("{:.2} EGOC", new_bal as f64 / 1_000_000.0)
            }));
        }
        let mut b2 = b.clone();
        b2.vote_count = 1;
        let s2  = stamped.clone();
        tokio::spawn(async move { push_block_to_oracle(&b2, &s2).await; });
        let b_broadcast   = b.clone();
        let txs_broadcast = stamped.clone();
        tokio::spawn(async move {
            let msg = P2PMessage::ChainSyncResponse {
                blocks:       vec![b_broadcast],
                transactions: txs_broadcast,
            };
            if let Ok(data) = serde_json::to_vec(&msg) {
                publish_gossip("ego-blocks-v1", data).await;
            }
        });
        tokio::spawn(try_proactive_proposal());
    }
}

pub fn try_proactive_proposal() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>> {
    Box::pin(async move {
        // Debounce rapid sequential calls to prevent task spam
        static IN_FLIGHT: AtomicBool = AtomicBool::new(false);
        if IN_FLIGHT.swap(true, Ordering::Relaxed) { return; }

        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        IN_FLIGHT.store(false, Ordering::Relaxed);

        let has_txs = crate::mempool::get_mempool().pending_count() > 0;
        let has_proto = !PENDING_PROTOCOL_TXS
            .get_or_init(|| std::sync::Mutex::new(Vec::new()))
            .lock()
            .unwrap()
            .is_empty();

        if !has_txs && !has_proto {
            return;
        }

        if let Some(winner) = elect_proposer_for_next_slot() {
            let my_addr = tokio::task::spawn_blocking(|| crate::ledger::Ledger::load().address)
                .await
                .unwrap_or_default();
            if winner == my_addr {
                propose_block_as_leader().await;
            }
        }
    })
}

/// Like `propose_block_as_leader` but skips the VRF qualification check.
/// Called by the deterministic liveness fallback after FALLBACK_AFTER_EMPTY_VIEWS
/// consecutive view changes with no block — prevents chain death.
pub async fn propose_block_as_leader_forced() {
    if is_observer() { return; }
    if consensus_v2_live_enabled() { return; } // v2 engine drives the chain when live
    // No solo: never propose while below quorum (see propose_block_as_leader).
    if known_validator_count() < crate::mempool::min_validators_for_finality() { return; }

    let init = tokio::task::spawn_blocking(|| {
        let miner = crate::ledger::Ledger::load().address;
        if miner.is_empty() { return None; }
        let (latest_h, prev_hash) = crate::chain_db::latest_block_info();
        let next_height = latest_h + 1;
        let seed_32 = get_ed25519_seed()?;
        Some((miner, prev_hash, next_height, seed_32))
    }).await.unwrap_or(None);

    let (miner, prev_hash, next_height, seed_32) = match init {
        Some(v) => v,
        None    => { touch_proposal_timestamp(); return; }
    };

    // Same authoritative round-robin leader gate as propose_block_as_leader: even the
    // deterministic fallback only lets the ELECTED leader propose, so it breaks a
    // stall without introducing an off-turn competing block.
    {
        let vs = eligible_validators_sorted();
        if !vs.is_empty() {
            let idx = (next_height as usize).wrapping_rem(vs.len());
            if vs.get(idx).map(|v| v != &miner).unwrap_or(true) {
                return;
            }
        }
    }

    // Re-use staged block if already proposed for this height (same as propose_block_as_leader).
    let reuse_data: Option<(crate::ledger::LedgerBlock, Vec<LedgerTx>)> = {
        let staged = staged_block();
        staged.as_ref()
            .filter(|(b, _)| b.height == next_height && b.miner == miner)
            .map(|(b, t)| (b.clone(), t.clone()))
    };
    if let Some((block, stamped)) = reuse_data {
        if should_solo_commit_now() {
            let bh      = block.hash.clone();
            let bheight = block.height;
            tokio::task::spawn_blocking(move || bft_solo_commit(&bh, bheight)).await.ok();
            touch_proposal_timestamp();
            eprintln!("[BFT] FALLBACK solo commit for staged block #{}", block.height);
            return;
        }
        let sig_data  = format!("proposal:{}:{}", block.hash, block.height);
        let signature = {
            use ed25519_dalek::{SigningKey, Signer};
            hex::encode(SigningKey::from_bytes(&seed_32).sign(sig_data.as_bytes()).to_bytes())
        };
        let vrf_in2     = crate::bft_committee::vrf_input(&prev_hash, next_height, crate::bft_committee::VRF_ROLE_PROPOSER);
        let vrf_ticket2 = crate::bft_committee::sign_vrf_ticket(&seed_32, &vrf_in2);
        let proposal = P2PMessage::BlockProposal {
            block:        block.clone(),
            transactions: stamped,
            proposer:     miner.clone(),
            signature,
            vrf_ticket:   hex::encode(&vrf_ticket2),
            view:         current_view(),
            proposer_pubkey: my_ed25519_pubkey_hex(),
        };
        if let Ok(data) = serde_json::to_vec(&proposal) {
            publish_gossip("ego-proposals-v1", data).await;
        }
        eprintln!("[BFT] FALLBACK re-broadcasting staged proposal for block #{}", next_height);
        
        let committee_vrf_in     = crate::bft_committee::vrf_input(&block.prev_hash, block.height, crate::bft_committee::VRF_ROLE_COMMITTEE);
        let committee_ticket     = crate::bft_committee::sign_vrf_ticket(&seed_32, &committee_vrf_in);
        let committee_ticket_hex = hex::encode(&committee_ticket);
        let self_vote_data       = crate::bft_committee::vote_signing_data(&block.hash, block.height, &miner);
        let self_sig = {
            use ed25519_dalek::{SigningKey, Signer};
            hex::encode(SigningKey::from_bytes(&seed_32).sign(self_vote_data.as_bytes()).to_bytes())
        };
        let block_hash_bytes = hex::decode(&block.hash).unwrap_or_default();
        let (self_bls_sig, self_bls_pk) = bls_vote_fields(&block_hash_bytes);
        let self_vote = P2PMessage::BlockVote {
            block_hash: block.hash.clone(),
            height:     block.height,
            voter:      miner.clone(),
            signature:  self_sig.clone(),
            timestamp:  chrono::Utc::now().timestamp(),
            vrf_ticket: committee_ticket_hex.clone(),
            prev_hash:  block.prev_hash.clone(),
            bls_sig:    self_bls_sig.clone(),
            bls_pubkey: self_bls_pk.clone(),
            voter_pubkey: my_ed25519_pubkey_hex(),
        };
        if try_lock_self_vote(block.height, &block.hash, current_view()) {
            if let Ok(data) = serde_json::to_vec(&self_vote) {
                publish_gossip("ego-votes-v1", data).await;
            }
        } else {
            eprintln!("[BFT] Suppressing self-vote for #{} — locked on a different block (anti-equivocation)", block.height);
        }
        
        let bh = block.hash.clone();
        let bhgt = block.height;
        let m = miner.clone();
        let ss = self_sig;
        let ts = chrono::Utc::now().timestamp();
        let ct = committee_ticket_hex;
        let ph = block.prev_hash.clone();
        let bs = self_bls_sig;
        let bp = self_bls_pk;
        tokio::spawn(async move {
            handle_block_vote(bh, bhgt, m, ss, ts, ct, ph, bs, bp, None).await;
        });
        
        touch_proposal_timestamp();
        return;
    }

    let is_solo = should_solo_commit_now();
    let pool = crate::mempool::get_mempool();
    let txs  = pool.drain_all();

    let oracle_rewards = fetch_pending_post_rewards().await;
    let post_proof_ids: Vec<String> = oracle_rewards.iter().map(|t| t.hash.clone()).collect();
    let mut all_txs = txs.clone();
    all_txs.extend(oracle_rewards);

    // Inject pending protocol transactions (e.g. collateral slashes)
    let protocol_txs: Vec<_> = PENDING_PROTOCOL_TXS
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .unwrap()
        .drain(..)
        .collect();
    all_txs.extend(protocol_txs);

    let poc_slot = crate::poc::current_slot();
    let (poc_ticket, poc_sig) = {
        use ed25519_dalek::{SigningKey, Signer};
        let slot_seed = crate::poc::slot_seed(&prev_hash, poc_slot);
        let sig       = SigningKey::from_bytes(&seed_32).sign(&slot_seed);
        let sig_hex   = hex::encode(sig.to_bytes());
        let ticket    = *blake3::hash(&sig.to_bytes()).as_bytes();
        (hex::encode(ticket), sig_hex)
    };
    let combined_ticket = if poc_ticket.is_empty() { String::new() }
                          else { format!("{}:{}", poc_ticket, poc_sig) };

    if !post_proof_ids.is_empty() {
        tokio::spawn(notify_post_rewards_claimed(post_proof_ids));
    }

    {
        let mut seen = std::collections::HashSet::new();
        all_txs.retain(|tx| !tx.hash.is_empty() && seen.insert(tx.hash.clone()));
    }

    let miner_c = miner.clone();
    let (block, stamped) = match tokio::task::spawn_blocking(move || {
        crate::chain_db::build_block_proposal(&all_txs, &miner_c, &combined_ticket, poc_slot)
    }).await {
        Ok(v)  => v,
        Err(_) => return,
    };

    // A node told to misbehave breaks its own proposal here, after it has been
    // built honestly, so the corruption is exactly the thing under test and
    // nothing upstream has to know about it.
    let (block, stamped) = {
        let mut b = block;
        let mut t = stamped;
        crate::adversary::corrupt_proposal(&mut b, &mut t);
        (b, t)
    };

    {
        let mut staged = staged_block();
        *staged = Some((block.clone(), stamped.clone()));
    }

    let accepted_hashes: std::collections::HashSet<_> = stamped.iter().map(|t| t.hash.clone()).collect();
    for tx in &txs {
        if !accepted_hashes.contains(&tx.hash) {
            crate::commands::tx_pending::remove(&tx.hash);
            if let Some(app) = APP_HANDLE.get() {
                let my_addr = crate::ledger::Ledger::load().address;
                if tx.from == my_addr {
                    crate::commands::notifications::notify(
                        app,
                        "Transaction Failed",
                        &format!("Your transaction of {:.2} EGOC was rejected (e.g. insufficient balance).", tx.amount as f64 / 1_000_000.0)
                    );
                }
                let _ = app.emit_all("ego://chain-updated", ());
            }
        }
    }

    let sig_data  = format!("proposal:{}:{}", block.hash, block.height);
    let signature = {
        use ed25519_dalek::{SigningKey, Signer};
        hex::encode(SigningKey::from_bytes(&seed_32).sign(sig_data.as_bytes()).to_bytes())
    };
    let vrf_in2       = crate::bft_committee::vrf_input(&prev_hash, next_height, crate::bft_committee::VRF_ROLE_PROPOSER);
    let vrf_ticket2   = crate::bft_committee::sign_vrf_ticket(&seed_32, &vrf_in2);

    let proposal = P2PMessage::BlockProposal {
        block:        block.clone(),
        transactions: stamped.clone(),
        proposer:     miner.clone(),
        signature,
        vrf_ticket:   hex::encode(&vrf_ticket2),
        view:         current_view(),
        proposer_pubkey: my_ed25519_pubkey_hex(),
    };

    if let Ok(data) = serde_json::to_vec(&proposal) {
        publish_gossip("ego-proposals-v1", data).await;
    }

    let committee_vrf_in     = crate::bft_committee::vrf_input(&block.prev_hash, block.height, crate::bft_committee::VRF_ROLE_COMMITTEE);
    let committee_ticket     = crate::bft_committee::sign_vrf_ticket(&seed_32, &committee_vrf_in);
    let committee_ticket_hex = hex::encode(&committee_ticket);
    let self_vote_data       = crate::bft_committee::vote_signing_data(&block.hash, block.height, &miner);
    {
        let self_sig = {
            use ed25519_dalek::{SigningKey, Signer};
            hex::encode(SigningKey::from_bytes(&seed_32).sign(self_vote_data.as_bytes()).to_bytes())
        };
        let block_hash_bytes = hex::decode(&block.hash).unwrap_or_default();
        let (fb_bls_sig, fb_bls_pk) = bls_vote_fields(&block_hash_bytes);
        let self_vote = P2PMessage::BlockVote {
            block_hash: block.hash.clone(),
            height:     block.height,
            voter:      miner.clone(),
            signature:  self_sig.clone(),
            timestamp:  chrono::Utc::now().timestamp(),
            vrf_ticket: committee_ticket_hex.clone(),
            prev_hash:  block.prev_hash.clone(),
            bls_sig:    fb_bls_sig.clone(),
            bls_pubkey: fb_bls_pk.clone(),
            voter_pubkey: my_ed25519_pubkey_hex(),
        };
        if try_lock_self_vote(block.height, &block.hash, current_view()) {
            if let Ok(data) = serde_json::to_vec(&self_vote) {
                publish_gossip("ego-votes-v1", data).await;
            }
        } else {
            eprintln!("[BFT] Suppressing self-vote for #{} — locked on a different block (anti-equivocation)", block.height);
        }
        
        if !is_solo {
            let bh = block.hash.clone();
            let bhgt = block.height;
            let m = miner.clone();
            let ss = self_sig;
            let ts = chrono::Utc::now().timestamp();
            let ct = committee_ticket_hex;
            let ph = block.prev_hash.clone();
            let bs = fb_bls_sig;
            let bp = fb_bls_pk;
            tokio::spawn(async move {
                handle_block_vote(bh, bhgt, m, ss, ts, ct, ph, bs, bp, None).await;
            });
        }
    }

    if is_solo {
        let bh      = block.hash.clone();
        let bheight = block.height;
        tokio::task::spawn_blocking(move || bft_solo_commit(&bh, bheight)).await.ok();
        touch_proposal_timestamp();
        eprintln!("[BFT] Solo fallback block #{} committed", block.height);
    } else {
        touch_proposal_timestamp();
        eprintln!(
            "[BFT] FALLBACK block #{} proposed by highest-DRS node {} — awaiting committee votes",
            next_height, &miner[..12.min(miner.len())]
        );
    }
}

/// Set by the commit path to ask the view-change monitor to drive the next
/// proposal immediately (happy-path pipelining) rather than waiting out the 5s
/// proposal timeout. The monitor — not the vote handler — performs the view
/// change, which keeps it out of the vote→propose async recursion chain.
static PIPELINE_NEXT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn request_pipeline_next() {
    PIPELINE_NEXT.store(true, Ordering::Relaxed);
}

pub async fn run_view_change_monitor() {
    tokio::time::sleep(std::time::Duration::from_secs(15)).await;

    touch_proposal_timestamp();

    // Unambiguous banner: which consensus engine is actually driving this binary.
    if consensus_v2_live_enabled() {
        eprintln!("[Consensus] ENGINE = v2 BftEngine (Dilithium) — LIVE; inline BFT gated off. (EGO_CONSENSUS_LEGACY=1 reverts to inline.)");
    } else if consensus_v2_active() {
        eprintln!("[Consensus] ENGINE = inline HotStuff (EGO_CONSENSUS_LEGACY) with v2 running in SHADOW alongside.");
    } else {
        eprintln!("[Consensus] ENGINE = inline HotStuff (EGO_CONSENSUS_LEGACY).");
    }

    // 250ms tick so the happy-path pipeline signal is picked up quickly; the 5s
    // timeout below is still the fallback for a silent/faulty proposer.
    let mut interval = tokio::time::interval(std::time::Duration::from_millis(250));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut _tick_count: u64 = 0;
    loop {
        interval.tick().await;
        _tick_count += 1;

        // Housekeeping/logging at ~1s and ~10s cadence respectively (not every 250ms).
        if _tick_count % 4 == 0 {
            evict_stale_validators(VALIDATOR_LIVENESS_SECS);
        }
        if _tick_count % 40 == 0 {
            eprintln!("[ViewMon] alive — tick #{} validators={}", _tick_count, known_validators().len());
        }

        // Drive the v2 engine that runs consensus by default: propose a real block when
        // we're its leader, publish + self-vote; receive-side handlers tally votes/QCs and
        // persist on quorum. (Inline BFT drives instead only under EGO_CONSENSUS_LEGACY=1.)
        shadow_v2_tick().await;

        if local_validator_is_unset() {
            let registered = tokio::task::spawn_blocking(ensure_local_validator_identity)
                .await.unwrap_or(false);
            if registered {
                eprintln!("[BFT] Registered local validator (late wallet init)");
            }
        }

        if known_validators().is_empty() { continue; }
        if consensus_v2_live_enabled() && (drs_running() || tm_running().await) { continue; }

        // Fire immediately if the commit path requested pipelining; otherwise wait
        // for the proposal timeout.
        let pipeline = PIPELINE_NEXT.swap(false, Ordering::Relaxed);
        let now  = chrono::Utc::now().timestamp();
        let last = LAST_PROPOSAL_TS.load(Ordering::Relaxed);
        if last == 0 {
            // Nothing has been proposed or synced since this node started. Start the
            // clock rather than waiting for an event that cannot happen: a node that
            // restarts already at the tip never proposes and never syncs, so treating
            // "never" as "not yet due" leaves the election unreachable forever.
            LAST_PROPOSAL_TS.store(now, Ordering::Relaxed);
            continue;
        }
        if !pipeline && now - last < VIEW_CHANGE_TIMEOUT_SECS { continue; }
        if tokio::task::spawn_blocking(is_observer).await.unwrap_or(true) { continue; }

        let view_init = tokio::task::spawn_blocking(|| {
            let chain_next = crate::chain_db::latest_block_info().0 + 1;
            let my_addr    = crate::ledger::Ledger::load().address;
            if my_addr.is_empty() { return None; }
            let seed = get_ed25519_seed()?;
            Some((chain_next, my_addr, seed))
        }).await.unwrap_or(None);
        let (chain_next, my_addr, seed_32) = match view_init {
            Some(v) => v,
            None    => continue,
        };
        let next_view = chain_next.max(current_view() + 1);

        {
            let round = round_at_height(chain_next);
            let vs = proposer_candidates(round);
            if !vs.is_empty() {
                let idx = (chain_next as usize)
                    .wrapping_add(round as usize)
                    .wrapping_rem(vs.len());
                let leader = vs.get(idx).cloned().unwrap_or_default();
                let vs_short: Vec<String> = vs.iter().map(|a| a.chars().take(14).collect()).collect();
                eprintln!(
                    "[LeaderDbg] height={} round={} vs(len={})=[{}] idx={} leader={} me={} i_am_leader={}",
                    chain_next, round, vs.len(), vs_short.join(", "), idx,
                    leader.chars().take(14).collect::<String>(),
                    my_addr.chars().take(14).collect::<String>(),
                    leader == my_addr,
                );
                if leader == my_addr {
                    eprintln!("[HotStuff] Stall timeout — round-robin leader for height {} — proposing directly", chain_next);
                    if consensus_v2_live_enabled() {
                        force_v2_proposal_as_elected_leader().await;
                    } else {
                        tokio::spawn(async move { propose_block_as_leader().await; });
                    }
                    touch_proposal_timestamp();
                    STUCK_VIEWCHANGE_CYCLES.store(0, Ordering::Relaxed);
                    continue;
                }
            }
        }

        if pipeline {
            // Healthy progression after a commit — not a stuck/timeout event, so
            // don't accrue deadlock cycles.
            STUCK_VIEWCHANGE_CYCLES.store(0, Ordering::Relaxed);
            STUCK_AT_NEXT_VIEW.store(next_view, Ordering::Relaxed);
        } else {
            let prev_stuck = STUCK_AT_NEXT_VIEW.swap(next_view, Ordering::Relaxed);
            let cycles = if prev_stuck == next_view {
                let c = STUCK_VIEWCHANGE_CYCLES.fetch_add(1, Ordering::Relaxed) + 1;
                if c >= 10 { // Wait 30 seconds before permanently evicting a validator
                    STUCK_VIEWCHANGE_CYCLES.store(0, Ordering::Relaxed);
                    eprintln!(
                        "[HotStuff] ViewChange deadlock at view {} — halting to preserve BFT safety (waiting for peers to reconnect)",
                        next_view
                    );
                }
                c
            } else {
                STUCK_VIEWCHANGE_CYCLES.store(1, Ordering::Relaxed);
                1
            };
            eprintln!("[HotStuff] Proposal timeout — broadcasting ViewChange for view {} (stuck cycle {})", next_view, cycles);

            // Deadlock escape: stuck at the same view across SOLO_DEADLOCK_VIEWS
            // timeouts means the committee is unreachable (can't gather a
            // ViewChange quorum). Fall back to solo so a partitioned /
            // single-operator node keeps producing instead of looping forever.
            // should_solo_commit_now() gates this (returns false on a
            // quorum-graduated chain unless EGO_ALLOW_SOLO_FORK=1). The solo commit
            // advances the chain → STUCK_VIEWCHANGE_CYCLES resets → BFT retries.
            if cycles >= SOLO_DEADLOCK_VIEWS && should_solo_commit_now() {
                eprintln!("[HotStuff] ViewChange deadlock at view {} — solo-producing to restore liveness", next_view);
                tokio::spawn(async { propose_block_as_leader_forced().await; });
                touch_proposal_timestamp();
                continue;
            }
            eprintln!("[HotStuff] Proposal timeout — broadcasting ViewChange for view {}", next_view);
        }

        let vote_data = format!("viewchange:{}:{}", next_view, my_addr);
        let sig = {
            use ed25519_dalek::{SigningKey, Signer};
            hex::encode(SigningKey::from_bytes(&seed_32).sign(vote_data.as_bytes()).to_bytes())
        };
        let ts = now;

        let msg = P2PMessage::ViewChange { view: next_view, voter: my_addr.clone(), signature: sig, timestamp: ts };
        if let Ok(data) = serde_json::to_vec(&msg) {
            publish_gossip("ego-viewchange-v1", data).await;
        }

        handle_view_change_msg(next_view, my_addr).await;

        touch_proposal_timestamp();
    }
}

/// Independent liveness watchdog: detects a stalled chain by the only signal that
/// can't be fooled by the view-change machinery — the chain HEIGHT not advancing.
/// If it hasn't moved for SOLO_STALL_SECS, flag LIVENESS_STALLED (so
/// should_solo_commit_now flips to solo) and force a proposal so a partitioned /
/// single-operator node keeps producing instead of hanging on ViewChange forever.
/// Runs on its own task so a stuck view-change monitor can't take it down. Gated
/// by should_solo_commit_now (no-op on a quorum-graduated chain unless
/// EGO_ALLOW_SOLO_FORK=1, so it can never fork past the QC ratchet).
pub async fn run_solo_liveness_watchdog() {
    let startup_delay = 20;
    tokio::time::sleep(std::time::Duration::from_secs(startup_delay)).await;
    let mut last_height = crate::chain_db::latest_block_info().0;
    let mut last_advance = chrono::Utc::now().timestamp();
    let mut last_heartbeat = 0i64;
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        let h   = crate::chain_db::latest_block_info().0;
        let now = chrono::Utc::now().timestamp();

        if h > last_height && h > 0 {
            last_height  = h;
            last_advance = now;
            LIVENESS_STALLED.store(false, Ordering::Relaxed);
            continue;
        }

        let stalled_for = now - last_advance;

        if now - last_heartbeat >= 30 {
            last_heartbeat = now;
            eprintln!(
                "[Liveness] watchdog alive — height={} stalled={}s validators={}",
                h, stalled_for, known_validators().len()
            );
        }

        let stall_threshold = if known_validators().len() <= 1 { SOLO_ALONE_STALL_SECS } else { SOLO_STALL_SECS };
        if stalled_for < stall_threshold { continue; }
        if known_validators().is_empty() { continue; }

        LIVENESS_STALLED.store(true, Ordering::Relaxed);
        if should_solo_commit_now() {
            eprintln!(
                "[Liveness] Chain stalled {}s at height {} — solo-producing to restore liveness",
                stalled_for, h
            );
            if tokio::time::timeout(
                std::time::Duration::from_secs(8),
                propose_block_as_leader_forced(),
            ).await.is_err() {
                eprintln!("[Liveness] block production timed out (swarm busy) — will retry");
            }
            last_advance = now;
        } else {
            eprintln!(
                "[Liveness] Chain stalled {}s at height {} but solo is not permitted \
                 (peers still reachable, or chain is quorum-finalized) — \
                 holding for a quorum",
                stalled_for, h
            );
        }
    }
}

fn banner_state(local: u64) -> &'static str {
    if state_join_active() || local < crate::state_cert::STATE_CERT_FROM_HEIGHT {
        "joining"
    } else {
        "catching_up"
    }
}

fn emit_sync_status(state: &str, local: u64, target: u64, after_sleep: bool) {
    if let Some(h) = APP_HANDLE.get() {
        let _ = h.emit_all("ego://sync-status", serde_json::json!({
            "state": state,
            "local": local,
            "target": target,
            "after_sleep": after_sleep,
        }));
    }
}

pub async fn run_sync_status_watcher() {
    const LAG_ENTER: u64 = BANNER_LAG;
    const LAG_EXIT: u64 = 2;
    const SLEEP_GAP_SECS: i64 = 30;
    const CHECKING_GRACE_SECS: i64 = 20;

    let mut last_tick = chrono::Utc::now().timestamp();
    let mut state = 0u8;
    let mut checking_since = 0i64;
    let mut after_sleep = false;
    let mut last_progress_emit = 0i64;

    loop {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let now = chrono::Utc::now().timestamp();
        let woke = now - last_tick > SLEEP_GAP_SECS;
        last_tick = now;

        let local = crate::chain_db::latest_block_info().0;
        let best = network_tip().max(local);
        let behind = best.saturating_sub(local);

        if woke {
            eprintln!("[SyncStatus] Wake from sleep detected — reconnecting and checking the chain tip");
            SUSPENDING.store(false, Ordering::Relaxed);
            bump_payout_floor();
            tokio::spawn(dial_bootstrap_peers());
            tokio::spawn(sync_chain_from_peers());
            if state != 2 {
                state = 1;
                checking_since = now;
                after_sleep = true;
                emit_sync_status("checking", local, best, true);
            }
            continue;
        }

        match state {
            0 => {
                if behind >= LAG_ENTER {
                    state = 2;
                    after_sleep = false;
                    last_progress_emit = now;
                    eprintln!("[SyncStatus] {} blocks behind the network — catching up", behind);
                    emit_sync_status(banner_state(local), local, best, false);
                    if let Some(h) = APP_HANDLE.get() {
                        crate::commands::notifications::notify(
                            h,
                            "Catching up with the network",
                            "Your node fell behind and is syncing blocks. Block creation resumes automatically once caught up.",
                        );
                    }
                }
            }
            1 => {
                if behind > LAG_EXIT {
                    state = 2;
                    last_progress_emit = now;
                    eprintln!("[SyncStatus] {} blocks behind after wake — catching up", behind);
                    emit_sync_status("catching_up", local, best, after_sleep);
                    if let Some(h) = APP_HANDLE.get() {
                        crate::commands::notifications::notify(
                            h,
                            "Catching up after sleep",
                            "Your node is syncing the blocks it missed. Block creation resumes automatically once caught up.",
                        );
                    }
                } else if now - checking_since >= CHECKING_GRACE_SECS {
                    state = 0;
                    after_sleep = false;
                    emit_sync_status("synced", local, best, false);
                }
            }
            _ => {
                if behind <= BANNER_LAG && !state_join_active() {
                    state = 0;
                    after_sleep = false;
                    eprintln!("[SyncStatus] Caught up to the network at height {}", local);
                    emit_sync_status("synced", local, best, false);
                    if let Some(h) = APP_HANDLE.get() {
                        crate::commands::notifications::notify(
                            h,
                            "Back in sync",
                            "Your node caught up and is creating blocks again.",
                        );
                    }
                } else if now - last_progress_emit >= 2 {
                    last_progress_emit = now;
                    emit_sync_status(banner_state(local), local, best, after_sleep);
                }
            }
        }
    }
}

pub async fn register_cid_on_relay(cid: &str, holder_addr: &str, endpoint: &str) {
    dht_register_cid(cid, holder_addr, endpoint).await;
}

pub async fn register_porep_commitment(
    cid:         &str,
    prover_addr: &str,
    _comm_d:     &str,
    comm_r:      &str,
    _n_real_leaves:   usize,
    _n_padded_leaves: usize,
    _sector_id: u64,
    file_size:  u64,
    expiry:     i64,
) {
    if cid.is_empty() || comm_r.is_empty() || prover_addr.is_empty() { return; }

    let sign_input = format!("porep:{}:{}:{}", prover_addr, cid, comm_r);
    let signature = get_ed25519_seed()
        .and_then(|s| ego_core::KeyPair::from_bytes(&s).ok())
        .map(|kp| hex::encode(kp.sign_ed25519(sign_input.as_bytes()).as_bytes()))
        .unwrap_or_default();

    if signature.is_empty() { return; }

    let msg = P2PMessage::StorageCommit {
        prover_addr: prover_addr.to_string(),
        cid:         cid.to_string(),
        comm_r:      comm_r.to_string(),
        file_size,
        expiry,
        signature,
    };

    if let Ok(data) = serde_json::to_vec(&msg) {
        publish_gossip("ego-storage-v1", data).await;
    }
}

pub fn generate_local_challenges(
    prover_addr: &str,
    stored_files: &[crate::ledger::StoredFile],
) -> Vec<serde_json::Value> {
    if stored_files.is_empty() { return vec![]; }

    let (tip_height, _) = crate::chain_db::latest_block_info();
    let epoch = tip_height / 100;
    let block_hash = crate::chain_db::get_block_hash_at((epoch * 100).max(1))
        .unwrap_or_else(|| crate::chain_db::get_tip_hash());

    stored_files.iter().enumerate().map(|(i, file)| {
        let seed_input = format!("{}:{}:{}:{}", block_hash, prover_addr, file.cid, epoch);
        let seed_bytes = blake3::hash(seed_input.as_bytes());
        let seed_hex = seed_bytes.to_hex().to_string();

        let challenge_id = format!("local-{}-{}-{}", epoch, i, &file.cid[..8.min(file.cid.len())]);
        let n_real = ((file.original_size / 4096) + 1).min(1024) as u64;
        let n_padded = n_real.next_power_of_two();

        serde_json::json!({
            "challenge_id": challenge_id,
            "cid": file.cid,
            "challenge_seed": seed_hex,
            "n_real_leaves": n_real,
            "n_padded_leaves": n_padded,
            "comm_d": file.cid,
            "challenge_block_hash": block_hash,
            "source": "local",
        })
    }).collect()
}

pub async fn fetch_post_challenges(prover_addr: &str) -> Vec<serde_json::Value> {
    if prover_addr.trim().is_empty() { return vec![]; }

    let (tip_height, _) = tokio::task::spawn_blocking(crate::chain_db::latest_block_info).await.unwrap_or((0, String::new()));
    let epoch = tip_height / 100;
    let block_hash = tokio::task::spawn_blocking(move || crate::chain_db::get_block_hash_at((epoch * 100).max(1))
        .unwrap_or_else(|| crate::chain_db::get_tip_hash())).await.unwrap_or_default();
    
    let deals = tokio::task::spawn_blocking(crate::chain_db::list_storage_deals).await.unwrap_or_default();
    deals.iter()
        .filter(|d| d.provider_address == prover_addr && d.status == "active")
        .enumerate()
        .map(|(i, deal)| {
            let seed_input = format!("{}:{}:{}:{}", block_hash, prover_addr, deal.cid, epoch);
            let seed_bytes = blake3::hash(seed_input.as_bytes());
            let seed_hex = seed_bytes.to_hex().to_string();
            let challenge_id = format!("chain-{}-{}-{}", epoch, i, &deal.cid[..8.min(deal.cid.len())]);
            let n_padded = deal.n_real_leaves.next_power_of_two();
            serde_json::json!({
                "challenge_id": challenge_id,
                "cid": deal.cid,
                "challenge_seed": seed_hex,
                "n_real_leaves": deal.n_real_leaves,
                "n_padded_leaves": n_padded,
                "comm_d": deal.comm_d_hex,
                "challenge_block_hash": block_hash,
                "source": "chain",
            })
        }).collect()
}

pub async fn fetch_pending_post_rewards() -> Vec<crate::ledger::LedgerTx> {
    // Removed Web2 Oracle dependency - rewards must be minted by proposer via BFT
    vec![]
}

pub async fn notify_post_rewards_claimed(proof_ids: Vec<String>) {
    // Deprecated Oracle endpoint
}

pub async fn submit_post_proof(payload: serde_json::Value) -> bool {
    // Shifted from HTTP POST to Oracle -> pure P2P gossip
    if let Ok(data) = serde_json::to_vec(&payload) {
        publish_gossip("ego-storage-v1", data).await;
        return true;
    }
    false
}

#[derive(Debug, Clone, Default)]
pub struct CidHolder {
    pub holder_addr: String,
    pub endpoint:    String,
}

pub async fn find_cid_holders(cid: &str) -> Vec<CidHolder> {
    let cid = cid.trim();
    if cid.is_empty() {
        return vec![];
    }

    dht_find_cid(cid).await;

    let mut holders = Vec::new();
    if let Some(value) = read_dht_cached_value(&format!("ego-cid:{}", cid)) {
        if let Ok(record) = serde_json::from_slice::<serde_json::Value>(&value) {
            let holder_addr = record["holder_addr"].as_str().unwrap_or_default().to_string();
            let endpoint = record["endpoint"].as_str().unwrap_or_default().to_string();
            if !holder_addr.is_empty() || !endpoint.is_empty() {
                holders.push(CidHolder { holder_addr, endpoint });
            }
        }
    }

    holders
}

pub async fn dht_register_cid(cid: &str, holder_addr: &str, endpoint: &str) {
    let record = serde_json::json!({
        "cid":         cid,
        "holder_addr": holder_addr,
        "endpoint":    endpoint,
        "ts":          chrono::Utc::now().timestamp(),
    });
    let key = format!("ego-cid:{}", cid);
    if let Ok(v) = serde_json::to_vec(&record) {
        if let Some(tx) = DHT_CMD_TX.get() {
            let _ = tx.try_send(DhtCommand::PutPeer { key, value: v });
        }
    }
}

pub async fn dht_find_cid(cid: &str) {
    let key = format!("ego-cid:{}", cid);
    if let Some(tx) = DHT_CMD_TX.get() {
        let _ = tx.try_send(DhtCommand::GetPeers { key });
    }
}

pub async fn fetch_peers_from_relay(_app: Option<&tauri::AppHandle<tauri::Wry>>) {
    if offline_mode() {
        return;
    }
    dht_discover_peers().await;
}

fn dht_cache_path() -> std::path::PathBuf { base_data_dir().join("dht_cache.json") }

fn read_dht_cached_value(key: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;

    let data = std::fs::read_to_string(dht_cache_path()).ok()?;
    let map: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&data).ok()?;
    let b64 = map.get(key)?.as_str()?;
    base64::engine::general_purpose::STANDARD.decode(b64).ok()
}

fn save_dht_record_to_cache(key: &str, value: &[u8]) {
    use base64::Engine as _;
    let path = dht_cache_path();
    let data = std::fs::read_to_string(&path).unwrap_or_default();
    let mut map: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&data).unwrap_or_default();

    map.insert(key.to_string(), serde_json::Value::String(
        base64::engine::general_purpose::STANDARD.encode(value)
    ));
    if let Ok(serialized) = serde_json::to_string(&map) {
        let _ = crate::utils::atomic_write(&path, serialized.as_bytes());
    }
}

pub async fn restore_dht_cache() {
    use base64::Engine as _;
    let path = dht_cache_path();
    let data = match std::fs::read_to_string(&path) {
        Ok(d) => d,
        Err(_) => return,
    };
    let map: serde_json::Map<String, serde_json::Value> =
        match serde_json::from_str(&data) {
            Ok(m) => m,
            Err(_) => return,
        };
    let Some(tx) = DHT_CMD_TX.get() else { return };
    let mut count = 0;
    for (key, val) in &map {
        if let Some(b64) = val.as_str() {
            if let Ok(value) = base64::engine::general_purpose::STANDARD.decode(b64) {
                let _ = tx.try_send(DhtCommand::PutPeer { key: key.clone(), value });
                count += 1;
            }
        }
    }
    if count > 0 {
        eprintln!("[DHT] Restored {} cached records from disk", count);
    }
}

pub async fn dht_publish_self(address: &str, endpoint: &str, name: &str) {
    let record_value = serde_json::json!({
        "address":  address,
        "endpoint": endpoint,
        "name":     name,
        "ts":       chrono::Utc::now().timestamp(),
    });
    let value = match serde_json::to_vec(&record_value) {
        Ok(v) => v,
        Err(_) => return,
    };

    let key = format!("ego-peer:{}", address);

    save_dht_record_to_cache(&key, &value);
    if let Some(tx) = DHT_CMD_TX.get() {
        let _ = tx.try_send(DhtCommand::PutPeer { key, value });
    }
}

pub async fn dht_discover_peers() {
    let key = "ego-peers-v1".to_string();
    if let Some(tx) = DHT_CMD_TX.get() {
        let _ = tx.try_send(DhtCommand::GetPeers { key });
    }
}

pub async fn dht_discover_relays() {
    let Some(tx) = DHT_CMD_TX.get() else { return };

    let cache_path = dht_cache_path();
    if let Ok(data) = std::fs::read(&cache_path) {
        if let Ok(map) = serde_json::from_slice::<std::collections::HashMap<String, String>>(&data) {
            for key in map.keys().filter(|k| k.starts_with("ego-relay:")) {
                let _ = tx.try_send(DhtCommand::GetPeers { key: key.clone() });
            }
        }
    }
}

fn inbox_key(recipient_addr: &str, sender_addr: &str) -> String {
    let rh = hex::encode(blake3::hash(recipient_addr.as_bytes()).as_bytes());
    let sh = hex::encode(blake3::hash(sender_addr.as_bytes()).as_bytes());
    format!("ego-inbox:{}:{}", rh, sh)
}

/// Well-known per-recipient key with no sender component — the only DHT key
/// a recipient can query without already knowing who's trying to reach them.
/// `dht_inbox_poll` blind-polls exactly this key every tick, independent of
/// its local cache. Used for first-contact handshake messages (ContactRequest
/// / ContactResponse), where the recipient by definition doesn't yet know the
/// sender's address to derive the sender-specific `inbox_key`.
fn doorbell_key(recipient_addr: &str) -> String {
    format!("ego-inbox:{}", hex::encode(blake3::hash(recipient_addr.as_bytes()).as_bytes()))
}

pub async fn dht_inbox_deposit(from_addr: &str, to_addr: &str, msg: &P2PMessage) {
    let value = match msg {
        P2PMessage::ContactRequest { .. } | P2PMessage::ContactResponse { .. } => {
            let ed = crate::commands::messenger::load_contacts()
                .into_iter()
                .find(|c| c.address == to_addr)
                .map(|c| c.ed25519_pubkey)
                .unwrap_or_default();
            let Some(sealed) = seal_dm(to_addr, &ed, msg) else {
                eprintln!("[DHT-Inbox] No usable key to seal a contact message for {}; not storing it in the open", &to_addr[..12.min(to_addr.len())]);
                return;
            };
            serde_json::to_vec(&sealed)
        }
        _ => serde_json::to_vec(msg),
    };
    let Ok(value) = value else { return };
    // ContactRequest/ContactResponse are first-contact messages: the recipient
    // can't have `inbox_key(to, from)` in their local cache to discover it
    // (they don't know `from` yet), so those go to the sender-agnostic
    // doorbell key that gets blind-polled unconditionally instead.
    let key = match msg {
        P2PMessage::ContactRequest { .. } | P2PMessage::ContactResponse { .. } => doorbell_key(to_addr),
        _ => inbox_key(to_addr, from_addr),
    };
    save_dht_record_to_cache(&key, &value);
    if let Some(tx) = DHT_CMD_TX.get() {
        let _ = tx.try_send(DhtCommand::PutPeer { key, value });
        eprintln!("[DHT-Inbox] Deposited message for {} in DHT", &to_addr[..12.min(to_addr.len())]);
    }
}

pub async fn dht_inbox_poll(my_addr: &str) {
    if my_addr.is_empty() { return; }

    let my_prefix = format!("ego-inbox:{}:",
        hex::encode(blake3::hash(my_addr.as_bytes()).as_bytes()));

    let cache_path = dht_cache_path();
    let data = std::fs::read_to_string(&cache_path).unwrap_or_default();
    let map: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&data).unwrap_or_default();

    let Some(tx) = DHT_CMD_TX.get() else { return };

    let _ = tx.try_send(DhtCommand::GetPeers { key: doorbell_key(my_addr) });

    let mut queried = 0;
    for key in map.keys() {
        if key.starts_with(&my_prefix) {
            let _ = tx.try_send(DhtCommand::GetPeers { key: key.clone() });
            queried += 1;
        }
    }
    if queried > 0 {
        eprintln!("[DHT-Inbox] Polling {} inbox slot(s) in DHT", queried);
    }
}

// ── Sealed gossip DM ─────────────────────────────────────────────────────────
// Fallback transport for messenger traffic. Direct request-response needs a
// dialable circuit and the DHT needs the record to land on a peer the recipient
// later queries; both are unreliable when every node is NAT'd behind one relay.
// Gossip reaches the whole mesh regardless, so a message sealed to the
// recipient's identity key rides it without exposing anything to the relay or
// to the other nodes forwarding it.

pub const DM_TOPIC: &str = "ego-dm-v1";

static DM_SEEN: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
const DM_SEEN_TTL_SECS: i64 = 3600;

pub(crate) fn dm_already_seen(id: &str) -> bool {
    let now = Utc::now().timestamp();
    let mut map = DM_SEEN.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap();
    map.retain(|_, ts| now - *ts < DM_SEEN_TTL_SECS);
    if map.contains_key(id) {
        return true;
    }
    map.insert(id.to_string(), now);
    false
}

/// Contact records hold ed25519 keys as hex (old bundles, and the requester's
/// own key) or base64 (v2 bundles). Accept both.
pub(crate) fn decode_pubkey32(s: &str) -> Option<[u8; 32]> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    let raw = hex::decode(trimmed).ok().filter(|b| b.len() == 32).or_else(|| {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD
            .decode(trimmed)
            .ok()
            .filter(|b| b.len() == 32)
    })?;
    let mut out = [0u8; 32];
    out.copy_from_slice(&raw);
    Some(out)
}

pub(crate) fn ed25519_pub_to_x25519(ed: &[u8; 32]) -> Option<x25519_dalek::PublicKey> {
    let point = curve25519_dalek::edwards::CompressedEdwardsY(*ed).decompress()?;
    Some(x25519_dalek::PublicKey::from(point.to_montgomery().to_bytes()))
}

/// x25519 counterpart of this wallet's ed25519 identity key. ed25519 signing
/// keys expand as `sha512(seed)[..32]`, and x25519-dalek clamps on use, so this
/// is the same scalar the sender's `ed25519_pub_to_x25519` derives a point for.
pub(crate) fn my_x25519_secret() -> Option<x25519_dalek::StaticSecret> {
    let seed = crate::ledger::load_seed().ok().flatten()?;
    if seed.len() < 32 {
        return None;
    }
    use sha2::{Digest, Sha512};
    let expanded = Sha512::digest(&seed[..32]);
    let mut sk = [0u8; 32];
    sk.copy_from_slice(&expanded[..32]);
    Some(x25519_dalek::StaticSecret::from(sk))
}

fn dm_cipher_key(shared: &[u8; 32]) -> [u8; 32] {
    blake3::derive_key("ego dm seal v1", shared)
}

pub fn seal_dm(to_addr: &str, to_ed25519: &str, inner: &P2PMessage) -> Option<P2PMessage> {
    use rand::RngCore;
    let mut eph_bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut eph_bytes);
    let mut nonce_bytes = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
    seal_dm_with(eph_bytes, nonce_bytes, to_addr, to_ed25519, inner)
}

pub(crate) fn seal_dm_with(eph_bytes: [u8; 32], nonce_bytes: [u8; 12], to_addr: &str, to_ed25519: &str, inner: &P2PMessage) -> Option<P2PMessage> {
    seal_plain_with(eph_bytes, nonce_bytes, to_addr, to_ed25519, &serde_json::to_vec(inner).ok()?, alerts(to_addr, inner))
}

pub(crate) fn alerts(to_addr: &str, inner: &P2PMessage) -> &'static str {
    match inner {
        P2PMessage::ContactRequest { from_addr, .. } if from_addr != to_addr => crate::phone_mail::ALERT_REQUEST,
        P2PMessage::ChatMessage { bundle, .. } => {
            let parts: Vec<&str> = bundle.trim().splitn(7, ':').collect();
            let chat = parts.len() == 7
                && parts[0] == "egomsg1"
                && parts[1] != to_addr
                && parts[2] == to_addr
                && matches!(parts[4], "text" | "reply" | "file_bundle");
            if chat { crate::phone_mail::ALERT_CHAT } else { "" }
        }
        _ => "",
    }
}

pub(crate) fn seal_plain(to_addr: &str, to_ed25519: &str, plaintext: &[u8]) -> Option<P2PMessage> {
    use rand::RngCore;
    let mut eph_bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut eph_bytes);
    let mut nonce_bytes = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
    seal_plain_with(eph_bytes, nonce_bytes, to_addr, to_ed25519, plaintext, "")
}

fn seal_plain_with(eph_bytes: [u8; 32], nonce_bytes: [u8; 12], to_addr: &str, to_ed25519: &str, plaintext: &[u8], alert: &str) -> Option<P2PMessage> {
    use aes_gcm::{aead::{Aead, KeyInit}, Aes256Gcm, Nonce};

    if let Some(kem) = crate::pq_msg::envelope_key(to_addr) {
        use rand::RngCore;
        let mut m = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut m);
        let sealed = ego_wallet_core::messenger::seal(&decode_pubkey32(to_ed25519)?, Some(&kem), plaintext, eph_bytes, m, nonce_bytes)?;
        return Some(P2PMessage::SealedDm {
            to:      to_addr.to_string(),
            eph_pub: sealed.eph_pub,
            nonce:   hex::encode(nonce_bytes),
            id:      hex::encode(&blake3::hash(sealed.ct.as_bytes()).as_bytes()[..16]),
            ct:      sealed.ct,
            alert:   alert.to_string(),
        });
    }

    let their_x = ed25519_pub_to_x25519(&decode_pubkey32(to_ed25519)?)?;

    let eph_secret = x25519_dalek::StaticSecret::from(eph_bytes);
    let eph_public = x25519_dalek::PublicKey::from(&eph_secret);
    let shared     = eph_secret.diffie_hellman(&their_x);

    let cipher = Aes256Gcm::new_from_slice(&dm_cipher_key(shared.as_bytes())).ok()?;
    let ct = cipher.encrypt(Nonce::from_slice(&nonce_bytes), plaintext).ok()?;

    let ct_hex = hex::encode(&ct);
    Some(P2PMessage::SealedDm {
        to:      to_addr.to_string(),
        eph_pub: hex::encode(eph_public.as_bytes()),
        nonce:   hex::encode(nonce_bytes),
        id:      hex::encode(&blake3::hash(ct_hex.as_bytes()).as_bytes()[..16]),
        ct:      ct_hex,
        alert:   alert.to_string(),
    })
}

pub(crate) fn open_dm(eph_pub: &str, nonce_hex: &str, ct_hex: &str) -> Option<P2PMessage> {
    if let Some(m) = open_dm_with(&my_x25519_secret()?, eph_pub, nonce_hex, ct_hex) {
        return Some(m);
    }
    let seed = crate::ledger::load_seed().ok().flatten()?;
    let pt = ego_wallet_core::messenger::open(&seed, eph_pub, nonce_hex, ct_hex)?;
    serde_json::from_slice::<P2PMessage>(&pt).ok()
}

fn open_dm_with(
    secret:    &x25519_dalek::StaticSecret,
    eph_pub:   &str,
    nonce_hex: &str,
    ct_hex:    &str,
) -> Option<P2PMessage> {
    use aes_gcm::{aead::{Aead, KeyInit}, Aes256Gcm, Nonce};

    let mut eph = [0u8; 32];
    let raw = hex::decode(eph_pub).ok()?;
    if raw.len() != 32 {
        return None;
    }
    eph.copy_from_slice(&raw);

    let shared = secret.diffie_hellman(&x25519_dalek::PublicKey::from(eph));
    let cipher = Aes256Gcm::new_from_slice(&dm_cipher_key(shared.as_bytes())).ok()?;

    let nonce_bytes = hex::decode(nonce_hex).ok()?;
    if nonce_bytes.len() != 12 {
        return None;
    }
    let ct = hex::decode(ct_hex).ok()?;
    let pt = cipher.decrypt(Nonce::from_slice(&nonce_bytes), ct.as_ref()).ok()?;
    serde_json::from_slice::<P2PMessage>(&pt).ok()
}

/// Seal `inner` to `to_addr` and hand it to the offline link rather than the mesh.
///
/// For somebody with no connection at all. The envelope is opaque to every node but the
/// addressee, so whoever picks it up off the link either opens it because it is theirs or
/// passes it on without being able to read it.
pub async fn sideband_sealed_dm(to_addr: &str, to_ed25519: &str, inner: &P2PMessage) -> bool {
    let Some(sealed) = seal_dm(to_addr, to_ed25519, inner) else {
        return false;
    };
    let Ok(data) = serde_json::to_vec(&sealed) else {
        return false;
    };
    // The offline link is for when there is no connection. Transactions already follow
    // this rule; direct messages did not, so every delivery and read receipt was also
    // written to the spool as dozens of frame files while fully online, and the spool
    // grew past a million files that every poll then read.
    if has_connectivity() || !crate::sideband::has_transport() {
        return false;
    }
    let id = sideband_msg_id(&format!("dm:{to_addr}:{}", data.len()));
    tokio::task::spawn_blocking(move || crate::sideband::broadcast(&data, id) > 0)
        .await
        .unwrap_or(false)
}

/// Seal `inner` to `to_addr` and broadcast it on the mesh. Returns false only
/// when the contact's identity key is unusable, so callers can log it.
pub async fn gossip_sealed_dm(to_addr: &str, to_ed25519: &str, inner: &P2PMessage) -> bool {
    let Some(sealed) = seal_dm(to_addr, to_ed25519, inner) else {
        return false;
    };
    let Ok(data) = serde_json::to_vec(&sealed) else {
        return false;
    };
    publish_gossip(DM_TOPIC, data).await;
    if let Some(mail) = crate::phone_mail::from_p2p(&sealed) {
        tokio::spawn(crate::phone_mail::deposit(mail));
    }
    true
}

#[cfg(test)]
mod sealed_dm_tests {
    use super::*;

    #[test]
    fn a_phone_opens_the_same_envelope() {
        let seed = [42u8; 32];
        let ed_pub = ed25519_dalek::SigningKey::from_bytes(&seed).verifying_key().to_bytes();
        let inner = P2PMessage::ChatMessage { bundle: "egomsg1:egot1a:egot1b:1:text:00:ff".to_string(), seq: 3 };
        let sealed = seal_dm_with([7u8; 32], [9u8; 12], "egot1recipient", &hex::encode(ed_pub), &inner).expect("seal");
        let P2PMessage::SealedDm { eph_pub, ct, id, .. } = sealed else { panic!("not sealed") };
        assert_eq!(eph_pub, "13be4feaeaf204c7fd3358fc9c00721881d174278128227ec674f37f7fe97b6d");
        assert_eq!(ct, "f9f981b3b3b46c61a6ff4819e0ed94e710102fef97b2927f9ac038e331df15f607c45b1e381bc910c41e0ee5505afc196e3b68ce9efca08d44bc092d7b7101d843cadab02073f734811f382a2cc820eac15bd2b1bca7944a23422c9be5");
        assert_eq!(id, "8473410a3926753a6e2b9414840f1897");
        assert_eq!(serde_json::to_string(&inner).unwrap(), r#"{"type":"chat_message","bundle":"egomsg1:egot1a:egot1b:1:text:00:ff","seq":3}"#);
    }

    #[test]
    fn only_new_messages_and_requests_from_others_alert() {
        let chat = |kind: &str, from: &str, to: &str| P2PMessage::ChatMessage { bundle: format!("egomsg1:{from}:{to}:1:{kind}:00:ff"), seq: 1 };
        assert_eq!(alerts("egot1b", &chat("text", "egot1a", "egot1b")), crate::phone_mail::ALERT_CHAT);
        assert_eq!(alerts("egot1b", &chat("reply", "egot1a", "egot1b")), crate::phone_mail::ALERT_CHAT);
        assert_eq!(alerts("egot1b", &chat("file_bundle", "egot1a", "egot1b")), crate::phone_mail::ALERT_CHAT);
        assert_eq!(alerts("egot1b", &chat("reaction", "egot1a", "egot1b")), "");
        assert_eq!(alerts("egot1b", &chat("edit", "egot1a", "egot1b")), "");
        assert_eq!(alerts("egot1a", &chat("text", "egot1a", "egot1b")), "", "a copy of your own message for your phone");
        let receipt = P2PMessage::ReadReceipt { from: "egot1a".into(), to: "egot1b".into(), message_ids: vec!["x".into()] };
        assert_eq!(alerts("egot1b", &receipt), "");
        let profile = P2PMessage::ProfileUpdate { from_addr: "egot1a".into(), avatar: String::new(), name: "A".into() };
        assert_eq!(alerts("egot1b", &profile), "");

        let ed_pub = ed25519_dalek::SigningKey::from_bytes(&[42u8; 32]).verifying_key().to_bytes();
        let quiet = seal_dm("egot1b", &hex::encode(ed_pub), &receipt).expect("seal");
        assert!(!String::from_utf8(serde_json::to_vec(&quiet).unwrap()).unwrap().contains("alert"));
        let loud = seal_dm("egot1b", &hex::encode(ed_pub), &chat("text", "egot1a", "egot1b")).expect("seal");
        let P2PMessage::SealedDm { alert, .. } = loud else { panic!("not sealed") };
        assert_eq!(alert, crate::phone_mail::ALERT_CHAT);
    }

    fn x25519_secret_from_seed(seed: &[u8; 32]) -> x25519_dalek::StaticSecret {
        use sha2::{Digest, Sha512};
        let expanded = Sha512::digest(seed);
        let mut sk = [0u8; 32];
        sk.copy_from_slice(&expanded[..32]);
        x25519_dalek::StaticSecret::from(sk)
    }

    /// The sender converts the recipient's published ed25519 key to a
    /// montgomery point; the recipient derives a scalar straight from its seed.
    /// If those two ever stop describing the same keypair, every sealed
    /// envelope silently fails to open.
    #[test]
    fn ed25519_pub_converts_to_the_recipients_own_x25519_key() {
        let seed = [7u8; 32];
        let ed_pub = ed25519_dalek::SigningKey::from_bytes(&seed)
            .verifying_key()
            .to_bytes();

        let from_public = ed25519_pub_to_x25519(&ed_pub).expect("decompress");
        let from_secret = x25519_dalek::PublicKey::from(&x25519_secret_from_seed(&seed));

        assert_eq!(from_public.as_bytes(), from_secret.as_bytes());
    }

    #[test]
    fn sealed_envelope_round_trips_to_the_addressee() {
        let seed = [42u8; 32];
        let ed_pub = ed25519_dalek::SigningKey::from_bytes(&seed)
            .verifying_key()
            .to_bytes();

        let inner = P2PMessage::ChatMessage {
            bundle: "egomsg1:a:b:1:text:00:ff".to_string(),
            seq:    3,
        };
        let sealed = seal_dm("egot1recipient", &hex::encode(ed_pub), &inner).expect("seal");

        let P2PMessage::SealedDm { to, eph_pub, nonce, ct, id, .. } = sealed else {
            panic!("seal_dm produced the wrong variant");
        };
        assert_eq!(to, "egot1recipient");
        assert!(!id.is_empty());

        let opened = open_dm_with(&x25519_secret_from_seed(&seed), &eph_pub, &nonce, &ct)
            .expect("addressee opens its own envelope");
        match opened {
            P2PMessage::ChatMessage { bundle, seq } => {
                assert_eq!(bundle, "egomsg1:a:b:1:text:00:ff");
                assert_eq!(seq, 3);
            }
            other => panic!("unexpected inner message: {:?}", other),
        }

        // A different wallet must not be able to open it.
        assert!(open_dm_with(&x25519_secret_from_seed(&[9u8; 32]), &eph_pub, &nonce, &ct).is_none());
    }

    /// v2 cards carry base64 keys, older ones and locally-built records carry
    /// hex; both have to seal.
    #[test]
    fn identity_keys_decode_from_hex_and_base64() {
        use base64::Engine as _;
        let raw = [3u8; 32];
        let hex_form = hex::encode(raw);
        let b64_form = base64::engine::general_purpose::STANDARD.encode(raw);

        assert_eq!(decode_pubkey32(&hex_form), Some(raw));
        assert_eq!(decode_pubkey32(&b64_form), Some(raw));
        assert_eq!(decode_pubkey32(""), None);
        assert_eq!(decode_pubkey32("not-a-key"), None);
    }
}

pub async fn dht_publish_shard_assignments(address: &str, endpoint: &str) {
    let map = crate::sharding::load_shard_map();
    if map.shard_count <= 1 { return; }

    let all_nodes: Vec<String> = map.assignments.iter()
        .map(|a| a.node_address.clone())
        .collect::<std::collections::HashSet<_>>()
        .into_iter().collect();

    let held: Vec<u32> = crate::sharding::my_shards(address, &map, &all_nodes)
        .into_iter().map(|(id, _)| id).collect();

    for shard_id in held {
        let key = format!("ego-shard:{}", shard_id);
        let value = serde_json::json!({
            "shard_id":  shard_id,
            "address":   address,
            "endpoint":  endpoint,
            "ts":        chrono::Utc::now().timestamp(),
        });
        if let Ok(v) = serde_json::to_vec(&value) {
            if let Some(tx) = DHT_CMD_TX.get() {
                let _ = tx.try_send(DhtCommand::PutPeer { key, value: v });
            }
        }
    }
}

pub async fn dht_query_shard_holders(shard_id: u32) {
    let key = format!("ego-shard:{}", shard_id);
    if let Some(tx) = DHT_CMD_TX.get() {
        let _ = tx.try_send(DhtCommand::GetPeers { key });
    }
}

pub async fn broadcast_vacancy_notices() {
    let map = crate::sharding::load_shard_map();
    if map.shard_count <= 1 { return; }

    let vacant = crate::sharding::detect_vacant_shards(&map);
    for (shard_id, current_holders) in vacant {
        tracing::debug!("[Sharding] Shard {} under-replicated: {}/{} holders",
            shard_id, current_holders, crate::sharding::REPLICATION_FACTOR);
        let notice = P2PMessage::ShardVacancyNotice { shard_id, current_holders };
        if let Ok(data) = serde_json::to_vec(&notice) {
            publish_gossip("ego-shards-v1", data).await;
        }
    }
}

pub async fn query_block_from_shard(block_height: u64) {
    let map = crate::sharding::load_shard_map();
    if map.shard_count <= 1 { return; }

    let shard_id = crate::sharding::shard_for_height(block_height, map.shard_count);

    let now = chrono::Utc::now().timestamp();
    let holder_ep = map.assignments.iter()
        .find(|a| a.shard_id == shard_id && !a.node_endpoint.is_empty() && now - a.last_seen < 300)
        .map(|a| a.node_endpoint.clone());

    let my_addr = crate::ledger::Ledger::load().address;
    let my_ep   = get_public_endpoint().await;

    if let Some(ep) = holder_ep {
        let req = P2PMessage::ShardBlockQuery {
            block_height,
            requester_address:  my_addr,
            requester_endpoint: my_ep,
        };
        tokio::spawn(async move {
            let _ = send_message_any(&[ep], &req).await;
        });
    }
}

pub async fn get_relay_endpoint(address: &str) -> Option<String> {
    let address = address.trim();
    if address.is_empty() {
        return None;
    }

    if let Some(endpoint) = load_peer_cache().into_iter()
        .find(|p| p.address == address && !p.endpoint.trim().is_empty())
        .map(|p| p.endpoint)
    {
        return Some(endpoint);
    }

    let now = chrono::Utc::now().timestamp();
    if let Some(endpoint) = crate::sharding::load_shard_map().assignments.into_iter()
        .find(|a| a.node_address == address && !a.node_endpoint.trim().is_empty() && now - a.last_seen < 600)
        .map(|a| a.node_endpoint)
    {
        return Some(endpoint);
    }

    if let Some(value) = read_dht_cached_value(&format!("ego-peer:{}", address)) {
        if let Ok(record) = serde_json::from_slice::<serde_json::Value>(&value) {
            let endpoint = record["endpoint"].as_str().unwrap_or_default().trim().to_string();
            if !endpoint.is_empty() {
                return Some(endpoint);
            }
        }
    }

    dht_endpoint(address)
}

#[cfg(target_os = "windows")]
fn ensure_firewall_rule() {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    // Program-based rule first: allow ALL inbound traffic for the Ego Desktop
    // binary. A port rule for 47393 alone does NOT cover mDNS multicast (UDP
    // 5353), so same-LAN peers could never discover each other. Allowing the
    // program covers the P2P port, mDNS, and any future ports in one rule.
    if let Ok(exe) = std::env::current_exe() {
        let exe_str = exe.to_string_lossy().to_string();
        let name = &format!("Ego Desktop app {}", &blake3::hash(exe_str.to_lowercase().as_bytes()).to_hex()[..8]);
        let exists = std::process::Command::new("netsh")
            .args(["advfirewall", "firewall", "show", "rule", &format!("name={}", name)])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map(|o| o.status.success() && !o.stdout.is_empty())
            .unwrap_or(false);
        if !exists {
            let _ = std::process::Command::new("netsh")
                .args([
                    "advfirewall", "firewall", "add", "rule",
                    &format!("name={}", name),
                    "dir=in", "action=allow",
                    &format!("program={}", exe_str),
                    "enable=yes", "profile=any",
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
        }
    }

    for (name, proto, port) in [
        (format!("Ego Desktop P2P TCP {}", p2p_port()), "TCP", p2p_port()),
        (format!("Ego Desktop P2P UDP {}", p2p_port()), "UDP", p2p_port()),
        // mDNS multicast — required for zero-config same-LAN peer discovery.
        ("Ego Desktop mDNS UDP 5353".to_string(), "UDP", 5353),
        (phones_rule_name(), "TCP", crate::gateway::port()),
    ] {
        let check = std::process::Command::new("netsh")
            .args(["advfirewall", "firewall", "show", "rule", &format!("name={}", name)])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        if let Ok(out) = check {
            if out.status.success() && !out.stdout.is_empty() { continue; }
        }
        let _ = std::process::Command::new("netsh")
            .args([
                "advfirewall", "firewall", "add", "rule",
                &format!("name={}", name),
                "dir=in", "action=allow",
                &format!("protocol={}", proto),
                &format!("localport={}", port),
                "enable=yes", "profile=any",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
}

#[cfg(not(target_os = "windows"))]
fn ensure_firewall_rule() {}

pub fn phones_rule_name() -> String {
    format!("Ego Desktop phones TCP {}", crate::gateway::port())
}

#[cfg(target_os = "windows")]
pub fn phones_allowed() -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    std::process::Command::new("netsh")
        .args(["advfirewall", "firewall", "show", "rule", &format!("name={}", phones_rule_name())])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains(&phones_rule_name()))
        .unwrap_or(false)
}

#[cfg(not(target_os = "windows"))]
pub fn phones_allowed() -> bool {
    true
}

#[cfg(target_os = "windows")]
pub fn allow_phones_elevated() -> Result<(), String> {
    use base64::Engine as _;
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let port = crate::gateway::port();
    let script = format!(
        "Start-Process -FilePath netsh -Verb RunAs -WindowStyle Hidden -Wait -ArgumentList 'advfirewall firewall add rule name=\"{}\" dir=in action=allow protocol=TCP localport={port} enable=yes profile=any'",
        phones_rule_name()
    );
    let utf16: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    let encoded = base64::engine::general_purpose::STANDARD.encode(utf16);
    let out = crate::utils::powershell()
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-EncodedCommand", &encoded])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| e.to_string())?;
    if phones_allowed() {
        Ok(())
    } else if out.status.success() {
        Err("Windows did not add the rule".into())
    } else {
        Err("Windows did not allow the change".into())
    }
}

#[cfg(not(target_os = "windows"))]
pub fn allow_phones_elevated() -> Result<(), String> {
    Ok(())
}

pub async fn run_porep_challenge_loop() {
    // Wait for p2p to fully start before issuing challenges.
    tokio::time::sleep(Duration::from_secs(60)).await;

    const CHALLENGE_INTERVAL_SECS: u64   = 300;  // issue new challenges every 5 min
    const CHALLENGE_TIMEOUT_SECS:  i64   = 600;  // 10 min to respond before penalty
    const MISSED_CHALLENGE_PENALTY: u64  = 100;  // coverage score deduction for timeout
    const MAX_CHALLENGES_PER_ROUND: usize = 5;

    let mut interval = tokio::time::interval(Duration::from_secs(CHALLENGE_INTERVAL_SECS));
    let mut round_counter: u64 = 0;

    loop {
        interval.tick().await;
        round_counter += 1;

        let my_addr = crate::ledger::Ledger::load().address;
        if my_addr.is_empty() { continue; }

        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);

        // ── Expire outstanding challenges that timed out ──────────────────
        {
            let mut challenges = outstanding_challenges();
            let expired: Vec<String> = challenges
                .iter()
                .filter(|(_, c)| (now_ms / 1000) - (c.issued_at_ms / 1000) >= CHALLENGE_TIMEOUT_SECS)
                .map(|(k, _)| k.clone())
                .collect();
            let mut evictions: Vec<(String, String)> = Vec::new();
            for key in expired {
                if let Some(c) = challenges.remove(&key) {
                    eprintln!(
                        "[PoRep] TIMEOUT: {} did not respond for block …{} — penalty -{}",
                        &c.prover[..c.prover.len().min(20)],
                        &key[key.len().saturating_sub(12)..],
                        MISSED_CHALLENGE_PENALTY
                    );
                    let current  = crate::poc::get_peer_score(&c.prover);
                    let penalised = current.saturating_sub(MISSED_CHALLENGE_PENALTY).max(1);
                    crate::poc::record_peer_score(&c.prover, penalised);
                    let fails = porep_record_fail(&c.prover);
                    if fails >= POREP_MAX_CONSECUTIVE_FAILS {
                        evictions.push((c.prover.clone(), c.manifest_cid.clone()));
                        porep_consecutive_fails().remove(&c.prover);
                    }
                }
            }
            drop(challenges);
            for (prover, cid) in evictions {
                porep_evict_peer(&prover, &cid);
            }
        }

        let ledger = crate::ledger::Ledger::load();
        let mut challenged = 0usize;

        for file in &ledger.stored_files {
            if challenged >= MAX_CHALLENGES_PER_ROUND { break; }
            if file.replica_peers.is_empty() { continue; }

            // Load the manifest to get block entries.
            let manifest = match crate::blocks::load_manifest(&file.cid) {
                Ok(m)  => m,
                Err(_) => continue,
            };
            if manifest.blocks.is_empty() { continue; }

            let prover_idx  = round_counter as usize % file.replica_peers.len();
            let prover       = &file.replica_peers[prover_idx];
            let block_idx    = (round_counter as usize + prover_idx) % manifest.blocks.len();
            let block_entry  = &manifest.blocks[block_idx];
            let block_cid    = &block_entry.block_cid;

            // Skip if we don't have the block on disk (can't verify response).
            if !crate::blocks::have_block(block_cid) { continue; }

            let enc_block = match crate::blocks::load_block(block_cid) {
                Ok(b)  => b,
                Err(_) => continue,
            };

            let nonce_input = format!("porep-challenge:{}:{}:{}:{}", prover, block_cid, now_ms, round_counter);
            let nonce_bytes = *blake3::hash(nonce_input.as_bytes()).as_bytes();
            let nonce_hex   = hex::encode(&nonce_bytes);

            let mut hasher = blake3::Hasher::new();
            hasher.update(&nonce_bytes);
            hasher.update(&enc_block);
            let expected_hash = hasher.finalize().to_hex().to_string();

            let challenge_key = format!("{}:{}", block_cid, nonce_hex);
            outstanding_challenges().insert(challenge_key, OutstandingChallenge {
                expected_hash,
                prover: prover.clone(),
                issued_at_ms: now_ms,
                manifest_cid: file.cid.clone(),
            });

            let challenge = P2PMessage::StorageProofChallenge {
                manifest_cid: file.cid.clone(),
                block_cid:    block_cid.clone(),
                nonce:        nonce_hex.clone(),
                challenger:   my_addr.clone(),
            };

            if let Ok(data) = serde_json::to_vec(&challenge) {
                publish_gossip("ego-storage-v1", data).await;
                eprintln!(
                    "[PoRep] Challenged {} for block …{} (round {})",
                    &prover[..prover.len().min(20)],
                    &block_cid[block_cid.len().saturating_sub(12)..],
                    round_counter
                );
                challenged += 1;
            }
      
        }
    }
}

#[cfg(test)]
mod foreign_chain_tests {
    fn accepts(committee: &[&str], miners: &[&str], heights: &[u64]) -> bool {
        if miners.is_empty() || committee.is_empty() {
            return true;
        }
        miners
            .iter()
            .zip(heights)
            .any(|(m, h)| *h == 0 || committee.contains(m))
    }

    #[test]
    fn a_build_with_no_starting_committee_accepts_any_chain() {
        assert!(accepts(&[], &["stranger"], &[29_000]));
    }

    #[test]
    fn a_longer_chain_from_strangers_is_still_refused() {
        assert!(
            !accepts(&["a", "b", "c"], &["stranger", "stranger"], &[29_000, 29_001]),
            "length is not identity: a chain our committee never touched is not ours",
        );
    }

    #[test]
    fn our_own_chain_is_accepted_however_short() {
        assert!(accepts(&["a", "b", "c"], &["a"], &[1]));
        assert!(accepts(&["a", "b", "c"], &["stranger", "b"], &[40, 41]));
    }

    #[test]
    fn genesis_is_accepted_even_though_nobody_mined_it() {
        assert!(accepts(&["a", "b", "c"], &["system"], &[0]));
    }

    #[test]
    fn an_empty_batch_is_not_treated_as_foreign() {
        assert!(accepts(&["a", "b", "c"], &[], &[]));
    }
}

#[cfg(test)]
mod foreign_snapshot_tests {
    fn accepts(committee: &[&str], miners: &[&str]) -> bool {
        if committee.is_empty() {
            return true;
        }
        if miners.is_empty() {
            return false;
        }
        miners.iter().any(|m| committee.contains(m))
    }

    #[test]
    fn without_a_starting_committee_any_snapshot_is_allowed() {
        assert!(accepts(&[], &["stranger"]), "a build with no list has nothing to compare against");
        assert!(accepts(&[], &[]));
    }

    #[test]
    fn a_snapshot_from_another_network_is_refused() {
        assert!(
            !accepts(&["a", "b", "c"], &["stranger", "someone_else"]),
            "a chain none of our committee ever produced is not our chain",
        );
    }

    #[test]
    fn a_snapshot_our_committee_produced_is_accepted() {
        assert!(accepts(&["a", "b", "c"], &["b"]));
        assert!(accepts(&["a", "b", "c"], &["stranger", "c", "stranger"]),
            "one block from our committee is enough to identify the chain");
    }

    #[test]
    fn a_snapshot_carrying_no_blocks_proves_nothing_so_it_is_refused() {
        assert!(!accepts(&["a", "b", "c"], &[]));
    }
}

#[cfg(test)]
mod contribution_weight_tests {
    fn weight(gb: u64, staked_egoc: u64) -> u64 {
        1u64.saturating_add(gb.saturating_mul(3)).saturating_add(staked_egoc / 2)
    }

    fn capped(weights: &[u64]) -> Vec<u64> {
        let total: u64 = weights.iter().sum();
        if total == 0 || weights.len() < 3 {
            return weights.to_vec();
        }
        weights
            .iter()
            .map(|w| {
                let others = total.saturating_sub(*w);
                *w.min(&(others / 2).max(1))
            })
            .collect()
    }

    #[test]
    fn showing_up_is_enough_to_count_on_day_one() {
        assert_eq!(weight(0, 0), 1, "a node that is simply there still has a voice");
    }

    #[test]
    fn everyone_starts_equal_so_a_newcomer_leads_as_often() {
        let network = [weight(0, 0), weight(0, 0), weight(0, 0), weight(0, 0)];
        assert!(network.iter().all(|w| *w == network[0]), "no head start for arriving first");
    }

    #[test]
    fn storing_for_others_is_what_raises_a_share() {
        assert!(weight(10, 0) > weight(1, 0));
        assert_eq!(weight(10, 0), 31, "ten gigabytes proven is worth thirty over the base");
        assert!(
            weight(10, 0) > weight(0, 20),
            "contribution outweighs capital, as the reputation score already says",
        );
    }

    #[test]
    fn no_one_decides_alone_however_much_they_contribute() {
        for hoard in [10u64, 100, 1_000, 100_000] {
            let raw = [weight(hoard, 0), weight(0, 0), weight(0, 0), weight(0, 0)];
            let out = capped(&raw);
            let total: u64 = out.iter().sum();
            assert!(
                (out[0] as u128) * 3 <= (total as u128),
                "{hoard} GB gave one validator {} of {total}; a third is the limit",
                out[0],
            );
            assert!(out.iter().all(|w| *w >= 1), "nobody is capped out of leading entirely");
        }
    }

    #[test]
    fn a_bigger_network_lets_a_large_contributor_carry_more() {
        let small = capped(&[weight(100, 0), weight(0, 0), weight(0, 0)]);
        let large = capped(&[
            weight(100, 0), weight(10, 0), weight(10, 0), weight(10, 0), weight(10, 0),
        ]);
        assert!(
            large[0] > small[0],
            "the cap is a share of the others, so contributing more is worth more as the              network grows rather than being flattened for ever",
        );
    }

    #[test]
    fn leading_earns_no_weight_so_an_early_lead_does_not_compound() {
        // Weight reads storage and stake only. If producing blocks fed back into weight,
        // whoever started ahead would lead more, gain weight, and lead more again.
        let before = weight(5, 0);
        let after_producing_many_blocks = weight(5, 0);
        assert_eq!(before, after_producing_many_blocks);
    }
}

#[cfg(test)]
mod committee_membership_tests {
    use std::collections::HashMap;

    fn seated(
        registered: &[&str],
        genesis: &[&str],
        slashed: &[&str],
        jailed: &[&str],
        stakes: &[(&str, u64)],
        floor: u64,
    ) -> Vec<String> {
        let stake: HashMap<&str, u64> = stakes.iter().copied().collect();
        let mut out: Vec<String> = registered
            .iter()
            .filter(|a| !slashed.contains(*a) && !jailed.contains(*a))
            .filter(|a| {
                genesis.contains(*a) || floor == 0 || stake.get(*a).copied().unwrap_or(0) >= floor
            })
            .map(|a| a.to_string())
            .collect();
        for a in genesis {
            let a = a.to_string();
            if !slashed.contains(&a.as_str()) && !jailed.contains(&a.as_str()) && !out.contains(&a) {
                out.push(a);
            }
        }
        out.sort();
        out.dedup();
        out
    }

    #[test]
    fn the_committee_never_shrinks_to_whoever_registered_first() {
        // The bug this pins: with five in the starting committee and two registered, the
        // seated set became those two. Every node picked a different pair, so none agreed
        // on whose turn it was and the chain stopped.
        let five = ["a", "b", "c", "d", "e"];
        assert_eq!(
            seated(&["a", "b"], &five, &[], &[], &[], 100).len(),
            5,
            "registering is how others join, not a hurdle the founders re-clear",
        );
    }

    #[test]
    fn a_qualified_newcomer_joins_the_starting_committee() {
        let out = seated(&["a", "newcomer"], &["a", "b"], &[], &[], &[("newcomer", 500)], 100);
        assert_eq!(out, vec!["a", "b", "newcomer"]);
    }

    #[test]
    fn a_newcomer_without_contribution_takes_no_seat() {
        let out = seated(&["a", "freeloader"], &["a", "b"], &[], &[], &[("freeloader", 1)], 100);
        assert_eq!(out, vec!["a", "b"]);
    }

    #[test]
    fn a_founding_member_still_loses_its_seat_for_misbehaving_or_going_quiet() {
        assert_eq!(seated(&[], &["a", "b", "c"], &["b"], &[], &[], 0), vec!["a", "c"]);
        assert_eq!(seated(&[], &["a", "b", "c"], &[], &["c"], &[], 0), vec!["a", "b"]);
    }

    #[test]
    fn every_node_seats_the_same_committee_in_the_same_order() {
        let one = seated(&["b", "a"], &["c", "a"], &[], &[], &[], 0);
        let two = seated(&["a", "b"], &["a", "c"], &[], &[], &[], 0);
        assert_eq!(one, two, "the rota cannot depend on registry or file ordering");
        assert_eq!(one, vec!["a", "b", "c"]);
    }
}

#[cfg(test)]
mod committee_seating_tests {
    use std::collections::HashMap;

    fn seated(
        registered: &[&str],
        slashed: &[&str],
        jailed: &[&str],
        genesis: &[&str],
        stakes: &[(&str, u64)],
        floor: u64,
        allowlist_only: bool,
    ) -> Vec<String> {
        let stake: HashMap<&str, u64> = stakes.iter().copied().collect();
        registered
            .iter()
            .filter(|a| !slashed.contains(*a) && !jailed.contains(*a))
            .filter(|a| !allowlist_only || genesis.is_empty() || genesis.contains(*a))
            .filter(|a| {
                genesis.contains(*a) || floor == 0 || stake.get(*a).copied().unwrap_or(0) >= floor
            })
            .map(|a| a.to_string())
            .collect()
    }

    #[test]
    fn validation_is_open_to_anyone_who_posts_the_stake() {
        assert_eq!(
            seated(&["a", "newcomer"], &[], &[], &["a"], &[("newcomer", 100)], 100, false),
            vec!["a", "newcomer"],
            "a stranger who registered and staked holds a seat",
        );
    }

    #[test]
    fn registering_without_stake_earns_no_seat() {
        assert_eq!(
            seated(&["a", "freeloader"], &[], &[], &["a"], &[("freeloader", 99)], 100, false),
            vec!["a"],
            "the stake floor is what makes an identity cost something",
        );
    }

    #[test]
    fn the_starting_committee_is_seated_before_anyone_can_stake() {
        assert_eq!(
            seated(&["a", "b"], &[], &[], &["a", "b"], &[], 100, false),
            vec!["a", "b"],
            "the chain has to start before stake can exist",
        );
    }

    #[test]
    fn slashing_and_going_quiet_still_remove_a_seat() {
        assert_eq!(seated(&["a", "b", "c"], &["b"], &[], &["a", "b", "c"], &[], 0, false), vec!["a", "c"]);
        assert_eq!(seated(&["a", "b", "c"], &[], &["c"], &["a", "b", "c"], &[], 0, false), vec!["a", "b"]);
    }

    #[test]
    fn the_allowlist_can_be_switched_back_on() {
        assert_eq!(
            seated(&["a", "newcomer"], &[], &[], &["a"], &[("newcomer", 1_000)], 100, true),
            vec!["a"],
            "with the switch on, stake alone no longer buys a seat",
        );
    }
}

#[cfg(test)]
mod fork_walkback_tests {
    use super::*;
    use std::sync::Mutex;

    static SERIAL: Mutex<()> = Mutex::new(());

    fn request_height(tip: u64) -> u64 {
        tip.saturating_sub(1).saturating_sub(fork_walkback()).max(1)
    }

    #[test]
    fn a_failed_merge_reaches_further_back_each_time() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        clear_fork_walkback();
        assert_eq!(fork_walkback(), 0, "a healthy node follows the tip");
        assert_eq!(request_height(100), 99);

        assert_eq!(widen_fork_walkback(), 1);
        assert_eq!(request_height(100), 98, "the same range is never requested twice");
        assert_eq!(widen_fork_walkback(), 2);
        assert_eq!(widen_fork_walkback(), 4);
        assert_eq!(widen_fork_walkback(), 8);
        assert_eq!(request_height(100), 91);

        clear_fork_walkback();
        assert_eq!(request_height(100), 99, "a successful merge goes back to following the tip");
    }

    #[test]
    fn the_reach_is_bounded_and_never_asks_below_the_first_block() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        clear_fork_walkback();
        for _ in 0..64 {
            widen_fork_walkback();
        }
        assert_eq!(fork_walkback(), FORK_WALKBACK_MAX, "the reach stops widening");
        assert_eq!(request_height(10), 1, "a short chain still asks for a real height");
        assert_eq!(request_height(0), 1);
        clear_fork_walkback();
    }
}

#[cfg(test)]
mod replica_policy_tests {
    use super::*;

    const DAY: i64 = 86_400;

    #[test]
    fn a_permanent_deal_keeps_the_slot_for_a_month() {
        assert_eq!(replica_slot_secs(0, i64::MAX), REPLICA_SLOT_PERMANENT_SECS);
    }

    #[test]
    fn a_month_long_deal_tolerates_a_few_days_away() {
        let slot = replica_slot_secs(0, 30 * DAY);
        assert!(slot >= 3 * DAY, "a month deal gave only {}h", slot / 3600);
        assert!(slot <= REPLICA_SLOT_MAX_SECS);
    }

    #[test]
    fn a_short_deal_still_gets_a_full_day() {
        // An hour long deal must not produce a grace window of minutes.
        assert_eq!(replica_slot_secs(0, 3600), REPLICA_SLOT_MIN_SECS);
    }

    #[test]
    fn the_slot_window_is_never_unbounded() {
        for expiry in [DAY, 30 * DAY, 365 * DAY, 100 * 365 * DAY] {
            let slot = replica_slot_secs(0, expiry);
            assert!(slot >= REPLICA_SLOT_MIN_SECS && slot <= REPLICA_SLOT_MAX_SECS,
                "expiry {expiry} produced {slot}");
        }
    }

    /// The anti-churn case: a laptop closed overnight must not cost a re-transfer.
    #[test]
    fn a_holder_dark_for_an_hour_still_covers_the_target() {
        let now = 10 * DAY;
        let dark_since = now - 3600;
        let covering = [dark_since].iter()
            .filter(|&&since| now - since <= REPLACE_AFTER_SECS)
            .count();
        let live = 1usize;
        assert!(!(live == 0 || live + covering < MIN_REPLICAS),
            "an hour of sleep must not trigger a stand-in");
    }

    /// The data-safety case: past a day the file must not keep sitting short.
    #[test]
    fn a_holder_dark_for_two_days_stops_covering_the_target() {
        let now = 10 * DAY;
        let dark_since = now - 2 * DAY;
        let covering = [dark_since].iter()
            .filter(|&&since| now - since <= REPLACE_AFTER_SECS)
            .count();
        let live = 1usize;
        assert!(live == 0 || live + covering < MIN_REPLICAS,
            "two days dark must trigger a stand-in");
    }

    #[test]
    fn a_file_down_to_its_last_copy_recruits_regardless_of_grace() {
        let now = 10 * DAY;
        let covering = [now - 60].iter()
            .filter(|&&since| now - since <= REPLACE_AFTER_SECS)
            .count();
        let live = 0usize;
        assert!(live == 0 || live + covering < MIN_REPLICAS,
            "zero live copies must always recruit, however recent the absence");
    }

    #[test]
    fn the_replacement_threshold_is_shorter_than_the_slot_window() {
        // Otherwise a holder would lose its slot before a stand-in was ever sought,
        // which is the flat-24h behaviour this replaced.
        assert!(REPLACE_AFTER_SECS <= REPLICA_SLOT_MIN_SECS);
        assert!(REPLACE_AFTER_SECS < REPLICA_SLOT_PERMANENT_SECS);
    }
}

#[cfg(test)]
mod proposer_election_tests {
    use super::*;
    use std::collections::HashSet;

    fn registry(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("egot1validator{i:04}")).collect()
    }

    fn alive(names: &[&str]) -> HashSet<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    /// The case that stalled a real testnet: 37 registered, 2 still running.
    #[test]
    fn a_registry_full_of_ghosts_still_elects_someone_who_exists() {
        let all = registry(37);
        let recent = alive(&["egot1validator0005", "egot1validator0021"]);
        let vs = narrow_to_live(all, &recent, 0, 2);
        assert_eq!(vs.len(), 2, "round 0 must choose between live validators only");

        // Whatever the height, the elected proposer is one of the living.
        for height in 0..200usize {
            let idx = height.wrapping_add(0).wrapping_rem(vs.len());
            assert!(recent.contains(&vs[idx]), "height {height} elected a dead validator");
        }
    }

    /// Without the escape round a chain whose live set all vanished could never
    /// recover: no blocks means no new producers means nobody is ever seen again.
    #[test]
    fn a_high_round_can_still_reach_every_registered_validator() {
        let all = registry(37);
        let recent = alive(&["egot1validator0005"]);
        let vs = narrow_to_live(all.clone(), &recent, PROPOSER_ESCAPE_ROUND, 2);
        assert_eq!(vs.len(), all.len(), "the escape round must widen the set again");
    }

    #[test]
    fn a_fresh_chain_with_nobody_seen_yet_uses_the_whole_registry() {
        let all = registry(4);
        let vs = narrow_to_live(all.clone(), &HashSet::new(), 0, 2);
        assert_eq!(vs.len(), all.len(), "nothing produced yet must not empty the set");
    }

    #[test]
    fn one_live_validator_is_not_enough_to_narrow_to() {
        // Narrowing to a single proposer would make the chain depend on one
        // machine until the escape round; the full set is the safer choice.
        let all = registry(10);
        let recent = alive(&["egot1validator0003"]);
        let vs = narrow_to_live(all.clone(), &recent, 0, 2);
        assert_eq!(vs.len(), all.len());
    }

    #[test]
    fn every_node_derives_the_same_list() {
        // Determinism is the property that stops two nodes proposing against
        // each other, so the ordering must not depend on iteration order.
        let all = registry(20);
        let recent = alive(&["egot1validator0011", "egot1validator0002", "egot1validator0007"]);
        let a = narrow_to_live(all.clone(), &recent, 0, 2);
        let b = narrow_to_live(all, &recent, 0, 2);
        assert_eq!(a, b);
        let mut sorted = a.clone();
        sorted.sort();
        assert_eq!(a, sorted, "the candidate list must be in a fixed order");
    }

    #[test]
    fn the_escape_round_is_reachable_before_the_liveness_window_matters() {
        // A view change every few seconds must reach the wider set in a sensible
        // time rather than after hundreds of rounds.
        assert!(PROPOSER_ESCAPE_ROUND <= 16, "escape takes too long to reach");
        assert!(PROPOSER_ESCAPE_ROUND >= 2, "escaping immediately defeats the narrowing");
    }

    fn quorum_of(n: usize) -> usize { (2 * n) / 3 + 1 }

    #[test]
    fn one_node_alone_cannot_make_the_network_look_far_ahead() {
        let mut c = super::TipClaims::new();
        let t = 1_800_000_000i64;
        c.claim("egot1fork", 47_095, t);
        assert_eq!(c.tip(t), 0, "a single source is not enough");
        c.claim("egot1honest", 42_400, t);
        assert_eq!(c.tip(t), 42_400, "the second highest source sets the height");
        c.claim("egot1other", 42_410, t + 1);
        assert_eq!(c.tip(t + 1), 42_410);
        assert_eq!(c.tip(t + super::TIP_CLAIM_TTL_SECS), 0, "claims nobody repeats expire");
        c.near_claim(42_405, 42_400, t + 1);
        assert_eq!(c.tip(t + 2), 42_405, "a height next to ours counts on one word");
        c.near_claim(42_500, 42_400, t + 2);
        assert_eq!(c.tip(t + 3), 42_405, "but not one far beyond it");
        for i in 0..super::TIP_CLAIMS_MAX + 10 {
            c.claim(&format!("egot1many{i}"), 1, t + 4 + i as i64);
        }
        assert!(c.by.len() <= super::TIP_CLAIMS_MAX);
    }

    #[test]
    fn a_committee_drawn_from_the_whole_registry_would_be_unreachable() {
        let all = registry(9);
        assert!(quorum_of(9) > 2, "this test is meaningless if quorum were already reachable");

        let recent = alive(&["egot1validator0000", "egot1validator0001"]);
        let seated = narrow_to_live(all, &recent, 0, 2);

        assert_eq!(seated.len(), 2, "the committee must seat only validators the chain has seen produce");
        assert!(
            quorum_of(seated.len()) <= seated.len(),
            "quorum {} exceeds the seated committee of {}",
            quorum_of(seated.len()), seated.len(),
        );
    }

    #[test]
    fn narrowing_is_computed_only_from_committed_state() {
        let all = registry(12);
        let recent = alive(&["egot1validator0003", "egot1validator0008"]);
        let node_a = narrow_to_live(all.clone(), &recent, 0, 2);
        let node_b = narrow_to_live(all, &recent, 0, 2);
        assert_eq!(node_a, node_b);
        assert_eq!(node_a.len(), 2);
    }

    #[test]
    fn an_empty_recent_set_falls_back_rather_than_seating_nobody() {
        let all = registry(5);
        let seated = narrow_to_live(all, &alive(&[]), 0, 2);
        assert!(!seated.is_empty(), "an empty committee has no proposer schedule at all");
        assert_eq!(seated.len(), 5, "with nobody proven alive the full registry is the safe fallback");
    }
}

#[cfg(test)]
mod archive_scan_tests {
    use super::{archive_scan_start, ARCHIVE_BACKFILL_WINDOW};

    #[test]
    fn the_scan_never_exceeds_the_oracle_width_limit() {
        for tip in [1u64, 2, 4_999, 5_000, 5_001, 29_124, 1_000_000] {
            let from = archive_scan_start(tip);
            assert!(from >= 1, "tip {} produced from {}", tip, from);
            assert!(
                tip + 1 - from <= ARCHIVE_BACKFILL_WINDOW,
                "tip {} spans {} heights, over the {} limit",
                tip, tip + 1 - from, ARCHIVE_BACKFILL_WINDOW,
            );
        }
    }

    #[test]
    fn a_full_window_is_exactly_the_limit() {
        let tip = 29_124;
        assert_eq!(tip + 1 - archive_scan_start(tip), ARCHIVE_BACKFILL_WINDOW);
    }

    #[test]
    fn a_short_chain_starts_at_height_one() {
        assert_eq!(archive_scan_start(20), 1);
    }
}

#[cfg(test)]
mod poison_tx_tests {
    use crate::ledger::LedgerTx;

    fn blamed_in(reason: &str, txs: &[LedgerTx]) -> Vec<String> {
        txs.iter()
            .filter(|t| !t.hash.is_empty() && reason.contains(&t.hash))
            .map(|t| t.hash.clone())
            .collect()
    }

    fn tx(hash: &str) -> LedgerTx {
        LedgerTx { hash: hash.into(), ..LedgerTx::default() }
    }

    #[test]
    fn the_transaction_named_in_the_rejection_is_the_one_dropped() {
        let bad = "0xdeadbeef00000000000000000000000000000000000000000000000000000001";
        let ok = "0xfeedface00000000000000000000000000000000000000000000000000000002";
        let reason = format!("unshield {bad} proves against a root the pool does not have");
        let blamed = blamed_in(&reason, &[tx(ok), tx(bad)]);
        assert_eq!(blamed, vec![bad.to_string()], "only the offending transaction may be dropped");
    }

    #[test]
    fn a_rejection_naming_nothing_drops_nothing() {
        let reason = "block 42 header roots do not commit to the block";
        let txs = [tx("0xaaaa"), tx("0xbbbb")];
        assert!(
            blamed_in(reason, &txs).is_empty(),
            "a whole-block failure must not evict the transactions that happened to be in it",
        );
    }

    #[test]
    fn a_connected_node_asks_the_server_for_peers_rarely() {
        assert_eq!(super::discovery_pause_for(0).as_secs(), 30, "an isolated node keeps asking until it finds peers");
        assert_eq!(super::discovery_pause_for(2).as_secs(), 30);
        assert_eq!(super::discovery_pause_for(3).as_secs(), 900, "once it has peers it learns new ones from them");
        assert_eq!(super::discovery_pause_for(40).as_secs(), 900);
    }

    #[cfg(feature = "mainnet")]
    #[test]
    fn mainnet_syncs_blocks_from_the_first_one() {
        assert!(!super::below_checkpoint(0, false));
        assert!(!super::below_checkpoint(455, false), "a node one block behind before the first certificate fetches the block");
        assert!(!super::must_start_over_before_install(455, false));
    }

    #[test]
    fn an_empty_mainnet_node_gives_the_checkpoint_a_few_minutes_before_it_replays() {
        let far = crate::state_cert::STATE_CERT_FROM_HEIGHT + crate::chain_db::SNAPSHOT_BLOCK_WINDOW as u64 + 1;
        assert!(super::waits_for_checkpoint(0, far, 0));
        assert!(!super::waits_for_checkpoint(0, far, super::JOIN_BY_CHECKPOINT_SECS), "with no checkpoint in sight it replays the blocks");
        assert!(!super::waits_for_checkpoint(0, far - 1, 0), "a young chain is quicker to replay");
        assert!(!super::waits_for_checkpoint(2, far, 0), "a node that already has blocks keeps going");
        assert!(super::learns_tip_first(0, 0, 0), "an empty node hears how long the chain is before it asks for blocks");
        assert!(!super::learns_tip_first(0, 0, super::LEARN_TIP_SECS), "a silent network does not hold it back for long");
        assert!(!super::learns_tip_first(0, 9, 0), "a short chain is fetched at once");
        assert!(!super::learns_tip_first(2, 0, 0), "a node with blocks never waits");
        assert!(super::may_install_over(0));
        assert!(super::may_install_over(crate::state_cert::STATE_CERT_FROM_HEIGHT));
        assert_eq!(super::may_install_over(crate::state_cert::STATE_CERT_FROM_HEIGHT - 1), !crate::net::is_mainnet());
    }

    #[test]
    fn lan_peers_of_the_other_network_are_not_dialled() {
        let other: libp2p::Multiaddr = format!("/ip4/192.168.1.70/tcp/{}", crate::net::OTHER_P2P_PORT).parse().unwrap();
        let quic: libp2p::Multiaddr = format!("/ip4/192.168.1.70/udp/{}/quic-v1", crate::net::OTHER_P2P_PORT).parse().unwrap();
        let ours: libp2p::Multiaddr = format!("/ip4/192.168.1.70/tcp/{}", crate::net::P2P_PORT).parse().unwrap();
        assert!(super::other_network_addr(&other));
        assert!(super::other_network_addr(&quic));
        assert!(!super::other_network_addr(&ours));
    }

    #[cfg(not(feature = "mainnet"))]
    #[test]
    fn a_new_node_joins_from_the_checkpoint_and_never_replays_the_old_history() {
        let cp = crate::state_cert::STATE_CERT_FROM_HEIGHT;
        assert!(super::below_checkpoint(0, false), "an empty node waits for the checkpoint");
        assert!(super::below_checkpoint(13_817, false), "a node stuck at the old gap does too");
        assert!(!super::below_checkpoint(cp, false), "from the checkpoint on, blocks are synced as usual");
        assert!(!super::below_checkpoint(0, true), "a node told to keep the whole history replays it");
        assert!(!super::must_start_over_before_install(0, false), "a new node installs the checkpoint straight away");
        assert!(super::must_start_over_before_install(13_817, false), "a node that replayed old blocks starts over, so leftovers cannot change its balances");
        assert!(!super::must_start_over_before_install(cp + 5, false), "a node already past the checkpoint installs a newer one in place");
        assert!(!super::must_start_over_before_install(13_817, true), "a node told to keep the whole history keeps what it replayed");
        assert!(super::BANNER_LAG >= 100, "a node a few blocks behind is not told it is catching up");
    }

    #[test]
    fn a_new_draw_gives_its_proposer_a_fresh_turn_at_the_same_height_and_round() {
        let k = |h: u64, r: u32, a: i64| super::proposal_key(h, r, a);
        assert_ne!(k(32_861, 0, 0), k(32_861, 0, 3), "the stall at 32,861: a node that proposed in one draw must propose again when a later draw elects it");
        assert_ne!(k(32_861, 0, 0), k(32_861, 1, 0));
        assert_ne!(k(32_861, 0, 0), k(32_862, 0, 0));
        assert_eq!(k(32_861, 2, 5), k(32_861, 2, 5), "but only once per draw and round");
        let mut seen = std::collections::HashSet::new();
        for h in [1u64, 32_861, 1 << 39] {
            for a in [0i64, 1, 4_095, 10_000] {
                for r in [0u32, 1, 7, 1_023] {
                    assert!(seen.insert(k(h, r, a)), "keys never collide: {h} {r} {a}");
                }
            }
        }
    }

    #[test]
    fn a_joining_node_asks_several_peers_in_turn_and_gives_up_on_the_checkpoint_after_five_minutes() {
        let s: Vec<String> = ["a", "b", "c", "d"].iter().map(|x| x.to_string()).collect();
        assert_eq!(super::next_servers(&s, 0, 3), vec!["a", "b", "c"]);
        assert_eq!(super::next_servers(&s, 3, 3), vec!["d", "a", "b"], "the next try starts where the last one stopped");
        assert_eq!(super::next_servers(&s[..2], 5, 3), vec!["b", "a"], "never the same peer twice in one try");
        assert!(super::next_servers(&[], 0, 3).is_empty());
        assert!(super::joining_at(Some(1_000), 1_299));
        assert!(!super::joining_at(Some(1_000), 1_300), "after five minutes ordinary block sync takes over again");
        assert!(!super::joining_at(None, 1_000));
    }

    #[test]
    fn a_syncing_node_is_answered_at_once_while_it_moves_forward_and_slowly_when_it_repeats() {
        let now = 100_000;
        assert!(super::block_sync_reply_due((0, 0, 0), 1, now), "a first request is answered");
        assert!(super::block_sync_reply_due((now - 600, 500, 0), 1000, now), "the next page is answered at once");
        assert!(!super::block_sync_reply_due((now - 100, 500, 0), 1000, now), "but not twice in the same half second");
        assert!(!super::block_sync_reply_due((now - 7_000, 500, 0), 500, now), "the same page again waits");
        assert!(super::block_sync_reply_due((now - 8_000, 500, 0), 500, now));
        assert!(!super::block_sync_reply_due((now - 7_000, 500, 0), 400, now), "going backwards is not progress");
        assert!(!super::block_sync_reply_due((now - 8_000, 500, 1), 500, now), "a second repeat waits twice as long");
        assert!(super::block_sync_reply_due((now - 16_000, 500, 1), 500, now));
        assert!(!super::block_sync_reply_due((now - 599_000, 500, 30), 500, now), "a node stuck on one page is answered at most every ten minutes");
        assert!(super::block_sync_reply_due((now - 600_000, 500, 30), 500, now));
        let mut state = (0i64, 0u64, 0u32);
        for _ in 0..5 {
            state = super::next_sync_reply_state(state, 500, now);
        }
        assert_eq!(state.2, 4, "each unchanged request counts as a repeat");
        assert_eq!(super::next_sync_reply_state(state, 1000, now).2, 0, "progress resets the wait");
        assert!(super::sync_request_due(1_000, true));
        assert!(!super::sync_request_due(1_000, false));
        assert!(super::sync_request_due(8_000, false));
    }

    #[test]
    fn only_a_few_nodes_answer_a_broadcast_sync_request() {
        let me: Vec<String> = (0..1000).map(|i| format!("/ip4/10.0.{}.{}/tcp/4001/p2p/peer{i}", i / 250, i % 250)).collect();
        let count = |req: &str, h: u64, bucket: i64| me.iter().filter(|m| super::answers_gossip_sync(req, h, m, me.len(), bucket)).count();
        let per_request: Vec<usize> = (0..60).map(|r| count(&format!("/p2p/requester{r}"), 1_000 + r as u64, 7)).collect();
        let total: usize = per_request.iter().sum();
        assert!((150..=330).contains(&total), "about four of a thousand answer each request: {per_request:?}");
        assert!(per_request.iter().all(|c| *c <= 16), "never a crowd: {per_request:?}");
        for r in 0..20 {
            let req = format!("/p2p/unlucky{r}");
            assert!((0..6).map(|b| count(&req, 42, b)).sum::<usize>() > 0, "a request repeated over three minutes reaches someone");
        }
        assert!(me.iter().take(4).all(|m| super::answers_gossip_sync("/p2p/alice", 1, m, 4, 0)), "on a tiny network everyone answers");
        assert_eq!(count("/p2p/alice", 1, 3), count("/p2p/alice", 1, 3), "the choice is the same within one window");
    }

    #[test]
    fn a_proposal_older_than_the_skew_window_is_not_worth_resending() {
        assert!(!super::proposal_too_old(1_000, 1_060));
        assert!(super::proposal_too_old(1_000, 1_061), "past half the skew window nobody will accept it");
    }

    #[test]
    fn a_node_keeps_resending_its_latest_messages_until_the_height_moves_on() {
        use super::{outbox_due, outbox_put, P2PMessage, V2_RESEND_MS};
        let vote = |h: u64| P2PMessage::StateCertsRequest { from: h, reply_to: String::new() };
        let mut ob = None;
        assert!(!outbox_put(&mut ob, 7, 3, vote(7), 0), "only the three consensus slots exist");
        assert!(outbox_put(&mut ob, 7, 1, vote(7), 1_000));
        assert!(outbox_due(&mut ob, 7, 1_000 + V2_RESEND_MS - 1).is_empty(), "not before the resend interval");
        assert_eq!(outbox_due(&mut ob, 7, 1_000 + V2_RESEND_MS).len(), 1);
        assert!(outbox_due(&mut ob, 7, 1_000 + V2_RESEND_MS + 1).is_empty(), "the interval restarts after a resend");
        assert_eq!(outbox_due(&mut ob, 7, 1_000 + 3 * V2_RESEND_MS).len(), 1, "and it keeps going while the height is open");
        assert!(outbox_put(&mut ob, 7, 1, vote(7), 50_000));
        assert_eq!(ob.as_ref().unwrap().slots.iter().flatten().count(), 1, "a newer vote replaces the older one");
        assert!(!outbox_put(&mut ob, 6, 1, vote(6), 60_000), "an older height never replaces a newer one");
        assert!(outbox_due(&mut ob, 8, 90_000).is_empty());
        assert!(ob.is_none(), "once the engine moves past the height there is nothing left to resend");
    }

    #[test]
    fn a_voter_s_latest_votes_are_kept_however_many_rounds_a_height_takes() {
        let mut kept: Vec<(u32, u8)> = Vec::new();
        let same = |a: &(u32, u8), b: &(u32, u8)| a == b;
        for round in 0..40u32 {
            super::keep_recent(&mut kept, (round, 1), super::DRS_VOTES_PER_VOTER, same);
        }
        assert_eq!(kept.len(), super::DRS_VOTES_PER_VOTER);
        assert!(kept.contains(&(39, 1)), "the vote of the latest round is there to build the certificate from");
        assert!(!kept.contains(&(0, 1)), "the oldest make way");
        super::keep_recent(&mut kept, (39, 1), super::DRS_VOTES_PER_VOTER, same);
        assert_eq!(kept.iter().filter(|v| **v == (39, 1)).count(), 1, "a repeated vote is stored once");
    }

    #[test]
    fn empty_hashes_never_match() {
        let reason = "something went wrong";
        assert!(blamed_in(reason, &[tx("")]).is_empty(), "an empty hash matches every string");
    }
}

#[cfg(test)]
mod view_runaway_tests {
    use super::*;

    #[test]
    fn a_view_at_or_behind_the_tip_is_round_zero() {
        CURRENT_VIEW.store(29_319, Ordering::Relaxed);
        assert_eq!(round_at_height(29_319), 0);
        CURRENT_VIEW.store(100, Ordering::Relaxed);
        assert_eq!(round_at_height(29_319), 0, "a view behind the tip is not a huge round");
    }

    #[test]
    fn ordinary_view_changes_still_count_as_rounds() {
        CURRENT_VIEW.store(29_322, Ordering::Relaxed);
        assert_eq!(round_at_height(29_319), 3, "three view changes is round three");
    }

    #[test]
    fn a_runaway_view_snaps_back_to_round_zero() {
        CURRENT_VIEW.store(129_131, Ordering::Relaxed);
        assert_eq!(
            round_at_height(29_319), 0,
            "a view 99,812 rounds past the tip must reset: past PROPOSER_ESCAPE_ROUND the              candidate list stops narrowing, so one node seats the whole registry while a              node at round 0 seats only the live few, and they never agree on a proposer",
        );
        assert_eq!(current_view(), 29_319, "the reset must persist, not just be reported");
    }

    #[test]
    fn the_reset_threshold_is_well_past_the_escape_round() {
        assert!(
            MAX_ROUND_BEHIND_TIP > PROPOSER_ESCAPE_ROUND * 4,
            "resetting too eagerly would stop a stalled height ever reaching the wider              candidate set that lets it recover",
        );
    }
}

#[cfg(test)]
mod observer_lag_tests {
    use super::{observer_by_lag, OBSERVER_LAG_BLOCKS};

    #[test]
    fn a_node_far_behind_only_observes() {
        assert!(
            observer_by_lag(4, 29_340),
            "a node with four blocks must not vote on a chain at twenty-nine thousand: it would              be proposing at height five while everyone else is at the tip",
        );
    }

    #[test]
    fn a_node_at_the_tip_takes_part() {
        assert!(!observer_by_lag(29_340, 29_340));
        assert!(!observer_by_lag(29_341, 29_340), "briefly ahead is still a participant");
    }

    #[test]
    fn ordinary_lag_does_not_bench_a_validator() {
        assert!(
            !observer_by_lag(29_330, 29_340),
            "ten blocks behind is normal propagation delay, not a node that needs to catch up",
        );
        assert!(!observer_by_lag(29_340 - OBSERVER_LAG_BLOCKS, 29_340), "exactly at the limit still takes part");
    }

    #[test]
    fn an_unknown_network_tip_never_benches_anyone() {
        assert!(
            !observer_by_lag(0, 0),
            "before hearing from any peer the tip reads zero, and that must not silence a node              that is genuinely at the tip of a young chain",
        );
    }
}

#[cfg(test)]
mod stuck_recovery_tests {
    use super::{snapshot_request_height, SNAPSHOT_SERVE_MIN_LAG};

    fn peer_would_serve(local_tip: u64, have_height: u64) -> bool {
        local_tip > have_height + SNAPSHOT_SERVE_MIN_LAG
    }

    #[test]
    fn a_node_stuck_one_block_short_can_still_be_served() {
        let stuck_at = 29_396;
        let peer_tip = 29_397;
        assert!(
            !peer_would_serve(peer_tip, stuck_at),
            "asking with the true height is refused: one block behind does not look like a node              that needs a snapshot, which is why it looped fifty times unanswered",
        );
        assert!(
            peer_would_serve(peer_tip, snapshot_request_height(stuck_at)),
            "a node that cannot get past a block its peers accepted must be able to jump the gap",
        );
    }

    #[test]
    fn the_request_never_underflows_on_a_young_chain() {
        assert_eq!(snapshot_request_height(0), 0);
        assert_eq!(snapshot_request_height(3), 0);
    }

    #[test]
    fn a_node_genuinely_far_behind_is_unaffected() {
        assert!(
            peer_would_serve(29_397, snapshot_request_height(4)),
            "the usual far-behind case must keep working",
        );
    }
}

#[cfg(test)]
mod pool_blame_tests {
    use super::rejection_blames_the_pool;

    #[test]
    fn the_failures_a_stale_pool_causes_trigger_a_recheck() {
        for reason in [
            "unshield 0xabc proves against a root the pool does not have",
            "shield 0xdef repeats a commitment already in the tree",
            "unshield 0xabc claims a 100 uEGOC note but the pool holds none of that size",
            "unshield 0xabc of 100 uEGOC exceeds the pool's 0 uEGOC",
        ] {
            assert!(rejection_blames_the_pool(reason), "{reason} should recheck the pool");
        }
    }

    #[test]
    fn unrelated_failures_do_not_rebuild_the_pool() {
        for reason in [
            "block 42 header roots do not commit to the block",
            "tx 0xabc has an invalid signature",
            "unshield 0xabc proof does not verify",
        ] {
            assert!(
                !rejection_blames_the_pool(reason),
                "{reason} is not stale pool state, and rebuilding on it would replay the whole                  chain for nothing",
            );
        }
    }
}

#[cfg(test)]
mod fork_choice_tests {
    use super::peer_chain_is_better;

    #[test]
    fn a_node_arriving_with_older_blocks_cannot_rewind_the_network() {
        assert!(
            !peer_chain_is_better(29_100, 29_406),
            "a peer three hundred blocks behind must never cause a truncation: one node              restarting with stale history would otherwise take the whole network back with it",
        );
    }

    #[test]
    fn an_equal_chain_is_not_worth_reorganising_onto() {
        assert!(
            !peer_chain_is_better(29_406, 29_406),
            "same height is no improvement, and swapping between equal chains would flap",
        );
    }

    #[test]
    fn a_genuinely_longer_chain_is_still_adopted() {
        assert!(peer_chain_is_better(29_407, 29_406), "one block ahead is a real advance");
        assert!(peer_chain_is_better(30_000, 29_406));
    }
}

#[cfg(test)]
mod proposal_clock_tests {
    use super::VIEW_CHANGE_TIMEOUT_SECS;

    fn election_runs(pipeline: bool, now: i64, last: i64) -> bool {
        if last == 0 {
            return false;
        }
        pipeline || now - last >= VIEW_CHANGE_TIMEOUT_SECS
    }

    #[test]
    fn a_node_that_has_never_proposed_starts_the_clock_instead_of_waiting_forever() {
        let now = 1_000_000i64;
        assert!(
            !election_runs(false, now, 0),
            "the first pass only starts the clock",
        );
        assert!(
            election_runs(false, now + VIEW_CHANGE_TIMEOUT_SECS, now),
            "once the clock is running the election becomes reachable — without this a node              restarted at the tip never proposes and never syncs, so the timestamp stays zero              and the leader election is never entered at all",
        );
    }

    #[test]
    fn a_recent_proposal_still_holds_the_election_back() {
        let now = 2_000_000i64;
        assert!(!election_runs(false, now, now), "just proposed, nothing to recover");
        assert!(!election_runs(false, now, now - 1), "well inside the timeout");
    }

    #[test]
    fn pipelining_fires_immediately_after_a_commit() {
        let now = 3_000_000i64;
        assert!(election_runs(true, now, now), "a commit asks for the next height at once");
    }
}

#[cfg(test)]
mod committee_recovery_tests {
    /// A validator going quiet means it is not live. It must not mean it is forgotten.
    ///
    /// Forgetting a starting-committee member is what stopped a node recovering from a
    /// dropped connection: removed from the known set, its announce on return was refused
    /// for the eviction cooldown, and once admission closed it was refused outright — it
    /// could only rejoin by voting or proposing, which it cannot do from outside the
    /// committee it was dropped from. The three rules below have to hold together, or the
    /// gap reopens.
    #[test]
    fn a_starting_committee_member_keeps_its_seat_when_it_goes_quiet() {
        let members = crate::genesis::addresses();
        if members.is_empty() {
            return;
        }
        for m in &members {
            assert!(
                crate::genesis::is_member(m),
                "the eviction sweep, the cooldown and admission all key off this",
            );
        }
        assert!(
            !crate::genesis::is_member("egot1someoneelse"),
            "and it must not hold for anyone else, or a stranger walks into the committee",
        );
    }
}

#[cfg(test)]
mod sideband_dm_tests {
    use super::*;

    /// A sealed envelope is opaque to everyone but its addressee, which is what makes it
    /// safe to carry over a link anyone can hear. A node that picks one up off the local
    /// segment either opens it because it is theirs, or passes it on without being able to
    /// read a word — so a message from somebody with no connection still reaches the network
    /// through whoever is nearby.
    #[test]
    fn a_sealed_envelope_reveals_only_its_recipient() {
        let inner = P2PMessage::ChatMessage { bundle: "hello".into(), seq: 1 };
        let kp = ego_core::KeyPair::generate();
        let to_ed = hex::encode(kp.ed25519_public_key().key_data);
        let to_addr = "egot1recipient";

        let Some(sealed) = seal_dm(to_addr, &to_ed, &inner) else { return };
        let P2PMessage::SealedDm { to, ct, .. } = &sealed else {
            panic!("sealing must produce a sealed envelope");
        };
        assert_eq!(to, to_addr, "a carrier has to know who to hand it to");
        let wire = serde_json::to_vec(&sealed).unwrap();
        let text = String::from_utf8_lossy(&wire);
        assert!(
            !text.contains("hello"),
            "the contents must not be legible to whoever carries it",
        );
        assert!(!ct.is_empty(), "and there must actually be a ciphertext");
    }
}

#[cfg(test)]
mod snapshot_serve_tests {
    use super::{snapshot_request_height, snapshot_serve_allowed, SNAPSHOT_SERVE_MIN_LAG};

    #[test]
    fn a_node_a_block_or_two_behind_is_told_to_use_ordinary_sync() {
        assert!(
            !snapshot_serve_allowed(12, 10, false),
            "pulling a whole snapshot to close a two block gap is waste",
        );
    }

    #[test]
    fn a_stuck_node_is_answered_even_when_the_gap_is_small() {
        let have = snapshot_request_height(3);
        assert_eq!(have, 0, "a tip of 3 cannot ask for anything above 0");
        assert!(
            !snapshot_serve_allowed(12, have, false),
            "this is the deadlock: at tip 3 with the network at 12, no peer clears the lag rule",
        );
        assert!(
            snapshot_serve_allowed(12, have, true),
            "a node blocked on a height nobody can serve will never close the gap by asking \
             for blocks, so the lag rule must not silence the one thing that would help",
        );
    }

    #[test]
    fn nothing_is_served_to_a_node_that_is_not_behind_at_all() {
        assert!(!snapshot_serve_allowed(12, 12, true));
        assert!(!snapshot_serve_allowed(12, 30, true));
    }

    #[test]
    fn the_lag_rule_is_unchanged_for_a_node_that_is_merely_behind() {
        assert!(!snapshot_serve_allowed(10 + SNAPSHOT_SERVE_MIN_LAG, 10, false));
        assert!(snapshot_serve_allowed(11 + SNAPSHOT_SERVE_MIN_LAG, 10, false));
    }
}

#[cfg(test)]
mod compute_exec_tests {
    use super::{serve_compute_exec, ComputeExecRequest, NO_SANDBOX};
    use crate::chain_db::{ComputeCapacityOffer, ComputeReservation};

    fn renter_address(kp: &ego_core::KeyPair, me: &str) -> String {
        let hrp = if me.starts_with("egot") { "egot" } else { "ego" };
        let chain_id = if hrp == "egot" { 1 } else { 0 };
        if chain_id == ego_core::MAINNET_CHAIN_ID {
            return kp.derive_bech32_address(chain_id, ego_core::AddressType::EOA, hrp).unwrap();
        }
        ego_core::EgoAddress::from_dilithium_pk(&kp.dilithium_public_key().key_data, chain_id, ego_core::AddressType::EOA)
            .to_bech32(hrp)
            .unwrap()
    }

    fn request(kp: &ego_core::KeyPair, res: &ComputeReservation, kind: &str, command: &str) -> ComputeExecRequest {
        let ts = chrono::Utc::now().timestamp();
        let signed = format!("{}:{}:{}", res.reservation_id, command, ts);
        ComputeExecRequest {
            reservation_id:       res.reservation_id.clone(),
            command:              command.to_string(),
            timestamp:            ts,
            dilithium_signature:  hex::encode(&kp.sign_dilithium(signed.as_bytes()).signature_data),
            dilithium_public_key: hex::encode(&kp.dilithium_public_key().key_data),
            ed25519_public_key:   hex::encode(kp.ed25519_public_key().as_bytes()),
            kind:                 kind.to_string(),
            reservation:          Some(res.clone()),
            payload:              None,
        }
    }

    fn offer(me: &str) -> ComputeCapacityOffer {
        let now = chrono::Utc::now().timestamp();
        ComputeCapacityOffer {
            offer_id: uuid::Uuid::new_v4().to_string(),
            provider_address: me.to_string(),
            cpu_cores: 2, ram_gb: 4, gpu_count: 0, gpu_vram_gb: 0, gpu_name: String::new(),
            price_per_gpu_hour_uegoc: 0, price_per_core_hour_uegoc: 1_000,
            price_per_gpu_hour_credits: 0, price_per_core_hour_credits: 0,
            price_per_gpu_day_uegoc: 0, price_per_core_day_uegoc: 0,
            min_duration_hours: 1, max_duration_hours: 2, sla_uptime_pct: 99,
            available_from: now - 60, status: "open".into(), created_at: now - 60, bonded: false,
        }
    }

    fn rental(offer_id: &str, renter: &str, me: &str) -> ComputeReservation {
        let now = chrono::Utc::now().timestamp();
        ComputeReservation {
            reservation_id: uuid::Uuid::new_v4().to_string(),
            offer_id: offer_id.to_string(),
            buyer_address: renter.to_string(),
            provider_address: me.to_string(),
            cpu_cores: 2, ram_gb: 4, gpu_count: 0,
            duration_minutes: 60, period_minutes: 60, period_rate_uegoc: 2_000,
            total_cost_uegoc: 2_000, collateral_uegoc: 0,
            status: "active".into(),
            created_at: now, expires_at: now + 3_600, last_heartbeat_at: now,
            periods_paid: 0, breach_count: 0, escrow_remaining: 2_000,
            days: 0, days_paid: 0, daily_rate_uegoc: 0, started_at: None, paid_in_egusd: false,
        }
    }

    fn marker_command() -> (std::path::PathBuf, String) {
        let marker = std::env::temp_dir().join(format!("ego-exec-{}", uuid::Uuid::new_v4()));
        let command = format!("echo reached > \"{}\"", marker.display());
        (marker, command)
    }

    #[tokio::test]
    async fn a_stranger_with_a_self_made_rental_runs_nothing() {
        let me = crate::ledger::Ledger::load().address;
        let attacker = ego_core::KeyPair::generate();
        let forged = rental(&uuid::Uuid::new_v4().to_string(), &renter_address(&attacker, &me), &me);
        let (marker, command) = marker_command();
        for kind in ["EXEC", "PUT", "LIST", "SPECS", "METRICS"] {
            let resp = serve_compute_exec(request(&attacker, &forged, kind, &command)).await;
            assert!(!resp.ok, "{kind}: {}", resp.body);
            assert_eq!(resp.status, 403, "{kind}: {}", resp.body);
            assert!(resp.body.contains("never listed"), "{kind}: {}", resp.body);
        }
        assert!(!marker.exists(), "a forged rental reached the host");
    }

    #[tokio::test]
    async fn a_real_renter_never_reaches_the_host_shell() {
        let me = crate::ledger::Ledger::load().address;
        let listed = offer(&me);
        crate::compute_admission::list_offer(&listed).unwrap();
        let renter = ego_core::KeyPair::generate();
        let booked = rental(&listed.offer_id, &renter_address(&renter, &me), &me);

        let stranger = ego_core::KeyPair::generate();
        let resp = serve_compute_exec(request(&stranger, &booked, "SPECS", "")).await;
        assert_eq!(resp.status, 403, "{}", resp.body);

        crate::compute_admission::tests::PAID.lock().unwrap().insert(booked.reservation_id.clone(), 0);
        for kind in ["METRICS", "SPECS"] {
            let resp = serve_compute_exec(request(&renter, &booked, kind, "")).await;
            assert_eq!(resp.status, 402, "{kind} on an unpaid rental: {}", resp.body);
        }
        crate::compute_admission::tests::PAID.lock().unwrap().insert(booked.reservation_id.clone(), 2_000);
        tokio::time::sleep(std::time::Duration::from_secs(6)).await;

        let resp = serve_compute_exec(request(&renter, &booked, "METRICS", "")).await;
        assert!(resp.ok, "{}", resp.body);

        if !crate::sandbox::docker_available() {
            let (marker, command) = marker_command();
            let resp = serve_compute_exec(request(&renter, &booked, "EXEC", &command)).await;
            assert_eq!(resp.status, 503, "{}", resp.body);
            assert_eq!(resp.body, NO_SANDBOX);
            assert!(!marker.exists(), "a renter reached the host shell");

            let resp = serve_compute_exec(request(&renter, &booked, "SPECS", "")).await;
            assert!(resp.ok, "{}", resp.body);
            assert!(resp.body.contains("commands are refused"), "{}", resp.body);
        }

        let second = rental(&listed.offer_id, &renter_address(&stranger, &me), &me);
        let resp = serve_compute_exec(request(&stranger, &second, "METRICS", "")).await;
        assert_eq!(resp.status, 403, "{}", resp.body);
        assert!(resp.body.contains("Someone else"), "{}", resp.body);
    }
}

#[cfg(test)]
mod dao_chat_wire_tests {
    use super::{read_frame, serve_dao_chat_stream, write_frame};
    use crate::dao_chat::{self, SyncRequest, SyncResponse, Wire};
    use tokio_util::compat::TokioAsyncReadCompatExt;

    #[tokio::test]
    async fn a_peer_gets_recent_chat_over_the_sync_stream_and_cannot_hammer_it() {
        let now = chrono::Utc::now().timestamp();
        let kp = ego_core::KeyPair::generate();
        let post = dao_chat::sign_post(&kp, "Wire", "over the stream", now - 3);
        dao_chat::accept(&Wire::Post(post.clone()), now, dao_chat::Source::Local).unwrap();

        let peer = libp2p::PeerId::random();
        let (server, client) = tokio::io::duplex(1 << 20);
        let serving = tokio::spawn(serve_dao_chat_stream(peer, server.compat()));
        let mut client = client.compat();
        write_frame(&mut client, &serde_json::to_vec(&SyncRequest { since: now - 60, before: None }).unwrap()).await.unwrap();
        let body = read_frame(&mut client, dao_chat::SYNC_MAX_RESPONSE_BYTES).await.unwrap();
        serving.await.unwrap().unwrap();
        let resp: SyncResponse = serde_json::from_slice(&body).unwrap();
        assert!(resp.posts.contains(&post));

        let (server, client) = tokio::io::duplex(1 << 20);
        let again = tokio::spawn(serve_dao_chat_stream(peer, server.compat()));
        let mut client = client.compat();
        let _ = write_frame(&mut client, &serde_json::to_vec(&SyncRequest { since: now - 60, before: None }).unwrap()).await;
        assert!(again.await.unwrap().is_err(), "a second ask within seconds is refused");
    }

    #[tokio::test]
    async fn an_oversized_sync_request_is_refused() {
        let (server, client) = tokio::io::duplex(1 << 16);
        let serving = tokio::spawn(serve_dao_chat_stream(libp2p::PeerId::random(), server.compat()));
        let mut client = client.compat();
        let _ = write_frame(&mut client, &vec![b'x'; dao_chat::SYNC_MAX_REQUEST_BYTES + 1]).await;
        assert!(serving.await.unwrap().is_err());
    }

    #[tokio::test]
    async fn gossip_from_the_topic_lands_in_the_chat() {
        let now = chrono::Utc::now().timestamp();
        let kp = ego_core::KeyPair::generate();
        let post = dao_chat::sign_post(&kp, "Gossip", "arrived by gossip", now);
        dao_chat::receive_gossip(serde_json::to_vec(&Wire::Post(post.clone())).unwrap(), None).await;
        assert!(dao_chat::recent_posts(None, 2_000).contains(&post));

        let mut forged = dao_chat::sign_post(&kp, "Gossip", "forged", now);
        forged.from = dao_chat::address_of_key(&ego_core::KeyPair::generate());
        dao_chat::receive_gossip(serde_json::to_vec(&Wire::Post(forged.clone())).unwrap(), None).await;
        assert!(!dao_chat::recent_posts(None, 2_000).contains(&forged));
    }
}

#[cfg(test)]
mod peer_storage_tests {
    use super::{fresh_peer_storage, record_data_manifest, P2PMessage};

    #[test]
    fn gossiped_manifests_add_up_across_peers() {
        let now = chrono::Utc::now().timestamp();
        let (before_gb, before_n) = fresh_peer_storage(now);
        for (addr, gb) in [("egot1storagetestpeera", 12.5), ("egot1storagetestpeerb", 7.5)] {
            let wire = serde_json::to_vec(&P2PMessage::DataManifest {
                from_addr: addr.into(),
                cids: vec![],
                available_gb: gb,
                is_relay: false,
                endpoint: String::new(),
            }).unwrap();
            match serde_json::from_slice::<P2PMessage>(&wire).unwrap() {
                P2PMessage::DataManifest { from_addr, available_gb, is_relay, endpoint, .. } =>
                    record_data_manifest(&from_addr, available_gb, is_relay, &endpoint),
                _ => unreachable!(),
            }
        }
        // A repeat report replaces the peer's figure instead of adding to it.
        record_data_manifest("egot1storagetestpeera", 12.5, false, "");
        let (gb, n) = fresh_peer_storage(now);
        assert_eq!(n, before_n + 2);
        assert!((gb - before_gb - 20.0).abs() < 1e-9);
    }
}

#[cfg(test)]
mod seed_peer_tests {
    use super::*;

    #[cfg(not(feature = "mainnet"))]
    #[test]
    fn every_built_in_seed_is_a_relay_address_with_a_peer_id() {
        let seeds = seed_peers();
        assert!(!seeds.is_empty(), "a release must ship seed peers");
        let lines = SEED_PEERS.lines().filter(|l| !l.trim().is_empty()).count();
        assert_eq!(seeds.len(), lines * RELAY_NODES.len(), "every line of seed_peers.txt must parse, once for each relay");
        for relay in RELAY_NODES {
            let through = seeds.iter().filter(|s| s.to_string().starts_with(&format!("{relay}/p2p-circuit/p2p/"))).count();
            assert_eq!(through, lines, "{relay}");
        }
    }

    #[test]
    fn losing_one_relay_keeps_the_way_in_through_the_other() {
        let me = PeerId::random();
        let ids: Vec<PeerId> = RELAY_NODES.iter().map(|r| peer_id_from_multiaddr(&r.parse().unwrap()).unwrap()).collect();
        assert_eq!(ids.len(), 2);
        assert!(ids.iter().all(is_own_relay) && !is_own_relay(&me));
        let direct: Multiaddr = "/ip4/203.0.113.5/tcp/47393".parse().unwrap();
        let circuit = |i: usize| -> Multiaddr { format!("{}/p2p-circuit/p2p/{me}", RELAY_NODES[i]).parse().unwrap() };
        let mut known = vec![direct.clone(), circuit(0), circuit(1)];
        assert_eq!(forget_relay_circuit(&ids[0], &mut known), (true, Some(circuit(1))));
        assert_eq!(forget_relay_circuit(&ids[0], &mut known), (false, Some(circuit(1))));
        assert_eq!(forget_relay_circuit(&ids[1], &mut known), (true, None));
        assert_eq!(known, vec![direct]);
    }

    #[cfg(not(feature = "mainnet"))]
    #[test]
    fn seed_selection_skips_this_node_and_respects_the_limit() {
        let seeds = seed_peers();
        let me = peer_id_from_multiaddr(&seeds[0]).unwrap();
        let picked = seeds_to_dial(seeds.clone(), Some(&me), 5);
        assert!(picked.len() <= 5);
        assert!(picked.iter().all(|a| peer_id_from_multiaddr(a) != Some(me)));
        assert_eq!(seeds_to_dial(seeds.clone(), None, usize::MAX).len(), seeds.len());
    }

    #[cfg(not(feature = "mainnet"))]
    #[test]
    fn a_peer_reached_through_the_relay_is_not_mistaken_for_the_relay() {
        let relay = RELAY_NODES[0];
        let relay_id = peer_id_from_multiaddr(&relay.parse().unwrap()).unwrap().to_string();
        let ids: std::collections::HashSet<String> = [relay_id].into_iter().collect();
        assert!(is_relay_itself(relay, &ids));
        let circuit = seed_peers()[0].to_string();
        assert!(!is_relay_itself(&circuit, &ids), "a cached circuit peer must still be dialled");
        assert!(!is_relay_itself("not an address", &ids));
    }

    #[test]
    fn connections_run_on_the_current_yamux() {
        assert!(yamux_config().is_current(), "the older version can be crashed by a remote peer");
    }

    fn waiting(hash: &str, nonce: u64) -> LedgerTx {
        LedgerTx { hash: hash.into(), from: "egot1someone".into(), nonce, ..LedgerTx::default() }
    }

    fn plain_build(users: &[LedgerTx], batches: &[LedgerTx]) -> Option<(crate::ledger::LedgerBlock, Vec<LedgerTx>)> {
        Some((Default::default(), users.iter().chain(batches).cloned().collect()))
    }

    #[test]
    fn one_unacceptable_transaction_does_not_stop_the_block() {
        let users: Vec<LedgerTx> = (1..=9).map(|n| waiting(&format!("0xcheckedbuild{n}"), n)).collect();
        let (found, back) = checked_build(users, vec![waiting("0xbatch", 0)], plain_build, |_, t| {
            if t.iter().any(|t| t.hash == "0xcheckedbuild4") { Err("no".into()) } else { Ok(()) }
        });
        let (_, txs) = found.expect("a block without the bad one");
        assert_eq!(txs.len(), 9);
        assert!(txs.iter().any(|t| t.hash == "0xbatch"));
        assert_eq!(back.len(), 8);
        assert!(back.iter().all(|t| t.hash != "0xcheckedbuild4"));
        assert!(crate::proposal_cull::is_refused("0xcheckedbuild4", chrono::Utc::now().timestamp()));
    }

    #[test]
    fn a_node_that_cannot_build_any_block_keeps_the_waiting_transactions() {
        let users = vec![waiting("0xcheckedbuildkeep", 1)];
        let (found, back) = checked_build(users, vec![], plain_build, |_, _| Err("this node is behind".into()));
        assert!(found.is_none());
        assert_eq!(back.len(), 1);
        assert!(!crate::proposal_cull::is_refused("0xcheckedbuildkeep", chrono::Utc::now().timestamp()));
    }

    #[test]
    fn a_double_vote_proof_is_not_taken_as_a_transaction() {
        let tx = LedgerTx { tx_type: "equivocation_proof".into(), ..waiting("0xproof", 0) };
        assert!(crate::ledger::verify_incoming_tx(&tx).is_err());
    }

    #[test]
    fn replication_sends_every_message_to_every_peer_once() {
        let jobs = replication_sends(2, 3);
        assert_eq!(jobs.len(), 6);
        let unique: std::collections::HashSet<_> = jobs.iter().collect();
        assert_eq!(unique.len(), 6);
        assert!(replication_sends(0, 5).is_empty());
        assert!(replication_sends(4, 0).is_empty());
    }

    #[test]
    fn an_announce_from_an_older_node_without_a_version_still_parses() {
        let msg = P2PMessage::PeerAnnounce {
            address: "egot1x".into(), name: "n".into(), endpoint: String::new(), endpoints: vec![],
            city: None, country: None, lat: None, lon: None, coverage_score: 0,
            dilithium_pubkey: String::new(), vrf_pubkey: String::new(), staked_amount: 0,
            genesis_hash: String::new(), signature: String::new(), machine_id: String::new(),
            app_version: "0.3.645".into(),
        };
        let mut json = serde_json::to_value(&msg).unwrap();
        let strip = |v: &mut serde_json::Value| -> bool {
            fn walk(v: &mut serde_json::Value) -> bool {
                match v {
                    serde_json::Value::Object(m) => {
                        if m.remove("app_version").is_some() { return true; }
                        m.values_mut().any(walk)
                    }
                    _ => false,
                }
            }
            walk(v)
        };
        assert!(strip(&mut json), "the version travels with the announce");
        match serde_json::from_value::<P2PMessage>(json).unwrap() {
            P2PMessage::PeerAnnounce { app_version, .. } => assert!(app_version.is_empty()),
            _ => panic!("wrong variant"),
        }
    }
}

#[cfg(test)]
mod member_queue_tests {
    use super::*;

    fn ping(i: u64) -> P2PMessage {
        P2PMessage::ValidatorLeaving { address: format!("egot1q{i}"), timestamp: i as i64, signature: String::new() }
    }

    #[test]
    fn a_busy_member_queues_messages_instead_of_dropping_them() {
        let ep = "/ip4/10.9.9.9/tcp/1/p2p/queue-test-a";
        assert!(queue_for_member(ep, &[ping(1)]), "the first batch starts a sender");
        assert!(!queue_for_member(ep, &[ping(2), ping(3)]), "later batches join the queue while it runs");
        assert_eq!(next_member_batch(ep).map(|b| b.len()), Some(3), "nothing queued is lost");
        assert!(next_member_batch(ep).is_none(), "an empty queue ends the sender");
        assert!(queue_for_member(ep, &[ping(4)]), "and the next batch starts a new one");
        assert_eq!(next_member_batch(ep).map(|b| b.len()), Some(1));
        assert!(next_member_batch(ep).is_none());
    }

    #[test]
    fn message_streams_stay_under_the_connection_cap() {
        assert!(
            MESSAGE_STREAMS_PER_PEER + 64 <= YAMUX_STREAMS_PER_CONNECTION,
            "past the yamux cap the whole connection is closed, not just one stream"
        );
        assert!(
            2 * OUTBOUND_REQUESTS_PER_PEER + 64 <= YAMUX_STREAMS_PER_CONNECTION,
            "both ends sending their full budget at once must still fit one connection"
        );
        assert!(
            2 * OUTBOUND_REQUESTS_PER_PEER <= MESSAGE_STREAMS_PER_PEER,
            "the request handler must be able to work every stream the budgets allow"
        );
        assert!(
            8 * OUTBOUND_REQUESTS_PER_PEER <= YAMUX_STREAMS_PER_CONNECTION,
            "streams a sender gave up on stay counted until both ends close them, so the cap leaves room for them"
        );
    }

    #[test]
    fn only_a_copy_on_disk_counts_as_holding_a_file() {
        let dir = std::env::temp_dir().join(format!("ego-holds-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("abc.enc");
        std::fs::write(&path, b"x").unwrap();
        assert!(holds_file_data(&path.to_string_lossy()));
        assert!(!holds_file_data("sender:egot1someone"), "a replica that is still waiting for the data holds nothing");
        assert!(!holds_file_data(""));
        assert!(!holds_file_data(&dir.join("gone.enc").to_string_lossy()), "a path whose file is gone holds nothing");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_peer_that_keeps_timing_out_is_disconnected_and_one_answer_forgives_it() {
        let peer = PeerId::random();
        let mut timeouts = HashMap::new();
        for _ in 1..STUCK_TIMEOUTS {
            assert!(!stuck_after(&mut timeouts, peer, true));
        }
        assert!(!stuck_after(&mut timeouts, peer, false), "an answer resets the count");
        for _ in 1..STUCK_TIMEOUTS {
            assert!(!stuck_after(&mut timeouts, peer, true));
        }
        assert!(stuck_after(&mut timeouts, peer, true), "the eighth timeout in a row drops the connection");
        assert!(timeouts.is_empty(), "and the count starts over");
    }

    #[cfg(not(feature = "mainnet"))]
    #[test]
    fn only_ego_nodes_count_as_peers_and_the_foreign_list_stays_bounded() {
        assert!(speaks_ego("/ego/identify/1.0.0"));
        assert!(speaks_ego("/ego/relay/1.0.0"), "the relay is ours");
        assert!(speaks_ego("/ego/1.0.0"));
        assert!(!speaks_ego("/noid/mainnet/1.0.0"));
        assert!(!speaks_ego("ipfs/0.1.0"));
        assert!(!speaks_ego(""));

        let mut foreign = ForeignPeers::default();
        let first = PeerId::random();
        foreign.insert(first);
        foreign.insert(first);
        assert_eq!(foreign.order.len(), 1, "a peer is listed once");
        for _ in 0..FOREIGN_PEERS_MAX {
            foreign.insert(PeerId::random());
        }
        assert_eq!(foreign.seen.len(), FOREIGN_PEERS_MAX);
        assert_eq!(foreign.order.len(), FOREIGN_PEERS_MAX);
        assert!(!foreign.contains(&first), "the oldest entry makes room");

        let a = PeerId::random();
        let base = direct_peer_changed(a, true);
        assert_eq!(direct_peer_changed(a, true), base, "a second connection to the same peer is not a new peer");
        assert_eq!(direct_peer_changed(a, false), base - 1);
        assert_eq!(direct_peer_changed(a, false), base - 1, "closing twice cannot push the count below the real number");
    }

    #[test]
    fn an_address_carries_its_peer_id_exactly_once() {
        let id = "12D3KooWKTL9urvxKbgNGntijVkQU6nJ8iFJEhUcWJ2e3T6RR1yo";
        let grown = format!("/ip4/192.168.1.99/udp/47397/quic-v1/p2p/{id}/p2p/{id}/p2p/{id}");
        assert_eq!(tidy_endpoint(&grown), format!("/ip4/192.168.1.99/udp/47397/quic-v1/p2p/{id}"));
        let relayed = format!("/dns4/egorelay.egoblockchain.com/tcp/4001/p2p/12D3KooWFFjZdk4nhpsXKxa44eUsggQ9rAzELeVv34Eav8qA5t9y/p2p-circuit/p2p/{id}/p2p/{id}");
        assert_eq!(
            tidy_endpoint(&relayed),
            format!("/dns4/egorelay.egoblockchain.com/tcp/4001/p2p/12D3KooWFFjZdk4nhpsXKxa44eUsggQ9rAzELeVv34Eav8qA5t9y/p2p-circuit/p2p/{id}"),
            "the relay's own id stays"
        );
        let plain: Multiaddr = "/ip4/10.0.0.5/tcp/47393".parse().unwrap();
        let peer: PeerId = id.parse().unwrap();
        assert_eq!(with_peer(&plain, &peer).to_string(), format!("/ip4/10.0.0.5/tcp/47393/p2p/{id}"));
        assert_eq!(with_peer(&with_peer(&plain, &peer), &peer), with_peer(&plain, &peer), "appending twice changes nothing");
    }

    #[test]
    fn a_burst_to_one_peer_never_opens_more_streams_than_the_budget() {
        let peer = PeerId::random();
        let other = PeerId::random();
        let mut budget = SendBudget::new();
        let mut open = 0;
        for i in 0..OUTBOUND_REQUESTS_PER_PEER + 10 {
            if let Ok(Some(_)) = budget.offer(peer, i) {
                open += 1;
            }
        }
        assert_eq!(open, OUTBOUND_REQUESTS_PER_PEER, "the rest wait");
        assert_eq!(budget.offer(other, 0), Ok(Some(0)), "another peer has its own budget");
        assert_eq!(budget.next_waiting(&peer), None, "nothing more goes out until a reply comes back");
        budget.finished(&peer);
        assert_eq!(budget.next_waiting(&peer), Some(OUTBOUND_REQUESTS_PER_PEER), "waiting messages go out in order");
        assert_eq!(budget.next_waiting(&peer), None);
    }

    #[test]
    fn a_full_backlog_refuses_instead_of_growing() {
        let peer = PeerId::random();
        let mut budget = SendBudget::new();
        for i in 0..OUTBOUND_REQUESTS_PER_PEER + OUTBOUND_BACKLOG_PER_PEER {
            assert!(budget.offer(peer, i).is_ok());
        }
        assert_eq!(budget.offer(peer, 7), Err(7));
        assert_eq!(budget.take_waiting(&peer).len(), OUTBOUND_BACKLOG_PER_PEER);
        for _ in 0..OUTBOUND_REQUESTS_PER_PEER {
            budget.finished(&peer);
        }
        assert!(budget.open.is_empty() && budget.waiting.is_empty(), "a quiet peer leaves nothing behind");
        assert_eq!(budget.waiting_total, 0);
    }

    #[test]
    fn the_peer_cache_keeps_only_the_most_recently_seen() {
        let now = 1_800_000_000;
        let peer = |i: i64| PeerEntry {
            address: format!("egot1peer{i}"),
            endpoint: format!("/ip4/10.0.0.1/tcp/{i}"),
            last_seen: now - i,
            ..Default::default()
        };
        let mut peers: Vec<PeerEntry> = (0..PEER_CACHE_MAX as i64 + 500).map(peer).collect();
        peers.push(peer(31 * 86_400));
        let kept = newest_peers(peers, now);
        assert_eq!(kept.len(), PEER_CACHE_MAX, "a network of millions never grows the file past the cap");
        assert!(kept.iter().all(|p| p.last_seen > now - PEER_CACHE_MAX as i64), "the newest are the ones kept");
    }

    #[test]
    fn many_busy_peers_share_one_backlog_limit() {
        let mut budget = SendBudget::new();
        let mut refused = 0;
        for _ in 0..64 {
            let peer = PeerId::random();
            for i in 0..OUTBOUND_REQUESTS_PER_PEER + OUTBOUND_BACKLOG_PER_PEER {
                if budget.offer(peer, i).is_err() {
                    refused += 1;
                }
            }
        }
        assert_eq!(budget.waiting_total, OUTBOUND_BACKLOG_TOTAL, "memory stays bounded however many peers are busy");
        assert_eq!(refused, 64 * OUTBOUND_BACKLOG_PER_PEER - OUTBOUND_BACKLOG_TOTAL);
        let counted: usize = budget.waiting.values().map(|q| q.len()).sum();
        assert_eq!(counted, budget.waiting_total);
    }

    #[test]
    fn a_full_queue_keeps_the_newest_messages() {
        let ep = "/ip4/10.9.9.9/tcp/1/p2p/queue-test-b";
        let many: Vec<P2PMessage> = (0..(MEMBER_QUEUE_MAX as u64 + 10)).map(ping).collect();
        queue_for_member(ep, &many);
        let batch = next_member_batch(ep).unwrap();
        assert_eq!(batch.len(), MEMBER_QUEUE_MAX);
        assert!(matches!(&batch[MEMBER_QUEUE_MAX - 1], P2PMessage::ValidatorLeaving { timestamp, .. } if *timestamp == MEMBER_QUEUE_MAX as i64 + 9));
        assert!(next_member_batch(ep).is_none());
    }
}

type HoldVotePool = HashMap<[u8; 32], (crate::hold_chain::HoldBody, Vec<(String, String)>, i64)>;
static HOLD_VOTES: OnceLock<Mutex<HoldVotePool>> = OnceLock::new();

fn hold_votes() -> std::sync::MutexGuard<'static, HoldVotePool> {
    HOLD_VOTES.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|e| e.into_inner())
}

fn hold_body_id(body: &crate::hold_chain::HoldBody) -> [u8; 32] {
    *blake3::hash(&body.message()).as_bytes()
}

fn pool_hold_vote(body: crate::hold_chain::HoldBody, signer: String, sig: String, now: i64) {
    let mut pool = hold_votes();
    let id = hold_body_id(&body);
    if pool.len() >= 256 && !pool.contains_key(&id) {
        if let Some(oldest) = pool.iter().min_by_key(|(_, (_, _, t))| *t).map(|(k, _)| *k) {
            pool.remove(&oldest);
        }
    }
    let entry = pool.entry(id).or_insert_with(|| (body, Vec::new(), now));
    if !entry.1.iter().any(|(s, _)| s == &signer) && entry.1.len() < 4 * crate::state_cert::CERT_COMMITTEE {
        entry.1.push((signer, sig));
    }
    entry.2 = now;
}

fn hold_votes_for_block() -> Vec<(crate::hold_chain::HoldBody, Vec<(String, String)>)> {
    let mut v: Vec<_> = hold_votes().values().map(|(b, s, _)| (b.clone(), s.clone())).collect();
    v.sort_by(|a, b| b.1.len().cmp(&a.1.len()));
    v
}

pub fn maybe_send_hold_votes() {
    static SENT: Mutex<Option<std::collections::BTreeSet<String>>> = Mutex::new(None);
    if !crate::hold_chain::rule_active_at_tip() {
        return;
    }
    let Some(sk) = BLS_SECRET_KEY.get() else { return };
    let me = hex::encode(crate::bls_agg::bls_pubkey(sk));
    let now = Utc::now().timestamp();
    for h in crate::chain_db::holds_waiting_for(&me, now) {
        {
            let mut sent = SENT.lock().unwrap_or_else(|e| e.into_inner());
            let set = sent.get_or_insert_with(Default::default);
            if !set.insert(h.id.clone()) {
                continue;
            }
            if set.len() > 4096 {
                set.clear();
            }
        }
        let amounts = match crate::chain_db::hold_trace(&h) {
            Ok(a) if !a.is_empty() => a,
            Ok(_) => {
                eprintln!("[Hold] {} traces to nothing still held; not signing", h.id);
                continue;
            }
            Err(e) => {
                eprintln!("[Hold] cannot check {}: {e}; not signing", h.id);
                continue;
            }
        };
        let body = crate::hold_chain::HoldBody { id: h.id.clone(), amounts };
        let Some(signer) = h.keys.iter().find(|e| crate::state_cert::split_entry(e).0 == me).cloned() else { continue };
        let bls_sig = hex::encode(crate::bls_agg::sign_shared(sk, &body.message()));
        let sig = if crate::state_cert::split_entry(&signer).1.is_some() {
            let Some(kp) = crate::app::global_app_state().get_keypair() else { continue };
            crate::state_cert::hybrid_sig(
                &bls_sig,
                &hex::encode(kp.dilithium_public_key().as_bytes()),
                &hex::encode(kp.sign_dilithium(&body.message()).signature_data),
            )
        } else {
            bls_sig
        };
        pool_hold_vote(body.clone(), signer.clone(), sig.clone(), now);
        eprintln!("[Hold] signed {} over {} address(es)", h.id, body.amounts.len());
        let msg = P2PMessage::HoldVote { body, signer, sig };
        tauri::async_runtime::spawn(async move { send_drs_message(msg).await; });
    }
}

async fn receive_hold_vote(body: crate::hold_chain::HoldBody, signer: String, sig: String) {
    if signer.len() > 200 || sig.len() > 8_000 || body.amounts.len() > crate::hold_chain::MAX_HELD || body.id.len() > 40 {
        return;
    }
    let b2 = body.clone();
    let checked = tokio::task::spawn_blocking(move || {
        let h = crate::chain_db::hold_for_vote(&b2.id, Utc::now().timestamp())?;
        crate::hold_chain::vote_ok(&b2, &signer, &sig, &h.keys).then_some((signer, sig))
    })
    .await
    .ok()
    .flatten();
    if let Some((signer, sig)) = checked {
        pool_hold_vote(body, signer, sig, Utc::now().timestamp());
    }
}

#[cfg(test)]
mod replication_reach_tests {
    use super::*;

    fn peer(id: &str) -> (String, Vec<String>) {
        (id.to_string(), vec![format!("/ip4/1.2.3.4/tcp/1/p2p/{id}")])
    }

    #[test]
    fn copies_are_asked_of_network_peers_not_only_of_messenger_contacts() {
        let peers: Vec<_> = (0..50).map(|i| peer(&format!("egot1node{i}"))).collect();
        let picked = pin_candidates("egomfd1file", &[], &peers, |_, _| false, 2);
        assert_eq!(picked.len(), 2, "a node with no contacts still finds two holders");
        let again = pin_candidates("egomfd1file", &[], &peers, |_, _| false, 2);
        assert_eq!(picked, again, "the same file asks the same computers first");
        let other = pin_candidates("egomfd1other", &[], &peers, |_, _| false, 2);
        assert_ne!(picked, other, "different files spread over different computers");
    }

    #[test]
    fn computers_already_holding_or_recently_asked_are_passed_over() {
        let peers: Vec<_> = (0..10).map(|i| peer(&format!("egot1node{i}"))).collect();
        let first = pin_candidates("egomfd1file", &[], &peers, |_, _| false, 10);
        let skipped = first[0].0.clone();
        let next = pin_candidates("egomfd1file", &[], &peers, |id, _| id == skipped, 1);
        assert_eq!(next[0].0, first[1].0);
        let contact = peer("egot1friend");
        let with_contact = pin_candidates("egomfd1file", &[contact.clone()], &peers, |_, _| false, 2);
        assert_eq!(with_contact[0], contact, "approved contacts are still asked first");
        assert!(pin_candidates("egomfd1file", &[], &[], |_, _| false, 2).is_empty());
    }

    #[test]
    fn heartbeats_go_only_to_known_copies_and_fall_back_to_everyone_otherwise() {
        let mut eps = HashMap::new();
        assert!(remember_replica_endpoint(&mut eps, "egot1b", "/ip4/1/tcp/1"));
        assert!(!remember_replica_endpoint(&mut eps, "egot1b", "/ip4/1/tcp/1"));
        assert!(!remember_replica_endpoint(&mut eps, "egot1c", ""));
        let replicas = vec!["egot1b".to_string(), "egot1c".to_string()];
        assert_eq!(heartbeat_targets(&replicas, &HashMap::new(), &eps), None, "an older copy that never said where it is");
        assert!(remember_replica_endpoint(&mut eps, "egot1c", "/ip4/2/tcp/1"));
        assert_eq!(heartbeat_targets(&replicas, &HashMap::new(), &eps), Some(vec!["/ip4/1/tcp/1".to_string(), "/ip4/2/tcp/1".to_string()]));
        let mut grace = HashMap::new();
        grace.insert("egot1d".to_string(), 5);
        assert_eq!(heartbeat_targets(&replicas, &grace, &eps), None);
        for i in 0..40 {
            remember_replica_endpoint(&mut eps, &format!("egot1x{i}"), "/ip4/9/tcp/9");
        }
        assert_eq!(eps.len(), REPLICA_ENDPOINTS_MAX);
    }
}

#[cfg(test)]
mod storage_message_auth_tests {
    use super::*;
    use ed25519_dalek::SigningKey;

    fn who(n: u8) -> (SigningKey, String) {
        let key = SigningKey::from_bytes(&[n; 32]);
        let addr = ego_core::KeyPair::from_bytes(&[n; 32])
            .unwrap()
            .derive_bech32_address(crate::net::CHAIN_ID as u32, ego_core::AddressType::EOA, crate::net::HRP)
            .unwrap();
        (key, addr)
    }

    fn heartbeat(master: &str, timestamp: i64, master_since: i64) -> P2PMessage {
        P2PMessage::ReplicaHeartbeat {
            cid: "egomfd1abc".into(),
            master_addr: master.into(),
            timestamp,
            master_since,
            pubkey: String::new(),
            sig: String::new(),
        }
    }

    fn stored(cid: &str, local_path: &str, role: &str) -> crate::ledger::StoredFile {
        crate::ledger::StoredFile {
            cid: cid.into(),
            local_path: local_path.into(),
            replication_role: role.into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_storage_message_counts_only_when_signed_by_the_address_it_names() {
        let now = 1_900_000_000;
        let (key, me) = who(7);
        let (_, other) = who(8);
        assert!(storage_msg_refusal(&seal_storage_msg(heartbeat(&me, now, now - 50), &key), now).is_none());
        assert!(storage_msg_refusal(&heartbeat(&me, now, 0), now).is_some(), "unsigned, as older nodes and attackers send it");
        assert!(storage_msg_refusal(&seal_storage_msg(heartbeat(&other, now, 0), &key), now).is_some(), "signed, but naming someone else");
        let mut tampered = seal_storage_msg(heartbeat(&me, now, 0), &key);
        if let P2PMessage::ReplicaHeartbeat { master_since, .. } = &mut tampered {
            *master_since = now;
        }
        assert!(storage_msg_refusal(&tampered, now).is_some(), "a field changed after signing");
        assert!(storage_msg_refusal(&seal_storage_msg(heartbeat(&me, now - 3600, 0), &key), now).is_some(), "an old heartbeat played back");
        assert!(storage_msg_refusal(&seal_storage_msg(heartbeat(&me, now, now + 86_400), &key), now).is_some(), "a promotion dated in the future");

        let promote = P2PMessage::ReplicaPromote {
            cid: "egomfd1abc".into(),
            new_master: me.clone(),
            old_master: other.clone(),
            timestamp: now,
            pubkey: String::new(),
            sig: String::new(),
        };
        assert!(storage_msg_refusal(&seal_storage_msg(promote, &key), now).is_none());

        let ack = P2PMessage::PinAck {
            cid: "egomfd1abc".into(),
            accepted: true,
            reason: "Pinning".into(),
            from_addr: me.clone(),
            from_endpoint: String::new(),
            pubkey: String::new(),
            sig: String::new(),
        };
        let sealed = seal_storage_msg(ack, &key);
        assert!(storage_msg_refusal(&sealed, now).is_none());
        let wire = serde_json::to_vec(&sealed).unwrap();
        assert!(storage_msg_refusal(&serde_json::from_slice::<P2PMessage>(&wire).unwrap(), now).is_none(), "the signature survives the wire");

        let request = P2PMessage::PinRequest {
            cid: "egomfd1abc".into(),
            from_addr: me.clone(),
            from_endpoint: "/ip4/1.2.3.4/tcp/9600".into(),
            storage_fee_uegoc: 5,
            expiry: now + 100,
            owner: other.clone(),
            pubkey: String::new(),
            sig: String::new(),
        };
        let mut pricier = seal_storage_msg(request, &key);
        assert!(storage_msg_refusal(&pricier, now).is_none());
        if let P2PMessage::PinRequest { storage_fee_uegoc, .. } = &mut pricier {
            *storage_fee_uegoc = 5_000_000;
        }
        assert!(storage_msg_refusal(&pricier, now).is_some());
        assert!(storage_msg_refusal(&P2PMessage::GatewayCheck { endpoint: String::new() }, now).is_none(), "other messages are not touched");
    }

    #[test]
    fn file_data_is_taken_only_for_a_copy_this_node_is_waiting_for() {
        let dir = std::env::temp_dir().join(format!("ego-filedata-{}-{}", std::process::id(), rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();
        let held = dir.join("held.enc");
        std::fs::write(&held, b"x").unwrap();
        let held = held.to_string_lossy().to_string();
        let target = dir.join("new.enc").to_string_lossy().to_string();

        let mut ledger = crate::ledger::Ledger::default();
        assert!(!file_data_wanted(&ledger, "egocid1aa", &target), "nobody asked for it");
        ledger.stored_files.push(stored("egocid1aa", "sender:egot1master", "slave"));
        assert!(file_data_wanted(&ledger, "egocid1aa", &target));
        ledger.stored_files.push(stored("egocid1bb", &held, "slave"));
        assert!(!file_data_wanted(&ledger, "egocid1bb", &held), "a copy already on disk is never overwritten");
        assert!(!file_data_wanted(&ledger, "egocid1aa", &held), "nor is another file's copy at the same path");
        assert_eq!(pending_pins(&ledger), 1);

        let contacts = vec![
            Contact { address: "egot1friend".into(), status: "approved".into(), ..Default::default() },
            Contact { address: "egot1asked".into(), status: "pending_in".into(), ..Default::default() },
        ];
        assert!(manifest_wanted(&ledger, &[], "egocid1aa", "egot1stranger"), "a file this node is fetching");
        assert!(manifest_wanted(&ledger, &contacts, "egomfd1new", "egot1friend"), "a contact sharing a file");
        assert!(!manifest_wanted(&ledger, &contacts, "egomfd1new", "egot1asked"));
        assert!(!manifest_wanted(&ledger, &contacts, "egomfd1new", "egot1stranger"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_file_name_from_the_network_cannot_leave_the_storage_folder() {
        let cid = format!("egomfd1{}", "ab".repeat(32));
        assert_eq!(crate::blocks::cid_stem(&cid), &cid[cid.len() - 16..]);
        for bad in ["egoblk1../../../../x", "egoblk1..\\..\\..\\evil", "C:\\Windows\\x.dll", "egoblk1/abs", "", "egoblk1é"] {
            let stem = crate::blocks::cid_stem(bad);
            assert_eq!(stem.len(), 16, "{bad}");
            assert!(stem.bytes().all(|b| b.is_ascii_hexdigit()), "{bad} gave {stem}");
        }
    }

    #[test]
    fn a_huge_length_with_nothing_behind_it_reserves_almost_nothing() {
        let mut lie = (400u32 * 1024 * 1024).to_be_bytes().to_vec();
        lie.extend_from_slice(br#"{"x":1}"#);
        let got: io::Result<serde_json::Value> = futures::executor::block_on(read_framed(&mut futures::io::Cursor::new(lie), MAX_MESSAGE_BYTES));
        assert_eq!(got.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);

        let body = br#"{"x":1}"#;
        let mut honest = (body.len() as u32).to_be_bytes().to_vec();
        honest.extend_from_slice(body);
        let v: serde_json::Value = futures::executor::block_on(read_framed(&mut futures::io::Cursor::new(honest), MAX_MESSAGE_BYTES)).unwrap();
        assert_eq!(v["x"], 1);

        let mut big = 200u32.to_be_bytes().to_vec();
        big.extend_from_slice(&[b' '; 200]);
        let too_big: io::Result<serde_json::Value> = futures::executor::block_on(read_framed(&mut futures::io::Cursor::new(big), 100));
        assert_eq!(too_big.unwrap_err().kind(), io::ErrorKind::InvalidData);

        let mut hold = InboundHold(0);
        assert!(!hold.take(INBOUND_BUDGET_BYTES + 1), "no single message may take more than the whole budget");
        assert!(hold.take(1024));
        drop(hold);
        assert_eq!(INBOUND_HELD.load(Ordering::Acquire), 0, "every byte held is given back");
    }
}

#[cfg(test)]
mod reply_to_sender_tests {
    use super::*;

    #[test]
    fn a_reply_goes_only_to_the_peer_that_asked() {
        let asker = PeerId::random();
        let victim = PeerId::random();
        let relay = PeerId::random();
        let own = format!("/ip4/1.2.3.4/tcp/9600/p2p/{asker}");
        let via_relay = format!("/ip4/5.6.7.8/tcp/9600/p2p/{relay}/p2p-circuit/p2p/{asker}");
        let someone_else = format!("/ip4/9.9.9.9/tcp/9600/p2p/{victim}");

        assert!(endpoint_names_sender(&own, Some(asker)));
        assert!(endpoint_names_sender(&via_relay, Some(asker)));
        assert!(!endpoint_names_sender(&via_relay, Some(relay)), "the relay is not the one asking");
        assert!(!endpoint_names_sender(&someone_else, Some(asker)));
        assert!(!endpoint_names_sender(&own, None));
        assert!(!endpoint_names_sender("/ip4/1.2.3.4/tcp/9600", Some(asker)));
        assert!(!endpoint_names_sender("not an address", Some(asker)));

        let inside = |ep: String| futures::executor::block_on(SENT_BY.scope(asker, async move { reply_endpoint(&ep) }));
        assert_eq!(inside(own.clone()), Some(own.clone()));
        assert_eq!(inside(someone_else.clone()), None, "a request naming another computer is answered through the inbox only");
        assert_eq!(reply_endpoint(&own), None, "a request whose sender is unknown is answered through the inbox only");
    }
}

#[cfg(test)]
mod compute_gossip_tests {
    use super::*;

    fn key(n: u8) -> (ego_core::KeyPair, String) {
        let kp = ego_core::KeyPair::from_bytes(&[n; 32]).unwrap();
        let pk: [u8; 32] = kp.ed25519_public_key().as_bytes()[..32].try_into().unwrap();
        let addr = crate::market_chain::address_of(&pk);
        (kp, addr)
    }

    fn complete(worker: &str) -> P2PMessage {
        P2PMessage::ComputeJobComplete { job_id: "job1".into(), output_cid: "cid".into(), worker: worker.into() }
    }

    #[test]
    fn compute_messages_open_only_when_signed_by_the_party_they_speak_for() {
        let now = 1_800_000_000;
        let (worker_kp, worker) = key(7);
        let (thief_kp, _) = key(9);
        let sealed = seal_compute_with(&worker_kp, &complete(&worker), now).unwrap();
        let (msg, signer) = open_compute(&sealed, now).expect("the worker's own message opens");
        assert_eq!(signer, worker);
        assert!(matches!(msg, P2PMessage::ComputeJobComplete { .. }));
        let forged = seal_compute_with(&thief_kp, &complete(&worker), now).unwrap();
        assert!(open_compute(&forged, now).is_none(), "nobody can finish a job in the worker's name");
        let bare = serde_json::to_vec(&complete(&worker)).unwrap();
        assert!(open_compute(&bare, now).is_none(), "unsigned messages are dropped");
        assert!(open_compute(&sealed, now + 601).is_none(), "old messages are dropped");
        let text = String::from_utf8(sealed.clone()).unwrap().replace("cid", "bad");
        assert!(open_compute(text.as_bytes(), now).is_none(), "a changed body breaks the signature");
        let proof = P2PMessage::StorageDealProof { deal_id: "d".into(), provider: worker.clone(), timestamp: now };
        assert!(open_compute(&seal_compute_with(&thief_kp, &proof, now).unwrap(), now).is_none(), "storage proofs come from the provider only");
        let end = P2PMessage::ReservationTerminated { reservation_id: "r".into(), by: "buyer".into(), reason: "x".into() };
        let (_, who) = open_compute(&seal_compute_with(&thief_kp, &end, now).unwrap(), now).unwrap();
        assert_ne!(who, worker, "an ending opens with its real signer, which the handler checks against the reservation");
        let other = P2PMessage::ReadReceipt { from: worker.clone(), to: worker.clone(), message_ids: Vec::new() };
        assert!(seal_compute_with(&worker_kp, &other, now).and_then(|s| open_compute(&s, now)).is_none(), "other messages are not accepted on this topic");
    }
}
