use crate::drs::Ov;
use crate::ledger::{LedgerBlock, LedgerTx};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::OnceLock;

pub const TX_GRANT: &str = "pool_grant";
pub const TX_CANCEL: &str = "pool_cancel";
pub const TX_PAUSE: &str = "pool_pause";
pub const TX_REKEY: &str = "pool_rekey";
pub const USER_TYPES: [&str; 4] = [TX_GRANT, TX_CANCEL, TX_PAUSE, TX_REKEY];

pub const ECOSYSTEM: &str = "ecosystem";
pub const FOUNDATION: &str = "foundation";
pub const WARRANT: &str = "warrant";
pub const POOLS: [&str; 3] = [ECOSYSTEM, FOUNDATION, WARRANT];

pub const CONTRACTS: &str = "contracts";
pub const MARKET: &str = "market";
pub const SHIELDED: &str = "shielded";
pub const PAUSABLE: [&str; 3] = [CONTRACTS, MARKET, SHIELDED];

pub const WARRANT_ADDR: &str = sys_addr!("warrant0000000000000000000000000000000000");

pub const WAIT_SECS: i64 = 7 * 86_400;
pub const CAP_WINDOW_SECS: i64 = 30 * 86_400;
pub const CAP_PERCENT: u64 = 2;
pub const VEST_DAYS: i64 = 1_461;
pub const MAX_PAUSE_SECS: i64 = 7 * 86_400;
pub const PAUSE_COOLDOWN_SECS: i64 = 7 * 86_400;
pub const MAX_PURPOSE_BYTES: usize = 500;
pub const MAX_BODY_BYTES: usize = 2_048;
pub const MAX_WAITING: usize = 64;
pub const DAO_MAX_DAYS: u32 = 7;
pub const DAO_CANCELLER: &str = "dao";

pub const WAITING: &str = "waiting";
pub const PAID: &str = "paid";
pub const CANCELLED: &str = "cancelled";
pub const UNPAID: &str = "unpaid";

const BODY_DOMAIN: &[u8] = b"ego/pool/body/v1:";
const ID_DOMAIN: &[u8] = b"ego/pool/grant/v1:";
const GENESIS_DOMAIN: &[u8] = b"ego/genesis/v1:";
const DAY_SECS: i64 = 86_400;
const BAKED_IN: &str = include_str!("../genesis_mainnet.json");

const WAITING_KEY: &[u8] = b"n2pool:waiting";
const WINDOW_KEY: &[u8] = b"n2pool:window";
const KEY_KEY: &[u8] = b"n2pool:key";
const REKEY_KEY: &[u8] = b"n2pool:rekey";
const WARRANT_TO_KEY: &[u8] = b"n2pool:warrant_to";
pub const INDEX_PREFIX: &[u8] = b"n2pool:i:";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Keys {
    #[serde(default)]
    pub pool_key: String,
    #[serde(default)]
    pub backup_key: String,
    #[serde(default)]
    pub warrant_to: String,
    #[serde(default)]
    pub arbiters: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sale_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setup {
    pub keys: Keys,
    pub genesis_ts: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantBody {
    pub pool: String,
    pub to: String,
    pub amount: u64,
    pub purpose: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdBody {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PauseBody {
    pub feature: String,
    pub secs: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RekeyBody {
    pub new_key: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    pub id: String,
    pub pool: String,
    pub to: String,
    pub amount: u64,
    pub purpose: String,
    pub by: String,
    pub created_at: i64,
    pub due_at: i64,
    pub height: u64,
    pub status: String,
    #[serde(default)]
    pub settled_height: u64,
    #[serde(default)]
    pub cancelled_by: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pause {
    pub since: i64,
    pub until: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rekey {
    pub new_key: String,
    pub due_at: i64,
    pub height: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payout {
    pub from: String,
    pub to: String,
    pub amount: u64,
    pub grant: String,
}

pub fn active() -> bool {
    crate::net::is_mainnet()
}

pub fn genesis_keys() -> &'static Keys {
    static KEYS: OnceLock<Keys> = OnceLock::new();
    KEYS.get_or_init(|| serde_json::from_str(BAKED_IN).unwrap_or_default())
}

pub fn setup() -> &'static Setup {
    static SETUP: OnceLock<Setup> = OnceLock::new();
    SETUP.get_or_init(|| Setup { keys: genesis_keys().clone(), genesis_ts: crate::net::GENESIS_TS })
}

pub fn pool_addr(pool: &str) -> Option<&'static str> {
    match pool {
        ECOSYSTEM => Some(crate::chain_db::ECOSYSTEM_ADDR),
        FOUNDATION => Some(crate::chain_db::FOUNDATION_ADDR),
        WARRANT => Some(WARRANT_ADDR),
        _ => None,
    }
}

pub fn is_pool_addr(addr: &str) -> bool {
    POOLS.iter().any(|p| pool_addr(p) == Some(addr))
}

pub fn pool_label(addr: &str) -> Option<&'static str> {
    if addr == WARRANT_ADDR {
        Some("Investor warrant pool")
    } else {
        None
    }
}

pub fn pool_size(pool: &str) -> u64 {
    use crate::tokenomics::{ECOSYSTEM_EGOC, FOUNDATION_EGOC, UEGOC_PER_EGOC, WARRANT_EGOC};
    match pool {
        ECOSYSTEM => (ECOSYSTEM_EGOC - WARRANT_EGOC) * UEGOC_PER_EGOC,
        FOUNDATION => FOUNDATION_EGOC * UEGOC_PER_EGOC,
        WARRANT => WARRANT_EGOC * UEGOC_PER_EGOC,
        _ => 0,
    }
}

pub fn genesis_balances_for(keys: &Keys) -> Vec<(String, u64)> {
    let float = crate::sale_chain::float_for(&keys.sale_key);
    let game = crate::game_chain::reserve_uegoc();
    let mut out: Vec<(String, u64)> = POOLS
        .iter()
        .filter_map(|p| pool_addr(p).map(|a| (a.to_string(), if *p == ECOSYSTEM { pool_size(p).saturating_sub(float).saturating_sub(game) } else { pool_size(p) })))
        .collect();
    out.push((crate::game_chain::GAME_ADDR.to_string(), game));
    if float > 0 {
        out.push((keys.sale_key.clone(), float));
    }
    out
}

pub fn genesis_balances() -> Vec<(String, u64)> {
    genesis_balances_for(genesis_keys())
}

pub fn monthly_cap() -> u64 {
    crate::tokenomics::ECOSYSTEM_EGOC * crate::tokenomics::UEGOC_PER_EGOC * CAP_PERCENT / 100
}

pub fn foundation_released(genesis_ts: i64, at: i64) -> u64 {
    let days = ((at - genesis_ts).max(0) / DAY_SECS).min(VEST_DAYS) as u128;
    (pool_size(FOUNDATION) as u128 * days / VEST_DAYS as u128) as u64
}

pub fn genesis_hash_for(chain_id: u8, timestamp: i64, keys: &Keys, validators: &[crate::genesis::GenesisValidator]) -> String {
    genesis_hash_with(chain_id, timestamp, keys, validators, &crate::claim_chain::digest())
}

pub fn genesis_hash_with(chain_id: u8, timestamp: i64, keys: &Keys, validators: &[crate::genesis::GenesisValidator], claim_digest: &str) -> String {
    let seats: Vec<(&str, &str)> = validators.iter().map(|v| (v.address.as_str(), v.dilithium_pubkey.as_str())).collect();
    let body = serde_json::to_string(&(chain_id, timestamp, keys, genesis_balances_for(keys), seats, claim_digest)).unwrap_or_default();
    let mut m = GENESIS_DOMAIN.to_vec();
    m.extend_from_slice(body.as_bytes());
    blake3::hash(&m).to_hex().to_string()
}

pub fn genesis_problems(s: &Setup) -> Vec<String> {
    let mut out = Vec::new();
    if s.genesis_ts <= 0 {
        out.push("the mainnet launch time is not set".to_string());
    }
    if !key_ok(&s.keys.pool_key) {
        out.push("the genesis names no valid pool key".to_string());
    }
    if !key_ok(&s.keys.backup_key) {
        out.push("the genesis names no valid backup key".to_string());
    }
    if !s.keys.pool_key.is_empty() && s.keys.pool_key == s.keys.backup_key {
        out.push("the pool key and the backup key are the same address".to_string());
    }
    if s.keys.arbiters.is_empty() {
        out.push("the genesis names no market arbiter".to_string());
    }
    if !key_ok(&s.keys.sale_key) {
        out.push("the genesis names no valid sale wallet for Buy".to_string());
    } else if s.keys.sale_key == s.keys.pool_key || s.keys.sale_key == s.keys.backup_key {
        out.push("the sale wallet must differ from the pool key and the backup key".to_string());
    }
    for a in &s.keys.arbiters {
        if !key_ok(a) {
            out.push(format!("market arbiter {a} is not a valid address"));
        }
    }
    if !s.keys.warrant_to.is_empty() && !recipient_ok(&s.keys.warrant_to) {
        out.push("the warrant recipient is not a valid address".to_string());
    }
    out
}

pub fn launch_problems() -> Vec<String> {
    let s = setup();
    let seats = crate::genesis::baked_in();
    let mut out = genesis_problems(s);
    out.extend(crate::genesis::list_problems(&seats));
    out.extend(crate::claim_chain::snapshot_problems(crate::claim_chain::snapshot()));
    if crate::p2p::seed_peers().is_empty() {
        out.push("this build ships no seed peers (seed_peers_mainnet.txt is empty)".to_string());
    }
    let want = genesis_hash_for(crate::net::CHAIN_ID, s.genesis_ts, &s.keys, &seats);
    if want != crate::net::GENESIS_HASH {
        out.push(format!("the genesis hash in net.rs does not match the genesis files and launch time; it should be {want}"));
    }
    out
}

fn key_ok(addr: &str) -> bool {
    match bech32::decode(addr) {
        Ok((hrp, data, _)) => hrp == crate::net::HRP && !data.is_empty() && recipient_ok(addr),
        Err(_) => false,
    }
}

pub fn is_pool_op(tx: &LedgerTx) -> bool {
    USER_TYPES.contains(&tx.tx_type.as_str())
}

pub fn body_hash(call_args: &str) -> String {
    let mut m = BODY_DOMAIN.to_vec();
    m.extend_from_slice(call_args.as_bytes());
    blake3::hash(&m).to_hex().to_string()
}

pub fn memo_for(tx_type: &str, call_args: &str) -> Option<String> {
    if !USER_TYPES.contains(&tx_type) {
        return None;
    }
    let op = tx_type.strip_prefix("pool_")?;
    Some(format!("pool:{op}:{}", body_hash(call_args)))
}

pub fn grant_id(tx_hash: &str) -> String {
    let mut m = ID_DOMAIN.to_vec();
    m.extend_from_slice(tx_hash.as_bytes());
    format!("grant{}", &blake3::hash(&m).to_hex()[..16])
}

pub fn is_grant_id(s: &str) -> bool {
    s.len() == 21 && s.starts_with("grant") && s[5..].bytes().all(|b| b.is_ascii_hexdigit())
}

fn valid_addr(s: &str) -> bool {
    crate::net::accepts_address(s)
        && (20..=100).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

pub fn recipient_ok(addr: &str) -> bool {
    valid_addr(addr) && !is_pool_addr(addr) && !crate::ledger::is_reserved_system_source(addr)
}

pub fn well_formed(tx: &LedgerTx) -> Result<(), String> {
    if !is_pool_op(tx) {
        return Err(format!("{} is not a pool transaction", tx.tx_type));
    }
    if tx.from.is_empty() || tx.to != tx.from || tx.amount != 0 {
        return Err("a pool transaction is a zero-amount transaction to the sender itself".into());
    }
    if tx.call_args.len() > MAX_BODY_BYTES {
        return Err(format!("the body is longer than {MAX_BODY_BYTES} bytes"));
    }
    if tx.memo != memo_for(&tx.tx_type, &tx.call_args) {
        return Err("the memo does not commit to the body".into());
    }
    let unreadable = |e: serde_json::Error| format!("the body is not readable: {e}");
    match tx.tx_type.as_str() {
        TX_GRANT => check_grant(&serde_json::from_str(&tx.call_args).map_err(unreadable)?),
        TX_CANCEL => {
            let b: IdBody = serde_json::from_str(&tx.call_args).map_err(unreadable)?;
            if !is_grant_id(&b.id) {
                return Err("the cancel names no grant".into());
            }
            Ok(())
        }
        TX_PAUSE => {
            let b: PauseBody = serde_json::from_str(&tx.call_args).map_err(unreadable)?;
            if !PAUSABLE.contains(&b.feature.as_str()) {
                return Err(format!("{} cannot be paused", b.feature));
            }
            if !(0..=MAX_PAUSE_SECS).contains(&b.secs) {
                return Err(format!("a pause lasts at most {} days", MAX_PAUSE_SECS / DAY_SECS));
            }
            Ok(())
        }
        _ => {
            let b: RekeyBody = serde_json::from_str(&tx.call_args).map_err(unreadable)?;
            if !b.new_key.is_empty() && !recipient_ok(&b.new_key) {
                return Err("the new pool key is not a valid address".into());
            }
            Ok(())
        }
    }
}

pub fn check_grant(b: &GrantBody) -> Result<(), String> {
    if !POOLS.contains(&b.pool.as_str()) {
        return Err(format!("{} is not a pool", b.pool));
    }
    if !recipient_ok(&b.to) {
        return Err("the grant names no valid recipient".into());
    }
    if b.amount == 0 {
        return Err("a grant pays more than zero".into());
    }
    if b.purpose.trim().is_empty() || b.purpose.len() > MAX_PURPOSE_BYTES {
        return Err(format!("a grant says what it is for in 1 to {MAX_PURPOSE_BYTES} bytes"));
    }
    Ok(())
}

fn load<T: for<'de> Deserialize<'de>>(ov: &Ov, k: &[u8]) -> Option<T> {
    ov.get(k).and_then(|v| serde_json::from_slice(&v).ok())
}

fn save<T: Serialize>(ov: &mut Ov, k: Vec<u8>, v: &T) {
    ov.put(k, serde_json::to_vec(v).unwrap_or_default());
}

fn grant_key(id: &str) -> Vec<u8> {
    format!("n2pool:g:{id}").into_bytes()
}

fn granted_key(pool: &str) -> Vec<u8> {
    format!("n2pool:granted:{pool}").into_bytes()
}

fn owed_key(pool: &str) -> Vec<u8> {
    format!("n2pool:owed:{pool}").into_bytes()
}

fn pause_key(feature: &str) -> Vec<u8> {
    format!("n2pool:pause:{feature}").into_bytes()
}

fn hold_key(grant: &str) -> Vec<u8> {
    format!("n2pool:hold:{grant}").into_bytes()
}

fn votes_holding(ov: &Ov, grant: &str) -> Vec<String> {
    load(ov, &hold_key(grant)).unwrap_or_default()
}

pub fn vote_holding(ov: &Ov, grant: &str) -> Option<String> {
    votes_holding(ov, grant).into_iter().find(|p| crate::dao_chain::arbiter_outcome(ov, p).is_none())
}

pub fn hold_for_vote(ov: &mut Ov, grant: &str, proposal: &str) {
    if !load_grant(ov, grant).is_some_and(|g| g.status == WAITING) {
        return;
    }
    let mut open: Vec<String> = votes_holding(ov, grant)
        .into_iter()
        .filter(|p| p != proposal && crate::dao_chain::arbiter_outcome(ov, p).is_none())
        .collect();
    open.push(proposal.to_string());
    tracing::info!("[Pools] grant {grant} waits for DAO vote {proposal}");
    save(ov, hold_key(grant), &open);
}

fn index_key(created_at: i64, id: &str) -> Vec<u8> {
    format!("n2pool:i:{:020}:{id}", u64::MAX - created_at.max(0) as u64).into_bytes()
}

pub fn index_id(key: &[u8]) -> Option<String> {
    let s = std::str::from_utf8(key).ok()?;
    s.rsplit(':').next().filter(|id| is_grant_id(id)).map(str::to_string)
}

fn u64_at(ov: &Ov, k: &[u8]) -> u64 {
    load(ov, k).unwrap_or(0)
}

fn add_to(ov: &mut Ov, k: Vec<u8>, delta: i128) {
    let cur = u64_at(ov, &k) as i128;
    save(ov, k, &((cur + delta).clamp(0, u64::MAX as i128) as u64));
}

pub fn load_grant(ov: &Ov, id: &str) -> Option<Grant> {
    load(ov, &grant_key(id))
}

pub fn waiting(ov: &Ov) -> Vec<String> {
    load(ov, WAITING_KEY).unwrap_or_default()
}

pub fn pool_key(ov: &Ov, s: &Setup) -> String {
    load(ov, KEY_KEY).unwrap_or_else(|| s.keys.pool_key.clone())
}

pub fn pending_rekey(ov: &Ov) -> Option<Rekey> {
    load(ov, REKEY_KEY)
}

pub fn warrant_to(ov: &Ov, s: &Setup) -> String {
    if !s.keys.warrant_to.is_empty() {
        return s.keys.warrant_to.clone();
    }
    load(ov, WARRANT_TO_KEY).unwrap_or_default()
}

pub fn granted(ov: &Ov, pool: &str) -> u64 {
    u64_at(ov, &granted_key(pool))
}

pub fn owed(ov: &Ov, pool: &str) -> u64 {
    u64_at(ov, &owed_key(pool))
}

pub fn pause(ov: &Ov, feature: &str) -> Pause {
    load(ov, &pause_key(feature)).unwrap_or_default()
}

fn window(ov: &Ov) -> Vec<(i64, u64, String)> {
    load(ov, WINDOW_KEY).unwrap_or_default()
}

pub fn window_used(ov: &Ov, at: i64) -> u64 {
    window(ov).iter().filter(|(t, _, _)| *t > at - CAP_WINDOW_SECS).map(|(_, a, _)| *a).sum()
}

pub fn cap_left(ov: &Ov, at: i64) -> u64 {
    monthly_cap().saturating_sub(window_used(ov, at))
}

pub fn grantable(ov: &Ov, s: &Setup, pool: &str, at: i64, balance: u64) -> u64 {
    let free = balance.saturating_sub(owed(ov, pool));
    let rule = match pool {
        ECOSYSTEM => cap_left(ov, at),
        FOUNDATION => foundation_released(s.genesis_ts, at).saturating_sub(granted(ov, pool)),
        WARRANT => pool_size(WARRANT).saturating_sub(granted(ov, pool)),
        _ => 0,
    };
    free.min(rule)
}

pub fn feature_of(tx: &LedgerTx) -> Option<&'static str> {
    match tx.tx_type.as_str() {
        "deploy" | "call" => Some(CONTRACTS),
        crate::market_chain::TX_OFFER | crate::market_chain::TX_TRADE_OPEN => Some(MARKET),
        crate::shielded_chain::TX_SHIELD | crate::shielded_chain::TX_UNSHIELD => Some(SHIELDED),
        _ => None,
    }
}

pub struct Pauses(BTreeMap<&'static str, i64>);

impl Pauses {
    pub fn none() -> Self {
        Pauses(BTreeMap::new())
    }

    pub fn read(ov: &Ov) -> Self {
        Pauses(PAUSABLE.iter().map(|f| (*f, pause(ov, f).until)).collect())
    }

    pub fn blocks(&self, tx: &LedgerTx, at: i64) -> Option<(&'static str, i64)> {
        let f = feature_of(tx)?;
        let until = self.0.get(f).copied().unwrap_or(0);
        (until > at).then_some((f, until))
    }
}

pub fn validate(ov: &Ov, block: &LedgerBlock, txs: &[LedgerTx]) -> Result<(), String> {
    if !active() {
        return Ok(());
    }
    let pauses = Pauses::read(ov);
    for tx in txs {
        if let Some((f, until)) = pauses.blocks(tx, block.timestamp) {
            return Err(format!("{} {} refused: {f} is paused until {until}", tx.tx_type, tx.hash));
        }
    }
    Ok(())
}

pub fn signer_allowed(ov: &Ov, s: &Setup, tx: &LedgerTx) -> Result<(), String> {
    let pool = pool_key(ov, s);
    let backup = &s.keys.backup_key;
    let is_pool = !pool.is_empty() && tx.from == pool;
    let is_backup = !backup.is_empty() && tx.from == *backup;
    let ok = match tx.tx_type.as_str() {
        TX_GRANT => is_pool,
        TX_CANCEL | TX_PAUSE => is_pool || is_backup,
        TX_REKEY => is_backup,
        _ => false,
    };
    if ok {
        Ok(())
    } else {
        Err(format!("{} is not signed by a key allowed to make it", tx.tx_type))
    }
}

pub fn admit(tx: &LedgerTx) -> Result<(), String> {
    if !active() {
        return Ok(());
    }
    let ov = Ov::new(crate::chain_db::global_db());
    let now = chrono::Utc::now().timestamp();
    if let Some((f, until)) = Pauses::read(&ov).blocks(tx, now) {
        return Err(format!("PAUSED: {f} is paused by the pool key until {until}"));
    }
    if !is_pool_op(tx) {
        return Ok(());
    }
    well_formed(tx)?;
    signer_allowed(&ov, setup(), tx)
}

fn remove_waiting(ov: &mut Ov, id: &str) {
    let mut list = waiting(ov);
    list.retain(|w| w != id);
    save(ov, WAITING_KEY.to_vec(), &list);
}

fn remove_window(ov: &mut Ov, id: &str) {
    let mut w = window(ov);
    let before = w.len();
    w.retain(|(_, _, g)| g != id);
    if w.len() != before {
        save(ov, WINDOW_KEY.to_vec(), &w);
    }
}

fn release(ov: &mut Ov, g: &Grant) {
    add_to(ov, granted_key(&g.pool), -(g.amount as i128));
    if g.pool == ECOSYSTEM {
        remove_window(ov, &g.id);
    }
}

fn op_grant(ov: &mut Ov, s: &Setup, block: &LedgerBlock, tx: &LedgerTx, balance: &dyn Fn(&str) -> u64) -> Result<(), String> {
    let b: GrantBody = serde_json::from_str(&tx.call_args).map_err(|e| e.to_string())?;
    let now = block.timestamp;
    let mut list = waiting(ov);
    if list.len() >= MAX_WAITING {
        return Err(format!("{MAX_WAITING} grants are already waiting"));
    }
    let addr = pool_addr(&b.pool).ok_or("unknown pool")?;
    if b.pool == WARRANT {
        let fixed = warrant_to(ov, s);
        if !fixed.is_empty() && fixed != b.to {
            return Err(format!("the warrant pays only {fixed}"));
        }
    }
    if b.amount > grantable(ov, s, &b.pool, now, balance(addr)) {
        return Err(format!("the {} pool cannot grant {} uEGOC now", b.pool, b.amount));
    }
    let id = grant_id(&tx.hash);
    if load_grant(ov, &id).is_some() {
        return Err("this grant already exists".into());
    }
    let g = Grant {
        id: id.clone(),
        pool: b.pool.clone(),
        to: b.to,
        amount: b.amount,
        purpose: b.purpose.trim().to_string(),
        by: tx.from.clone(),
        created_at: now,
        due_at: now + WAIT_SECS,
        height: block.height,
        status: WAITING.to_string(),
        settled_height: 0,
        cancelled_by: String::new(),
    };
    save(ov, grant_key(&id), &g);
    list.push(id.clone());
    save(ov, WAITING_KEY.to_vec(), &list);
    add_to(ov, owed_key(&b.pool), b.amount as i128);
    add_to(ov, granted_key(&b.pool), b.amount as i128);
    if b.pool == ECOSYSTEM {
        let mut w = window(ov);
        w.retain(|(t, _, _)| *t > now - CAP_WINDOW_SECS);
        w.push((now, b.amount, id.clone()));
        save(ov, WINDOW_KEY.to_vec(), &w);
    }
    ov.put(index_key(now, &id), b"1".to_vec());
    tracing::info!("[Pools] grant {id}: {} uEGOC from the {} pool to {}, pays after {}", g.amount, g.pool, g.to, g.due_at);
    Ok(())
}

pub fn cancel_grant(ov: &mut Ov, id: &str, by: &str, height: u64) -> Result<(), String> {
    let mut g = load_grant(ov, id).ok_or("no such grant")?;
    if g.status != WAITING {
        return Err(format!("the grant is already {}", g.status));
    }
    g.status = CANCELLED.to_string();
    g.cancelled_by = by.to_string();
    g.settled_height = height;
    save(ov, grant_key(id), &g);
    remove_waiting(ov, id);
    add_to(ov, owed_key(&g.pool), -(g.amount as i128));
    release(ov, &g);
    tracing::info!("[Pools] grant {id} cancelled by {by}");
    Ok(())
}

fn op_pause(ov: &mut Ov, block: &LedgerBlock, tx: &LedgerTx) -> Result<(), String> {
    let b: PauseBody = serde_json::from_str(&tx.call_args).map_err(|e| e.to_string())?;
    let now = block.timestamp;
    let mut p = pause(ov, &b.feature);
    let on = p.until > now;
    if b.secs == 0 {
        if !on {
            return Err(format!("{} is not paused", b.feature));
        }
        p.until = now;
    } else if on {
        p.until = (now + b.secs).min(p.since + MAX_PAUSE_SECS);
    } else {
        if p.until > 0 && now < p.until + PAUSE_COOLDOWN_SECS {
            return Err(format!("{} was paused recently; the key can pause it again after {}", b.feature, p.until + PAUSE_COOLDOWN_SECS));
        }
        p = Pause { since: now, until: now + b.secs };
    }
    save(ov, pause_key(&b.feature), &p);
    tracing::info!("[Pools] {} paused until {} by {}", b.feature, p.until, tx.from);
    Ok(())
}

fn op_rekey(ov: &mut Ov, block: &LedgerBlock, tx: &LedgerTx) -> Result<(), String> {
    let b: RekeyBody = serde_json::from_str(&tx.call_args).map_err(|e| e.to_string())?;
    if b.new_key.is_empty() {
        if pending_rekey(ov).is_none() {
            return Err("no key change is waiting".into());
        }
        ov.del(REKEY_KEY.to_vec());
        return Ok(());
    }
    if b.new_key == tx.from {
        return Err("the backup key cannot become the pool key".into());
    }
    let r = Rekey { new_key: b.new_key, due_at: block.timestamp + WAIT_SECS, height: block.height };
    tracing::info!("[Pools] pool key change to {} waits until {}", r.new_key, r.due_at);
    save(ov, REKEY_KEY.to_vec(), &r);
    Ok(())
}

pub fn apply_op(ov: &mut Ov, s: &Setup, block: &LedgerBlock, tx: &LedgerTx, balance: &dyn Fn(&str) -> u64) -> Result<(), String> {
    well_formed(tx)?;
    signer_allowed(ov, s, tx)?;
    match tx.tx_type.as_str() {
        TX_GRANT => op_grant(ov, s, block, tx, balance),
        TX_CANCEL => {
            let b: IdBody = serde_json::from_str(&tx.call_args).map_err(|e| e.to_string())?;
            cancel_grant(ov, &b.id, &tx.from, block.height)
        }
        TX_PAUSE => op_pause(ov, block, tx),
        _ => op_rekey(ov, block, tx),
    }
}

pub fn apply_block(ov: &mut Ov, s: &Setup, block: &LedgerBlock, txs: &[&LedgerTx], balance: &dyn Fn(&str) -> u64) {
    for tx in txs.iter().filter(|t| is_pool_op(t)) {
        if let Err(e) = apply_op(ov, s, block, tx, balance) {
            tracing::info!("[Pools] {} {} had no effect: {e}", tx.tx_type, tx.hash);
        }
    }
}

pub fn settle(ov: &mut Ov, s: &Setup, block: &LedgerBlock, balance: &dyn Fn(&str) -> u64) -> Vec<Payout> {
    let now = block.timestamp;
    if let Some(r) = pending_rekey(ov) {
        if r.due_at <= now {
            tracing::info!("[Pools] the pool key is now {}", r.new_key);
            save(ov, KEY_KEY.to_vec(), &r.new_key);
            ov.del(REKEY_KEY.to_vec());
        }
    }
    let list = waiting(ov);
    if list.is_empty() {
        return Vec::new();
    }
    let mut keep = Vec::new();
    let mut out: Vec<Payout> = Vec::new();
    let mut spent: BTreeMap<String, u64> = BTreeMap::new();
    for id in list {
        let Some(mut g) = load_grant(ov, &id) else { continue };
        if g.status != WAITING {
            continue;
        }
        if g.due_at > now {
            keep.push(id);
            continue;
        }
        if vote_holding(ov, &g.id).is_some_and(|p| crate::dao_chain::arbiter_outcome(ov, &p).is_none()) {
            keep.push(id);
            continue;
        }
        let Some(addr) = pool_addr(&g.pool) else { continue };
        add_to(ov, owed_key(&g.pool), -(g.amount as i128));
        let fixed = if g.pool == WARRANT { warrant_to(ov, s) } else { String::new() };
        let used = spent.get(addr).copied().unwrap_or(0);
        let available = balance(addr).saturating_sub(used);
        if (!fixed.is_empty() && fixed != g.to) || available < g.amount {
            g.status = UNPAID.to_string();
            release(ov, &g);
        } else {
            g.status = PAID.to_string();
            spent.insert(addr.to_string(), used + g.amount);
            if g.pool == WARRANT && fixed.is_empty() {
                save(ov, WARRANT_TO_KEY.to_vec(), &g.to);
            }
            out.push(Payout { from: addr.to_string(), to: g.to.clone(), amount: g.amount, grant: g.id.clone() });
        }
        g.settled_height = block.height;
        tracing::info!("[Pools] grant {} {}", g.id, g.status);
        save(ov, grant_key(&g.id), &g);
    }
    save(ov, WAITING_KEY.to_vec(), &keep);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const EGOC: u64 = 1_000_000;
    const DAY: i64 = 86_400;
    const T0: i64 = 1_800_000_000;

    fn addr(name: &str) -> String {
        format!("{}{name:0<38}", crate::net::ADDR_PREFIX)
    }

    fn setup_for() -> Setup {
        Setup { keys: Keys { pool_key: addr("poolkey"), backup_key: addr("backupkey"), ..Keys::default() }, genesis_ts: T0 }
    }

    fn block(height: u64, timestamp: i64) -> LedgerBlock {
        LedgerBlock { height, timestamp, ..LedgerBlock::default() }
    }

    fn op(from: &str, tx_type: &str, body: &impl Serialize, n: u64) -> LedgerTx {
        let call_args = serde_json::to_string(body).unwrap();
        LedgerTx {
            hash: format!("0x{n:064x}"),
            from: from.to_string(),
            to: from.to_string(),
            memo: memo_for(tx_type, &call_args),
            tx_type: tx_type.to_string(),
            call_args,
            ..LedgerTx::default()
        }
    }

    fn grant(from: &str, pool: &str, to: &str, amount: u64, n: u64) -> LedgerTx {
        op(from, TX_GRANT, &GrantBody { pool: pool.into(), to: to.into(), amount, purpose: "marketing".into() }, n)
    }

    fn full(a: &str) -> u64 {
        POOLS.iter().find(|p| pool_addr(p) == Some(a)).map_or(0, |p| pool_size(p))
    }

    fn run(ov: &mut Ov, s: &Setup, b: &LedgerBlock, txs: &[LedgerTx]) -> Vec<Payout> {
        let paid = settle(ov, s, b, &full);
        let refs: Vec<&LedgerTx> = txs.iter().collect();
        apply_block(ov, s, b, &refs, &full);
        paid
    }

    #[test]
    fn a_grant_waits_seven_days_in_public_then_pays_from_the_pool() {
        let s = setup_for();
        let mut ov = Ov::memory();
        let t = grant(&s.keys.pool_key, ECOSYSTEM, &addr("partner"), 1_000 * EGOC, 1);
        assert!(run(&mut ov, &s, &block(10, T0 + DAY), &[t.clone()]).is_empty());
        let id = grant_id(&t.hash);
        assert_eq!(load_grant(&ov, &id).unwrap().status, WAITING);
        assert!(run(&mut ov, &s, &block(11, T0 + DAY + WAIT_SECS - 1), &[]).is_empty());
        let paid = run(&mut ov, &s, &block(12, T0 + DAY + WAIT_SECS), &[]);
        assert_eq!(paid, vec![Payout { from: crate::chain_db::ECOSYSTEM_ADDR.into(), to: addr("partner"), amount: 1_000 * EGOC, grant: id.clone() }]);
        assert_eq!(load_grant(&ov, &id).unwrap().status, PAID);
        assert!(waiting(&ov).is_empty());
        assert_eq!(owed(&ov, ECOSYSTEM), 0);
    }

    #[test]
    fn nobody_but_the_pool_key_can_make_a_grant() {
        let s = setup_for();
        let mut ov = Ov::memory();
        let thief = addr("thief");
        run(&mut ov, &s, &block(1, T0), &[grant(&thief, ECOSYSTEM, &thief, EGOC, 1), grant(&s.keys.backup_key, ECOSYSTEM, &thief, EGOC, 2)]);
        assert!(waiting(&ov).is_empty());
        assert!(run(&mut ov, &s, &block(2, T0 + 30 * DAY), &[]).is_empty());
    }

    #[test]
    fn ecosystem_grants_stop_at_two_percent_per_thirty_days() {
        let s = setup_for();
        let mut ov = Ov::memory();
        assert_eq!(monthly_cap(), 4_000_000 * EGOC);
        let k = s.keys.pool_key.clone();
        run(&mut ov, &s, &block(1, T0), &[grant(&k, ECOSYSTEM, &addr("a"), 3_000_000 * EGOC, 1)]);
        run(&mut ov, &s, &block(2, T0 + DAY), &[grant(&k, ECOSYSTEM, &addr("b"), 1_000_001 * EGOC, 2)]);
        assert_eq!(waiting(&ov).len(), 1);
        run(&mut ov, &s, &block(3, T0 + 2 * DAY), &[grant(&k, ECOSYSTEM, &addr("b"), 1_000_000 * EGOC, 3)]);
        assert_eq!(waiting(&ov).len(), 2);
        assert_eq!(cap_left(&ov, T0 + 2 * DAY), 0);
        run(&mut ov, &s, &block(4, T0 + 29 * DAY), &[grant(&k, ECOSYSTEM, &addr("c"), EGOC, 4)]);
        assert!(load_grant(&ov, &grant_id(&format!("0x{:064x}", 4))).is_none());
        run(&mut ov, &s, &block(5, T0 + 30 * DAY + 1), &[grant(&k, ECOSYSTEM, &addr("c"), 3_000_000 * EGOC, 5)]);
        assert_eq!(load_grant(&ov, &grant_id(&format!("0x{:064x}", 5))).unwrap().status, WAITING);
    }

    #[test]
    fn a_cancelled_grant_never_pays_and_frees_the_cap() {
        let s = setup_for();
        let mut ov = Ov::memory();
        let k = s.keys.pool_key.clone();
        let t1 = grant(&k, ECOSYSTEM, &addr("a"), 4_000_000 * EGOC, 1);
        let t2 = grant(&k, ECOSYSTEM, &addr("b"), 2_000_000 * EGOC, 2);
        run(&mut ov, &s, &block(1, T0), &[t1.clone()]);
        let stranger = op(&addr("thief"), TX_CANCEL, &IdBody { id: grant_id(&t1.hash) }, 3);
        run(&mut ov, &s, &block(2, T0 + DAY), &[stranger]);
        assert_eq!(load_grant(&ov, &grant_id(&t1.hash)).unwrap().status, WAITING);
        let by_backup = op(&s.keys.backup_key, TX_CANCEL, &IdBody { id: grant_id(&t1.hash) }, 4);
        run(&mut ov, &s, &block(3, T0 + 2 * DAY), &[by_backup]);
        let g = load_grant(&ov, &grant_id(&t1.hash)).unwrap();
        assert_eq!((g.status.as_str(), g.cancelled_by.as_str()), (CANCELLED, s.keys.backup_key.as_str()));
        assert_eq!(cap_left(&ov, T0 + 2 * DAY), monthly_cap());
        run(&mut ov, &s, &block(4, T0 + 3 * DAY), &[t2.clone()]);
        let paid = run(&mut ov, &s, &block(5, T0 + 20 * DAY), &[]);
        assert_eq!(paid.len(), 1);
        assert_eq!(paid[0].grant, grant_id(&t2.hash));
        let again = op(&k, TX_CANCEL, &IdBody { id: grant_id(&t2.hash) }, 5);
        run(&mut ov, &s, &block(6, T0 + 21 * DAY), &[again]);
        assert_eq!(load_grant(&ov, &grant_id(&t2.hash)).unwrap().status, PAID);
    }

    #[test]
    fn foundation_grants_only_spend_coins_released_by_block_time() {
        let s = setup_for();
        let mut ov = Ov::memory();
        let k = s.keys.pool_key.clone();
        assert_eq!(foundation_released(T0, T0 + DAY - 1), 0);
        assert_eq!(foundation_released(T0, T0 + VEST_DAYS * DAY), pool_size(FOUNDATION));
        assert_eq!(foundation_released(T0, T0 + 10 * VEST_DAYS * DAY), pool_size(FOUNDATION));
        run(&mut ov, &s, &block(1, T0 + 100), &[grant(&k, FOUNDATION, &addr("dev"), EGOC, 1)]);
        assert!(waiting(&ov).is_empty());
        let year = foundation_released(T0, T0 + 365 * DAY);
        assert_eq!(year, 37_474_332_648_870);
        run(&mut ov, &s, &block(2, T0 + 365 * DAY), &[grant(&k, FOUNDATION, &addr("dev"), year + 1, 2)]);
        assert!(waiting(&ov).is_empty());
        run(&mut ov, &s, &block(3, T0 + 365 * DAY), &[grant(&k, FOUNDATION, &addr("dev"), year, 3)]);
        assert_eq!(waiting(&ov).len(), 1);
        run(&mut ov, &s, &block(4, T0 + 365 * DAY), &[grant(&k, FOUNDATION, &addr("dev"), EGOC, 4)]);
        assert_eq!(waiting(&ov).len(), 1);
    }

    #[test]
    fn the_warrant_pays_only_the_first_recipient_it_paid() {
        let s = setup_for();
        let mut ov = Ov::memory();
        let k = s.keys.pool_key.clone();
        run(&mut ov, &s, &block(1, T0), &[grant(&k, WARRANT, &addr("investor"), 10_000_000 * EGOC, 1)]);
        run(&mut ov, &s, &block(2, T0 + DAY), &[grant(&k, WARRANT, &addr("other"), 10_000_000 * EGOC, 2)]);
        let first = run(&mut ov, &s, &block(3, T0 + WAIT_SECS), &[]);
        assert_eq!(first.len(), 1);
        assert_eq!(warrant_to(&ov, &s), addr("investor"));
        assert!(run(&mut ov, &s, &block(4, T0 + DAY + WAIT_SECS), &[]).is_empty());
        assert_eq!(load_grant(&ov, &grant_id(&format!("0x{:064x}", 2))).unwrap().status, UNPAID);
        assert_eq!(granted(&ov, WARRANT), 10_000_000 * EGOC);
        let mut fixed = setup_for();
        fixed.keys.warrant_to = addr("investor");
        let mut ov2 = Ov::memory();
        run(&mut ov2, &fixed, &block(1, T0), &[grant(&k, WARRANT, &addr("other"), EGOC, 1)]);
        assert!(waiting(&ov2).is_empty());
    }

    #[test]
    fn a_grant_never_promises_more_than_the_pool_holds() {
        let s = setup_for();
        let mut ov = Ov::memory();
        let k = s.keys.pool_key.clone();
        let thin = |a: &str| if a == WARRANT_ADDR { 5 * EGOC } else { full(a) };
        let refs = [grant(&k, WARRANT, &addr("investor"), 4 * EGOC, 1), grant(&k, WARRANT, &addr("investor"), 2 * EGOC, 2)];
        let r: Vec<&LedgerTx> = refs.iter().collect();
        apply_block(&mut ov, &s, &block(1, T0), &r, &thin);
        assert_eq!(waiting(&ov).len(), 1);
        assert_eq!(grantable(&ov, &s, WARRANT, T0, 5 * EGOC), EGOC);
        let poorer = |a: &str| if a == WARRANT_ADDR { 3 * EGOC } else { full(a) };
        assert!(settle(&mut ov, &s, &block(2, T0 + WAIT_SECS), &poorer).is_empty());
        assert_eq!(load_grant(&ov, &grant_id(&refs[0].hash)).unwrap().status, UNPAID);
        assert_eq!((owed(&ov, WARRANT), granted(&ov, WARRANT)), (0, 0));
    }

    #[test]
    fn a_pause_lasts_at_most_seven_days_and_cannot_be_chained() {
        let s = setup_for();
        let mut ov = Ov::memory();
        let k = s.keys.pool_key.clone();
        let call = LedgerTx { tx_type: "call".into(), ..LedgerTx::default() };
        let send = LedgerTx { tx_type: "transfer".into(), ..LedgerTx::default() };
        let p = |secs: i64, n: u64| op(&k, TX_PAUSE, &PauseBody { feature: CONTRACTS.into(), secs }, n);
        run(&mut ov, &s, &block(1, T0), &[p(3 * DAY, 1)]);
        assert!(Pauses::read(&ov).blocks(&call, T0 + DAY).is_some());
        assert!(Pauses::read(&ov).blocks(&send, T0 + DAY).is_none());
        run(&mut ov, &s, &block(3, T0 + 2 * DAY), &[p(MAX_PAUSE_SECS, 2)]);
        assert_eq!(pause(&ov, CONTRACTS).until, T0 + MAX_PAUSE_SECS);
        assert!(Pauses::read(&ov).blocks(&call, T0 + MAX_PAUSE_SECS).is_none());
        run(&mut ov, &s, &block(4, T0 + MAX_PAUSE_SECS + DAY), &[p(DAY, 3)]);
        assert_eq!(pause(&ov, CONTRACTS).until, T0 + MAX_PAUSE_SECS);
        run(&mut ov, &s, &block(5, T0 + MAX_PAUSE_SECS + PAUSE_COOLDOWN_SECS), &[p(DAY, 4)]);
        assert_eq!(pause(&ov, CONTRACTS).since, T0 + MAX_PAUSE_SECS + PAUSE_COOLDOWN_SECS);
        run(&mut ov, &s, &block(6, T0 + MAX_PAUSE_SECS + PAUSE_COOLDOWN_SECS + 60), &[p(0, 5)]);
        assert!(Pauses::read(&ov).blocks(&call, T0 + MAX_PAUSE_SECS + PAUSE_COOLDOWN_SECS + 61).is_none());
        let stranger = op(&addr("thief"), TX_PAUSE, &PauseBody { feature: MARKET.into(), secs: DAY }, 6);
        run(&mut ov, &s, &block(7, T0 + 100 * DAY), &[stranger]);
        assert_eq!(pause(&ov, MARKET), Pause::default());
    }

    #[test]
    fn the_backup_key_replaces_the_pool_key_after_seven_days() {
        let s = setup_for();
        let mut ov = Ov::memory();
        let old = s.keys.pool_key.clone();
        let new = addr("newpoolkey");
        let by_pool = op(&old, TX_REKEY, &RekeyBody { new_key: addr("thief") }, 1);
        run(&mut ov, &s, &block(1, T0), &[by_pool]);
        assert!(pending_rekey(&ov).is_none());
        run(&mut ov, &s, &block(2, T0), &[op(&s.keys.backup_key, TX_REKEY, &RekeyBody { new_key: new.clone() }, 2)]);
        run(&mut ov, &s, &block(3, T0 + DAY), &[op(&old, TX_REKEY, &RekeyBody { new_key: String::new() }, 3)]);
        assert!(pending_rekey(&ov).is_some());
        run(&mut ov, &s, &block(4, T0 + WAIT_SECS - 1), &[]);
        assert_eq!(pool_key(&ov, &s), old);
        run(&mut ov, &s, &block(5, T0 + WAIT_SECS), &[grant(&old, ECOSYSTEM, &addr("a"), EGOC, 4)]);
        assert_eq!(pool_key(&ov, &s), new);
        assert!(waiting(&ov).is_empty());
        run(&mut ov, &s, &block(6, T0 + WAIT_SECS + 1), &[grant(&new, ECOSYSTEM, &addr("a"), EGOC, 5)]);
        assert_eq!(waiting(&ov).len(), 1);
    }

    #[test]
    fn a_grant_under_a_dao_vote_waits_for_the_result() {
        let s = setup_for();
        let mut ov = Ov::memory();
        let t = grant(&s.keys.pool_key, ECOSYSTEM, &addr("partner"), EGOC, 1);
        run(&mut ov, &s, &block(1, T0), &[t.clone()]);
        let id = grant_id(&t.hash);
        hold_for_vote(&mut ov, &id, "dao1");
        hold_for_vote(&mut ov, &id, "dao2");
        assert_eq!(vote_holding(&ov, &id).as_deref(), Some("dao1"));
        assert!(run(&mut ov, &s, &block(2, T0 + 30 * DAY), &[]).is_empty());
        ov.put(b"dao:ao:dao1".to_vec(), vec![crate::dao_chain::OUTCOME_REJECTED]);
        assert_eq!(vote_holding(&ov, &id).as_deref(), Some("dao2"), "a failed first vote does not free the grant");
        assert!(run(&mut ov, &s, &block(3, T0 + 30 * DAY + 1), &[]).is_empty());
        hold_for_vote(&mut ov, &id, "dao3");
        ov.put(b"dao:ao:dao2".to_vec(), vec![crate::dao_chain::OUTCOME_REJECTED]);
        assert!(run(&mut ov, &s, &block(4, T0 + 30 * DAY + 2), &[]).is_empty(), "a vote opened later holds it too");
        ov.put(b"dao:ao:dao3".to_vec(), vec![crate::dao_chain::OUTCOME_REJECTED]);
        assert_eq!(run(&mut ov, &s, &block(5, T0 + 30 * DAY + 3), &[]).len(), 1);
    }

    #[test]
    fn malformed_pool_transactions_have_no_effect() {
        let s = setup_for();
        let mut ov = Ov::memory();
        let k = s.keys.pool_key.clone();
        let mut bad_memo = grant(&k, ECOSYSTEM, &addr("a"), EGOC, 1);
        bad_memo.memo = Some("pool:grant:00".into());
        let mut with_amount = grant(&k, ECOSYSTEM, &addr("a"), EGOC, 2);
        with_amount.amount = 5;
        let to_pool = grant(&k, ECOSYSTEM, crate::chain_db::FOUNDATION_ADDR, EGOC, 3);
        let no_purpose = op(&k, TX_GRANT, &GrantBody { pool: ECOSYSTEM.into(), to: addr("a"), amount: EGOC, purpose: " ".into() }, 4);
        let bad_pool = grant(&k, "treasury", &addr("a"), EGOC, 5);
        run(&mut ov, &s, &block(1, T0), &[bad_memo, with_amount, to_pool, no_purpose, bad_pool]);
        assert!(waiting(&ov).is_empty());
    }

    #[test]
    fn the_pools_add_up_to_the_ecosystem_and_foundation_shares() {
        let total: u64 = genesis_balances().iter().map(|(_, a)| *a).sum();
        let want = (crate::tokenomics::ECOSYSTEM_EGOC + crate::tokenomics::FOUNDATION_EGOC) * EGOC;
        assert_eq!(total, want);
        assert!(genesis_balances().iter().all(|(a, _)| crate::ledger::is_reserved_system_source(a) || !active() || *a == genesis_keys().sale_key));
    }

    #[test]
    fn an_unfinished_genesis_is_reported() {
        let empty = Setup { keys: Keys::default(), genesis_ts: 0 };
        assert_eq!(genesis_problems(&empty).len(), 5);
    }

    #[test]
    fn a_sale_wallet_takes_its_float_out_of_the_ecosystem_pool_and_into_the_genesis_hash() {
        let mut keys = Keys::default();
        let before = genesis_hash_with(0, T0, &keys, &[], "d");
        assert_eq!(genesis_balances_for(&keys).len(), POOLS.len() + 1);
        keys.sale_key = ego_core::KeyPair::from_bytes(&[41u8; 32]).unwrap().derive_bech32_address(crate::net::CHAIN_ID as u32, ego_core::AddressType::EOA, crate::net::HRP).unwrap();
        let with = genesis_balances_for(&keys);
        let float = crate::sale_chain::FLOAT_EGOC * EGOC;
        assert!(with.contains(&(keys.sale_key.clone(), float)));
        assert!(with.contains(&(crate::chain_db::ECOSYSTEM_ADDR.to_string(), pool_size(ECOSYSTEM) - float - crate::game_chain::reserve_uegoc())));
        assert_eq!(with.iter().map(|(_, a)| *a).sum::<u64>(), genesis_balances_for(&Keys::default()).iter().map(|(_, a)| *a).sum::<u64>());
        assert_ne!(genesis_hash_with(0, T0, &keys, &[], "d"), before);
        assert_eq!(serde_json::to_string(&Keys::default()).unwrap().contains("sale_key"), false, "an empty sale key leaves old genesis hashes unchanged");
        let mut same = keys.clone();
        same.pool_key = keys.sale_key.clone();
        let s = Setup { keys: same, genesis_ts: T0 };
        assert!(genesis_problems(&s).iter().any(|p| p.contains("must differ")));
    }

    #[cfg(feature = "mainnet")]
    #[test]
    fn the_mainnet_genesis_hash_commits_to_the_genesis_file() {
        let want = genesis_hash_for(crate::net::CHAIN_ID, crate::net::GENESIS_TS, genesis_keys(), &crate::genesis::baked_in());
        assert_eq!(crate::net::GENESIS_HASH, want, "set the mainnet GENESIS_HASH in net.rs to {want}");
    }
}
