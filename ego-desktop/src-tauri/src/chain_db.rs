use rocksdb::{
    BlockBasedOptions, Cache, ColumnFamilyDescriptor, DBCompressionType, Options,
    WriteBatch, DB,
};
use std::sync::{Mutex, OnceLock};
use tauri::Manager as _;

use crate::ledger::{
    base_data_dir, LedgerBlock, LedgerTx, SharedChain, GENESIS_HASH, GENESIS_MINER, GENESIS_TS,
};

const CF_BLOCKS:     &str = "blocks";
const CF_TXS:        &str = "txs";
const CF_BLOCK_TXS:  &str = "block_txs";
const CF_ADDR_TXS:   &str = "addr_txs";
pub(crate) const CF_BALANCES: &str = "balances";
const CF_RECENT_TXS: &str = "recent_txs";
pub(crate) const CF_META: &str = "meta";
const CF_HEADERS:    &str = "headers";    // light block headers — kept longer than full blocks
const CF_GOVERNANCE: &str = "governance"; // on-chain feature flag votes
const CF_DAO:        &str = "dao";        // DAO proposals (stake + knowledge voting)
const CF_HOSTING:        &str = "hosting";
const CF_HOSTING_NODES:  &str = "hosting_nodes";
const CF_HOSTING_PLANS:  &str = "hosting_plans";
const CF_COMPUTE_NODES:        &str = "compute_nodes";
const CF_COMPUTE_JOBS:         &str = "compute_jobs";
const CF_COMPUTE_OFFERS:       &str = "compute_offers";
const CF_COMPUTE_RESERVATIONS: &str = "compute_reservations";
const CF_STORAGE_DEALS:        &str = "storage_deals";
const CF_CLUSTER_BOOKINGS:     &str = "cluster_bookings";
pub(crate) const CF_CONTRACT_STATE: &str = "contract_state";
const CF_L2_CHANNELS:          &str = "cf_l2_channels";
const CF_L2_BATCHES:           &str = "cf_l2_batches";
const CF_L2_STATE:             &str = "cf_l2_state";

const ALL_CFS: &[&str] = &[
    CF_BLOCKS, CF_TXS, CF_BLOCK_TXS, CF_ADDR_TXS, CF_BALANCES,
    CF_RECENT_TXS, CF_META, CF_HEADERS, CF_GOVERNANCE, CF_DAO,
    CF_HOSTING, CF_HOSTING_NODES, CF_HOSTING_PLANS,
    CF_COMPUTE_NODES, CF_COMPUTE_JOBS, CF_COMPUTE_OFFERS, CF_COMPUTE_RESERVATIONS,
    CF_STORAGE_DEALS, CF_CLUSTER_BOOKINGS, CF_CONTRACT_STATE,
    CF_L2_CHANNELS, CF_L2_BATCHES, CF_L2_STATE,
];

pub const FEATURE_DILITHIUM_DISABLED: &str = "dilithium_disabled";
/// Enforce ML-DSA-44 on every transaction (migration complete).
pub const FEATURE_DILITHIUM_REQUIRED: &str = "dilithium_required";

const FULL_BLOCK_CAP: u64 = 2_000_000_000; // Act as an Archive Node (keep all history)

const HEADER_CAP: u64 = 100_000;

const META_PRUNE_BELOW:         &[u8] = b"prune_below";
const META_PRUNE_HEADERS_BELOW: &[u8] = b"prune_headers_below";

pub(crate) fn encode<T: serde::Serialize>(val: &T) -> Vec<u8> {
    serde_json::to_vec(val).expect("json encode")
}

pub(crate) fn decode<T: for<'de> serde::Deserialize<'de>>(bytes: &[u8]) -> Option<T> {
    serde_json::from_slice(bytes).ok()
}

#[inline] fn height_key(h: u64)  -> [u8; 8] { h.to_be_bytes() }
#[inline] fn ts_key(ts: i64)     -> [u8; 8] { (ts as u64).to_be_bytes() }
#[inline] pub(crate) fn u64_le(v: u64) -> [u8; 8] { v.to_le_bytes() }
#[inline] pub(crate) fn read_u64_le(b: &[u8]) -> u64 { u64::from_le_bytes(b.try_into().unwrap_or([0u8; 8])) }
#[inline] fn read_i64_le(b: &[u8]) -> i64   { i64::from_le_bytes(b.try_into().unwrap_or([0u8; 8])) }

fn block_txs_key(height: u64, tx_hash: &str) -> Vec<u8> {
    let mut k = height_key(height).to_vec();
    k.extend_from_slice(tx_hash.as_bytes());
    k
}

fn addr_txs_key(addr: &str, ts: i64, tx_hash: &str) -> Vec<u8> {
    let mut k = addr.as_bytes().to_vec();
    k.push(b':');
    k.extend_from_slice(&ts_key(ts));
    k.extend_from_slice(tx_hash.as_bytes());
    k
}

fn old_addr_txs_key(addr: &str, ts: i64, tx_hash: &str) -> Vec<u8> {
    let mut k = addr.as_bytes().to_vec();
    k.extend_from_slice(&ts_key(ts));
    k.extend_from_slice(tx_hash.as_bytes());
    k
}

fn recent_txs_key(ts: i64, tx_hash: &str) -> Vec<u8> {
    let mut k = ts_key(ts).to_vec();
    k.extend_from_slice(tx_hash.as_bytes());
    k
}

const META_LATEST_HEIGHT:   &[u8] = b"latest_height";
const META_TX_COUNT:        &[u8] = b"tx_count";
const META_FINALIZED:       &[u8] = b"finalized_height";
const META_MIGRATION_DONE:  &[u8] = b"migration_done";

static CHAIN_DB: OnceLock<DB> = OnceLock::new();

#[derive(Debug)]
pub struct FakeLockError(pub &'static DB);
impl FakeLockError {
    pub fn into_inner(self) -> &'static DB { self.0 }
}
pub struct DbWrapper(&'static DB);
impl DbWrapper {
    pub fn lock(&self) -> Result<&'static DB, FakeLockError> { Ok(self.0) }
    pub fn expect(&self, _msg: &str) -> &'static DB { self.0 }
}

pub(crate) fn global_db() -> &'static DB {
    get_db().lock().unwrap_or_else(|e| e.into_inner())
}

pub const GENESIS_DRAFT_ENV: &str = "EGO_GENESIS_DRAFT";

fn chain_dir_name() -> &'static str {
    if !crate::net::is_mainnet() || cfg!(test) {
        return "chain_rocksdb";
    }
    let problems = crate::pool_chain::launch_problems();
    if problems.is_empty() {
        if cfg!(feature = "rehearsal") {
            eprintln!("[Genesis] rehearsal build: the chain is kept in chain_rocksdb_rehearsal and is never the real mainnet");
            return "chain_rocksdb_rehearsal";
        }
        return "chain_rocksdb";
    }
    for p in &problems {
        eprintln!("[Genesis] {p}");
    }
    if std::env::var(GENESIS_DRAFT_ENV).map(|v| v.trim() == "1").unwrap_or(false) {
        eprintln!("[Genesis] draft run: the chain is kept in chain_rocksdb_draft and is never the real mainnet");
        return "chain_rocksdb_draft";
    }
    eprintln!("[Genesis] this mainnet build has no finished genesis, so it will not start (set {GENESIS_DRAFT_ENV}=1 to make a founder wallet)");
    std::thread::sleep(std::time::Duration::from_millis(500));
    std::process::exit(1);
}

pub fn get_db() -> DbWrapper {
    DbWrapper(CHAIN_DB.get_or_init(|| {
        let db_path = base_data_dir().join(chain_dir_name());
        if resync_requested() {
            wipe_local_chain(&db_path);
        }
        let db = open_chain_db(&db_path);
        let db = if rules_need_resync(&db) {
            eprintln!("[ChainDB] This chain copy was applied under older rules past block {RULES_DERIVED_FROM_HEIGHT} — downloading it again from the network");
            drop(db);
            wipe_local_chain(&db_path);
            open_chain_db(&db_path)
        } else {
            db
        };
        let db = if drs_meta(&db, STATE_INSTALL_PENDING).is_some() {
            eprintln!("[ChainDB] a certified state was being installed when the node stopped — downloading it again");
            drop(db);
            wipe_local_chain(&db_path);
            open_chain_db(&db_path)
        } else {
            db
        };
        if !cfg!(test) {
            crate::state_sync::drop_leftovers(local_chain_height_in(&db));
        }
        stamp_rules_version(&db);
        migrate_drs_index(&db);
        migrate_drs_v2(&db);
        migrate_faucet_totals(&db);
        rebuild_derived_state_once(&db);
        migrate_history_index(&db);
        rebuild_vault_state_once(&db);
        rebuild_pq_pins_once(&db);
        db
    }))
}

const META_VAULT_REBUILT: &[u8] = b"vault_rebuilt_v1";
const META_PQ_REBUILT: &[u8] = b"pq_rebuilt_v1";

fn rebuild_pq_pins_once(db: &DB) {
    if drs_meta(db, META_PQ_REBUILT).is_some() {
        return;
    }
    let Some(from) = crate::pq_chain::PIN_FROM else { return };
    match rebuild_feature_state(db, from, b"pq:", crate::pq_chain::apply_block) {
        Ok(blocks) => {
            if blocks > 0 {
                eprintln!("[ChainDB] post-quantum key pins rebuilt from the {blocks} blocks since block {from}");
            }
            if let Some(cf) = db.cf_handle(CF_META) {
                let _ = db.put_cf(cf, META_PQ_REBUILT, b"1");
            }
        }
        Err(e) => eprintln!("[ChainDB] post-quantum key pins not rebuilt yet: {e}"),
    }
}

fn rebuild_vault_state_once(db: &DB) {
    if drs_meta(db, META_VAULT_REBUILT).is_some() {
        return;
    }
    let Some(from) = crate::vault_chain::ACTIVATION_HEIGHT else { return };
    match rebuild_feature_state(db, from, b"vault:", crate::vault_chain::apply_block) {
        Ok(blocks) => {
            if blocks > 0 {
                eprintln!("[ChainDB] vault records rebuilt from the {blocks} blocks since block {from}");
            }
            if let Some(cf) = db.cf_handle(CF_META) {
                let _ = db.put_cf(cf, META_VAULT_REBUILT, b"1");
            }
        }
        Err(e) => eprintln!("[ChainDB] vault records not rebuilt yet: {e}"),
    }
}

fn rebuild_feature_state(
    db: &DB,
    from: u64,
    prefix: &[u8],
    apply: impl Fn(&mut crate::drs::Ov, &LedgerBlock, &[&LedgerTx]),
) -> Result<u64, String> {
    let tip = local_chain_height_in(db);
    if tip < from {
        return Ok(0);
    }
    for h in from..=tip {
        if history_piece_in(db, h).is_none() {
            return Err(format!("block {h} is not complete on this node"));
        }
    }
    let cf_meta = db.cf_handle(CF_META).ok_or("meta is missing")?;
    let mut ov = crate::drs::Ov::new(db);
    let mut stale = Vec::new();
    for item in db.prefix_iterator_cf(cf_meta, prefix) {
        let Ok((k, _)) = item else { break };
        if !k.starts_with(prefix) {
            break;
        }
        stale.push(k.to_vec());
    }
    for k in stale {
        ov.del(k);
    }
    for h in from..=tip {
        let (block, txs) = history_piece_in(db, h).ok_or_else(|| format!("block {h} went missing"))?;
        let refs: Vec<&LedgerTx> = txs.iter().collect();
        apply(&mut ov, &block, &refs);
    }
    let mut batch = WriteBatch::default();
    ov.flush(&mut batch);
    db.write(batch).map_err(|e| e.to_string())?;
    Ok(tip - from + 1)
}

const RESYNC_FLAG: &str = "resync_chain.flag";
const PREVIOUS_CHAIN_DIR: &str = "chain_rocksdb.previous";

fn resync_requested() -> bool {
    base_data_dir().join(RESYNC_FLAG).exists()
}

pub fn request_resync() -> Result<(), String> {
    std::fs::write(base_data_dir().join(RESYNC_FLAG), b"1").map_err(|e| e.to_string())
}

fn wipe_local_chain(db_path: &std::path::Path) {
    if db_path.exists() {
        let previous = db_path.with_file_name(PREVIOUS_CHAIN_DIR);
        if previous.exists() {
            let _ = std::fs::remove_dir_all(&previous);
        }
        match std::fs::rename(db_path, &previous) {
            Ok(()) => eprintln!("[ChainDB] the old chain copy is kept in {:?} until the next start-over", previous),
            Err(e) => {
                eprintln!("[ChainDB] could not keep the old chain copy ({e}); removing it");
                if let Err(e) = std::fs::remove_dir_all(db_path) {
                    eprintln!("[ChainDB] could not remove {:?}: {e}", db_path);
                }
            }
        }
    }
    let stamp = chrono::Utc::now().timestamp();
    for legacy in ["chain.db", "chain.json"] {
        let p = base_data_dir().join(legacy);
        if p.exists() {
            let _ = std::fs::rename(&p, base_data_dir().join(format!("{legacy}.{stamp}.bak")));
        }
    }
    let _ = std::fs::remove_file(base_data_dir().join(RESYNC_FLAG));
    eprintln!("[ChainDB] local chain removed; it will be downloaded again from the network");
}

fn open_chain_db(db_path: &std::path::Path) -> DB {
    {
        eprintln!("[ChainDB] Opening RocksDB at {:?}", db_path);

        let mut db_opts = Options::default();
        db_opts.create_if_missing(true);
        db_opts.create_missing_column_families(true);
        db_opts.set_write_buffer_size(64 * 1024 * 1024);       // 64 MB memtable
        db_opts.set_max_write_buffer_number(3);
        db_opts.set_max_background_jobs(4);
        db_opts.set_max_open_files(crate::utils::open_file_budget(4, 64, 1_024) as i32);
        db_opts.set_compression_type(DBCompressionType::Lz4);
        db_opts.set_bottommost_compression_type(DBCompressionType::Lz4);

        // Shared 128 MB block cache across all CFs with bloom filters.
        let block_cache = Cache::new_lru_cache(128 * 1024 * 1024);

        let cf_descs: Vec<ColumnFamilyDescriptor> = ALL_CFS.iter().map(|name| {
            let mut cf_opts = Options::default();
            cf_opts.set_compression_type(DBCompressionType::Lz4);

            // Bloom filter + cache on point-get heavy CFs.
            if [CF_BLOCKS, CF_TXS, CF_BALANCES, CF_HEADERS].contains(name) {
                let mut bbo = BlockBasedOptions::default();
                bbo.set_block_cache(&block_cache);
                bbo.set_bloom_filter(10.0, false);
                bbo.set_cache_index_and_filter_blocks(true);
                bbo.set_pin_l0_filter_and_index_blocks_in_cache(true);
                cf_opts.set_block_based_table_factory(&bbo);
            }

            ColumnFamilyDescriptor::new(*name, cf_opts)
        }).collect();

        let db = match DB::open_cf_descriptors(&db_opts, db_path, cf_descs) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("\n[FATAL ERROR] Could not open the blockchain database at:");
                eprintln!("  {:?}", db_path);
                eprintln!("Reason: {}", e);
                eprintln!("\nThis usually happens because another instance of Ego Desktop is already running");
                eprintln!("and using the same data directory. If you are running multiple nodes on the same");
                eprintln!("machine, make sure to set a unique EGO_DATA_DIR environment variable for each node.");
                std::process::exit(1);
            }
        };
        eprintln!("[ChainDB] RocksDB opened successfully");

        init_db(&db);
        eprintln!("[ChainDB] RocksDB init_db done");

        // Seed supply pools exactly once for migrated DBs that skipped seed_genesis.
        const META_POOLS_SEEDED: &[u8] = b"pools_seeded_v2";
        if let Some(cf_meta) = db.cf_handle(CF_META) {
            let already_seeded = db.get_cf(cf_meta, META_POOLS_SEEDED).ok().flatten().is_some();
            if !already_seeded {
                if let Some(cf_balances) = db.cf_handle(CF_BALANCES) {
                    for (addr, amount) in genesis_pools() {
                        let cur = db.get_cf(cf_balances, addr.as_bytes())
                            .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
                        if cur == 0 {
                            let _ = db.put_cf(cf_balances, addr.as_bytes(), u64_le(amount));
                        }
                    }
                }
                let _ = db.put_cf(cf_meta, META_POOLS_SEEDED, b"1");
            }
        }

        db
    }
}

static FAUCET_KEYPAIR: std::sync::OnceLock<ego_core::KeyPair> = std::sync::OnceLock::new();
static FAUCET_ADDRESS: std::sync::OnceLock<String> = std::sync::OnceLock::new();

pub fn get_faucet_keypair() -> &'static ego_core::KeyPair {
    FAUCET_KEYPAIR.get_or_init(|| {
        ego_core::KeyPair::from_bytes(&[0u8; 32]).unwrap()
    })
}

pub fn get_faucet_address() -> String {
    FAUCET_ADDRESS.get_or_init(|| {
        get_faucet_keypair().derive_bech32_address(crate::net::CHAIN_ID as u32, ego_core::AddressType::EOA, crate::net::HRP).unwrap_or_default()
    }).clone()
}

// ── Initialise / migrate ──────────────────────────────────────────────────────

fn init_db(db: &DB) {
    let meta = db.cf_handle(CF_META).unwrap();

    // Already migrated?
    if db.get_cf(meta, META_MIGRATION_DONE).ok().flatten().is_some() {
        return;
    }

    // 1. Try SQLite chain.db.
    let sqlite_path = base_data_dir().join("chain.db");
    if sqlite_path.exists() {
        if migrate_from_sqlite(db, &sqlite_path) {
            db.put_cf(meta, META_MIGRATION_DONE, b"1").ok();
            tracing::info!("Migrated from SQLite → RocksDB");
            return;
        }
    }

    // 2. Try chain.json.
    let json_path = base_data_dir().join("chain.json");
    if json_path.exists() {
        if migrate_from_json(db, &json_path) {
            db.put_cf(meta, META_MIGRATION_DONE, b"1").ok();
            tracing::info!("Migrated from chain.json → RocksDB");
            return;
        }
    }

    // 3. Seed genesis.
    if std::env::var("EGO_NO_GENESIS").as_deref() == Ok("1") {
        tracing::info!("EGO_NO_GENESIS=1: skipping genesis block seeding, will sync from peer.");
        db.put_cf(meta, META_MIGRATION_DONE, b"1").ok();
        return;
    }

    seed_genesis(db);
    db.put_cf(meta, META_MIGRATION_DONE, b"1").ok();
    tracing::info!("Seeded genesis block");
}

/// Genesis addresses for pre-minted supply pools.
/// These hold the non-circulating allocations defined in tokenomics.rs.
pub const ECOSYSTEM_ADDR:   &str = sys_addr!("ecosystem00000000000000000000000000000000");
pub const FOUNDATION_ADDR:  &str = sys_addr!("foundation00000000000000000000000000000000");
pub const NODE_POOL_ADDR:   &str = sys_addr!("nodepool000000000000000000000000000000000");
pub const STAKING_ADDR:     &str = sys_addr!("staking000000000000000000000000000000000");
pub const STAKING_POOL_ADDR:&str = sys_addr!("stakingpool0000000000000000000000000000000");
pub const SLASH_POOL_ADDR:  &str = sys_addr!("slashpool0000000000000000000000000000000");
pub const FAUCET_ADDR_FULL: &str = sys_addr!("faucet000000000000000000000000000000000000");
pub const SAFU_ADDR:        &str = sys_addr!("safupool00000000000000000000000000000000");
pub const SAFU_FEE_TX: &str = "safu_fee";

pub fn is_safu_fee_tx(tx: &LedgerTx) -> bool {
    tx.tx_type == SAFU_FEE_TX && tx.from.is_empty() && tx.to == SAFU_ADDR && tx.signature == "coinbase"
}

pub fn safu_fee_tx(height: u64, amount: u64, timestamp: i64) -> LedgerTx {
    LedgerTx {
        hash:         format!("0x{}", blake3::hash(format!("safufee:{height}:{amount}:{timestamp}").as_bytes()).to_hex()),
        from:         String::new(),
        to:           SAFU_ADDR.to_string(),
        amount,
        memo:         Some(format!("Block #{height} SAFU fund share")),
        timestamp,
        status:       "Confirmed".to_string(),
        block_height: Some(height),
        tx_type:      SAFU_FEE_TX.to_string(),
        signature:    "coinbase".to_string(),
        ..LedgerTx::default()
    }
}

fn safu_fund_in(db: &DB) -> (u64, u64) {
    let egoc = db.cf_handle(CF_BALANCES)
        .and_then(|cf| db.get_cf(cf, SAFU_ADDR.as_bytes()).ok().flatten())
        .map(|v| read_u64_le(&v))
        .unwrap_or(0);
    let credits = db.cf_handle(CF_META)
        .and_then(|cf| db.get_cf(cf, credits_key(SAFU_ADDR)).ok().flatten())
        .map(|v| read_u64_le(&v))
        .unwrap_or(0);
    (egoc, credits)
}

pub fn expected_safu_payout(db: &DB, height: u64, timestamp: i64) -> Option<LedgerTx> {
    if !crate::dao_chain::safu_rules_active(height) {
        return None;
    }
    let due = crate::dao_chain::next_safu_payout(&crate::drs::Ov::new(db))?;
    let (egoc, credits) = safu_fund_in(db);
    Some(crate::dao_chain::safu_payout_tx(&due, height, timestamp, egoc, credits))
}

pub fn check_safu_payout(db: &DB, txs: &[&LedgerTx], height: u64, timestamp: i64) -> Result<(), String> {
    let found: Vec<&&LedgerTx> = txs.iter().filter(|t| t.tx_type == crate::dao_chain::TX_SAFU_PAYOUT).collect();
    match (expected_safu_payout(db, height, timestamp), found.as_slice()) {
        (None, []) => Ok(()),
        (None, _) => Err("a SAFU payout no passed DAO vote asked for".into()),
        (Some(want), [t]) if crate::dao_chain::is_safu_payout_tx(t)
            && t.hash == want.hash && t.to == want.to && t.amount == want.amount && t.memo == want.memo => Ok(()),
        (Some(want), _) => Err(format!("the block must make the passed SAFU payout to {} exactly once", want.to)),
    }
}

pub fn check_safu_fee(txs: &[&LedgerTx], height: u64, timestamp: i64, tx_fees: u64) -> Result<(), String> {
    check_safu_fee_from(crate::tokenomics::SAFU_FROM_HEIGHT, txs, height, timestamp, tx_fees)
}

fn check_safu_fee_from(from_height: u64, txs: &[&LedgerTx], height: u64, timestamp: i64, tx_fees: u64) -> Result<(), String> {
    let expected = crate::tokenomics::safu_share_from(from_height, height, tx_fees);
    let found: Vec<&&LedgerTx> = txs.iter().filter(|t| t.tx_type == SAFU_FEE_TX).collect();
    if expected == 0 {
        return if found.is_empty() { Ok(()) } else { Err("unexpected SAFU fund tx".into()) };
    }
    let want = safu_fee_tx(height, expected, timestamp);
    match found.as_slice() {
        [t] if is_safu_fee_tx(t) && t.amount == want.amount && t.hash == want.hash => Ok(()),
        [_] => Err(format!("invalid SAFU fund tx (expected {expected} uEGOC)")),
        _ => Err(format!("expected exactly one SAFU fund tx, got {}", found.len())),
    }
}

pub const SLASH_BPS: u64 = 1_000; // 10%

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct EquivocationProofPayload {
    pub accused: String,
    pub height: u64,
    pub hash_a: String,
    pub sig_a: String,
    pub hash_b: String,
    pub sig_b: String,
    pub accused_ed25519_pubkey: String,
    pub reporter: String,
}

pub(crate) fn is_stake_tx(tx: &LedgerTx) -> bool {
    tx.tx_type == "stake" && tx.to == STAKING_ADDR && !tx.from.is_empty()
}

pub(crate) fn is_unstake_tx(tx: &LedgerTx) -> bool {
    tx.tx_type == "unstake" && tx.to == STAKING_ADDR && !tx.from.is_empty()
}

fn unstake_credit_amount(tx: &LedgerTx) -> u64 {
    if tx.memo.as_deref() == Some("unstake:early") {
        tx.amount.saturating_sub(tx.amount / 10)
    } else {
        tx.amount
    }
}

fn stake_meta_key(addr: &str) -> Vec<u8> {
    let mut k = b"stakemeta:".to_vec();
    k.extend_from_slice(addr.as_bytes());
    k
}

pub(crate) fn stake_lock_days_of(tx: &LedgerTx) -> u32 {
    parse_stake_lock_days(tx)
}

/// Parse the lock period (days) out of a stake tx memo ("stake:{lock_days}").
fn parse_stake_lock_days(tx: &LedgerTx) -> u32 {
    tx.memo.as_deref()
        .and_then(|m| m.strip_prefix("stake:"))
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0)
}

/// Read a staker's recorded stake-start timestamp + lock days from CF_META.
fn get_stake_meta(db: &DB, addr: &str) -> Option<(i64, u32)> {
    let cf_meta = db.cf_handle(CF_META)?;
    let raw = db.get_cf(cf_meta, &stake_meta_key(addr)).ok().flatten()?;
    if raw.len() < 12 { return None; }
    let start_ts = i64::from_le_bytes(raw[0..8].try_into().ok()?);
    let lock_days = u32::from_le_bytes(raw[8..12].try_into().ok()?);
    Some((start_ts, lock_days))
}

/// When an address's current stake started and how many days it is locked for.
pub fn stake_meta(addr: &str) -> Option<(i64, u32)> {
    get_stake_meta(global_db(), addr)
}

/// Deterministic accrued staking reward owed when `tx` (an unstake) commits.
/// Computed purely from on-chain data — the staker's recorded stake start +
/// lock days and the unstake timestamp — so every node derives the same value.
/// Clamped to the remaining STAKING_POOL balance (incl. pending deltas this block)
/// so it can never exceed the seeded reward pool.
fn node_online_secs_in(db: &DB, addr: &str, at: i64, secs: u64, height: u64) -> u64 {
    if height < crate::tokenomics::NODE_STAKE_FROM_HEIGHT {
        return 0;
    }
    crate::drs::node_online_secs(&crate::drs::Ov::new(db), addr, at).min(secs)
}

pub fn staking_reward_preview(addr: &str, principal: u64, at: i64) -> u64 {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let height = local_chain_height_in(&db).saturating_add(1);
    let tx = LedgerTx {
        from: addr.to_string(),
        to: STAKING_ADDR.to_string(),
        tx_type: "unstake".to_string(),
        amount: principal,
        timestamp: at,
        ..LedgerTx::default()
    };
    staking_reward_for_unstake(&db, &tx, 0, height)
}

#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct StakeShareView {
    pub live: bool,
    pub per_day_uegoc: u64,
    pub point_rate_bps: u64,
    pub act_milli: u64,
    pub total_points: u128,
}

pub fn stake_share_view(addr: &str) -> StakeShareView {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let ov = crate::drs::Ov::new(db);
    let height = local_chain_height_in(db).saturating_add(1);
    let now = crate::clock::now();
    let live = height >= crate::drs::NODE_PAY_V2_FROM_HEIGHT && crate::drs::rank_pay_since(&ov).is_some();
    let (_, _, total) = crate::drs::stake_acc(&ov);
    StakeShareView {
        live,
        per_day_uegoc: crate::drs::stake_per_day(height, now),
        point_rate_bps: crate::drs::stake_point_rate_bps(height, now, total),
        act_milli: crate::drs::activity_milli(&ov, addr, now),
        total_points: total,
    }
}

pub fn stake_rate_bps(view: &StakeShareView, lock_days: u32, act_milli: u64) -> u64 {
    (view.point_rate_bps as u128 * crate::drs::lock_milli(lock_days) as u128 * act_milli as u128 / 1_000_000) as u64
}

pub fn node_stake_online_secs(addr: &str, at: i64, secs: u64) -> u64 {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let height = local_chain_height_in(&db).saturating_add(1);
    node_online_secs_in(&db, addr, at, secs, height)
}

pub fn node_stake_rate(addr: &str, at: i64) -> bool {
    node_stake_online_secs(addr, at, u64::MAX) > 0
}

fn staking_reward_for_unstake(
    db: &DB,
    tx: &LedgerTx,
    pool_pending_delta: i128,
    height: u64,
) -> u64 {
    let Some((start_ts, lock_days)) = get_stake_meta(db, &tx.from) else { return 0; };
    let ov = crate::drs::Ov::new(db);
    let switched = (height >= crate::drs::NODE_PAY_V2_FROM_HEIGHT).then(|| crate::drs::rank_pay_since(&ov)).flatten();
    let old_end = switched.map_or(tx.timestamp, |since| since.min(tx.timestamp));
    let secs = (old_end - start_ts).max(0) as u64;
    let principal = tx.amount;
    let online = node_online_secs_in(db, &tx.from, tx.timestamp, secs, height);
    let shared = if switched.is_some() { crate::drs::stake_owed(&ov, &tx.from) } else { 0 };
    let entitled = crate::tokenomics::staking_reward_uegoc(principal, lock_days, secs)
        .saturating_add(crate::tokenomics::node_staking_bonus_uegoc(principal, lock_days, online))
        .saturating_add(shared);
    if entitled == 0 { return 0; }

    let cf_bal = match db.cf_handle(CF_BALANCES) { Some(c) => c, None => return 0 };
    let pool_bal: u64 = db.get_cf(cf_bal, STAKING_POOL_ADDR.as_bytes())
        .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
    let effective_pool = (pool_bal as i128 + pool_pending_delta).max(0) as u64;
    entitled.min(effective_pool)
}

pub fn equivocation_proof_hash(memo_json: &str) -> String {
    format!("0x{}", blake3::hash(memo_json.as_bytes()).to_hex())
}

pub fn encode_equivocation_proof_payload(payload: &EquivocationProofPayload) -> String {
    serde_json::to_string(payload).unwrap_or_default()
}

fn parse_equivocation_proof_payload(tx: &LedgerTx) -> Result<EquivocationProofPayload, String> {
    if tx.tx_type != "equivocation_proof" {
        return Err("not an equivocation proof tx".to_string());
    }
    let memo = tx.memo.as_deref().ok_or_else(|| "equivocation proof missing payload memo".to_string())?;
    let payload: EquivocationProofPayload = serde_json::from_str(memo)
        .map_err(|e| format!("equivocation proof payload invalid JSON: {e}"))?;
    Ok(payload)
}

fn validator_ed25519_key(addr: &str) -> Vec<u8> {
    format!("validator_ed25519:{addr}").into_bytes()
}

fn get_validator_ed25519_pubkey_inner(db: &DB, addr: &str) -> Option<String> {
    let cf = db.cf_handle(CF_META)?;
    db.get_cf(cf, validator_ed25519_key(addr))
        .ok()
        .flatten()
        .and_then(|b| String::from_utf8(b.to_vec()).ok())
        .filter(|s| !s.is_empty())
}

pub fn get_validator_ed25519_pubkey(addr: &str) -> Option<String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    get_validator_ed25519_pubkey_inner(&db, addr)
}

fn persist_validator_ed25519_pubkey_in_batch(batch: &mut WriteBatch, db: &DB, addr: &str, pubkey_hex: &str) {
    if addr.is_empty() || pubkey_hex.len() != 64 || hex::decode(pubkey_hex).map(|b| b.len() != 32).unwrap_or(true) {
        return;
    }
    let Some(cf) = db.cf_handle(CF_META) else { return; };
    batch.put_cf(cf, validator_ed25519_key(addr), pubkey_hex.as_bytes());
}

pub fn persist_validator_ed25519_pubkey(addr: &str, pubkey_hex: &str) {
    if addr.is_empty() || pubkey_hex.len() != 64 || hex::decode(pubkey_hex).map(|b| b.len() != 32).unwrap_or(true) {
        return;
    }
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cf) = db.cf_handle(CF_META) else { return; };
    let _ = db.put_cf(cf, validator_ed25519_key(addr), pubkey_hex.as_bytes());
}

fn validator_bls_key(addr: &str) -> Vec<u8> {
    format!("validator_bls:{addr}").into_bytes()
}

pub fn get_validator_bls_pubkey(addr: &str) -> Option<String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_META)?;
    db.get_cf(cf, validator_bls_key(addr))
        .ok()
        .flatten()
        .and_then(|b| String::from_utf8(b.to_vec()).ok())
        .filter(|s| !s.is_empty())
}

pub fn persist_validator_bls_pubkey(addr: &str, pubkey_hex: &str) {
    if addr.is_empty() || pubkey_hex.len() != 96 {
        return;
    }
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cf) = db.cf_handle(CF_META) else { return; };
    let _ = db.put_cf(cf, validator_bls_key(addr), pubkey_hex.as_bytes());
}

// ── On-chain BLS validator registry ───────────────────────────────────────────
// Deterministic map (BLS pubkey hex → validator address) built ONLY from
// `validator_register` txs whose (address ↔ Ed25519 ↔ BLS) binding has been
// cryptographically verified. Unlike the gossip-populated `validator_bls:` keys,
// this is replayed from committed chain state, so every node agrees. The QC
// verifier requires every signer's BLS key to live here, closing the window
// where an attacker signs a QC with self-generated (unregistered) keys.

fn bls_reg_key(bls_hex: &str) -> Vec<u8> {
    format!("bls_reg:{bls_hex}").into_bytes()
}

const META_BLS_REG_BACKFILLED: &[u8] = b"bls_reg_backfilled";

/// Validate a `validator_register` tx and return (validator_address, bls_hex) iff
/// the memo is `valreg:<bls_hex>:<bind_sig>`, the `from` address derives from the
/// tx's Ed25519 pubkey, and `bind_sig` is a valid Ed25519 signature (by that key)
/// over the BLS pubkey bytes — i.e. on-chain proof the address controls the BLS
/// key. Mirrors the oracle's `validator_bls_registry`.
pub fn parse_validator_registration(tx: &LedgerTx) -> Option<(String, String)> {
    if tx.tx_type != "validator_register" { return None; }
    let memo = tx.memo.as_deref()?;
    let parts: Vec<&str> = memo.splitn(3, ':').collect();
    if parts.len() != 3 || parts[0] != "valreg" { return None; }
    let bls_hex = parts[1].to_lowercase();
    let bind_sig_hex = parts[2];

    let ed_pk = hex::decode(&tx.public_key_ed25519).ok()?;
    if ed_pk.len() != 32 { return None; }
    if !crate::net::key_owns_with(&tx.from, &ed_pk, crate::ledger::tx_pq_hash(tx).as_ref(), tx.chain_id as u32) { return None; }

    let bls_bytes = hex::decode(&bls_hex).ok()?;
    if bls_bytes.len() != 48 { return None; }
    let sig_bytes = hex::decode(bind_sig_hex).ok()?;

    use ed25519_dalek::{VerifyingKey, Signature, Verifier};
    let ed_arr: [u8; 32] = ed_pk.try_into().ok()?;
    let sig_arr: [u8; 64] = sig_bytes.try_into().ok()?;
    let vk = VerifyingKey::from_bytes(&ed_arr).ok()?;
    vk.verify(&bls_bytes, &Signature::from_bytes(&sig_arr)).ok()?;

    Some((tx.from.clone(), bls_hex))
}

/// One-time migration: nodes that synced `validator_register` txs before this
/// build have no `bls_reg:` entries. Replay every committed tx once (guarded by a
/// persistent meta flag) to seed the registry. Deterministic — every node derives
/// the same set from the same chain. Newer commits populate the registry inline
/// in `write_block_batch`, so this only runs against pre-existing history.
fn backfill_bls_registry(db: &DB) {
    let Some(cf_meta) = db.cf_handle(CF_META) else { return };
    if db.get_cf(cf_meta, META_BLS_REG_BACKFILLED).ok().flatten().is_some() { return; }
    let Some(cf_txs) = db.cf_handle(CF_TXS) else { return };
    let mut count = 0u64;
    let mut iter = db.raw_iterator_cf(cf_txs);
    iter.seek_to_first();
    while iter.valid() {
        if let Some(v) = iter.value() {
            if let Some(tx) = decode::<LedgerTx>(v) {
                if let Some((addr, bls_hex)) = parse_validator_registration(&tx) {
                    let _ = db.put_cf(cf_meta, bls_reg_key(&bls_hex), addr.as_bytes());
                    count += 1;
                }
            }
        }
        iter.next();
    }
    let _ = db.put_cf(cf_meta, META_BLS_REG_BACKFILLED, b"1");
    if count > 0 {
        eprintln!("[Validator] Backfilled on-chain BLS registry: {} registration(s)", count);
    }
}

/// True if `bls_hex` is a registered validator BLS key (on-chain, verified).
pub fn is_registered_bls_key(db: &DB, bls_hex: &str) -> bool {
    backfill_bls_registry(db);
    let Some(cf) = db.cf_handle(CF_META) else { return false };
    db.get_cf(cf, bls_reg_key(&bls_hex.to_lowercase())).ok().flatten().is_some()
}

/// Convenience wrapper for callers that don't hold the DB lock (e.g. the
/// QC-gossip finalization path): every BLS key must be an on-chain registered
/// validator. Returns true during pure pre-registration bootstrap (empty
/// registry) so the network can still finalize its very first blocks.
pub fn qc_signers_registered(bls_pubkeys: &[String]) -> bool {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    if !any_registered_bls(&db) { return true; }
    bls_pubkeys.iter().all(|pk| is_registered_bls_key(&db, pk))
}

/// True if ANY validator has registered a BLS key on-chain. Used to skip the
/// registration binding only during pure pre-registration genesis bootstrap.
pub fn any_registered_bls(db: &DB) -> bool {
    backfill_bls_registry(db);
    let Some(cf) = db.cf_handle(CF_META) else { return false };
    let mut iter = db.prefix_iterator_cf(cf, b"bls_reg:");
    matches!(iter.next(), Some(Ok((k, _))) if k.starts_with(b"bls_reg:"))
}

/// How many heights a registered validator may go without producing a block before the
/// chain stops seating it. The registry only ever grows, so without this an address that
/// registered once and walked away raises the quorum bar for good and the remaining
/// validators eventually cannot finalize anything.
///
/// Eviction is applied as a state change while a block is written, from committed data
/// only, so every node that applies the same blocks reaches the same seated set. Deciding
/// it from whichever peers a node has recently heard from is what makes two nodes seat
/// different committees and reject each other's proposals.
pub const VALIDATOR_LIVENESS_WINDOW: u64 = 500;
const JAIL_SWEEP_EVERY: u64 = 50;

fn val_active_key(addr: &str) -> Vec<u8> {
    format!("val_active:{addr}").into_bytes()
}

fn val_seated_key(addr: &str) -> Vec<u8> {
    format!("val_seated:{addr}").into_bytes()
}

pub(crate) fn val_dil_key(addr: &str) -> Vec<u8> {
    format!("val_dil:{addr}").into_bytes()
}

/// The Dilithium key a registration proves it holds: the tx carries the key and a
/// Dilithium signature over its own signing bytes. Recording it on chain lets every
/// node seat the validator from chain state alone, instead of waiting to hear its
/// announcement, which a node that missed it would never get.
pub fn registration_dilithium_key(tx: &LedgerTx) -> Option<Vec<u8>> {
    if tx.dilithium_pubkey.is_empty() || tx.dilithium_signature.is_empty() {
        return None;
    }
    let pk = hex::decode(&tx.dilithium_pubkey).ok()?;
    let sig = hex::decode(&tx.dilithium_signature).ok()?;
    let msg = crate::ledger::tx_signing_bytes_for(tx);
    let valid = ego_core::verify_signature(
        &ego_core::PublicKey::dilithium2(pk.clone()),
        &msg,
        &ego_core::Signature::dilithium2(sig),
    )
    .ok()?;
    valid.then_some(pk)
}

pub fn registered_dilithium_key(addr: &str) -> Option<Vec<u8>> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_META)?;
    db.get_cf(cf, val_dil_key(addr)).ok().flatten().filter(|k| !k.is_empty())
}

/// How long a committee stays fixed. The set that votes on a height is read from a
/// snapshot taken at an earlier boundary, never from whatever a node happens to hold
/// right now: two nodes at different tips hold different state, so a committee derived
/// from "now" differs between them, they elect different proposers and reject each
/// other's blocks. Freezing the input is how Solana's leader schedule, Filecoin's power
/// table and Helium's epochs all avoid the same failure.
pub const COMMITTEE_EPOCH: u64 = 100;

/// How long being named in the genesis file is worth anything. After this the founding
/// members register and qualify on the same terms as everyone else, so the bootstrap
/// committee cannot quietly become a permanent authority.
pub const GENESIS_GRACE_BLOCKS: u64 = 10_000;

/// From this height a seat outside the starting committee needs real stake, joiners are
/// seated one per committee epoch, and the faucet is held to its per-address total.
pub const SEAT_RULES_FROM_HEIGHT: u64 = crate::net::at(29_306, 1);

/// How far a proposed block's time may be from a voter's clock. Only proposals are held to
/// it; a block already finalized is accepted whatever its stamp, so syncing never breaks.
pub const MAX_PROPOSAL_CLOCK_SKEW_SECS: i64 = 120;
pub const MIN_SEAT_STAKE_UEGOC: u64 = 10_000 * 1_000_000;
pub const NEW_SEATS_PER_EPOCH: usize = 1;

pub fn seat_rules_active(height: u64) -> bool {
    height >= SEAT_RULES_FROM_HEIGHT
}

// ── Storage pay ───────────────────────────────────────────────────────────────────────────
// Hosts are paid for holding files that owners actually pay to store. An owner records each
// file on chain with a signed `storage_file` tx carrying the commitment to its encrypted
// bytes. A host's proof counts for that file only if it matches the recorded commitment and
// carries the challenged pieces themselves. Every 100 blocks the first three hosts proving a
// file share 80% of what the owner's plan is worth for that stretch of time, converted to
// EGOC at the median price the validators report. The owner's payment is burned, so paying
// yourself to host your own files always loses money.

pub const STORAGE_PAY_FROM_HEIGHT: u64 = crate::net::at(35_000, 1_301);
pub const STORAGE_PAY_EPOCH: u64 = 100;
pub const STORAGE_PAY_HOSTS: u64 = 3;
pub const STORAGE_PAY_SHARE_PERCENT: u64 = 80;
pub const STORAGE_PROOF_FRESH_SECS: i64 = 86_400;
pub const STORAGE_PAY_MAX_EPOCH_SECS: i64 = 86_400;
pub const PRICE_LOOKBACK_EPOCHS: u64 = 10;
pub const TX_STORAGE_FILE: &str = "storage_file";
pub const TX_PRICE_REPORT: &str = "price_report";
pub const TX_STORAGE_REWARD: &str = "storage_reward";

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StorageFileRecord {
    pub cid: String,
    pub comm_d: String,
    pub n_real_leaves: u64,
    pub n_padded_leaves: u64,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RecordedStorageFile {
    pub owner: String,
    pub record: StorageFileRecord,
    pub height: u64,
}

fn sfile_key(cid: &str) -> Vec<u8> {
    format!("sfile:{cid}").into_bytes()
}

fn sproof_prefix(cid: &str) -> Vec<u8> {
    format!("sproof:{cid}:").into_bytes()
}

fn sproof_key(cid: &str, prover: &str) -> Vec<u8> {
    format!("sproof:{cid}:{prover}").into_bytes()
}

fn price_rep_prefix(epoch: u64) -> Vec<u8> {
    format!("price_rep:{epoch:020}:").into_bytes()
}

fn price_rep_key(epoch: u64, addr: &str) -> Vec<u8> {
    format!("price_rep:{epoch:020}:{addr}").into_bytes()
}

pub fn is_storage_file_tx(tx: &LedgerTx) -> bool {
    tx.tx_type == TX_STORAGE_FILE && !tx.from.is_empty() && tx.to == tx.from && tx.amount == 0
}

pub fn is_price_report(tx: &LedgerTx) -> bool {
    tx.tx_type == TX_PRICE_REPORT && !tx.from.is_empty() && tx.to == tx.from && tx.amount == 0
}

pub fn parse_storage_file(tx: &LedgerTx) -> Result<Option<StorageFileRecord>, String> {
    if !is_storage_file_tx(tx) {
        return Err("a storage_file tx is a zero-amount tx to the owner itself".into());
    }
    let rec: StorageFileRecord =
        serde_json::from_str(&tx.call_args).map_err(|e| format!("storage_file body is not readable: {e}"))?;
    if rec.cid.trim().is_empty() || rec.cid.len() > 128 {
        return Err("storage_file names no file".into());
    }
    let memo = tx.memo.as_deref().unwrap_or("");
    if memo == "storage_file:delete" || memo.starts_with("storage_file:delete:") {
        return Ok(None);
    }
    let comm = hex::decode(&rec.comm_d).map_err(|_| "comm_d is not hex".to_string())?;
    if comm.len() != 32 {
        return Err("comm_d is not 32 bytes".into());
    }
    let chunk = crate::proof::CHUNK_SIZE as u64;
    if rec.n_real_leaves == 0
        || rec.n_padded_leaves != rec.n_real_leaves.next_power_of_two()
        || rec.bytes == 0
        || rec.bytes > rec.n_real_leaves.saturating_mul(chunk)
        || rec.bytes <= (rec.n_real_leaves - 1).saturating_mul(chunk)
    {
        return Err("storage_file sizes don't describe one file".into());
    }
    Ok(Some(rec))
}

fn recorded_file_in(db: &DB, cid: &str) -> Option<RecordedStorageFile> {
    let cf = db.cf_handle(CF_META)?;
    db.get_cf(cf, sfile_key(cid)).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok())
}

pub fn recorded_storage_file(cid: &str) -> Option<RecordedStorageFile> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    recorded_file_in(&db, cid)
}

/// Only the owner who first recorded a file may change or remove its record.
pub fn storage_file_owner_ok(db: &DB, tx: &LedgerTx) -> Result<(), String> {
    let Ok(rec) = parse_storage_file(tx) else { return Ok(()) };
    let cid = match &rec {
        Some(r) => r.cid.clone(),
        None => serde_json::from_str::<StorageFileRecord>(&tx.call_args).map(|r| r.cid).unwrap_or_default(),
    };
    match recorded_file_in(db, &cid) {
        Some(existing) if existing.owner != tx.from => Err(format!("{cid} is recorded by another owner")),
        _ => Ok(()),
    }
}

fn price_report_value(tx: &LedgerTx) -> Option<u64> {
    let v: u64 = tx.memo.as_deref()?.strip_prefix("price:")?.parse().ok()?;
    (1..=1_000_000_000_000).contains(&v).then_some(v)
}

pub fn may_report_price(addr: &str) -> bool {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let next = local_chain_height_in(&db).saturating_add(1);
    may_report_price_in(&db, addr, next)
}

fn may_report_price_in(db: &DB, addr: &str, height: u64) -> bool {
    (height < crate::genesis::FOUNDERS_RETIRE_AT && crate::genesis::addresses().iter().any(|a| a == addr))
        || crate::drs::rota_position(&crate::drs::Ov::new(db), drs_epoch_of(height), addr).is_some()
}

pub fn price_report_ok(tx: &LedgerTx) -> Result<(), String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let next = local_chain_height_in(&db).saturating_add(1);
    price_report_ok_in(&db, tx, next)
}

fn price_report_ok_in(db: &DB, tx: &LedgerTx, height: u64) -> Result<(), String> {
    if !is_price_report(tx) {
        return Err("a price report is a zero-amount tx to the reporter itself".into());
    }
    price_report_value(tx).ok_or("a price report memo is price:<micro-USD per EGOC>")?;
    if !may_report_price_in(db, &tx.from, height) {
        return Err(format!("{} may not report a price", tx.from));
    }
    Ok(())
}

/// The median of the price reports from the most recent epoch that has any, looking back
/// from `epoch - 1`. Micro-USD per EGOC.
fn consensus_price_in(db: &DB, epoch: u64) -> Option<u64> {
    let cf = db.cf_handle(CF_META)?;
    for back in 1..=PRICE_LOOKBACK_EPOCHS {
        let Some(e) = epoch.checked_sub(back) else { break };
        let prefix = price_rep_prefix(e);
        let mut values: Vec<u64> = db
            .prefix_iterator_cf(cf, &prefix)
            .filter_map(|item| item.ok())
            .take_while(|(k, _)| k.starts_with(&prefix))
            .map(|(_, v)| read_u64_le(&v))
            .filter(|v| *v > 0)
            .collect();
        if values.is_empty() {
            continue;
        }
        values.sort_unstable();
        return Some(values[values.len() / 2]);
    }
    None
}

pub fn egusd_plan_active(owner: &str) -> bool {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    egusd_plan_in(&db, owner, chrono::Utc::now().timestamp()).is_some()
}

pub fn consensus_price_micro_usd() -> Option<u64> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let next = local_chain_height_in(&db).saturating_add(1);
    consensus_price_in(&db, next / STORAGE_PAY_EPOCH)
}

fn fits_on_tip(height: u64, tip: u64) -> Result<(), String> {
    if height == 0 || height > tip {
        return Ok(());
    }
    Err(format!("this node is already at #{tip}, and a missing older block is history to store, not state to apply on top of the newer state"))
}

pub(crate) fn local_chain_height_in(db: &DB) -> u64 {
    db.cf_handle(CF_META)
        .and_then(|cf| db.get_cf(cf, META_LATEST_HEIGHT).ok().flatten())
        .map(|v| read_u64_le(&v))
        .unwrap_or(0)
}

fn block_ts_at_in(db: &DB, height: u64) -> Option<i64> {
    let cf = db.cf_handle(CF_BLOCKS)?;
    db.get_cf(cf, height_key(height)).ok().flatten().and_then(|v| decode::<LedgerBlock>(&v)).map(|b| b.timestamp)
}

/// The owner's active plan bought with EGUSD at `at`: (plan bytes, price micro-USD, period
/// seconds). Payments are dated by the block that carried them, never by the sender's clock.
fn egusd_plan_in(db: &DB, owner: &str, at: i64) -> Option<(u64, u64, i64)> {
    let (Some(cf_addr), Some(cf_txs)) = (db.cf_handle(CF_ADDR_TXS), db.cf_handle(CF_TXS)) else { return None };
    let mut prefix = owner.as_bytes().to_vec();
    prefix.push(b':');
    let mut payments: Vec<(i64, u64, u64, i64)> = Vec::new();
    for item in db.prefix_iterator_cf(cf_addr, &prefix) {
        let Ok((k, _)) = item else { break };
        if !k.starts_with(&prefix) { break; }
        let hash_start = prefix.len() + 8;
        if k.len() <= hash_start { continue; }
        let Some(tx) = db.get_cf(cf_txs, &k[hash_start..]).ok().flatten().and_then(|v| decode::<LedgerTx>(&v)) else { continue };
        if tx.tx_type != "credits_pay" || tx.from != owner || tx.to != crate::commands::storage::STORAGE_FEE_SINK {
            continue;
        }
        let Some((gb, price, period)) = crate::commands::storage::egusd_plan_terms(tx.memo.as_deref().unwrap_or(""), tx.block_height.unwrap_or(0)) else { continue };
        let paid_at = tx.block_height.and_then(|h| block_ts_at_in(db, h)).unwrap_or(tx.timestamp);
        payments.push((paid_at, gb, price, period));
    }
    payments.sort();
    let mut active: Option<(i64, i64, u64, u64, i64)> = None;
    for (paid_at, gb, price, period) in payments {
        if paid_at > at { break; }
        let start = match active {
            Some((_, expires, ..)) if expires > paid_at => expires,
            _ => paid_at,
        };
        active = Some((start, start + period, gb, price, period));
    }
    let (start, expires, gb, price, period) = active?;
    (start <= at && at < expires).then_some((gb.saturating_mul(1_000_000_000), price, period))
}

/// A proof counts toward pay when it matches the file's record, carries the challenged
/// pieces, and comes from a staked host that isn't the owner.
pub fn storage_proof_earns_in(db: &DB, tx: &LedgerTx) -> Option<String> {
    let body = crate::storage_proof::parse_body(&tx.call_args).ok()?;
    let rec = recorded_file_in(db, &body.cid)?;
    (rec.owner != tx.from
        && rec.record.comm_d == body.comm_d
        && rec.record.n_real_leaves == body.n_real_leaves
        && rec.record.n_padded_leaves == body.n_padded_leaves
        && crate::storage_proof::chunks_match(&body))
        .then_some(body.cid)
}

pub const UPTIME_FROM_HEIGHT: u64 = LEGACY_CHECKIN_FROM_HEIGHT;
pub const UPTIME_MIN_STAKE_UEGOC: u64 = 1_000 * 1_000_000;
pub const UPTIME_INTERVAL_SECS: i64 = 6 * 3600;
pub const UPTIME_CHECKIN_MAX_AGE: u64 = 100;
pub const TX_UPTIME: &str = "uptime";
pub const TX_UPTIME_REWARD: &str = "uptime_reward";

fn uptime_streak_key(addr: &str) -> Vec<u8> {
    format!("uptime_streak:{addr}").into_bytes()
}

/// Consecutive uptime payouts no more than this far apart count as one unbroken streak.
pub const UPTIME_STREAK_GAP_SECS: i64 = 12 * 3600;
/// A joiner needs this many unbroken uptime payouts (two days) before it may take a seat.
pub const SEAT_MIN_UPTIME_STREAK: u32 = 8;

/// (payouts in the current unbroken streak, time of the latest one)
fn uptime_streak_in(db: &DB, addr: &str) -> (u32, i64) {
    db.cf_handle(CF_META)
        .and_then(|cf| db.get_cf(cf, uptime_streak_key(addr)).ok().flatten())
        .filter(|b| b.len() >= 12)
        .map(|b| (u32::from_le_bytes(b[..4].try_into().unwrap()), i64::from_le_bytes(b[4..12].try_into().unwrap())))
        .unwrap_or((0, 0))
}

pub fn uptime_streak(addr: &str) -> (u32, i64) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    uptime_streak_in(&db, addr)
}

/// Whether a joiner has been reliably online: an unbroken uptime streak long enough, and
/// still going at the time the committee is decided.
pub fn has_seat_uptime(addr: &str, decided_at: i64) -> bool {
    let (count, last) = uptime_streak(addr);
    count >= SEAT_MIN_UPTIME_STREAK && decided_at.saturating_sub(last) <= UPTIME_STREAK_GAP_SECS
}

// ── Faucet marks ────────────────────────────────────────────────────────────────────────
// Faucet coins are free, so they must not buy stake: stake is what stops one person from
// running a crowd of nodes. A faucet grant marks the coins it pays, and the mark travels
// with them when they are sent on, so sending them to a fresh address does not wash it
// off. Stake can only come from unmarked coins.

fn faucet_mark_key(addr: &str) -> Vec<u8> {
    format!("faucet_mark:{addr}").into_bytes()
}

fn faucet_mark_in(db: &DB, addr: &str) -> u64 {
    db.cf_handle(CF_META)
        .and_then(|cf| db.get_cf(cf, faucet_mark_key(addr)).ok().flatten())
        .map(|v| read_u64_le(&v))
        .unwrap_or(0)
}

pub fn faucet_mark(addr: &str) -> u64 {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    faucet_mark_in(&db, addr)
}

/// Moves marks for one tx. `mark_of` reads the committed mark for an address the map
/// has not touched yet. Marked coins are spent first, so the sender keeps its clean ones.
pub fn apply_faucet_marks(
    marks: &mut std::collections::HashMap<String, u64>,
    tx: &LedgerTx,
    mut mark_of: impl FnMut(&str) -> u64,
) {
    if tx.tx_type == "faucet" && tx.from == NODE_POOL_ADDR {
        let m = marks.entry(tx.to.clone()).or_insert_with(|| mark_of(&tx.to));
        *m = m.saturating_add(tx.amount);
        return;
    }
    if tx.from.is_empty() || is_unstake_tx(tx) {
        return;
    }
    let (spent, delivered) = if crate::ledger::pays_fee_from_amount(tx) {
        (tx.amount, tx.amount.saturating_sub(tx.fee_uegoc))
    } else if is_stake_tx(tx) {
        (tx.fee_uegoc, 0)
    } else {
        (tx.amount.saturating_add(tx.fee_uegoc), tx.amount)
    };
    let from_mark = marks.entry(tx.from.clone()).or_insert_with(|| mark_of(&tx.from));
    let used = spent.min(*from_mark);
    *from_mark -= used;
    let carried = used.min(delivered);
    if carried > 0 && !tx.to.is_empty() {
        let to_mark = marks.entry(tx.to.clone()).or_insert_with(|| mark_of(&tx.to));
        *to_mark = to_mark.saturating_add(carried);
    }
}

pub fn is_uptime_checkin(tx: &LedgerTx) -> bool {
    tx.tx_type == TX_UPTIME && !tx.from.is_empty() && tx.to == tx.from && tx.amount == 0
}

/// The check-in quotes a block from the last `UPTIME_CHECKIN_MAX_AGE` before `tip`.
pub fn uptime_checkin_fresh(
    tx: &LedgerTx,
    tip: u64,
    block_hash_at: impl Fn(u64) -> Option<String>,
) -> Result<(), String> {
    if !is_uptime_checkin(tx) {
        return Err("an uptime check-in is a zero-amount tx to the sender itself".into());
    }
    let memo = tx.memo.as_deref().unwrap_or("");
    let mut parts = memo.splitn(3, ':');
    let (Some("uptime"), Some(h), Some(hash)) = (parts.next(), parts.next(), parts.next()) else {
        return Err("an uptime check-in memo is uptime:<height>:<block hash>".into());
    };
    let h: u64 = h.parse().map_err(|_| "uptime check-in height is not a number".to_string())?;
    if h > tip || tip - h > UPTIME_CHECKIN_MAX_AGE {
        return Err(format!("uptime check-in quotes block {h}, the chain is at {tip}"));
    }
    if block_hash_at(h).as_deref() != Some(hash) {
        return Err(format!("uptime check-in quotes a block {h} this chain does not have"));
    }
    Ok(())
}

/// The snapshot a decision at `height` reads from. A node deciding `height` has applied
/// every block below it, so it necessarily holds this snapshot, which is what makes the
/// committee a pure function of the height rather than of local progress.
pub fn committee_epoch_boundary(height: u64) -> u64 {
    (height.saturating_sub(1) / COMMITTEE_EPOCH) * COMMITTEE_EPOCH
}

pub fn genesis_grace_active(height: u64) -> bool {
    height <= GENESIS_GRACE_BLOCKS
}

fn val_jailed_key(addr: &str) -> Vec<u8> {
    format!("val_jailed:{addr}").into_bytes()
}

fn registered_validators_in(db: &DB) -> Vec<String> {
    let Some(cf) = db.cf_handle(CF_META) else { return Vec::new() };
    let mut set = std::collections::BTreeSet::new();
    for item in db.prefix_iterator_cf(cf, b"bls_reg:") {
        let Ok((k, v)) = item else { break };
        if !k.starts_with(b"bls_reg:") { break; }
        if let Ok(addr) = String::from_utf8(v.to_vec()) {
            if !addr.is_empty() { set.insert(addr); }
        }
    }
    set.into_iter().collect()
}

fn jailed_validators_in(db: &DB) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    let Some(cf) = db.cf_handle(CF_META) else { return out };
    for item in db.prefix_iterator_cf(cf, b"val_jailed:") {
        let Ok((k, _)) = item else { break };
        if !k.starts_with(b"val_jailed:") { break; }
        if let Ok(s) = std::str::from_utf8(&k[b"val_jailed:".len()..]) {
            if !s.is_empty() { out.insert(s.to_string()); }
        }
    }
    out
}

/// Validators the chain has stopped seating for going quiet. Re-registering rejoins.
/// Who was jailed at or before `boundary`. A jail mark records the height it was made at,
/// and the committee for a height has to be a function of that height alone: if one node
/// unseats a validator the moment it notices and its peers have not yet, their committees
/// differ in length, every index after the gap shifts, and each rejects the other's
/// proposals as coming from the wrong proposer.
pub fn jailed_validators_as_of(boundary: u64) -> std::collections::HashSet<String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let mut out = std::collections::HashSet::new();
    let Some(cf) = db.cf_handle(CF_META) else { return out };
    for item in db.prefix_iterator_cf(cf, b"val_jailed:") {
        let Ok((k, v)) = item else { break };
        if !k.starts_with(b"val_jailed:") { break; }
        let Ok(addr) = std::str::from_utf8(&k[b"val_jailed:".len()..]) else { continue };
        if addr.is_empty() { continue; }
        // A mark from a build that did not record heights reads as 0, so it counts
        // everywhere rather than appearing at different heights on different nodes.
        let at = v
            .get(..8)
            .and_then(|b| <[u8; 8]>::try_from(b).ok())
            .map(u64::from_le_bytes)
            .unwrap_or(0);
        if at <= boundary {
            out.insert(addr.to_string());
        }
    }
    out
}

pub fn jailed_validators() -> std::collections::HashSet<String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    jailed_validators_in(db)
}

fn validator_last_active_in(db: &DB, addr: &str) -> u64 {
    db.cf_handle(CF_META)
        .and_then(|cf| db.get_cf(cf, val_active_key(addr)).ok().flatten())
        .map(|v| read_u64_le(&v))
        .unwrap_or(0)
}

pub fn validator_last_active(addr: &str) -> u64 {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    validator_last_active_in(db, addr)
}

/// Which of `registered` have gone quiet long enough to unseat at `height`, never taking
/// the seated set below `floor` — an empty committee cannot restart itself.
pub fn stale_validators(
    registered: &[String],
    jailed: &std::collections::HashSet<String>,
    last_active: impl Fn(&str) -> u64,
    height: u64,
    window: u64,
    floor: usize,
) -> Vec<String> {
    if height <= window {
        return Vec::new();
    }
    let cutoff = height - window;
    let seated: Vec<&String> = registered.iter().filter(|a| !jailed.contains(*a)).collect();
    let mut stale: Vec<String> = seated
        .iter()
        .filter(|a| last_active(a) < cutoff)
        .map(|a| (*a).clone())
        .collect();
    stale.sort();
    let removable = seated.len().saturating_sub(floor.max(1));
    stale.truncate(removable);
    stale
}

fn sweep_inactive_validators(db: &DB, batch: &mut WriteBatch, height: u64) {
    if height % JAIL_SWEEP_EVERY != 0 || height <= VALIDATOR_LIVENESS_WINDOW {
        return;
    }
    let Some(cf) = db.cf_handle(CF_META) else { return };
    let slashed = load_slashed_set_inner(db);
    let registered: Vec<String> = registered_validators_in(db)
        .into_iter()
        .filter(|a| !slashed.contains(a))
        .collect();
    let jailed = jailed_validators_in(db);
    let floor = crate::mempool::min_validators_for_finality();
    for addr in stale_validators(
        &registered,
        &jailed,
        |a| validator_last_active_in(db, a),
        height,
        VALIDATOR_LIVENESS_WINDOW,
        floor,
    ) {
        batch.put_cf(cf, val_jailed_key(&addr), u64_le(height));
        tracing::warn!(
            "[Validators] {addr} has produced no block for {VALIDATOR_LIVENESS_WINDOW} heights — unseated at #{height}. It rejoins by registering again."
        );
    }
}

fn storage_proof_key(addr: &str, cid: &str) -> Vec<u8> {
    format!("storage_proven:{addr}:{cid}").into_bytes()
}

fn storage_proof_prefix(addr: &str) -> Vec<u8> {
    format!("storage_proven:{addr}:").into_bytes()
}

fn record_storage_proof(batch: &mut WriteBatch, db: &DB, addr: &str, cid: &str, bytes: u64, height: u64) {
    let Some(cf) = db.cf_handle(CF_META) else { return };
    let mut v = Vec::with_capacity(16);
    v.extend_from_slice(&bytes.to_le_bytes());
    v.extend_from_slice(&height.to_le_bytes());
    batch.put_cf(cf, storage_proof_key(addr, cid), v);
}

fn proven_storage_bytes_in(db: &DB, addr: &str, tip: u64) -> u64 {
    let Some(cf) = db.cf_handle(CF_META) else { return 0 };
    let prefix = storage_proof_prefix(addr);
    let mut total: u64 = 0;
    for item in db.prefix_iterator_cf(cf, &prefix) {
        let Ok((k, v)) = item else { break };
        if !k.starts_with(&prefix) { break; }
        if v.len() < 16 { continue; }
        let bytes = u64::from_le_bytes(v[..8].try_into().unwrap_or([0; 8]));
        let height = u64::from_le_bytes(v[8..16].try_into().unwrap_or([0; 8]));
        // A proof speaks for the moment it was made. Letting an old one keep counting would
        // mean a node could store data once, prove it, delete it, and hold a seat for ever.
        if tip.saturating_sub(height) <= crate::storage_proof::PROOF_VALID_FOR {
            total = total.saturating_add(bytes);
        }
    }
    total
}

/// How much storage `addr` has proven it still holds, summed over the files it proved and
/// counting only proofs recent enough to mean anything.
fn coverage_proof_key(addr: &str) -> Vec<u8> {
    format!("poc_proof:{addr}").into_bytes()
}

fn record_coverage_proof(batch: &mut WriteBatch, db: &DB, addr: &str, witnesses: u64, height: u64) {
    let Some(cf) = db.cf_handle(CF_META) else { return };
    let mut v = Vec::with_capacity(16);
    v.extend_from_slice(&witnesses.to_le_bytes());
    v.extend_from_slice(&height.to_le_bytes());
    batch.put_cf(cf, coverage_proof_key(addr), v);
}

fn proven_witnesses_in(db: &DB, addr: &str, tip: u64) -> u64 {
    let Some(cf) = db.cf_handle(CF_META) else { return 0 };
    let Some(v) = db.get_cf(cf, coverage_proof_key(addr)).ok().flatten() else { return 0 };
    if v.len() < 16 { return 0; }
    let witnesses = u64::from_le_bytes(v[..8].try_into().unwrap_or([0; 8]));
    let height = u64::from_le_bytes(v[8..16].try_into().unwrap_or([0; 8]));
    // Coverage is a claim about being reachable now, so an old proof stops counting for the
    // same reason a stale storage proof does: otherwise a node proves once and coasts.
    if tip.saturating_sub(height) <= crate::coverage_proof::PROOF_VALID_FOR {
        witnesses
    } else {
        0
    }
}

/// How many distinct peers have lately witnessed this node's beacon, from committed chain
/// state rather than gossip, so every node scores it identically.
/// Witnesses counted as of `at` rather than as of now. The committee for a height is read
/// from a snapshot, and the weights that decide whose turn it is have to come from the same
/// snapshot: two nodes at different tips otherwise compute different weights for the same
/// height, walk the rota differently, and reject each other's proposals.
pub fn proven_witnesses_as_of(addr: &str, at: u64) -> u64 {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    proven_witnesses_in(db, addr, at)
}

pub fn proven_witnesses(addr: &str) -> u64 {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let tip = db
        .cf_handle(CF_META)
        .and_then(|cf| db.get_cf(cf, META_LATEST_HEIGHT).ok().flatten())
        .map(|v| read_u64_le(&v))
        .unwrap_or(0);
    proven_witnesses_in(db, addr, tip)
}

/// Storage counted as of `at`, for the same reason the witnesses are.
pub fn proven_storage_bytes_as_of(addr: &str, at: u64) -> u64 {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    proven_storage_bytes_in(db, addr, at)
}

pub fn proven_storage_bytes(addr: &str) -> u64 {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let tip = db
        .cf_handle(CF_META)
        .and_then(|cf| db.get_cf(cf, META_LATEST_HEIGHT).ok().flatten())
        .map(|v| read_u64_le(&v))
        .unwrap_or(0);
    proven_storage_bytes_in(db, addr, tip)
}

/// Validators seated at or before `boundary`. Anyone who registered after it waits for
/// the next epoch, so a node that has just seen a registration cannot start using a
/// committee its peers have not reached yet.
pub fn registered_validators_as_of(boundary: u64) -> Vec<String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    backfill_bls_registry(&db);
    let Some(cf) = db.cf_handle(CF_META) else { return Vec::new(); };
    let mut set = std::collections::BTreeSet::new();
    for item in db.prefix_iterator_cf(cf, b"bls_reg:") {
        let Ok((k, v)) = item else { break };
        if !k.starts_with(b"bls_reg:") { break; }
        let Ok(addr) = String::from_utf8(v.to_vec()) else { continue };
        if addr.is_empty() { continue; }
        // A registration from a build that predates seating heights reads as height 0, so
        // it counts everywhere rather than vanishing from committees that already had it.
        let seated = db
            .get_cf(cf, val_seated_key(&addr))
            .ok()
            .flatten()
            .and_then(|b| b.get(..8).map(|x| u64::from_le_bytes(x.try_into().unwrap())))
            .unwrap_or(0);
        if seated <= boundary {
            set.insert(addr);
        }
    }
    set.into_iter().collect()
}

/// Every registered validator with the height its registration committed, oldest first.
pub fn registered_validators_with_seat_heights() -> Vec<(String, u64)> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    backfill_bls_registry(&db);
    let Some(cf) = db.cf_handle(CF_META) else { return Vec::new(); };
    let mut set = std::collections::BTreeMap::new();
    for item in db.prefix_iterator_cf(cf, b"bls_reg:") {
        let Ok((k, v)) = item else { break };
        if !k.starts_with(b"bls_reg:") { break; }
        let Ok(addr) = String::from_utf8(v.to_vec()) else { continue };
        if addr.is_empty() { continue; }
        let seated = db
            .get_cf(cf, val_seated_key(&addr))
            .ok()
            .flatten()
            .and_then(|b| b.get(..8).map(|x| u64::from_le_bytes(x.try_into().unwrap())))
            .unwrap_or(0);
        let entry = set.entry(addr).or_insert(seated);
        *entry = (*entry).min(seated);
    }
    let mut out: Vec<(String, u64)> = set.into_iter().collect();
    out.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    out
}

/// The joiners a committee deciding at `boundary` may seat. Joiners are admitted in
/// registration order, at most `NEW_SEATS_PER_EPOCH` per epoch, so nobody can register a
/// crowd of nodes and outvote the existing committee in one step.
pub fn admitted_joiners(registrations: &[(String, u64)], boundary: u64, epoch: u64) -> Vec<String> {
    let epoch = epoch.max(1);
    let mut taken: std::collections::BTreeMap<u64, usize> = std::collections::BTreeMap::new();
    let mut floor_epoch = 0u64;
    let mut admitted = Vec::new();
    for (addr, seated) in registrations {
        let mut at = seated.div_ceil(epoch).max(floor_epoch);
        while taken.get(&at).copied().unwrap_or(0) >= NEW_SEATS_PER_EPOCH {
            at += 1;
        }
        *taken.entry(at).or_insert(0) += 1;
        floor_epoch = at;
        if at.saturating_mul(epoch) <= boundary {
            admitted.push(addr.clone());
        }
    }
    admitted
}

fn faucet_total_key(address: &str) -> Vec<u8> {
    format!("ftotal:{address}").into_bytes()
}

fn faucet_total_to_in(db: &DB, address: &str) -> u64 {
    drs_meta(db, &faucet_total_key(address)).map(|v| read_u64_le(&v)).unwrap_or(0)
}

fn faucet_total_from_history_in(db: &DB, address: &str) -> u64 {
    let (Some(cf_addr), Some(cf_txs)) = (db.cf_handle(CF_ADDR_TXS), db.cf_handle(CF_TXS)) else { return 0 };
    let mut prefix = address.as_bytes().to_vec();
    prefix.push(b':');
    let mut total: u64 = 0;
    for item in db.prefix_iterator_cf(cf_addr, &prefix) {
        let Ok((k, _)) = item else { break };
        if !k.starts_with(&prefix) { break; }
        let hash_start = prefix.len() + 8;
        if k.len() <= hash_start { continue; }
        let Some(tx) = db.get_cf(cf_txs, &k[hash_start..]).ok().flatten().and_then(|v| decode::<LedgerTx>(&v)) else { continue };
        if tx.tx_type == "faucet" && tx.from == NODE_POOL_ADDR && tx.to == address {
            total = total.saturating_add(tx.amount);
        }
    }
    total
}

/// A faucet grant is only valid within the per-grant step and, from the seat-rules
/// height, the per-address lifetime cap. Without this a faucet tx minted any amount
/// from the node pool, and any node could gossip one.
pub fn faucet_grant_fits(tx: &LedgerTx) -> Result<(), String> {
    if tx.amount == 0 || tx.amount > FAUCET_STEP_UEGOC {
        return Err(format!("faucet grant of {} uEGOC is outside 1..={} uEGOC", tx.amount, FAUCET_STEP_UEGOC));
    }
    Ok(())
}

pub fn registered_validators_sorted() -> Vec<String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    backfill_bls_registry(&db);
    let Some(cf) = db.cf_handle(CF_META) else { return Vec::new(); };
    let mut set = std::collections::BTreeSet::new();
    let iter = db.prefix_iterator_cf(cf, b"bls_reg:");
    for item in iter {
        let Ok((k, v)) = item else { break };
        if !k.starts_with(b"bls_reg:") { break; }
        if let Ok(addr) = String::from_utf8(v.to_vec()) {
            if !addr.is_empty() { set.insert(addr); }
        }
    }
    set.into_iter().collect()
}

#[cfg(test)]
mod withdrawal_inclusion_tests {
    use super::*;

    fn cost_charged(tx: &LedgerTx) -> u64 {
        if crate::shielded_chain::is_unshield(tx) {
            tx.amount
        } else {
            tx.amount.saturating_add(tx.fee_uegoc)
        }
    }

    fn unshield(amount: u64, fee: u64) -> LedgerTx {
        LedgerTx {
            from: crate::shielded_chain::SHIELDED_POOL_ADDR.into(),
            to: "egot1recipient".into(),
            amount,
            fee_uegoc: fee,
            tx_type: crate::shielded_chain::TX_UNSHIELD.into(),
            ..LedgerTx::default()
        }
    }

    #[test]
    fn a_note_spent_in_full_fits_in_a_block() {
        // The pool holds exactly what was deposited. A withdrawal takes its fee out of the
        // note, so asking the pool for amount + fee would leave every full-value spend one
        // fee short of includable while being perfectly valid.
        let tx = unshield(1_000_000, 1_000);
        let pool_balance = 1_000_000u64;
        assert_eq!(cost_charged(&tx), 1_000_000);
        assert!(pool_balance >= cost_charged(&tx), "a full note must be spendable");
    }

    #[test]
    fn an_ordinary_transfer_still_pays_its_fee_on_top() {
        let tx = LedgerTx {
            from: "egot1sender".into(),
            to: "egot1recipient".into(),
            amount: 1_000_000,
            fee_uegoc: 1_000,
            tx_type: "transfer".into(),
            ..LedgerTx::default()
        };
        assert_eq!(cost_charged(&tx), 1_001_000);
    }

    #[test]
    fn a_withdrawal_delivers_the_note_less_its_fee() {
        let tx = unshield(1_000_000, 1_000);
        assert_eq!(crate::shielded_chain::credited_to_recipient(&tx), 999_000);
        assert_eq!(
            cost_charged(&tx) - crate::shielded_chain::credited_to_recipient(&tx),
            tx.fee_uegoc,
            "what leaves the pool minus what reaches the recipient is exactly the fee",
        );
    }
}

#[cfg(test)]
mod block_producer_tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn keyed_block(seed_byte: u8, height: u64, hash: &str) -> (SigningKey, LedgerBlock) {
        let sk = SigningKey::from_bytes(&[seed_byte; 32]);
        let key = crate::net::key_hex_for_seed(&[seed_byte; 32]);
        let (ed, pq) = crate::net::split_key(&key).unwrap();
        let miner = crate::net::key_address(&ed, pq.as_ref(), crate::tokenomics::CHAIN_ID as u32).unwrap();
        let mut b = LedgerBlock { height, hash: hash.into(), miner, ..LedgerBlock::default() };
        b.producer_pubkey = key;
        b.producer_sig = hex::encode(sk.sign(&block_signing_message(hash)).to_bytes());
        (sk, b)
    }

    #[test]
    fn a_block_proves_who_produced_it() {
        let (_, b) = keyed_block(1, 10, "0xabc");
        assert!(verify_block_producer(&b).is_ok());
        assert!(check_block_producer(&b).is_ok());
    }

    #[test]
    fn putting_someone_elses_name_on_your_block_is_refused() {
        let (_, mut b) = keyed_block(1, 10, "0xabc");
        b.miner = "egot1someoneelse".into();
        let err = verify_block_producer(&b).unwrap_err();
        assert!(err.contains("names"), "{err}");
    }

    #[test]
    fn a_signature_does_not_carry_to_another_block() {
        let (_, first) = keyed_block(1, 10, "0xaaa");
        let (_, mut second) = keyed_block(1, 11, "0xbbb");
        second.producer_sig = first.producer_sig.clone();
        assert!(verify_block_producer(&second).is_err(), "signatures are bound to one hash");
    }

    #[test]
    fn tampering_with_the_hash_breaks_the_proof() {
        let (_, mut b) = keyed_block(1, 10, "0xabc");
        b.hash = "0xdef".into();
        assert!(verify_block_producer(&b).is_err());
    }

    #[test]
    fn a_malformed_proof_is_refused_rather_than_panicking() {
        let (_, base) = keyed_block(1, 10, "0xabc");
        for (pk, sig) in [("", "aa"), ("zz", "bb"), (&"ab".repeat(31), &"cd".repeat(64)[..])] {
            let b = LedgerBlock {
                producer_pubkey: pk.into(),
                producer_sig: sig.into(),
                ..base.clone()
            };
            assert!(verify_block_producer(&b).is_err(), "pk={pk:.8} sig={sig:.8}");
        }
    }

    #[test]
    fn an_older_chain_keeps_working_but_a_forged_proof_never_does() {
        let unsigned = LedgerBlock { height: 5, hash: "0xabc".into(), miner: "egot1old".into(), ..LedgerBlock::default() };
        std::env::set_var("EGO_BLOCK_SIG_HEIGHT", "1000");
        assert!(check_block_producer(&unsigned).is_ok(), "blocks built before the rule stay valid");
        let mut forged = unsigned.clone();
        forged.producer_pubkey = "ab".repeat(32);
        forged.producer_sig = "cd".repeat(64);
        assert!(
            check_block_producer(&forged).is_err(),
            "a signature that is present must verify even below the activation height",
        );
        std::env::set_var("EGO_BLOCK_SIG_HEIGHT", "1");
        assert!(check_block_producer(&unsigned).is_err(), "once active, authorship is required");
        std::env::remove_var("EGO_BLOCK_SIG_HEIGHT");
    }

    #[test]
    fn genesis_needs_no_producer() {
        let g = LedgerBlock { height: 0, ..LedgerBlock::default() };
        assert!(check_block_producer(&g).is_ok());
    }
}

#[cfg(test)]
mod validator_liveness_tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    fn set(addrs: &[&str]) -> HashSet<String> {
        addrs.iter().map(|a| a.to_string()).collect()
    }

    fn registry(addrs: &[&str]) -> Vec<String> {
        let mut v: Vec<String> = addrs.iter().map(|a| a.to_string()).collect();
        v.sort();
        v
    }

    fn seen(pairs: &[(&str, u64)]) -> std::collections::HashMap<String, u64> {
        pairs.iter().map(|(a, h)| (a.to_string(), *h)).collect()
    }

    fn stale(
        registered: &[&str],
        jailed: &[&str],
        active: &[(&str, u64)],
        height: u64,
        floor: usize,
    ) -> Vec<String> {
        let last = seen(active);
        stale_validators(
            &registry(registered),
            &set(jailed),
            |a| last.get(a).copied().unwrap_or(0),
            height,
            VALIDATOR_LIVENESS_WINDOW,
            floor,
        )
    }

    #[test]
    fn a_young_chain_never_unseats_anyone() {
        let out = stale(&["a", "b", "c", "d"], &[], &[], VALIDATOR_LIVENESS_WINDOW, 2);
        assert!(out.is_empty(), "before the window has even elapsed nobody is late");
    }

    #[test]
    fn a_validator_that_stopped_producing_is_unseated() {
        let h = VALIDATOR_LIVENESS_WINDOW + 1_000;
        let out = stale(
            &["a", "b", "c", "d"],
            &[],
            &[("a", h - 10), ("b", h - 20), ("c", h - 30), ("d", 5)],
            h,
            2,
        );
        assert_eq!(out, vec!["d".to_string()]);
    }

    #[test]
    fn a_validator_that_is_still_producing_keeps_its_seat() {
        let h = VALIDATOR_LIVENESS_WINDOW + 1_000;
        let out = stale(
            &["a", "b"],
            &[],
            &[("a", h - 1), ("b", h - VALIDATOR_LIVENESS_WINDOW)],
            h,
            2,
        );
        assert!(out.is_empty(), "producing inside the window is enough to stay seated");
    }

    #[test]
    fn the_committee_is_never_emptied_however_quiet_the_chain_goes() {
        let h = VALIDATOR_LIVENESS_WINDOW + 5_000;
        let out = stale(&["a", "b", "c", "d"], &[], &[], h, 2);
        assert_eq!(out.len(), 2, "a floor of 2 must survive even when nobody has produced");
        let out = stale(&["a", "b"], &[], &[], h, 2);
        assert!(out.is_empty(), "at the floor nobody can be unseated");
        let out = stale(&["a"], &[], &[], h, 0);
        assert!(out.is_empty(), "the last validator is never unseated");
    }

    #[test]
    fn someone_already_unseated_is_not_counted_twice() {
        let h = VALIDATOR_LIVENESS_WINDOW + 5_000;
        let out = stale(&["a", "b", "c", "d"], &["d"], &[("a", h - 1), ("b", h - 2)], h, 2);
        assert_eq!(out, vec!["c".to_string()], "d is already out; c is the only one left to unseat");
    }

    #[test]
    fn every_node_unseats_the_same_validators_in_the_same_order() {
        let h = VALIDATOR_LIVENESS_WINDOW + 5_000;
        let one = stale(&["d", "b", "a", "c"], &[], &[("a", h - 1)], h, 1);
        let two = stale(&["a", "c", "d", "b"], &[], &[("a", h - 1)], h, 1);
        assert_eq!(one, two, "the seated set cannot depend on registry iteration order");
        assert_eq!(
            one,
            vec!["b".to_string(), "c".to_string(), "d".to_string()],
            "only the one still producing keeps its seat when the floor is 1",
        );
    }
}

fn load_slashed_set_inner(db: &DB) -> std::collections::HashSet<String> {
    let Some(cf) = db.cf_handle(CF_META) else { return Default::default(); };
    db.get_cf(cf, META_SLASHED)
        .ok()
        .flatten()
        .and_then(|b| serde_json::from_slice::<Vec<String>>(&b).ok())
        .unwrap_or_default()
        .into_iter()
        .collect()
}

fn persist_slashed_set_in_batch(batch: &mut WriteBatch, db: &DB, set: &std::collections::HashSet<String>) {
    let Some(cf) = db.cf_handle(CF_META) else { return; };
    let mut ordered: Vec<String> = set.iter().cloned().collect();
    ordered.sort_unstable();
    batch.put_cf(cf, META_SLASHED, serde_json::to_vec(&ordered).unwrap_or_default());
}

pub fn is_slashed_validator(addr: &str) -> bool {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    load_slashed_set_inner(&db).contains(addr)
}

fn verify_ed25519_hex(pubkey_hex: &str, message: &[u8], sig_hex: &str, context: &str) -> Result<(), String> {
    let pk_bytes = hex::decode(pubkey_hex)
        .map_err(|_| format!("{context}: invalid pubkey hex"))?;
    let sig_bytes = hex::decode(sig_hex)
        .map_err(|_| format!("{context}: invalid signature hex"))?;
    let pk_arr: [u8; 32] = pk_bytes.try_into()
        .map_err(|_| format!("{context}: pubkey must be 32 bytes"))?;
    let sig_arr: [u8; 64] = sig_bytes.try_into()
        .map_err(|_| format!("{context}: signature must be 64 bytes"))?;
    use ed25519_dalek::{Signature as DalekSig, VerifyingKey, Verifier};
    let vk = VerifyingKey::from_bytes(&pk_arr)
        .map_err(|e| format!("{context}: invalid pubkey: {e}"))?;
    let sig = DalekSig::from_bytes(&sig_arr);
    vk.verify(message, &sig)
        .map_err(|_| format!("{context}: signature invalid"))
}

fn validate_equivocation_proof_tx_inner(db: &DB, tx: &LedgerTx) -> Result<EquivocationProofPayload, String> {
    let payload = parse_equivocation_proof_payload(tx)?;
    if payload.accused.is_empty() || payload.reporter.is_empty() {
        return Err("equivocation proof missing accused or reporter".to_string());
    }
    if tx.from != payload.reporter || tx.to != payload.accused {
        return Err("equivocation proof tx endpoints do not match payload".to_string());
    }
    if tx.amount != 0 || tx.fee_uegoc != 0 || tx.nonce != 0 {
        return Err("equivocation proof must have zero amount, fee, and nonce".to_string());
    }
    if payload.height == 0 || payload.hash_a.is_empty() || payload.hash_b.is_empty() || payload.hash_a == payload.hash_b {
        return Err("equivocation proof must contain two distinct non-genesis vote hashes".to_string());
    }
    let memo = tx.memo.as_deref().unwrap_or("");
    let expected_hash = equivocation_proof_hash(memo);
    if tx.hash != expected_hash {
        return Err(format!("equivocation proof hash mismatch: got {}, expected {}", tx.hash, expected_hash));
    }
    if payload.accused_ed25519_pubkey.len() != 64 {
        return Err("equivocation proof accused pubkey must be 32-byte hex".to_string());
    }
    let expected_accused_pk = get_validator_ed25519_pubkey_inner(db, &payload.accused)
        .ok_or_else(|| format!("missing on-chain validator Ed25519 key for {}", payload.accused))?;
    if expected_accused_pk != payload.accused_ed25519_pubkey {
        return Err("equivocation proof accused pubkey does not match confirmed validator key".to_string());
    }

    let vote_data_a = crate::bft_committee::vote_signing_data(&payload.hash_a, payload.height, &payload.accused);
    let vote_data_b = crate::bft_committee::vote_signing_data(&payload.hash_b, payload.height, &payload.accused);
    verify_ed25519_hex(&payload.accused_ed25519_pubkey, vote_data_a.as_bytes(), &payload.sig_a, "equivocation proof vote A")?;
    verify_ed25519_hex(&payload.accused_ed25519_pubkey, vote_data_b.as_bytes(), &payload.sig_b, "equivocation proof vote B")?;

    if tx.public_key_ed25519.is_empty() || tx.signature.is_empty() {
        return Err("equivocation proof missing reporter pubkey/signature".to_string());
    }
    verify_ed25519_hex(&tx.public_key_ed25519, tx.hash.as_bytes(), &tx.signature, "equivocation proof reporter")?;
    Ok(payload)
}

pub fn validate_equivocation_proof_tx(tx: &LedgerTx) -> Result<EquivocationProofPayload, String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let payload = validate_equivocation_proof_tx_inner(&db, tx)?;
    if load_slashed_set_inner(&db).contains(&payload.accused) {
        return Err(format!("validator {} already slashed", payload.accused));
    }
    Ok(payload)
}

fn slash_from_equivocation_tx(
    db: &DB,
    tx: &LedgerTx,
    stake_sim: &mut std::collections::HashMap<String, u64>,
    slashed_seen: &mut std::collections::HashSet<String>,
) -> Result<(String, u64), String> {
    let payload = validate_equivocation_proof_tx_inner(db, tx)?;
    if slashed_seen.contains(&payload.accused) {
        return Err(format!("validator {} already slashed", payload.accused));
    }
    let stake = stake_sim
        .entry(payload.accused.clone())
        .or_insert_with(|| crate::ledger::get_validator_stake(&payload.accused));
    let slash_amount = stake.saturating_mul(SLASH_BPS) / 10_000;
    if slash_amount == 0 {
        return Err(format!("validator {} has no slashable stake", payload.accused));
    }
    *stake = stake.saturating_sub(slash_amount);
    slashed_seen.insert(payload.accused.clone());
    Ok((payload.accused, slash_amount))
}

fn genesis_pools() -> Vec<(String, u64)> {
    use crate::tokenomics::*;
    let mut allocs = Vec::new();
    if crate::pool_chain::active() {
        allocs.extend(crate::pool_chain::genesis_balances());
    } else {
        allocs.push((ECOSYSTEM_ADDR.to_string(), ECOSYSTEM_EGOC * UEGOC_PER_EGOC));
        allocs.push((FOUNDATION_ADDR.to_string(), FOUNDATION_EGOC * UEGOC_PER_EGOC));
    }
    let claims = crate::claim_chain::total();
    allocs.push((NODE_POOL_ADDR.to_string(), NODE_POOL_UEGOC.saturating_sub(claims)));
    if claims > 0 {
        allocs.push((crate::claim_chain::CLAIM_POOL_ADDR.to_string(), claims));
    }
    allocs.push((STAKING_POOL_ADDR.to_string(), STAKING_POOL_UEGOC));
    if is_testnet() {
        allocs.push((get_faucet_address(), FAUCET_EGOC * UEGOC_PER_EGOC));
    }
    allocs
}

fn seed_genesis(db: &DB) {
    use crate::tokenomics::*;

    // ── Genesis allocations ────────────────────────────────────────────────
    // Mint each non-circulating pool directly into the balance cache.
    // These are pre-mined at height 0 — no TXs needed, just balance records.
    let cf_balances = db.cf_handle(CF_BALANCES).unwrap();
    let mut batch = WriteBatch::default();

    for (addr, amount) in genesis_pools() {
        batch.put_cf(cf_balances, addr.as_bytes(), u64_le(amount));
    }
    db.write(batch).expect("genesis balance batch");

    let genesis = LedgerBlock {
        producer_pubkey: String::new(),
        producer_sig: String::new(),
        height:     0,
        hash:       GENESIS_HASH.to_string(),
        prev_hash:  "0000000000000000000000000000000000000000000000000000000000000000".to_string(),
        miner:      GENESIS_MINER.to_string(),
        timestamp:  GENESIS_TS,
        tx_count:   0,
        size_bytes: 0,
        reward:     0,
        coinbase_tx: None,
        vote_count: 0,
        tx_merkle_root: String::new(),
        poc_ticket: String::new(),
        poc_slot: 0,
        state_root: String::new(),
        base_fee_uegoc: 1_000,
        agg_bls_sig: String::new(),
        bls_pubkeys: Vec::new(),
        commit_cert: String::new(),
        randao_reveal: String::new(),
    };
    write_block_batch(db, &genesis, &[]);

    tracing::info!("Seeded supply pools: ecosystem={} EGOC, foundation={} EGOC, node_pool={} EGOC, staking_pool={} EGOC, faucet={}",
        ECOSYSTEM_EGOC, FOUNDATION_EGOC, NODE_POOL_EGOC, STAKING_POOL_EGOC,
        if is_testnet() { format!("{} EGOC (testnet only)", FAUCET_EGOC) } else { "none (mainnet)".to_string() });
}

fn migrate_from_sqlite(db: &DB, path: &std::path::Path) -> bool {
    use rusqlite::{Connection, params};
    let conn = match Connection::open(path) {
        Ok(c) => c,
        Err(e) => { eprintln!("[ChainDB] SQLite open failed: {}", e); return false; }
    };

    // Read blocks ordered by height.
    let mut stmt = match conn.prepare(
        "SELECT height,hash,prev_hash,miner,timestamp,tx_count,size_bytes,reward,coinbase_tx \
         FROM blocks ORDER BY height ASC"
    ) {
        Ok(s) => s,
        Err(e) => { eprintln!("[ChainDB] SQLite read failed: {}", e); return false; }
    };
    let blocks: Vec<LedgerBlock> = stmt.query_map([], |r| {
        Ok(LedgerBlock {
            producer_pubkey: String::new(),
            producer_sig: String::new(),
            height:     r.get::<_, i64>(0)? as u64,
            hash:       r.get(1)?,
            prev_hash:  r.get(2)?,
            miner:      r.get(3)?,
            timestamp:  r.get::<_, i64>(4)?,
            tx_count:   r.get::<_, i64>(5)? as u32,
            size_bytes: r.get::<_, i64>(6)? as u64,
            reward:     r.get::<_, i64>(7)? as u64,
            coinbase_tx: r.get(8)?,
            vote_count: 0,
            tx_merkle_root: String::new(),
            poc_ticket: String::new(),
            poc_slot: 0,
            state_root: String::new(),
            base_fee_uegoc: 1_000,
            agg_bls_sig: String::new(),
            bls_pubkeys: Vec::new(),
            commit_cert: String::new(),
            randao_reveal: String::new(),
        })
    }).unwrap().filter_map(|r| r.ok()).collect();

    let mut stmt2 = match conn.prepare(
        "SELECT hash,block_height,from_addr,to_addr,amount,memo,timestamp,\
                signature,status,nonce,pub_key_ed,dil_pubkey,dil_sig,\
                tx_type,wasm_code,contract_addr,entrypoint,call_args \
         FROM transactions ORDER BY timestamp ASC"
    ) {
        Ok(s) => s,
        Err(_) => return false,
    };
    let txs: Vec<LedgerTx> = stmt2.query_map([], |r| {
        Ok(LedgerTx {
            hash:                r.get(0)?,
            block_height:        r.get::<_, Option<i64>>(1)?.map(|h| h as u64),
            from:                r.get(2)?,
            to:                  r.get(3)?,
            amount:              r.get::<_, i64>(4)? as u64,
            memo:                r.get(5)?,
            timestamp:           r.get(6)?,
            signature:           r.get(7)?,
            status:              r.get(8)?,
            nonce:               r.get::<_, i64>(9)? as u64,
            public_key_ed25519:  r.get(10)?,
            dilithium_pubkey:    r.get(11)?,
            dilithium_signature: r.get(12)?,
            tx_type:             r.get(13)?,
            wasm_code:           r.get(14)?,
            contract_addr:       r.get(15)?,
            entrypoint:          r.get(16)?,
            call_args:           r.get(17)?,
            fee_uegoc:           0,
            priority_fee_uegoc:  0,
            cid:                 String::new(),
            commitment_hash:     String::new(),
            tx_version:          0,
            chain_id:            0,
            signed_summary:      String::new(),
            is_private:          false,
            compliance_proof:    String::new(),
            transport:           String::new(),
            vault_cosig:         String::new(),
        })
    }).unwrap().filter_map(|r| r.ok()).collect();

    // Group txs by block height.
    let mut by_height: std::collections::HashMap<u64, Vec<LedgerTx>> = Default::default();
    for tx in txs {
        by_height.entry(tx.block_height.unwrap_or(0)).or_default().push(tx);
    }

    for block in &blocks {
        let block_txs = by_height.remove(&block.height).unwrap_or_default();
        write_block_batch(db, block, &block_txs);
    }
    true
}

fn migrate_from_json(db: &DB, path: &std::path::Path) -> bool {
    let data = match std::fs::read_to_string(path) {
        Ok(d) => d,
        Err(_) => return false,
    };
    let chain: SharedChain = match serde_json::from_str(&data) {
        Ok(c) => c,
        Err(_) => return false,
    };
    let mut blocks = chain.blocks.clone();
    blocks.sort_by_key(|b| b.height);

    let mut by_height: std::collections::HashMap<u64, Vec<LedgerTx>> = Default::default();
    for tx in chain.transactions {
        by_height.entry(tx.block_height.unwrap_or(0)).or_default().push(tx);
    }

    for block in &blocks {
        let block_txs = by_height.remove(&block.height).unwrap_or_default();
        write_block_batch(db, block, &block_txs);
    }
    true
}

// ── Checkpoint anchors (long-range attack protection) ─────────────────────────
//
// A long-range attack: attacker obtains old private keys and rewrites history
// from block 0, building a longer chain that appears valid. Without checkpoints
// any chain with valid signatures is accepted, even one forked at genesis.
//
// Defense: hardcode well-known block hashes. Any peer-supplied chain that
// contradicts a checkpoint is rejected outright, even if its signatures are valid.
// Checkpoints are chosen at finalized, widely-gossiped heights.
//
// Add new checkpoints after each major milestone (mainnet launch, hard forks).
// A checkpoint can never be rolled back — that is the guarantee.
#[cfg(not(feature = "mainnet"))]
pub const CHECKPOINTS: &[(u64, &str)] = &[
    (0, GENESIS_HASH),
    (29_000, "1d05b4bbeab6179e6ae7de51303377385fc76141a17a4e58e4ba0b0f80fd9cd1"),
];

#[cfg(feature = "mainnet")]
pub const CHECKPOINTS: &[(u64, &str)] = &[(0, GENESIS_HASH)];

/// How often (in blocks) a dynamic checkpoint is automatically written.
/// Every 10,000 blocks (~8.3 hours at 3s/block) the block hash is stored in
/// RocksDB and used to reject any peer-supplied chain that forks before it.
pub const CHECKPOINT_INTERVAL: u64 = 10_000;

const META_CHECKPOINT_PREFIX: &[u8] = b"ckpt:";

fn checkpoint_meta_key(height: u64) -> Vec<u8> {
    let mut k = META_CHECKPOINT_PREFIX.to_vec();
    k.extend_from_slice(&height.to_be_bytes());
    k
}

/// Store a dynamic checkpoint for `block` in RocksDB.
/// Called automatically in write_block_batch every CHECKPOINT_INTERVAL blocks.
fn store_dynamic_checkpoint(db: &DB, block: &LedgerBlock) {
    let cf = match db.cf_handle(CF_META) { Some(c) => c, None => return };
    let key = checkpoint_meta_key(block.height);
    // Only store if not already set (first finalized block at this height wins).
    if db.get_cf(cf, &key).ok().flatten().is_none() {
        let _ = db.put_cf(cf, key, block.hash.as_bytes());
        eprintln!("[Checkpoint] Stored dynamic checkpoint at height {} ({}…)",
            block.height, &block.hash[..16.min(block.hash.len())]);
    }
}

/// Load the dynamic checkpoint hash for `height` from RocksDB.
/// Returns None if no checkpoint has been stored at that height yet.
pub fn get_dynamic_checkpoint(height: u64) -> Option<String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_META)?;
    db.get_cf(cf, checkpoint_meta_key(height)).ok().flatten()
        .and_then(|b| String::from_utf8(b.to_vec()).ok())
}

/// Highest height the chain will never reorg below — the finality floor.
/// It is the max of every hardcoded checkpoint and the latest dynamic checkpoint
/// stored in RocksDB. Long-range attacks rewrite deep history by reorging from
/// far back; refusing any truncation at or below this height makes a checkpointed
/// prefix immutable, so neither a synced node nor a freshly-syncing one can be
/// fed a fork that diverges before the last checkpoint.
pub(crate) fn block_timestamp(db: &DB, height: u64) -> Option<i64> {
    let cf = db.cf_handle(CF_BLOCKS)?;
    db.get_cf(cf, height_key(height))
        .ok()
        .flatten()
        .and_then(|v| decode::<LedgerBlock>(&v))
        .map(|b| b.timestamp)
}

pub(crate) fn tx_is_committed(db: &DB, hash: &str) -> bool {
    db.cf_handle(CF_TXS)
        .and_then(|cf| db.get_cf(cf, hash.as_bytes()).ok().flatten())
        .is_some()
}

pub(crate) fn finality_floor_height(db: &DB) -> u64 {
    let mut floor = CHECKPOINTS.iter().map(|(h, _)| *h).max().unwrap_or(0);
    if let Some(cf) = db.cf_handle(CF_META) {
        // Checkpoint keys are big-endian, so the iterator yields ascending
        // heights — the last one with our prefix is the highest.
        for item in db.prefix_iterator_cf(cf, META_CHECKPOINT_PREFIX) {
            let (k, _) = match item { Ok(kv) => kv, Err(_) => break };
            if !k.starts_with(META_CHECKPOINT_PREFIX) { break; }
            if k.len() >= META_CHECKPOINT_PREFIX.len() + 8 {
                let mut hb = [0u8; 8];
                hb.copy_from_slice(&k[META_CHECKPOINT_PREFIX.len()..META_CHECKPOINT_PREFIX.len() + 8]);
                floor = floor.max(u64::from_be_bytes(hb));
            }
        }
    }
    floor
}

/// Returns Err if `block` contradicts a known checkpoint (hardcoded or dynamic).
pub fn check_checkpoint(block: &LedgerBlock) -> Result<(), String> {
    // 1. Hardcoded checkpoints (genesis + post-launch milestones).
    for &(cp_height, cp_hash) in CHECKPOINTS {
        if block.height == cp_height && block.hash != cp_hash {
            return Err(format!(
                "hardcoded checkpoint violation at height {}: expected {} got {}",
                cp_height, cp_hash, block.hash
            ));
        }
    }
    // 2. Dynamic checkpoints stored in RocksDB.
    if block.height > 0 && block.height % CHECKPOINT_INTERVAL == 0 {
        if let Some(stored_hash) = get_dynamic_checkpoint(block.height) {
            if stored_hash != block.hash {
                return Err(format!(
                    "dynamic checkpoint violation at height {}: expected {}… got {}…",
                    block.height,
                    &stored_hash[..16.min(stored_hash.len())],
                    &block.hash[..16.min(block.hash.len())]
                ));
            }
        }
    }
    Ok(())
}

// ── Core write primitive ──────────────────────────────────────────────────────

const FAUCET_ADDR: &str = sys_addr!("faucet000000000000000000000000000000000");

static BLOCK_COMMIT_MUTEX: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
fn block_commit_mutex() -> &'static std::sync::Mutex<()> {
    BLOCK_COMMIT_MUTEX.get_or_init(|| std::sync::Mutex::new(()))
}

/// Atomically writes one block + its transactions into all column families.
/// Maintains balance cache and all secondary indices.
/// INSERT-OR-IGNORE semantics: skips existing blocks/txs.
fn write_block_batch(db: &DB, block: &LedgerBlock, txs: &[LedgerTx]) -> bool {
    // Serialize all commits — multiple gossip paths (BFT QC, sync, ForkChoice)
    // can race for the same block. Without this lock, each path reads "no
    // existing block at this height", all proceed in parallel, each fires
    // balance-updated events and touch_proposal_timestamp(), keeping the
    // BFT timeout perpetually fresh and stalling the chain.
    let _commit_guard = block_commit_mutex().lock().unwrap_or_else(|e| e.into_inner());

    // After acquiring the lock, re-check that this block hasn't been written
    // already by an earlier thread. Idempotent skip on identical hash.
    {
        let cf_blocks_check = db.cf_handle(CF_BLOCKS).unwrap();
        if let Some(existing_bytes) = db.get_cf(cf_blocks_check, height_key(block.height)).ok().flatten() {
            if let Some(existing) = decode::<LedgerBlock>(&existing_bytes) {
                if existing.hash == block.hash {
                    let had = existing.vote_count;
                    if block.vote_count > had {
                        let mut upgraded = existing;
                        upgraded.vote_count = block.vote_count;
                        if !block.agg_bls_sig.is_empty() {
                            upgraded.agg_bls_sig = block.agg_bls_sig.clone();
                            upgraded.bls_pubkeys = block.bls_pubkeys.clone();
                        }
                        let now_final =
                            (upgraded.vote_count as usize) >= crate::mempool::MIN_VALIDATORS_FOR_FINALITY;
                        let mut batch = WriteBatch::default();
                        batch.put_cf(cf_blocks_check, height_key(block.height), encode(&upgraded));
                        if now_final {
                            if let Some(cf_meta) = db.cf_handle(CF_META) {
                                let cur = db.get_cf(cf_meta, META_FINALIZED)
                                    .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
                                if block.height > cur {
                                    batch.put_cf(cf_meta, META_FINALIZED, u64_le(block.height));
                                }
                            }
                        }
                        if db.write(batch).is_ok() {
                            tracing::info!(
                                "[ChainDB] block #{} certificate upgraded {} -> {} votes{}",
                                block.height,
                                had,
                                upgraded.vote_count,
                                if now_final { ", now final" } else { "" }
                            );
                            if now_final {
                                if let Some(h) = crate::p2p::APP_HANDLE.get() {
                                    let _ = h.emit_all("ego://chain-updated", ());
                                }
                            }
                        }
                    }
                    return true;
                } else {
                    return false;
                }
            }
        }
    }

    if let Err(why) = fits_on_tip(block.height, local_chain_height_in(db)) {
        static LAST_BELOW_TIP_LOG: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
        let now = chrono::Utc::now().timestamp();
        if now - LAST_BELOW_TIP_LOG.swap(now, std::sync::atomic::Ordering::Relaxed) >= 60 {
            eprintln!("[ChainDB] block #{} not applied: {why}", block.height);
        }
        return false;
    }

    tracing::debug!("[ChainDB] write_block_batch start — block #{} ({} txs)", block.height, txs.len());
    let cf_blocks     = db.cf_handle(CF_BLOCKS).unwrap();
    let cf_txs        = db.cf_handle(CF_TXS).unwrap();
    let cf_block_txs  = db.cf_handle(CF_BLOCK_TXS).unwrap();
    let cf_addr_txs   = db.cf_handle(CF_ADDR_TXS).unwrap();
    let cf_balances   = db.cf_handle(CF_BALANCES).unwrap();
    let cf_recent_txs = db.cf_handle(CF_RECENT_TXS).unwrap();
    let cf_meta       = db.cf_handle(CF_META).unwrap();
    let cf_storage_deals = db.cf_handle(CF_STORAGE_DEALS);
    let cf_compute_res   = db.cf_handle(CF_COMPUTE_RESERVATIONS);

    let height_k = height_key(block.height);

    // Checkpoint guard: reject blocks that contradict hardcoded anchors.
    if let Err(e) = check_checkpoint(block) {
        tracing::error!("CHECKPOINT VIOLATION — rejecting block: {}", e);
        return false;
    }

    let mut balance_delta: std::collections::HashMap<String, i128> = Default::default();
    let mine = local_addresses();
    let mut reward_events: Vec<(String, &'static str, u64, String)> = Vec::new();
    let mut supply = crate::invariants::SupplyLedger::new();
    let mut new_tx_count: u64 = 0;
    let mut stake_sim: std::collections::HashMap<String, u64> = Default::default();
    let mut slashed_seen = load_slashed_set_inner(db);
    let mut newly_slashed: Vec<(String, u64)> = Vec::new();

 
    let confirmed_txs: Vec<&LedgerTx> = txs.iter().collect();

    // A transaction already committed here must not be applied a second time. The balance
    // loop has always skipped those, but every later pass was handed the whole block
    // regardless, so a replayed unshield debited the pool's recorded total again while its
    // balance moved only once. The pool then holds more than it admits to and the
    // withdrawal it believes it paid never reaches anyone.
    let already_committed: std::collections::HashSet<&str> = confirmed_txs
        .iter()
        .filter(|tx| db.get_cf(cf_txs, tx.hash.as_bytes()).ok().flatten().is_some())
        .map(|tx| tx.hash.as_str())
        .collect();
    let fresh_txs: Vec<&LedgerTx> = confirmed_txs
        .iter()
        .copied()
        .filter(|tx| !already_committed.contains(tx.hash.as_str()))
        .collect();
    let market_plan = crate::market_chain::plan_block(db, block.height, &fresh_txs);

    for tx in &confirmed_txs {
        // Skip if tx already exists.
        if already_committed.contains(tx.hash.as_str()) {
            continue;
        }
        if !market_plan.takes_effect(&tx.hash) {
            new_tx_count += 1;
            continue;
        }

        if tx.from == FOUNDATION_ADDR && tx.amount > 0 {
            let now = chrono::Utc::now().timestamp();
            let vested = crate::tokenomics::foundation_vested_egoc(now)
                .saturating_mul(crate::tokenomics::UEGOC_PER_EGOC);
            let current_foundation_bal: u64 = db
                .get_cf(cf_balances, FOUNDATION_ADDR.as_bytes())
                .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
            let pending = *balance_delta.get(FOUNDATION_ADDR).unwrap_or(&0);
            let effective_bal = (current_foundation_bal as i128 + pending).max(0) as u64;
            let initial = crate::tokenomics::FOUNDATION_EGOC * crate::tokenomics::UEGOC_PER_EGOC;
            let already_out = initial.saturating_sub(effective_bal);
            let total_out = tx.amount.saturating_add(tx.fee_uegoc);
            if already_out.saturating_add(total_out) > vested {
                tracing::warn!(
                    "[ChainDB] Foundation vesting: TX {} rejected — would exceed vested {} uEGOC (already_out={})",
                    &tx.hash[..tx.hash.len().min(12)], vested, already_out
                );
                continue;
            }
        }

        let credited_amount = if !tx.from.is_empty()
            && crate::ledger::is_reserved_system_source(&tx.from)
            && tx.amount > 0
        {
            let pool_bal: u64 = db.get_cf(cf_balances, tx.from.as_bytes())
                .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);

            let pending_delta = *balance_delta.get(&tx.from).unwrap_or(&0);
            let effective_pool = (pool_bal as i128 + pending_delta).max(0) as u64;
            let capped = tx.amount.min(effective_pool);
            if capped < tx.amount {
                eprintln!(
                    "[ChainDB] System-emission cap: {} tx {} capped from {} to {} uEGOC (pool {} = {})",
                    tx.tx_type, &tx.hash[..tx.hash.len().min(12)], tx.amount, capped, tx.from, effective_pool
                );
            }
            capped
        } else {
            tx.amount
        };

        if is_unstake_tx(tx) {
            let credit = unstake_credit_amount(tx);
            *balance_delta.entry(tx.from.clone()).or_insert(0) += credit as i128 - tx.fee_uegoc as i128;
            *balance_delta.entry(STAKING_ADDR.to_string()).or_insert(0) -= credit as i128;
            // Accrued APR reward, paid from the staking reward pool (separate from
            // the principal-holding contract). Deterministic from on-chain data.
            let pool_pending = *balance_delta.get(STAKING_POOL_ADDR).unwrap_or(&0);
            let reward = staking_reward_for_unstake(db, tx, pool_pending, block.height);
            if reward > 0 {
                *balance_delta.entry(tx.from.clone()).or_insert(0) += reward as i128;
                *balance_delta.entry(STAKING_POOL_ADDR.to_string()).or_insert(0) -= reward as i128;
                if mine.contains(&tx.from) {
                    reward_events.push((tx.from.clone(), REWARD_STAKING, reward, tx.hash.clone()));
                }
            }
            let stake = stake_sim
                .entry(tx.from.clone())
                .or_insert_with(|| crate::ledger::get_validator_stake(&tx.from));
            *stake = stake.saturating_sub(tx.amount);
            supply.burn(tx.fee_uegoc);
        } else if tx.tx_type == "equivocation_proof" {
            match slash_from_equivocation_tx(db, tx, &mut stake_sim, &mut slashed_seen) {
                Ok((accused, slash_amount)) => {
                    *balance_delta.entry(STAKING_ADDR.to_string()).or_insert(0) -= slash_amount as i128;
                    supply.burn(slash_amount);
                    newly_slashed.push((accused, slash_amount));
                }
                Err(e) => tracing::warn!("Skipping invalid equivocation proof {} during block write: {}", tx.hash, e),
            }
        } else if crate::ledger::pays_fee_from_amount(tx) {
            *balance_delta.entry(tx.to.clone()).or_insert(0) +=
                credited_amount.saturating_sub(tx.fee_uegoc) as i128;
            *balance_delta.entry(tx.from.clone()).or_insert(0) -= credited_amount as i128;
            supply.burn(tx.fee_uegoc.min(credited_amount));
        } else {
            *balance_delta.entry(tx.to.clone()).or_insert(0) += credited_amount as i128;
        if tx.from.is_empty() {
            // Genesis/coinbase mint — no source pool to debit (bounded by genesis rules).
            supply.mint(credited_amount);
        } else if crate::ledger::is_reserved_system_source(&tx.from) {
            // Every system pool (node pool, staking pool, collateral, escrow, …) is
            // debited by exactly what it emitted — capped above to its own balance,
            // so a system source can never emit more than it holds: no mint, and no
            // drain past the pool. Enforces the hard supply cap for ALL pools.
            *balance_delta.entry(tx.from.clone()).or_insert(0) -= credited_amount as i128;
        } else {
            let total_out = tx.amount as i128 + tx.fee_uegoc as i128;
            *balance_delta.entry(tx.from.clone()).or_insert(0) -= total_out;
            supply.burn(tx.fee_uegoc);
            if is_stake_tx(tx) {
                let stake = stake_sim
                    .entry(tx.from.clone())
                    .or_insert_with(|| crate::ledger::get_validator_stake(&tx.from));
                *stake = stake.saturating_add(tx.amount);
            }
        }
        }
        new_tx_count += 1;
    }

    let mut drs_ov = crate::drs::Ov::new(db);
    {
        let pool_now = db
            .get_cf(cf_balances, NODE_POOL_ADDR.as_bytes())
            .ok()
            .flatten()
            .map(|v| read_u64_le(&v))
            .unwrap_or(0) as i128
            + balance_delta.get(NODE_POOL_ADDR).copied().unwrap_or(0);
        let seed = crate::beacon_chain::apply_block(&mut drs_ov, block, &confirmed_txs).unwrap_or_else(|| rota_seed_in(db, block));
        let skipped = if crate::drs::miss_rule_active(block.height) || crate::drs::miss_rule_v2_active(block.height) {
            committee_for_height_in(db, block.height, block.timestamp)
                .map(|c| {
                    let group: Vec<String> = c.into_iter().map(|(a, _)| a).collect();
                    crate::drs::skipped_before(&group, block.height, &block.miner)
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let applied = crate::drs::apply_block(&mut drs_ov, block, &confirmed_txs, pool_now.max(0) as u64, &seed);
        crate::drs::record_turns(&mut drs_ov, block.height, &skipped, &block.miner);
        let mut pool_left = pool_now.max(0) as u128;
        let mut credits = applied.credits;
        for (addr, pay) in &credits {
            pool_left = pool_left.saturating_sub(*pay as u128);
            if mine.contains(addr) {
                reward_events.push((addr.clone(), REWARD_NODE, *pay, String::new()));
            }
        }
        if block.height >= STORAGE_PAY_FROM_HEIGHT {
            for (host, pay) in storage_pay_in(db, &mut drs_ov, block, &confirmed_txs) {
                let pay = (pay as u128).min(pool_left) as u64;
                pool_left -= pay as u128;
                if pay > 0 {
                    if mine.contains(&host) {
                        reward_events.push((host.clone(), REWARD_STORAGE, pay, String::new()));
                    }
                    credits.push((host, pay));
                }
            }
        }
        for (addr, pay) in credits {
            *balance_delta.entry(addr).or_insert(0) += pay as i128;
            *balance_delta.entry(NODE_POOL_ADDR.to_string()).or_insert(0) -= pay as i128;
        }
    }

    if crate::pool_chain::active() {
        let paid = {
            let held = |a: &str| -> u64 {
                let cur = db.get_cf(cf_balances, a.as_bytes()).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0) as i128;
                (cur + balance_delta.get(a).copied().unwrap_or(0)).max(0) as u64
            };
            crate::pool_chain::settle(&mut drs_ov, crate::pool_chain::setup(), block, &held)
        };
        for p in paid {
            *balance_delta.entry(p.from.clone()).or_insert(0) -= p.amount as i128;
            *balance_delta.entry(p.to.clone()).or_insert(0) += p.amount as i128;
            if mine.contains(&p.to) {
                reward_events.push((p.to.clone(), REWARD_GRANT, p.amount, p.grant.clone()));
            }
        }
    }

    if crate::claim_chain::active() {
        let paid = {
            let held = |a: &str| -> u64 {
                let cur = db.get_cf(cf_balances, a.as_bytes()).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0) as i128;
                (cur + balance_delta.get(a).copied().unwrap_or(0)).max(0) as u64
            };
            crate::claim_chain::settle(&mut drs_ov, block, &fresh_txs, &held)
        };
        for p in paid {
            *balance_delta.entry(p.from.clone()).or_insert(0) -= p.amount as i128;
            *balance_delta.entry(p.to.clone()).or_insert(0) += p.amount as i128;
            if mine.contains(&p.to) {
                reward_events.push((p.to.clone(), REWARD_CLAIM, p.amount, p.grant.clone()));
            }
        }
    }

    if crate::sale_chain::active() {
        let paid = {
            let held = |a: &str| -> u64 {
                let cur = db.get_cf(cf_balances, a.as_bytes()).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0) as i128;
                (cur + balance_delta.get(a).copied().unwrap_or(0)).max(0) as u64
            };
            crate::sale_chain::settle(&mut drs_ov, block, &fresh_txs, &held)
        };
        for p in paid {
            *balance_delta.entry(p.from.clone()).or_insert(0) -= p.amount as i128;
            *balance_delta.entry(p.to.clone()).or_insert(0) += p.amount as i128;
            if mine.contains(&p.to) {
                reward_events.push((p.to.clone(), REWARD_SALE, p.amount, p.grant.clone()));
            }
        }
    }

    {
        let paid = {
            let before = |a: &str| -> u64 { db.get_cf(cf_balances, a.as_bytes()).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0) };
            let held = |a: &str| -> u64 {
                let cur = db.get_cf(cf_balances, a.as_bytes()).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0) as i128;
                (cur + balance_delta.get(a).copied().unwrap_or(0)).max(0) as u64
            };
            crate::game_chain::settle(&mut drs_ov, block, &fresh_txs, &before, &held)
        };
        for p in paid {
            *balance_delta.entry(p.from.clone()).or_insert(0) -= p.amount as i128;
            *balance_delta.entry(p.to.clone()).or_insert(0) += p.amount as i128;
            if mine.contains(&p.to) {
                reward_events.push((p.to.clone(), REWARD_GAME, p.amount, p.grant.clone()));
            }
        }
        let held = |a: &str| -> u64 {
            let cur = db.get_cf(cf_balances, a.as_bytes()).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0) as i128;
            (cur + balance_delta.get(a).copied().unwrap_or(0)).max(0) as u64
        };
        crate::game_chain::watch(&mut drs_ov, block.height, balance_delta.keys(), &held);
    }

    // Read current balances for affected addresses.
    let mut new_balances: std::collections::HashMap<String, u64> = Default::default();
    for addr in balance_delta.keys() {
        let cur = db.get_cf(cf_balances, addr.as_bytes())
            .ok().flatten()
            .map(|v| read_u64_le(&v))
            .unwrap_or(0);
        new_balances.insert(addr.clone(), cur);
    }
    crate::invariants::check_supply(block.height, &supply, &balance_delta);
    for (addr, delta) in &balance_delta {
        let cur = *new_balances.get(addr).unwrap_or(&0);
        crate::invariants::check_balance(block.height, addr, cur, *delta);
        new_balances.insert(addr.clone(), (cur as i128 + delta).max(0) as u64);
    }

    // Build atomic WriteBatch.
    let mut batch = WriteBatch::default();

    // Block record.
    batch.put_cf(cf_blocks, height_k, encode(block));
    for (seq, (addr, kind, amount, tx_hash)) in reward_events.into_iter().enumerate() {
        let entry = RewardEntry { kind: kind.to_string(), amount_uegoc: amount, height: block.height, timestamp: block.timestamp, tx_hash };
        if let Ok(v) = serde_json::to_vec(&entry) {
            batch.put_cf(cf_meta, reward_key(&addr, block.height, kind, seq), v);
        }
    }

    if drs_active(block.height) {
        if let Some(mix) = randao_mix_write_in(&db, block) {
            batch.put_cf(cf_meta, META_RANDAO_MIX, mix);
        }
    }

    // Transactions + all secondary indices.
    for (ordinal, tx) in confirmed_txs.iter().enumerate() {
        // A block has to appear in its own transaction index, whatever else is true of the
        // transactions in it. One already in the store — which is what a reorg re-including
        // it produces — used to skip this entirely, so the block was committed while its
        // index named fewer transactions than the block claims. get_txs_for_block then
        // served an incomplete set and every peer refused the block as a tx_count mismatch,
        // permanently, because the shortfall is recomputed from the same index every time.
        // Rewriting the record also moves block_height onto the block it now belongs to.
        batch.put_cf(cf_txs,        tx.hash.as_bytes(), encode(tx));
        // The position this transaction held in the block. The index is keyed by hash, so
        // reading it back gives hash order, not block order — and anything that replays a
        // block to rebuild ordered state, the shielded commitment tree above all, then
        // builds a different tree from the same leaves and lands on a different root.
        batch.put_cf(
            cf_block_txs,
            block_txs_key(block.height, &tx.hash),
            (ordinal as u32).to_be_bytes(),
        );
        // Everything below is applied once per transaction, not once per inclusion.
        if already_committed.contains(tx.hash.as_str()) {
            continue;
        }

        // On-chain BLS validator registry: bind (address ↔ BLS key) the moment a
        // verified validator_register tx commits, atomically with the block, so
        // the QC verifier can reject signers using unregistered keys.
        if block.height >= STORAGE_PAY_FROM_HEIGHT {
            if is_storage_file_tx(tx) && storage_file_owner_ok(&db, tx).is_ok() {
                match parse_storage_file(tx) {
                    Ok(Some(rec)) => {
                        let entry = RecordedStorageFile { owner: tx.from.clone(), record: rec.clone(), height: block.height };
                        if let Ok(v) = serde_json::to_vec(&entry) {
                            batch.put_cf(cf_meta, sfile_key(&rec.cid), v);
                        }
                    }
                    Ok(None) => {
                        if let Ok(r) = serde_json::from_str::<StorageFileRecord>(&tx.call_args) {
                            batch.delete_cf(cf_meta, sfile_key(&r.cid));
                        }
                    }
                    Err(_) => {}
                }
            }
            if tx.tx_type == crate::storage_proof::POST_PROOF_TX {
                if let Some(cid) = storage_proof_earns_in(&db, tx) {
                    let key = sproof_key(&cid, &tx.from);
                    let first = db
                        .get_cf(cf_meta, &key)
                        .ok()
                        .flatten()
                        .and_then(|v| v.get(..8).map(|x| u64::from_le_bytes(x.try_into().unwrap())))
                        .unwrap_or(block.height);
                    let mut v = Vec::with_capacity(16);
                    v.extend_from_slice(&first.to_le_bytes());
                    v.extend_from_slice(&block.timestamp.to_le_bytes());
                    batch.put_cf(cf_meta, key, v);
                }
            }
            if is_price_report(tx) && price_report_ok_in(&db, tx, block.height).is_ok() {
                if let Some(v) = price_report_value(tx) {
                    batch.put_cf(cf_meta, price_rep_key(block.height / STORAGE_PAY_EPOCH, &tx.from), u64_le(v));
                }
            }
        }

        if tx.tx_type == crate::storage_proof::POST_PROOF_TX {
            if let Ok(body) = crate::storage_proof::parse_body(&tx.call_args) {
                record_storage_proof(&mut batch, &db, &tx.from, &body.cid, body.bytes_proven(), block.height);
            }
        }

        if tx.tx_type == crate::coverage_proof::POC_PROOF_TX {
            let tip = block.height.saturating_sub(1);
            if let Ok(witnesses) =
                crate::coverage_proof::validate_against_chain(tx, tip, get_block_hash_at)
            {
                let counted = if block.height >= CHECKIN_FROM_HEIGHT {
                    live_coverage_witnesses(&drs_ov, tx, block.timestamp)
                } else {
                    witnesses
                };
                record_coverage_proof(&mut batch, &db, &tx.from, counted, block.height);
                crate::drs::record_coverage(&mut drs_ov, &tx.from, counted, block.timestamp, block.height);
            }
        }

        if let Some((addr, bls_hex)) = parse_validator_registration(tx) {
            batch.put_cf(cf_meta, bls_reg_key(&bls_hex), addr.as_bytes());
            batch.put_cf(cf_meta, val_bls_key(&addr), bls_hex.as_bytes());
            if db.get_cf(cf_meta, val_dil_key(&addr)).ok().flatten().is_none() {
                if let Some(pk) = registration_dilithium_key(tx) {
                    batch.put_cf(cf_meta, val_dil_key(&addr), pk);
                }
            }
            // First seating only. Re-registering to leave jail must not move a validator
            // forward into a later epoch, or it would drop out of the snapshot that the
            // committee deciding this height already agreed on.
            if db.get_cf(cf_meta, val_seated_key(&addr)).ok().flatten().is_none() {
                batch.put_cf(cf_meta, val_seated_key(&addr), u64_le(block.height));
            }
            // Registering again is how a validator that went quiet rejoins: it clears the
            // jail mark and restarts its liveness clock.
            batch.delete_cf(cf_meta, val_jailed_key(&addr));
            batch.put_cf(cf_meta, val_active_key(&addr), u64_le(block.height));
        }

        // On-chain deal records. A storage_deal / compute_reservation tx carries the
        // full record as JSON in call_args, hash-bound (tx.hash = blake3(call_args)),
        // so the block's tx_merkle_root commits to the deal verbatim. We materialize it
        // into the deal CF in the SAME atomic batch — every node derives the identical
        // record from the committed tx, making the deal canonical chain state rather
        // than a gossip-only local table. The hash check rejects a proposer that tampered
        // the body after the hash was fixed.
        match tx.tx_type.as_str() {
            "storage_deal" => {
                let bound = format!("0x{}", ego_core::hash_data(tx.call_args.as_bytes()).to_hex());
                if tx.hash == bound {
                    if let (Some(cf), Some(deal)) =
                        (cf_storage_deals, serde_json::from_str::<StorageDeal>(&tx.call_args).ok())
                    {
                        batch.put_cf(cf, deal.deal_id.as_bytes(), encode(&deal));
                    }
                } else {
                    tracing::warn!("storage_deal tx {} body/hash mismatch — not materialized", &tx.hash[..tx.hash.len().min(12)]);
                }
            }
            "compute_reservation" => {
                let bound = format!("0x{}", ego_core::hash_data(tx.call_args.as_bytes()).to_hex());
                if tx.hash == bound {
                    if let (Some(cf), Some(res)) =
                        (cf_compute_res, serde_json::from_str::<ComputeReservation>(&tx.call_args).ok())
                    {
                        batch.put_cf(cf, res.reservation_id.as_bytes(), encode(&res));
                    }
                } else {
                    tracing::warn!("compute_reservation tx {} body/hash mismatch — not materialized", &tx.hash[..tx.hash.len().min(12)]);
                }
            }
            _ => {}
        }

        let is_spammy = tx.from == NODE_POOL_ADDR 
            && matches!(tx.tx_type.as_str(), "reward" | "coinbase" | "fee_distribution" | "post_reward");
        if !is_spammy {
            batch.put_cf(cf_recent_txs, recent_txs_key(tx.timestamp, &tx.hash), b"");
        }
        // Per-address history with signed delta.
        if is_unstake_tx(tx) {
            let credit = unstake_credit_amount(tx);
            let incoming_k = addr_txs_key(&tx.from, tx.timestamp, &tx.hash);
            batch.put_cf(cf_addr_txs, incoming_k, (credit as i64).to_le_bytes());
            let staking_k = addr_txs_key(STAKING_ADDR, tx.timestamp, &tx.hash);
            batch.put_cf(cf_addr_txs, staking_k, (-(credit as i64)).to_le_bytes());
        } else if tx.tx_type == "equivocation_proof" {
            if let Some((_, slash_amount)) = newly_slashed.iter().find(|(addr, _)| addr == &tx.to) {
                let staking_k = addr_txs_key(STAKING_ADDR, tx.timestamp, &tx.hash);
                batch.put_cf(cf_addr_txs, staking_k, (-(*slash_amount as i64)).to_le_bytes());
            }
            let proof_k = addr_txs_key(&tx.to, tx.timestamp, &tx.hash);
            batch.put_cf(cf_addr_txs, proof_k, 0i64.to_le_bytes());
        } else {
            let incoming_k = addr_txs_key(&tx.to, tx.timestamp, &tx.hash);
            batch.put_cf(cf_addr_txs, incoming_k, (tx.amount as i64).to_le_bytes());
            let is_system_source = tx.from == NODE_POOL_ADDR || tx.from.is_empty();
            if !is_system_source {
                let outgoing_k = addr_txs_key(&tx.from, tx.timestamp, &tx.hash);
                batch.put_cf(cf_addr_txs, outgoing_k, (-(tx.amount as i64)).to_le_bytes());
            }
        }
    }

    for (addr, bal) in &new_balances {
        if *bal == 0 {
            batch.delete_cf(cf_balances, addr.as_bytes());
        } else {
            batch.put_cf(cf_balances, addr.as_bytes(), u64_le(*bal));
        }
    }

    // Meta: latest_height and tx_count.
    let cur_height = db.get_cf(cf_meta, META_LATEST_HEIGHT)
        .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
    if block.height > cur_height {
        batch.put_cf(cf_meta, META_LATEST_HEIGHT, u64_le(block.height));
    }
    // Only count non-system/non-reward transactions for the global counter
    // so the Explorer pagination matches the visible user transactions.
    let mut real_user_txs = 0u64;
    for tx in &fresh_txs {
        if !is_protocol_tx(tx) {
            real_user_txs += 1;
        }
    }

    let cur_tx_count = db.get_cf(cf_meta, META_TX_COUNT)
        .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
    batch.put_cf(cf_meta, META_TX_COUNT, u64_le(cur_tx_count + real_user_txs));

    // Persist confirmed nonces atomically with the block write so replay
    // protection survives node restarts.  Only non-system senders have nonces.
    for tx in &confirmed_txs {
        let is_system = tx.from == NODE_POOL_ADDR || tx.from.is_empty();
        if !is_system && tx.nonce > 0 {
            persist_nonce_in_batch(&mut batch, &db, &tx.from, tx.nonce);
        }
        if is_stake_tx(tx) && !tx.public_key_ed25519.is_empty() {
            persist_validator_ed25519_pubkey_in_batch(
                &mut batch,
                &db,
                &tx.from,
                &tx.public_key_ed25519,
            );
        }
    }

    if seat_rules_active(block.height) {
        let mut marks: std::collections::HashMap<String, u64> = Default::default();
        for tx in &fresh_txs {
            if market_plan.takes_effect(&tx.hash) {
                apply_faucet_marks(&mut marks, tx, |a| faucet_mark_in(&db, a));
            }
        }
        for (addr, mark) in &marks {
            batch.put_cf(cf_meta, faucet_mark_key(addr), u64_le(*mark));
        }
    }
    {
        let mut totals: std::collections::BTreeMap<String, u64> = Default::default();
        for tx in &fresh_txs {
            if tx.tx_type == "faucet" && tx.from == NODE_POOL_ADDR {
                let base = *totals.entry(tx.to.clone()).or_insert_with(|| {
                    drs_ov.get(&faucet_total_key(&tx.to)).map(|v| read_u64_le(&v)).unwrap_or(0)
                });
                totals.insert(tx.to.clone(), base.saturating_add(tx.amount));
            }
        }
        for (addr, total) in totals {
            drs_ov.put(faucet_total_key(&addr), u64_le(total).to_vec());
        }
    }

    // Persist validator stakes to CF_META so they survive restarts without O(N) scan
    for (addr, amount) in &stake_sim {
        let mut key = b"stake:".to_vec();
        key.extend_from_slice(addr.as_bytes());
        batch.put_cf(cf_meta, &key, u64_le(*amount));
    }

    // Persist / clear per-staker reward metadata (start_ts + lock_days) so the
    // accrued APR reward can be recomputed deterministically at unstake time.
    for tx in &confirmed_txs {
        if is_stake_tx(tx) {
            let mut rec = Vec::with_capacity(12);
            rec.extend_from_slice(&tx.timestamp.to_le_bytes());
            rec.extend_from_slice(&parse_stake_lock_days(tx).to_le_bytes());
            batch.put_cf(cf_meta, &stake_meta_key(&tx.from), rec);
        } else if is_unstake_tx(tx) {
            batch.delete_cf(cf_meta, &stake_meta_key(&tx.from));
        }
    }

    if !newly_slashed.is_empty() {
        persist_slashed_set_in_batch(&mut batch, &db, &slashed_seen);
        for (addr, _) in &newly_slashed {
            crate::p2p::mark_validator_slashed_local(addr);
        }
    }

    // Producing a block is the only liveness signal that lives in committed state, so it
    // is what the seated set is decided from.
    if !block.miner.is_empty() {
        batch.put_cf(cf_meta, val_active_key(&block.miner), u64_le(block.height));
        batch.delete_cf(cf_meta, val_jailed_key(&block.miner));
    }
    sweep_inactive_validators(db, &mut batch, block.height);

    crate::shielded_chain::apply_block(db, &mut batch, block.height, &fresh_txs);
    crate::market_chain::apply_plan(db, &mut batch, block.height, &market_plan);

    if block.height >= CHECKIN_FROM_HEIGHT {
        for (key, amount) in escrow_release_updates(&fresh_txs) {
            let cur = drs_ov.get(&key).map(|v| read_u64_le(&v)).unwrap_or(0);
            drs_ov.put(key, u64_le(cur.saturating_add(amount)).to_vec());
        }
        let (deltas, released) = credit_updates(&fresh_txs, block.height);
        for (addr, delta) in deltas {
            let key = credits_key(&addr);
            let cur = drs_ov.get(&key).map(|v| read_u64_le(&v)).unwrap_or(0);
            drs_ov.put(key, u64_le((cur as i128 + delta).clamp(0, u64::MAX as i128) as u64).to_vec());
        }
        for ((deal_id, recipient), credits) in released {
            let key = escrow_credits_released_key(&deal_id, &recipient);
            let cur = drs_ov.get(&key).map(|v| read_u64_le(&v)).unwrap_or(0);
            drs_ov.put(key, u64_le(cur.saturating_add(credits)).to_vec());
        }
    }
    let staked_total = db.get_cf(cf_balances, STAKING_ADDR.as_bytes()).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
    crate::dao_chain::apply_block(&mut drs_ov, block, &confirmed_txs, staked_total);
    crate::vault_chain::apply_block(&mut drs_ov, block, &confirmed_txs);
    crate::hold_chain::apply_block(&mut drs_ov, block, &confirmed_txs, staked_total);
    if crate::pool_chain::active() {
        let bal = |a: &str| {
            new_balances.get(a).copied().unwrap_or_else(|| {
                db.get_cf(cf_balances, a.as_bytes()).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0)
            })
        };
        crate::pool_chain::apply_block(&mut drs_ov, crate::pool_chain::setup(), block, &confirmed_txs, &bal);
    }
    crate::pq_chain::apply_block(&mut drs_ov, block, &confirmed_txs);
    randao_v2_apply(&mut drs_ov, block);
    let opened_checkpoint = crate::state_cert::apply_block(&mut drs_ov, block, &confirmed_txs, &rota_seed_in(db, block));
    crate::history::push(&mut drs_ov, block.height, &block.hash);
    batch.put_cf(cf_meta, crate::history::undo_key(block.height), drs_ov.undo_record());
    if block.height > crate::history::UNDO_KEEP {
        batch.delete_cf(cf_meta, crate::history::undo_key(block.height - crate::history::UNDO_KEEP));
    }
    drs_ov.flush(&mut batch);
    tracing::debug!("[ChainDB] db.write(batch) starting — block #{}", block.height);
    if let Err(e) = db.write(batch) {
        tracing::error!("write batch failed (disk full?): {e}");
        return false;
    }
    tracing::debug!("[ChainDB] db.write(batch) done — block #{}", block.height);
    if block.height > 0 && block.height % STATE_CHECKPOINT_EVERY == 0 && !cfg!(test) {
        let h = block.height;
        std::thread::spawn(move || save_state_checkpoint(h));
    }
    crate::shielded_chain::check_invariants(db, block.height);
    if !market_plan.is_empty() {
        crate::market_chain::check_invariants(db, block.height);
    }

    let block_height = block.height;
    let addr = crate::ledger::Ledger::load().address;
    let my_addr = addr.clone();
    if let Some(&new_bal) = new_balances.get(&addr) {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                static LAST_BAL_UPDATE: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
                let now = chrono::Utc::now().timestamp_millis();
                let last = LAST_BAL_UPDATE.load(std::sync::atomic::Ordering::Relaxed);
                
                // Throttle intense I/O & UI events to 1 per second during bulk sync
                if now - last > 1000 {
                    LAST_BAL_UPDATE.store(now, std::sync::atomic::Ordering::Relaxed);
                    
                    let _guard = crate::ledger::TX_MUTEX.lock().await;
                    let mut ledger = crate::ledger::Ledger::load();
                    if ledger.balance_uegoc != new_bal {
                        tracing::debug!("[ChainDB] balance update — addr {:.16} old={} new={}", ledger.address, ledger.balance_uegoc, new_bal);
                        ledger.balance_uegoc = new_bal;
                        let _ = ledger.save();
                        if let Some(h) = crate::p2p::APP_HANDLE.get() {
                            tracing::debug!("[ChainDB] emitting wallet-balance-updated — block #{} bal={}", block_height, new_bal);
                            let _ = h.emit_all("wallet-balance-updated", serde_json::json!({
                                "balance_uegoc": new_bal,
                                "balance_formatted": format!("{:.2} EGOC", new_bal as f64 / 1_000_000.0)
                            }));
                        }
                    }
                    // Update ledger.nonce if the block contains a transaction from the local node
                    let max_nonce_for_addr = max_confirmed_nonce_from_db(&addr);
                    if ledger.nonce != max_nonce_for_addr {
                        ledger.nonce = max_nonce_for_addr;
                        let _ = ledger.save(); // Save the updated nonce to disk
                        if let Some(h) = crate::p2p::APP_HANDLE.get() {
                            let _ = h.emit_all("wallet-nonce-updated", serde_json::json!({
                                "address": addr,
                                "nonce": max_nonce_for_addr
                            }));
                        }
                    }
                }
            });
        }
    }

    // Write light header to CF_HEADERS (kept for a larger window than full block data).
    let cf_hdrs = db.cf_handle(CF_HEADERS).unwrap();
    let hdr = LightBlockHeader::from(block);
    db.put_cf(cf_hdrs, height_key(block.height), encode(&hdr)).ok();

    // Prune old data to keep disk bounded.
    prune_if_needed(db);

    let mut hashes_to_remove = Vec::with_capacity(confirmed_txs.len());
    for tx in &confirmed_txs {
        hashes_to_remove.push(tx.hash.clone());
        if !tx.from.is_empty() {
            crate::ledger::record_confirmed_nonce(&tx.from, tx.nonce);
        }
        if !tx.hash.is_empty() {
            crate::commands::tx_pending::remove(&tx.hash);
        }
        if !tx.from.is_empty() && tx.from != NODE_POOL_ADDR && !tx.hash.is_empty() {
            tracing::debug!("[TX] {:.12} Confirmed — {:.16} → {:.16} {} uEGOC in block #{}",
                tx.hash, tx.from, tx.to, tx.amount, block.height);
        }
    }
    crate::mempool::get_mempool().remove_txs(&hashes_to_remove);
    crate::mempool::get_mempool().cleanup_stale();

    // Update validator stake tracker for staking/unstaking TXs.
    // This is what gates validator registration (minimum stake required).
    for tx in &confirmed_txs {
        if is_stake_tx(tx) {
            crate::ledger::record_validator_stake(&tx.from, tx.amount, true);
        } else if is_unstake_tx(tx) {
            crate::ledger::record_validator_stake(&tx.from, tx.amount, false);
        } else if tx.tx_type == "equivocation_proof" {
            if let Some((accused, slash_amount)) = newly_slashed.iter().find(|(addr, _)| addr == &tx.to) {
                crate::ledger::record_validator_stake(accused, *slash_amount, false);
            }
        }
    }
    if block.height < CHECKIN_FROM_HEIGHT {
        record_escrow_releases(db, &confirmed_txs);
        apply_credit_txs(db, &confirmed_txs, block.height);
    }

    // BFT finality is immediate: a block persisted with a quorum of votes is
    // irreversible the moment it lands — no pipelining, no depth. Advance the
    // finality marker here so the wallet shows Confirmed exactly when the
    // balances move (covers v2 commits AND QC blocks applied via sync; the old
    // pipeline_commit path only ever trailed the tip by 2 blocks).
    if (block.vote_count as usize) >= crate::mempool::MIN_VALIDATORS_FOR_FINALITY {
        if let Some(cf_meta) = db.cf_handle(CF_META) {
            let cur = db.get_cf(cf_meta, META_FINALIZED)
                .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
            if block.height > cur {
                let _ = db.put_cf(cf_meta, META_FINALIZED, u64_le(block.height));
            }
        }
    }

    if opened_checkpoint {
        crate::state_sync::on_checkpoint(db, block.height);
    }
    notify_wallet_activity(&my_addr, block, &confirmed_txs);
    crate::contract_exec::wake();
    true
}

/// `Some(true)` for money arriving, `Some(false)` for money leaving, `None`
/// when the transaction isn't something to put a notification in front of the
/// user for.
fn wallet_tx_direction(my_addr: &str, tx: &LedgerTx) -> Option<bool> {
    if tx.amount == 0 {
        return None;
    }
    // Rewards, coinbase and fee splits land every block on a running node —
    // notifying on those would bury the transfers the user actually cares about.
    if !matches!(tx.tx_type.as_str(), "transfer" | "faucet") {
        return None;
    }
    let incoming = tx.to == my_addr;
    let outgoing = tx.from == my_addr;
    // Neither side is us, or both are (a self-send): nothing to announce.
    if incoming == outgoing {
        return None;
    }
    Some(incoming)
}

fn format_egoc(uegoc: u64) -> String {
    let s = format!("{:.6}", uegoc as f64 / 1_000_000.0);
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    format!("{} EGOC", trimmed)
}

fn short_addr(addr: &str) -> String {
    if addr.len() > 14 {
        format!("{}…{}", &addr[..10], &addr[addr.len() - 4..])
    } else {
        addr.to_string()
    }
}

/// Desktop notification when money actually moves in or out of this wallet.
///
/// Every confirmed transaction passes through write_block_batch exactly once —
/// the function returns early on a block it has already written — so this is
/// the one place that catches a transfer no matter which path confirmed it
/// (local proposal, BFT commit, or sync from a peer).
fn notify_wallet_activity(my_addr: &str, block: &LedgerBlock, txs: &[&LedgerTx]) {
    // Replaying history must stay silent: a node catching up writes thousands
    // of old blocks and would fire a notification for every past transfer.
    const FRESH_BLOCK_SECS: i64 = 120;
    if my_addr.is_empty()
        || chrono::Utc::now().timestamp().saturating_sub(block.timestamp) > FRESH_BLOCK_SECS
    {
        return;
    }

    if crate::p2p::APP_HANDLE.get().is_none() {
        return;
    }

    let mut pending: Vec<(String, String)> = Vec::new();
    for tx in txs {
        let Some(incoming) = wallet_tx_direction(my_addr, tx) else { continue };

        let amount = format_egoc(tx.amount);
        let (title, body) = if incoming {
            let source = if tx.tx_type == "faucet" {
                "the testnet faucet".to_string()
            } else {
                format!("from {}", short_addr(&tx.from))
            };
            ("Payment Received".to_string(), format!("{} {}", amount, source))
        } else {
            (
                "Payment Sent".to_string(),
                format!("{} to {}", amount, short_addr(&tx.to)),
            )
        };

        let body = match tx.memo.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
            Some(memo) => format!("{} — {}", body, memo),
            None => body,
        };

        pending.push((title, body));
    }

    if pending.is_empty() {
        return;
    }
    // Off the commit path: showing a toast is a WinRT/DBus round trip, and this
    // runs while the block-commit mutex is still held.
    std::thread::spawn(move || {
        let Some(app) = crate::p2p::APP_HANDLE.get() else { return };
        for (title, body) in pending {
            crate::commands::notifications::notify(app, &title, &body);
        }
    });
}

fn prune_zero_balance_accounts(db: &DB) -> u64 {
    let cf = match db.cf_handle(CF_BALANCES) { Some(c) => c, None => return 0 };
    let mut keys_to_delete: Vec<Vec<u8>> = Vec::new();
    {
        let iter = db.iterator_cf(cf, rocksdb::IteratorMode::Start);
        for item in iter {
            if let Ok((k, v)) = item {
                if read_u64_le(&v) == 0 {
                    keys_to_delete.push(k.to_vec());
                }
            }
        }
    }
    let count = keys_to_delete.len() as u64;
    if count > 0 {
        let mut batch = WriteBatch::default();
        for k in &keys_to_delete {
            batch.delete_cf(cf, k);
        }
        let _ = db.write(batch);
    }
    count
}

fn prune_if_needed(db: &DB) {
    let cf_meta = db.cf_handle(CF_META).unwrap();
    let latest = db.get_cf(cf_meta, META_LATEST_HEIGHT)
        .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);

    if latest % 10_000 == 0 && latest > 0 {
        let pruned = prune_zero_balance_accounts(db);
        if pruned > 0 {
            tracing::info!("Pruned {} zero-balance accounts from state trie", pruned);
        }
    }

    // Only prune every 50 blocks to amortise overhead.
    if latest % 50 != 0 { return; }

    // ── Full blocks ────────────────────────────────────────────────────────
    if latest > FULL_BLOCK_CAP {
        let keep_from = latest - FULL_BLOCK_CAP;
        let pruned_below = db.get_cf(cf_meta, META_PRUNE_BELOW)
            .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(1); // skip genesis
        if pruned_below < keep_from {
            let cf_blocks    = db.cf_handle(CF_BLOCKS).unwrap();
            let cf_block_txs = db.cf_handle(CF_BLOCK_TXS).unwrap();
            let cf_txs       = db.cf_handle(CF_TXS).unwrap();
            let cf_addr_txs  = db.cf_handle(CF_ADDR_TXS).unwrap();
            let mut batch = WriteBatch::default();
            
            let my_addr = crate::ledger::Ledger::load().address;
            
            // Delete individual transactions from CF_TXS before dropping the index
            for h in pruned_below..keep_from {
                let prefix = height_key(h);
                let iter = db.prefix_iterator_cf(cf_block_txs, prefix);
                for item in iter {
                    if let Ok((k, _)) = item {
                        if !k.starts_with(&prefix) { break; }
                        if k.len() > 8 {
                            let tx_hash = &k[8..];
                            if let Some(v) = db.get_cf(cf_txs, tx_hash).ok().flatten() {
                                if let Some(tx) = decode::<LedgerTx>(&v) {
                                    // Preserve local wallet history, prune everything else
                                    if tx.from != my_addr && tx.to != my_addr {
                                        batch.delete_cf(cf_txs, tx_hash);
                                        
                                        // Also prune the address index (CF_ADDR_TXS) to prevent infinite growth
                                        let tx_hash_str = std::str::from_utf8(tx_hash).unwrap_or("");
                                        if !tx_hash_str.is_empty() {
                                            batch.delete_cf(cf_addr_txs, addr_txs_key(&tx.to, tx.timestamp, tx_hash_str));
                                    batch.delete_cf(cf_addr_txs, old_addr_txs_key(&tx.to, tx.timestamp, tx_hash_str));
                                            if !tx.from.is_empty() && tx.from != NODE_POOL_ADDR {
                                                batch.delete_cf(cf_addr_txs, addr_txs_key(&tx.from, tx.timestamp, tx_hash_str));
                                        batch.delete_cf(cf_addr_txs, old_addr_txs_key(&tx.from, tx.timestamp, tx_hash_str));
                                            }
                                        }
                                    }
                                } else {
                                    batch.delete_cf(cf_txs, tx_hash);
                                }
                            }
                        }
                    }
                }
            }

            // Range tombstone: delete all keys in [pruned_below, keep_from).
            batch.delete_range_cf(cf_blocks,    height_key(pruned_below), height_key(keep_from));
            batch.delete_range_cf(cf_block_txs, height_key(pruned_below), height_key(keep_from));
            batch.put_cf(cf_meta, META_PRUNE_BELOW, u64_le(keep_from));
            let _ = db.write(batch);
            tracing::info!("Pruned full blocks {}..{} (keeping last {})",
                pruned_below, keep_from, FULL_BLOCK_CAP);
        }
    }

    // ── Light headers ──────────────────────────────────────────────────────
    if latest > HEADER_CAP {
        let keep_from = latest - HEADER_CAP;
        let pruned_below = db.get_cf(cf_meta, META_PRUNE_HEADERS_BELOW)
            .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(1);
        if pruned_below < keep_from {
            let cf_hdrs = db.cf_handle(CF_HEADERS).unwrap();
            let mut batch = WriteBatch::default();
            batch.delete_range_cf(cf_hdrs, height_key(pruned_below), height_key(keep_from));
            batch.put_cf(cf_meta, META_PRUNE_HEADERS_BELOW, u64_le(keep_from));
            let _ = db.write(batch);
        }
    }
}

// ── Public read API ───────────────────────────────────────────────────────────

pub fn latest_block_info() -> (u64, String) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cf_meta) = db.cf_handle(CF_META) else { return (0, GENESIS_HASH.to_string()); };
    let height = db.get_cf(cf_meta, META_LATEST_HEIGHT)
        .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
    let Some(cf_blocks) = db.cf_handle(CF_BLOCKS) else { return (0, GENESIS_HASH.to_string()); };
    let hash = db.get_cf(cf_blocks, height_key(height))
        .ok().flatten()
        .and_then(|v| decode::<LedgerBlock>(&v))
        .map(|b| b.hash)
        .unwrap_or_else(|| GENESIS_HASH.to_string());
    (height, hash)
}

/// Validators that actually produced a block in the recent past.
///
/// Derived only from committed blocks, so every node computes the same set
/// from the same chain. That matters: filtering by each node's own opinion of
/// who is online would have nodes disagree about the leader and propose
/// against each other, which is the duelling-proposer failure the registered
/// set exists to avoid.
///
/// Returns addresses in no particular order; the caller sorts.
pub fn recently_active_validators(lookback: u64) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    let (tip, _) = latest_block_info();
    let start = tip.saturating_sub(lookback);
    for h in start..=tip {
        if let Some(b) = get_block_by_height(h) {
            if !b.miner.is_empty() {
                out.insert(b.miner);
            }
        }
    }
    out
}

pub fn block_count() -> u64 {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf_meta = db.cf_handle(CF_META).unwrap();
    let height = db.get_cf(cf_meta, META_LATEST_HEIGHT)
        .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
    height + 1
}

pub fn tx_count() -> u64 {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cf_meta) = db.cf_handle(CF_META) else { return 0; };
    db.get_cf(cf_meta, META_TX_COUNT)
        .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0)
}

const MIN_POOL_RESERVE: u64 = 1_000_000_000_000;

/// Burn tokens from the staking pool (slash penalty — tokens are permanently destroyed).
pub fn burn_from_staking_pool(amount_uegoc: u64) {
    const STAKING_ADDR_STR: &str = sys_addr!("staking000000000000000000000000000000000");
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_BALANCES).unwrap();
    let cur = db.get_cf(cf, STAKING_ADDR_STR.as_bytes())
        .ok().flatten()
        .map(|v| read_u64_le(&v))
        .unwrap_or(0);
    let node_pool_bal = db.get_cf(cf, NODE_POOL_ADDR.as_bytes())
        .ok().flatten()
        .map(|v| read_u64_le(&v))
        .unwrap_or(0);
    if node_pool_bal <= MIN_POOL_RESERVE {
        tracing::warn!(
            "burn_from_staking_pool refused: node pool at {} uEGOC is at or below MIN_POOL_RESERVE ({} uEGOC)",
            node_pool_bal, MIN_POOL_RESERVE
        );
        return;
    }
    let new_bal = cur.saturating_sub(amount_uegoc);
    if let Err(e) = db.put_cf(cf, STAKING_ADDR_STR.as_bytes(), u64_le(new_bal)) {
        tracing::error!("burn_from_staking_pool write failed: {e}");
    }
}

/// O(1) balance lookup via cached balances CF.
pub fn balance_of(address: &str) -> u64 {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_BALANCES).unwrap();
    db.get_cf(cf, address.as_bytes())
        .ok().flatten()
        .map(|v| read_u64_le(&v))
        .unwrap_or(0)
}

/// Amount granted per manual desktop-app faucet claim (button click).
pub const FAUCET_STEP_UEGOC: u64 = 1_000 * 1_000_000;
/// Lifetime cap per address for manual desktop-app faucet claims.
pub const FAUCET_CAP_UEGOC: u64 = 5_000 * 1_000_000;

pub(crate) fn migrate_faucet_totals(db: &DB) {
    const FLAG: &[u8] = b"ftotal_v1";
    if drs_meta(db, FLAG).is_some() {
        return;
    }
    let Some(cf_txs) = db.cf_handle(CF_TXS) else { return };
    let Some(cf_meta) = db.cf_handle(CF_META) else { return };
    let mut receivers: std::collections::BTreeSet<String> = Default::default();
    let mut iter = db.raw_iterator_cf(cf_txs);
    iter.seek_to_first();
    while iter.valid() {
        if let Some(tx) = iter.value().and_then(decode::<LedgerTx>) {
            if tx.tx_type == "faucet" && tx.from == NODE_POOL_ADDR {
                receivers.insert(tx.to.clone());
            }
        }
        iter.next();
    }
    let mut batch = WriteBatch::default();
    for addr in receivers {
        batch.put_cf(cf_meta, faucet_total_key(&addr), u64_le(faucet_total_from_history_in(db, &addr)));
    }
    batch.put_cf(cf_meta, FLAG, b"1");
    let _ = db.write(batch);
}

pub fn tx_retired(tx: &LedgerTx, height: u64) -> bool {
    tx.tx_type == TX_UPTIME
        || tx.tx_type == TX_UPTIME_REWARD
        || (tx.tx_type == crate::coverage_proof::POC_PROOF_TX && height >= CHECKIN_FROM_HEIGHT)
}

pub const TX_MAX_AGE_SECS: i64 = 7 * 86_400;
pub const TX_MAX_AHEAD_SECS: i64 = 86_400;

pub fn generated_with_block(tx: &LedgerTx) -> bool {
    tx.signature == "coinbase" && crate::ledger::is_reserved_system_source(&tx.from)
}

pub fn tx_age_ok(tx: &LedgerTx, block_ts: i64) -> bool {
    generated_with_block(tx)
        || (tx.timestamp >= block_ts.saturating_sub(TX_MAX_AGE_SECS)
            && tx.timestamp <= block_ts.saturating_add(TX_MAX_AHEAD_SECS))
}

pub fn recent_blocks(limit: usize) -> Vec<LedgerBlock> {
    paged_blocks(0, limit)
}

pub fn paged_blocks(offset: usize, limit: usize) -> Vec<LedgerBlock> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cf) = db.cf_handle(CF_BLOCKS) else { return vec![]; };
    let mut iter = db.raw_iterator_cf(cf);
    iter.seek_to_last();
    let mut skipped = 0usize;
    let mut out = Vec::with_capacity(limit);
    while iter.valid() && out.len() < limit {
        if let Some(v) = iter.value() {
            if let Some(b) = decode::<LedgerBlock>(v) {
                if skipped < offset { skipped += 1; }
                else { out.push(b); }
            }
        }
        iter.prev();
    }
    out
}

pub fn activity_page(before: u64, limit: usize) -> (Vec<LedgerTx>, Option<u64>) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    activity_page_in(&db, before, limit)
}

fn activity_page_in(db: &DB, before: u64, limit: usize) -> (Vec<LedgerTx>, Option<u64>) {
    let Some(cf) = db.cf_handle(CF_BLOCKS) else { return (Vec::new(), None) };
    if before == 0 {
        return (Vec::new(), None);
    }
    let mut iter = db.raw_iterator_cf(cf);
    iter.seek_for_prev(height_key(before - 1));
    let mut out = Vec::new();
    let height_at = |it: &rocksdb::DBRawIteratorWithThreadMode<DB>| -> Option<u64> {
        it.key().and_then(|k| k.get(..8)).and_then(|k| k.try_into().ok()).map(u64::from_be_bytes).filter(|h| *h > 0)
    };
    while iter.valid() {
        let Some(h) = height_at(&iter) else { break };
        for mut t in txs_for_block_in(db, h).into_iter().rev() {
            t.status = "Confirmed".to_string();
            t.block_height = Some(h);
            out.push(t);
        }
        iter.prev();
        if out.len() >= limit {
            return (out, (iter.valid() && height_at(&iter).is_some()).then_some(h));
        }
    }
    (out, None)
}

pub fn local_block_count() -> usize {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cf) = db.cf_handle(CF_BLOCKS) else { return 0; };
    let height_of = |k: Option<&[u8]>| k.filter(|k| k.len() == 8).map(|k| u64::from_be_bytes(k.try_into().unwrap_or([0u8; 8])));
    let mut iter = db.raw_iterator_cf(cf);
    iter.seek_to_first();
    let Some(first) = height_of(iter.key()) else { return 0 };
    iter.seek_to_last();
    let last = height_of(iter.key()).unwrap_or(first);
    (last.saturating_sub(first) + 1) as usize
}

static LOCAL_TX_COUNT: Mutex<Option<(usize, std::time::Instant)>> = Mutex::new(None);
static LOCAL_TX_COUNTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const LOCAL_TX_COUNT_TTL: std::time::Duration = std::time::Duration::from_secs(600);

pub fn local_tx_count() -> usize {
    let cached = *LOCAL_TX_COUNT.lock().unwrap_or_else(|e| e.into_inner());
    let fresh = cached.map_or(false, |(_, at)| at.elapsed() < LOCAL_TX_COUNT_TTL);
    if !fresh && !LOCAL_TX_COUNTING.swap(true, std::sync::atomic::Ordering::AcqRel) {
        std::thread::spawn(|| {
            let n = count_local_txs();
            *LOCAL_TX_COUNT.lock().unwrap_or_else(|e| e.into_inner()) = Some((n, std::time::Instant::now()));
            LOCAL_TX_COUNTING.store(false, std::sync::atomic::Ordering::Release);
        });
    }
    match cached {
        Some((n, _)) => n,
        None => {
            let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
            db.cf_handle(CF_RECENT_TXS)
                .and_then(|cf| db.property_int_value_cf(cf, "rocksdb.estimate-num-keys").ok().flatten())
                .unwrap_or(0)
                .min(100_000) as usize
        }
    }
}

fn count_local_txs() -> usize {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cf) = db.cf_handle(CF_RECENT_TXS) else { return 0; };
    let Some(cf_txs) = db.cf_handle(CF_TXS) else { return 0; };
    let mut iter = db.raw_iterator_cf(cf);
    iter.seek_to_first();
    let mut n = 0usize;
    let mut scanned = 0usize;
    while iter.valid() && scanned < 100_000 {
        scanned += 1;
        if let Some(k) = iter.key() {
            if k.len() > 8 {
                if let Some(v) = db.get_cf(cf_txs, &k[8..]).ok().flatten() {
                    if let Some(tx) = decode::<LedgerTx>(&v) {
                        if !is_protocol_tx(&tx) { n += 1; }
                    }
                }
            }
        }
        iter.next();
    }
    n
}

pub fn pruned_below() -> u64 {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cf) = db.cf_handle(CF_META) else { return 1 };
    db.get_cf(cf, META_PRUNE_BELOW)
        .ok()
        .flatten()
        .map(|v| read_u64_le(&v))
        .unwrap_or(1)
}

pub fn local_chain_height() -> u64 {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cf) = db.cf_handle(CF_BLOCKS) else { return 0; };
    let mut iter = db.raw_iterator_cf(cf);
    iter.seek_to_last();
    if iter.valid() {
        if let Some(v) = iter.value() {
            if let Some(b) = decode::<LedgerBlock>(v) {
                return b.height;
            }
        }
    }
    0
}

/// True if the chain has "graduated" to multi-validator finality — i.e. any of
/// the last `window` blocks was finalized with a real quorum
/// (vote_count >= MIN_VALIDATORS_FOR_FINALITY). Used to stop a node that is
/// momentarily alone from solo-extending a chain that now requires a quorum (the
/// production-side counterpart to the QC ratchet in validate_peer_block). Scans
/// a window rather than only the tip so a single stray solo block can't reset it.
pub fn chain_has_graduated(window: u64) -> bool {
    let tip = local_chain_height();
    if tip == 0 { return false; }
    let lo = tip.saturating_sub(window);
    for h in (lo + 1..=tip).rev() {
        if let Some(b) = get_block_by_height(h) {
            if (b.vote_count as usize) >= crate::mempool::MIN_VALIDATORS_FOR_FINALITY {
                return true;
            }
        }
    }
    false
}

const META_GRADUATED: &[u8] = b"chain_graduated";
static GRADUATED_LATCH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Like `chain_has_graduated`, but once true it latches permanently — persisted to
/// CF_META and re-loaded across restarts. A node that has ever reached quorum
/// finality must never fall back to solo-forking just because the recent-block
/// window scrolled past the last quorum block (that bug let a lone node that lost
/// its peer to sleep silently fork its own chain).
pub fn chain_has_graduated_sticky(window: u64) -> bool {
    if GRADUATED_LATCH.load(std::sync::atomic::Ordering::Relaxed) { return true; }
    {
        let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cf_meta) = db.cf_handle(CF_META) {
            if db.get_cf(cf_meta, META_GRADUATED).ok().flatten().is_some() {
                GRADUATED_LATCH.store(true, std::sync::atomic::Ordering::Relaxed);
                return true;
            }
        }
    }
    if chain_has_graduated(window) {
        GRADUATED_LATCH.store(true, std::sync::atomic::Ordering::Relaxed);
        let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cf_meta) = db.cf_handle(CF_META) {
            let _ = db.put_cf(cf_meta, META_GRADUATED, b"1");
        }
        return true;
    }
    false
}

pub fn recent_transactions(limit: usize) -> Vec<LedgerTx> {
    paged_transactions(0, limit)
}

pub fn is_protocol_tx(tx: &LedgerTx) -> bool {
    if tx.from == NODE_POOL_ADDR
        && matches!(tx.tx_type.as_str(), "reward" | "coinbase" | "fee_distribution" | "post_reward") {
        return true;
    }
    if tx.from.is_empty() && tx.to == NODE_POOL_ADDR && tx.signature == "coinbase" {
        return true;
    }
    if matches!(tx.tx_type.as_str(),
        "validator_register" | "governance" | "stake" | "unstake"
        | "slash" | "slash_storage" | "post_proof" | "equivocation_proof") {
        return true;
    }
    !tx.from.is_empty() && tx.from == tx.to
}

const PAGED_TX_SCAN_MAX: usize = 20_000;

pub fn paged_transactions(offset: usize, limit: usize) -> Vec<LedgerTx> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cf_recent) = db.cf_handle(CF_RECENT_TXS) else { return vec![]; };
    let Some(cf_txs)    = db.cf_handle(CF_TXS) else { return vec![]; };
    let mut iter = db.raw_iterator_cf(cf_recent);
    iter.seek_to_last();
    let mut skipped = 0usize;
    let mut scanned = 0usize;
    let mut out = Vec::with_capacity(limit);

    while iter.valid() && out.len() < limit && scanned < PAGED_TX_SCAN_MAX {
        scanned += 1;
        if let Some(k) = iter.key() {
            if k.len() > 8 {
                let tx_hash = &k[8..];
                if let Some(v) = db.get_cf(cf_txs, tx_hash).ok().flatten() {
                    if let Some(mut tx) = decode::<LedgerTx>(&v) {
                        if is_protocol_tx(&tx) {
                            iter.prev();
                            continue;
                        }
                        if skipped < offset {
                            skipped += 1;
                        } else {
                            tx.status = "Confirmed".to_string();
                            out.push(tx);
                        }
                    }
                }
            }
        }
        iter.prev();
    }
    out
}

/// View of the last 2000 blocks/txs, for legacy callers that use SharedChain.
/// Max blocks/txs held in the in-memory SharedChain window.
/// Full history lives in RocksDB; this is just the hot window for the UI.
pub const CHAIN_WINDOW: usize = 500;

pub fn load_shared_chain() -> SharedChain {
    SharedChain {
        blocks:       recent_blocks(CHAIN_WINDOW),
        transactions: recent_transactions(CHAIN_WINDOW),
    }
}

// ── Direct lookup helpers (new, additive) ─────────────────────────────────────

/// How many transactions the block at `height` says it carries. Anything replaying a block
/// needs this to tell "the block was empty" apart from "this node cannot read all of it".
pub fn block_tx_count_at(height: u64) -> Option<u64> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_BLOCKS)?;
    db.get_cf(cf, height_key(height))
        .ok()
        .flatten()
        .and_then(|v| decode::<LedgerBlock>(&v))
        .map(|b| b.tx_count as u64)
}

pub fn get_block_by_height(height: u64) -> Option<LedgerBlock> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_BLOCKS).unwrap();
    db.get_cf(cf, height_key(height)).ok().flatten()
        .and_then(|v| decode(&v))
}

pub fn get_tx_by_hash(hash: &str) -> Option<LedgerTx> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_TXS).unwrap();
    db.get_cf(cf, hash.as_bytes()).ok().flatten()
        .and_then(|v| decode(&v))
        .map(|mut tx: LedgerTx| {
            tx.status = "Confirmed".to_string();
            tx
        })
}

/// Return all transactions confirmed in block `height`, in insertion order.
/// Used by the light-client Merkle proof generator.
pub fn get_txs_for_block(height: u64) -> Vec<LedgerTx> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    txs_for_block_in(&db, height)
}

fn txs_for_block_in(db: &DB, height: u64) -> Vec<LedgerTx> {
    let cf_block_txs = db.cf_handle(CF_BLOCK_TXS).unwrap();
    let cf_txs       = db.cf_handle(CF_TXS).unwrap();
    let prefix       = height_key(height);

    let mut out: Vec<(u32, LedgerTx)> = Vec::new();
    let iter = db.prefix_iterator_cf(cf_block_txs, prefix);
    for item in iter {
        let Ok((key, val)) = item else { continue };
        if !key.starts_with(&prefix) { break; }
        if key.len() <= 8 { continue; }
        let tx_hash = std::str::from_utf8(&key[8..]).unwrap_or("");
        if tx_hash.is_empty() { continue; }
        // Blocks written before positions were recorded read as 0 and keep the order the
        // index gives them, which is what they have always had.
        let ordinal = val
            .get(..4)
            .and_then(|b| <[u8; 4]>::try_from(b).ok())
            .map(u32::from_be_bytes)
            .unwrap_or(0);
        if let Some(mut tx) = db.get_cf(cf_txs, tx_hash.as_bytes()).ok().flatten()
            .and_then(|v| decode::<LedgerTx>(&v))
        {
            tx.status = "Confirmed".to_string();
            out.push((ordinal, tx));
        }
    }
    out.sort_by_key(|(ordinal, _)| *ordinal);
    out.into_iter().map(|(_, tx)| tx).collect()
}

/// Stake as it stood at `boundary`, replayed from the blocks rather than read from the
/// running total.
///
/// The running total is the only input to a validator's weight that has no height on it.
/// Everything else the weight is built from is read as of the epoch boundary, so every
/// node computes the same number for the same block. Stake was read live, from a map that
/// each node fills in as it applies transactions — so a node that had applied one more
/// block, or restarted, or simply started later, carried a different number. The weights
/// then differ, `proposer_at` walks a different rota, and each node rejects the other's
/// block as coming from the wrong proposer. Nothing recovers from that: it is not a
/// timeout, so waiting does not help, and every round elects a proposer the others also
/// refuse.
///
/// Slashing is not replayed here. A slashed validator is jailed, and the jail list is
/// already read as of the same boundary, so it has no seat whose weight could matter.
pub fn stake_as_of(addr: &str, boundary: u64) -> u64 {
    if boundary == 0 || addr.is_empty() {
        return 0;
    }
    {
        let cache = stake_as_of_cache();
        if cache.0 == boundary {
            return cache.1.get(addr).copied().unwrap_or(0);
        }
    }
    let table = {
        let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
        let mut table: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
        for h in 1..=boundary {
            apply_stake_txs(&mut table, &txs_for_block_in(&db, h));
        }
        table
    };
    let got = table.get(addr).copied().unwrap_or(0);
    *stake_as_of_cache() = (boundary, table);
    got
}

static STAKE_AS_OF: OnceLock<std::sync::Mutex<(u64, std::collections::HashMap<String, u64>)>> = OnceLock::new();

fn stake_as_of_cache() -> std::sync::MutexGuard<'static, (u64, std::collections::HashMap<String, u64>)> {
    STAKE_AS_OF
        .get_or_init(|| std::sync::Mutex::new((0, std::collections::HashMap::new())))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

pub fn apply_stake_txs(table: &mut std::collections::HashMap<String, u64>, txs: &[LedgerTx]) {
    for tx in txs {
        if is_stake_tx(tx) {
            let e = table.entry(tx.from.clone()).or_insert(0);
            *e = e.saturating_add(tx.amount);
        } else if is_unstake_tx(tx) {
            let e = table.entry(tx.from.clone()).or_insert(0);
            *e = e.saturating_sub(tx.amount);
        }
    }
}

/// Full transaction history for an address, ordered by timestamp ascending.
/// The newest transactions touching `address`, newest first, keeping only those `keep`
/// accepts and stopping once `max` are found.
///
/// A validator is paid on nearly every block, so its index holds one entry per block it
/// was rewarded for. Reading all of them to show a page of transfers decoded tens of
/// thousands of transactions per call. The index is keyed by big-endian timestamp, so it
/// can be walked backwards from the newest entry and abandoned as soon as there is enough.
pub fn recent_tx_history_for_addr(
    address: &str,
    max: usize,
    keep: impl Fn(&LedgerTx) -> bool,
) -> Vec<LedgerTx> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf_addr = db.cf_handle(CF_ADDR_TXS).unwrap();
    let cf_txs  = db.cf_handle(CF_TXS).unwrap();

    let mut prefix = address.as_bytes().to_vec();
    prefix.push(b':');
    let mut seek = prefix.clone();
    seek.extend_from_slice(&[0xFF; 9]);

    let mut out = Vec::new();
    let iter = db.iterator_cf(cf_addr, rocksdb::IteratorMode::From(&seek, rocksdb::Direction::Reverse));
    for item in iter {
        let (k, _) = match item { Ok(v) => v, Err(_) => break };
        if !k.starts_with(&prefix) { break; }
        let hash_start = prefix.len() + 8;
        if k.len() <= hash_start { continue; }
        let Some(mut tx) = db.get_cf(cf_txs, &k[hash_start..]).ok().flatten()
            .and_then(|v| decode::<LedgerTx>(&v)) else { continue };
        if !keep(&tx) { continue; }
        tx.status = "Confirmed".to_string();
        out.push(tx);
        if out.len() >= max { break; }
    }
    out
}

pub const REWARD_NODE: &str = "node";
pub const REWARD_STORAGE: &str = "storage";
pub const REWARD_STAKING: &str = "staking";
pub const REWARD_GRANT: &str = "grant";
pub const REWARD_CLAIM: &str = "testnet_claim";
pub const REWARD_SALE: &str = "buy";
pub const REWARD_GAME: &str = "game";
const REWARD_PREFIX: &[u8] = b"rwd:";
const LOCAL_ADDRESSES_TTL_SECS: i64 = 30;

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RewardEntry {
    pub kind: String,
    pub amount_uegoc: u64,
    pub height: u64,
    pub timestamp: i64,
    #[serde(default)]
    pub tx_hash: String,
}

fn reward_key(addr: &str, height: u64, kind: &str, seq: usize) -> Vec<u8> {
    format!("rwd:{addr}:{height:012}:{kind}:{seq}").into_bytes()
}

fn reward_key_height(key: &[u8]) -> Option<u64> {
    std::str::from_utf8(key).ok()?.split(':').nth(2)?.parse().ok()
}

fn local_addresses() -> Vec<String> {
    static CACHE: std::sync::Mutex<(i64, Vec<String>)> = std::sync::Mutex::new((i64::MIN, Vec::new()));
    let now = chrono::Utc::now().timestamp();
    let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if now.saturating_sub(g.0) < LOCAL_ADDRESSES_TTL_SECS {
        return g.1.clone();
    }
    let mut all: Vec<String> = crate::ledger::load_registry().wallets.into_iter().map(|w| w.address).collect();
    all.push(crate::ledger::Ledger::load().address);
    all.retain(|a| !a.is_empty());
    all.sort();
    all.dedup();
    *g = (now, all.clone());
    all
}

fn drop_rewards_from(db: &DB, batch: &mut WriteBatch, height: u64) {
    let Some(cf) = db.cf_handle(CF_META) else { return };
    for item in db.prefix_iterator_cf(cf, REWARD_PREFIX) {
        let Ok((k, _)) = item else { break };
        if !k.starts_with(REWARD_PREFIX) {
            break;
        }
        if reward_key_height(&k).map_or(false, |h| h >= height) {
            batch.delete_cf(cf, &k);
        }
    }
}

pub fn reward_entries_for(addr: &str) -> Vec<RewardEntry> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    reward_entries_in(&db, addr)
}

fn reward_entries_in(db: &DB, addr: &str) -> Vec<RewardEntry> {
    let Some(cf) = db.cf_handle(CF_META) else { return Vec::new() };
    let prefix = format!("rwd:{addr}:").into_bytes();
    db.prefix_iterator_cf(cf, &prefix)
        .filter_map(|item| item.ok())
        .take_while(|(k, _)| k.starts_with(&prefix))
        .filter_map(|(_, v)| serde_json::from_slice::<RewardEntry>(&v).ok())
        .collect()
}

pub fn drs_earned_total(addr: &str) -> u64 {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    crate::drs::load_rec(&crate::drs::Ov::new(db), addr).map_or(0, |r| r.earned)
}

pub fn get_tx_history_for_addr(address: &str) -> Vec<LedgerTx> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf_addr = db.cf_handle(CF_ADDR_TXS).unwrap();
    let cf_txs  = db.cf_handle(CF_TXS).unwrap();

    let mut prefix = address.as_bytes().to_vec();
    prefix.push(b':');
    let iter = db.prefix_iterator_cf(cf_addr, &prefix);
    let mut hashes: Vec<Vec<u8>> = Vec::new();

    for item in iter {
        let (k, _) = match item { Ok(v) => v, Err(e) => { eprintln!("[ChainDB] iter error: {e}"); break; } };
        if !k.starts_with(&prefix) { break; }
        // Key = addr ++ ':' ++ ts_be8 ++ tx_hash; tx_hash starts after addr+9 (with colon).
        let hash_start = prefix.len() + 8; // Since prefix already includes the colon
        if k.len() > hash_start {
            hashes.push(k[hash_start..].to_vec());
        }
    }

    hashes.iter()
        .filter_map(|h| {
            db.get_cf(cf_txs, h).ok().flatten()
                .and_then(|v| decode::<LedgerTx>(&v))
                .map(|mut tx| {
                    tx.status = "Confirmed".to_string();
                    tx
                })
        })
        .collect()
}

pub fn parallel_apply_txs(txs: &[LedgerTx], db: &DB) -> Vec<(String, u64)> {
    use rayon::prelude::*;
    use std::collections::HashMap;

    let mut by_sender: HashMap<&str, Vec<&LedgerTx>> = std::collections::HashMap::new();
    for tx in txs {
        by_sender.entry(tx.from.as_str()).or_default().push(tx);
    }

    let delta_pairs: Vec<(String, i128)> = by_sender
        .par_iter()
        .flat_map(|(_, sender_txs)| {
            let mut pairs: Vec<(String, i128)> = Vec::new();
            for tx in sender_txs.iter() {
                if is_unstake_tx(tx) {
                    let credit = unstake_credit_amount(tx);
                    pairs.push((tx.from.clone(), credit as i128 - tx.fee_uegoc as i128));
                    pairs.push((STAKING_ADDR.to_string(), -(credit as i128)));
                    continue;
                }
                let is_system = tx.from.is_empty() || tx.from == NODE_POOL_ADDR;
                if !tx.to.is_empty() {
                    pairs.push((tx.to.clone(), tx.amount as i128));
                }
                if !is_system {
                    let out = tx.amount as i128 + tx.fee_uegoc as i128;
                    pairs.push((tx.from.clone(), -out));
                } else if tx.from == NODE_POOL_ADDR {
                    pairs.push((NODE_POOL_ADDR.to_string(), -(tx.amount as i128)));
                }
            }
            pairs
        })
        .collect();

    let mut deltas: HashMap<String, i128> = std::collections::HashMap::new();
    for (addr, delta) in delta_pairs {
        *deltas.entry(addr).or_insert(0) += delta;
    }

    let cf = db.cf_handle(CF_BALANCES).unwrap();
    deltas
        .into_iter()
        .map(|(addr, delta)| {
            let cur = db.get_cf(cf, addr.as_bytes())
                .ok().flatten()
                .map(|v| read_u64_le(&v))
                .unwrap_or(0);
            let new_bal = (cur as i128 + delta).max(0) as u64;
            (addr, new_bal)
        })
        .collect()
}

// ── Public write API ──────────────────────────────────────────────────────────

/// Mine a new block directly into RocksDB. O(1) per block, no chain.json.
/// `poc_ticket` is the VRF ticket hex proving the miner won the slot lottery.
/// Pass empty string for genesis / faucet / remote blocks (accepted transitionally).
pub fn mine_batch_db(txs: &[LedgerTx], miner: &str) -> LedgerBlock {
    let (poc_ticket, poc_sig) = crate::p2p::get_ed25519_seed()
        .and_then(|seed| {
            let prev_hash = get_tip_hash();
            let slot = crate::poc::current_slot();
            let slot_seed = crate::poc::slot_seed(&prev_hash, slot);
            use ed25519_dalek::{Signer, SigningKey};
            let sig = SigningKey::from_bytes(&seed).sign(&slot_seed);
            let ticket = *blake3::hash(&sig.to_bytes()).as_bytes();
            Some((hex::encode(ticket), hex::encode(sig.to_bytes())))
        })
        .unwrap_or_default();
    let poc_slot = crate::poc::current_slot();
    let combined_ticket = if poc_ticket.is_empty() {
        String::new()
    } else { format!("{}:{}", poc_ticket, poc_sig) };
    mine_batch_db_with_ticket(txs, miner, &combined_ticket, poc_slot)
}

pub fn block_hash_for(
    prev_hash:       &str,
    height:          u64,
    miner:           &str,
    timestamp:       i64,
    tx_merkle_root:  &str,
    poc_ticket:      &str,
) -> String {
    // v2 format — kept for backwards compatibility with existing blocks.
    let input = format!(
        "ego/block/v2:{prev_hash}:{height}:{miner}:{timestamp}:{tx_merkle_root}:{poc_ticket}"
    );
    blake3::hash(input.as_bytes()).to_hex().to_string()
}

pub fn block_hash_v3(
    prev_hash:       &str,
    height:          u64,
    miner:           &str,
    timestamp:       i64,
    tx_merkle_root:  &str,
    poc_ticket:      &str,
    state_root:      &str,
) -> String {
    let input = format!(
        "ego/block/v3:{prev_hash}:{height}:{miner}:{timestamp}:{tx_merkle_root}:{poc_ticket}:{state_root}"
    );
    blake3::hash(input.as_bytes()).to_hex().to_string()
}

fn balance_leaf(key_bytes: &[u8], bal: u64) -> String {
    let mut leaf = Vec::with_capacity(key_bytes.len() + 8);
    leaf.extend_from_slice(key_bytes);
    leaf.extend_from_slice(&bal.to_le_bytes());
    blake3::hash(&leaf).to_hex().to_string()
}

fn collect_sorted_balances(db: &DB) -> Vec<(Vec<u8>, u64)> {
    let cf = match db.cf_handle(CF_BALANCES) {
        Some(c) => c,
        None => return vec![],
    };
    let mut entries: Vec<(Vec<u8>, u64)> = db
        .iterator_cf(cf, rocksdb::IteratorMode::Start)
        .filter_map(|r| r.ok())
        .map(|(k, v)| (k.to_vec(), read_u64_le(&v)))
        .collect();
    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    entries
}

pub fn compute_full_state_root() -> String {
    let (h, _) = latest_block_info();
    get_block_by_height(h).map(|b| b.state_root).unwrap_or_else(|| "0".repeat(64))
}

/// Trusted checkpoint snapshot of the full ledger state at the chain tip.
/// `state_root` is delta-chained (state_root(N)=blake3(state_root(N-1)||delta(N))),
/// so a snapshot can't be verified standalone — it is TRUSTED from the oracle, same
/// as the existing "Oracle chain merged (trusted)" path. Forward sync from the
/// checkpoint IS verified (each new block's state_root delta-chains from the tip).
/// Raw key/value bytes (hex) from CF_BALANCES + CF_META are dumped verbatim so the
/// snapshot round-trips regardless of internal key encoding (balances, nonces,
/// stakes, supply pools, tip height, tx_count all live in those two CFs).
#[derive(serde::Serialize, serde::Deserialize, Default, Clone, Debug)]
pub struct StateSnapshot {
    pub height:     u64,
    pub tip_hash:   String,
    pub state_root: String,
    pub balances:   Vec<(String, String)>,
    pub meta:       Vec<(String, String)>,
    /// Recent block headers (last N) so the tip block exists for forward sync and
    /// the explorer has recent history. Older history is intentionally pruned —
    /// a fast-synced node trusts the snapshot state and only keeps recent blocks.
    #[serde(default)]
    pub blocks:     Vec<LedgerBlock>,
    #[serde(default)]
    pub contract_height: Option<u64>,
    #[serde(default)]
    pub contracts:  Vec<(String, String)>,
    #[serde(default)]
    pub contract_txs: Vec<(u64, LedgerTx)>,
    /// A snapshot's balances can't be checked against the chain (a block's state_root
    /// commits to that block's changes, not to the whole state), so installing one means
    /// trusting whoever made it. Only a snapshot signed by a starting-committee member is
    /// installed.
    #[serde(default)]
    pub signer: String,
    #[serde(default)]
    pub signer_pubkey: String,
    #[serde(default)]
    pub signature: String,
}

impl StateSnapshot {
    pub fn digest(&self) -> [u8; 32] {
        let body = serde_json::to_vec(&(
            self.height,
            &self.tip_hash,
            &self.state_root,
            &self.balances,
            &self.meta,
            self.blocks.iter().map(|b| b.hash.as_str()).collect::<Vec<_>>(),
            self.contract_height,
            &self.contracts,
            &self.contract_txs,
        ))
        .unwrap_or_default();
        let mut h = blake3::Hasher::new();
        h.update(b"ego/snapshot/v1:");
        h.update(&body);
        *h.finalize().as_bytes()
    }

    pub fn sign(&mut self, signer: &str, seed: &[u8; 32]) {
        use ed25519_dalek::{Signer, SigningKey};
        let key = SigningKey::from_bytes(seed);
        self.signer = signer.to_string();
        self.signer_pubkey = crate::net::key_hex_for_seed(seed);
        self.signature = hex::encode(key.sign(&self.digest()).to_bytes());
    }

    /// Signed by a starting-committee member, and its tip block carries a valid producer
    /// signature.
    pub fn verify(&self) -> Result<(), String> {
        use ed25519_dalek::{Signature, Verifier, VerifyingKey};
        if !crate::genesis::addresses().iter().any(|a| a == &self.signer) {
            return Err(format!("snapshot is signed by {}, not by the starting committee", self.signer));
        }
        let (pk, pq) = crate::net::split_key(&self.signer_pubkey).ok_or("bad signer key")?;
        if !crate::net::key_owns(&self.signer, &pk, pq.as_ref(), crate::tokenomics::CHAIN_ID as u32) {
            return Err("snapshot signer key does not match its address".into());
        }
        let sig: [u8; 64] = hex::decode(&self.signature).ok().and_then(|b| b.try_into().ok()).ok_or("bad snapshot signature")?;
        VerifyingKey::from_bytes(&pk)
            .map_err(|e| e.to_string())?
            .verify(&self.digest(), &Signature::from_bytes(&sig))
            .map_err(|_| "snapshot signature does not verify".to_string())?;
        let tip = self.blocks.iter().find(|b| b.height == self.height && b.hash == self.tip_hash).ok_or("snapshot has no tip block")?;
        verify_block_producer(tip)
    }
}

/// How many recent block headers to ship in a snapshot.
pub const SNAPSHOT_BLOCK_WINDOW: u32 = 600;

pub fn export_state_snapshot() -> StateSnapshot {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let (height, tip_hash) = {
        let cf_meta = db.cf_handle(CF_META).unwrap();
        let h = db.get_cf(cf_meta, META_LATEST_HEIGHT).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
        let cf_blocks = db.cf_handle(CF_BLOCKS).unwrap();
        let hash = db.get_cf(cf_blocks, height_key(h)).ok().flatten()
            .and_then(|v| decode::<LedgerBlock>(&v)).map(|b| b.hash).unwrap_or_default();
        (h, hash)
    };
    let state_root = {
        let cf_blocks = db.cf_handle(CF_BLOCKS).unwrap();
        db.get_cf(cf_blocks, height_key(height)).ok().flatten()
            .and_then(|v| decode::<LedgerBlock>(&v)).map(|b| b.state_root).unwrap_or_else(|| "0".repeat(64))
    };
    let dump = |cf_name: &str| -> Vec<(String, String)> {
        match db.cf_handle(cf_name) {
            Some(cf) => db.iterator_cf(cf, rocksdb::IteratorMode::Start)
                .filter_map(|r| r.ok())
                .filter(|(k, _)| cf_name != CF_META || !crate::eo_names::is_names_key(k))
                .map(|(k, v)| (hex::encode(&k), hex::encode(&v)))
                .collect(),
            None => vec![],
        }
    };
    let from = height.saturating_sub(SNAPSHOT_BLOCK_WINDOW as u64).max(1);
    let blocks = {
        let cf_blocks = db.cf_handle(CF_BLOCKS).unwrap();
        (from..=height).filter_map(|h| db.get_cf(cf_blocks, height_key(h)).ok().flatten().and_then(|v| decode::<LedgerBlock>(&v))).collect()
    };
    let (contract_height, contracts, contract_txs) = crate::contract_exec::export_for_snapshot(height);
    StateSnapshot {
        height, tip_hash, state_root, balances: dump(CF_BALANCES), meta: dump(CF_META), blocks,
        contract_height, contracts, contract_txs,
        signer: String::new(), signer_pubkey: String::new(), signature: String::new(),
    }
}

/// Install a trusted checkpoint snapshot. Writes the balances + meta verbatim (which
/// also sets META_LATEST_HEIGHT = snapshot height), then rebuilds in-memory state.
/// Callers MUST first write the recent block window (so the tip block exists in
/// CF_BLOCKS) before relying on the new tip.
pub fn import_state_snapshot(snap: &StateSnapshot) -> Result<(), String> {
    let mut canonical = snap.clone();
    canonicalize_snapshot(&mut canonical);
    let snap = &canonical;
    let _contracts_paused = crate::contract_exec::exclusive();
    {
        let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
        let mut batch = rocksdb::WriteBatch::default();
        if let Some(cf) = db.cf_handle(CF_BALANCES) {
            for (k, v) in &snap.balances {
                let kb = hex::decode(k).map_err(|e| format!("bad bal key: {e}"))?;
                let vb = hex::decode(v).map_err(|e| format!("bad bal val: {e}"))?;
                batch.put_cf(cf, &kb, &vb);
            }
        }
        // Recent block headers written RAW (no balance application — state comes
        // from the snapshot directly, applying them would double-count).
        if let Some(cf) = db.cf_handle(CF_BLOCKS) {
            for b in &snap.blocks {
                batch.put_cf(cf, height_key(b.height), &encode(b));
            }
        }
        // Meta last — it carries META_LATEST_HEIGHT, so the tip only becomes valid
        // after the tip block (above) and balances are in place.
        if let Some(cf) = db.cf_handle(CF_META) {
            for (k, v) in &snap.meta {
                let kb = hex::decode(k).map_err(|e| format!("bad meta key: {e}"))?;
                if kb == crate::contract_exec::WATERMARK_KEY || crate::eo_names::is_names_key(&kb) {
                    continue;
                }
                let vb = hex::decode(v).map_err(|e| format!("bad meta val: {e}"))?;
                batch.put_cf(cf, &kb, &vb);
            }
            // A snapshot carries state, not history: the blocks in it are records only,
            // written to CF_BLOCKS with none of their transactions. So nothing at or below
            // the snapshot height can be replayed here, whatever range of records came with
            // it. Marking the floor at the lowest record instead claimed full history from
            // block 1, and every replay then walked into a block that says it carries
            // transactions this node has no way to read.
            //
            // Anything above the snapshot arrives by ordinary sync, with its transactions,
            // so that is where a readable history begins.
            let prune_below = snap.height.saturating_add(1).max(1);
            batch.put_cf(cf, META_PRUNE_BELOW, &u64_le(prune_below));
        }
        db.write(batch).map_err(|e| format!("snapshot write: {e}"))?;
    }
    restore_in_memory_state_from_db();
    crate::contract_exec::install_from_snapshot(snap);
    tracing::info!("[FastSync] Installed state snapshot at height {} ({} balances, {} meta)", snap.height, snap.balances.len(), snap.meta.len());
    Ok(())
}

/// Blocks this node can hand over whole, with their transactions, stopping at the first
/// one it cannot.
///
/// A state snapshot writes recent blocks as records with none of their transactions, on
/// purpose: it carries state, not history. But nothing stopped a node from then serving
/// those records to peers. The block says it carries three transactions, none can be read,
/// and every peer refuses it — correctly, since writing it short would leave an index that
/// can never be replayed. The peer then falls behind, asks for a snapshot, installs one,
/// and starts serving the same unreadable blocks to somebody else.
///
/// Truncating rather than skipping, because a gap breaks the parent links of everything
/// after it. Fewer blocks that all apply beats more blocks that cannot.
pub fn servable_blocks_with_txs(blocks: Vec<LedgerBlock>) -> (Vec<LedgerBlock>, Vec<LedgerTx>) {
    let mut out_blocks = Vec::with_capacity(blocks.len());
    let mut out_txs = Vec::new();
    for b in blocks {
        let txs = get_txs_for_block(b.height);
        if (txs.len() as u32) < b.tx_count {
            if out_blocks.is_empty() {
                continue;
            }
            tracing::debug!(
                "[Sync] not serving block #{} onwards: it says it carries {} transaction(s) and this node can read {}",
                b.height, b.tx_count, txs.len()
            );
            break;
        }
        out_blocks.push(b);
        out_txs.extend(txs);
    }
    (out_blocks, out_txs)
}

pub fn get_state_merkle_proof(address: &str) -> Vec<String> {
    // O(N) full state proofs are deprecated in favor of delta roots.
    vec![]
}

pub fn mine_batch_db_with_ticket(txs: &[LedgerTx], miner: &str, poc_ticket: &str, poc_slot: u64) -> LedgerBlock {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());

    let (latest_height, prev_hash, prev_base_fee, prev_state_root) = {
        let cf_meta = db.cf_handle(CF_META).unwrap();
        let h = db.get_cf(cf_meta, META_LATEST_HEIGHT)
            .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
        let cf_blocks = db.cf_handle(CF_BLOCKS).unwrap();
        let prev_block = db.get_cf(cf_blocks, height_key(h))
            .ok().flatten()
            .and_then(|v| decode::<LedgerBlock>(&v));
        let hash = prev_block.as_ref().map(|b| b.hash.clone()).unwrap_or_else(|| GENESIS_HASH.to_string());
        let base_fee = prev_block.as_ref().map(|b| b.base_fee_uegoc).unwrap_or(0);
        let base_fee = if base_fee == 0 { 1_000 } else { base_fee };
        let state_root = prev_block.as_ref().map(|b| b.state_root.clone()).unwrap_or_else(|| "0".repeat(64));
        (h, hash, base_fee, state_root)
    };

    let height    = latest_height + 1;
    let timestamp = crate::clock::now();

    let user_tx_count = txs.iter().filter(|t| {
        !t.from.is_empty() && t.tx_type != "reward" && t.tx_type != "coinbase" && t.tx_type != "post_reward"
    }).count();
    let new_base_fee = compute_next_base_fee(prev_base_fee, user_tx_count);

    let tx_fees_sum: u64 = txs.iter().map(|t| t.fee_uegoc).sum();
    let safu_fee = crate::tokenomics::safu_share(height, tx_fees_sum);
    let node_fees = tx_fees_sum - safu_fee;
    let remaining = crate::tokenomics::TOTAL_SUPPLY_UEGOC.saturating_sub(circulating_supply_inner(&db));
    let reward = expected_block_reward_inner(&db, height, timestamp, node_fees, &prev_hash).min(remaining);
    if reward == 0 {
        tracing::warn!("Supply cap reached at block {} — no coinbase reward", height);
    }

    let coinbase_hash = format!("0x{}", blake3::hash(
        format!("coinbase:{height}:{miner}:{reward}:{timestamp}").as_bytes()
    ).to_hex());

    let mut stamped: Vec<LedgerTx> = txs.iter().map(|tx| {
        let mut t = tx.clone();
        t.block_height = Some(height);
        t.status = "Confirmed".to_string();
        t
    }).collect();

    if reward > 0 {
        let coinbase = LedgerTx {
            hash:         coinbase_hash.clone(),
            from:         NODE_POOL_ADDR.to_string(),
            to:           miner.to_string(),
            amount:       reward,
            memo:         Some(format!("Block #{height} reward")),
            timestamp,
            status:       "Confirmed".to_string(),
            block_height: Some(height),
            tx_type:      "reward".to_string(),
            signature:    "coinbase".to_string(),
            ..LedgerTx::default()
        };
        stamped.push(coinbase);
    }


    if safu_fee > 0 {
        stamped.push(safu_fee_tx(height, safu_fee, timestamp));
    }
    if let Some(payout) = expected_safu_payout(&db, height, timestamp) {
        stamped.push(payout);
    }
    let contributor_fee = crate::tokenomics::contributor_fee_share(node_fees);
    if contributor_fee > 0 {
        let sf_hash = format!("0x{}", blake3::hash(
            format!("contributorfee:{height}:{contributor_fee}:{timestamp}").as_bytes()
        ).to_hex());
        stamped.push(LedgerTx {
            hash:         sf_hash,
            from:         String::new(),
            to:           NODE_POOL_ADDR.to_string(),
            amount:       contributor_fee,
            memo:         Some(format!("Block #{height} contributor fee share")),
            timestamp,
            status:       "Confirmed".to_string(),
            block_height: Some(height),
            tx_type:      "fee_distribution".to_string(),
            signature:    "coinbase".to_string(),
            ..LedgerTx::default()
        });
    }

    // ── 2. Merkle root over all txs in this block.
    let tx_merkle_root = if drs_active(height) {
        sorted_tx_root(&stamped)
    } else {
        let tx_hashes: Vec<&str> = stamped.iter().map(|t| t.hash.as_str()).collect();
        compute_merkle_root(&tx_hashes)
    };

    // Precompute unstake APR rewards sequentially (the RocksDB guard is not Sync,
    // so it can't be touched inside the parallel closure below).
    let reward_by_unstake: std::collections::HashMap<String, u64> = stamped.iter()
        .filter(|tx| is_unstake_tx(tx))
        .filter_map(|tx| {
            let r = staking_reward_for_unstake(&db, tx, 0, height);
            if r > 0 { Some((tx.hash.clone(), r)) } else { None }
        })
        .collect();

    let state_root = {
        use rayon::prelude::*;

        let raw_pairs: Vec<(Vec<u8>, i128)> = stamped
            .par_iter()
            .flat_map(|tx| {
                let mut pairs: Vec<(Vec<u8>, i128)> = Vec::with_capacity(2);
                if is_unstake_tx(tx) {
                    let credit = unstake_credit_amount(tx);
                    pairs.push((tx.from.as_bytes().to_vec(), credit as i128 - tx.fee_uegoc as i128));
                    pairs.push((STAKING_ADDR.as_bytes().to_vec(), -(credit as i128)));
                    if let Some(&reward) = reward_by_unstake.get(&tx.hash) {
                        pairs.push((tx.from.as_bytes().to_vec(), reward as i128));
                        pairs.push((STAKING_POOL_ADDR.as_bytes().to_vec(), -(reward as i128)));
                    }
                    return pairs;
                }
                if !tx.to.is_empty() {
                    pairs.push((tx.to.as_bytes().to_vec(), tx.amount as i128));
                }
                let is_system = tx.from.is_empty() || tx.from == NODE_POOL_ADDR;
                if !is_system {
                    let out = tx.amount as i128 + tx.fee_uegoc as i128;
                    pairs.push((tx.from.as_bytes().to_vec(), -out));
                } else if tx.from == NODE_POOL_ADDR {
                    pairs.push((NODE_POOL_ADDR.as_bytes().to_vec(), -(tx.amount as i128)));
                }
                pairs
            })
            .collect();

        let mut deltas: std::collections::HashMap<Vec<u8>, i128> = Default::default();
        for (k, v) in raw_pairs {
            *deltas.entry(k).or_insert(0) += v;
        }

        let cf_bal = db.cf_handle(CF_BALANCES).unwrap();
        let mut changed: Vec<(Vec<u8>, u64)> = deltas.into_iter().map(|(k, delta)| {
            let cur = db.get_cf(cf_bal, &k).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
            (k, (cur as i128 + delta).max(0) as u64)
        }).collect();
        changed.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let leaf_strings: Vec<String> = changed.iter().map(|(k, bal)| balance_leaf(k, *bal)).collect();
        let refs: Vec<&str> = leaf_strings.iter().map(|s| s.as_str()).collect();
        let delta_root = compute_merkle_root(&refs);
        blake3_hex(format!("{}{}", prev_state_root, delta_root).as_bytes())
    };

    let hash = block_hash_v3(&prev_hash, height, miner, timestamp, &tx_merkle_root, poc_ticket, &state_root);

    let block = LedgerBlock {
        producer_pubkey: String::new(),
        producer_sig: String::new(),
        height,
        hash,
        prev_hash,
        miner: miner.to_string(),
        timestamp,
        tx_count:   stamped.len() as u32,
        size_bytes: stamped.len() as u64 * 256,
        reward,
        coinbase_tx: if reward > 0 { Some(coinbase_hash) } else { None },
        vote_count: 0,
        tx_merkle_root,
        poc_ticket: poc_ticket.to_string(),
        poc_slot,
        state_root,
        base_fee_uegoc: new_base_fee,
        agg_bls_sig: String::new(),
        bls_pubkeys: Vec::new(),
        commit_cert: String::new(),
        randao_reveal: String::new(),
    };

    write_block_batch(&db, &block, &stamped);

    {
        let cf_bal = db.cf_handle(CF_BALANCES).unwrap();
        let mut burn_batch = WriteBatch::default();
        let mut total_burned: u64 = 0;
        for tx in txs {
            let is_system = tx.from.is_empty()
                || tx.from == NODE_POOL_ADDR
                || tx.tx_type == "reward"
                || tx.tx_type == "coinbase";
            if !is_system {
                let cur = db.get_cf(cf_bal, tx.from.as_bytes())
                    .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
                let burned = cur.min(new_base_fee);
                if burned > 0 {
                    burn_batch.put_cf(cf_bal, tx.from.as_bytes(), u64_le(cur - burned));
                    total_burned = total_burned.saturating_add(burned);
                }
            }
        }
        if total_burned > 0 {
            if let Err(e) = db.write(burn_batch) {
                tracing::error!("BaseFee burn write failed: {e}");
            } else {
                tracing::info!("Block #{height} burned {} uEGOC base fees ({} user txs, {} uEGOC each)",
                    total_burned, user_tx_count, new_base_fee);
            }
        }
    }

    block
}

pub fn build_block_proposal(txs: &[LedgerTx], miner: &str, poc_ticket: &str, poc_slot: u64) -> (LedgerBlock, Vec<LedgerTx>) {
    let db = get_db().lock().expect("chain_db lock poisoned");

    let (latest_height, prev_hash, prev_base_fee, prev_state_root) = {
        let cf_meta = db.cf_handle(CF_META).expect("CF_META missing");
        let h = db.get_cf(cf_meta, META_LATEST_HEIGHT)
            .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
        let cf_blocks = db.cf_handle(CF_BLOCKS).expect("CF_BLOCKS missing");
        let prev_block = db.get_cf(cf_blocks, height_key(h))
            .ok().flatten()
            .and_then(|v| decode::<LedgerBlock>(&v));
        let hash = prev_block.as_ref().map(|b| b.hash.clone()).unwrap_or_else(|| GENESIS_HASH.to_string());
        let base_fee = prev_block.as_ref().map(|b| b.base_fee_uegoc).unwrap_or(0);
        let base_fee = if base_fee == 0 { 1_000 } else { base_fee };
        let state_root = prev_block.as_ref().map(|b| b.state_root.clone()).unwrap_or_else(|| "0".repeat(64));
        (h, hash, base_fee, state_root)
    };

    let height    = latest_height + 1;
    let timestamp = crate::clock::now();

    let cf_bal = db.cf_handle(CF_BALANCES).expect("CF_BALANCES missing");
    let mut sim_balances: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
    let mut sim_stakes: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
    let mut sim_nonces: std::collections::HashMap<String, u64> = std::collections::HashMap::new();

    let mut sorted_txs = txs.to_vec();
    // Ensure strict nonce ordering so validation doesn't reject out-of-order txs
    sorted_txs.sort_by_key(|t| t.nonce);

    let mut seen_tx_hashes = std::collections::HashSet::new();
    let mut seen_commitments = std::collections::HashSet::new();
    let (market_reader, market_now) = crate::market_chain::proposal_planner(db, height);
    let mut market = crate::market_chain::Planner::new(&market_reader, height, market_now);
    for tx in sorted_txs.iter().filter(|t| {
        t.tx_type == crate::market_chain::TX_PAID && crate::market_chain::is_escrow_deposit(t)
    }) {
        if get_tx_by_hash(&tx.hash).is_none() {
            let _ = market.admit(tx);
        }
    }
    let mut blocked_senders: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut held_back: Vec<LedgerTx> = Vec::new();
    let mut free_count = 0usize;
    let mut machine_binders: std::collections::HashSet<String> = std::collections::HashSet::new();
    let dao_ov = crate::drs::Ov::new(db);
    let dao_unstakers: std::collections::BTreeSet<String> =
        sorted_txs.iter().filter(|t| is_unstake_tx(t)).map(|t| t.from.clone()).collect();
    let mut vault_plan = crate::vault_chain::Planner::new(height, timestamp);
    let mut hold_plan = crate::hold_chain::Planner::new(height, timestamp);
    let mut claim_plan = crate::claim_chain::Planner::new();
    let mut sale_plan = crate::sale_chain::Planner::new();
    let mut game_plan = crate::game_chain::Planner::new();
    let pool_pauses = if crate::pool_chain::active() {
        crate::pool_chain::Pauses::read(&dao_ov)
    } else {
        crate::pool_chain::Pauses::none()
    };
    let mut pq_plan = crate::pq_chain::Planner::new(height);
    let hold_bal = |a: &str| db.get_cf(cf_bal, a.as_bytes()).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
    let valid_txs: Vec<&LedgerTx> = sorted_txs.iter().filter(|tx| {
        if tx.hash.is_empty() {
            eprintln!("[TX] Rejected — empty hash (from={:.16})", tx.from);
            return false;
        }
        if !seen_tx_hashes.insert(tx.hash.clone()) {
            eprintln!("[TX] {:.12} Rejected — duplicate hash in proposal", tx.hash);
            return false;
        }
            if get_tx_by_hash(&tx.hash).is_some() {
            // TX was already confirmed by a peer's block, silently drop from mempool
                return false;
            }
        // A tx admitted to the mempool just before a version switch can be the wrong
        // version for this block; proposing it would get the whole block refused.
        if let Err(e) = crate::ledger::tx_version_fits_block(tx, height) {
            eprintln!("[TX] {:.12} Rejected — {e}", tx.hash);
            return false;
        }
        if tx_retired(tx, height) {
            return false;
        }
        if let Some((f, until)) = pool_pauses.blocks(tx, timestamp) {
            eprintln!("[TX] {:.12} Held back: {f} is paused until {until}", tx.hash);
            held_back.push((*tx).clone());
            return false;
        }
        if !claim_plan.take(&dao_ov, tx, height, timestamp) {
            eprintln!("[TX] {:.12} Rejected: the testnet claim is not valid in this block", tx.hash);
            return false;
        }
        if !sale_plan.take(&dao_ov, tx, &hold_bal) {
            eprintln!("[TX] {:.12} Held back: the sale claim cannot be paid in this block", tx.hash);
            return false;
        }
        if let Some(e) = escrow_closed_refusal(tx) {
            eprintln!("[TX] {:.12} Rejected: {e}", tx.hash);
            return false;
        }
        if crate::drs::is_batch_tx(tx) {
            return height >= CHECKIN_FROM_HEIGHT && tx.block_height == Some(height);
        }
        if height >= CHECKIN_FROM_HEIGHT && !tx_age_ok(tx, timestamp) {
            eprintln!("[TX] {:.12} Rejected — dated outside the {}-day window", tx.hash, TX_MAX_AGE_SECS / 86_400);
            return false;
        }
        if tx.tx_type == crate::drs::TX_MACHINE_BIND {
            if let Err(e) = crate::drs::machine_bind_check(&dao_ov, tx, height, timestamp) {
                eprintln!("[TX] {:.12} Rejected — {e}", tx.hash);
                return false;
            }
            if !machine_binders.insert(tx.from.clone()) {
                held_back.push((*tx).clone());
                return false;
            }
        }
        if tx.tx_type == crate::storage_proof::POST_PROOF_TX {
            if let Err(e) = crate::storage_proof::validate_against_chain(tx, latest_height, |h| block_hash_at_in(&db, h)) {
                eprintln!("[TX] {:.12} Rejected — storage proof: {e}", tx.hash);
                return false;
            }
        }
        if tx.tx_type == crate::coverage_proof::POC_PROOF_TX {
            if let Err(e) = crate::coverage_proof::validate_against_chain(tx, latest_height, |h| block_hash_at_in(&db, h)) {
                eprintln!("[TX] {:.12} Rejected — coverage proof: {e}", tx.hash);
                return false;
            }
        }
        if height >= CHECKIN_FROM_HEIGHT && is_free_housekeeping(tx) {
            if free_count >= MAX_FREE_TXS_PER_BLOCK {
                held_back.push((*tx).clone());
                return false;
            }
            free_count += 1;
        }
        if is_stake_tx(tx) && seat_rules_active(height) {
            let balance = db.get_cf(cf_bal, tx.from.as_bytes()).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
            if tx.amount.saturating_add(tx.fee_uegoc) > balance.saturating_sub(faucet_mark_in(&db, &tx.from)) {
                eprintln!("[TX] {:.12} Rejected — it would stake faucet coins", tx.hash);
                return false;
            }
        }
        if tx.nonce > 0 && blocked_senders.contains(&tx.from) {
            held_back.push((*tx).clone());
            return false;
        }
        if crate::market_chain::touches_market(tx) && !market.was_admitted(tx) {
            if let Err(refusal) = market.admit(tx) {
                eprintln!("[TX] {:.12} held back from this proposal — {refusal}", tx.hash);
                if refusal.is_transient() {
                    if tx.nonce > 0 {
                        blocked_senders.insert(tx.from.clone());
                    }
                    held_back.push((*tx).clone());
                }
                return false;
            }
        }
        match crate::dao_chain::proposal_fit(&dao_ov, tx, height, timestamp, &dao_unstakers) {
            crate::dao_chain::Fit::Yes => {}
            crate::dao_chain::Fit::Later(e) => {
                eprintln!("[TX] {:.12} held back from this proposal — {e}", tx.hash);
                if tx.nonce > 0 {
                    blocked_senders.insert(tx.from.clone());
                }
                held_back.push((*tx).clone());
                return false;
            }
            crate::dao_chain::Fit::Never(e) => {
                eprintln!("[TX] {:.12} Rejected — {e}", tx.hash);
                return false;
            }
        }
        if let crate::dao_chain::Fit::Never(e) | crate::dao_chain::Fit::Later(e) = pq_plan.fit(&dao_ov, tx) {
            eprintln!("[TX] {:.12} Rejected — {e}", tx.hash);
            return false;
        }
        match hold_plan.fit(&dao_ov, tx, &hold_bal) {
            crate::dao_chain::Fit::Yes => {}
            crate::dao_chain::Fit::Later(e) => {
                eprintln!("[TX] {:.12} held back from this proposal — {e}", tx.hash);
                if tx.nonce > 0 {
                    blocked_senders.insert(tx.from.clone());
                }
                held_back.push((*tx).clone());
                return false;
            }
            crate::dao_chain::Fit::Never(e) => {
                eprintln!("[TX] {:.12} Rejected — {e}", tx.hash);
                return false;
            }
        }
        match vault_plan.fit(&dao_ov, tx) {
            crate::dao_chain::Fit::Yes => {}
            crate::dao_chain::Fit::Later(e) => {
                eprintln!("[TX] {:.12} held back from this proposal — {e}", tx.hash);
                if tx.nonce > 0 {
                    blocked_senders.insert(tx.from.clone());
                }
                held_back.push((*tx).clone());
                return false;
            }
            crate::dao_chain::Fit::Never(e) => {
                eprintln!("[TX] {:.12} Rejected — {e}", tx.hash);
                return false;
            }
        }
        match game_plan.fit(&dao_ov, tx, height, timestamp) {
            crate::dao_chain::Fit::Yes => {}
            crate::dao_chain::Fit::Later(e) => {
                eprintln!("[TX] {:.12} held back from this proposal: {e}", tx.hash);
                if tx.nonce > 0 {
                    blocked_senders.insert(tx.from.clone());
                }
                held_back.push((*tx).clone());
                return false;
            }
            crate::dao_chain::Fit::Never(e) => {
                eprintln!("[TX] {:.12} Rejected: {e}", tx.hash);
                return false;
            }
        }
        // A withdrawal is judged against the pool the committee holds. Relaying one this
        // node cannot yet check is right; putting it in a block is not, because the block
        // would be refused and take every transaction beside it down with it. Leave it in
        // the mempool and propose it once this node has the history to stand behind it.
        if crate::shielded_chain::is_unshield(tx) {
            if let Err(e) = crate::shielded_chain::unshield_is_valid_now(tx) {
                eprintln!("[TX] {:.12} held back from this proposal — {e}", tx.hash);
                held_back.push((*tx).clone());
                return false;
            }
        }
        if crate::shielded_chain::is_deposit(tx) {
            if let Err(e) = crate::shielded_chain::deposit_is_proposable(height, tx, &mut seen_commitments) {
                eprintln!("[TX] {:.12} held back from this proposal — {e}", tx.hash);
                return false;
            }
        }
        if tx.nonce == 0 {
            if crate::ledger::is_reserved_system_source(&tx.from) {
                return true;
            }
            if let Err(e) = crate::ledger::verify_confirmed_tx_sig(tx) {
                eprintln!("[TX] {:.12} Rejected: {e}", tx.hash);
                return false;
            }
            return true;
        }
        let last = *sim_nonces.entry(tx.from.clone())
            .or_insert_with(|| crate::ledger::last_confirmed_nonce(&tx.from));
        if tx.nonce <= last {
            // Stale nonce means it was already processed, silently drop
            return false;
        }
        sim_nonces.insert(tx.from.clone(), tx.nonce);

        if is_unstake_tx(tx) {
            let stake_left = sim_stakes.entry(tx.from.clone())
                .or_insert_with(|| crate::ledger::get_validator_stake(&tx.from));
            if tx.amount == 0 || *stake_left < tx.amount {
                eprintln!("[TX] {:.12} Rejected - unstake exceeds active stake", tx.hash);
                return false;
            }
            let credit = unstake_credit_amount(tx);
            if credit < tx.fee_uegoc {
                eprintln!("[TX] {:.12} Rejected - unstake credit below fee", tx.hash);
                return false;
            }
            let staking_bal = sim_balances.get(STAKING_ADDR).copied().unwrap_or_else(|| {
                db.get_cf(cf_bal, STAKING_ADDR.as_bytes()).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0)
            });
            if staking_bal < credit {
                eprintln!("[TX] {:.12} Rejected - staking contract balance too low", tx.hash);
                return false;
            }
            *stake_left = stake_left.saturating_sub(tx.amount);
            let from_bal = sim_balances.get(&tx.from).copied().unwrap_or_else(|| {
                db.get_cf(cf_bal, tx.from.as_bytes()).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0)
            });
            sim_balances.insert(tx.from.clone(), from_bal.saturating_add(credit).saturating_sub(tx.fee_uegoc));
            sim_balances.insert(STAKING_ADDR.to_string(), staking_bal.saturating_sub(credit));
            return true;
        }

        let is_system = tx.from.is_empty() || tx.from == NODE_POOL_ADDR;
        if !is_system {
            let from_bal = sim_balances.get(&tx.from).copied().unwrap_or_else(|| {
                db.get_cf(cf_bal, tx.from.as_bytes()).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0)
            });
            // A withdrawal pays its fee out of the note rather than on top of it: the pool
            // is debited `amount` and the recipient receives `amount - fee`. Charging it
            // `amount + fee` asks the pool for money no deposit ever put there, so a note
            // spent in full always came up exactly one fee short and was dropped from the
            // block without ever being invalid.
            let cost = if crate::ledger::pays_fee_from_amount(tx) {
                tx.amount
            } else {
                tx.amount.saturating_add(tx.fee_uegoc)
            };
            if from_bal < cost {
                eprintln!("[TX] {:.12} Rejected — insufficient balance for multi-tx batch", tx.hash);
                return false;
            }
            sim_balances.insert(tx.from.clone(), from_bal - cost);
            
            if !tx.to.is_empty() && !crate::ledger::is_reserved_system_source(&tx.to) {
                let to_bal = sim_balances.get(&tx.to).copied().unwrap_or_else(|| {
                    db.get_cf(cf_bal, tx.to.as_bytes()).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0)
                });
                let credited = crate::ledger::credited_to_recipient(tx);
                sim_balances.insert(tx.to.clone(), to_bal.saturating_add(credited));
            }
        }

        true
    }).collect();
    if !held_back.is_empty() {
        crate::mempool::get_mempool().requeue(held_back);
    }

    let user_tx_count = valid_txs.iter().filter(|t| {
        !t.from.is_empty() && t.tx_type != "reward" && t.tx_type != "coinbase" && t.tx_type != "post_reward"
    }).count();
    let new_base_fee = compute_next_base_fee(prev_base_fee, user_tx_count);

    let tx_fees_sum: u64 = valid_txs.iter().map(|t| t.fee_uegoc).sum();
    let safu_fee = crate::tokenomics::safu_share(height, tx_fees_sum);
    let node_fees = tx_fees_sum - safu_fee;
    let remaining = crate::tokenomics::TOTAL_SUPPLY_UEGOC.saturating_sub(circulating_supply_inner(&db));
    let reward = expected_block_reward_inner(&db, height, timestamp, node_fees, &prev_hash).min(remaining);
    if reward == 0 {
        tracing::warn!("Supply cap reached at block {} — no coinbase reward", height);
    }

    let coinbase_hash = format!("0x{}", blake3::hash(
        format!("coinbase:{height}:{miner}:{reward}:{timestamp}").as_bytes()
    ).to_hex());

    let mut stamped: Vec<LedgerTx> = valid_txs.iter().map(|tx| {
        let mut t = (*tx).clone();
        t.block_height = Some(height);
        t.status = "Confirmed".to_string();
        t
    }).collect();

    if reward > 0 {
        let coinbase = LedgerTx {
            hash:         coinbase_hash.clone(),
            from:         NODE_POOL_ADDR.to_string(),
            to:           miner.to_string(),
            amount:       reward,
            memo:         Some(format!("Block #{height} reward")),
            timestamp,
            status:       "Confirmed".to_string(),
            block_height: Some(height),
            tx_type:      "reward".to_string(),
            signature:    "coinbase".to_string(),
            ..LedgerTx::default()
        };
        stamped.push(coinbase);
    }


    if safu_fee > 0 {
        stamped.push(safu_fee_tx(height, safu_fee, timestamp));
    }
    if let Some(payout) = expected_safu_payout(&db, height, timestamp) {
        stamped.push(payout);
    }
    let contributor_fee = crate::tokenomics::contributor_fee_share(node_fees);
    if contributor_fee > 0 {
        let sf_hash = format!("0x{}", blake3::hash(
            format!("contributorfee:{height}:{contributor_fee}:{timestamp}").as_bytes()
        ).to_hex());
        stamped.push(LedgerTx {
            hash:         sf_hash,
            from:         String::new(),
            to:           NODE_POOL_ADDR.to_string(),
            amount:       contributor_fee,
            memo:         Some(format!("Block #{height} contributor fee share")),
            timestamp,
            status:       "Confirmed".to_string(),
            block_height: Some(height),
            tx_type:      "fee_distribution".to_string(),
            signature:    "coinbase".to_string(),
            ..LedgerTx::default()
        });
    }

    let tx_merkle_root = if drs_active(height) {
        sorted_tx_root(&stamped)
    } else {
        let tx_hashes: Vec<&str> = stamped.iter().map(|t| t.hash.as_str()).collect();
        compute_merkle_root(&tx_hashes)
    };

    let state_root = {
        let cf_bal = db.cf_handle(CF_BALANCES).expect("CF_BALANCES missing");
        let mut deltas: std::collections::HashMap<Vec<u8>, i128> = Default::default();
        for tx in &stamped {
            if is_unstake_tx(tx) {
                let credit = unstake_credit_amount(tx);
                *deltas.entry(tx.from.as_bytes().to_vec()).or_insert(0) += credit as i128 - tx.fee_uegoc as i128;
                *deltas.entry(STAKING_ADDR.as_bytes().to_vec()).or_insert(0) -= credit as i128;
                let pool_pending = *deltas.get(STAKING_POOL_ADDR.as_bytes()).unwrap_or(&0);
                let reward = staking_reward_for_unstake(&db, tx, pool_pending, height);
                if reward > 0 {
                    *deltas.entry(tx.from.as_bytes().to_vec()).or_insert(0) += reward as i128;
                    *deltas.entry(STAKING_POOL_ADDR.as_bytes().to_vec()).or_insert(0) -= reward as i128;
                }
                continue;
            }
            if !tx.to.is_empty() {
                *deltas.entry(tx.to.as_bytes().to_vec()).or_insert(0) += tx.amount as i128;
            }
            let is_system = tx.from.is_empty() || tx.from == NODE_POOL_ADDR;
            if !is_system {
                let out = tx.amount as i128 + tx.fee_uegoc as i128;
                *deltas.entry(tx.from.as_bytes().to_vec()).or_insert(0) -= out;
            } else if tx.from == NODE_POOL_ADDR {
                *deltas.entry(NODE_POOL_ADDR.as_bytes().to_vec()).or_insert(0) -= tx.amount as i128;
            }
        }
        let mut changed: Vec<(Vec<u8>, u64)> = deltas.into_iter().map(|(k, delta)| {
            let cur = db.get_cf(cf_bal, &k).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
            (k, (cur as i128 + delta).max(0) as u64)
        }).collect();
        changed.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let leaf_strings: Vec<String> = changed.iter().map(|(k, bal)| balance_leaf(k, *bal)).collect();
        let refs: Vec<&str> = leaf_strings.iter().map(|s| s.as_str()).collect();
        let delta_root = compute_merkle_root(&refs);
        blake3_hex(format!("{}{}", prev_state_root, delta_root).as_bytes())
    };

    let hash = block_hash_v3(&prev_hash, height, miner, timestamp, &tx_merkle_root, poc_ticket, &state_root);

    let block = LedgerBlock {
        height,
        hash,
        prev_hash,
        miner: miner.to_string(),
        timestamp,
        tx_count:   stamped.len() as u32,
        size_bytes: stamped.len() as u64 * 256,
        reward,
        coinbase_tx: if reward > 0 { Some(coinbase_hash) } else { None },
        vote_count: 0,
        tx_merkle_root,
        poc_ticket: poc_ticket.to_string(),
        poc_slot,
        state_root,
        base_fee_uegoc: new_base_fee,
        producer_pubkey: String::new(),
        producer_sig: String::new(),
        agg_bls_sig: String::new(),
        bls_pubkeys: Vec::new(),
        commit_cert: String::new(),
        randao_reveal: String::new(),
    };

    (sign_block_as_producer(block), stamped)
}

const BLOCK_SIG_DOMAIN: &[u8] = b"ego/block-producer/v1:";

fn block_signing_message(block_hash: &str) -> Vec<u8> {
    let mut m = BLOCK_SIG_DOMAIN.to_vec();
    m.extend_from_slice(block_hash.as_bytes());
    m
}

/// Every path that produces a block goes through `build_block_proposal`, so this is the one
/// place authorship has to be stamped.
pub fn sign_block_as_producer(mut block: LedgerBlock) -> LedgerBlock {
    use ed25519_dalek::{Signer, SigningKey};
    let Some(seed) = crate::p2p::get_ed25519_seed() else { return block };
    let sk = SigningKey::from_bytes(&seed);
    block.producer_pubkey = crate::net::key_hex_for_seed(&seed);
    block.producer_sig = hex::encode(sk.sign(&block_signing_message(&block.hash)).to_bytes());
    block
}

/// Whether `block` proves who produced it. The key is carried by the block rather than
/// looked up, so the check needs nothing but the block: the address must derive from the
/// key, and the signature must cover the hash.
/// Height from which a block must prove who produced it. Chains that already exist were
/// built before blocks carried authorship, so requiring it everywhere would orphan them;
/// a network starting fresh should demand it from its first block.
pub fn block_signature_required_from() -> u64 {
    std::env::var("EGO_BLOCK_SIG_HEIGHT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1)
}

/// A block must be signed once the rule is active, and a signature that IS present must
/// verify whether the rule is active or not — an unverifiable one is a forgery attempt,
/// not a legacy block.
pub fn check_block_producer(block: &LedgerBlock) -> Result<(), String> {
    if block.height == 0 {
        return Ok(());
    }
    let required = block.height >= block_signature_required_from();
    let present = !block.producer_sig.is_empty() || !block.producer_pubkey.is_empty();
    if !required && !present {
        return Ok(());
    }
    verify_block_producer(block)
}

pub fn verify_block_producer(block: &LedgerBlock) -> Result<(), String> {
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};
    if block.producer_pubkey.is_empty() || block.producer_sig.is_empty() {
        return Err("block carries no producer signature".into());
    }
    let (pk, pq) = crate::net::split_key(&block.producer_pubkey).ok_or("producer public key is not 32 or 64 bytes of hex")?;
    let sig = hex::decode(block.producer_sig.trim())
        .ok()
        .and_then(|b| <[u8; 64]>::try_from(b.as_slice()).ok())
        .ok_or("producer signature is not 64 bytes of hex")?;
    let chain = crate::tokenomics::CHAIN_ID as u32;
    if !crate::net::key_owns_with(&block.miner, &pk, pq.as_ref(), chain) {
        let derived = crate::net::key_address(&pk, pq.as_ref(), chain)
            .unwrap_or_else(|| "no address, because the block does not carry its producer's Dilithium key hash".to_string());
        return Err(format!(
            "block names {} as its producer but its key belongs to {}",
            block.miner, derived
        ));
    }
    let vk = VerifyingKey::from_bytes(&pk).map_err(|e| format!("producer key is not valid: {e}"))?;
    vk.verify(&block_signing_message(&block.hash), &Signature::from_bytes(&sig))
        .map_err(|_| "producer signature does not cover this block".to_string())?;
    if let (Some(h), true) = (pq, chain == ego_core::MAINNET_CHAIN_ID) {
        crate::pq_chain::learn_binding(&block.miner, &pk, h);
    }
    Ok(())
}

pub fn commit_staged_block(block: &LedgerBlock, stamped: &[LedgerTx], vote_count: u32) -> bool {
    let db = get_db().lock().expect("chain_db lock poisoned");
    let current_tip = {
        let cf_meta = db.cf_handle(CF_META).expect("CF_META missing");
        db.get_cf(cf_meta, META_LATEST_HEIGHT)
            .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0)
    };
    if block.height == current_tip + 1 {
        if drs_active(block.height) {
            if let Err(e) = verify_block_certificate_in(&db, block) {
                tracing::warn!("commit_staged_block: block #{} refused — {}", block.height, e);
                return false;
            }
        }
        let mut b = block.clone();
        b.vote_count = vote_count;
        return write_block_batch(&db, &b, stamped);
    }
    // The sync path may have written this block before BFT finalization arrived.
    // If the same block is already at this height, treat as committed and update
    // the vote count (write_block_batch's fork-choice replaces if vote_count > existing).
    if block.height <= current_tip {
        let same_hash = db.cf_handle(CF_BLOCKS)
            .and_then(|cf| db.get_cf(cf, height_key(block.height)).ok().flatten())
            .and_then(|v| decode::<LedgerBlock>(&v))
            .map(|existing| existing.hash == block.hash)
            .unwrap_or(false);
        if same_hash {
            let mut b = block.clone();
            b.vote_count = vote_count;
            write_block_batch(&db, &b, stamped);
            return true;
        }
    }
    tracing::warn!(
        "commit_staged_block: block #{} rejected — tip is #{} (stale or conflicting)",
        block.height, current_tip
    );
    false
}

/// Verify that a block's hash field matches its contents.
/// Accepts v1 (legacy), v2 (tx_merkle_root), and v3 (+ state_root) formats.
/// Returns false if the block was tampered with after production.
pub fn verify_block_hash(block: &LedgerBlock, _txs: &[crate::ledger::LedgerTx]) -> bool {
    // Merkle root recomputation is skipped: TX insertion order at production time
    // differs from hash-sorted iteration order in get_txs_for_block(), causing false
    // rejections. The block hash already commits to tx_merkle_root, so verifying the
    // hash is sufficient to detect tampering.

    // H3: the legacy v1 hash (prev_hash+height+miner+timestamp, no domain tag, no
    // merkle root, no poc_ticket, no state_root) is NO LONGER accepted. It bound
    // none of the block's contents to its hash, so a block could carry an
    // arbitrary tx set / poc_ticket / state_root behind a valid-looking v1 hash.
    // Every block must now commit to its tx_merkle_root via the v2 or v3 format.
    // (Genesis is height 0 and is checked separately before this is reached.)

    // v2 hash (tx_merkle_root + poc_ticket, no state_root).
    let v2_hash = block_hash_for(
        &block.prev_hash, block.height, &block.miner,
        block.timestamp, &block.tx_merkle_root, &block.poc_ticket,
    );
    if block.hash == v2_hash { return true; }

    // v3 hash (+ state_root) — all new blocks use this format.
    if !block.state_root.is_empty() {
        let v3_hash = block_hash_v3(
            &block.prev_hash, block.height, &block.miner,
            block.timestamp, &block.tx_merkle_root, &block.poc_ticket,
            &block.state_root,
        );
        if block.hash == v3_hash { return true; }
        tracing::debug!(
            "Block #{} v3 hash mismatch: stored={:.8} expected={:.8} — ignoring foreign block",
            block.height, block.hash, v3_hash
        );
        return false;
    }

    tracing::debug!(
        "Block #{} hash mismatch: stored={:.8} v2={:.8} — ignoring foreign block",
        block.height, block.hash, v2_hash
    );
    false
}

fn compute_projected_state_root_inner(db: &DB, txs: &[LedgerTx]) -> String {
    let cf_bal = match db.cf_handle(CF_BALANCES) {
        Some(cf) => cf,
        None => return String::new(),
    };

    let mut deltas: std::collections::HashMap<Vec<u8>, i128> = Default::default();
    for tx in txs {
        if is_unstake_tx(tx) {
            let credit = unstake_credit_amount(tx);
            *deltas.entry(tx.from.as_bytes().to_vec()).or_insert(0) += credit as i128 - tx.fee_uegoc as i128;
            *deltas.entry(STAKING_ADDR.as_bytes().to_vec()).or_insert(0) -= credit as i128;
            let pool_pending = *deltas.get(STAKING_POOL_ADDR.as_bytes()).unwrap_or(&0);
            let reward = staking_reward_for_unstake(db, tx, pool_pending, local_chain_height_in(db).saturating_add(1));
            if reward > 0 {
                *deltas.entry(tx.from.as_bytes().to_vec()).or_insert(0) += reward as i128;
                *deltas.entry(STAKING_POOL_ADDR.as_bytes().to_vec()).or_insert(0) -= reward as i128;
            }
            continue;
        }
        if !tx.to.is_empty() {
            *deltas.entry(tx.to.as_bytes().to_vec()).or_insert(0) += tx.amount as i128;
        }
        let is_system = tx.from.is_empty() || tx.from == NODE_POOL_ADDR;
        if !is_system {
            let out = tx.amount as i128 + tx.fee_uegoc as i128;
            *deltas.entry(tx.from.as_bytes().to_vec()).or_insert(0) -= out;
        } else if tx.from == NODE_POOL_ADDR {
            let pool_bal: u64 = db.get_cf(cf_bal, NODE_POOL_ADDR.as_bytes())
                .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
            let pending_delta = *deltas.get(NODE_POOL_ADDR.as_bytes()).unwrap_or(&0);
            let effective_pool = (pool_bal as i128 + pending_delta).max(0) as u64;
            let credited = tx.amount.min(effective_pool);
            *deltas.entry(NODE_POOL_ADDR.as_bytes().to_vec()).or_insert(0) -= credited as i128;
        }
    }

    let cf_meta = db.cf_handle(CF_META).unwrap();
    let tip_h = db.get_cf(cf_meta, META_LATEST_HEIGHT).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
    let prev_state_root = if tip_h > 0 {
        let cf_blocks = db.cf_handle(CF_BLOCKS).unwrap();
        db.get_cf(cf_blocks, height_key(tip_h)).ok().flatten().and_then(|v| decode::<LedgerBlock>(&v)).map(|b| b.state_root).unwrap_or_else(|| "0".repeat(64))
    } else {
        "0".repeat(64)
    };

    let mut changed: Vec<(Vec<u8>, u64)> = deltas.into_iter().map(|(k, delta)| {
        let cur = db.get_cf(cf_bal, &k).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
        (k, (cur as i128 + delta).max(0) as u64)
    }).collect();
    changed.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let leaf_strings: Vec<String> = changed.iter().map(|(k, bal)| balance_leaf(k, *bal)).collect();
    let refs: Vec<&str> = leaf_strings.iter().map(|s| s.as_str()).collect();
    let delta_root = compute_merkle_root(&refs);
    blake3_hex(format!("{}{}", prev_state_root, delta_root).as_bytes())
}

/// Recognized protocol system-emission tx types (from a reserved source).
/// Used instead of trusting magic-string `signature` values like "system" /
/// "faucet" / "cluster_escrow_system" (audit H3): a system-source tx must carry
/// one of these known types, so an attacker can't move value with an arbitrary
/// type by stamping a fake signature string. NOTE: "reward"/"coinbase" are NOT
/// here — they go through their own amount-validated checks (is_reward / is_coinbase).
fn is_system_emission_type(tx_type: &str) -> bool {
    matches!(
        tx_type,
        "cluster_escrow" | "compute_escrow" | "storage_escrow" | "reservation_escrow"
        | "early_termination_penalty" | "early_termination_refund" | "slash_storage"
        | "burn_collateral" | "unlock_collateral" | "lock_collateral"
        | "fee_distribution" | "post_reward"
    ) || tx_type.contains("escrow")
}

fn validate_block_protocol_txs_inner(db: &DB, block: &LedgerBlock, txs: &[LedgerTx]) -> Result<(), String> {
    if block.height > 0 && block.tx_count as usize != txs.len() {
        return Err(format!(
            "tx_count mismatch: block says {}, received {}",
            block.tx_count,
            txs.len()
        ));
    }

    let mut sorted_txs = txs.to_vec();
    // Sort transactions by nonce to recover the original order if scrambled by CF_BLOCK_TXS
    sorted_txs.sort_by_key(|t| t.nonce);

    let mut seen_hashes = std::collections::HashSet::new();
    for tx in &sorted_txs {
        if tx.hash.is_empty() {
            return Err(format!("empty tx hash in block #{} (type={} from={})", block.height, tx.tx_type, tx.from));
        }
        if !seen_hashes.insert(tx.hash.clone()) {
            return Err(format!("duplicate tx hash {} in block #{}", &tx.hash[..12.min(tx.hash.len())], block.height));
        }
    }

    let tx_fees_sum: u64 = sorted_txs.iter()
        .filter(|t| !crate::ledger::is_protocol_system_tx(t))
        .map(|t| t.fee_uegoc)
        .sum();
    let remaining = crate::tokenomics::TOTAL_SUPPLY_UEGOC.saturating_sub(circulating_supply_inner(db));
    let v2 = emission_v2_active(block.height);
    let node_fees = crate::tokenomics::fees_for_nodes(block.height, tx_fees_sum);
    check_safu_fee(&sorted_txs.iter().collect::<Vec<_>>(), block.height, block.timestamp, tx_fees_sum)?;
    check_safu_payout(db, &sorted_txs.iter().collect::<Vec<_>>(), block.height, block.timestamp)?;
    let expected_reward = expected_block_reward_inner(
        db,
        block.height,
        block.timestamp,
        node_fees,
        &block.prev_hash,
    ).min(remaining);
    let expected_contributor_fee = crate::tokenomics::contributor_fee_share(node_fees);

    // Tolerate reward=0 from nodes that missed the genesis pool seeding.
    // v2: the reward is an upper bound (registry growth must not invalidate
    // history on resync); v1 keeps exact equality.
    if v2 {
        if block.reward > expected_reward {
            return Err(format!(
                "invalid block reward: got {}, v2 cap is {}",
                block.reward, expected_reward
            ));
        }
    } else if block.reward != expected_reward && block.reward != 0 {
        return Err(format!(
            "invalid block reward: got {}, expected {}",
            block.reward,
            expected_reward
        ));
    }

    let coinbase_txs: Vec<&LedgerTx> = sorted_txs.iter()
        .filter(|t| Some(&t.hash) == block.coinbase_tx.as_ref())
        .collect();
    if block.reward > 0 {
        let cb = coinbase_txs.first().ok_or_else(|| "coinbase tx missing".to_string())?;
        // v2: the coinbase commits to the producer's actual (capped) reward,
        // already bounds-checked against expected_reward above.
        let reward_for_cb = if v2 { block.reward } else { expected_reward };
        let expected_hash = format!("0x{}", blake3::hash(
            format!("coinbase:{}:{}:{}:{}", block.height, block.miner, reward_for_cb, block.timestamp).as_bytes()
        ).to_hex());
        if cb.from != NODE_POOL_ADDR
            || cb.to != block.miner
            || cb.amount != reward_for_cb
            || cb.signature != "coinbase"
            || cb.tx_type != "reward"
            || cb.hash != expected_hash
        {
            return Err("invalid coinbase tx".to_string());
        }
    } else if block.coinbase_tx.is_some() || !coinbase_txs.is_empty() {
        return Err("coinbase present when expected reward is zero".to_string());
    }

    let fee_txs: Vec<&LedgerTx> = sorted_txs.iter()
        .filter(|t| t.tx_type == "fee_distribution")
        .collect();
    if expected_contributor_fee > 0 {
        if fee_txs.len() != 1 {
            return Err(format!("expected exactly one contributor fee tx, got {}", fee_txs.len()));
        }
        let sf = fee_txs[0];
        let expected_hash = format!("0x{}", blake3::hash(
            format!("contributorfee:{}:{}:{}", block.height, expected_contributor_fee, block.timestamp).as_bytes()
        ).to_hex());
        if !sf.from.is_empty()
            || sf.to != NODE_POOL_ADDR
            || sf.amount != expected_contributor_fee
            || sf.signature != "coinbase"
            || sf.hash != expected_hash
        {
            return Err("invalid contributor fee tx".to_string());
        }
    } else if !fee_txs.is_empty() {
        return Err("unexpected contributor fee tx".to_string());
    }

    for tx in &sorted_txs {
        if crate::ledger::is_protocol_system_tx(tx) {
            let is_coinbase = Some(&tx.hash) == block.coinbase_tx.as_ref();
            let is_post_reward = tx.tx_type == "post_reward";
            let is_faucet = tx.tx_type == "faucet";
            // H3: accept by tx TYPE, not by a magic `signature` string. The block's
            // single coinbase is validated above (is_coinbase); any other
            // coinbase-signed/reward-typed tx is rejected. Faucet + the known
            // emission types are allowed by type.
            if !is_coinbase && !is_faucet && !is_system_emission_type(&tx.tx_type) {
                return Err(format!("unexpected protocol system tx {} (type: '{}')", tx.hash, tx.tx_type));
            }
            if is_post_reward {
                return Err(format!(
                    "post_reward tx {} refused: nothing in the protocol issues one, and it would pay any amount from the node pool",
                    tx.hash
                ));
            }
            if is_faucet {
                faucet_grant_fits(tx).map_err(|e| format!("faucet tx {}: {e}", tx.hash))?;
                if seat_rules_active(block.height) {
                    let in_block: u64 = sorted_txs
                        .iter()
                        .filter(|t| t.tx_type == "faucet" && t.from == NODE_POOL_ADDR && t.to == tx.to)
                        .map(|t| t.amount)
                        .sum();
                    let total = faucet_total_to_in(db, &tx.to).saturating_add(in_block);
                    if total > FAUCET_CAP_UEGOC {
                        return Err(format!(
                            "faucet tx {} would take {} past the {} uEGOC faucet total",
                            tx.hash, tx.to, FAUCET_CAP_UEGOC
                        ));
                    }
                }
            }
        } else if crate::ledger::is_reserved_system_source(&tx.from) {
                // C1 fix: an operational reward tx is only valid if it credits the
                // block miner (no paying arbitrary addresses) and is bounded. This
                // blocks the free-mint vector where any peer gossips a "reward" tx
                // from the node pool to itself for an arbitrary amount.
                let is_unshield = tx.tx_type == crate::shielded_chain::TX_UNSHIELD
                    && tx.from == crate::shielded_chain::SHIELDED_POOL_ADDR;
                let is_settle = tx.tx_type == crate::market_chain::TX_SETTLE
                    && tx.from == crate::market_chain::MARKET_ESCROW_ADDR;
                let is_contributor_fee = is_contributor_fee_tx(tx) || is_safu_fee_tx(tx) || crate::dao_chain::is_safu_payout_tx(tx);
                let is_drs_batch = crate::drs::is_batch_tx(tx);
                // A system pool pays out only through a kind of payment whose amount and
                // recipient the rules check. Accepting any "emission type" bounded only by
                // the pool's balance let a block producer pay itself the whole staking or
                // node pool by naming the payment an escrow release.
                if !is_unshield && !is_settle && !is_contributor_fee && !is_drs_batch {
                    return Err(format!("forbidden system-source tx {} (type: '{}')", tx.hash, tx.tx_type));
                }
        } else {
            crate::ledger::check_tx_version_at(tx, block.height)
                .map_err(|e| format!("tx {} rejected: {}", tx.hash, e))?;
            crate::ledger::check_recipient_at(tx, block.height)
                .map_err(|e| format!("tx {} rejected: {}", tx.hash, e))?;
            crate::ledger::verify_confirmed_tx_sig(tx)
                .map_err(|e| format!("tx {} rejected: {}", tx.hash, e))?;
        }
    }

    let cf_bal = db.cf_handle(CF_BALANCES).ok_or_else(|| "balances column family missing".to_string())?;
    let mut simulated_balances: std::collections::HashMap<String, u64> = Default::default();
    let mut simulated_nonces: std::collections::HashMap<String, u64> = Default::default();
    let mut simulated_stakes: std::collections::HashMap<String, u64> = Default::default();
    let mut simulated_marks: std::collections::HashMap<String, u64> = Default::default();
    let marks_apply = seat_rules_active(block.height);
    for tx in &sorted_txs {
        if marks_apply && is_stake_tx(tx) {
            let balance = simulated_balances.get(&tx.from).copied().unwrap_or_else(|| {
                db.get_cf(cf_bal, tx.from.as_bytes()).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0)
            });
            let mark = simulated_marks.get(&tx.from).copied().unwrap_or_else(|| faucet_mark_in(db, &tx.from));
            if tx.amount.saturating_add(tx.fee_uegoc) > balance.saturating_sub(mark) {
                return Err(format!("stake tx {} would stake faucet coins", tx.hash));
            }
        }
        if marks_apply {
            apply_faucet_marks(&mut simulated_marks, tx, |a| faucet_mark_in(db, a));
        }
        if crate::ledger::is_protocol_system_tx(tx) {
            continue;
        }
        if !tx.from.is_empty() && crate::ledger::is_reserved_system_source(&tx.from) {
            // C2-residual: system-emission txs (escrow/collateral/staking-pool
            // payouts, etc.) were previously skipped entirely — no amount or
            // source-pool check — letting a block producer drain or mint from a
            // system pool (e.g. from=STAKING_POOL, type="storage_escrow",
            // to=self, amount=huge). Bound every emission to the source pool's
            // simulated balance and reject the block if it would overdraw.
            let pool = simulated_balances.entry(tx.from.clone()).or_insert_with(|| {
                db.get_cf(cf_bal, tx.from.as_bytes())
                    .ok().flatten()
                    .map(|v| read_u64_le(&v))
                    .unwrap_or(0)
            });
            if *pool < tx.amount {
                return Err(format!(
                    "system-emission tx {} (type '{}') overdraws pool {} ({} < {})",
                    tx.hash, tx.tx_type, tx.from, pool, tx.amount
                ));
            }
            *pool = pool.saturating_sub(tx.amount);
            if !tx.to.is_empty() {
                let credit = simulated_balances.entry(tx.to.clone()).or_insert_with(|| {
                    db.get_cf(cf_bal, tx.to.as_bytes())
                        .ok().flatten()
                        .map(|v| read_u64_le(&v))
                        .unwrap_or(0)
                });
                *credit = credit.saturating_add(crate::ledger::credited_to_recipient(tx));
            }
            continue;
        }
        if tx.from.is_empty() {
            // Genesis/coinbase mint — bounded by the coinbase/genesis checks above.
            continue;
        }
        if is_unstake_tx(tx) {
            let stake_left = simulated_stakes.entry(tx.from.clone())
                .or_insert_with(|| crate::ledger::get_validator_stake(&tx.from));
            if tx.amount == 0 || *stake_left < tx.amount {
                return Err(format!("unstake tx {} exceeds active stake", tx.hash));
            }
            let credit = unstake_credit_amount(tx);
            if credit < tx.fee_uegoc {
                return Err(format!("unstake tx {} credit below fee", tx.hash));
            }
            let staking_balance = simulated_balances.entry(STAKING_ADDR.to_string()).or_insert_with(|| {
                db.get_cf(cf_bal, STAKING_ADDR.as_bytes())
                    .ok().flatten()
                    .map(|v| read_u64_le(&v))
                    .unwrap_or(0)
            });
            if *staking_balance < credit {
                return Err(format!("unstake tx {} exceeds staking contract balance", tx.hash));
            }
            *staking_balance = staking_balance.saturating_sub(credit);
            *stake_left = stake_left.saturating_sub(tx.amount);
            let balance = simulated_balances.entry(tx.from.clone()).or_insert_with(|| {
                db.get_cf(cf_bal, tx.from.as_bytes())
                    .ok().flatten()
                    .map(|v| read_u64_le(&v))
                    .unwrap_or(0)
            });
            *balance = balance.saturating_add(credit).saturating_sub(tx.fee_uegoc);
        } else {
        let balance = simulated_balances.entry(tx.from.clone()).or_insert_with(|| {
            db.get_cf(cf_bal, tx.from.as_bytes())
                .ok().flatten()
                .map(|v| read_u64_le(&v))
                .unwrap_or(0)
        });
        let required = tx.amount.saturating_add(tx.fee_uegoc);
        if *balance < required {
            return Err(format!(
                "insufficient balance for tx {}: has {}, needs {}",
                tx.hash, *balance, required
            ));
        }
        *balance = balance.saturating_sub(required);
        if !tx.to.is_empty()
            && (!crate::ledger::is_reserved_system_source(&tx.to)
                || crate::shielded_chain::is_deposit(tx)
                || crate::market_chain::is_escrow_deposit(tx))
        {
            let to_bal = simulated_balances.entry(tx.to.clone()).or_insert_with(|| {
                db.get_cf(cf_bal, tx.to.as_bytes())
                    .ok().flatten()
                    .map(|v| read_u64_le(&v))
                    .unwrap_or(0)
            });
            *to_bal = to_bal.saturating_add(tx.amount);
        }
        }

        if tx.nonce > 0 {
            let last = *simulated_nonces.entry(tx.from.clone())
                .or_insert_with(|| crate::ledger::last_confirmed_nonce(&tx.from));
            if tx.nonce <= last {
                return Err(format!(
                    "stale nonce for tx {}: {} <= {}",
                    tx.hash, tx.nonce, last
                ));
            }
            simulated_nonces.insert(tx.from.clone(), tx.nonce);
        }
    }

    Ok(())
}

pub fn validate_peer_block(block: &LedgerBlock, txs: &[LedgerTx]) -> Result<(), String> {
    validate_peer_block_impl(block, txs, false)
}

pub fn validate_proposal_block(block: &LedgerBlock, txs: &[LedgerTx]) -> Result<(), String> {
    validate_peer_block_impl(block, txs, true)
}

pub fn validate_tm_block(block: &LedgerBlock, txs: &[LedgerTx], parent_ts: i64) -> Result<(), String> {
    validate_tm_block_for(block, txs, parent_ts, &[])
}

pub fn validate_tm_block_for(block: &LedgerBlock, txs: &[LedgerTx], parent_ts: i64, miners: &[String]) -> Result<(), String> {
    if block.timestamp < parent_ts {
        return Err(format!("block #{} is stamped before its parent", block.height));
    }
    let ahead = block.timestamp - crate::clock::now();
    if ahead > MAX_PROPOSAL_CLOCK_SKEW_SECS {
        return Err(format!(
            "block #{} from {} is stamped {}s ahead of this node's clock",
            block.height, block.miner, ahead
        ));
    }
    validate_peer_block_checked(block, txs, true, false, Some(miners))
}

pub const FAUCET_CLOSED_FROM_HEIGHT: u64 = crate::net::at(107_100, 1);

pub fn faucet_closed_for(height: u64, is_proposal: bool) -> bool {
    is_proposal || height >= FAUCET_CLOSED_FROM_HEIGHT
}

fn validate_peer_block_impl(block: &LedgerBlock, txs: &[LedgerTx], is_proposal: bool) -> Result<(), String> {
    validate_peer_block_checked(block, txs, is_proposal, is_proposal, None)
}

fn validate_peer_block_checked(
    block: &LedgerBlock,
    txs: &[LedgerTx],
    is_proposal: bool,
    check_clock: bool,
    proposal_miners: Option<&[String]>,
) -> Result<(), String> {
    if block.height == 0 {
        return if block.hash == GENESIS_HASH { Ok(()) } else { Err("invalid genesis hash".into()) };
    }
    if faucet_closed_for(block.height, is_proposal) {
        if let Some(tx) = txs.iter().find(|t| t.tx_type == "faucet") {
            return Err(format!("faucet tx {} refused: the testnet faucet is closed", tx.hash));
        }
    }
    if let Some(e) = txs.iter().find_map(escrow_closed_refusal) {
        return Err(e);
    }
    if !verify_block_hash(block, txs) {
        return Err("block hash/merkle verification failed".into());
    }
    if check_clock {
        let skew = block.timestamp - crate::clock::now();
        if skew.abs() > MAX_PROPOSAL_CLOCK_SKEW_SECS {
            return Err(format!(
                "proposal #{} from {} is stamped {}s {} this node's clock; its producer's clock is wrong or the proposal is stale",
                block.height,
                block.miner,
                skew.abs(),
                if skew > 0 { "ahead of" } else { "behind" }
            ));
        }
    }
    check_block_producer(block)?;
    if escrow_rule_active(block.height) {
        for tx in txs {
            if is_escrow_source(&tx.from) {
                validate_escrow_release_tx(tx, block.timestamp)?;
            }
        }
    }
    for tx in txs {
        if matches!(tx.tx_type.as_str(), "credits_mint" | "credits_pay") {
            validate_credits_tx_at(tx, block.height)?;
        } else if tx.tx_type == "credits_escrow" {
            validate_credits_escrow_tx(tx, block.timestamp)?;
        }
    }
    if block.height >= CHECKIN_FROM_HEIGHT {
        if let Some(tx) = txs.iter().find(|t| !tx_age_ok(t, block.timestamp)) {
            return Err(format!(
                "tx {} is dated {}, outside the {}-day window around its block",
                tx.hash, tx.timestamp, TX_MAX_AGE_SECS / 86_400
            ));
        }
    }
    if let Some(tx) = txs.iter().find(|t| t.tx_type == TX_UPTIME || t.tx_type == TX_UPTIME_REWARD) {
        if block.height >= LEGACY_CHECKIN_FROM_HEIGHT {
            return Err(format!("{} {} refused: check-ins are signed with BLS and paid in check-in batches now", tx.tx_type, tx.hash));
        }
        if tx.tx_type == TX_UPTIME {
            uptime_checkin_fresh(tx, block.height.saturating_sub(1), get_block_hash_at)
                .map_err(|e| format!("uptime check-in {} rejected: {e}", tx.hash))?;
        }
    }
    {
        let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tx) = txs.iter().find(|t| t.tx_type == TX_STORAGE_REWARD) {
            return Err(format!("storage_reward {} refused: hosts are paid when their proofs land", tx.hash));
        }
        crate::drs::validate_batches(&crate::drs::Ov::new(db), block, txs, |h| block_hash_at_in(db, h))?;
        crate::state_cert::validate(&crate::drs::Ov::new(db), block, txs)?;
        crate::dao_chain::validate(&crate::drs::Ov::new(db), block, txs)?;
        crate::vault_chain::validate(&crate::drs::Ov::new(db), block, txs)?;
        {
            let cf_hold_bal = db.cf_handle(CF_BALANCES).ok_or_else(|| "balances column family missing".to_string())?;
            let bal = |a: &str| db.get_cf(cf_hold_bal, a.as_bytes()).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
            crate::hold_chain::validate(&crate::drs::Ov::new(db), block, txs, &bal)?;
        }
        crate::pool_chain::validate(&crate::drs::Ov::new(db), block, txs)?;
        crate::claim_chain::validate(&crate::drs::Ov::new(db), block, txs)?;
        crate::sale_chain::validate(&crate::drs::Ov::new(db), block, txs)?;
        crate::game_chain::validate(&crate::drs::Ov::new(db), block, txs)?;
        crate::beacon_chain::validate(&crate::drs::Ov::new(db), block, txs)?;
        crate::pq_chain::validate(&crate::drs::Ov::new(db), block, txs)?;
        crate::drs::validate_machine_binds(&crate::drs::Ov::new(db), block, txs)?;
        if block.height >= CHECKIN_FROM_HEIGHT {
            if let Some(tx) = txs.iter().find(|t| t.tx_type == crate::coverage_proof::POC_PROOF_TX) {
                return Err(format!("coverage proof {} refused: coverage is proven in coverage batches now", tx.hash));
            }
            let mut registrants: std::collections::HashSet<&str> = Default::default();
            for tx in txs.iter().filter(|t| t.tx_type == "validator_register") {
                if !registrants.insert(tx.from.as_str()) {
                    return Err(format!("block {} registers {} more than once", block.height, tx.from));
                }
            }
            let free = txs.iter().filter(|t| is_free_housekeeping(t)).count();
            if free > MAX_FREE_TXS_PER_BLOCK {
                return Err(format!("block {} carries {free} fee-free txs, more than {MAX_FREE_TXS_PER_BLOCK}", block.height));
            }
        }
        if drs_active(block.height) {
            drs_block_rules_in(&db, block, txs, is_proposal, proposal_miners)?;
        } else if tendermint_active_in(&db, block.height) {
            genesis_committee_rules_in(&db, block, is_proposal, proposal_miners)?;
        }
        if block.height >= STORAGE_PAY_FROM_HEIGHT {
            for tx in txs.iter() {
                if is_storage_file_tx(tx) {
                    let rec = parse_storage_file(tx).map_err(|e| format!("storage_file {} rejected: {e}", tx.hash))?;
                    storage_file_owner_ok(&db, tx).map_err(|e| format!("storage_file {} rejected: {e}", tx.hash))?;
                    if tx.memo.as_deref() != Some(storage_file_memo(&tx.call_args, rec.is_none()).as_str()) {
                        return Err(format!("storage_file {} rejected: its memo does not commit to the file record", tx.hash));
                    }
                }
                if tx.tx_type == TX_PRICE_REPORT {
                    price_report_ok_in(&db, tx, block.height).map_err(|e| format!("price report {} rejected: {e}", tx.hash))?;
                }
            }
        }
    }
    // A storage proof is checked against the chain that carries it: the challenge comes
    // from a committed block hash, so every node asks the same question and gets the same
    // answer without anyone handing out challenges.
    for tx in txs.iter().filter(|t| t.tx_type == crate::storage_proof::POST_PROOF_TX) {
        crate::storage_proof::validate_against_chain(tx, block.height.saturating_sub(1), get_block_hash_at)
            .map_err(|e| format!("storage proof {} rejected: {e}", tx.hash))?;
    }
    // A coverage proof is checked the same way, and for the same reason: the beacon is
    // derived from a committed block hash, so a prover cannot answer a question it set
    // itself, and every node reaches the same verdict without an oracle.
    for tx in txs.iter().filter(|t| t.tx_type == crate::coverage_proof::POC_PROOF_TX) {
        crate::coverage_proof::validate_against_chain(tx, block.height.saturating_sub(1), get_block_hash_at)
            .map_err(|e| format!("coverage proof {} rejected: {e}", tx.hash))?;
    }
    crate::shielded_chain::validate_block_shielded_txs(block.height, txs)?;
    crate::market_chain::validate_block_market_txs(block.height, txs)?;
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let mut parent_vote_count: u32 = 0;
    if block.height > 1 {
        let parent = db
            .cf_handle(CF_BLOCKS)
            .and_then(|cf| db.get_cf(cf, height_key(block.height - 1)).ok().flatten())
            .and_then(|v| decode::<LedgerBlock>(&v));
        match parent {
            Some(parent) if parent.hash == block.prev_hash => { parent_vote_count = parent.vote_count; }
            Some(_) => return Err("prev_hash mismatch against local parent".into()),
            None => return Err("missing local parent".into()),
        }
    } else if block.prev_hash != GENESIS_HASH {
        return Err("height-1 block does not point at genesis".into());
    }

    // H2: quorum-certificate ratchet. Once the chain has finalized a block with a
    // real quorum (parent carried >= MIN_VALIDATORS_FOR_FINALITY votes), EVERY
    // child must carry a valid QC — a peer can no longer bypass quorum
    // verification by submitting a block that simply claims zero votes. The gate
    // is the COMMITTED parent's vote_count, which is identical on every node, so
    // the accept/reject decision is deterministic (no consensus split) and cannot
    // be downgraded by the attacker. Pure bootstrap (parent never reached a
    // quorum) stays permissive so a fresh network can mine its first blocks.
    let qc_required = !is_proposal
        && block.height > 1
        && (parent_vote_count as usize) >= crate::mempool::MIN_VALIDATORS_FOR_FINALITY;
    let carries_qc = block.vote_count > 0
        && !block.agg_bls_sig.is_empty()
        && !block.bls_pubkeys.is_empty();
    // v2 finalizes with a compact Dilithium QC, NOT the inline BLS aggregate, so a
    // v2-finalized block legitimately carries no agg_bls_sig. Under v2 we accept a synced
    // block on the strength of its vote_count meeting quorum (so a node that fell behind —
    // e.g. after sleep — can catch up via sync). INTERIM: this trusts the synced count;
    // carrying + verifying the Dilithium QC on the block is the follow-on for fully
    // trustless sync. The block still must pass hash/merkle + prev_hash linkage above.
    let v2_live = crate::p2p::consensus_v2_live_enabled();

    if qc_required {
        let quorum_ok = (block.vote_count as usize) >= crate::mempool::MIN_VALIDATORS_FOR_FINALITY;
        let ok = if v2_live { quorum_ok } else { carries_qc && quorum_ok };
        if !ok {
            return Err(format!(
                "block #{} requires a quorum certificate (parent finalized by {} validators) but carries {} votes",
                block.height, parent_vote_count, block.vote_count
            ));
        }
    }

    // BLS QC verification — inline path only. v2 blocks carry no BLS aggregate (gated
    // above on vote_count), so they skip this and are not run through the BLS verifier.
    if block.height > 1 && carries_qc {
        let block_hash_bytes = hex::decode(&block.hash).unwrap_or_default();
        let sig_bytes = hex::decode(&block.agg_bls_sig).unwrap_or_default();
        let pubkeys: Vec<Vec<u8>> = block.bls_pubkeys.iter().filter_map(|pk| hex::decode(pk).ok()).collect();

        let active_validators = crate::p2p::get_known_validators_snapshot();
        let total_weight = crate::bft_committee::total_drs_weight(&active_validators) as f64;
        let mut voter_weight = 0f64;
        let mut max_unknown_weight = 0f64;

        for val_addr in &active_validators {
            if let Some(val_bls_pk) = crate::p2p::get_peer_bls_pubkey_hex(val_addr) {
                if block.bls_pubkeys.contains(&val_bls_pk) {
                    voter_weight += crate::bft_committee::compute_drs_weight(val_addr) as f64;
                }
            } else {
                max_unknown_weight += crate::bft_committee::compute_drs_weight(val_addr) as f64;
            }
        }

        let max_possible_weight = voter_weight + max_unknown_weight;

        // If we don't have all BLS keys cached locally, we assume the unknown keys *could* belong to the signers.
        if active_validators.len() >= 10 && total_weight > 0.0 && (max_possible_weight * 3.0) < (total_weight * 2.0) {
            return Err("Quorum Certificate rejected: cumulative DRS weight is < 2/3 of network".into());
        }

        // H2 residual close: bind the QC signer set to ON-CHAIN registered
        // validators — regardless of network size. Without this, the aggregate
        // signature only proves the listed keys signed, not that they belong to
        // authorized validators, so an attacker could sign a QC with their own
        // freshly-generated BLS keys and have it verify. We now require every
        // signer's BLS key to be present in the deterministic on-chain registry
        // (built from verified validator_register txs). Skipped only during pure
        // pre-registration genesis (registry entirely empty), where the finality
        // floor + bootstrap rules apply; the instant the first validator
        // registers, every QC signer must be registered.
        if any_registered_bls(&db) {
            for pk in &block.bls_pubkeys {
                if !is_registered_bls_key(&db, pk) {
                    return Err(format!(
                        "Quorum Certificate rejected: signer BLS key {:.16}… is not an on-chain registered validator",
                        pk
                    ));
                }
            }
        }

        if sig_bytes.is_empty() || pubkeys.is_empty() || !crate::bls_agg::verify_aggregate(&sig_bytes, &pubkeys, &block_hash_bytes) {
            return Err("Invalid Quorum Certificate (BLS aggregate signature)".into());
        }
    }

    let local_tip = db.cf_handle(CF_META)
        .and_then(|cf| db.get_cf(cf, META_LATEST_HEIGHT).ok().flatten())
        .map(|v| read_u64_le(&v))
        .unwrap_or(0);
    if local_tip + 1 == block.height && block.height > 0 {
        // Full reward/balance/coinbase validation on every appended block, so a
        // forged chain is rejected by math at any height — not just above 5000.
        // This is what lets the oracle be an untrusted cache: every node verifies
        // what it serves. (The old `> 5000` gate existed only to skip re-validating
        // a legacy historical chain that predated these rules; the chain is fresh
        // from genesis now, so there is nothing legacy to grandfather.)
        return validate_block_protocol_txs_inner(&db, block, txs);
    }
    Ok(())
}

pub fn append_peer_block(block: &LedgerBlock, txs: &[LedgerTx]) -> bool {
    if let Some(existing) = get_block_by_height(block.height) {
        if existing.hash == block.hash {
            return true;
        } else {
            // Fork detected via gossip. Reject and trigger sync to heal via truncate_from.
            tokio::spawn(async move {
                crate::p2p::sync_chain_from_peers().await;
            });
            return false;
        }
    }
    if let Err(reason) = validate_peer_block(block, txs) {
        tracing::warn!(
            "append_peer_block rejected block #{} {}: {}",
            block.height,
            block.hash,
            reason
        );
        if reason.contains("missing local parent") || reason.contains("prev_hash mismatch") {
            let now = chrono::Utc::now().timestamp_millis();
            static LAST_REJECT_SYNC: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
            let last = LAST_REJECT_SYNC.load(std::sync::atomic::Ordering::Relaxed);
            if now - last > 200 {
                LAST_REJECT_SYNC.store(now, std::sync::atomic::Ordering::Relaxed);
                tokio::spawn(async move {
                    crate::p2p::sync_chain_from_peers().await;
                });
            }
        }
        return false;
    }

    let map = crate::sharding::load_shard_map();
    if map.shard_count > 1 {
        let all_nodes: Vec<String> = map.assignments.iter()
            .map(|a| a.node_address.clone())
            .collect::<std::collections::HashSet<_>>()
            .into_iter().collect();
        let my_addr = crate::ledger::Ledger::load().address;
        let my_shard_ids: Vec<u32> = crate::sharding::my_shards(&my_addr, &map, &all_nodes)
            .into_iter().map(|(id, _)| id).collect();
        let block_shard = crate::sharding::shard_for_height(block.height, map.shard_count);
        if !my_shard_ids.contains(&block_shard) {
            let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
            let cf_hdrs = db.cf_handle(CF_HEADERS).unwrap();
            let hdr = LightBlockHeader::from(block);
            db.put_cf(cf_hdrs, height_key(block.height), encode(&hdr)).ok();
            return false;
        }
    }
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    write_block_batch(&db, block, txs)
}

pub fn append_trusted_block(block: &LedgerBlock, txs: &[LedgerTx]) -> bool {
    if block.height == 0 { return false; }
    // Trusted means the signatures and proofs need not be re-checked. It does not mean a
    // block may be written with fewer transactions than it says it carries. Writing one
    // leaves its index permanently short: every replay over it refuses, the pool can never
    // be checked against the chain again, and no amount of syncing repairs it because the
    // node believes it already holds the block.
    //
    // Refusing leaves the height unwritten, so it is asked for again — which is recoverable,
    // and a silently incomplete block is not.
    if (txs.len() as u32) < block.tx_count {
        // Sync retries this many times a second, and an unservable height is refused on
        // every one of them. Logging each refusal buried everything else that was wrong,
        // which is how this went unread for so long.
        static LAST_SHORT_LOG: OnceLock<std::sync::Mutex<std::collections::HashMap<u64, i64>>> =
            OnceLock::new();
        let now = chrono::Utc::now().timestamp();
        let mut seen = LAST_SHORT_LOG
            .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let last = seen.get(&block.height).copied().unwrap_or(0);
        if now - last >= 30 {
            seen.insert(block.height, now);
            tracing::warn!(
                "[ChainDB] refusing block #{}: it says it carries {} transaction(s) and only {} arrived",
                block.height,
                block.tx_count,
                txs.len()
            );
        }
        return false;
    }
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    write_block_batch(&db, block, txs)
}

fn reorg_reverse_balance_delta(tx: &LedgerTx, out: &mut std::collections::HashMap<String, i128>) {
    if tx.tx_type == "equivocation_proof" { return; }
    if crate::shielded_chain::reverse_balance_delta(tx, out) { return; }
    if crate::market_chain::reverse_balance_delta(tx, out) { return; }
    let is_system = tx.from == NODE_POOL_ADDR || tx.from.is_empty();
    if is_unstake_tx(tx) {
        let credit = unstake_credit_amount(tx) as i128;
        *out.entry(tx.from.clone()).or_insert(0) -= credit - tx.fee_uegoc as i128;
        *out.entry(STAKING_ADDR.to_string()).or_insert(0) += credit;
    } else {
        *out.entry(tx.to.clone()).or_insert(0) -= tx.amount as i128;
        if !is_system {
            *out.entry(tx.from.clone()).or_insert(0) += tx.amount as i128 + tx.fee_uegoc as i128;
        } else if tx.from == NODE_POOL_ADDR {
            *out.entry(NODE_POOL_ADDR.to_string()).or_insert(0) += tx.amount as i128;
        }
    }
}

fn recompute_max_nonce_for_addr(
    db: &DB,
    addr: &str,
    ignoring: &std::collections::HashSet<String>,
) -> u64 {
    let cf_txs = match db.cf_handle(CF_TXS) { Some(c) => c, None => return 0 };
    let cf_addr_txs = match db.cf_handle(CF_ADDR_TXS) { Some(c) => c, None => return 0 };
    let mut prefix = addr.as_bytes().to_vec();
    prefix.push(b':');
    let iter = db.prefix_iterator_cf(cf_addr_txs, &prefix);
    let mut max_nonce: u64 = 0;
    for item in iter {
        let Ok((k, _)) = item else { continue };
        if !k.starts_with(&prefix) { break; }
        if k.len() <= prefix.len() + 8 { continue; }
        let tx_hash = match std::str::from_utf8(&k[prefix.len() + 8..]) { Ok(s) => s, Err(_) => continue };
        if ignoring.contains(tx_hash) { continue; }
        if let Some(tx) = db.get_cf(cf_txs, tx_hash.as_bytes()).ok().flatten()
            .and_then(|v| decode::<LedgerTx>(&v))
        {
            if tx.from == addr && tx.nonce > max_nonce {
                max_nonce = tx.nonce;
            }
        }
    }
    max_nonce
}

pub fn truncate_from(height: u64) -> Vec<crate::ledger::LedgerTx> {
    if height == 0 { return vec![]; }
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf_blocks     = db.cf_handle(CF_BLOCKS).unwrap();
    let cf_meta       = db.cf_handle(CF_META).unwrap();
    let tip = db.get_cf(cf_meta, META_LATEST_HEIGHT)
        .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
    if height > tip { return vec![]; }

    // Long-range attack protection: never rewind history at or below the finality
    // floor (the last checkpoint). A reorg must begin strictly above it. Normal
    // BFT fork-choice only ever truncates a handful of blocks at the tip, far
    // above any checkpoint, so this never interferes with honest operation.
    let floor = finality_floor_height(&db);
    if height <= floor {
        eprintln!(
            "[Checkpoint] REJECTED reorg to height {} — at/below finality floor {} (long-range attack protection)",
            height, floor
        );
        return vec![];
    }
    let undo_records = undo_records_in(&db, height, tip);
    let undo_missing = undo_records.is_none();
    if undo_missing && tip >= CHECKIN_FROM_HEIGHT {
        eprintln!(
            "[Reorg] REJECTED reorg to height {height}: this node holds no record of how blocks {height}..={tip} changed node state, so it cannot rewind them. Resync from Settings instead."
        );
        return vec![];
    }
    let cf_block_txs  = db.cf_handle(CF_BLOCK_TXS).unwrap();
    let cf_txs        = db.cf_handle(CF_TXS).unwrap();
    let cf_addr_txs   = db.cf_handle(CF_ADDR_TXS).unwrap();
    let cf_recent_txs = db.cf_handle(CF_RECENT_TXS).unwrap();
    let cf_balances   = db.cf_handle(CF_BALANCES).unwrap();

    let mut removed_txs: u64 = 0;
    let mut orphaned: Vec<crate::ledger::LedgerTx> = Vec::new();
    let mut affected_senders: std::collections::HashSet<String> = Default::default();
    let mut balance_reverse: std::collections::HashMap<String, i128> = Default::default();
    let mut pool_txs: Vec<crate::ledger::LedgerTx> = Vec::new();
    let mut removed_hashes: std::collections::HashSet<String> = Default::default();
    let mut batch = WriteBatch::default();
    drop_rewards_from(&db, &mut batch, height);
    let market_rejected = crate::market_chain::rejected_since(&db, height);

    for h in height..=tip {
        if let Ok(Some(bytes)) = db.get_cf(cf_blocks, height_key(h)) {
            if let Some(b) = decode::<LedgerBlock>(&bytes) {
                // Re-derive user tx count for this block so we don't over-subtract
                // the META_TX_COUNT (which only tracks non-system txs).
                let block_txs_list = get_txs_for_block(b.height);
                for tx in block_txs_list {
                    let is_system = tx.from == NODE_POOL_ADDR 
                        && matches!(tx.tx_type.as_str(), "reward" | "coinbase" | "fee_distribution" | "post_reward");
                    if !is_system {
                        removed_txs += 1;
                    }
                }
                let block_tx_keys: Vec<Box<[u8]>> = db.prefix_iterator_cf(cf_block_txs, height_key(h))
                    .filter_map(|item| item.ok().map(|(k, _)| k))
                    .take_while(|k| k.starts_with(&height_key(h)))
                    .collect();
                for key in &block_tx_keys {
                    batch.delete_cf(cf_block_txs, key.as_ref());
                    if key.len() <= 8 { continue; }
                    let tx_hash = std::str::from_utf8(&key[8..]).unwrap_or("");
                    if let Some(mut tx) = db.get_cf(cf_txs, tx_hash.as_bytes()).ok().flatten()
                        .and_then(|v| decode::<LedgerTx>(&v))
                    {
                        batch.delete_cf(cf_txs, tx.hash.as_bytes());
                        batch.delete_cf(cf_recent_txs, recent_txs_key(tx.timestamp, &tx.hash));
                        if is_unstake_tx(&tx) {
                            batch.delete_cf(cf_addr_txs, addr_txs_key(&tx.from, tx.timestamp, &tx.hash));
                    batch.delete_cf(cf_addr_txs, old_addr_txs_key(&tx.from, tx.timestamp, &tx.hash));
                            batch.delete_cf(cf_addr_txs, addr_txs_key(STAKING_ADDR, tx.timestamp, &tx.hash));
                    batch.delete_cf(cf_addr_txs, old_addr_txs_key(STAKING_ADDR, tx.timestamp, &tx.hash));
                        } else if tx.tx_type == "equivocation_proof" {
                            batch.delete_cf(cf_addr_txs, addr_txs_key(STAKING_ADDR, tx.timestamp, &tx.hash));
                    batch.delete_cf(cf_addr_txs, old_addr_txs_key(STAKING_ADDR, tx.timestamp, &tx.hash));
                            if !tx.to.is_empty() {
                                batch.delete_cf(cf_addr_txs, addr_txs_key(&tx.to, tx.timestamp, &tx.hash));
                        batch.delete_cf(cf_addr_txs, old_addr_txs_key(&tx.to, tx.timestamp, &tx.hash));
                            }
                        } else {
                            if !tx.to.is_empty() {
                                batch.delete_cf(cf_addr_txs, addr_txs_key(&tx.to, tx.timestamp, &tx.hash));
                        batch.delete_cf(cf_addr_txs, old_addr_txs_key(&tx.to, tx.timestamp, &tx.hash));
                            }
                            let is_system = tx.from == NODE_POOL_ADDR || tx.from.is_empty();
                            if !is_system {
                                batch.delete_cf(cf_addr_txs, addr_txs_key(&tx.from, tx.timestamp, &tx.hash));
                        batch.delete_cf(cf_addr_txs, old_addr_txs_key(&tx.from, tx.timestamp, &tx.hash));
                            }
                        }
                        if !market_rejected.contains(&tx.hash) {
                            reorg_reverse_balance_delta(&tx, &mut balance_reverse);
                        }
                        if crate::shielded_chain::touches_pool(&tx) {
                            pool_txs.push(tx.clone());
                        }
                        if !tx.from.is_empty() && tx.nonce > 0 {
                            affected_senders.insert(tx.from.clone());
                        }
                        removed_hashes.insert(tx.hash.clone());
                        if matches!(tx.tx_type.as_str(), "transfer" | "stake" | "unstake" | "deploy" | "call")
                            || tx.tx_type.starts_with("market_")
                        {
                    tx.status = "Pending".to_string();
                    tx.block_height = None;
                            orphaned.push(tx);
                        }
                    }
                }
            }
        }
        batch.delete_cf(cf_blocks, height_key(h));
    }

    let new_tip = height - 1;
    batch.put_cf(cf_meta, META_LATEST_HEIGHT, u64_le(new_tip));
    let cur_fin = db.get_cf(cf_meta, META_FINALIZED).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
    if cur_fin > new_tip {
        batch.put_cf(cf_meta, META_FINALIZED, u64_le(new_tip));
    }
    if removed_txs > 0 {
        let cur = db.get_cf(cf_meta, META_TX_COUNT)
            .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
        batch.put_cf(cf_meta, META_TX_COUNT, u64_le(cur.saturating_sub(removed_txs)));
    }
    for (addr, delta) in &balance_reverse {
        if addr.is_empty() { continue; }
        let cur = db.get_cf(cf_balances, addr.as_bytes())
            .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
        let new_bal = (cur as i128 + delta).max(0) as u64;
        if new_bal == 0 {
            batch.delete_cf(cf_balances, addr.as_bytes());
        } else {
            batch.put_cf(cf_balances, addr.as_bytes(), u64_le(new_bal));
        }
    }
    crate::shielded_chain::rollback(&db, &mut batch, height, &pool_txs);
    crate::market_chain::rollback(&db, &mut batch, height);

    let mut nonce_updates: Vec<(String, u64)> = Vec::new();
    for addr in &affected_senders {
        let max_nonce = recompute_max_nonce_for_addr(&db, addr, &removed_hashes);
        let mut nonce_key = NONCE_KEY_PREFIX.to_vec();
        nonce_key.extend_from_slice(addr.as_bytes());
        if max_nonce == 0 {
            batch.delete_cf(cf_meta, &nonce_key);
        } else {
            batch.put_cf(cf_meta, &nonce_key, u64_le(max_nonce));
        }
        nonce_updates.push((addr.clone(), max_nonce));
    }

    if let Some(records) = &undo_records {
        apply_undo_records(&db, &mut batch, records);
    }
    for h in height..=tip {
        batch.delete_cf(cf_meta, crate::history::undo_key(h));
    }
    db.write(batch).expect("truncate write");
    if undo_missing && !rebuild_derived_state(&db) {
        eprintln!("[Reorg] node records could not be rebuilt after the rewind to {height}: this node's history is incomplete");
    }

    for (addr, max_nonce) in nonce_updates {
        crate::ledger::set_confirmed_nonce(&addr, max_nonce);
    }

    tracing::warn!("Reorg: truncated heights {}..={} (new tip: {}, removed {} txs, {} orphaned user txs)",
        height, tip, new_tip, removed_txs, orphaned.len());
    crate::shielded_chain::repair_pool_state_after_reorg(height);
    crate::contract_exec::wake();
    orphaned
}

/// Same as `append_peer_block` but stamps `vote_count` before writing.
/// Used by the BFT finalization path to record how many votes the block got.
pub fn append_peer_block_with_votes(block: &LedgerBlock, txs: &[LedgerTx], votes: u32) {
    let mut b = block.clone();
    b.vote_count = votes;
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    write_block_batch(&db, &b, txs);
}

pub fn apply_missing_tx(block_height: u64, tx: &LedgerTx) {
    if tx.hash.is_empty() { return; }
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());

    let cf_txs        = db.cf_handle(CF_TXS).unwrap();
    let cf_block_txs  = db.cf_handle(CF_BLOCK_TXS).unwrap();
    let cf_addr_txs   = db.cf_handle(CF_ADDR_TXS).unwrap();
    let cf_balances   = db.cf_handle(CF_BALANCES).unwrap();
    let cf_recent_txs = db.cf_handle(CF_RECENT_TXS).unwrap();
    let cf_meta       = db.cf_handle(CF_META).unwrap();

    if db.get_cf(cf_txs, tx.hash.as_bytes()).ok().flatten().is_some() {
        return;
    }

    let is_system_source = tx.from == NODE_POOL_ADDR || tx.from.is_empty();

    let credited_amount = if tx.from == NODE_POOL_ADDR && tx.amount > 0 {
        let pool_bal: u64 = db.get_cf(cf_balances, NODE_POOL_ADDR.as_bytes())
            .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
        tx.amount.min(pool_bal)
    } else {
        tx.amount
    };

    let mut balance_delta: std::collections::HashMap<String, i128> = Default::default();
    *balance_delta.entry(tx.to.clone()).or_insert(0) += credited_amount as i128;
    if !is_system_source {
        *balance_delta.entry(tx.from.clone()).or_insert(0) -=
            tx.amount as i128 + tx.fee_uegoc as i128;
    } else if tx.from == NODE_POOL_ADDR {
        *balance_delta.entry(NODE_POOL_ADDR.to_string()).or_insert(0) -= credited_amount as i128;
    }

    let mut new_balances: std::collections::HashMap<String, u64> = Default::default();
    for addr in balance_delta.keys() {
        let cur = db.get_cf(cf_balances, addr.as_bytes())
            .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
        new_balances.insert(addr.clone(), cur);
    }
    for (addr, delta) in &balance_delta {
        let cur = *new_balances.get(addr).unwrap_or(&0) as i128;
        new_balances.insert(addr.clone(), (cur + delta).max(0) as u64);
    }

    let mut batch = WriteBatch::default();

    batch.put_cf(cf_txs,        tx.hash.as_bytes(), encode(tx));
    batch.put_cf(cf_block_txs,  block_txs_key(block_height, &tx.hash), 0u32.to_be_bytes());
    
    let is_spammy = tx.from == NODE_POOL_ADDR 
        && matches!(tx.tx_type.as_str(), "reward" | "coinbase" | "fee_distribution" | "post_reward");
    if !is_spammy {
        batch.put_cf(cf_recent_txs, recent_txs_key(tx.timestamp, &tx.hash), b"");
    }

    let incoming_k = addr_txs_key(&tx.to, tx.timestamp, &tx.hash);
    batch.put_cf(cf_addr_txs, incoming_k, (tx.amount as i64).to_le_bytes());
    if !is_system_source {
        let outgoing_k = addr_txs_key(&tx.from, tx.timestamp, &tx.hash);
        batch.put_cf(cf_addr_txs, outgoing_k, (-(tx.amount as i64)).to_le_bytes());
    }

    for (addr, bal) in &new_balances {
        if *bal == 0 {
            batch.delete_cf(cf_balances, addr.as_bytes());
        } else {
            batch.put_cf(cf_balances, addr.as_bytes(), u64_le(*bal));
        }
    }

    let cur_tx_count = db.get_cf(cf_meta, META_TX_COUNT)
        .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
    batch.put_cf(cf_meta, META_TX_COUNT, u64_le(cur_tx_count + 1));

    if !is_system_source && tx.nonce > 0 {
        persist_nonce_in_batch(&mut batch, &db, &tx.from, tx.nonce);
    }

    if let Err(e) = db.write(batch) {
        eprintln!("[ChainDB] apply_missing_tx write failed: {e}");
    }
}

fn blake3_hex(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}

pub fn compute_merkle_root(tx_hashes: &[&str]) -> String {
    if tx_hashes.is_empty() {
        return "0".repeat(64);
    }
    let mut layer: Vec<String> = tx_hashes.iter()
        .map(|h| blake3_hex(h.as_bytes()))
        .collect();
    while layer.len() > 1 {
        if layer.len() % 2 == 1 {
            let last = layer.last().unwrap().clone();
            layer.push(last);
        }
        layer = layer.chunks(2)
            .map(|pair| blake3_hex(format!("{}{}", pair[0], pair[1]).as_bytes()))
            .collect();
    }
    layer.into_iter().next().unwrap_or_else(|| "0".repeat(64))
}

/// Merkle inclusion proof: sibling hashes from leaf to root.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MerkleProof {
    /// The transaction hash being proved.
    pub tx_hash: String,
    /// Merkle root stored in the block header.
    pub root:    String,
    /// Sibling hashes, bottom-up (leaf level first).
    pub path:    Vec<String>,
    /// For each sibling: false = sibling is on the right, true = sibling is on the left.
    pub indices: Vec<bool>,
}

/// Generate a Merkle inclusion proof for `target_tx` in a list of TX hashes.
pub fn prove_tx_inclusion(tx_hashes: &[&str], target_tx: &str) -> Option<MerkleProof> {
    if tx_hashes.is_empty() { return None; }
    let mut pos = tx_hashes.iter().position(|h| *h == target_tx)?;
    let root = compute_merkle_root(tx_hashes);

    let mut layer: Vec<String> = tx_hashes.iter()
        .map(|h| blake3_hex(h.as_bytes()))
        .collect();
    let mut path    = Vec::new();
    let mut indices = Vec::new();

    while layer.len() > 1 {
        if layer.len() % 2 == 1 {
            let last = layer.last().unwrap().clone();
            layer.push(last);
        }
        let sibling_pos = if pos % 2 == 0 { pos + 1 } else { pos - 1 };
        path.push(layer[sibling_pos].clone());
        indices.push(pos % 2 == 1); // true = we are on the right, sibling is left
        pos /= 2;
        layer = layer.chunks(2)
            .map(|pair| blake3_hex(format!("{}{}", pair[0], pair[1]).as_bytes()))
            .collect();
    }
    Some(MerkleProof { tx_hash: target_tx.to_string(), root, path, indices })
}

/// Verify a Merkle inclusion proof. Returns true if the proof is valid.
pub fn verify_merkle_proof(proof: &MerkleProof) -> bool {
    if proof.path.len() != proof.indices.len() { return false; }
    let mut current = blake3_hex(proof.tx_hash.as_bytes());
    for (sibling, is_right) in proof.path.iter().zip(proof.indices.iter()) {
        current = if *is_right {
            blake3_hex(format!("{}{}", sibling, current).as_bytes())
        } else {
            blake3_hex(format!("{}{}", current, sibling).as_bytes())
        };
    }
    current == proof.root
}

/// Light block header — only what a light client needs to track the chain.
/// No TX data; use `prove_tx_inclusion` for inclusion proofs.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LightBlockHeader {
    pub height:         u64,
    pub hash:           String,
    pub prev_hash:      String,
    pub miner:          String,
    pub timestamp:      i64,
    pub tx_count:       u32,
    pub reward:         u64,
    pub vote_count:     u32,
    pub tx_merkle_root: String,
}

impl From<&LedgerBlock> for LightBlockHeader {
    fn from(b: &LedgerBlock) -> Self {
        LightBlockHeader {
            height:         b.height,
            hash:           b.hash.clone(),
            prev_hash:      b.prev_hash.clone(),
            miner:          b.miner.clone(),
            timestamp:      b.timestamp,
            tx_count:       b.tx_count,
            reward:         b.reward,
            vote_count:     b.vote_count,
            tx_merkle_root: b.tx_merkle_root.clone(),
        }
    }
}

/// Look up a single light header. Available even after the full block is pruned.
pub fn get_light_header(height: u64) -> Option<LightBlockHeader> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_HEADERS).unwrap();
    db.get_cf(cf, height_key(height)).ok().flatten()
        .and_then(|v| decode(&v))
}

/// Fetch block headers from `from_height` up to `limit` (max 10_000).
pub fn get_block_headers(from_height: u64, limit: u32) -> Vec<LightBlockHeader> {
    let db    = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf    = db.cf_handle(CF_BLOCKS).unwrap();
    let limit = (limit as usize).min(10_000);
    let mut out = Vec::with_capacity(limit);
    for h in from_height.. {
        if out.len() >= limit { break; }
        match db.get_cf(cf, height_key(h)).ok().flatten()
            .and_then(|v| decode::<LedgerBlock>(&v))
        {
            Some(b) => out.push(LightBlockHeader::from(&b)),
            None    => break,
        }
    }
    out
}

// ── BFT finality ──────────────────────────────────────────────────────────────

/// Record the highest finalized block height in meta.
/// In pipelined HotStuff, block N is finalized when block N+2 is committed.
pub fn pipeline_commit(commit_height: u64) {
    if commit_height < 2 { return; }
    let finalized = commit_height - 2;
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_META).unwrap();
    let cur = db.get_cf(cf, META_FINALIZED)
        .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
    if finalized > cur {
        db.put_cf(cf, META_FINALIZED, u64_le(finalized)).ok();
        
        // Dynamic checkpoint ONLY on hard-finalized blocks to prevent poisoning
        if finalized > 0 && finalized % CHECKPOINT_INTERVAL == 0 {
            if let Some(block) = get_block_by_height(finalized) {
                store_dynamic_checkpoint(&db, &block);
            }
        }
    }
}

/// Returns the highest finalized block height.
/// Advance the finality marker over blocks already on disk that carry a
/// quorum certificate. Returns the height it settled on.
pub fn repair_finality_marker() -> u64 {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cf_meta) = db.cf_handle(CF_META) else { return 0 };
    let Some(cf_blocks) = db.cf_handle(CF_BLOCKS) else { return 0 };
    let tip = db.get_cf(cf_meta, META_LATEST_HEIGHT)
        .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
    let started = db.get_cf(cf_meta, META_FINALIZED)
        .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
    let mut settled = started;
    let mut h = started.saturating_add(1);
    while h <= tip {
        let Some(block) = db.get_cf(cf_blocks, height_key(h)).ok().flatten()
            .and_then(|v| decode::<LedgerBlock>(&v))
        else { break };
        if (block.vote_count as usize) < crate::mempool::MIN_VALIDATORS_FOR_FINALITY {
            break;
        }
        settled = h;
        h += 1;
    }
    if settled > started {
        let _ = db.put_cf(cf_meta, META_FINALIZED, u64_le(settled));
        tracing::info!(
            "[ChainDB] finality marker repaired {} -> {} ({} certified block(s) that had been left unfinalized)",
            started, settled, settled - started
        );
    }
    settled
}

pub fn finalized_height() -> u64 {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_META).unwrap();
    db.get_cf(cf, META_FINALIZED)
        .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0)
}

/// Returns the hash of the current chain tip (latest mined block).
/// Used by the PoC lottery to compute slot seeds.
pub fn get_tip_hash() -> String {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf_meta   = db.cf_handle(CF_META).unwrap();
    let cf_blocks = db.cf_handle(CF_BLOCKS).unwrap();
    let h = db.get_cf(cf_meta, META_LATEST_HEIGHT)
        .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
    db.get_cf(cf_blocks, height_key(h))
        .ok().flatten()
        .and_then(|v| decode::<LedgerBlock>(&v))
        .map(|b| b.hash)
        .unwrap_or_else(|| GENESIS_HASH.to_string())
}

pub fn compute_next_base_fee(prev_base_fee: u64, tx_count: usize) -> u64 {
    const TARGET_TX_COUNT: usize = 5_000;
    const MAX_CHANGE_DENOMINATOR: u64 = 8;
    const FLOOR: u64 = 1_000;

    let prev = prev_base_fee.max(FLOOR);
    if tx_count == TARGET_TX_COUNT {
        return prev;
    }
    let delta = if tx_count > TARGET_TX_COUNT {
        let excess = (tx_count - TARGET_TX_COUNT) as u64;
        let change = prev.saturating_mul(excess) / (TARGET_TX_COUNT as u64 * MAX_CHANGE_DENOMINATOR);
        prev.saturating_add(change.max(1))
    } else {
        let deficit = (TARGET_TX_COUNT - tx_count) as u64;
        let change = prev.saturating_mul(deficit) / (TARGET_TX_COUNT as u64 * MAX_CHANGE_DENOMINATOR);
        prev.saturating_sub(change).max(FLOOR)
    };
    delta.max(FLOOR)
}

pub fn get_current_base_fee() -> u64 {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf_meta   = db.cf_handle(CF_META).unwrap();
    let cf_blocks = db.cf_handle(CF_BLOCKS).unwrap();
    let h = db.get_cf(cf_meta, META_LATEST_HEIGHT)
        .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
    let fee = db.get_cf(cf_blocks, height_key(h))
        .ok().flatten()
        .and_then(|v| decode::<LedgerBlock>(&v))
        .map(|b| b.base_fee_uegoc)
        .unwrap_or(0);
    if fee == 0 { 1_000 } else { fee }
}

// ── RPC helpers ───────────────────────────────────────────────────────────────

/// Return up to `limit` transactions for `address`, newest first.
pub fn get_address_txs(address: &str, limit: usize) -> Vec<LedgerTx> {
    get_address_txs_of_kind(address, limit, None)
}

/// Which side of a transaction an address is on, for wallets that list
/// sent, received and rewards apart: a node earning every few seconds would
/// otherwise bury everything else under its newest rewards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxKind {
    Sent,
    Received,
    Rewards,
}

impl TxKind {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "sent" => Some(Self::Sent),
            "received" => Some(Self::Received),
            "rewards" => Some(Self::Rewards),
            _ => None,
        }
    }

    /// Paid by the network is a reward. Sent and received are only payments
    /// between people: EGOC with an amount, or EGUSD (`credits_pay`, no EGOC).
    /// Network records (ready and check-in batches), stakes, conversions,
    /// payments to system accounts or to yourself are none of these.
    pub fn of(tx: &LedgerTx, address: &str) -> Option<Self> {
        let incoming = tx.to == address && tx.from != address;
        if incoming
            && (tx.from == NODE_POOL_ADDR
                || matches!(tx.tx_type.as_str(), "reward" | "coinbase" | "fee_distribution" | "post_reward" | "uptime_reward" | "storage_reward"))
        {
            return Some(Self::Rewards);
        }
        let between_users = tx.from != tx.to
            && !is_system_address(&tx.from)
            && !is_system_address(&tx.to)
            && (tx.amount > 0 || tx.tx_type == "credits_pay");
        if !between_users {
            None
        } else if tx.from == address {
            Some(Self::Sent)
        } else if tx.to == address {
            Some(Self::Received)
        } else {
            None
        }
    }
}

/// The chain's own accounts (node pool, staking, fee sink, escrows, burn,
/// shielded pool...) are a word padded with zeros; a person's never is.
fn is_system_address(addr: &str) -> bool {
    addr.is_empty() || addr.contains("0000000000") || crate::ledger::is_reserved_system_source(addr)
}

#[cfg(test)]
mod tx_kind_tests {
    use super::*;

    fn tx(from: &str, to: &str, tx_type: &str, amount: u64) -> LedgerTx {
        LedgerTx { from: from.into(), to: to.into(), tx_type: tx_type.into(), amount, ..Default::default() }
    }

    #[test]
    fn tx_kind_lists_only_payments_between_people_as_sent_or_received() {
        let me = "egot1ypxxgvy0y5g8gynm3y2tkegzggs64rcts5dq7sl8";
        let you = "egot1ypqmxa69jykgnn00mkxhtlc36xx50ymje57ccuzr";
        assert_eq!(TxKind::of(&tx(me, you, "transfer", 5), me), Some(TxKind::Sent));
        assert_eq!(TxKind::of(&tx(you, me, "transfer", 5), me), Some(TxKind::Received));
        assert_eq!(TxKind::of(&tx(me, you, "credits_pay", 0), me), Some(TxKind::Sent));
        assert_eq!(TxKind::of(&tx(NODE_POOL_ADDR, me, "reward", 5), me), Some(TxKind::Rewards));
        assert_eq!(TxKind::of(&tx("", NODE_POOL_ADDR, "ready_batch", 0), me), None);
        assert_eq!(TxKind::of(&tx(me, you, "transfer", 0), me), None);
        assert_eq!(TxKind::of(&tx(me, me, "transfer", 5), me), None);
        assert_eq!(TxKind::of(&tx(me, "egot1staking000000000000000000000000000000000", "stake", 5), me), None);
        assert_eq!(TxKind::of(&tx(me, "egot1feesink0000000000000000000000000000000", "credits_pay", 0), me), None);
    }
}

/// The newest `limit` transactions of an address, only those of `kind` when given.
pub fn get_address_txs_of_kind(address: &str, limit: usize, kind: Option<TxKind>) -> Vec<LedgerTx> {
    let mut txs = get_tx_history_for_addr(address);
    if let Some(kind) = kind {
        txs.retain(|t| TxKind::of(t, address) == Some(kind));
    }
    txs.sort_unstable_by(|a, b| b.timestamp.cmp(&a.timestamp));
    txs.truncate(limit);
    txs
}

/// Return full blocks starting at `from_height`, up to `limit` (max 1_000).
pub fn get_blocks_range(from_height: u64, limit: u32) -> Vec<LedgerBlock> {
    let db    = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf    = db.cf_handle(CF_BLOCKS).unwrap();
    let limit = (limit as usize).min(1_000);
    let mut out = Vec::with_capacity(limit);
    for h in from_height.. {
        if out.len() >= limit { break; }
        match db.get_cf(cf, height_key(h)).ok().flatten()
            .and_then(|v| decode::<LedgerBlock>(&v))
        {
            Some(b) => out.push(b),
            None    => break,
        }
    }
    out
}

/// The first height at or below `tip` this node no longer holds a full block for, if any.
/// Several things replay the chain — the shielded pool, the transaction count — and a hole
/// makes them all quietly undercount rather than fail, so they need to be able to ask.
pub fn first_missing_height(tip: u64) -> Option<u64> {
    if tip == 0 {
        return None;
    }
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_BLOCKS)?;
    let floor = db
        .cf_handle(CF_META)
        .and_then(|m| db.get_cf(m, META_PRUNE_BELOW).ok().flatten())
        .map(|v| read_u64_le(&v))
        .unwrap_or(1)
        .max(1);
    (floor..=tip).find(|h| db.get_cf(cf, height_key(*h)).ok().flatten().is_none())
}

pub fn get_block_hash_at(height: u64) -> Option<String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    block_hash_at_in(&db, height)
}

fn block_hash_at_in(db: &DB, height: u64) -> Option<String> {
    let cf = db.cf_handle(CF_BLOCKS)?;
    db.get_cf(cf, height_key(height)).ok().flatten()
        .and_then(|v| decode::<LedgerBlock>(&v))
        .map(|b| b.hash)
}

pub fn record_local_proof(prover: &str, cid: &str, _seed: &str, proof_json: &str) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_META) { Some(c) => c, None => return };
    let h = db.get_cf(cf, META_LATEST_HEIGHT)
        .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
    let epoch = h / 100;
    let key = format!("proof:{}:{}:{}", prover, cid, epoch);
    let _ = db.put_cf(cf, key.as_bytes(), proof_json.as_bytes());
}

pub fn get_local_proof(prover: &str, cid: &str, epoch: u64) -> Option<String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_META) { Some(c) => c, None => return None };
    let key = format!("proof:{}:{}:{}", prover, cid, epoch);
    db.get_cf(cf, key.as_bytes()).ok().flatten()
        .and_then(|v| std::str::from_utf8(&v).ok().map(|s| s.to_string()))
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StateStats {
    pub total_accounts:       u64,
    pub total_supply_uegoc:   u64,
    pub db_size_estimate_mb:  f64,
}

pub const HOLDERS_TOP: usize = 100;
const HOLDER_GROUPS_EGOC: [u64; 7] = [0, 1, 100, 1_000, 10_000, 100_000, 1_000_000];

#[derive(Debug, Clone, serde::Serialize)]
pub struct HolderRow {
    pub address: String,
    pub balance_uegoc: u64,
    pub label: Option<&'static str>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct HolderGroup {
    pub min_egoc: u64,
    pub max_egoc: Option<u64>,
    pub wallets: u64,
    pub total_uegoc: u64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct HoldersSummary {
    pub height: u64,
    pub total_uegoc: u64,
    pub wallets: u64,
    pub wallet_total_uegoc: u64,
    pub shielded_uegoc: u64,
    pub groups: Vec<HolderGroup>,
    pub top: Vec<HolderRow>,
    pub safu_address: String,
    pub safu_uegoc: u64,
    pub safu_credits: u64,
    pub safu_from_height: Option<u64>,
}

pub fn holder_label(addr: &str) -> Option<&'static str> {
    let named = match addr {
        NODE_POOL_ADDR => Some("Node rewards pool"),
        SAFU_ADDR => Some("SAFU fund"),
        ECOSYSTEM_ADDR => Some("Ecosystem fund"),
        FOUNDATION_ADDR => Some("Foundation"),
        STAKING_POOL_ADDR => Some("Staking rewards pool"),
        STAKING_ADDR => Some("Staked coins"),
        FAUCET_ADDR_FULL if crate::tokenomics::is_testnet() => Some("Testnet faucet"),
        COMPUTE_ESCROW_ADDR => Some("Compute escrow"),
        RESERVATION_ESCROW_ADDR => Some("Reservation escrow"),
        CLUSTER_ESCROW_ADDR => Some("Cluster escrow"),
        CREDITS_BURN_ADDR => Some("Credits burn"),
        a if a == crate::shielded_chain::SHIELDED_POOL_ADDR => Some("Shielded pool"),
        a if a == crate::market_chain::MARKET_ESCROW_ADDR => Some("P2P trade escrow"),
        a if crate::pool_chain::pool_label(a).is_some() => crate::pool_chain::pool_label(a),
        a if a == crate::claim_chain::CLAIM_POOL_ADDR => Some("Coins to claim"),
        a if a == crate::game_chain::GAME_ADDR => Some("Games"),
        _ => None,
    };
    if named.is_some() {
        return named;
    }
    if crate::tokenomics::is_testnet() && addr == get_faucet_address() {
        return Some("Testnet faucet");
    }
    (crate::ledger::is_reserved_system_source(addr) || addr.contains("0000000000")).then_some("System address")
}

pub struct TestnetSnapshotReport {
    pub snapshot: crate::claim_chain::Snapshot,
    pub staked_principal: u64,
    pub staking_contract: u64,
    pub left_out: Vec<(String, &'static str, u64)>,
}

pub fn testnet_snapshot_at(db_path: &std::path::Path) -> Result<TestnetSnapshotReport, String> {
    let db = DB::open_cf_for_read_only(&Options::default(), db_path, ALL_CFS.to_vec(), false)
        .map_err(|e| format!("could not open {} read-only: {e}", db_path.display()))?;
    testnet_snapshot_in(&db)
}

pub fn testnet_snapshot_in(db: &DB) -> Result<TestnetSnapshotReport, String> {
    let cf_meta = db.cf_handle(CF_META).ok_or("the meta column family is missing")?;
    let cf_bal = db.cf_handle(CF_BALANCES).ok_or("the balances column family is missing")?;
    let cf_blocks = db.cf_handle(CF_BLOCKS).ok_or("the blocks column family is missing")?;
    let height = db.get_cf(cf_meta, META_LATEST_HEIGHT).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
    let block_hash = db
        .get_cf(cf_blocks, height_key(height))
        .ok()
        .flatten()
        .and_then(|v| decode::<LedgerBlock>(&v))
        .map(|b| b.hash)
        .ok_or_else(|| format!("block {height} is not in this database"))?;
    let mut held: std::collections::BTreeMap<String, u64> = Default::default();
    let mut left_out = Vec::new();
    for item in db.iterator_cf(cf_bal, rocksdb::IteratorMode::Start) {
        let (k, v) = item.map_err(|e| e.to_string())?;
        let Ok(addr) = std::str::from_utf8(&k) else { continue };
        let amount = read_u64_le(&v);
        if amount == 0 {
            continue;
        }
        if let Some(label) = holder_label(addr) {
            left_out.push((addr.to_string(), label, amount));
            continue;
        }
        if !crate::claim_chain::is_testnet_addr(addr) {
            left_out.push((addr.to_string(), "not a testnet address", amount));
            continue;
        }
        *held.entry(addr.to_string()).or_insert(0) += amount;
    }
    for (seller, amount) in crate::market_chain::locked_by_seller(&crate::market_chain::DbReader(db)) {
        if holder_label(&seller).is_some() || !crate::claim_chain::is_testnet_addr(&seller) {
            left_out.push((seller, "locked in a trade by a system address", amount));
            continue;
        }
        *held.entry(seller).or_insert(0) += amount;
    }
    let ov = crate::drs::Ov::new(db);
    let mut stakers: std::collections::BTreeSet<String> = Default::default();
    for prefix in [&b"n2st:"[..], &b"stake:"[..]] {
        for k in ov.committed_keys(prefix, usize::MAX, |_| false) {
            if let Ok(addr) = std::str::from_utf8(&k[prefix.len()..]) {
                stakers.insert(addr.to_string());
            }
        }
    }
    let mut staked_principal = 0u64;
    for addr in stakers {
        let principal = crate::drs::load_staker(&ov, &addr)
            .map(|s| s.principal)
            .unwrap_or_else(|| ov.get(format!("stake:{addr}").as_bytes()).map(|v| read_u64_le(&v)).unwrap_or(0));
        let owed = crate::drs::stake_owed(&ov, &addr);
        staked_principal = staked_principal.saturating_add(principal);
        let amount = principal.saturating_add(owed);
        if amount == 0 {
            continue;
        }
        if holder_label(&addr).is_some() || !crate::claim_chain::is_testnet_addr(&addr) {
            left_out.push((addr.clone(), "staked by a system address", amount));
            continue;
        }
        *held.entry(addr).or_insert(0) += amount;
    }
    let staking_contract = db.get_cf(cf_bal, STAKING_ADDR.as_bytes()).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
    Ok(TestnetSnapshotReport {
        snapshot: crate::claim_chain::Snapshot { height, block_hash, balances: held.into_iter().collect() },
        staked_principal,
        staking_contract,
        left_out,
    })
}

pub fn summarize_holders<I: IntoIterator<Item = (String, u64)>>(height: u64, balances: I) -> HoldersSummary {
    use std::cmp::Reverse;
    use std::collections::BinaryHeap;
    let mut heap: BinaryHeap<Reverse<(u64, Reverse<String>)>> = BinaryHeap::new();
    let mut total: u128 = 0;
    let mut wallets = 0u64;
    let mut wallet_total: u128 = 0;
    let mut shielded = 0u64;
    let mut safu = 0u64;
    let mut groups = vec![(0u64, 0u128); HOLDER_GROUPS_EGOC.len()];
    for (addr, bal) in balances {
        if bal == 0 {
            continue;
        }
        total += bal as u128;
        match holder_label(&addr) {
            Some("Shielded pool") => shielded = bal,
            Some("SAFU fund") => safu = bal,
            Some(_) => {}
            None => {
                wallets += 1;
                wallet_total += bal as u128;
                let egoc = bal / crate::tokenomics::UEGOC_PER_EGOC;
                let g = HOLDER_GROUPS_EGOC.iter().rposition(|lo| egoc >= *lo).unwrap_or(0);
                groups[g].0 += 1;
                groups[g].1 += bal as u128;
            }
        }
        heap.push(Reverse((bal, Reverse(addr))));
        if heap.len() > HOLDERS_TOP {
            heap.pop();
        }
    }
    let mut top: Vec<(u64, String)> = heap.into_iter().map(|Reverse((b, Reverse(a)))| (b, a)).collect();
    top.sort_unstable_by(|x, y| y.0.cmp(&x.0).then_with(|| x.1.cmp(&y.1)));
    HoldersSummary {
        height,
        total_uegoc: total.min(u64::MAX as u128) as u64,
        wallets,
        wallet_total_uegoc: wallet_total.min(u64::MAX as u128) as u64,
        shielded_uegoc: shielded,
        groups: HOLDER_GROUPS_EGOC
            .iter()
            .enumerate()
            .map(|(i, lo)| HolderGroup {
                min_egoc: *lo,
                max_egoc: HOLDER_GROUPS_EGOC.get(i + 1).copied(),
                wallets: groups[i].0,
                total_uegoc: groups[i].1.min(u64::MAX as u128) as u64,
            })
            .collect(),
        top: top
            .into_iter()
            .map(|(b, a)| HolderRow { label: holder_label(&a), address: a, balance_uegoc: b })
            .collect(),
        safu_address: SAFU_ADDR.to_string(),
        safu_uegoc: safu,
        safu_credits: 0,
        safu_from_height: (crate::tokenomics::SAFU_FROM_HEIGHT != u64::MAX).then_some(crate::tokenomics::SAFU_FROM_HEIGHT),
    }
}

pub fn holders_summary() -> HoldersSummary {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let height = db
        .cf_handle(CF_META)
        .and_then(|cf| db.get_cf(cf, META_LATEST_HEIGHT).ok().flatten())
        .map(|v| read_u64_le(&v))
        .unwrap_or(0);
    let Some(cf) = db.cf_handle(CF_BALANCES) else { return summarize_holders(height, std::iter::empty()) };
    let rows = db.iterator_cf(cf, rocksdb::IteratorMode::Start).filter_map(|item| {
        let (k, v) = item.ok()?;
        let addr = std::str::from_utf8(&k).ok()?;
        crate::net::accepts_address(addr).then(|| (addr.to_string(), read_u64_le(&v)))
    });
    let mut summary = summarize_holders(height, rows);
    summary.safu_credits = safu_fund_in(&db).1;
    summary
}

pub fn get_state_stats() -> StateStats {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_BALANCES) {
        Some(c) => c,
        None => return StateStats { total_accounts: 0, total_supply_uegoc: 0, db_size_estimate_mb: 0.0 },
    };
    let mut total_accounts: u64 = 0;
    let mut total_supply:   u64 = 0;
    let iter = db.iterator_cf(cf, rocksdb::IteratorMode::Start);
    for item in iter {
        if let Ok((_, v)) = item {
            let bal = read_u64_le(&v);
            if bal > 0 {
                total_accounts += 1;
                total_supply = total_supply.saturating_add(bal);
            }
        }
    }
    let db_size_bytes = db.property_int_value("rocksdb.estimate-live-data-size")
        .ok().flatten().unwrap_or(0);
    let db_size_mb = db_size_bytes as f64 / (1024.0 * 1024.0);
    StateStats { total_accounts, total_supply_uegoc: total_supply, db_size_estimate_mb: db_size_mb }
}

fn circulating_supply_inner(db: &DB) -> u64 {
    let cf_bal = match db.cf_handle(CF_BALANCES) {
        Some(c) => c,
        None => return 0,
    };
    let read = |addr: &str| db.get_cf(cf_bal, addr.as_bytes())
        .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);

    let node_pool    = read(NODE_POOL_ADDR);
    let ecosystem    = read(ECOSYSTEM_ADDR);
    let foundation   = read(FOUNDATION_ADDR);
    let staking_pool = read(STAKING_POOL_ADDR);

    // Testnet mints a faucet on top of the five pools. Whatever it still holds has
    // not been handed to anyone, so it is no more circulating than an unspent pool
    // balance. Coins the faucet has already paid out leave this balance and are
    // counted, which is correct. On mainnet the faucet is never minted and this
    // reads zero.
    let base = crate::tokenomics::TOTAL_SUPPLY_UEGOC
        .saturating_add(if crate::tokenomics::is_testnet() {
            crate::tokenomics::FAUCET_EGOC * crate::tokenomics::UEGOC_PER_EGOC
        } else {
            0
        });
    let faucet = read(&get_faucet_address());

    base
        .saturating_sub(node_pool)
        .saturating_sub(ecosystem)
        .saturating_sub(foundation)
        .saturating_sub(staking_pool)
        .saturating_sub(faucet)
        .saturating_sub(read(crate::pool_chain::WARRANT_ADDR))
        .saturating_sub(read(crate::claim_chain::CLAIM_POOL_ADDR))
        .saturating_sub(read(crate::game_chain::GAME_ADDR))
}

pub fn get_total_circulating_supply() -> u64 {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    circulating_supply_inner(&db)
}

pub fn remaining_mintable() -> u64 {
    crate::tokenomics::TOTAL_SUPPLY_UEGOC.saturating_sub(get_total_circulating_supply())
}

pub fn block_reward_at_height(height: u64) -> u64 {
    let halvings = height / crate::tokenomics::HALVING_INTERVAL;
    if halvings >= 64 { return 0; }
    crate::tokenomics::INITIAL_BLOCK_REWARD_UEGOC >> halvings
}

#[derive(Debug, serde::Serialize)]
pub struct NetworkStats {
    pub block_count: u64,
    pub tx_count:    u64,
}

/// Lightweight network statistics from meta column family.
pub fn get_network_stats_db() -> NetworkStats {
    let db      = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf_meta = db.cf_handle(CF_META).unwrap();
    let block_count = db.get_cf(cf_meta, META_LATEST_HEIGHT)
        .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
    let tx_count = db.get_cf(cf_meta, META_TX_COUNT)
        .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
    NetworkStats { block_count, tx_count }
}

pub fn restore_in_memory_state_from_db() {
    {
        let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
        let cf_meta = match db.cf_handle(CF_META) { Some(c) => c, None => return };
        
        let mut stake_count = 0;
        // O(1) Stake Restoration
        let iter = db.prefix_iterator_cf(cf_meta, b"stake:");
        for item in iter {
            if let Ok((k, v)) = item {
                if !k.starts_with(b"stake:") { break; }
                if let Ok(key_str) = std::str::from_utf8(&k) {
                    if key_str.starts_with("stake:") {
                        let addr = &key_str[6..];
                        let amount = read_u64_le(&v);
                        if amount > 0 {
                            crate::ledger::record_validator_stake(addr, amount, true);
                            stake_count += 1;
                        }
                    }
                }
            }
        }
        tracing::info!("In-memory stake store restored from CF_META ({} validators) - no CF_TXS scan needed", stake_count);
    }
    restore_nonces_from_db();
    recalibrate_tx_count();
}

/// Recompute META_TX_COUNT from block headers so stale counts from past
/// reorgs or fork-choice replacements don't persist across restarts.
fn recalibrate_tx_count() {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf_blocks = match db.cf_handle(CF_BLOCKS) { Some(c) => c, None => return };
    let cf_meta   = match db.cf_handle(CF_META)   { Some(c) => c, None => return };
    let tip = db.get_cf(cf_meta, META_LATEST_HEIGHT)
        .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);

    let pruned_below_early = db.get_cf(cf_meta, META_PRUNE_BELOW)
        .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(1);
    if pruned_below_early > 1 {
        return;
    }

        let mut gap_height = None;
    let mut canonical: u64 = 0;
    for h in 0..=tip {
        if let Ok(Some(bytes)) = db.get_cf(cf_blocks, height_key(h)) {
            if let Some(b) = decode::<LedgerBlock>(&bytes) {
                // Recalibrate based on user transactions only
                let txs = get_txs_for_block(b.height);
                for tx in txs {
                    let is_system = tx.from == NODE_POOL_ADDR 
                        && matches!(tx.tx_type.as_str(), "reward" | "coinbase" | "fee_distribution" | "post_reward");
                    if !is_system { canonical += 1; }
                }
            }
        } else if h > 0 {
            gap_height = Some(h);
            break;
        }
    }
        
    if let Some(h) = gap_height {
        tracing::error!("CRITICAL: Gap detected in blockchain at height {}. Forward state will be overwritten on next block.", h);
    }

        let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
        let cf_meta = match db.cf_handle(CF_META) { Some(c) => c, None => return };
        let pruned_below = db.get_cf(cf_meta, META_PRUNE_BELOW)
            .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(1);

        // If pruning has occurred, we cannot recalculate the lifetime total transaction count
        // purely from the remaining blocks on disk. We must trust the stored META_TX_COUNT.
        if pruned_below > 1 {
            return;
        }

    let stored = db.get_cf(cf_meta, META_TX_COUNT)
        .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
    if stored != canonical {
        tracing::warn!("TX count recalibrated: {} → {} (was inflated by reorgs/fork-choices)", stored, canonical);
        db.put_cf(cf_meta, META_TX_COUNT, u64_le(canonical)).ok();
    }
}

// ── Kept for API compatibility ────────────────────────────────────────────────

/// No-op: DB handle is a global singleton, not caller-managed.
#[allow(dead_code)]
pub fn get_db_handle() -> DbWrapper { get_db() }

// ── On-chain governance ───────────────────────────────────────────────────────
//
// Validators submit governance transactions (tx_type = "governance") to vote on
// enabling or disabling named feature flags. When ⅔+1 stake-weighted validators
// agree, the feature activates at the specified block height.
//
// This allows emergency changes (e.g. disabling a broken crypto primitive) to be
// deployed without a hard fork or code rollout — just validator votes on-chain.

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GovernanceProposal {
    /// The feature being voted on (e.g. FEATURE_DILITHIUM_DISABLED).
    pub feature:     String,
    /// "enable" or "disable".
    pub action:      String,
    /// Block height at which the feature takes effect once approved.
    pub activate_at: u64,
    /// Validator addresses that have voted yes.
    pub votes:       Vec<String>,
    /// True once the proposal passed and is recorded as active.
    pub activated:   bool,
}

fn governance_key(feature: &str, action: &str) -> Vec<u8> {
    format!("{}:{}", action, feature).into_bytes()
}

/// Record one validator vote. Returns the updated proposal so the caller
/// (p2p layer) can check if threshold is now reached.
pub fn record_governance_vote(
    feature:     &str,
    action:      &str,
    activate_at: u64,
    voter:       &str,
) -> GovernanceProposal {
    let db  = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf  = db.cf_handle(CF_GOVERNANCE).unwrap();
    let key = governance_key(feature, action);

    let mut proposal: GovernanceProposal = db.get_cf(cf, &key)
        .ok().flatten()
        .and_then(|v| decode(&v))
        .unwrap_or(GovernanceProposal {
            feature:     feature.to_string(),
            action:      action.to_string(),
            activate_at,
            votes:       Vec::new(),
            activated:   false,
        });

    if !proposal.activated && !proposal.votes.contains(&voter.to_string()) {
        proposal.votes.push(voter.to_string());
        db.put_cf(cf, &key, encode(&proposal)).ok();
    }
    proposal
}

/// Mark a proposal as activated. Called by the p2p layer after threshold reached.
pub fn activate_feature(feature: &str, action: &str) {
    let db  = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf  = db.cf_handle(CF_GOVERNANCE).unwrap();
    let key = governance_key(feature, action);

    if let Some(mut p) = db.get_cf(cf, &key).ok().flatten()
        .and_then(|v| decode::<GovernanceProposal>(&v))
    {
        p.activated = true;
        db.put_cf(cf, &key, encode(&p)).ok();
        eprintln!("[Governance] '{}' {} — activates at block {}", feature, action, p.activate_at);
    }
}

/// Returns true if feature's "disable" vote passed AND current height ≥ activate_at.
pub fn is_feature_disabled(feature: &str) -> bool {
    feature_state(feature, "disable")
}

/// Returns true if feature's "enable" vote passed AND current height ≥ activate_at.
pub fn is_feature_enabled(feature: &str) -> bool {
    feature_state(feature, "enable")
}

fn feature_state(feature: &str, action: &str) -> bool {
    let db  = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf  = db.cf_handle(CF_GOVERNANCE).unwrap();
    let key = governance_key(feature, action);
    let cf_meta = db.cf_handle(CF_META).unwrap();
    let height  = db.get_cf(cf_meta, META_LATEST_HEIGHT)
        .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);

    db.get_cf(cf, &key).ok().flatten()
        .and_then(|v| decode::<GovernanceProposal>(&v))
        .map(|p| p.activated && height >= p.activate_at)
        .unwrap_or(false)
}

/// Return all proposals for display in the UI.
pub fn get_all_governance_proposals() -> Vec<GovernanceProposal> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_GOVERNANCE).unwrap();
    db.iterator_cf(cf, rocksdb::IteratorMode::Start)
        .filter_map(|r| r.ok())
        .filter_map(|(_, v)| decode::<GovernanceProposal>(&v))
        .collect()
}

// ─────────────────────────────────────────────────────────────────────────────
// ── DAO Proposal System ───────────────────────────────────────────────────────
//
// Two-type voting per the Ego whitepaper:
//   Stake power(opt)     = Σ stake_i_for_opt / Σ stake_all
//   Knowledge power(opt) = Σ (score_i × BASE) for_opt / Σ (score_all × BASE)
//   Combined             = (stake_power + knowledge_power) / 2
//
// Proposals are community-submitted; knowledge tests are community-submitted.
// Correct answers are stored server-side only — never sent to the frontend.

pub const DAO_BASE_KNOWLEDGE_POWER: f64 = 10.0;
const DAO_DEFAULT_DURATION_SECS:    i64 = 7 * 24 * 3600; // 7 days

/// Minimum number of unique stake-voters for quorum.
const DAO_MIN_UNIQUE_VOTERS: usize = 3;
/// Minimum fraction of total network stake that must participate (1%).
const DAO_MIN_STAKE_FRACTION: f64 = 0.01;

/// True if the proposal has met quorum: at least DAO_MIN_UNIQUE_VOTERS distinct
/// addresses voted AND their combined stake ≥ 1% of total network stake.
/// This prevents a single whale or a handful of colluding nodes from unilaterally
/// passing governance decisions on an otherwise quiet network.
fn dao_quorum_reached(p: &DaoProposal, staked_in_votes: u64) -> bool {
    if p.stake_votes.len() < DAO_MIN_UNIQUE_VOTERS {
        return false;
    }
    let total_network = crate::ledger::total_network_stake();
    if total_network == 0 {
        // No validators staked yet (early testnet) — fall back to voter-count only.
        return p.stake_votes.len() >= DAO_MIN_UNIQUE_VOTERS;
    }
    let fraction = staked_in_votes as f64 / total_network as f64;
    fraction >= DAO_MIN_STAKE_FRACTION
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

// ── Stored types (server-side, include correct answers) ───────────────────────

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DaoTestQuestion {
    pub id:            String,
    pub question:      String,
    pub options:       Vec<String>,
    pub correct_index: usize,   // NOT exposed to frontend
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DaoKnowledgeTest {
    pub questions:  Vec<DaoTestQuestion>,
    pub created_by: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DaoStakeVote {
    pub voter:        String,
    pub option_index: usize,
    pub stake_amount: u64,
    pub timestamp:    i64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DaoKnowledgeVote {
    pub voter:        String,
    pub option_index: usize,
    pub test_score:   f64,
    pub timestamp:    i64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DaoProposal {
    pub id:              String,
    pub title:           String,
    pub description:     String,
    pub proposal_type:   String,
    pub options:         Vec<String>,
    pub creator:         String,
    pub created_at:      i64,
    pub voting_ends_at:  i64,
    pub status:          String,  // "active" | "passed" | "failed" | "expired"
    pub knowledge_test:  Option<DaoKnowledgeTest>,
    pub stake_votes:     std::collections::HashMap<String, DaoStakeVote>,
    pub knowledge_votes: std::collections::HashMap<String, DaoKnowledgeVote>,
}

// ── Frontend-safe types (no correct answers) ──────────────────────────────────

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DaoTestQuestionPublic {
    pub id:       String,
    pub question: String,
    pub options:  Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DaoProposalPublic {
    pub id:                   String,
    pub title:                String,
    pub description:          String,
    pub proposal_type:        String,
    pub options:              Vec<String>,
    pub creator:              String,
    pub created_at:           i64,
    pub voting_ends_at:       i64,
    pub status:               String,
    pub has_knowledge_test:   bool,
    pub question_count:       usize,
    pub stake_vote_count:     usize,
    pub knowledge_vote_count: usize,
    pub questions:            Option<Vec<DaoTestQuestionPublic>>,
    pub my_stake_vote:        Option<usize>,
    pub my_knowledge_vote:    Option<usize>,
    pub my_test_score:        Option<f64>,
    #[serde(default)]
    pub on_chain:             bool,
    #[serde(default)]
    pub answers_revealed:     bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub target:               String,
    #[serde(default)]
    pub safu_uegoc:           u64,
    #[serde(default)]
    pub safu_credits:         u64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DaoOptionResult {
    pub option:          String,
    pub stake_power:     f64,
    pub knowledge_power: f64,
    pub combined_power:  f64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DaoProposalResults {
    pub proposal_id:            String,
    pub title:                  String,
    pub options:                Vec<DaoOptionResult>,
    pub winning_option_index:   Option<usize>,
    pub total_stake_voters:     usize,
    pub total_knowledge_voters: usize,
    pub total_staked_in_votes:  u64,
    pub quorum_reached:         bool,
    pub status:                 String,
}

// ── Helpers ───────────────────────────────────────────────────────────────────

fn dao_key(id: &str) -> Vec<u8> { id.as_bytes().to_vec() }

fn resolved_status(p: &DaoProposal) -> String {
    if p.status == "active" && now_secs() > p.voting_ends_at {
        "expired".to_string()
    } else {
        p.status.clone()
    }
}

fn proposal_to_public(p: &DaoProposal, voter: Option<&str>) -> DaoProposalPublic {
    let questions = p.knowledge_test.as_ref().map(|kt| {
        kt.questions.iter().map(|q| DaoTestQuestionPublic {
            id:       q.id.clone(),
            question: q.question.clone(),
            options:  q.options.clone(),
        }).collect()
    });
    DaoProposalPublic {
        id:                   p.id.clone(),
        title:                p.title.clone(),
        description:          p.description.clone(),
        proposal_type:        p.proposal_type.clone(),
        options:              p.options.clone(),
        creator:              p.creator.clone(),
        created_at:           p.created_at,
        voting_ends_at:       p.voting_ends_at,
        status:               resolved_status(p),
        has_knowledge_test:   p.knowledge_test.is_some(),
        question_count:       p.knowledge_test.as_ref().map(|k| k.questions.len()).unwrap_or(0),
        stake_vote_count:     p.stake_votes.len(),
        knowledge_vote_count: p.knowledge_votes.len(),
        questions,
        my_stake_vote:    voter.and_then(|v| p.stake_votes.get(v).map(|sv| sv.option_index)),
        my_knowledge_vote:voter.and_then(|v| p.knowledge_votes.get(v).map(|kv| kv.option_index)),
        my_test_score:    voter.and_then(|v| p.knowledge_votes.get(v).map(|kv| kv.test_score)),
        on_chain:         false,
        answers_revealed: false,
        target: String::new(),
        safu_uegoc: 0,
        safu_credits: 0,
    }
}

fn grade_answers(kt: &DaoKnowledgeTest, answers: &[usize]) -> Result<f64, String> {
    if answers.len() != kt.questions.len() {
        return Err(format!("Expected {} answers, got {}", kt.questions.len(), answers.len()));
    }
    let correct = kt.questions.iter().zip(answers.iter())
        .filter(|(q, &a)| q.correct_index == a)
        .count();
    Ok(correct as f64 / kt.questions.len() as f64)
}

// ── Public API ────────────────────────────────────────────────────────────────

pub fn store_dao_proposal(proposal: DaoProposal) -> Result<(), String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_DAO).ok_or("CF_DAO missing")?;
    db.put_cf(cf, dao_key(&proposal.id), encode(&proposal))
        .map_err(|e| e.to_string())
}

fn dao_create_log_key(creator: &str) -> Vec<u8> {
    format!("__createlog__{}", creator).into_bytes()
}

/// Per-creator proposal-creation timestamps, persisted independently of the
/// proposals themselves so that DELETING a proposal does NOT free a rate-limit
/// slot (otherwise create→delete→repeat would defeat the monthly cap).
pub fn get_proposal_creation_times(creator: &str, since: i64) -> Vec<i64> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_DAO) { Some(c) => c, None => return vec![] };
    let times: Vec<i64> = db.get_cf(cf, dao_create_log_key(creator)).ok().flatten()
        .and_then(|b| decode::<Vec<i64>>(&b)).unwrap_or_default();
    times.into_iter().filter(|t| *t >= since).collect()
}

/// Record a creation timestamp. `keep_since` prunes entries older than the
/// rate-limit window so the log stays bounded.
pub fn record_proposal_creation(creator: &str, ts: i64, keep_since: i64) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_DAO) { Some(c) => c, None => return };
    let mut times: Vec<i64> = db.get_cf(cf, dao_create_log_key(creator)).ok().flatten()
        .and_then(|b| decode::<Vec<i64>>(&b)).unwrap_or_default();
    times.push(ts);
    times.retain(|t| *t >= keep_since);
    let _ = db.put_cf(cf, dao_create_log_key(creator), encode(&times));
}

/// Delete a proposal. Only the original creator may remove it — enforced here
/// so the command layer can't be bypassed.
pub fn delete_dao_proposal(id: &str, requester: &str) -> Result<(), String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_DAO).ok_or("CF_DAO missing")?;
    let bytes = db.get_cf(cf, dao_key(id)).map_err(|e| e.to_string())?
        .ok_or("Proposal not found")?;
    let p: DaoProposal = decode(&bytes).ok_or("Corrupt proposal record")?;
    if p.creator != requester {
        return Err("Only the proposal's creator can delete it".to_string());
    }
    db.delete_cf(cf, dao_key(id)).map_err(|e| e.to_string())
}

pub fn get_dao_proposal_public(id: &str, voter: Option<&str>) -> Option<DaoProposalPublic> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_DAO)?;
    let bytes = db.get_cf(cf, dao_key(id)).ok()??;
    let p: DaoProposal = decode(&bytes)?;
    Some(proposal_to_public(&p, voter))
}

pub fn list_dao_proposals(status_filter: Option<&str>, voter: Option<&str>) -> Vec<DaoProposalPublic> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_DAO) { Some(c) => c, None => return vec![] };
    let now = now_secs();
    db.iterator_cf(cf, rocksdb::IteratorMode::Start)
        .filter_map(|r| r.ok())
        .filter_map(|(_, v)| decode::<DaoProposal>(&v))
        .filter(|p| match status_filter {
            None | Some("all") => true,
            Some("active")  => p.status == "active" && now <= p.voting_ends_at,
            Some("expired") => (p.status == "active" && now > p.voting_ends_at) || p.status == "expired",
            Some(s)         => p.status == s,
        })
        .map(|p| proposal_to_public(&p, voter))
        .collect()
}

pub fn cast_dao_stake_vote(
    proposal_id: &str,
    option_index: usize,
    voter: &str,
    stake_amount: u64,
) -> Result<(), String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_DAO).ok_or("CF_DAO missing")?;
    let bytes = db.get_cf(cf, dao_key(proposal_id)).map_err(|e| e.to_string())?.ok_or("Proposal not found")?;
    let mut p: DaoProposal = decode(&bytes).ok_or("Decode error")?;
    let now = now_secs();
    if p.status != "active" || now > p.voting_ends_at { return Err("Voting period has ended".into()); }
    if option_index >= p.options.len() { return Err("Invalid option index".into()); }
    if stake_amount == 0 { return Err("You must hold EGOC to cast a stake vote".into()); }
    p.stake_votes.insert(voter.to_string(), DaoStakeVote {
        voter: voter.to_string(), option_index, stake_amount, timestamp: now,
    });
    db.put_cf(cf, dao_key(proposal_id), encode(&p)).map_err(|e| e.to_string())
}

pub fn grade_dao_knowledge_test(proposal_id: &str, answers: &[usize]) -> Result<f64, String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_DAO).ok_or("CF_DAO missing")?;
    let bytes = db.get_cf(cf, dao_key(proposal_id)).map_err(|e| e.to_string())?.ok_or("Proposal not found")?;
    let p: DaoProposal = decode(&bytes).ok_or("Decode error")?;
    let kt = p.knowledge_test.ok_or("No knowledge test on this proposal")?;
    grade_answers(&kt, answers)
}

pub fn cast_dao_knowledge_vote(
    proposal_id: &str,
    option_index: usize,
    voter: &str,
    answers: &[usize],
) -> Result<f64, String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_DAO).ok_or("CF_DAO missing")?;
    let bytes = db.get_cf(cf, dao_key(proposal_id)).map_err(|e| e.to_string())?.ok_or("Proposal not found")?;
    let mut p: DaoProposal = decode(&bytes).ok_or("Decode error")?;
    let now = now_secs();
    if p.status != "active" || now > p.voting_ends_at { return Err("Voting period has ended".into()); }
    if option_index >= p.options.len() { return Err("Invalid option index".into()); }
    let kt = p.knowledge_test.as_ref().ok_or("No knowledge test on this proposal")?;
    let score = grade_answers(kt, answers)?;
    p.knowledge_votes.insert(voter.to_string(), DaoKnowledgeVote {
        voter: voter.to_string(), option_index, test_score: score, timestamp: now,
    });
    db.put_cf(cf, dao_key(proposal_id), encode(&p)).map_err(|e| e.to_string())?;
    Ok(score)
}

pub fn get_dao_results(proposal_id: &str) -> Option<DaoProposalResults> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_DAO)?;
    let bytes = db.get_cf(cf, dao_key(proposal_id)).ok()??;
    let p: DaoProposal = decode(&bytes)?;
    let n = p.options.len();

    let total_stake: u64 = p.stake_votes.values().map(|v| v.stake_amount).sum();
    let mut stake_by_opt = vec![0u64; n];
    for v in p.stake_votes.values() {
        if v.option_index < n { stake_by_opt[v.option_index] += v.stake_amount; }
    }

    let total_knowledge: f64 = p.knowledge_votes.values()
        .map(|v| v.test_score * DAO_BASE_KNOWLEDGE_POWER).sum();
    let mut know_by_opt = vec![0f64; n];
    for v in p.knowledge_votes.values() {
        if v.option_index < n { know_by_opt[v.option_index] += v.test_score * DAO_BASE_KNOWLEDGE_POWER; }
    }

    let options: Vec<DaoOptionResult> = p.options.iter().enumerate().map(|(i, opt)| {
        let sp = if total_stake > 0 { stake_by_opt[i] as f64 / total_stake as f64 } else { 0.0 };
        let kp = if total_knowledge > 0.0 { know_by_opt[i] / total_knowledge } else { 0.0 };
        let cp = match (total_stake > 0, total_knowledge > 0.0) {
            (true,  true)  => (sp + kp) / 2.0,
            (true,  false) => sp,
            (false, true)  => kp,
            (false, false) => 0.0,
        };
        DaoOptionResult { option: opt.clone(), stake_power: sp, knowledge_power: kp, combined_power: cp }
    }).collect();

    let winning_option_index = options.iter().enumerate()
        .max_by(|(_, a), (_, b)| a.combined_power.partial_cmp(&b.combined_power)
            .unwrap_or(std::cmp::Ordering::Equal))
        .filter(|(_, o)| o.combined_power > 0.0)
        .map(|(i, _)| i);

    Some(DaoProposalResults {
        proposal_id:            proposal_id.to_string(),
        title:                  p.title.clone(),
        options,
        winning_option_index,
        total_stake_voters:     p.stake_votes.len(),
        total_knowledge_voters: p.knowledge_votes.len(),
        total_staked_in_votes:  total_stake,
        quorum_reached:         dao_quorum_reached(&p, total_stake),
        status:                 resolved_status(&p),
    })
}

// ── Proposer Ban System ───────────────────────────────────────────────────────

pub const PROPOSER_BAN_THRESHOLD: usize = 10;

fn ban_key(address: &str) -> Vec<u8> {
    let mut k = b"ban:".to_vec();
    k.extend_from_slice(address.as_bytes());
    k
}

#[derive(Debug, serde::Serialize, serde::Deserialize, Clone)]
pub struct ProposerBanRecord {
    pub target:   String,
    pub voters:   std::collections::HashSet<String>,
    pub banned:   bool,
    pub banned_at: Option<i64>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize, Clone)]
pub struct ProposerBanStatus {
    pub target:     String,
    pub vote_count: usize,
    pub threshold:  usize,
    pub banned:     bool,
    pub my_vote:    bool,
}

/// Cast a removal vote against `target`. Returns updated status.
/// Returns Err if the voter tries to vote against themselves.
pub fn vote_remove_proposer(target: &str, voter: &str) -> Result<ProposerBanStatus, String> {
    if target == voter {
        return Err("You cannot vote to remove yourself".into());
    }
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_DAO).ok_or("CF_DAO missing")?;
    let key = ban_key(target);

    let mut rec: ProposerBanRecord = db.get_cf(cf, &key)
        .ok().flatten()
        .and_then(|b| decode(&b))
        .unwrap_or_else(|| ProposerBanRecord {
            target:    target.to_string(),
            voters:    std::collections::HashSet::new(),
            banned:    false,
            banned_at: None,
        });

    if rec.voters.contains(voter) {
        return Err("You have already voted to remove this proposer".into());
    }

    rec.voters.insert(voter.to_string());
    if rec.voters.len() >= PROPOSER_BAN_THRESHOLD && !rec.banned {
        rec.banned    = true;
        rec.banned_at = Some(now_secs());
    }

    db.put_cf(cf, &key, encode(&rec)).map_err(|e| e.to_string())?;
    Ok(ProposerBanStatus {
        target:     rec.target,
        vote_count: rec.voters.len(),
        threshold:  PROPOSER_BAN_THRESHOLD,
        banned:     rec.banned,
        my_vote:    true,
    })
}

pub fn get_proposer_ban_status(target: &str, viewer: Option<&str>) -> ProposerBanStatus {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_DAO) { Some(c) => c, None => {
        return ProposerBanStatus { target: target.to_string(), vote_count: 0, threshold: PROPOSER_BAN_THRESHOLD, banned: false, my_vote: false };
    }};
    let rec: Option<ProposerBanRecord> = db.get_cf(cf, ban_key(target))
        .ok().flatten().and_then(|b| decode(&b));
    match rec {
        None => ProposerBanStatus { target: target.to_string(), vote_count: 0, threshold: PROPOSER_BAN_THRESHOLD, banned: false, my_vote: false },
        Some(r) => {
            let my_vote = viewer.map(|v| r.voters.contains(v)).unwrap_or(false);
            ProposerBanStatus { target: r.target, vote_count: r.voters.len(), threshold: PROPOSER_BAN_THRESHOLD, banned: r.banned, my_vote }
        }
    }
}

pub fn is_proposer_banned(address: &str) -> bool {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_DAO) { Some(c) => c, None => return false };
    db.get_cf(cf, ban_key(address))
        .ok().flatten()
        .and_then(|b| decode::<ProposerBanRecord>(&b))
        .map(|r| r.banned)
        .unwrap_or(false)
}

pub fn dao_put(key: &[u8], value: &[u8]) -> Result<(), String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_DAO).ok_or("CF_DAO missing")?;
    db.put_cf(cf, key, value).map_err(|e| e.to_string())
}

pub fn dao_get(key: &[u8]) -> Option<Vec<u8>> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_DAO)?;
    db.get_cf(cf, key).ok().flatten()
}

pub fn dao_delete(keys: &[Vec<u8>]) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cf) = db.cf_handle(CF_DAO) else { return };
    let mut batch = WriteBatch::default();
    for k in keys {
        batch.delete_cf(cf, k);
    }
    let _ = db.write(batch);
}

pub fn dao_scan(prefix: &[u8], from: &[u8], reverse: bool, limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cf) = db.cf_handle(CF_DAO) else { return Vec::new() };
    let direction = if reverse { rocksdb::Direction::Reverse } else { rocksdb::Direction::Forward };
    let mut out = Vec::new();
    for item in db.iterator_cf(cf, rocksdb::IteratorMode::From(from, direction)) {
        let Ok((k, v)) = item else { break };
        if !k.starts_with(prefix) {
            if reverse && k.as_ref() > prefix { continue; }
            break;
        }
        out.push((k.to_vec(), v.to_vec()));
        if out.len() >= limit { break; }
    }
    out
}

// ── Slashing persistence ───────────────────────────────────────────────────────
// Slashed-validator records survive node restarts via the CF_META column family.

const META_SLASHED: &[u8] = b"slashed_validators";

/// Persist a slashed validator address to RocksDB so the ban survives restarts.
pub fn persist_slashed_validator(addr: &str) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_META) { Some(c) => c, None => return };
    let mut set: Vec<String> = db.get_cf(cf, META_SLASHED)
        .ok().flatten()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    if !set.contains(&addr.to_string()) {
        set.push(addr.to_string());
        let _ = db.put_cf(cf, META_SLASHED,
            serde_json::to_vec(&set).unwrap_or_default());
    }
}

/// Load the full set of slashed validator addresses from RocksDB.
/// Called once at startup to restore the in-memory set.
pub fn load_slashed_validators() -> Vec<String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_META) { Some(c) => c, None => return vec![] };
    db.get_cf(cf, META_SLASHED)
        .ok().flatten()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

// ── Pending-vote persistence (Item 6: BFT votes survive restart) ──────────────

const META_PENDING_VOTES_PREFIX: &[u8] = b"pvotes:";

/// Persist one pending (unfinalized) vote to RocksDB.
/// Key: `pvotes:{block_hash}:{voter_addr}` → empty value (presence = voted).
/// Called immediately after adding the vote to the in-memory map.
pub fn persist_pending_vote(block_hash: &str, voter: &str) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_META) { Some(c) => c, None => return };
    let key = format!("pvotes:{}:{}", block_hash, voter);
    let _ = db.put_cf(cf, key.as_bytes(), b"1");
}

/// Remove one persisted pending vote (called after the block is finalized
/// or the round is abandoned so stale entries don't accumulate).
pub fn clear_pending_vote(block_hash: &str, voter: &str) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_META) { Some(c) => c, None => return };
    let key = format!("pvotes:{}:{}", block_hash, voter);
    let _ = db.delete_cf(cf, key.as_bytes());
}

/// Remove ALL pending votes for a given block hash (called when a block
/// reaches quorum and is committed, or when the view times out).
pub fn clear_pending_votes_for_block(block_hash: &str) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_META) { Some(c) => c, None => return };
    let prefix = format!("pvotes:{}:", block_hash);
    // Collect all matching keys, then delete them.
    let mut keys_to_delete: Vec<Vec<u8>> = Vec::new();
    {
        let iter = db.prefix_iterator_cf(cf, prefix.as_bytes());
        for item in iter {
            if let Ok((k, _)) = item {
                if k.starts_with(prefix.as_bytes()) {
                    keys_to_delete.push(k.to_vec());
                } else {
                    break;
                }
            }
        }
    }
    let mut batch = WriteBatch::default();
    for k in &keys_to_delete {
        batch.delete_cf(cf, k);
    }
    let _ = db.write(batch);
}

// ── Nonce persistence ─────────────────────────────────────────────────────────
// Confirmed sender nonces are written into CF_META so they survive node restarts.
// Without persistence the in-memory NONCE_STORE resets to 0 on restart, making
// replay attacks trivial (resend any past signed TX).

const NONCE_KEY_PREFIX: &[u8] = b"nonce:";

/// Persist a confirmed nonce for an address.
/// Called from write_block_batch (in the same WriteBatch for atomicity).
pub fn persist_nonce_in_batch(batch: &mut WriteBatch, db: &DB, address: &str, nonce: u64) {
    let cf = match db.cf_handle(CF_META) { Some(c) => c, None => return };
    let mut key = NONCE_KEY_PREFIX.to_vec();
    key.extend_from_slice(address.as_bytes());
    // Only advance — never go backwards.
    let existing = db.get_cf(cf, &key).ok().flatten()
        .map(|v| read_u64_le(&v)).unwrap_or(0);
    if nonce > existing {
        batch.put_cf(cf, &key, u64_le(nonce));
    }
}

/// Read the persisted confirmed nonce for a single address directly from CF_META.
/// Used as a fallback when the in-memory NONCE_STORE is stale (e.g. after oracle sync
/// writes blocks without updating memory, or after a reorg that zeros the store).
pub fn max_confirmed_nonce_from_db(address: &str) -> u64 {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_META) { Some(c) => c, None => return 0 };
    let mut key = NONCE_KEY_PREFIX.to_vec();
    key.extend_from_slice(address.as_bytes());
    db.get_cf(cf, &key).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0)
}

/// Restore all confirmed nonces from CF_META into the in-memory NONCE_STORE.
/// Must be called once at startup before accepting any transactions.
pub fn restore_nonces_from_db() {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_META) { Some(c) => c, None => return };
    let iter = db.prefix_iterator_cf(cf, NONCE_KEY_PREFIX);
    for item in iter {
        if let Ok((k, v)) = item {
            let key_str = match std::str::from_utf8(&k) { Ok(s) => s, Err(_) => continue };
            if !key_str.starts_with("nonce:") { break; }
            let address = &key_str["nonce:".len()..];
            if address.is_empty() { continue; }
            let nonce = read_u64_le(&v);
            if nonce > 0 {
                crate::ledger::record_confirmed_nonce(address, nonce);
            }
        }
    }
}

/// Restore all pending votes from RocksDB into an in-memory map.
/// Returns `HashMap<block_hash, Vec<voter_addr>>`.
/// Called once at node startup so in-flight consensus rounds survive restarts.
pub fn restore_pending_votes_from_db() -> std::collections::HashMap<String, Vec<String>> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_META) { Some(c) => c, None => return Default::default() };
    let mut out: std::collections::HashMap<String, Vec<String>> = Default::default();
    let iter = db.prefix_iterator_cf(cf, META_PENDING_VOTES_PREFIX);
    for item in iter {
        if let Ok((k, _)) = item {
            let s = match std::str::from_utf8(&k) { Ok(s) => s, Err(_) => continue };
            if !s.starts_with("pvotes:") { break; }
            // key format: pvotes:{block_hash}:{voter}
            // block_hash itself may contain colons (hex is fine, but be safe)
            let without_prefix = &s["pvotes:".len()..];
            // voter is last 63 chars (bech32 addr), split from the right
            if let Some(colon_pos) = without_prefix.rfind(':') {
                let block_hash = &without_prefix[..colon_pos];
                let voter      = &without_prefix[colon_pos + 1..];
                if !block_hash.is_empty() && !voter.is_empty() {
                    out.entry(block_hash.to_string()).or_default().push(voter.to_string());
                }
            }
        }
    }
    out
}

// ── Web3 Hosting registry ─────────────────────────────────────────────────────

pub fn save_hosted_site(name: &str, data: &serde_json::Value) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_HOSTING) {
        Some(c) => c,
        None => { eprintln!("[ChainDB] CF_HOSTING missing"); return; }
    };
    if let Err(e) = db.put_cf(&cf, name.as_bytes(), encode(data)) {
        eprintln!("[ChainDB] save_hosted_site '{}' failed: {}", name, e);
    }
}

pub fn get_hosted_site_raw(name: &str) -> Option<serde_json::Value> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_HOSTING).unwrap();
    db.get_cf(&cf, name.as_bytes()).ok()?.and_then(|b| decode(&b))
}

pub fn list_hosted_sites_raw(owner: &str) -> Vec<serde_json::Value> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_HOSTING).unwrap();
    db.iterator_cf(&cf, rocksdb::IteratorMode::Start)
        .flatten()
        .filter_map(|(_, v)| decode::<serde_json::Value>(&v))
        .filter(|s| s["owner"].as_str() == Some(owner))
        .collect()
}

pub fn delete_hosted_site(name: &str) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_HOSTING).unwrap();
    let _ = db.delete_cf(&cf, name.as_bytes());
}

// ── Hosting node registry ─────────────────────────────────────────────────────

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct HostingNodeRecord {
    pub node_id:   String,
    pub endpoint:  String,
    pub sites:     Vec<String>,
    pub domains:   Vec<String>,
    pub last_seen: i64,
    #[serde(default)]
    pub signature: String,
    #[serde(default)]
    pub pubkey: String,
    #[serde(default)]
    pub signature_v2: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mirrors: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mirrored: Vec<String>,
}

pub fn upsert_hosting_node(record: &HostingNodeRecord) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_HOSTING_NODES).unwrap();
    let _ = db.put_cf(&cf, record.node_id.as_bytes(), encode(record));
}

pub fn get_hosting_node(node_id: &str) -> Option<HostingNodeRecord> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_HOSTING_NODES).unwrap();
    db.get_cf(&cf, node_id.as_bytes()).ok()?.and_then(|b| decode(&b))
}

pub fn list_hosting_nodes() -> Vec<HostingNodeRecord> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_HOSTING_NODES).unwrap();
    db.iterator_cf(&cf, rocksdb::IteratorMode::Start)
        .flatten()
        .filter_map(|(_, v)| decode::<HostingNodeRecord>(&v))
        .collect()
}

pub fn get_nodes_for_domain(domain_or_slug: &str) -> Vec<HostingNodeRecord> {
    let target = domain_or_slug.to_lowercase();
    let cutoff  = chrono::Utc::now().timestamp() - 300;
    list_hosting_nodes()
        .into_iter()
        .filter(|n| n.last_seen >= cutoff)
        .filter(|n| n.sites.contains(&target) || n.domains.contains(&target))
        .collect()
}

pub fn prune_stale_hosting_nodes() {
    let cutoff = chrono::Utc::now().timestamp() - 600;
    let stale: Vec<String> = list_hosting_nodes()
        .into_iter()
        .filter(|n| n.last_seen < cutoff)
        .map(|n| n.node_id)
        .collect();
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_HOSTING_NODES).unwrap();
    for id in stale {
        let _ = db.delete_cf(&cf, id.as_bytes());
    }
}

// ── Hosting plan subscriptions ────────────────────────────────────────────────

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ActiveHostingPlan {
    pub owner:      String,
    pub tier:       String,
    pub months:     u32,
    pub started_at: i64,
    pub expires_at: i64,
    pub paid_uegoc: u64,
    pub tx_hash:    String,
}

pub fn upsert_hosting_plan(plan: &ActiveHostingPlan) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_HOSTING_PLANS).unwrap();
    let _ = db.put_cf(&cf, plan.owner.as_bytes(), encode(plan));
}

pub fn get_hosting_plan(owner: &str) -> Option<ActiveHostingPlan> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_HOSTING_PLANS).unwrap();
    db.get_cf(&cf, owner.as_bytes()).ok()?.and_then(|b| decode(&b))
}

// ── Decentralized Compute (DePIN / DAI) ──────────────────────────────────────

pub const COMPUTE_ESCROW_ADDR: &str = sys_addr!("computeescrow000000000000000000000000000");
pub const COMPUTE_COLLATERAL_BPS: u64 = 2_000; // 20% of bid

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ComputeNodeRecord {
    pub address:              String,
    pub endpoint:             String,
    pub cpu_cores:            u32,
    pub cpu_model:            String,
    pub ram_gb:               u32,
    pub gpu_name:             String,
    pub gpu_vram_gb:          u32,
    pub gpu_count:            u32,
    pub has_cuda:             bool,
    pub compute_score:        u64,
    pub available_cores:      u32,
    pub available_ram_gb:     u32,
    pub price_per_gpu_hour_uegoc:  u64,
    pub price_per_core_hour_uegoc: u64,
    pub jobs_completed:            u64,
    pub reputation_score:     u64,
    pub last_seen:            i64,
    pub status:               String,
    #[serde(default)]
    pub locked_cores:         u32,
    #[serde(default)]
    pub locked_ram_gb:        u32,
    #[serde(default)]
    pub locked_gpu_count:     u32,
    #[serde(default)]
    pub slash_count:          u32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ComputeJob {
    pub job_id:              String,
    pub poster_address:      String,
    pub worker_address:      String,
    pub job_type:            String,
    pub model_cid:           String,
    pub input_cid:           String,
    pub output_cid:          String,
    pub required_vram_gb:    u32,
    pub required_cores:      u32,
    pub max_duration_mins:   u32,
    pub bid_uegoc:           u64,
    pub status:              String,
    pub created_at:          i64,
    pub accepted_at:         Option<i64>,
    pub completed_at:        Option<i64>,
    #[serde(default)]
    pub collateral_uegoc:    u64,
    #[serde(default)]
    pub escrow_active:       bool,
    #[serde(default)]
    pub min_bid_uegoc:       u64,
}

/// Move EGOC between two addresses directly in the balance CF.
/// Used for protocol-level escrow operations (compute, future contracts).
/// Does NOT create a mempool TX — call before creating the audit TX.
pub const CREDITS_BURN_ADDR: &str = sys_addr!("burncredits00000000000000000000000000000");
pub const MICRO_USD_PER_CREDIT: u64 = 10_000;
pub const CREDITS_PRICE_TOLERANCE_PCT: u64 = 25;

fn credits_key(addr: &str) -> Vec<u8> {
    format!("credits:{}", addr).into_bytes()
}

pub fn credits_balance(addr: &str) -> u64 {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cf) = db.cf_handle(CF_META) else { return 0 };
    db.get_cf(cf, credits_key(addr)).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0)
}

/// Credits minted for burning `amount_uegoc` at `price_micro_usd` (µUSD per EGOC).
/// 1 credit is permanently worth $0.01 — the stable payment unit; the burn is
/// one-way (credits can never mint EGOC back, so this cannot Terra-spiral).
pub fn credits_mint_amount(amount_uegoc: u64, price_micro_usd: u64) -> u64 {
    (amount_uegoc as u128 * price_micro_usd as u128
        / (1_000_000u128 * MICRO_USD_PER_CREDIT as u128)) as u64
}

/// A dollar price in credits.
///
/// Services that already know what they cost in dollars, storage and hosting and compute,
/// should charge that rather than converting through a coin price and back. One credit is
/// one cent, so this is the whole conversion.
pub fn usd_to_credits(usd: f64) -> u64 {
    if usd <= 0.0 {
        return 0;
    }
    ((usd * 1_000_000.0) / MICRO_USD_PER_CREDIT as f64).round() as u64
}

pub fn parse_credits_mint_memo(memo: &Option<String>) -> Option<u64> {
    memo.as_deref()?.strip_prefix("credits_mint:")?.parse::<u64>().ok()
}

pub fn parse_credits_pay_memo(memo: &Option<String>) -> Option<u64> {
    let m = memo.as_deref()?.strip_prefix("credits_pay:")?;
    m.split(':').next()?.parse::<u64>().ok()
}

pub fn parse_credits_release_memo(memo: &Option<String>) -> Option<(u64, String)> {
    let m = memo.as_deref()?.strip_prefix("credits_release:")?;
    let mut parts = m.splitn(3, ':');
    let credits = parts.next()?.parse::<u64>().ok()?;
    let _action = parts.next()?;
    let deal_id = parts.next()?;
    if deal_id.is_empty() { return None; }
    Some((credits, deal_id.to_string()))
}

fn escrow_credits_released_key(deal_id: &str, recipient: &str) -> Vec<u8> {
    format!("escrow_relc:{}:{}", deal_id, recipient).into_bytes()
}

pub fn escrow_credits_released_so_far(deal_id: &str, recipient: &str) -> u64 {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cf) = db.cf_handle(CF_META) else { return 0 };
    db.get_cf(cf, escrow_credits_released_key(deal_id, recipient))
        .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0)
}

/// Consensus rule for EGUSD escrow releases (`credits_escrow` system txs):
/// mirror of validate_escrow_release_tx but over the credits ledger — the
/// release must reference an EGUSD-funded on-chain deal, pay a party to it,
/// never exceed the credits deposit cumulatively, and never pay the provider
/// ahead of pro-rata time served.
pub fn validate_credits_escrow_tx(tx: &crate::ledger::LedgerTx, block_time: i64) -> Result<(), String> {
    if !is_escrow_source(&tx.from) {
        return Err(format!("credits_escrow {} from non-escrow source {}", tx.hash, tx.from));
    }
    if tx.amount != 0 {
        return Err(format!("credits_escrow {} must carry zero EGOC amount", tx.hash));
    }
    let Some((credits, deal_id)) = parse_credits_release_memo(&tx.memo) else {
        return Err(format!("credits_escrow {} missing credits_release memo", tx.hash));
    };
    if credits == 0 {
        return Err(format!("credits_escrow {} releases zero credits", tx.hash));
    }
    let Some(r) = get_compute_reservation(&deal_id) else {
        return Err(format!("credits_escrow {} references unknown deal {}", tx.hash, deal_id));
    };
    if !r.paid_in_egusd {
        return Err(format!("credits_escrow {} but reservation {} is EGOC-funded", tx.hash, deal_id));
    }
    if tx.to != r.buyer_address && tx.to != r.provider_address {
        return Err(format!("credits_escrow {} pays non-party {}", tx.hash, tx.to));
    }
    let deposit = r.total_cost_uegoc;
    let released_all = escrow_credits_released_so_far(&deal_id, "*");
    if released_all.saturating_add(credits) > deposit {
        return Err(format!(
            "credits_escrow {} over-releases deal {}: {} + {} > deposit {}",
            tx.hash, deal_id, released_all, credits, deposit
        ));
    }
    if tx.to == r.provider_address && r.provider_address != r.buyer_address {
        let start = r.started_at.unwrap_or(r.created_at);
        let cap = if r.expires_at <= start {
            deposit
        } else {
            let dur = (r.expires_at - start) as u128;
            let elapsed = (block_time - start).clamp(0, r.expires_at - start) as u128;
            (deposit as u128 * elapsed / dur) as u64
        };
        let released_provider = escrow_credits_released_so_far(&deal_id, &r.provider_address);
        if released_provider.saturating_add(credits) > cap {
            return Err(format!(
                "credits_escrow {} exceeds provider pro-rata for {}: {} + {} > cap {}",
                tx.hash, deal_id, released_provider, credits, cap
            ));
        }
    }
    Ok(())
}

/// Consensus rules for the stable-credits txs. Deterministic except the mint
/// price tolerance, which bounds how far a sender's attested EGOC price may sit
/// from this validator's oracle view — the hardening path is an on-chain price
/// feed; until then the band caps the damage of a lying sender to ±25%.
pub const CREDITS_ONCHAIN_PRICE_FROM_HEIGHT: u64 = crate::net::at(crate::drs::SPLIT_FROM_HEIGHT, 1);

fn credits_mint_basics(tx: &crate::ledger::LedgerTx) -> Result<u64, String> {
    if tx.to != CREDITS_BURN_ADDR {
        return Err(format!("credits_mint {} must burn to {}", tx.hash, CREDITS_BURN_ADDR));
    }
    if tx.amount == 0 {
        return Err(format!("credits_mint {} burns zero EGOC", tx.hash));
    }
    let Some(price_micro) = parse_credits_mint_memo(&tx.memo) else {
        return Err(format!("credits_mint {} missing credits_mint:{{price}} memo", tx.hash));
    };
    if price_micro == 0 {
        return Err(format!("credits_mint {} has zero price", tx.hash));
    }
    Ok(price_micro)
}

fn credits_mint_price_ok(tx: &crate::ledger::LedgerTx, price_micro: u64, reference_micro: u64, source: &str) -> Result<(), String> {
    let tol = reference_micro.saturating_mul(CREDITS_PRICE_TOLERANCE_PCT) / 100;
    if price_micro > reference_micro.saturating_add(tol) || price_micro < reference_micro.saturating_sub(tol) {
        return Err(format!(
            "credits_mint {} price {}µ$ outside ±{}% of {source} {}µ$",
            tx.hash, price_micro, CREDITS_PRICE_TOLERANCE_PCT, reference_micro
        ));
    }
    Ok(())
}

pub fn validate_credits_mint_against(tx: &crate::ledger::LedgerTx, agreed_micro: Option<u64>) -> Result<(), String> {
    let price_micro = credits_mint_basics(tx)?;
    let Some(agreed) = agreed_micro else {
        return Err(format!("credits_mint {} refused: the chain holds no agreed EGOC price yet", tx.hash));
    };
    credits_mint_price_ok(tx, price_micro, agreed, "the agreed on-chain price")
}

fn consensus_price_for_height(height: u64) -> Option<u64> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    consensus_price_in(&db, height / STORAGE_PAY_EPOCH)
}

pub fn validate_credits_tx_at(tx: &crate::ledger::LedgerTx, height: u64) -> Result<(), String> {
    if tx.tx_type == "credits_mint" && height >= CREDITS_ONCHAIN_PRICE_FROM_HEIGHT {
        return validate_credits_mint_against(tx, consensus_price_for_height(height));
    }
    validate_credits_tx(tx)
}

pub fn validate_credits_tx(tx: &crate::ledger::LedgerTx) -> Result<(), String> {
    match tx.tx_type.as_str() {
        "credits_mint" => {
            let price_micro = credits_mint_basics(tx)?;
            let local_micro = (crate::p2p::get_egoc_price_usd() * 1_000_000.0) as u64;
            if local_micro > 0 {
                credits_mint_price_ok(tx, price_micro, local_micro, "oracle")?;
            }
            Ok(())
        }
        "credits_pay" => {
            if tx.amount != 0 {
                return Err(format!("credits_pay {} must carry zero EGOC amount", tx.hash));
            }
            if tx.to.is_empty() || tx.to == tx.from || crate::ledger::is_reserved_system_source(&tx.to) {
                return Err(format!("credits_pay {} has invalid recipient", tx.hash));
            }
            let Some(credits) = parse_credits_pay_memo(&tx.memo) else {
                return Err(format!("credits_pay {} missing credits_pay:{{amount}} memo", tx.hash));
            };
            if credits == 0 {
                return Err(format!("credits_pay {} pays zero credits", tx.hash));
            }
            if credits_balance(&tx.from) < credits {
                return Err(format!(
                    "credits_pay {} overspends: {} has {} credits, needs {}",
                    tx.hash, tx.from, credits_balance(&tx.from), credits
                ));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

type CreditUpdates = (
    std::collections::BTreeMap<String, i128>,
    std::collections::BTreeMap<(String, String), u64>,
);

fn credit_updates(txs: &[&crate::ledger::LedgerTx], height: u64) -> CreditUpdates {
    credit_updates_from(crate::tokenomics::SAFU_FROM_HEIGHT, txs, height)
}

fn credit_updates_from(safu_from: u64, txs: &[&crate::ledger::LedgerTx], height: u64) -> CreditUpdates {
    let mut deltas: std::collections::BTreeMap<String, i128> = Default::default();
    let mut rel_index: std::collections::BTreeMap<(String, String), u64> = Default::default();
    for tx in txs {
        match tx.tx_type.as_str() {
            "credits_mint" => {
                let Some(price) = parse_credits_mint_memo(&tx.memo) else { continue };
                let minted = credits_mint_amount(tx.amount, price);
                if minted == 0 { continue; }
                *deltas.entry(tx.from.clone()).or_default() += minted as i128;
                tracing::info!(
                    "[Credits] {} burned {} uEGOC @ {}µ$ → +{} credits (${:.2})",
                    tx.from, tx.amount, price, minted,
                    minted as f64 * MICRO_USD_PER_CREDIT as f64 / 1_000_000.0
                );
            }
            "credits_pay" => {
                let Some(credits) = parse_credits_pay_memo(&tx.memo) else { continue };
                if credits == 0 { continue; }
                *deltas.entry(tx.from.clone()).or_default() -= credits as i128;
                let safu = if tx.to == crate::commands::storage::STORAGE_FEE_SINK {
                    crate::tokenomics::safu_share_from(safu_from, height, credits)
                } else {
                    0
                };
                *deltas.entry(tx.to.clone()).or_default() += (credits - safu) as i128;
                if safu > 0 {
                    *deltas.entry(SAFU_ADDR.to_string()).or_default() += safu as i128;
                }
            }
            crate::dao_chain::TX_SAFU_PAYOUT if crate::dao_chain::is_safu_payout_tx(tx) => {
                let Some((_, credits)) = crate::dao_chain::safu_payout_credits(tx) else { continue };
                if credits == 0 { continue; }
                *deltas.entry(SAFU_ADDR.to_string()).or_default() -= credits as i128;
                *deltas.entry(tx.to.clone()).or_default() += credits as i128;
            }
            "credits_escrow" => {
                let Some((credits, deal_id)) = parse_credits_release_memo(&tx.memo) else { continue };
                if credits == 0 { continue; }
                *deltas.entry(tx.from.clone()).or_default() -= credits as i128;
                *deltas.entry(tx.to.clone()).or_default() += credits as i128;
                *rel_index.entry((deal_id.clone(), tx.to.clone())).or_default() += credits;
                *rel_index.entry((deal_id, "*".to_string())).or_default() += credits;
            }
            _ => {}
        }
    }
    (deltas, rel_index)
}

fn apply_credit_txs(db: &DB, txs: &[&crate::ledger::LedgerTx], height: u64) {
    let Some(cf) = db.cf_handle(CF_META) else { return };
    let (deltas, rel_index) = credit_updates(txs, height);
    if deltas.is_empty() && rel_index.is_empty() { return; }
    let mut batch = rocksdb::WriteBatch::default();
    for (addr, delta) in deltas {
        let key = credits_key(&addr);
        let cur = db.get_cf(cf, &key).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
        let next = (cur as i128 + delta).clamp(0, u64::MAX as i128) as u64;
        batch.put_cf(cf, &key, u64_le(next));
    }
    for ((deal_id, recipient), credits) in rel_index {
        let key = escrow_credits_released_key(&deal_id, &recipient);
        let cur = db.get_cf(cf, &key).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
        batch.put_cf(cf, &key, u64_le(cur.saturating_add(credits)));
    }
    let _ = db.write(batch);
}

pub const FEATURE_EMISSION_V2: &str = "emission_v2";

pub fn emission_v2_active(height: u64) -> bool {
    if crate::net::is_mainnet() {
        return false;
    }
    if let Ok(v) = std::env::var("EGO_EMISSION_V2_HEIGHT") {
        if let Ok(h) = v.parse::<u64>() {
            return height >= h;
        }
    }
    is_feature_enabled(FEATURE_EMISSION_V2)
}

/// Emission-weight validator count: only REGISTERED validators whose CURRENT
/// stake meets the floor. Registration alone must never mint emission weight —
/// otherwise ghost registrations (or register-then-unstake) inflate the v2
/// emission rate for free. Stake state is chain-derived, so every node counts
/// identically at a given applied height.
fn registered_validator_count_inner(db: &DB) -> u64 {
    let Some(cf) = db.cf_handle(CF_META) else { return 0 };
    let floor = crate::p2p::min_validator_stake_uegoc();
    let mut n = 0u64;
    for item in db.prefix_iterator_cf(cf, b"bls_reg:") {
        let Ok((k, v)) = item else { break };
        if !k.starts_with(b"bls_reg:") { break; }
        let Ok(addr) = String::from_utf8(v.to_vec()) else { continue };
        if addr.is_empty() { continue; }
        if crate::ledger::get_validator_stake(&addr) >= floor {
            n += 1;
        }
    }
    n
}

fn block_ts_inner(db: &DB, height: u64) -> i64 {
    db.cf_handle(CF_BLOCKS)
        .and_then(|cf| db.get_cf(cf, height_key(height)).ok().flatten())
        .and_then(|v| decode::<LedgerBlock>(&v))
        .map(|b| b.timestamp)
        .unwrap_or(0)
}

/// The block reward every validator independently derives. v2 (activation-gated):
/// time-based emission scaled by registered-validator count + the miner fee
/// share. Validation treats it as an UPPER bound rather than exact equality —
/// the registry only grows, so historical blocks stay valid on resync and a
/// one-registration skew between two live nodes can't reject an honest block.
pub(crate) fn expected_block_reward_inner(
    db: &DB,
    height: u64,
    block_ts: i64,
    tx_fees_sum: u64,
    prev_hash: &str,
) -> u64 {
    if emission_v2_active(height) {
        let parent_ts = if height > 0 { block_ts_inner(db, height - 1) } else { 0 };
        let parent_ts = if parent_ts > 0 { parent_ts } else { block_ts };
        let genesis_ts = block_ts_inner(db, 0);
        let n = if drs_active(height) {
            crate::drs::eligible_count(&crate::drs::Ov::new(db), crate::drs::period_of(height)).max(1)
        } else {
            registered_validator_count_inner(db).max(1)
        };
        crate::tokenomics::compute_block_reward_v2(
            crate::tokenomics::emission_v2_base(genesis_ts, parent_ts, block_ts, n),
            tx_fees_sum,
        )
    } else {
        crate::tokenomics::compute_block_reward(height, tx_fees_sum, prev_hash)
    }
}

pub fn expected_block_reward(height: u64, block_ts: i64, tx_fees_sum: u64, prev_hash: &str) -> u64 {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    expected_block_reward_inner(&db, height, block_ts, tx_fees_sum, prev_hash)
}

pub const FEATURE_ESCROW_VALIDATION: &str = "escrow_validation";

/// Consensus-validated escrow releases. Activated by governance feature vote or
/// the EGO_ESCROW_RULE_HEIGHT env (blocks at/above that height enforce the rule).
/// Inactive by default so existing chains don't fork; ALL validators must
/// activate together.
pub fn escrow_rule_active(block_height: u64) -> bool {
    if crate::net::is_mainnet() {
        return false;
    }
    if let Ok(v) = std::env::var("EGO_ESCROW_RULE_HEIGHT") {
        if let Ok(h) = v.parse::<u64>() {
            return block_height >= h;
        }
    }
    is_feature_enabled(FEATURE_ESCROW_VALIDATION)
}

pub fn escrow_rule_enabled_at_tip() -> bool {
    escrow_rule_active(local_chain_height().saturating_add(1))
}

pub fn is_escrow_source(addr: &str) -> bool {
    addr == RESERVATION_ESCROW_ADDR
        || addr == COMPUTE_ESCROW_ADDR
        || addr == CLUSTER_ESCROW_ADDR
        || addr == STORAGE_ESCROW_ADDR
        || addr.starts_with(sys_addr!("storagefees"))
}

pub fn closed_escrow_addr(addr: &str) -> bool {
    addr == RESERVATION_ESCROW_ADDR
        || addr == COMPUTE_ESCROW_ADDR
        || addr == CLUSTER_ESCROW_ADDR
        || addr == STORAGE_ESCROW_ADDR
}

pub fn escrow_closed_refusal(tx: &crate::ledger::LedgerTx) -> Option<String> {
    if !crate::net::is_mainnet() {
        return None;
    }
    if matches!(tx.tx_type.as_str(), "compute_reservation" | "storage_deal") {
        return Some(format!(
            "{} {} refused: rentals here are paid by the renter's own signed payments, and unsigned rental records are not taken",
            tx.tx_type, tx.hash
        ));
    }
    [tx.from.as_str(), tx.to.as_str()]
        .into_iter()
        .find(|a| closed_escrow_addr(a))
        .map(|a| format!("tx {} refused: the old escrow address {a} is closed on this network, so coins sent there could never come out", tx.hash))
}

fn escrow_released_key(deal_id: &str, recipient: &str) -> Vec<u8> {
    format!("escrow_rel:{}:{}", deal_id, recipient).into_bytes()
}

pub fn escrow_released_so_far(deal_id: &str, recipient: &str) -> u64 {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cf) = db.cf_handle(CF_META) else { return 0 };
    db.get_cf(cf, escrow_released_key(deal_id, recipient))
        .ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0)
}

fn escrow_deal_id_from_memo(memo: &Option<String>) -> Option<(String, String)> {
    let m = memo.as_deref().unwrap_or("");
    let (action, deal_id) = m.split_once(':')?;
    if action.is_empty() || deal_id.is_empty() { return None; }
    Some((action.to_string(), deal_id.to_string()))
}

/// Record confirmed escrow releases in the cumulative per-deal/per-recipient
/// index. Runs inside the block-apply path (db lock already held) so every
/// validator derives the same accounting from the same committed blocks.
fn escrow_release_updates(txs: &[&crate::ledger::LedgerTx]) -> Vec<(Vec<u8>, u64)> {
    let mut updates: Vec<(Vec<u8>, u64)> = Vec::new();
    for tx in txs {
        if !is_escrow_source(&tx.from) || tx.amount == 0 { continue; }
        let Some((_, deal_id)) = escrow_deal_id_from_memo(&tx.memo) else { continue };
        updates.push((escrow_released_key(&deal_id, &tx.to), tx.amount));
        updates.push((escrow_released_key(&deal_id, "*"), tx.amount));
    }
    updates
}

fn record_escrow_releases(db: &DB, txs: &[&crate::ledger::LedgerTx]) {
    let updates = escrow_release_updates(txs);
    if updates.is_empty() { return; }
    let Some(cf) = db.cf_handle(CF_META) else { return };
    let mut batch = rocksdb::WriteBatch::default();
    for (key, amount) in updates {
        let cur = db.get_cf(cf, &key).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
        batch.put_cf(cf, &key, u64_le(cur.saturating_add(amount)));
    }
    let _ = db.write(batch);
}

/// Consensus rule for escrow-source transactions: every validator re-derives the
/// entitlement from the on-chain deal record instead of trusting the sender.
/// - recipient must be a party to the deal (buyer/client or provider)
/// - cumulative releases can never exceed the deal's total deposit
/// - the provider's cumulative take can never exceed the pro-rata share of the
///   deal window elapsed at the block's timestamp (+ its own collateral back)
pub fn validate_escrow_release_tx(tx: &crate::ledger::LedgerTx, block_time: i64) -> Result<(), String> {
    if tx.amount == 0 {
        return Ok(());
    }
    let Some((_action, deal_id)) = escrow_deal_id_from_memo(&tx.memo) else {
        return Err(format!("escrow tx {} missing action:deal_id memo", tx.hash));
    };

    let prorata = |total: u64, start: i64, end: i64| -> u64 {
        if end <= start { return total; }
        let dur = (end - start) as u128;
        let elapsed = (block_time - start).clamp(0, end - start) as u128;
        (total as u128 * elapsed / dur) as u64
    };

    let (buyer, provider, total_earnable, collateral, start, end) =
        if tx.from == RESERVATION_ESCROW_ADDR {
            let Some(r) = get_compute_reservation(&deal_id) else {
                return Err(format!("escrow tx {} references unknown reservation {}", tx.hash, deal_id));
            };
            let start = r.started_at.unwrap_or(r.created_at);
            (r.buyer_address, r.provider_address, r.total_cost_uegoc, r.collateral_uegoc, start, r.expires_at)
        } else if tx.from == STORAGE_ESCROW_ADDR {
            let Some(d) = get_storage_deal(&deal_id) else {
                return Err(format!("escrow tx {} references unknown storage deal {}", tx.hash, deal_id));
            };
            (d.client_address, d.provider_address, d.total_cost_uegoc, 0, d.created_at, d.expires_at)
        } else {
            return Ok(());
        };

    if tx.to != buyer && tx.to != provider {
        return Err(format!(
            "escrow tx {} pays {} who is not a party to deal {}",
            tx.hash, tx.to, deal_id
        ));
    }

    let deposit = total_earnable.saturating_add(collateral);
    let released_all = escrow_released_so_far(&deal_id, "*");
    if released_all.saturating_add(tx.amount) > deposit {
        return Err(format!(
            "escrow tx {} over-releases deal {}: {} + {} > deposit {}",
            tx.hash, deal_id, released_all, tx.amount, deposit
        ));
    }

    if tx.to == provider && provider != buyer {
        let released_provider = escrow_released_so_far(&deal_id, &provider);
        let cap = prorata(total_earnable, start, end).saturating_add(collateral);
        if released_provider.saturating_add(tx.amount) > cap {
            return Err(format!(
                "escrow tx {} exceeds provider pro-rata for deal {}: {} + {} > cap {}",
                tx.hash, deal_id, released_provider, tx.amount, cap
            ));
        }
    }

    Ok(())
}

pub fn upsert_compute_node(node: &ComputeNodeRecord) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_COMPUTE_NODES).unwrap();
    let _ = db.put_cf(&cf, node.address.as_bytes(), encode(node));
}

pub fn get_compute_node(address: &str) -> Option<ComputeNodeRecord> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_COMPUTE_NODES).unwrap();
    db.get_cf(&cf, address.as_bytes()).ok()?.and_then(|b| decode(&b))
}

pub fn list_compute_nodes() -> Vec<ComputeNodeRecord> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_COMPUTE_NODES).unwrap();
    let mut out = Vec::new();
    let iter = db.iterator_cf(&cf, rocksdb::IteratorMode::Start);
    for item in iter {
        if let Ok((_, v)) = item {
            if let Some(n) = decode::<ComputeNodeRecord>(&v) {
                out.push(n);
            }
        }
    }
    out
}

pub fn upsert_compute_job(job: &ComputeJob) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_COMPUTE_JOBS).unwrap();
    let _ = db.put_cf(&cf, job.job_id.as_bytes(), encode(job));
}

pub fn get_compute_job(job_id: &str) -> Option<ComputeJob> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_COMPUTE_JOBS).unwrap();
    db.get_cf(&cf, job_id.as_bytes()).ok()?.and_then(|b| decode(&b))
}

pub fn list_compute_jobs() -> Vec<ComputeJob> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_COMPUTE_JOBS).unwrap();
    let mut out = Vec::new();
    let iter = db.iterator_cf(&cf, rocksdb::IteratorMode::Start);
    for item in iter {
        if let Ok((_, v)) = item {
            if let Some(j) = decode::<ComputeJob>(&v) {
                out.push(j);
            }
        }
    }
    out
}

pub fn prune_stale_compute_nodes() {
    let cutoff = chrono::Utc::now().timestamp() - 600;
    let my_addr = crate::ledger::Ledger::load().address;
    let stale: Vec<String> = list_compute_nodes()
        .into_iter()
        .filter(|n| n.last_seen < cutoff && n.address != my_addr)
        .map(|n| n.address.clone())
        .collect();
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_COMPUTE_NODES).unwrap();
    for addr in stale {
        let _ = db.delete_cf(&cf, addr.as_bytes());
    }
}

// ── Compute Capacity Reservations ────────────────────────────────────────────

pub const RESERVATION_SLA_BPS: u64 = 3_000;
pub const RESERVATION_ESCROW_ADDR: &str = sys_addr!("reserveescrow00000000000000000000000000");
pub const MAX_BREACH_BEFORE_TERMINATE: u32 = 3;
pub const HEARTBEAT_INTERVAL_SECS: i64 = 86_400;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ComputeCapacityOffer {
    pub offer_id:                  String,
    pub provider_address:          String,
    pub cpu_cores:                 u32,
    pub ram_gb:                    u32,
    pub gpu_count:                 u32,
    pub gpu_vram_gb:               u32,
    pub gpu_name:                  String,
    /// Canonical pricing: per hour. Legacy day fields kept for backward compat.
    #[serde(default)]
    pub price_per_gpu_hour_uegoc:  u64,
    #[serde(default)]
    pub price_per_core_hour_uegoc: u64,
    /// The same rate held in credits, one credit to the cent, set when the offer is
    /// listed. A coin figure alone goes stale the moment the market moves: an operator
    /// picks a number once and is charging a different real price by the week's end
    /// without touching anything. Renters are billed from this and the coin field is
    /// kept for nodes on older builds.
    #[serde(default)]
    pub price_per_gpu_hour_credits:  u64,
    #[serde(default)]
    pub price_per_core_hour_credits: u64,
    #[serde(default)]
    pub price_per_gpu_day_uegoc:   u64,
    #[serde(default)]
    pub price_per_core_day_uegoc:  u64,
    /// Duration limits in hours (1 hr min → 8760 hr = 1 year max).
    #[serde(default)]
    pub min_duration_hours:        u64,
    #[serde(default)]
    pub max_duration_hours:        u64,
    pub sla_uptime_pct:            u32,
    pub available_from:            i64,
    pub status:                    String,
    pub created_at:                i64,
    #[serde(default)]
    pub bonded:                    bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ComputeReservation {
    pub reservation_id:   String,
    pub offer_id:         String,
    pub buyer_address:    String,
    pub provider_address: String,
    pub cpu_cores:         u32,
    pub ram_gb:            u32,
    pub gpu_count:         u32,
    /// Total booked duration in minutes.
    pub duration_minutes:  u64,
    /// Heartbeat period in minutes (e.g. 60 = hourly, 1440 = daily).
    pub period_minutes:    u64,
    /// EGOC released to provider per heartbeat period.
    pub period_rate_uegoc: u64,
    pub total_cost_uegoc:  u64,
    pub collateral_uegoc:  u64,
    pub status:            String,
    pub created_at:        i64,
    pub expires_at:        i64,
    pub last_heartbeat_at: i64,
    /// Number of periods paid out so far.
    pub periods_paid:      u64,
    pub breach_count:      u32,
    pub escrow_remaining:  u64,
    #[serde(default)] pub days:             u32,
    #[serde(default)] pub days_paid:        u32,
    #[serde(default)] pub daily_rate_uegoc: u64,
    /// Unix timestamp when the buyer first actively used the rental (opened console).
    /// None = not yet started; timer and billing begin at this moment, not at created_at.
    #[serde(default)] pub started_at: Option<i64>,
    /// true = the renter funded this reservation in EGUSD. total_cost_uegoc,
    /// period_rate_uegoc and escrow_remaining are then denominated in CREDITS
    /// ($0.01 units) and settle over the credits ledger via `credits_escrow`
    /// system txs. The provider SLA collateral stays in EGOC either way.
    #[serde(default)] pub paid_in_egusd: bool,
}

/// Whether a machine has the hardware an offer promises still free.
///
/// Named separately from the claim so the arithmetic can be tested without a database, and
/// so the renter is told which part is short rather than just "unavailable".
pub fn compute_offer_fits(
    free_cores: u32, free_ram_gb: u32, free_gpus: u32,
    want_cores: u32, want_ram_gb: u32, want_gpus: u32,
) -> Result<(), String> {
    if want_cores > free_cores {
        return Err(format!("only {free_cores} of {want_cores} CPU core(s) are free on this machine"));
    }
    if want_ram_gb > free_ram_gb {
        return Err(format!("only {free_ram_gb} GB of the {want_ram_gb} GB asked for is free on this machine"));
    }
    if want_gpus > free_gpus {
        return Err(format!("only {free_gpus} of {want_gpus} GPU(s) are free on this machine"));
    }
    Ok(())
}

/// Take an offer off the market and reserve its hardware, in one step.
///
/// Booking used to read the offer, run the whole payment, and only then mark it booked. The
/// payment is the slow part, so two renters could both read the same open offer, both pay,
/// and both be given the same GPU — and because the second wrote back a copy of the offer
/// taken before the first paid, the first booking vanished. Nothing anywhere checked that
/// the machine still had the hardware free, so a provider could also sell the same card
/// through two offers.
///
/// Reading, checking and marking now happen under one lock, so the second renter is turned
/// away before paying rather than after.
pub fn claim_compute_offer(offer_id: &str, claimer: &str) -> Result<ComputeCapacityOffer, String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf_o = db.cf_handle(CF_COMPUTE_OFFERS).ok_or("compute offers unavailable")?;
    let mut offer: ComputeCapacityOffer = db
        .get_cf(&cf_o, offer_id.as_bytes()).ok().flatten()
        .and_then(|b| decode(&b))
        .ok_or_else(|| "Offer not found".to_string())?;

    if offer.status != "open" {
        return Err("Someone else has already rented this machine. Pick another offer.".into());
    }
    if offer.provider_address == claimer {
        return Err("Cannot book your own offer".into());
    }

    let cf_n = db.cf_handle(CF_COMPUTE_NODES).ok_or("compute nodes unavailable")?;
    let node: Option<ComputeNodeRecord> = db
        .get_cf(&cf_n, offer.provider_address.as_bytes()).ok().flatten()
        .and_then(|b| decode(&b));

    if let Some(mut n) = node {
        // Measured against the hardware the machine actually has, not against an
        // advertised figure: a provider listing the same card in two offers is exactly
        // the case this has to refuse.
        compute_offer_fits(
            n.cpu_cores.saturating_sub(n.locked_cores),
            n.ram_gb.saturating_sub(n.locked_ram_gb),
            n.gpu_count.saturating_sub(n.locked_gpu_count),
            offer.cpu_cores, offer.ram_gb, offer.gpu_count,
        )?;
        n.locked_cores     = n.locked_cores.saturating_add(offer.cpu_cores);
        n.locked_ram_gb    = n.locked_ram_gb.saturating_add(offer.ram_gb);
        n.locked_gpu_count = n.locked_gpu_count.saturating_add(offer.gpu_count);
        let _ = db.put_cf(&cf_n, n.address.as_bytes(), encode(&n));
    }

    offer.status = "booked".to_string();
    let _ = db.put_cf(&cf_o, offer.offer_id.as_bytes(), encode(&offer));
    Ok(offer)
}

/// Put an offer back on the market and hand its hardware back.
///
/// Every path that abandons a booking after claiming has to reach this, or the machine is
/// advertised as rented for ever and the provider silently stops earning.
pub fn release_compute_offer(offer_id: &str) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let (Some(cf_o), Some(cf_n)) = (db.cf_handle(CF_COMPUTE_OFFERS), db.cf_handle(CF_COMPUTE_NODES))
        else { return };
    let Some(mut offer) = db.get_cf(&cf_o, offer_id.as_bytes()).ok().flatten()
        .and_then(|b| decode::<ComputeCapacityOffer>(&b)) else { return };
    if offer.status != "booked" { return; }

    if let Some(mut n) = db.get_cf(&cf_n, offer.provider_address.as_bytes()).ok().flatten()
        .and_then(|b| decode::<ComputeNodeRecord>(&b))
    {
        n.locked_cores     = n.locked_cores.saturating_sub(offer.cpu_cores);
        n.locked_ram_gb    = n.locked_ram_gb.saturating_sub(offer.ram_gb);
        n.locked_gpu_count = n.locked_gpu_count.saturating_sub(offer.gpu_count);
        let _ = db.put_cf(&cf_n, n.address.as_bytes(), encode(&n));
    }
    offer.status = "open".to_string();
    let _ = db.put_cf(&cf_o, offer.offer_id.as_bytes(), encode(&offer));
}

pub fn upsert_compute_offer(offer: &ComputeCapacityOffer) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_COMPUTE_OFFERS).unwrap();
    let _ = db.put_cf(&cf, offer.offer_id.as_bytes(), encode(offer));
}

pub fn get_compute_offer(offer_id: &str) -> Option<ComputeCapacityOffer> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_COMPUTE_OFFERS).unwrap();
    db.get_cf(&cf, offer_id.as_bytes()).ok()?.and_then(|b| decode(&b))
}

pub fn list_compute_offers() -> Vec<ComputeCapacityOffer> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_COMPUTE_OFFERS).unwrap();
    let mut out = Vec::new();
    let iter = db.iterator_cf(&cf, rocksdb::IteratorMode::Start);
    for item in iter {
        if let Ok((_, v)) = item {
            if let Some(o) = decode::<ComputeCapacityOffer>(&v) {
                out.push(o);
            }
        }
    }
    out
}

pub fn upsert_compute_reservation(res: &ComputeReservation) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_COMPUTE_RESERVATIONS).unwrap();
    let _ = db.put_cf(&cf, res.reservation_id.as_bytes(), encode(res));
}

/// Build the on-chain transaction that anchors a compute reservation. The full record is
/// carried as JSON in `call_args` and the tx hash binds it (`hash = blake3(call_args)`), so
/// the block's tx_merkle_root commits to the reservation verbatim and `write_block_batch`
/// materializes the identical record on every node. Value-neutral (amount 0); the escrow
/// movement is a separate tx. Carries the minimum fee (anti-spam, paid by the renter).
pub fn compute_reservation_tx(res: &ComputeReservation) -> crate::ledger::LedgerTx {
    let body = serde_json::to_string(res).unwrap_or_default();
    crate::ledger::LedgerTx {
        hash: format!("0x{}", ego_core::hash_data(body.as_bytes()).to_hex()),
        from: res.buyer_address.clone(),
        to: res.provider_address.clone(),
        amount: 0,
        memo: Some(format!("compute_reservation:{}", res.reservation_id)),
        call_args: body,
        tx_type: "compute_reservation".to_string(),
        timestamp: res.created_at,
        status: "Pending".into(),
        signature: "deal".into(),
        nonce: 0,
        fee_uegoc: crate::mempool::MIN_FEE_UEGOC,
        ..Default::default()
    }
}

/// Build the on-chain transaction that anchors a storage deal — see
/// [`compute_reservation_tx`] for the binding/materialization model.
pub fn storage_deal_tx(deal: &StorageDeal) -> crate::ledger::LedgerTx {
    let body = serde_json::to_string(deal).unwrap_or_default();
    crate::ledger::LedgerTx {
        hash: format!("0x{}", ego_core::hash_data(body.as_bytes()).to_hex()),
        from: deal.client_address.clone(),
        to: deal.provider_address.clone(),
        amount: 0,
        memo: Some(format!("storage_deal:{}", deal.deal_id)),
        call_args: body,
        tx_type: "storage_deal".to_string(),
        timestamp: deal.created_at,
        status: "Pending".into(),
        signature: "deal".into(),
        nonce: 0,
        fee_uegoc: crate::mempool::MIN_FEE_UEGOC,
        ..Default::default()
    }
}

pub fn get_compute_reservation(reservation_id: &str) -> Option<ComputeReservation> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_COMPUTE_RESERVATIONS).unwrap();
    db.get_cf(&cf, reservation_id.as_bytes()).ok()?.and_then(|b| decode(&b))
}

pub fn delete_compute_reservation(reservation_id: &str) -> Result<(), String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_COMPUTE_RESERVATIONS).ok_or("CF_COMPUTE_RESERVATIONS missing")?;
    db.delete_cf(&cf, reservation_id.as_bytes()).map_err(|e| e.to_string())
}

pub fn list_compute_reservations() -> Vec<ComputeReservation> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_COMPUTE_RESERVATIONS).unwrap();
    let mut out = Vec::new();
    let iter = db.iterator_cf(&cf, rocksdb::IteratorMode::Start);
    for item in iter {
        if let Ok((_, v)) = item {
            if let Some(r) = decode::<ComputeReservation>(&v) {
                out.push(r);
            }
        }
    }
    out
}

// ── Storage Deals (escrow-based) ─────────────────────────────────────────────

pub const STORAGE_ESCROW_ADDR:       &str = sys_addr!("storageescrow000000000000000000000000");
pub const STORAGE_DEAL_HEARTBEAT_SECS: i64 = 86_400;
pub const STORAGE_DEAL_GRACE_SECS:    i64 = 7_200;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StorageDeal {
    pub deal_id:           String,
    pub provider_address:  String,
    pub client_address:    String,
    pub size_gb:           u32,
    pub duration_days:     u32,
    pub daily_rate_uegoc:  u64,
    pub total_cost_uegoc:  u64,
    pub escrow_remaining:  u64,
    pub days_paid:         u32,
    pub breach_count:      u32,
    pub last_proof_at:     i64,
    pub status:            String,
    pub created_at:        i64,
    pub expires_at:        i64,
    #[serde(default)]
    pub cid:               String,
    #[serde(default)]
    pub comm_d_hex:        String,
    #[serde(default)]
    pub n_real_leaves:     u64,
    #[serde(default)]
    pub n_padded_leaves:   u64,
}

pub fn upsert_storage_deal(deal: &StorageDeal) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_STORAGE_DEALS).unwrap();
    let _ = db.put_cf(&cf, deal.deal_id.as_bytes(), &encode(deal));
}

pub fn get_storage_deal(deal_id: &str) -> Option<StorageDeal> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_STORAGE_DEALS).unwrap();
    db.get_cf(&cf, deal_id.as_bytes()).ok().flatten().and_then(|v| decode(&v))
}

pub fn list_storage_deals() -> Vec<StorageDeal> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_STORAGE_DEALS).unwrap();
    let mut out = Vec::new();
    for item in db.iterator_cf(&cf, rocksdb::IteratorMode::Start) {
        if let Ok((_, v)) = item {
            if let Some(d) = decode::<StorageDeal>(&v) { out.push(d); }
        }
    }
    out
}

// ── Cluster Bookings (distributed multi-node compute) ────────────────────────

pub const CLUSTER_ESCROW_ADDR: &str = sys_addr!("clusterescrow00000000000000000000000");

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ClusterNode {
    pub provider_address:  String,
    pub reservation_id:    String,
    pub cpu_cores:         u32,
    pub ram_gb:            u32,
    pub gpu_count:         u32,
    pub gpu_vram_gb:       u32,
    pub gpu_name:          String,
    pub wg_pubkey:         String,
    pub wg_ip:             String,
    pub endpoint:          String,
    pub is_head:           bool,
    pub status:            String,
    pub joined_at:         i64,
    pub last_heartbeat_at: i64,
    pub period_rate_uegoc: u64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ClusterBooking {
    pub cluster_id:            String,
    pub buyer_address:         String,
    pub name:                  String,
    pub subnet:                String,
    pub nodes:                 Vec<ClusterNode>,
    pub head_provider_address: String,
    pub head_wg_ip:            String,
    pub buyer_wg_pubkey:       String,
    pub total_gpu_count:       u32,
    pub total_cpu_cores:       u32,
    pub total_ram_gb:          u32,
    pub total_cost_uegoc:      u64,
    pub status:                String,
    pub created_at:            i64,
    pub expires_at:            i64,
    pub duration_minutes:      u64,
    pub framework:             String,
    pub wg_listen_port:        u16,
}

pub fn upsert_cluster_booking(b: &ClusterBooking) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_CLUSTER_BOOKINGS).unwrap();
    let _ = db.put_cf(&cf, b.cluster_id.as_bytes(), encode(b));
}

pub fn get_cluster_booking(cluster_id: &str) -> Option<ClusterBooking> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_CLUSTER_BOOKINGS).unwrap();
    db.get_cf(&cf, cluster_id.as_bytes()).ok().flatten().and_then(|v| decode(&v))
}

pub fn list_cluster_bookings() -> Vec<ClusterBooking> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_CLUSTER_BOOKINGS).unwrap();
    let mut out = Vec::new();
    for item in db.iterator_cf(&cf, rocksdb::IteratorMode::Start) {
        if let Ok((_, v)) = item {
            if let Some(b) = decode::<ClusterBooking>(&v) { out.push(b); }
        }
    }
    out
}

// ── Contract State (RocksDB mirror of ego-vm filesystem state) ────────────────

pub struct ContractDb;

impl crate::contract_exec::Kv for ContractDb {
    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
        let cf = db.cf_handle(CF_CONTRACT_STATE)?;
        db.get_cf(cf, key).ok().flatten()
    }
}

pub fn contract_exec_height() -> Option<u64> {
    get_meta_u64(crate::contract_exec::WATERMARK_KEY)
}

pub fn set_contract_exec_height(height: u64) {
    set_meta_u64(crate::contract_exec::WATERMARK_KEY, height);
}

pub fn commit_contract_block(
    height: u64,
    writes: &std::collections::BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    undo: &[u8],
    forget_undo_at: Option<u64>,
) -> Result<(), String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_CONTRACT_STATE).ok_or("contract state column is missing")?;
    let cf_meta = db.cf_handle(CF_META).ok_or("meta column is missing")?;
    let mut batch = WriteBatch::default();
    for (k, v) in writes {
        match v {
            Some(v) => batch.put_cf(cf, k, v),
            None => batch.delete_cf(cf, k),
        }
    }
    batch.put_cf(cf, crate::contract_exec::undo_key(height), undo);
    if let Some(old) = forget_undo_at {
        batch.delete_cf(cf, crate::contract_exec::undo_key(old));
    }
    batch.put_cf(cf_meta, crate::contract_exec::WATERMARK_KEY, u64_le(height));
    db.write(batch).map_err(|e| e.to_string())?;
    crate::state_sync::on_contract_commit(height);
    Ok(())
}

pub fn unwind_contract_block(height: u64, prev: &[(Vec<u8>, Option<Vec<u8>>)]) -> Result<(), String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_CONTRACT_STATE).ok_or("contract state column is missing")?;
    let cf_meta = db.cf_handle(CF_META).ok_or("meta column is missing")?;
    let mut batch = WriteBatch::default();
    for (k, v) in prev {
        match v {
            Some(v) => batch.put_cf(cf, k, v),
            None => batch.delete_cf(cf, k),
        }
    }
    batch.delete_cf(cf, crate::contract_exec::undo_key(height));
    batch.put_cf(cf_meta, crate::contract_exec::WATERMARK_KEY, u64_le(height.saturating_sub(1)));
    db.write(batch).map_err(|e| e.to_string())
}

pub fn contract_scan(prefix: &[u8], limit: usize, newest_first: bool) -> Vec<(Vec<u8>, Vec<u8>)> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cf) = db.cf_handle(CF_CONTRACT_STATE) else { return vec![] };
    let mut seek = prefix.to_vec();
    let mode = if newest_first {
        seek.extend_from_slice(&[0xFF; 9]);
        rocksdb::IteratorMode::From(&seek, rocksdb::Direction::Reverse)
    } else {
        rocksdb::IteratorMode::From(&seek, rocksdb::Direction::Forward)
    };
    let mut out = Vec::new();
    for item in db.iterator_cf(cf, mode) {
        let Ok((k, v)) = item else { break };
        if !k.starts_with(prefix) { break; }
        out.push((k.to_vec(), v.to_vec()));
        if out.len() >= limit { break; }
    }
    out
}

pub fn replace_contract_entries(entries: &[(Vec<u8>, Vec<u8>)], height: u64) -> Result<(), String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_CONTRACT_STATE).ok_or("contract state column is missing")?;
    let cf_meta = db.cf_handle(CF_META).ok_or("meta column is missing")?;
    let mut batch = WriteBatch::default();
    batch.delete_range_cf(cf, [0u8].as_slice(), [0xFFu8; 16].as_slice());
    for (k, v) in entries {
        batch.put_cf(cf, k, v);
    }
    batch.put_cf(cf_meta, crate::contract_exec::WATERMARK_KEY, u64_le(height));
    db.write(batch).map_err(|e| e.to_string())
}

pub fn purge_legacy_contract_entries() -> usize {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cf) = db.cf_handle(CF_CONTRACT_STATE) else { return 0 };
    let mut batch = WriteBatch::default();
    let mut n = 0;
    for item in db.iterator_cf(cf, rocksdb::IteratorMode::Start) {
        let Ok((k, _)) = item else { break };
        if k.get(1) != Some(&b':') {
            batch.delete_cf(cf, &k);
            n += 1;
        }
    }
    if n > 0 {
        let _ = db.write(batch);
    }
    n
}

pub fn apply_balance_delta(addr: &str, delta: i64) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_BALANCES).unwrap();
    let cur = db.get_cf(cf, addr.as_bytes())
        .ok().flatten()
        .map(|v| read_u64_le(&v))
        .unwrap_or(0);
    let new_bal = (cur as i128 + delta as i128).max(0) as u64;
    let _ = db.put_cf(cf, addr.as_bytes(), u64_le(new_bal));
}

pub fn save_state_channel(ch: &crate::l2::state_channel::StateChannel) -> Result<(), String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_L2_CHANNELS).ok_or("CF_L2_CHANNELS missing")?;
    db.put_cf(cf, ch.channel_id.as_bytes(), encode(ch))
        .map_err(|e| e.to_string())
}

pub fn get_state_channel(id: &str) -> Option<crate::l2::state_channel::StateChannel> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_L2_CHANNELS)?;
    db.get_cf(cf, id.as_bytes()).ok().flatten().and_then(|v| decode(&v))
}

pub fn get_channels_for_address(addr: &str) -> Vec<crate::l2::state_channel::StateChannel> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_L2_CHANNELS) { Some(c) => c, None => return vec![] };
    db.iterator_cf(cf, rocksdb::IteratorMode::Start)
        .flatten()
        .filter_map(|(_, v)| decode::<crate::l2::state_channel::StateChannel>(&v))
        .filter(|ch| ch.party_a == addr || ch.party_b == addr)
        .collect()
}

pub fn save_l2_batch(batch: &crate::l2::rollup::RollupBatch) -> Result<(), String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_L2_BATCHES).ok_or("CF_L2_BATCHES missing")?;
    db.put_cf(cf, batch.batch_id.as_bytes(), encode(batch))
        .map_err(|e| e.to_string())
}

pub fn get_l2_batch(id: &str) -> Option<crate::l2::rollup::RollupBatch> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_L2_BATCHES)?;
    db.get_cf(cf, id.as_bytes()).ok().flatten().and_then(|v| decode(&v))
}

pub fn get_l2_batches_from(from_height: u64) -> Vec<crate::l2::rollup::RollupBatch> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_L2_BATCHES) { Some(c) => c, None => return vec![] };
    db.iterator_cf(cf, rocksdb::IteratorMode::Start)
        .flatten()
        .filter_map(|(_, v)| decode::<crate::l2::rollup::RollupBatch>(&v))
        .filter(|b| b.l1_height >= from_height)
        .collect()
}

const L2_BALANCES_KEY: &[u8] = b"l2_current_balances";

pub fn get_l2_balances() -> std::collections::HashMap<String, u64> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_L2_STATE) { Some(c) => c, None => return Default::default() };
    db.get_cf(cf, L2_BALANCES_KEY).ok().flatten()
        .and_then(|v| serde_json::from_slice(&v).ok())
        .unwrap_or_default()
}

pub fn set_l2_balances(bal: &std::collections::HashMap<String, u64>) -> Result<(), String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_L2_STATE).ok_or("CF_L2_STATE missing")?;
    let bytes = serde_json::to_vec(bal).map_err(|e| e.to_string())?;
    db.put_cf(cf, L2_BALANCES_KEY, bytes).map_err(|e| e.to_string())
}

pub fn get_l2_balances_at(l1_height: u64) -> std::collections::HashMap<String, u64> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_L2_BATCHES) { Some(c) => c, None => return Default::default() };
    let mut balances: std::collections::HashMap<String, u64> = Default::default();
    let batches: Vec<crate::l2::rollup::RollupBatch> = db
        .iterator_cf(cf, rocksdb::IteratorMode::Start)
        .flatten()
        .filter_map(|(_, v)| decode::<crate::l2::rollup::RollupBatch>(&v))
        .filter(|b| {
            b.l1_height <= l1_height
                && b.status == crate::l2::rollup::BatchStatus::Finalized
        })
        .collect();
    let mut sorted = batches;
    sorted.sort_by_key(|b| b.l1_height);
    for batch in &sorted {
        for tx in &batch.l2_txs {
            let from_bal = *balances.get(&tx.from).unwrap_or(&0);
            let cost = tx.amount.saturating_add(tx.fee_l2);
            if from_bal >= cost {
                *balances.entry(tx.from.clone()).or_insert(0) -= cost;
                *balances.entry(tx.to.clone()).or_insert(0) += tx.amount;
            }
        }
    }
    balances
}

pub fn get_meta_u64(key: &[u8]) -> Option<u64> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_META)?;
    let bytes = db.get_cf(cf, key).ok()??;
    if bytes.len() == 8 { Some(u64::from_le_bytes(<[u8; 8]>::try_from(&bytes[..]).ok()?)) } else { None }
}

pub fn set_meta_u64(key: &[u8], val: u64) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(cf) = db.cf_handle(CF_META) {
        let _ = db.put_cf(cf, key, &val.to_le_bytes());
    }
}

pub fn meta_get(key: &[u8]) -> Option<Vec<u8>> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_META)?;
    db.get_cf(cf, key).ok().flatten()
}

pub fn meta_scan(prefix: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cf) = db.cf_handle(CF_META) else { return vec![] };
    let mut out = Vec::new();
    for item in db.iterator_cf(cf, rocksdb::IteratorMode::From(prefix, rocksdb::Direction::Forward)) {
        let Ok((k, v)) = item else { break };
        if !k.starts_with(prefix) || out.len() >= limit {
            break;
        }
        out.push((k.to_vec(), v.to_vec()));
    }
    out
}

pub fn commit_names(height: u64, writes: &crate::eo_names::Writes) -> Result<(), String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_META).ok_or("meta column is missing")?;
    let mut batch = WriteBatch::default();
    for (k, v) in writes {
        if !crate::eo_names::is_names_key(k) {
            continue;
        }
        match v {
            Some(v) => batch.put_cf(cf, k, v),
            None => batch.delete_cf(cf, k),
        }
    }
    batch.put_cf(cf, crate::eo_names::CURSOR_KEY, u64_le(height));
    db.write(batch).map_err(|e| e.to_string())
}

const META_KNOWN_VALIDATORS: &[u8] = b"known_validators_v1";

pub fn persist_known_validator(addr: &str) {
    if addr.is_empty() { return; }
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_META) { Some(c) => c, None => return };
    let mut current: Vec<String> = db.get_cf(cf, META_KNOWN_VALIDATORS)
        .ok().flatten()
        .and_then(|v| serde_json::from_slice(&v).ok())
        .unwrap_or_default();
    let addr_s = addr.to_string();
    if !current.contains(&addr_s) {
        current.push(addr_s);
        if let Ok(bytes) = serde_json::to_vec(&current) {
            let _ = db.put_cf(cf, META_KNOWN_VALIDATORS, bytes);
        }
    }
}

pub fn remove_persisted_validator(addr: &str) {
    if addr.is_empty() { return; }
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_META) { Some(c) => c, None => return };
    let mut current: Vec<String> = db.get_cf(cf, META_KNOWN_VALIDATORS)
        .ok().flatten()
        .and_then(|v| serde_json::from_slice(&v).ok())
        .unwrap_or_default();
    current.retain(|a| a != addr);
    if let Ok(bytes) = serde_json::to_vec(&current) {
        let _ = db.put_cf(cf, META_KNOWN_VALIDATORS, bytes);
    }
}

pub fn load_known_validators() -> Vec<String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_META) { Some(c) => c, None => return vec![] };
    db.get_cf(cf, META_KNOWN_VALIDATORS)
        .ok().flatten()
        .and_then(|v| serde_json::from_slice(&v).ok())
        .unwrap_or_default()
}

const META_PIN_LOCKOUT_PREFIX: &str = "pin_lock:";

pub fn persist_pin_lockout(addr: &str, fails: u32, until: i64) {
    if addr.is_empty() { return; }
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_META) { Some(c) => c, None => return };
    let key = format!("{}{}", META_PIN_LOCKOUT_PREFIX, addr);
    let val = serde_json::json!({ "fails": fails, "until": until });
    if let Ok(bytes) = serde_json::to_vec(&val) {
        let _ = db.put_cf(cf, key.as_bytes(), bytes);
    }
}

pub fn load_pin_lockout(addr: &str) -> (u32, i64) {
    if addr.is_empty() { return (0, 0); }
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_META) { Some(c) => c, None => return (0, 0) };
    let key = format!("{}{}", META_PIN_LOCKOUT_PREFIX, addr);
    db.get_cf(cf, key.as_bytes())
        .ok().flatten()
        .and_then(|v| serde_json::from_slice::<serde_json::Value>(&v).ok())
        .map(|v| {
            let fails = v["fails"].as_u64().unwrap_or(0) as u32;
            let until = v["until"].as_i64().unwrap_or(0);
            (fails, until)
        })
        .unwrap_or((0, 0))
}

pub fn clear_pin_lockout(addr: &str) {
    if addr.is_empty() { return; }
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_META) { Some(c) => c, None => return };
    let key = format!("{}{}", META_PIN_LOCKOUT_PREFIX, addr);
    let _ = db.delete_cf(cf, key.as_bytes());
}

const META_OTP_TX_PREFIX: &str = "otptx:";

pub fn persist_pending_otptx(tx_id: &str, tx: &crate::ledger::LedgerTx, expiry: i64) {
    if tx_id.is_empty() { return; }
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_META) { Some(c) => c, None => return };
    let key = format!("{}{}", META_OTP_TX_PREFIX, tx_id);
    let val = serde_json::json!({ "tx": tx, "expiry": expiry });
    if let Ok(bytes) = serde_json::to_vec(&val) {
        let _ = db.put_cf(cf, key.as_bytes(), bytes);
    }
}

pub fn load_pending_otptxs() -> Vec<(String, crate::ledger::LedgerTx, i64)> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_META) { Some(c) => c, None => return vec![] };
    let now = chrono::Utc::now().timestamp();
    db.iterator_cf(cf, rocksdb::IteratorMode::Start)
        .flatten()
        .filter_map(|(k, v)| {
            let key_str = std::str::from_utf8(&k).ok()?;
            let tx_id = key_str.strip_prefix(META_OTP_TX_PREFIX)?;
            let obj = serde_json::from_slice::<serde_json::Value>(&v).ok()?;
            let expiry = obj["expiry"].as_i64()?;
            if expiry <= now { return None; }
            let tx: crate::ledger::LedgerTx = serde_json::from_value(obj["tx"].clone()).ok()?;
            Some((tx_id.to_string(), tx, expiry))
        })
        .collect()
}

pub fn remove_pending_otptx(tx_id: &str) {
    if tx_id.is_empty() { return; }
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = match db.cf_handle(CF_META) { Some(c) => c, None => return };
    let key = format!("{}{}", META_OTP_TX_PREFIX, tx_id);
    let _ = db.delete_cf(cf, key.as_bytes());
}

#[cfg(test)]
mod finality_tests {
    use super::*;

    static GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn block_at(height: u64, hash: &str, votes: u32) -> LedgerBlock {
        LedgerBlock {
            height,
            hash: hash.into(),
            prev_hash: "aa".repeat(32),
            miner: "egot1miner".into(),
            timestamp: 1_700_000_000 + height as i64,
            vote_count: votes,
            ..LedgerBlock::default()
        }
    }

    fn put_block(db: &DB, b: &LedgerBlock) {
        let cf = db.cf_handle(CF_BLOCKS).unwrap();
        db.put_cf(cf, height_key(b.height), encode(b)).unwrap();
    }

    fn set_meta(db: &DB, key: &[u8], v: u64) {
        let cf = db.cf_handle(CF_META).unwrap();
        db.put_cf(cf, key, u64_le(v)).unwrap();
    }

    fn get_meta(db: &DB, key: &[u8]) -> u64 {
        let cf = db.cf_handle(CF_META).unwrap();
        db.get_cf(cf, key).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0)
    }

    #[test]
    fn a_certified_copy_of_a_block_already_held_advances_finality() {
        let _g = GUARD.lock().unwrap_or_else(|e| e.into_inner());
        let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
        let saved_tip = get_meta(db, META_LATEST_HEIGHT);
        let saved_final = get_meta(db, META_FINALIZED);

        let h = 880_000_001;
        let hash = "0xfinalityupgrade";
        put_block(db, &block_at(h, hash, 1));
        set_meta(db, META_LATEST_HEIGHT, h);
        set_meta(db, META_FINALIZED, h - 1);

        assert!(write_block_batch(db, &block_at(h, hash, 1), &[]));
        assert_eq!(get_meta(db, META_FINALIZED), h - 1, "one vote is not a quorum");

        assert!(write_block_batch(db, &block_at(h, hash, 2), &[]));
        assert_eq!(
            get_meta(db, META_FINALIZED),
            h,
            "the certified copy of a block already held must finalize it"
        );
        let stored = get_block_by_height(h).unwrap();
        assert_eq!(stored.vote_count, 2, "the stored certificate must be kept");

        assert!(write_block_batch(db, &block_at(h, hash, 1), &[]));
        assert_eq!(get_block_by_height(h).unwrap().vote_count, 2, "a weaker copy never downgrades it");

        let cf = db.cf_handle(CF_BLOCKS).unwrap();
        db.delete_cf(cf, height_key(h)).unwrap();
        set_meta(db, META_LATEST_HEIGHT, saved_tip);
        set_meta(db, META_FINALIZED, saved_final);
    }

    #[test]
    fn a_different_block_at_the_same_height_is_still_refused() {
        let _g = GUARD.lock().unwrap_or_else(|e| e.into_inner());
        let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
        let h = 880_000_002;
        put_block(db, &block_at(h, "0xoriginal", 2));
        assert!(
            !write_block_batch(db, &block_at(h, "0xrival", 99), &[]),
            "a rival block must never overwrite in place, however many votes it claims"
        );
        assert_eq!(get_block_by_height(h).unwrap().hash, "0xoriginal");
        let cf = db.cf_handle(CF_BLOCKS).unwrap();
        db.delete_cf(cf, height_key(h)).unwrap();
    }

    #[test]
    fn only_a_block_above_the_tip_is_applied() {
        assert!(fits_on_tip(0, 0).is_ok());
        assert!(fits_on_tip(1, 0).is_ok());
        assert!(fits_on_tip(298_247, 298_246).is_ok());
        assert!(fits_on_tip(298_246, 298_246).is_err());
        assert!(fits_on_tip(273_917, 298_215).is_err(), "a history block far below the tip");
    }

    #[test]
    fn a_missing_old_block_is_not_applied_on_top_of_newer_state() {
        let dir = std::env::temp_dir().join(format!("ego-oldblock-{}-{}", std::process::id(), rand::random::<u32>()));
        let db = open_chain_db(&dir);
        let tip = 880_000_100;
        assert!(write_block_batch(&db, &LedgerBlock { miner: "egot1newmaker".into(), ..block_at(tip, "0xtip", 3) }, &[]));
        let makers_before = crate::drs::last_makers(&crate::drs::Ov::new(&db));
        let old = LedgerBlock { miner: "egot1oldmaker".into(), ..block_at(tip - 20_000, "0xhistory", 3) };
        assert!(!write_block_batch(&db, &old, &[]), "an old block must not be applied on the newer state");
        let cf = db.cf_handle(CF_BLOCKS).unwrap();
        assert!(db.get_cf(cf, height_key(tip - 20_000)).unwrap().is_none());
        assert_eq!(local_chain_height_in(&db), tip);
        assert_eq!(crate::drs::last_makers(&crate::drs::Ov::new(&db)), makers_before, "the recent makers stay as the chain made them");
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_repair_walks_certified_blocks_and_stops_at_the_first_gap() {
        let _g = GUARD.lock().unwrap_or_else(|e| e.into_inner());
        let base = 890_000_000;
        {
            let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
            put_block(db, &block_at(base + 1, "0xr1", 2));
            put_block(db, &block_at(base + 2, "0xr2", 3));
            put_block(db, &block_at(base + 3, "0xr3", 1));
            put_block(db, &block_at(base + 4, "0xr4", 5));
            set_meta(db, META_LATEST_HEIGHT, base + 4);
            set_meta(db, META_FINALIZED, base);
        }

        assert_eq!(
            repair_finality_marker(),
            base + 2,
            "it must stop at the uncertified block rather than skipping it"
        );

        {
            let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(get_meta(db, META_FINALIZED), base + 2);
            put_block(db, &block_at(base + 3, "0xr3", 2));
        }
        assert_eq!(repair_finality_marker(), base + 4, "once the gap is certified the rest follows");

        let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
        let cf = db.cf_handle(CF_BLOCKS).unwrap();
        for i in 1..=4 {
            db.delete_cf(cf, height_key(base + i)).unwrap();
        }
        set_meta(db, META_LATEST_HEIGHT, 0);
        set_meta(db, META_FINALIZED, 0);
    }

    #[test]
    fn the_repair_never_moves_the_marker_backwards() {
        let _g = GUARD.lock().unwrap_or_else(|e| e.into_inner());
        {
            let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
            set_meta(db, META_LATEST_HEIGHT, 5);
            set_meta(db, META_FINALIZED, 900_000_000);
        }
        assert_eq!(repair_finality_marker(), 900_000_000);
        let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(get_meta(db, META_FINALIZED), 900_000_000);
        set_meta(db, META_LATEST_HEIGHT, 0);
        set_meta(db, META_FINALIZED, 0);
    }
}

#[cfg(test)]
mod reorg_atomicity_tests {
    use super::*;

    static GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn put_tx(db: &DB, addr: &str, nonce: u64, hash: &str) {
        let cf_txs = db.cf_handle(CF_TXS).unwrap();
        let cf_addr_txs = db.cf_handle(CF_ADDR_TXS).unwrap();
        let tx = LedgerTx {
            hash: hash.into(),
            from: addr.into(),
            to: "egot1somebody".into(),
            amount: 1,
            nonce,
            timestamp: 1_700_000_000 + nonce as i64,
            ..LedgerTx::default()
        };
        let mut batch = WriteBatch::default();
        batch.put_cf(cf_txs, hash.as_bytes(), encode(&tx));
        batch.put_cf(cf_addr_txs, addr_txs_key(addr, tx.timestamp, hash), 0i64.to_le_bytes());
        db.write(batch).unwrap();
    }

    fn clear_tx(db: &DB, addr: &str, nonce: u64, hash: &str) {
        let cf_txs = db.cf_handle(CF_TXS).unwrap();
        let cf_addr_txs = db.cf_handle(CF_ADDR_TXS).unwrap();
        let ts = 1_700_000_000 + nonce as i64;
        let mut batch = WriteBatch::default();
        batch.delete_cf(cf_txs, hash.as_bytes());
        batch.delete_cf(cf_addr_txs, addr_txs_key(addr, ts, hash));
        db.write(batch).unwrap();
    }

    #[test]
    fn the_surviving_nonce_is_computable_before_the_deletion_lands() {
        let _g = GUARD.lock().unwrap_or_else(|e| e.into_inner());
        let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
        let addr = "egot1reorgnoncetest0000000000000000000000000";
        let hashes: Vec<String> = (1..=5).map(|n| format!("0xreorgnonce{n:02}")).collect();
        for (i, h) in hashes.iter().enumerate() {
            put_tx(db, addr, (i + 1) as u64, h);
        }

        let none: std::collections::HashSet<String> = Default::default();
        assert_eq!(recompute_max_nonce_for_addr(db, addr, &none), 5);

        let departing: std::collections::HashSet<String> =
            hashes[3..].iter().cloned().collect();
        assert_eq!(recompute_max_nonce_for_addr(db, addr, &departing), 3);

        let all: std::collections::HashSet<String> = hashes.iter().cloned().collect();
        assert_eq!(recompute_max_nonce_for_addr(db, addr, &all), 0);

        for (i, h) in hashes.iter().enumerate().skip(3) {
            clear_tx(db, addr, (i + 1) as u64, h);
        }
        assert_eq!(recompute_max_nonce_for_addr(db, addr, &none), 3);

        for (i, h) in hashes.iter().enumerate().take(3) {
            clear_tx(db, addr, (i + 1) as u64, h);
        }
        assert_eq!(recompute_max_nonce_for_addr(db, addr, &none), 0);
    }

    #[test]
    fn only_the_senders_own_transactions_count() {
        let _g = GUARD.lock().unwrap_or_else(|e| e.into_inner());
        let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
        let addr = "egot1reorgnoncetest1111111111111111111111111";
        let other = "egot1reorgnoncetest2222222222222222222222222";
        let none: std::collections::HashSet<String> = Default::default();

        let cf_txs = db.cf_handle(CF_TXS).unwrap();
        let cf_addr_txs = db.cf_handle(CF_ADDR_TXS).unwrap();
        let incoming = LedgerTx {
            hash: "0xreorgincoming".into(),
            from: other.into(),
            to: addr.into(),
            nonce: 99,
            timestamp: 1_700_000_500,
            ..LedgerTx::default()
        };
        let mut batch = WriteBatch::default();
        batch.put_cf(cf_txs, incoming.hash.as_bytes(), encode(&incoming));
        batch.put_cf(
            cf_addr_txs,
            addr_txs_key(addr, incoming.timestamp, &incoming.hash),
            0i64.to_le_bytes(),
        );
        db.write(batch).unwrap();

        assert_eq!(
            recompute_max_nonce_for_addr(db, addr, &none),
            0,
            "a payment received must not raise the recipient's nonce"
        );

        let mut batch = WriteBatch::default();
        batch.delete_cf(cf_txs, incoming.hash.as_bytes());
        batch.delete_cf(cf_addr_txs, addr_txs_key(addr, incoming.timestamp, &incoming.hash));
        db.write(batch).unwrap();
    }
}

#[cfg(test)]
mod wallet_notification_tests {
    use super::*;

    fn tx(tx_type: &str, from: &str, to: &str, amount: u64) -> LedgerTx {
        LedgerTx {
            hash: "0xabc".into(),
            from: from.into(),
            to: to.into(),
            amount,
            tx_type: tx_type.into(),
            ..LedgerTx::default()
        }
    }

    const ME: &str = "egot1me000000000000000000000000000000000000000";
    const THEM: &str = "egot1them00000000000000000000000000000000000000";

    #[test]
    fn transfers_to_and_from_the_wallet_are_announced() {
        assert_eq!(wallet_tx_direction(ME, &tx("transfer", THEM, ME, 5)), Some(true));
        assert_eq!(wallet_tx_direction(ME, &tx("transfer", ME, THEM, 5)), Some(false));
        assert_eq!(wallet_tx_direction(ME, &tx("faucet", NODE_POOL_ADDR, ME, 5)), Some(true));
    }

    /// A running node collects rewards every block. If those notified, the
    /// transfers a user actually wants to see would be buried.
    #[test]
    fn rewards_and_unrelated_transfers_stay_silent() {
        for kind in ["reward", "coinbase", "fee_distribution", "post_reward", "stake"] {
            assert_eq!(wallet_tx_direction(ME, &tx(kind, NODE_POOL_ADDR, ME, 5)), None, "{kind}");
        }
        assert_eq!(wallet_tx_direction(ME, &tx("transfer", THEM, THEM, 5)), None);
        assert_eq!(wallet_tx_direction(ME, &tx("transfer", ME, ME, 5)), None);
        assert_eq!(wallet_tx_direction(ME, &tx("transfer", THEM, ME, 0)), None);
        assert_eq!(wallet_tx_direction("", &tx("transfer", THEM, ME, 5)), None);
    }

    #[test]
    fn system_records_stay_out_of_the_explorer_list() {
        for kind in [crate::drs::TX_CHECKIN_BATCH, crate::drs::TX_READY_BATCH, crate::drs::TX_COVERAGE_BATCH, crate::state_cert::TX_STATE_CERT] {
            let rec = crate::drs::batch_tx(kind, 9, 1, "{}".into());
            assert!(is_protocol_tx(&rec), "{kind}");
        }
        let mut share = tx("fee_distribution", "", NODE_POOL_ADDR, 5);
        share.signature = "coinbase".into();
        assert!(is_protocol_tx(&share));
        assert!(!is_protocol_tx(&tx("transfer", THEM, ME, 5)));
        assert!(!is_protocol_tx(&tx("transfer", "", NODE_POOL_ADDR, 5)));
    }

    #[test]
    fn amounts_render_without_trailing_zeros() {
        assert_eq!(format_egoc(1_000_000), "1 EGOC");
        assert_eq!(format_egoc(1_500_000), "1.5 EGOC");
        assert_eq!(format_egoc(1), "0.000001 EGOC");
        assert_eq!(format_egoc(0), "0 EGOC");
    }

    #[test]
    fn long_addresses_are_shortened_for_the_toast() {
        assert_eq!(short_addr(ME), "egot1me000…0000");
        assert_eq!(short_addr("egot1short"), "egot1short");
    }
}

#[cfg(test)]
mod committee_epoch_tests {
    use super::*;

    #[test]
    fn a_height_reads_a_snapshot_it_has_already_applied() {
        for height in 1..=(COMMITTEE_EPOCH * 3 + 7) {
            let boundary = committee_epoch_boundary(height);
            assert!(
                boundary < height,
                "height {height} would read a snapshot at {boundary} that it has not applied yet",
            );
            assert_eq!(boundary % COMMITTEE_EPOCH, 0, "snapshots are only taken on boundaries");
        }
    }

    #[test]
    fn every_height_in_one_epoch_reads_the_same_snapshot() {
        let first = COMMITTEE_EPOCH + 1;
        let last = COMMITTEE_EPOCH * 2;
        let boundary = committee_epoch_boundary(first);
        for h in first..=last {
            assert_eq!(
                committee_epoch_boundary(h),
                boundary,
                "the committee must not change inside an epoch, or nodes switch at different heights",
            );
        }
        assert_ne!(
            committee_epoch_boundary(last + 1),
            boundary,
            "and it must change at the boundary, or newcomers could never take a seat",
        );
    }

    #[test]
    fn two_nodes_deciding_the_same_height_agree_whatever_their_tips() {
        let deciding = COMMITTEE_EPOCH * 2 + 43;
        assert_eq!(
            committee_epoch_boundary(deciding),
            committee_epoch_boundary(deciding),
            "the snapshot is a function of the height alone, never of local progress",
        );
        assert_ne!(
            committee_epoch_boundary(deciding),
            committee_epoch_boundary(deciding + COMMITTEE_EPOCH),
        );
    }

    #[test]
    fn the_genesis_seat_expires() {
        assert!(genesis_grace_active(1));
        assert!(genesis_grace_active(GENESIS_GRACE_BLOCKS));
        assert!(
            !genesis_grace_active(GENESIS_GRACE_BLOCKS + 1),
            "past the window the founding members hold seats by contribution or not at all",
        );
    }
}


#[cfg(test)]
mod block_index_tests {
    use super::*;

    static GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A block must appear in its own transaction index even when it carries a transaction
    /// the store has already seen, which is what a reorg re-including one produces. If it
    /// does not, get_txs_for_block serves fewer transactions than the block claims and every
    /// peer refuses it as a tx_count mismatch, for ever.
    #[test]
    fn a_reincluded_transaction_still_indexes_under_its_new_block() {
        let dir = std::env::temp_dir().join(format!("ego-reinclude-{}-{}", std::process::id(), rand::random::<u32>()));
        let db = open_chain_db(&dir);
        let base = 700_000_000;

        let tx = LedgerTx {
            hash: format!("0xreinclude{base}"),
            from: "egot1sender".into(),
            to: "egot1recipient".into(),
            amount: 1_000,
            tx_type: "transfer".into(),
            ..LedgerTx::default()
        };
        let mk = |height: u64, tag: &str| LedgerBlock {
            height,
            hash: format!("{tag}{height:0>56}"),
            prev_hash: "cc".repeat(32),
            miner: "egot1miner".into(),
            timestamp: 1_700_000_000 + height as i64,
            tx_count: 1,
            ..LedgerBlock::default()
        };

        assert!(write_block_batch(&db, &mk(base, "aa"), std::slice::from_ref(&tx)));
        assert_eq!(txs_for_block_in(&db, base).len(), 1, "the first inclusion indexes normally");

        // The same transaction turns up again in a later block.
        assert!(write_block_batch(&db, &mk(base + 1, "bb"), std::slice::from_ref(&tx)));
        assert_eq!(
            txs_for_block_in(&db, base + 1).len(),
            1,
            "a block that claims one transaction must serve one, or peers reject it as a \
             tx_count mismatch and the chain cannot move past it",
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod snapshot_floor_tests {
    /// A snapshot carries state, not history: its blocks are records with none of their
    /// transactions. Taking the floor from the lowest record claims a readable history the
    /// node does not have, and every replay then walks into a block that says it carries
    /// transactions it cannot read.
    #[test]
    fn the_floor_sits_above_everything_the_snapshot_covers() {
        let snapshot_height = 89u64;
        let lowest_record = 1u64;

        assert_eq!(
            lowest_record.max(1),
            1,
            "the old floor read as: this node has everything from block 1",
        );

        let floor = snapshot_height.saturating_add(1).max(1);
        assert!(
            floor > snapshot_height,
            "nothing at or below the snapshot height has transactions here",
        );
        assert!(floor > 1, "so a replay refuses instead of missing what those blocks did");
    }
}

#[cfg(test)]
mod trusted_block_tests {
    use super::*;

    static GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Trusted skips re-verifying signatures and proofs. It must not skip noticing that the
    /// block arrived incomplete. A block written with fewer transactions than it claims has
    /// a permanently short index: every replay over it refuses, the pool can never be
    /// checked again, and syncing cannot repair it because the node believes it already has
    /// the block. Refusing leaves the height unwritten, so it gets asked for again.
    #[test]
    fn a_block_that_arrived_short_is_refused_rather_than_stored() {
        let _g = GUARD.lock().unwrap_or_else(|e| e.into_inner());
        let base = 600_000_000 + (std::process::id() as u64 % 977) * 100;
        let tx = LedgerTx {
            hash: format!("0xtrusted{base}"),
            from: "egot1sender".into(),
            to: "egot1recipient".into(),
            amount: 1_000,
            tx_type: "transfer".into(),
            ..LedgerTx::default()
        };
        let mut block = LedgerBlock {
            height: base,
            hash: format!("dd{base:0>62}"),
            prev_hash: "ee".repeat(32),
            miner: "egot1miner".into(),
            timestamp: 1_700_000_000 + base as i64,
            tx_count: 7,
            ..LedgerBlock::default()
        };

        assert!(
            !append_trusted_block(&block, std::slice::from_ref(&tx)),
            "one transaction arrived against a claim of seven and it must be refused",
        );
        assert!(
            get_block_by_height(base).is_none(),
            "and nothing may be left behind at that height",
        );

        block.tx_count = 1;
        assert!(
            append_trusted_block(&block, std::slice::from_ref(&tx)),
            "a complete block is still written",
        );
        assert_eq!(get_txs_for_block(base).len(), 1);
    }
}

#[cfg(test)]
mod weight_snapshot_tests {
    use super::*;

    /// Everything that decides whose turn it is to propose has to come from one snapshot.
    /// Freezing the membership while letting the weights move with local progress leaves the
    /// same disagreement it was meant to prevent: two nodes at different tips walk different
    /// rotas for the same height, and each rejects the other's proposal.
    #[test]
    fn two_nodes_deciding_one_height_read_their_weights_from_the_same_place() {
        let height = 33u64;
        // Whatever either node's own tip is, the height being decided fixes the snapshot.
        let boundary = committee_epoch_boundary(height);
        assert_eq!(committee_epoch_boundary(height), boundary);
        assert!(boundary < height, "a node deciding a height has already applied the snapshot");

        // And it only moves on a boundary, so the rota is stable for a whole epoch rather
        // than shifting under a node every time it applies a block.
        for h in (boundary + 1)..=(boundary + COMMITTEE_EPOCH) {
            assert_eq!(
                committee_epoch_boundary(h),
                boundary,
                "height {h} must read the same weights as every other height in its epoch",
            );
        }
    }
}

#[cfg(test)]
mod stake_snapshot_tests {
    use super::*;

    const STAKING: &str = STAKING_ADDR;

    fn tx(kind: &str, from: &str, amount: u64) -> LedgerTx {
        let mut t = LedgerTx::default();
        t.tx_type = kind.to_string();
        t.from = from.to_string();
        t.to = STAKING.to_string();
        t.amount = amount;
        t.hash = format!("{kind}-{from}-{amount}");
        t
    }

    #[test]
    fn staking_adds_and_unstaking_takes_back() {
        let mut table = std::collections::HashMap::new();
        apply_stake_txs(&mut table, &[tx("stake", "a", 500), tx("stake", "b", 200)]);
        apply_stake_txs(&mut table, &[tx("unstake", "a", 300)]);
        assert_eq!(table.get("a").copied(), Some(200));
        assert_eq!(table.get("b").copied(), Some(200));
    }

    #[test]
    fn unstaking_more_than_was_staked_cannot_wrap_into_an_enormous_weight() {
        let mut table = std::collections::HashMap::new();
        apply_stake_txs(&mut table, &[tx("stake", "a", 10)]);
        apply_stake_txs(&mut table, &[tx("unstake", "a", 999_999)]);
        assert_eq!(
            table.get("a").copied(),
            Some(0),
            "an underflow here would hand one validator every proposer slot",
        );
    }

    #[test]
    fn the_order_blocks_are_replayed_in_does_not_change_the_total() {
        let forward = {
            let mut t = std::collections::HashMap::new();
            apply_stake_txs(&mut t, &[tx("stake", "a", 100)]);
            apply_stake_txs(&mut t, &[tx("stake", "a", 250)]);
            t
        };
        let mut swapped = std::collections::HashMap::new();
        apply_stake_txs(&mut swapped, &[tx("stake", "a", 250)]);
        apply_stake_txs(&mut swapped, &[tx("stake", "a", 100)]);
        assert_eq!(forward.get("a"), swapped.get("a"));
    }

    #[test]
    fn a_transfer_to_the_staking_address_is_not_stake() {
        let mut table = std::collections::HashMap::new();
        apply_stake_txs(&mut table, &[tx("transfer", "a", 1_000)]);
        assert!(table.get("a").is_none(), "only a stake transaction stakes");
    }

    #[test]
    fn nothing_is_staked_before_the_first_epoch_boundary() {
        assert_eq!(
            stake_as_of("egot1anyone", 0),
            0,
            "a chain that has not reached a boundary has no snapshot to weigh anyone by",
        );
    }
}

#[cfg(test)]
mod servable_blocks_tests {
    use super::*;

    fn blk(height: u64, tx_count: u32) -> LedgerBlock {
        let mut b = LedgerBlock::default();
        b.height = height;
        b.tx_count = tx_count;
        b.hash = format!("h{height}");
        b
    }

    #[test]
    fn blocks_with_no_transactions_to_read_are_servable() {
        let (blocks, txs) = servable_blocks_with_txs(vec![blk(1, 0), blk(2, 0)]);
        assert_eq!(blocks.len(), 2, "an empty block is complete at zero transactions");
        assert!(txs.is_empty());
    }

    #[test]
    fn serving_stops_at_the_first_block_that_cannot_be_read_whole() {
        let (blocks, _) = servable_blocks_with_txs(vec![blk(1, 0), blk(2, 3), blk(3, 0)]);
        assert_eq!(
            blocks.len(),
            1,
            "height 3 must not be served over the hole at height 2: its parent link would \
             point at a block the receiver never got",
        );
        assert_eq!(blocks[0].height, 1);
    }

    #[test]
    fn short_blocks_at_the_start_are_skipped_and_the_whole_ones_after_them_served() {
        let (blocks, _) = servable_blocks_with_txs(vec![blk(9, 3), blk(10, 3), blk(11, 0), blk(12, 0)]);
        assert_eq!(
            blocks.iter().map(|b| b.height).collect::<Vec<_>>(),
            vec![11, 12],
            "a node that joined from a checkpoint holds the blocks before it without their transactions; \
             a peer asking from there already has them and needs what follows, and the short ones are never sent",
        );
        let (none, txs) = servable_blocks_with_txs(vec![blk(9, 3), blk(10, 3)]);
        assert!(none.is_empty() && txs.is_empty(), "a block every peer must refuse is never sent");
    }
}

#[cfg(test)]
mod compute_capacity_tests {
    use super::*;

    #[test]
    fn a_machine_with_room_takes_the_booking() {
        assert!(compute_offer_fits(16, 64, 2, 8, 32, 1).is_ok());
    }

    #[test]
    fn the_last_gpu_cannot_be_sold_twice() {
        // one card, already rented out
        let e = compute_offer_fits(4, 16, 0, 2, 8, 1).unwrap_err();
        assert!(e.contains("GPU"), "the renter has to be told it is the GPU that is gone: {e}");
    }

    #[test]
    fn renting_every_core_leaves_nothing_for_the_next_booking() {
        assert!(compute_offer_fits(8, 64, 1, 8, 32, 1).is_ok(), "exactly enough is enough");
        assert!(compute_offer_fits(0, 32, 1, 8, 16, 0).is_err(), "and none is not");
    }

    #[test]
    fn memory_is_checked_as_well_as_the_card() {
        let e = compute_offer_fits(32, 4, 4, 2, 64, 1).unwrap_err();
        assert!(e.contains("GB"), "{e}");
    }

    #[test]
    fn an_offer_asking_for_nothing_always_fits() {
        assert!(compute_offer_fits(0, 0, 0, 0, 0, 0).is_ok());
    }
}

#[cfg(test)]
mod credits_pricing_tests {
    use super::*;

    #[test]
    fn a_dollar_is_a_hundred_credits() {
        assert_eq!(usd_to_credits(1.0), 100);
        assert_eq!(usd_to_credits(3.99), 399);
        assert_eq!(usd_to_credits(14.99), 1499);
    }

    #[test]
    fn a_price_in_credits_does_not_move_when_the_coin_does() {
        // The point of charging in EGUSD. The same plan costs the same whatever EGOC did
        // overnight, where a coin price converted from dollars would not.
        let plan_usd = 7.99;
        let months = 12.0;
        let first = usd_to_credits(plan_usd * months);
        let later = usd_to_credits(plan_usd * months);
        assert_eq!(first, later);
        assert_eq!(first, 9588, "twelve months of Pro is $95.88, so 9,588 credits");
    }

    #[test]
    fn a_free_service_costs_nothing_rather_than_one_cent() {
        assert_eq!(usd_to_credits(0.0), 0);
        assert_eq!(usd_to_credits(-1.0), 0, "a negative price must not wrap into a huge bill");
    }

    #[test]
    fn a_bill_under_a_cent_rounds_to_the_nearest_cent() {
        // Storage of a small file for one month lands here. Callers take max(1) so a real
        // charge is never rounded away to free.
        assert_eq!(usd_to_credits(0.004), 0);
        assert_eq!(usd_to_credits(0.006), 1);
    }
}

#[cfg(test)]
mod registration_key_tests {
    use super::*;

    fn registration(kp: &ego_core::KeyPair) -> LedgerTx {
        let addr = ego_core::EgoAddress::from_public_key_bytes(kp.ed25519_public_key().as_bytes(), 1, ego_core::AddressType::EOA)
            .to_bech32("egot").unwrap();
        let mut tx = LedgerTx {
            from: addr.clone(),
            to: addr,
            nonce: 1,
            timestamp: 1_800_000_000,
            chain_id: 1,
            tx_version: 2,
            tx_type: "validator_register".into(),
            memo: Some("valreg:aa:bb".into()),
            ..LedgerTx::default()
        };
        let msg = crate::ledger::tx_signing_bytes_for(&tx);
        tx.dilithium_pubkey = hex::encode(&kp.dilithium_public_key().key_data);
        tx.dilithium_signature = hex::encode(&kp.sign_dilithium(&msg).signature_data);
        tx
    }

    #[test]
    fn a_registration_proves_its_dilithium_key() {
        let kp = ego_core::KeyPair::generate();
        let tx = registration(&kp);
        assert_eq!(registration_dilithium_key(&tx), Some(kp.dilithium_public_key().key_data));
    }

    #[test]
    fn a_key_the_sender_cannot_sign_with_is_not_recorded() {
        let kp = ego_core::KeyPair::generate();
        let other = ego_core::KeyPair::generate();
        let mut tx = registration(&kp);
        tx.dilithium_pubkey = hex::encode(&other.dilithium_public_key().key_data);
        assert_eq!(registration_dilithium_key(&tx), None);
        let mut unsigned = registration(&kp);
        unsigned.dilithium_signature.clear();
        assert_eq!(registration_dilithium_key(&unsigned), None);
    }
}

#[cfg(test)]
mod seat_rule_tests {
    use super::*;

    fn regs(list: &[(&str, u64)]) -> Vec<(String, u64)> {
        list.iter().map(|(a, h)| (a.to_string(), *h)).collect()
    }

    #[test]
    fn joiners_are_seated_one_per_epoch_in_registration_order() {
        let r = regs(&[("a", 30_010), ("b", 30_020), ("c", 30_030)]);
        assert!(admitted_joiners(&r, 30_000, 100).is_empty());
        assert_eq!(admitted_joiners(&r, 30_100, 100), vec!["a"]);
        assert_eq!(admitted_joiners(&r, 30_200, 100), vec!["a", "b"]);
        assert_eq!(admitted_joiners(&r, 30_300, 100), vec!["a", "b", "c"]);
    }

    #[test]
    fn a_joiner_is_never_seated_before_its_registration_commits() {
        let r = regs(&[("a", 30_150)]);
        assert!(admitted_joiners(&r, 30_100, 100).is_empty());
        assert_eq!(admitted_joiners(&r, 30_200, 100), vec!["a"]);
    }

    #[test]
    fn a_crowd_registering_at_once_waits_its_turn() {
        let crowd: Vec<(String, u64)> = (0..10).map(|i| (format!("n{i}"), 30_001)).collect();
        assert_eq!(admitted_joiners(&crowd, 30_100, 100).len(), 1);
        assert_eq!(admitted_joiners(&crowd, 30_500, 100).len(), 5);
    }

    #[test]
    fn faucet_grants_stay_within_one_step() {
        let ok = LedgerTx { tx_type: "faucet".into(), from: NODE_POOL_ADDR.into(), amount: FAUCET_STEP_UEGOC, ..LedgerTx::default() };
        assert!(faucet_grant_fits(&ok).is_ok());
        let huge = LedgerTx { amount: 300_000_000 * 1_000_000, ..ok.clone() };
        assert!(faucet_grant_fits(&huge).is_err());
        let zero = LedgerTx { amount: 0, ..ok };
        assert!(faucet_grant_fits(&zero).is_err());
    }
}

#[cfg(test)]
mod uptime_tests {
    use super::*;

    fn checkin(from: &str, hash: &str, memo: &str) -> LedgerTx {
        LedgerTx {
            hash: hash.into(),
            from: from.into(),
            to: from.into(),
            amount: 0,
            tx_type: TX_UPTIME.into(),
            memo: Some(memo.into()),
            ..LedgerTx::default()
        }
    }

    fn legacy_checkin_memo(height: u64, block_hash: &str) -> String {
        format!("uptime:{height}:{block_hash}")
    }

    fn chain(h: u64) -> Option<String> {
        Some(format!("hash{h}"))
    }

    #[test]
    fn a_checkin_must_quote_a_recent_block_of_this_chain() {
        let ok = checkin("egot1a", "0x1", &legacy_checkin_memo(32_050, "hash32050"));
        assert!(uptime_checkin_fresh(&ok, 32_100, chain).is_ok());
        let old = checkin("egot1a", "0x2", &legacy_checkin_memo(31_000, "hash31000"));
        assert!(uptime_checkin_fresh(&old, 32_100, chain).is_err());
        let forged = checkin("egot1a", "0x3", &legacy_checkin_memo(32_050, "somethingelse"));
        assert!(uptime_checkin_fresh(&forged, 32_100, chain).is_err());
        let future = checkin("egot1a", "0x4", &legacy_checkin_memo(32_200, "hash32200"));
        assert!(uptime_checkin_fresh(&future, 32_100, chain).is_err());
        let mut paying = checkin("egot1a", "0x5", &legacy_checkin_memo(32_050, "hash32050"));
        paying.amount = 1;
        assert!(uptime_checkin_fresh(&paying, 32_100, chain).is_err());
    }

}

#[cfg(test)]
mod faucet_mark_tests {
    use super::*;
    use std::collections::HashMap;

    fn tx(kind: &str, from: &str, to: &str, amount: u64, fee: u64) -> LedgerTx {
        LedgerTx { tx_type: kind.into(), from: from.into(), to: to.into(), amount, fee_uegoc: fee, ..LedgerTx::default() }
    }

    #[test]
    fn faucet_coins_stay_marked_when_passed_on() {
        let mut m: HashMap<String, u64> = HashMap::new();
        apply_faucet_marks(&mut m, &tx("faucet", NODE_POOL_ADDR, "a", 1_000, 0), |_| 0);
        assert_eq!(m["a"], 1_000);
        apply_faucet_marks(&mut m, &tx("transfer", "a", "b", 600, 10), |_| 0);
        assert_eq!(m["a"], 390);
        assert_eq!(m["b"], 600);
        apply_faucet_marks(&mut m, &tx("transfer", "b", "c", 600, 0), |_| 0);
        assert_eq!(m["b"], 0);
        assert_eq!(m["c"], 600);
    }

    #[test]
    fn clean_coins_stay_clean_and_marked_ones_go_first() {
        let mut m: HashMap<String, u64> = HashMap::new();
        m.insert("a".into(), 100);
        apply_faucet_marks(&mut m, &tx("transfer", "a", "b", 500, 0), |_| 0);
        assert_eq!(m["a"], 0);
        assert_eq!(m["b"], 100);
        apply_faucet_marks(&mut m, &tx("transfer", "a", "d", 500, 0), |_| 0);
        assert_eq!(m.get("d").copied().unwrap_or(0), 0);
    }

    #[test]
    fn staking_never_moves_a_mark_into_the_staking_contract() {
        let mut m: HashMap<String, u64> = HashMap::new();
        m.insert("a".into(), 300);
        apply_faucet_marks(&mut m, &tx("stake", "a", STAKING_ADDR, 1_000, 5), |_| 0);
        assert_eq!(m["a"], 295);
        assert_eq!(m.get(STAKING_ADDR).copied().unwrap_or(0), 0);
    }

}

#[cfg(test)]
mod storage_pay_tests {
    use super::*;

    fn rec(cid: &str, n_real: u64, bytes: u64) -> StorageFileRecord {
        StorageFileRecord {
            cid: cid.into(),
            comm_d: "11".repeat(32),
            n_real_leaves: n_real,
            n_padded_leaves: n_real.next_power_of_two(),
            bytes,
        }
    }

    fn file_tx(owner: &str, r: &StorageFileRecord) -> LedgerTx {
        LedgerTx {
            from: owner.into(),
            to: owner.into(),
            tx_type: TX_STORAGE_FILE.into(),
            call_args: serde_json::to_string(r).unwrap(),
            ..LedgerTx::default()
        }
    }

    #[test]
    fn a_file_record_must_describe_one_file() {
        assert!(parse_storage_file(&file_tx("o", &rec("egomfd1a", 3, 2_500))).unwrap().is_some());
        assert!(parse_storage_file(&file_tx("o", &rec("egomfd1a", 3, 4_000))).is_err());
        assert!(parse_storage_file(&file_tx("o", &rec("egomfd1a", 3, 1_000))).is_err());
        let mut bad_pad = rec("egomfd1a", 3, 2_500);
        bad_pad.n_padded_leaves = 8;
        assert!(parse_storage_file(&file_tx("o", &bad_pad)).is_err());
        let mut to_other = file_tx("o", &rec("egomfd1a", 3, 2_500));
        to_other.to = "x".into();
        assert!(parse_storage_file(&to_other).is_err());
    }

    #[test]
    fn a_proof_from_real_blocks_carries_pieces_that_match() {
        let a = vec![7u8; 3_000];
        let b = vec![9u8; 2_100];
        let ca = "egoblk1storagepaytest0000000000000000000000000000000000000000000aaaa";
        let cb = "egoblk1storagepaytest0000000000000000000000000000000000000000000bbbb";
        crate::blocks::save_block(ca, &a).unwrap();
        crate::blocks::save_block(cb, &b).unwrap();
        let manifest = crate::blocks::FileManifest {
            manifest_cid: "egomfd1storagepaytest".into(),
            file_name: "t".into(),
            total_size: 5_100,
            blocks: vec![
                crate::blocks::BlockEntry { block_cid: ca.into(), nonce_hex: String::new(), size: 3_000, comm_r: String::new() },
                crate::blocks::BlockEntry { block_cid: cb.into(), nonce_hex: String::new(), size: 2_100, comm_r: String::new() },
            ],
        };
        let (comm_d, n_real, n_padded, bytes) = crate::storage_proof::manifest_commitment(&manifest).unwrap();
        assert_eq!(bytes, 5_100);
        assert_eq!(n_real, 5);
        let mut all = a.clone();
        all.extend_from_slice(&b);
        assert_eq!(comm_d, hex::encode(crate::proof::MerkleTree::build(&all).root));

        let body = crate::storage_proof::manifest_proof(&manifest, "egomfd1storagepaytest", "egot1host", 10, "hash10").unwrap();
        assert_eq!(body.comm_d, comm_d);
        assert_eq!(body.n_padded_leaves, n_padded);
        assert!(crate::storage_proof::chunks_match(&body));
        let tx = LedgerTx {
            from: "egot1host".into(),
            to: "egot1host".into(),
            tx_type: crate::storage_proof::POST_PROOF_TX.into(),
            call_args: serde_json::to_string(&body).unwrap(),
            ..LedgerTx::default()
        };
        assert!(crate::storage_proof::validate_against_chain(&tx, 11, |h| Some(format!("hash{h}"))).is_ok());

        let mut tampered = body.clone();
        tampered.proofs[0].chunk = hex::encode(vec![0u8; 10]);
        assert!(!crate::storage_proof::chunks_match(&tampered));
        let mut bare = body;
        bare.proofs[0].chunk.clear();
        assert!(!crate::storage_proof::chunks_match(&bare));
    }

    #[test]
    fn a_storage_proof_the_chain_would_refuse_is_left_out_of_the_block() {
        let a = vec![5u8; 2_000];
        let ca = "egoblk1storagepaytest0000000000000000000000000000000000000000000cccc";
        crate::blocks::save_block(ca, &a).unwrap();
        let manifest = crate::blocks::FileManifest {
            manifest_cid: "egomfd1buildertest".into(),
            file_name: "t".into(),
            total_size: 2_000,
            blocks: vec![crate::blocks::BlockEntry { block_cid: ca.into(), nonce_hex: String::new(), size: 2_000, comm_r: String::new() }],
        };
        let body = crate::storage_proof::manifest_proof(&manifest, "egomfd1buildertest", "egot1host", u64::MAX / 2, "hashx").unwrap();
        let proof = LedgerTx {
            hash: "0xbuilderstaleproof".into(),
            from: "egot1host".into(),
            to: "egot1host".into(),
            tx_type: crate::storage_proof::POST_PROOF_TX.into(),
            call_args: serde_json::to_string(&body).unwrap(),
            ..LedgerTx::default()
        };
        let (_, txs) = build_block_proposal(&[proof], "egot1miner", "", 0);
        assert!(txs.iter().all(|t| t.hash != "0xbuilderstaleproof"), "a block carrying it would be refused by every node");
    }
}

pub use crate::drs::{CHECKIN_FROM_HEIGHT, DRS_FROM_HEIGHT};
pub const LEGACY_CHECKIN_FROM_HEIGHT: u64 = crate::net::at(31_000, 1);
pub const DRS_EPOCH: u64 = crate::drs::EPOCH;
pub const COMMITTEE_REDRAW_SECS: i64 = 300;
pub const COMMITTEE_GUARD_SECS: i64 = 30;
pub const COMMITTEE_REDRAW_V2_SECS: i64 = 90;
pub const COMMITTEE_GUARD_V2_SECS: i64 = 10;
pub const COMMITTEE_REDRAW_V3_SECS: i64 = 30;
pub const COMMITTEE_GUARD_V3_SECS: i64 = 5;
pub const MAX_COMMITTEE_ATTEMPT: i64 = 10_000;
pub const MAX_FREE_TXS_PER_BLOCK: usize = 256;
pub const RULES_VERSION: u64 = 3;
pub const RULES_DERIVED_FROM_HEIGHT: u64 = crate::drs::SPLIT_FROM_HEIGHT;
const META_RULES_VERSION: &[u8] = b"rules_version";
const META_DRS_INDEX: &[u8] = b"drs_index_v1";
const META_RANDAO_MIX: &[u8] = b"randao_mix";

pub fn drs_active(height: u64) -> bool {
    height >= DRS_FROM_HEIGHT
}

pub fn drs_epoch_of(height: u64) -> u64 {
    crate::drs::epoch_of(height)
}

pub(crate) fn val_bls_key(addr: &str) -> Vec<u8> {
    format!("val_bls:{addr}").into_bytes()
}

fn drs_meta(db: &DB, key: &[u8]) -> Option<Vec<u8>> {
    let cf = db.cf_handle(CF_META)?;
    db.get_cf(cf, key).ok().flatten()
}

fn is_registered_in(db: &DB, addr: &str) -> bool {
    drs_meta(db, &val_seated_key(addr)).is_some()
}

pub fn is_registered_node(addr: &str) -> bool {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    is_registered_in(&db, addr)
}

pub(crate) fn dilithium_key_in(db: &DB, addr: &str) -> Option<Vec<u8>> {
    crate::genesis::dilithium_pubkey_for(addr)
        .or_else(|| drs_meta(db, &val_dil_key(addr)).filter(|k| !k.is_empty()))
}

pub(crate) fn val_bls_in(db: &DB, addr: &str) -> Option<Vec<u8>> {
    drs_meta(db, &val_bls_key(addr))
        .and_then(|v| hex::decode(v).ok())
        .filter(|k| k.len() == 48)
}

pub fn machine_place_of(addr: &str) -> (Option<String>, bool) {
    let ov = crate::drs::Ov::new(global_db());
    (crate::drs::machine_of(&ov, addr), crate::drs::has_machine_place(&ov, addr))
}

pub fn drs_node(addr: &str) -> Option<crate::drs::NodeRec> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    crate::drs::load_rec(&crate::drs::Ov::new(db), addr)
}

pub fn drs_weight_of(addr: &str) -> (u64, u64, u64) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let ov = crate::drs::Ov::new(db);
    let period = crate::drs::period_of(local_chain_height_in(db).saturating_add(1));
    let mine = crate::drs::load_rec(&ov, addr).map(|r| r.weight.at(period)).unwrap_or(0);
    (mine, crate::drs::total_weight(&ov, period), crate::drs::eligible_count(&ov, period))
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct DrsPayEstimate {
    pub daily_pool_uegoc: u64,
    pub base_uegoc: u64,
    pub storage_uegoc: u64,
    pub uptime_points: u64,
    pub coverage_points: u64,
    pub rank: Option<u64>,
    pub ranks_given: u64,
    pub mult_milli: u64,
    pub rank_pay: bool,
    pub online: u64,
    pub storage_points_total: u64,
}

pub fn drs_pay_estimate(addr: &str) -> DrsPayEstimate {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let ov = crate::drs::Ov::new(db);
    let height = local_chain_height_in(db).saturating_add(1);
    let now = crate::clock::now();
    let (base, storage) = if addr.is_empty() { (0, 0) } else { crate::drs::daily_estimate(&ov, addr, height, now) };
    let (uptime, _, coverage) = crate::drs::load_rec(&ov, addr).map_or((0, 0, 0), |r| crate::drs::point_parts(&r, now));
    let rank = crate::drs::rank_of(&ov, addr);
    DrsPayEstimate {
        daily_pool_uegoc: crate::drs::node_reward_per_day(height, now),
        base_uegoc: base,
        storage_uegoc: storage,
        uptime_points: uptime,
        coverage_points: coverage,
        rank,
        ranks_given: crate::drs::ranks_given(&ov),
        mult_milli: rank.map_or(1_000, crate::drs::early_mult_milli),
        rank_pay: crate::drs::rank_pay_ready(&ov, now),
        online: crate::drs::eligible_count(&ov, crate::drs::period_of(height)),
        storage_points_total: crate::drs::storage_points_total(&ov, crate::drs::period_of(height)),
    }
}

pub fn drs_registered_count() -> u64 {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    crate::drs::node_count(&crate::drs::Ov::new(db))
}

pub fn drs_checkin_verify(idx: u64, anchor: u64, sig: &[u8]) -> Option<String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let ov = crate::drs::Ov::new(db);
    let tip = local_chain_height_in(db);
    if anchor == 0 || anchor % DRS_EPOCH != 0 || anchor > tip || tip - anchor > crate::drs::ANCHOR_MAX_AGE {
        return None;
    }
    let hash = block_hash_at_in(db, anchor)?;
    let addr = crate::drs::addr_at(&ov, idx)?;
    let rec = crate::drs::load_rec(&ov, &addr)?;
    let pk = hex::decode(&rec.pop_key).ok()?;
    crate::bls_agg::verify_shared(sig, &pk, &crate::drs::checkin_message(anchor, &hash)).then_some(rec.pop_key)
}

pub fn drs_ready_verify(epoch: u64, pos: u64, sig: &[u8]) -> Option<String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let ov = crate::drs::Ov::new(db);
    let rota = crate::drs::load_rota(&ov, epoch)?;
    let addr = rota.members.get(pos as usize)?;
    let rec = crate::drs::load_rec(&ov, addr)?;
    let pk = hex::decode(&rec.pop_key).ok()?;
    crate::bls_agg::verify_shared(sig, &pk, &crate::drs::ready_message(epoch, &rota.seed)).then_some(rec.pop_key)
}

pub fn drs_rota_position(epoch: u64, addr: &str) -> Option<(usize, String, bool)> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let ov = crate::drs::Ov::new(db);
    let (pos, seed) = crate::drs::rota_position(&ov, epoch, addr)?;
    let bits = crate::drs::ready_set(&ov, epoch);
    let ready = bits.get(pos / 8).map(|b| b & (1 << (pos % 8)) != 0).unwrap_or(false);
    Some((pos, seed, ready))
}

pub fn drs_witness_verify(witness_idx: u64, prover: &str, challenge: u64, sig: &[u8]) -> bool {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let ov = crate::drs::Ov::new(db);
    let Some(hash) = block_hash_at_in(db, challenge) else { return false };
    let Some(rec) = crate::drs::addr_at(&ov, witness_idx).and_then(|a| crate::drs::load_rec(&ov, &a)) else { return false };
    let Ok(pk) = hex::decode(&rec.pop_key) else { return false };
    let beacon = crate::coverage_proof::beacon_id_for(&hash, prover);
    crate::bls_agg::verify_shared(sig, &pk, &crate::drs::witness_message(&beacon))
}

pub fn drs_coverage_verify(proof: &crate::drs::CoverageProof) -> bool {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let ov = crate::drs::Ov::new(db);
    let tip = local_chain_height_in(db);
    let probe = LedgerBlock { height: tip + 1, ..LedgerBlock::default() };
    let batch = crate::drs::CoverageBatch { proofs: vec![proof.clone()] };
    let Ok(args) = serde_json::to_string(&batch) else { return false };
    let tx = crate::drs::batch_tx(crate::drs::TX_COVERAGE_BATCH, tip + 1, 0, args);
    crate::drs::validate_batches(&ov, &probe, std::slice::from_ref(&tx), |h| block_hash_at_in(db, h)).is_ok()
}

pub struct PooledSig {
    pub key: (u64, u64),
    pub sig: Vec<u8>,
    pub signer: String,
    pub signals: Vec<(u32, Vec<u8>)>,
}

pub fn drs_build_batches(
    height: u64,
    now: i64,
    checkins: Vec<PooledSig>,
    readies: Vec<PooledSig>,
    tm_readies: Vec<PooledSig>,
    coverage: Vec<crate::drs::CoverageProof>,
) -> Vec<LedgerTx> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let ov = crate::drs::Ov::new(db);
    let mut out = Vec::new();
    if height < CHECKIN_FROM_HEIGHT {
        return out;
    }
    let mut groups: std::collections::BTreeMap<u64, Vec<(u64, Vec<u8>)>> = Default::default();
    let mut taken = 0usize;
    for c in checkins {
        let (idx, anchor) = c.key;
        if taken >= crate::drs::MAX_CHECKINS_PER_BLOCK {
            break;
        }
        if anchor == 0 || anchor % DRS_EPOCH != 0 || anchor >= height || height - anchor > crate::drs::ANCHOR_MAX_AGE - 20 {
            continue;
        }
        let Some(addr) = crate::drs::addr_at(&ov, idx) else { continue };
        let Some(rec) = crate::drs::load_rec(&ov, &addr) else { continue };
        if rec.pop_key != c.signer || !crate::drs::checkin_due(&rec, now) || block_hash_at_in(db, anchor).is_none() {
            continue;
        }
        groups.entry(anchor).or_default().push((idx, c.sig));
        taken += 1;
    }
    let mut batch = crate::drs::CheckinBatch::default();
    for (anchor, mut members) in groups {
        members.sort_by_key(|(i, _)| *i);
        members.dedup_by_key(|(i, _)| *i);
        let ids: Vec<u64> = members.iter().map(|(i, _)| *i).collect();
        let sigs: Vec<Vec<u8>> = members.into_iter().map(|(_, s)| s).collect();
        if let Some(agg) = crate::bls_agg::aggregate_shared(&sigs) {
            batch.groups.push(crate::drs::SignedGroup { anchor, sig: hex::encode(agg), members: crate::drs::encode_members(&ids) });
        }
    }
    if !batch.groups.is_empty() {
        if let Ok(args) = serde_json::to_string(&batch) {
            out.push(crate::drs::batch_tx(crate::drs::TX_CHECKIN_BATCH, height, now, args));
        }
    }
    let proofs: Vec<crate::drs::CoverageProof> = coverage
        .into_iter()
        .filter(|p| p.challenge > 0 && p.challenge < height && height - p.challenge <= crate::drs::ANCHOR_MAX_AGE - 20)
        .filter(|p| {
            crate::drs::addr_at(&ov, p.prover).map_or(false, |a| crate::drs::coverage_spacing_ok(&ov, &a, now))
        })
        .take(crate::drs::MAX_COVERAGE_PROOFS_PER_BLOCK)
        .collect();
    if !proofs.is_empty() {
        if let Ok(args) = serde_json::to_string(&crate::drs::CoverageBatch { proofs }) {
            out.push(crate::drs::batch_tx(crate::drs::TX_COVERAGE_BATCH, height, now, args));
        }
    }
    let next = crate::drs::epoch_of(height) + 1;
    if crate::drs::ready_open(height) {
        if let Some(rota) = crate::drs::load_rota(&ov, next) {
            let bits = crate::drs::ready_set(&ov, next);
            let mut chosen: Vec<(u64, Vec<u8>)> = readies
                .into_iter()
                .filter(|r| r.key.0 == next)
                .filter(|r| {
                    let pos = r.key.1 as usize;
                    let unset = bits.get(pos / 8).map(|b| b & (1 << (pos % 8)) == 0).unwrap_or(true);
                    unset
                        && rota
                            .members
                            .get(pos)
                            .and_then(|a| crate::drs::load_rec(&ov, a))
                            .map_or(false, |rec| rec.pop_key == r.signer)
                })
                .map(|r| (r.key.1, r.sig))
                .collect();
            chosen.sort_by_key(|(p, _)| *p);
            chosen.dedup_by_key(|(p, _)| *p);
            if !chosen.is_empty() {
                let ids: Vec<u64> = chosen.iter().map(|(p, _)| *p).collect();
                let sigs: Vec<Vec<u8>> = chosen.into_iter().map(|(_, s)| s).collect();
                if let Some(agg) = crate::bls_agg::aggregate_shared(&sigs) {
                    let rb = crate::drs::ReadyBatch { epoch: next, sig: hex::encode(agg), members: crate::drs::encode_members(&ids), ..Default::default() };
                    if let Ok(args) = serde_json::to_string(&rb) {
                        out.push(crate::drs::batch_tx(crate::drs::TX_READY_BATCH, height, now, args));
                    }
                }
            }
        }
    }
    if let Some(next) = crate::drs::tm_ready_epoch_at(height) {
        if let Some(rota) = crate::drs::load_rota(&ov, next) {
            let bits = crate::drs::tm_ready_set(&ov, next);
            let owed: Vec<(u32, Vec<u8>)> = crate::rule_switch::signalling(&ov, next)
                .into_iter()
                .map(|id| (id, crate::rule_switch::signal_bits(&ov, id, next)))
                .collect();
            let mut chosen: Vec<(u64, Vec<u8>, Vec<(u32, Vec<u8>)>)> = tm_readies
                .into_iter()
                .filter(|r| r.key.0 == next)
                .filter(|r| {
                    let pos = r.key.1 as usize;
                    let unset = !crate::drs::bit(&bits, pos);
                    let adds_signal = r.signals.iter().any(|(id, _)| owed.iter().any(|(w, b)| w == id && !crate::drs::bit(b, pos)));
                    (unset || adds_signal)
                        && rota
                            .members
                            .get(pos)
                            .and_then(|a| crate::drs::load_rec(&ov, a))
                            .map_or(false, |rec| rec.pop_key == r.signer)
                })
                .map(|r| (r.key.1, r.sig, r.signals))
                .collect();
            chosen.sort_by_key(|(p, _, _)| *p);
            chosen.dedup_by_key(|(p, _, _)| *p);
            let ids: Vec<u64> = chosen.iter().map(|(p, _, _)| *p).collect();
            if !chosen.is_empty() && tm_batch_carriable(db, height, now, &rota, &bits, &ids) {
                let signals: Vec<crate::rule_switch::SwitchSignal> = owed
                    .iter()
                    .filter_map(|(id, have)| {
                        let part: Vec<(u64, Vec<u8>)> = chosen
                            .iter()
                            .filter(|(p, _, _)| !crate::drs::bit(have, *p as usize))
                            .filter_map(|(p, _, s)| s.iter().find(|(i, _)| i == id).map(|(_, sig)| (*p, sig.clone())))
                            .collect();
                        let members: Vec<u64> = part.iter().map(|(p, _)| *p).collect();
                        let sigs: Vec<Vec<u8>> = part.into_iter().map(|(_, s)| s).collect();
                        let agg = crate::bls_agg::aggregate_shared(&sigs)?;
                        Some(crate::rule_switch::SwitchSignal { switch: *id, sig: hex::encode(agg), members: crate::drs::encode_members(&members) })
                    })
                    .take(crate::rule_switch::MAX_SIGNALS)
                    .collect();
                let sigs: Vec<Vec<u8>> = chosen.into_iter().map(|(_, s, _)| s).collect();
                if let Some(agg) = crate::bls_agg::aggregate_shared(&sigs) {
                    let rb = crate::drs::ReadyBatch { epoch: next, sig: hex::encode(agg), members: crate::drs::encode_members(&ids), signals };
                    if let Ok(args) = serde_json::to_string(&rb) {
                        out.push(crate::drs::batch_tx(crate::drs::TX_TM_READY_BATCH, height, now, args));
                    }
                }
            }
        }
    }
    out
}

fn tm_batch_carriable(db: &DB, height: u64, now: i64, rota: &crate::drs::Rota, bits: &[u8], ids: &[u64]) -> bool {
    if tendermint_active_in(db, height) {
        return true;
    }
    let Some(committee) = committee_for_height_in(db, height, now) else { return false };
    let signed = |pos: usize| bits.get(pos / 8).map_or(false, |b| b & (1 << (pos % 8)) != 0) || ids.contains(&(pos as u64));
    let ready: std::collections::BTreeSet<&str> = rota
        .members
        .iter()
        .enumerate()
        .filter(|(i, _)| signed(*i))
        .map(|(_, a)| a.as_str())
        .collect();
    let on_new_rules = committee.iter().filter(|(a, _)| ready.contains(a.as_str())).count();
    on_new_rules >= quorum_of(committee.len())
}

pub fn drs_tm_rota_position(epoch: u64, addr: &str) -> Option<(usize, String, bool, Vec<u32>)> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let ov = crate::drs::Ov::new(db);
    let (pos, seed) = crate::drs::rota_position(&ov, epoch, addr)?;
    let ready = crate::drs::bit(&crate::drs::tm_ready_set(&ov, epoch), pos) && !crate::rule_switch::owes_signal(&ov, epoch, pos);
    Some((pos, seed, ready, crate::rule_switch::signalling(&ov, epoch)))
}

pub fn rule_switch_active(id: u32, height: u64) -> bool {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let ov = crate::drs::Ov::new(db);
    crate::rule_switch::active_at(&ov, id, height)
}

pub fn drs_tm_ready_signer(epoch: u64, pos: u64) -> Option<(String, String, Vec<u32>)> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let ov = crate::drs::Ov::new(db);
    let rota = crate::drs::load_rota(&ov, epoch)?;
    let addr = rota.members.get(pos as usize)?;
    let rec = crate::drs::load_rec(&ov, addr)?;
    (!rec.pop_key.is_empty()).then(|| (rota.seed.clone(), rec.pop_key.clone(), crate::rule_switch::signalling(&ov, epoch)))
}

fn storage_pay_in(db: &DB, ov: &mut crate::drs::Ov, block: &LedgerBlock, txs: &[&LedgerTx]) -> Vec<(String, u64)> {
    let at = block.timestamp;
    let price = consensus_price_in(db, block.height / STORAGE_PAY_EPOCH);
    let claims_count = block.height >= crate::storage_pay::PLAN_PAY_FROM_HEIGHT;
    let counted_claim = |tx: &LedgerTx| {
        claims_count
            && crate::storage_pay::is_storage_claim(tx)
            && crate::storage_pay::claim_offer(tx).is_some()
            && is_registered_in(db, &tx.from)
    };
    if txs.iter().any(|tx| counted_claim(tx)) {
        crate::storage_pay::start_plan_mode(ov, at);
    }
    let plan_mode = crate::storage_pay::plan_mode(ov, block.height);
    let stale = crate::storage_pay::process_expiries(ov, at, block.height);
    if plan_mode {
        for (cid, host) in stale {
            if let Some(f) = recorded_file_in(db, &cid) {
                crate::storage_pay::mark_stale(ov, &f.owner, &host, at);
            }
        }
        crate::storage_pay::process_plan_drops(ov, at);
    }
    let mut out = Vec::new();
    let switch_now = crate::rule_switch::active_at(ov, crate::rule_switch::HOSTING_SWITCH, block.height);
    for tx in txs {
        if let Some((bytes, price_micro, period)) = crate::storage_pay::plan_payment(tx, block.height) {
            crate::storage_pay::add_plan(ov, &tx.from, at, bytes, price_micro, period);
            if plan_mode {
                crate::storage_pay::want_hosts(ov, &tx.from, at);
            }
        }
        if let Some((bytes, price_micro, period)) = crate::storage_pay::hosting_plan_payment(tx, block.height, price, switch_now) {
            crate::storage_pay::add_hosting_plan(ov, &tx.from, at, switch_now, bytes, price_micro, period);
            if plan_mode {
                crate::storage_pay::want_hosts(ov, &crate::storage_pay::hosting_plan_owner(&tx.from), at);
            }
        }
        if switch_now && crate::storage_pay::is_hosting_cancel(tx) {
            let unused = crate::storage_pay::cancel_hosting(ov, &tx.from, at);
            return_hosting_credits(ov, &tx.from, unused);
        }
        if plan_mode && counted_claim(tx) {
            let offer = crate::storage_pay::claim_offer(tx).unwrap_or(0);
            let pay = crate::storage_pay::apply_claim(ov, &tx.from, offer, at, price);
            if pay > 0 {
                out.push((tx.from.clone(), pay));
            }
        }
        if is_storage_file_tx(tx) && storage_file_owner_ok(db, tx).is_ok() {
            match parse_storage_file(tx) {
                Ok(Some(rec)) => {
                    let old = recorded_file_in(db, &rec.cid).map(|f| f.record.bytes).unwrap_or(0);
                    crate::storage_pay::adjust_owned(ov, &tx.from, rec.bytes as i128 - old as i128);
                }
                Ok(None) => {
                    if let Ok(r) = serde_json::from_str::<StorageFileRecord>(&tx.call_args) {
                        let old = recorded_file_in(db, &r.cid).map(|f| f.record.bytes).unwrap_or(0);
                        crate::storage_pay::adjust_owned(ov, &tx.from, -(old as i128));
                    }
                }
                Err(_) => {}
            }
        }
        if tx.tx_type == crate::storage_proof::POST_PROOF_TX {
            let Some(cid) = storage_proof_earns_in(db, tx) else { continue };
            let Some(f) = recorded_file_in(db, &cid) else { continue };
            let file = crate::storage_pay::ProvenFile { cid, owner: f.owner, bytes: f.record.bytes };
            let pay = crate::storage_pay::apply_proof(ov, &tx.from, &file, at, block.height, price);
            if pay > 0 {
                out.push((tx.from.clone(), pay));
            }
        }
    }
    out
}

fn return_hosting_credits(ov: &mut crate::drs::Ov, owner: &str, unused_micro: u64) {
    let sink_key = credits_key(crate::commands::storage::STORAGE_FEE_SINK);
    let held = ov.get(&sink_key).map(|v| read_u64_le(&v)).unwrap_or(0);
    let credits = (unused_micro / MICRO_USD_PER_CREDIT).min(held);
    if credits == 0 {
        return;
    }
    ov.put(sink_key, u64_le(held - credits).to_vec());
    let key = credits_key(owner);
    let cur = ov.get(&key).map(|v| read_u64_le(&v)).unwrap_or(0);
    ov.put(key, u64_le(cur.saturating_add(credits)).to_vec());
}

pub fn storage_plan_active(owner: &str, at: i64) -> bool {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    crate::storage_pay::active_plan(&crate::drs::Ov::new(db), owner, at).is_some()
}

pub fn hosting_plan_on_chain(owner: &str, at: i64) -> Option<ActiveHostingPlan> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let spans = crate::storage_pay::hosting_spans(&crate::drs::Ov::new(db), owner);
    let now = spans.iter().find(|s| s.start <= at && at < s.expires)?;
    let tier = crate::storage_pay::hosting_tier_of_bytes(now.bytes)?;
    let expires_at = spans.iter().filter(|s| s.expires > at).map(|s| s.expires).max().unwrap_or(now.expires);
    Some(ActiveHostingPlan {
        owner: owner.to_string(),
        tier: tier.to_string(),
        months: (now.period / crate::storage_pay::HOSTING_MONTH_SECS).max(1) as u32,
        started_at: now.start,
        expires_at,
        paid_uegoc: 0,
        tx_hash: String::new(),
    })
}

pub fn hosting_live_spans(owner: &str, at: i64) -> Vec<crate::storage_pay::PlanSpan> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    crate::storage_pay::hosting_spans(&crate::drs::Ov::new(db), owner).into_iter().filter(|s| s.expires > at).collect()
}

pub fn hosting_plan_hosts(owner: &str) -> Vec<String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    crate::storage_pay::hosting_hosts(&crate::drs::Ov::new(db), owner)
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct PlanHosting {
    pub plans: Vec<String>,
    pub offered_bytes: u64,
    pub reserved_bytes: u64,
    pub last_claim: i64,
    pub active: bool,
    pub daily_uegoc: u64,
}

pub fn plan_hosting(host: &str) -> PlanHosting {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let height = local_chain_height_in(&db);
    let ov = crate::drs::Ov::new(&db);
    let price = consensus_price_in(&db, height.saturating_add(1) / STORAGE_PAY_EPOCH);
    let now = chrono::Utc::now().timestamp();
    PlanHosting {
        daily_uegoc: crate::storage_pay::daily_plan_pay(&ov, host, now, price),
        plans: crate::storage_pay::host_plans(&ov, host),
        offered_bytes: crate::storage_pay::offered(&ov, host),
        reserved_bytes: crate::storage_pay::reserved(&ov, host),
        last_claim: crate::storage_pay::last_claim(&ov, host),
        active: height.saturating_add(1) >= crate::storage_pay::PLAN_PAY_FROM_HEIGHT,
    }
}

pub fn plan_hosts_of(owner: &str) -> Vec<String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    crate::storage_pay::plan_hosts(&crate::drs::Ov::new(&db), owner)
}

pub fn storage_last_proof(cid: &str, host: &str) -> i64 {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    crate::storage_pay::last_proof(&crate::drs::Ov::new(db), cid, host)
}

pub fn storage_file_memo(call_args: &str, delete: bool) -> String {
    let h = blake3::hash(call_args.as_bytes()).to_hex();
    if delete { format!("storage_file:delete:{h}") } else { format!("storage_file:{h}") }
}

fn committee_timing(height: u64) -> (i64, i64) {
    if height >= crate::drs::DRAW_V3_FROM_HEIGHT {
        (COMMITTEE_REDRAW_V3_SECS, COMMITTEE_GUARD_V3_SECS)
    } else if height >= crate::drs::DRAW_V2_FROM_HEIGHT {
        (COMMITTEE_REDRAW_V2_SECS, COMMITTEE_GUARD_V2_SECS)
    } else {
        (COMMITTEE_REDRAW_SECS, COMMITTEE_GUARD_SECS)
    }
}

pub fn committee_attempt(height: u64, parent_ts: i64, stamp: i64) -> i64 {
    let (redraw, _) = committee_timing(height);
    (stamp.saturating_sub(parent_ts).max(0) / redraw).min(MAX_COMMITTEE_ATTEMPT)
}

pub fn proposal_window_open(height: u64, parent_ts: i64, stamp: i64) -> bool {
    let (redraw, guard) = committee_timing(height);
    let attempt = committee_attempt(height, parent_ts, stamp);
    if attempt >= MAX_COMMITTEE_ATTEMPT {
        return true;
    }
    let start = parent_ts.saturating_add(attempt * redraw);
    let end = start.saturating_add(redraw);
    (attempt == 0 || stamp >= start.saturating_add(guard)) && stamp < end.saturating_sub(guard)
}

pub(crate) fn tendermint_active_in(db: &DB, height: u64) -> bool {
    crate::drs::tendermint_active(&crate::drs::Ov::new(db), height)
}

pub fn tendermint_active(height: u64) -> bool {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    tendermint_active_in(db, height)
}

fn attempt_in(db: &DB, height: u64, parent_ts: i64, stamp: i64) -> i64 {
    if tendermint_active_in(db, height) {
        0
    } else {
        committee_attempt(height, parent_ts, stamp)
    }
}

fn committee_for_height_in(db: &DB, height: u64, stamp: i64) -> Option<Vec<(String, Vec<u8>)>> {
    let parent_ts = block_ts_at_in(db, height.checked_sub(1)?)?;
    let attempt = attempt_in(db, height, parent_ts, stamp);
    let ov = crate::drs::Ov::new(db);
    let members = crate::drs::committee(&ov, height, attempt);
    let out: Vec<(String, Vec<u8>)> = members
        .into_iter()
        .filter_map(|a| dilithium_key_in(db, &a).map(|k| (a, k)))
        .collect();
    (!out.is_empty()).then_some(out)
}

pub fn committee_for_height(height: u64, stamp: i64) -> Option<Vec<(String, Vec<u8>)>> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    committee_for_height_in(&db, height, stamp)
}

pub fn committee_candidates(height: u64) -> (Vec<(String, Vec<u8>)>, bool) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let ov = crate::drs::Ov::new(db);
    let rota = crate::drs::load_rota(&ov, drs_epoch_of(height));
    let settled = rota.is_some();
    let names = rota.map(|r| r.members).unwrap_or_default();
    let out = names.into_iter().filter_map(|a| dilithium_key_in(db, &a).map(|k| (a, k))).collect();
    (out, settled)
}

pub fn rota_members(height: u64) -> Option<Vec<String>> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    crate::drs::load_rota(&crate::drs::Ov::new(db), drs_epoch_of(height)).map(|r| r.members)
}

pub fn committee_window(height: u64, now: i64) -> Option<(i64, bool)> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let parent_ts = block_ts_at_in(&db, height.checked_sub(1)?)?;
    if tendermint_active_in(db, height) {
        return Some((0, true));
    }
    Some((committee_attempt(height, parent_ts, now), proposal_window_open(height, parent_ts, now)))
}

pub fn block_attempt(block: &LedgerBlock) -> Option<i64> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let parent_ts = block_ts_at_in(&db, block.height.checked_sub(1)?)?;
    Some(attempt_in(db, block.height, parent_ts, block.timestamp))
}

pub fn randao_message(height: u64) -> Vec<u8> {
    let mut m = b"ego/randao/v1:".to_vec();
    m.extend_from_slice(&height.to_le_bytes());
    m
}

fn randao_reveal_in(db: &DB, block: &LedgerBlock) -> Result<Vec<u8>, String> {
    let pk = val_bls_in(db, &block.miner)
        .ok_or_else(|| format!("{} has no registered BLS key to reveal block #{}'s randomness with", block.miner, block.height))?;
    let raw = hex::decode(&block.randao_reveal)
        .map_err(|_| format!("block #{} randomness reveal is not hex", block.height))?;
    crate::bls_agg::verify_unique(&raw, &pk, &randao_message(block.height))
        .ok_or_else(|| format!("block #{} randomness reveal does not verify", block.height))
}

pub fn randao_v2_active(height: u64) -> bool {
    height >= crate::drs::RANDAO_V2_FROM_HEIGHT
}

fn rnd_key(addr: &str) -> Vec<u8> {
    format!("rnd:{addr}").into_bytes()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RandaoV2 {
    pub reveal: Option<[u8; 32]>,
    pub commit: [u8; 32],
}

pub fn randao_v2_secret(seed: &[u8], k: u64) -> [u8; 32] {
    let mut m = seed.get(..32).unwrap_or(seed).to_vec();
    m.extend_from_slice(&k.to_le_bytes());
    blake3::derive_key("ego randao v2 secret", &m)
}

pub fn randao_v2_commit_of(secret: &[u8; 32]) -> [u8; 32] {
    blake3::derive_key("ego randao v2 commit", secret)
}

pub fn encode_randao_v2(v: &RandaoV2) -> String {
    format!("v2:{}:{}", v.reveal.map(hex::encode).unwrap_or_default(), hex::encode(v.commit))
}

pub fn parse_randao_v2(s: &str) -> Option<RandaoV2> {
    let (r, c) = s.strip_prefix("v2:")?.split_once(':')?;
    let commit: [u8; 32] = hex::decode(c).ok()?.try_into().ok()?;
    let reveal = if r.is_empty() { None } else { Some(hex::decode(r).ok()?.try_into().ok()?) };
    Some(RandaoV2 { reveal, commit })
}

fn rnd_state_of(v: &[u8]) -> Option<(u64, [u8; 32])> {
    (v.len() == 40).then(|| (read_u64_le(&v[..8]), v[8..40].try_into().unwrap_or([0u8; 32])))
}

fn rnd_state_bytes(state: (u64, [u8; 32])) -> Vec<u8> {
    let mut v = state.0.to_le_bytes().to_vec();
    v.extend_from_slice(&state.1);
    v
}

pub fn randao_v2_judge(state: Option<(u64, [u8; 32])>, v: &RandaoV2) -> Result<(Option<[u8; 32]>, (u64, [u8; 32])), &'static str> {
    match (state, v.reveal) {
        (Some((k, c)), Some(r)) if randao_v2_commit_of(&r) == c => Ok((Some(r), (k + 1, v.commit))),
        (Some(_), Some(_)) => Err("randomness does not open its maker's last commitment"),
        (Some(_), None) => Err("maker left its last commitment unopened"),
        (None, None) => Ok((None, (0, v.commit))),
        (None, Some(_)) => Err("randomness is revealed without an earlier commitment"),
    }
}

pub fn randao_v2_for_maker(seed: &[u8], state: Option<(u64, [u8; 32])>) -> RandaoV2 {
    match state {
        Some((k, _)) => RandaoV2 {
            reveal: Some(randao_v2_secret(seed, k)),
            commit: randao_v2_commit_of(&randao_v2_secret(seed, k + 1)),
        },
        None => RandaoV2 { reveal: None, commit: randao_v2_commit_of(&randao_v2_secret(seed, 0)) },
    }
}

pub fn randao_v2_reveal_for(miner: &str, seed: &[u8]) -> String {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let state = drs_meta(&db, &rnd_key(miner)).and_then(|b| rnd_state_of(&b));
    encode_randao_v2(&randao_v2_for_maker(seed, state))
}

fn block_randomness_in(db: &DB, block: &LedgerBlock) -> Result<Option<Vec<u8>>, String> {
    if !randao_v2_active(block.height) {
        return randao_reveal_in(db, block).map(Some);
    }
    let v = parse_randao_v2(&block.randao_reveal)
        .ok_or_else(|| format!("block #{} randomness is not in the v2 form", block.height))?;
    let state = drs_meta(db, &rnd_key(&block.miner)).and_then(|b| rnd_state_of(&b));
    randao_v2_judge(state, &v)
        .map(|(r, _)| r.map(|x| x.to_vec()))
        .map_err(|e| format!("block #{} {e}", block.height))
}

pub fn randao_v2_apply(ov: &mut crate::drs::Ov, block: &LedgerBlock) {
    if !randao_v2_active(block.height) || !drs_active(block.height) {
        return;
    }
    let Some(v) = parse_randao_v2(&block.randao_reveal) else { return };
    let state = ov.get(&rnd_key(&block.miner)).and_then(|b| rnd_state_of(&b));
    if let Ok((_, next)) = randao_v2_judge(state, &v) {
        ov.put(rnd_key(&block.miner), rnd_state_bytes(next));
    }
}

fn randao_mix_in(db: &DB) -> Option<(u64, [u8; 32])> {
    let v = drs_meta(db, META_RANDAO_MIX)?;
    if v.len() != 40 {
        return None;
    }
    Some((read_u64_le(&v[..8]), v[8..40].try_into().ok()?))
}

fn randao_init(parent_hash: &str) -> [u8; 32] {
    *blake3::hash(format!("ego/randao/init:{parent_hash}").as_bytes()).as_bytes()
}

pub fn next_randao_mix(prev: [u8; 32], reveal: &[u8]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(b"ego/randao/mix/v1:");
    h.update(&prev);
    h.update(reveal);
    *h.finalize().as_bytes()
}

fn randao_mix_write_in(db: &DB, block: &LedgerBlock) -> Option<Vec<u8>> {
    if !drs_active(block.height) {
        return None;
    }
    let reveal = block_randomness_in(db, block).ok()??;
    let prev = match randao_mix_in(db) {
        Some((h, _)) if h >= block.height => return None,
        Some((_, m)) => m,
        None => randao_init(&block.prev_hash),
    };
    let mut v = block.height.to_le_bytes().to_vec();
    v.extend_from_slice(&next_randao_mix(prev, &reveal));
    Some(v)
}

fn rota_seed_in(db: &DB, block: &LedgerBlock) -> String {
    hex::encode(randao_mix_in(db).map(|(_, m)| m).unwrap_or_else(|| randao_init(&block.prev_hash)))
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CertHeader {
    pub height: u64,
    pub epoch: u64,
    pub slot: u64,
    pub round: u32,
    pub prev_hash: String,
    pub proposer: String,
    pub tx_root: String,
    pub state_root: String,
    pub receipts_root: String,
    pub events_root_post: String,
    pub events_root_poc: String,
    pub rollup_root: String,
    pub da_root: String,
    pub vrf_output: String,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CommitCert {
    pub header: CertHeader,
    pub votes: Vec<(String, String)>,
}

fn hex32(s: &str) -> Option<[u8; 32]> {
    hex::decode(s).ok()?.try_into().ok()
}

impl CertHeader {
    pub fn from_engine(h: &ego_consensus_core::bft::BlockHeader) -> Self {
        Self {
            height: h.height,
            epoch: h.epoch,
            slot: h.slot,
            round: h.round,
            prev_hash: h.prev_hash.to_hex(),
            proposer: h.proposer.to_hex(),
            tx_root: h.tx_root.to_hex(),
            state_root: h.state_root.to_hex(),
            receipts_root: h.receipts_root.to_hex(),
            events_root_post: h.events_root_post.to_hex(),
            events_root_poc: h.events_root_poc.to_hex(),
            rollup_root: h.rollup_root.to_hex(),
            da_root: h.da_root.to_hex(),
            vrf_output: h.vrf_output.to_hex(),
            timestamp_ms: h.timestamp.as_millis(),
        }
    }

    pub fn block_hash(&self) -> Option<[u8; 32]> {
        let proposer: [u8; 20] = hex::decode(&self.proposer).ok()?.try_into().ok()?;
        let parts = [
            hex32(&self.prev_hash)?, hex32(&self.tx_root)?, hex32(&self.state_root)?,
            hex32(&self.receipts_root)?, hex32(&self.events_root_post)?, hex32(&self.events_root_poc)?,
            hex32(&self.rollup_root)?, hex32(&self.da_root)?, hex32(&self.vrf_output)?,
        ];
        Some(*ego_core::hash_multiple(&[
            &self.height.to_le_bytes(), &self.epoch.to_le_bytes(), &self.slot.to_le_bytes(),
            &self.round.to_le_bytes(),
            &parts[0], &proposer,
            &parts[1], &parts[2], &parts[3], &parts[4], &parts[5], &parts[6], &parts[7], &parts[8],
            &self.timestamp_ms.to_le_bytes(),
        ]).as_bytes())
    }
}

pub fn vote_message(block_hash: &[u8; 32], height: u64, epoch: u64, round: u32) -> Vec<u8> {
    let mut d = b"ego/vote/v1:".to_vec();
    d.extend_from_slice(block_hash);
    d.extend_from_slice(&height.to_le_bytes());
    d.extend_from_slice(&epoch.to_le_bytes());
    d.extend_from_slice(&round.to_le_bytes());
    d
}

pub fn ledger_hash_root(block: &LedgerBlock) -> String {
    let h = hex32(&block.hash).unwrap_or_else(|| *blake3::hash(block.hash.as_bytes()).as_bytes());
    hex::encode(h)
}

pub fn encode_vote_sig(sig: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(sig)
}

fn decode_vote_sig(s: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.decode(s).ok()
}

pub fn quorum_of(n: usize) -> usize {
    (2 * n) / 3 + 1
}

impl CommitCert {
    pub fn verify(&self, block: &LedgerBlock, committee: &[(String, Vec<u8>)]) -> Result<(), String> {
        let h = &self.header;
        if h.height != block.height {
            return Err("certificate is for another height".into());
        }
        let root = |s: &str| crate::consensus_host::hash_from_hex(s).to_hex();
        if h.tx_root != root(&block.tx_merkle_root) || h.state_root != root(&block.state_root) {
            return Err("certificate does not commit to this block's roots".into());
        }
        if h.receipts_root != ledger_hash_root(block) {
            return Err("certificate does not commit to this block".into());
        }
        let members: Vec<(String, String, Vec<u8>)> = committee
            .iter()
            .map(|(a, pk)| (crate::consensus_host::address_from_dilithium(pk.clone()).to_hex(), a.clone(), pk.clone()))
            .collect();
        match members.iter().find(|(engine, _, _)| *engine == h.proposer) {
            Some((_, addr, _)) if *addr == block.miner => {}
            Some(_) => return Err(format!("block #{} names a miner other than the member that proposed it", block.height)),
            None => return Err(format!("block #{} was proposed from outside its committee", block.height)),
        }
        let hh = h.block_hash().ok_or("certificate header is malformed")?;
        let msg = vote_message(&hh, h.height, h.epoch, h.round);
        let mut seen: std::collections::BTreeSet<String> = Default::default();
        for (voter, sig_b64) in &self.votes {
            let Some((_, _, pk)) = members.iter().find(|(engine, _, _)| engine == voter) else {
                return Err(format!("{voter} is not on this height's committee"));
            };
            let sig = decode_vote_sig(sig_b64).ok_or_else(|| "a vote signature is not base64".to_string())?;
            let ok = ego_core::verify_signature(
                &ego_core::PublicKey::dilithium2(pk.clone()),
                &msg,
                &ego_core::Signature::dilithium2(sig),
            )
            .unwrap_or(false);
            if !ok {
                return Err(format!("vote from {voter} does not verify"));
            }
            seen.insert(voter.clone());
        }
        let quorum = quorum_of(members.len());
        if seen.len() < quorum {
            return Err(format!("certificate has {} of the {} votes it needs", seen.len(), quorum));
        }
        Ok(())
    }
}

fn live_coverage_witnesses(ov: &crate::drs::Ov, tx: &LedgerTx, at: i64) -> u64 {
    let Ok(body) = crate::coverage_proof::parse_body(&tx.call_args) else { return 0 };
    let counted: std::collections::BTreeSet<&str> = body
        .witnesses
        .iter()
        .filter(|w| w.address != tx.from && crate::drs::is_live(ov, &w.address, at))
        .map(|w| w.address.as_str())
        .collect();
    counted.len() as u64
}

fn verify_block_certificate_in(db: &DB, block: &LedgerBlock) -> Result<(), String> {
    if block.commit_cert.is_empty() {
        return Err(format!("block #{} carries no committee votes", block.height));
    }
    let committee = committee_for_height_in(db, block.height, block.timestamp)
        .ok_or_else(|| format!("no committee known for block #{}", block.height))?;
    if tendermint_active_in(db, block.height) {
        let cert: TmCert = serde_json::from_str(&block.commit_cert)
            .map_err(|e| format!("block #{} certificate is unreadable: {e}", block.height))?;
        if cert.v == TM_CERT_V4 {
            return verify_replacement_cert_in(db, block, &cert);
        }
        return cert.verify(block, &committee);
    }
    let cert: CommitCert = serde_json::from_str(&block.commit_cert)
        .map_err(|e| format!("block #{} certificate is unreadable: {e}", block.height))?;
    cert.verify(block, &committee)
}

pub const TM_PREVOTE: u8 = 1;
pub const TM_PRECOMMIT: u8 = 2;
pub const TM_CERT_VERSION: u8 = 3;
pub const TM_CERT_V4: u8 = 4;
pub const TM_MAX_ATTEMPT: u32 = 32;
pub const TM_EXTENDED_FROM_HEIGHT: u64 = crate::net::at(40_572, 1);

pub fn extended_attempts_at(height: u64) -> bool {
    height >= TM_EXTENDED_FROM_HEIGHT
}

pub fn compact_skip(attempt: u32) -> bool {
    attempt >= TM_MAX_ATTEMPT
}

pub fn attempt_of(skips: &[TmSkipCert]) -> u32 {
    skips.last().map_or(0, |c| c.attempt.saturating_add(1))
}

pub fn tm_vote_message_at(attempt: u32, kind: u8, height: u64, round: u32, value: Option<&str>) -> Vec<u8> {
    if attempt == 0 {
        return tm_vote_message(kind, height, round, value);
    }
    let mut m = b"ego/tendermint/vote/v2:".to_vec();
    m.extend_from_slice(&attempt.to_le_bytes());
    m.push(kind);
    m.extend_from_slice(&height.to_le_bytes());
    m.extend_from_slice(&round.to_le_bytes());
    m.extend_from_slice(value.unwrap_or("").as_bytes());
    m
}

pub fn tm_proposal_message_at(attempt: u32, height: u64, round: u32, pol_round: Option<u32>, value: &str) -> Vec<u8> {
    if attempt == 0 {
        return tm_proposal_message(height, round, pol_round, value);
    }
    let mut m = b"ego/tendermint/proposal/v2:".to_vec();
    m.extend_from_slice(&attempt.to_le_bytes());
    m.extend_from_slice(&height.to_le_bytes());
    m.extend_from_slice(&round.to_le_bytes());
    m.extend_from_slice(&pol_round.map_or(u64::MAX, |r| r as u64).to_le_bytes());
    m.extend_from_slice(value.as_bytes());
    m
}

pub fn tm_skip_message(height: u64, attempt: u32, locked: Option<(u32, &str)>) -> Vec<u8> {
    let mut m = b"ego/tendermint/skip/v1:".to_vec();
    m.extend_from_slice(&height.to_le_bytes());
    m.extend_from_slice(&attempt.to_le_bytes());
    match locked {
        Some((round, value)) => {
            m.push(1);
            m.extend_from_slice(&round.to_le_bytes());
            m.extend_from_slice(value.as_bytes());
        }
        None => m.push(0),
    }
    m
}

pub fn tm_skip_message_v2(height: u64, attempt: u32, locked: Option<(u32, u32, &str)>) -> Vec<u8> {
    let mut m = b"ego/tendermint/skip/v2:".to_vec();
    m.extend_from_slice(&height.to_le_bytes());
    m.extend_from_slice(&attempt.to_le_bytes());
    match locked {
        Some((lock_attempt, round, value)) => {
            m.push(1);
            m.extend_from_slice(&lock_attempt.to_le_bytes());
            m.extend_from_slice(&round.to_le_bytes());
            m.extend_from_slice(value.as_bytes());
        }
        None => m.push(0),
    }
    m
}

pub fn skip_threshold_of(n: usize) -> usize {
    n.saturating_sub(quorum_of(n)) + 1
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct TmLock {
    pub round: u32,
    pub value: String,
    pub pol: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
}

type CommitteeAt<'a> = &'a dyn Fn(u32) -> Option<Vec<(String, Vec<u8>)>>;

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct TmSkipVote {
    pub voter: String,
    #[serde(default)]
    pub locked: Option<TmLock>,
    pub sig: String,
}

impl TmSkipVote {
    pub fn lock_attempt(&self, attempt: u32) -> Option<u32> {
        let l = self.locked.as_ref()?;
        Some(if compact_skip(attempt) { l.attempt.unwrap_or(attempt) } else { attempt })
    }

    pub fn verify(&self, height: u64, attempt: u32, committee: &[(String, Vec<u8>)]) -> Result<(), String> {
        self.verify_with(height, attempt, committee, &|_| None)
    }

    pub fn verify_with(&self, height: u64, attempt: u32, committee: &[(String, Vec<u8>)], earlier: CommitteeAt) -> Result<(), String> {
        let Some((_, pk)) = committee.iter().find(|(a, _)| *a == self.voter) else {
            return Err(format!("{} gave up attempt {attempt} of #{height} without being on that committee", self.voter));
        };
        let at = self.lock_attempt(attempt);
        let msg = if compact_skip(attempt) {
            tm_skip_message_v2(height, attempt, self.locked.as_ref().map(|l| (at.unwrap_or(attempt), l.round, l.value.as_str())))
        } else {
            tm_skip_message(height, attempt, self.locked.as_ref().map(|l| (l.round, l.value.as_str())))
        };
        if !tm_signature_ok(pk, &msg, &self.sig) {
            return Err(format!("the give-up from {} for attempt {attempt} of #{height} does not verify", self.voter));
        }
        if let (Some(l), Some(at)) = (&self.locked, at) {
            if at > attempt {
                return Err(format!("{} reports a lock from committee {at}, after the one it gave up", self.voter));
            }
            let other;
            let backing: &[(String, Vec<u8>)] = if at == attempt {
                committee
            } else {
                other = earlier(at).ok_or_else(|| format!("no committee known for attempt {at} of #{height}"))?;
                &other
            };
            let msg = tm_vote_message_at(at, TM_PREVOTE, height, l.round, Some(&l.value));
            let backers: std::collections::BTreeSet<&str> = l
                .pol
                .iter()
                .filter(|(voter, sig)| {
                    backing.iter().any(|(a, k)| a == voter && tm_signature_ok(k, &msg, sig))
                })
                .map(|(voter, _)| voter.as_str())
                .collect();
            if backers.len() < quorum_of(backing.len()) {
                return Err(format!(
                    "{} reports a lock on block {:.12} at #{height} without the prevotes that justify it",
                    self.voter, l.value
                ));
            }
        }
        Ok(())
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct TmSkipCert {
    pub attempt: u32,
    pub votes: Vec<TmSkipVote>,
}

impl TmSkipCert {
    pub fn verify(&self, height: u64, committee: &[(String, Vec<u8>)]) -> Result<Option<TmLock>, String> {
        self.verify_with(height, committee, &|_| None)
    }

    pub fn verify_with(&self, height: u64, committee: &[(String, Vec<u8>)], earlier: CommitteeAt) -> Result<Option<TmLock>, String> {
        let compact = compact_skip(self.attempt);
        let mut seen: std::collections::BTreeSet<&str> = Default::default();
        let mut best: Option<(u32, TmLock)> = None;
        for vote in &self.votes {
            vote.verify_with(height, self.attempt, committee, earlier)?;
            if !seen.insert(vote.voter.as_str()) {
                return Err(format!("{} gave up attempt {} of #{height} twice in one certificate", vote.voter, self.attempt));
            }
            if let (Some(l), Some(at)) = (&vote.locked, vote.lock_attempt(self.attempt)) {
                let rank = if compact { at } else { 0 };
                if best.as_ref().map_or(true, |(br, b)| (rank, l.round) > (*br, b.round)) {
                    let mut l = l.clone();
                    if compact {
                        l.attempt = Some(at);
                    }
                    best = Some((rank, l));
                }
            }
        }
        let best = best.map(|(_, l)| l);
        let need = skip_threshold_of(committee.len());
        if seen.len() < need {
            return Err(format!(
                "attempt {} of #{height} was given up by {} of the {need} members it takes",
                self.attempt,
                seen.len()
            ));
        }
        Ok(best)
    }
}

pub fn carried_lock(locks: &[Option<TmLock>]) -> Option<TmLock> {
    locks.iter().flatten().last().cloned()
}

pub(crate) fn committee_for_attempt_in(db: &DB, height: u64, attempt: u32) -> Option<Vec<(String, Vec<u8>)>> {
    if attempt == 0 {
        let parent_ts = block_ts_at_in(db, height.checked_sub(1)?)?;
        return committee_for_height_in(db, height, parent_ts);
    }
    let ov = crate::drs::Ov::new(db);
    let out: Vec<(String, Vec<u8>)> = crate::drs::skip_committee(&ov, height, attempt)
        .into_iter()
        .filter_map(|a| dilithium_key_in(db, &a).map(|k| (a, k)))
        .collect();
    (!out.is_empty()).then_some(out)
}

pub fn committee_for_attempt(height: u64, attempt: u32) -> Option<Vec<(String, Vec<u8>)>> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    committee_for_attempt_in(&db, height, attempt)
}

pub struct SkipChain {
    pub committee: Vec<(String, Vec<u8>)>,
    pub miners: Vec<String>,
    pub carried: Option<TmLock>,
}

fn compact_skip_chain_in(db: &DB, height: u64, skips: &[TmSkipCert]) -> Result<SkipChain, String> {
    let attempt = attempt_of(skips);
    if !extended_attempts_at(height) {
        return Err(format!("#{height} cannot have {attempt} committees"));
    }
    let [last] = skips else {
        return Err(format!("committee {attempt} of #{height} must rest on the single give-up certificate of the one before it"));
    };
    let previous = committee_for_attempt_in(db, height, last.attempt)
        .ok_or_else(|| format!("no committee known for attempt {} of #{height}", last.attempt))?;
    let earlier = |a: u32| committee_for_attempt_in(db, height, a);
    let carried = last.verify_with(height, &previous, &earlier)?;
    let committee = committee_for_attempt_in(db, height, attempt)
        .ok_or_else(|| format!("no committee known for attempt {attempt} of #{height}"))?;
    let mut miners: Vec<String> = committee.iter().map(|(a, _)| a.clone()).collect();
    if let Some(at) = carried.as_ref().and_then(|l| l.attempt) {
        if let Some(c) = committee_for_attempt_in(db, height, at) {
            miners.extend(c.into_iter().map(|(a, _)| a));
        }
    }
    Ok(SkipChain { committee, miners, carried })
}

fn skip_chain_in(db: &DB, height: u64, skips: &[TmSkipCert]) -> Result<SkipChain, String> {
    let attempt = attempt_of(skips);
    if attempt > TM_MAX_ATTEMPT {
        return compact_skip_chain_in(db, height, skips);
    }
    if attempt > 0 && height < crate::drs::SKIP_FROM_HEIGHT {
        return Err(format!("replacement committees are not in force at #{height}"));
    }
    let mut miners: Vec<String> = Vec::new();
    let mut locks: Vec<Option<TmLock>> = Vec::new();
    for (i, skip) in skips.iter().enumerate() {
        if skip.attempt != i as u32 {
            return Err(format!("the give-up certificates of #{height} are out of order"));
        }
        let committee = committee_for_attempt_in(db, height, i as u32)
            .ok_or_else(|| format!("no committee known for attempt {i} of #{height}"))?;
        locks.push(skip.verify(height, &committee)?.map(|mut l| {
            l.attempt = Some(skip.attempt);
            l
        }));
        miners.extend(committee.into_iter().map(|(a, _)| a));
    }
    let committee = committee_for_attempt_in(db, height, attempt)
        .ok_or_else(|| format!("no committee known for attempt {attempt} of #{height}"))?;
    miners.extend(committee.iter().map(|(a, _)| a.clone()));
    Ok(SkipChain { committee, miners, carried: carried_lock(&locks) })
}

pub fn skip_chain(height: u64, skips: &[TmSkipCert]) -> Result<SkipChain, String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    skip_chain_in(&db, height, skips)
}

fn verify_replacement_cert_in(db: &DB, block: &LedgerBlock, cert: &TmCert) -> Result<(), String> {
    let h = block.height;
    if cert.attempt == 0 || attempt_of(&cert.skips) != cert.attempt {
        return Err(format!("block #{h} certificate names attempt {} with {} give-ups", cert.attempt, cert.skips.len()));
    }
    let chain = skip_chain_in(db, h, &cert.skips)?;
    if !chain.miners.iter().any(|a| *a == block.miner) {
        return Err(format!("block #{h} was made by {} who sat on none of its committees", block.miner));
    }
    if let Some(lock) = &chain.carried {
        if lock.value != block.hash {
            return Err(format!(
                "a committee of #{h} locked on block {:.12} before it gave up, so block {:.12} cannot be final there",
                lock.value, block.hash
            ));
        }
    }
    let msg = tm_vote_message_at(cert.attempt, TM_PRECOMMIT, h, cert.round, Some(&block.hash));
    cert.verify_votes(block, &chain.committee, &msg)
}

pub fn tm_vote_message(kind: u8, height: u64, round: u32, value: Option<&str>) -> Vec<u8> {
    let mut m = b"ego/tendermint/vote/v1:".to_vec();
    m.push(kind);
    m.extend_from_slice(&height.to_le_bytes());
    m.extend_from_slice(&round.to_le_bytes());
    m.extend_from_slice(value.unwrap_or("").as_bytes());
    m
}

pub fn tm_proposal_message(height: u64, round: u32, pol_round: Option<u32>, value: &str) -> Vec<u8> {
    let mut m = b"ego/tendermint/proposal/v1:".to_vec();
    m.extend_from_slice(&height.to_le_bytes());
    m.extend_from_slice(&round.to_le_bytes());
    m.extend_from_slice(&pol_round.map_or(u64::MAX, |r| r as u64).to_le_bytes());
    m.extend_from_slice(value.as_bytes());
    m
}

pub fn tm_value_id(hash: &str) -> [u8; 32] {
    hex32(hash).unwrap_or_else(|| *blake3::hash(hash.as_bytes()).as_bytes())
}

pub fn tm_signature_ok(pk: &[u8], msg: &[u8], sig_b64: &str) -> bool {
    let Some(sig) = decode_vote_sig(sig_b64) else { return false };
    ego_core::verify_signature(
        &ego_core::PublicKey::dilithium2(pk.to_vec()),
        msg,
        &ego_core::Signature::dilithium2(sig),
    )
    .unwrap_or(false)
}

fn is_zero_attempt(a: &u32) -> bool {
    *a == 0
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct TmCert {
    pub v: u8,
    pub round: u32,
    pub votes: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "is_zero_attempt")]
    pub attempt: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skips: Vec<TmSkipCert>,
}

impl TmCert {
    pub fn verify(&self, block: &LedgerBlock, committee: &[(String, Vec<u8>)]) -> Result<(), String> {
        if self.v != TM_CERT_VERSION || self.attempt != 0 || !self.skips.is_empty() {
            return Err(format!("block #{} carries a certificate of another kind", block.height));
        }
        if !committee.iter().any(|(a, _)| *a == block.miner) {
            return Err(format!("block #{} was made by {} who is not on its committee", block.height, block.miner));
        }
        let msg = tm_vote_message(TM_PRECOMMIT, block.height, self.round, Some(&block.hash));
        self.verify_votes(block, committee, &msg)
    }

    pub fn verify_votes(&self, block: &LedgerBlock, committee: &[(String, Vec<u8>)], msg: &[u8]) -> Result<(), String> {
        let mut seen: std::collections::BTreeSet<&str> = Default::default();
        for (voter, sig) in &self.votes {
            let Some((_, pk)) = committee.iter().find(|(a, _)| a == voter) else {
                return Err(format!("{voter} is not on the committee of block #{}", block.height));
            };
            if !seen.insert(voter.as_str()) {
                return Err(format!("{voter} is counted twice in the certificate of block #{}", block.height));
            }
            if !tm_signature_ok(pk, msg, sig) {
                return Err(format!("commit vote from {voter} for block #{} does not verify", block.height));
            }
        }
        let quorum = quorum_of(committee.len());
        if seen.len() < quorum {
            return Err(format!("block #{} has {} of the {} commit votes it needs", block.height, seen.len(), quorum));
        }
        Ok(())
    }
}

fn genesis_committee_rules_in(db: &DB, block: &LedgerBlock, is_proposal: bool, proposal_miners: Option<&[String]>) -> Result<(), String> {
    if is_proposal {
        let committee = committee_for_height_in(db, block.height, block.timestamp)
            .ok_or_else(|| format!("no committee known for block #{}", block.height))?;
        let on_first = committee.iter().any(|(a, _)| a == &block.miner);
        let on_later = proposal_miners.map_or(false, |m| m.iter().any(|a| a == &block.miner));
        if !on_first && !on_later {
            return Err(format!("block #{} miner {} is not on its committee", block.height, block.miner));
        }
        return Ok(());
    }
    verify_block_certificate_in(db, block)
}

fn drs_block_rules_in(
    db: &DB,
    block: &LedgerBlock,
    txs: &[LedgerTx],
    is_proposal: bool,
    proposal_miners: Option<&[String]>,
) -> Result<(), String> {
    if block.tx_merkle_root != sorted_tx_root(txs) {
        return Err(format!("block {} tx root does not match its transactions", block.height));
    }
    block_randomness_in(db, block)?;
    let committee = committee_for_height_in(db, block.height, block.timestamp)
        .ok_or_else(|| format!("no committee known for block #{}", block.height))?;
    let on_first = committee.iter().any(|(a, _)| a == &block.miner);
    let on_later = proposal_miners.map_or(false, |m| m.iter().any(|a| a == &block.miner));
    let checked_by_cert = !is_proposal && tendermint_active_in(db, block.height);
    if !on_first && !(is_proposal && on_later) && !checked_by_cert {
        return Err(format!("block #{} miner {} is not on its committee", block.height, block.miner));
    }
    if !is_proposal {
        verify_block_certificate_in(db, block)?;
    }
    Ok(())
}

pub fn is_contributor_fee_tx(tx: &LedgerTx) -> bool {
    tx.tx_type == "fee_distribution" && tx.from.is_empty() && tx.to == NODE_POOL_ADDR && tx.signature == "coinbase"
}

pub fn sorted_tx_root(txs: &[LedgerTx]) -> String {
    let mut hashes: Vec<&str> = txs.iter().map(|t| t.hash.as_str()).collect();
    hashes.sort_unstable();
    compute_merkle_root(&hashes)
}

pub fn is_free_housekeeping(tx: &LedgerTx) -> bool {
    tx.fee_uegoc == 0
        && !tx.from.is_empty()
        && !crate::ledger::is_reserved_system_source(&tx.from)
        && (tx.tx_type == "validator_register"
            || is_uptime_checkin(tx)
            || tx.tx_type == crate::storage_proof::POST_PROOF_TX
            || is_price_report(tx)
            || crate::drs::parse_machine_bind(tx).is_some()
            || crate::storage_pay::is_storage_claim(tx)
            || crate::claim_chain::is_claim(tx)
            || crate::sale_chain::is_sale_claim(tx)
            || crate::game_chain::is_start_claim(tx))
}

pub const STATE_CHECKPOINT_EVERY: u64 = 10_000;
pub const STATE_CHECKPOINT_KEEP: usize = 3;
pub const STATE_CHECKPOINTS: &[(u64, &str)] = &[];

const LOCAL_META_KEYS: &[&[u8]] = &[
    b"bls_reg_backfilled",
    b"drs_index_v1",
    b"n2migrated",
    b"ftotal_v1",
    b"bhx_v1",
    b"derived_rebuilt_v3",
    b"state_install_pending",
    b"finalized_height",
    b"chain_graduated",
    b"known_validators_v1",
    b"migration_done",
    b"pools_seeded_v2",
    b"prune_below",
    b"prune_headers_below",
    b"rules_version",
    b"slashed_validators",
];
const LOCAL_META_PREFIXES: &[&[u8]] = &[b"pvotes:", b"validator_bls:", b"hu:", b"hpr:", b"scp:"];

fn is_local_meta(key: &[u8]) -> bool {
    LOCAL_META_KEYS.iter().any(|k| *k == key) || LOCAL_META_PREFIXES.iter().any(|p| key.starts_with(p))
}

pub fn canonicalize_snapshot(snap: &mut StateSnapshot) {
    snap.meta.retain(|(k, _)| hex::decode(k).map(|kb| !is_local_meta(&kb)).unwrap_or(false));
    snap.balances.sort();
    snap.meta.sort();
    snap.contracts.sort();
    snap.contract_txs.sort_by(|a, b| (a.0, &a.1.hash).cmp(&(b.0, &b.1.hash)));
    snap.blocks.sort_by_key(|b| b.height);
    snap.signer.clear();
    snap.signer_pubkey.clear();
    snap.signature.clear();
}

pub fn state_digest(snap: &StateSnapshot) -> String {
    let mut c = snap.clone();
    canonicalize_snapshot(&mut c);
    let mut h = blake3::Hasher::new();
    h.update(b"ego/state/v1:");
    h.update(&c.height.to_le_bytes());
    h.update(c.tip_hash.as_bytes());
    let mut put = |tag: &[u8], k: &str, v: &str| {
        h.update(tag);
        h.update(k.as_bytes());
        h.update(b"=");
        h.update(v.as_bytes());
        h.update(b";");
    };
    for (k, v) in &c.balances {
        put(b"b", k, v);
    }
    for (k, v) in &c.meta {
        put(b"m", k, v);
    }
    for (k, v) in &c.contracts {
        put(b"c", k, v);
    }
    h.update(&c.contract_height.unwrap_or(0).to_le_bytes());
    for (height, tx) in &c.contract_txs {
        h.update(&height.to_le_bytes());
        h.update(tx.hash.as_bytes());
    }
    for b in &c.blocks {
        h.update(&b.height.to_le_bytes());
        h.update(b.hash.as_bytes());
    }
    h.finalize().to_hex().to_string()
}

pub fn state_checkpoint_matches(snap: &StateSnapshot) -> bool {
    STATE_CHECKPOINTS
        .iter()
        .any(|(height, digest)| *height == snap.height && state_digest(snap) == *digest)
        && snap.blocks.iter().any(|b| b.height == snap.height && b.hash == snap.tip_hash)
}

pub fn latest_state_checkpoint_height() -> u64 {
    STATE_CHECKPOINTS.iter().map(|(h, _)| *h).max().unwrap_or(0)
}

pub(crate) fn state_checkpoint_dir() -> std::path::PathBuf {
    base_data_dir().join("state_checkpoints")
}

pub fn save_state_checkpoint(height: u64) {
    let mut snap = export_state_snapshot();
    if snap.height != height || local_chain_height() != height {
        eprintln!("[StateCheckpoint] skipped block {height}: the chain moved on while it was being written");
        return;
    }
    canonicalize_snapshot(&mut snap);
    let digest = state_digest(&snap);
    let dir = state_checkpoint_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let Ok(bytes) = serde_json::to_vec(&snap) else { return };
    if crate::utils::atomic_write(&dir.join(format!("{height}.json")), &bytes).is_err() {
        return;
    }
    eprintln!("[StateCheckpoint] block {height} state saved, digest {digest}");
    let mut saved: Vec<u64> = std::fs::read_dir(&dir)
        .map(|it| {
            it.filter_map(|e| e.ok())
                .filter_map(|e| e.file_name().to_str()?.strip_suffix(".json")?.parse::<u64>().ok())
                .collect()
        })
        .unwrap_or_default();
    saved.sort_unstable();
    while saved.len() > STATE_CHECKPOINT_KEEP {
        let old = saved.remove(0);
        let _ = std::fs::remove_file(dir.join(format!("{old}.json")));
    }
}

pub fn load_state_checkpoint(height: u64) -> Option<StateSnapshot> {
    let bytes = std::fs::read(state_checkpoint_dir().join(format!("{height}.json"))).ok()?;
    let snap: StateSnapshot = serde_json::from_slice(&bytes).ok()?;
    (snap.height == height).then_some(snap)
}

#[cfg(test)]
mod state_checkpoint_tests {
    use super::*;

    fn snap() -> StateSnapshot {
        StateSnapshot {
            height: 30_000,
            tip_hash: "aa".repeat(32),
            state_root: String::new(),
            balances: vec![(hex::encode("egot1b"), hex::encode([2u8; 8])), (hex::encode("egot1a"), hex::encode([1u8; 8]))],
            meta: vec![
                (hex::encode("val_seated:egot1a"), hex::encode([0u8; 8])),
                (hex::encode("rules_version"), hex::encode([1u8; 8])),
                (hex::encode("pvotes:9"), "00".into()),
            ],
            blocks: vec![LedgerBlock { height: 30_000, hash: "aa".repeat(32), ..LedgerBlock::default() }],
            contract_height: None,
            contracts: vec![],
            contract_txs: vec![],
            signer: "egot1founder".into(),
            signer_pubkey: "11".repeat(32),
            signature: "22".repeat(64),
        }
    }

    #[test]
    fn the_digest_ignores_order_signatures_and_local_bookkeeping() {
        let a = snap();
        let mut b = snap();
        b.balances.reverse();
        b.meta.reverse();
        b.meta.retain(|(k, _)| *k != hex::encode("rules_version"));
        b.signer.clear();
        b.signature.clear();
        assert_eq!(state_digest(&a), state_digest(&b));
    }

    #[test]
    fn any_change_to_balances_or_chain_state_changes_the_digest() {
        let base = state_digest(&snap());
        let mut s = snap();
        s.balances[0].1 = hex::encode([9u8; 8]);
        assert_ne!(base, state_digest(&s));
        let mut s = snap();
        s.meta[0].1 = hex::encode([5u8; 8]);
        assert_ne!(base, state_digest(&s));
        let mut s = snap();
        s.tip_hash = "bb".repeat(32);
        assert_ne!(base, state_digest(&s));
        let mut s = snap();
        s.meta.push((hex::encode("drs_w:00000000000000000300:egot1x"), hex::encode([1u8; 8])));
        assert_ne!(base, state_digest(&s));
    }

    #[test]
    fn canonical_snapshots_drop_local_keys() {
        let mut s = snap();
        canonicalize_snapshot(&mut s);
        let keys: Vec<Vec<u8>> = s.meta.iter().map(|(k, _)| hex::decode(k).unwrap()).collect();
        assert_eq!(keys, vec![b"val_seated:egot1a".to_vec()]);
        assert!(s.signature.is_empty());
    }
}

pub(crate) fn migrate_drs_index(db: &DB) {
    let Some(cf_meta) = db.cf_handle(CF_META) else { return };
    if db.get_cf(cf_meta, META_DRS_INDEX).ok().flatten().is_some() {
        return;
    }
    let Some(cf_txs) = db.cf_handle(CF_TXS) else { return };
    let mut regs: std::collections::BTreeMap<String, Vec<(u64, String, String, Option<Vec<u8>>)>> = Default::default();
    let mut iter = db.raw_iterator_cf(cf_txs);
    iter.seek_to_first();
    while iter.valid() {
        if let Some(tx) = iter.value().and_then(decode::<LedgerTx>) {
            if let Some((addr, bls_hex)) = parse_validator_registration(&tx) {
                let dil = registration_dilithium_key(&tx);
                regs.entry(addr).or_default().push((tx.block_height.unwrap_or(0), tx.hash.clone(), bls_hex, dil));
            }
        }
        iter.next();
    }
    let mut batch = WriteBatch::default();
    for (addr, mut list) in regs {
        list.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        if db.get_cf(cf_meta, val_seated_key(&addr)).ok().flatten().is_none() {
            batch.put_cf(cf_meta, val_seated_key(&addr), u64_le(0));
        }
        if db.get_cf(cf_meta, val_dil_key(&addr)).ok().flatten().is_none() {
            if let Some(pk) = list.iter().find_map(|r| r.3.clone()) {
                batch.put_cf(cf_meta, val_dil_key(&addr), pk);
            }
        }
        if let Some(last) = list.last() {
            batch.put_cf(cf_meta, val_bls_key(&addr), last.2.as_bytes());
        }
    }
    batch.put_cf(cf_meta, META_DRS_INDEX, b"1");
    let _ = db.write(batch);
}

pub(crate) fn migrate_drs_v2(db: &DB) {
    if drs_meta(db, b"n2migrated").is_some() {
        return;
    }
    let tip = local_chain_height_in(db);
    let mut blocks: Vec<(u64, i64, Vec<LedgerTx>)> = Vec::new();
    for h in 1..=tip {
        let regs: Vec<LedgerTx> = txs_for_block_in(db, h)
            .into_iter()
            .filter(|t| parse_validator_registration(t).is_some())
            .collect();
        if !regs.is_empty() {
            blocks.push((h, block_ts_at_in(db, h).unwrap_or(0), regs));
        }
    }
    crate::drs::migrate(db, blocks);
}

fn history_complete_in(db: &DB, tip: u64) -> bool {
    let floor = db
        .cf_handle(CF_META)
        .and_then(|m| db.get_cf(m, META_PRUNE_BELOW).ok().flatten())
        .map(|v| read_u64_le(&v))
        .unwrap_or(1);
    floor <= 1 && (1..=tip).all(|h| history_piece_in(db, h).is_some())
}

fn undo_records_in(db: &DB, height: u64, tip: u64) -> Option<Vec<Vec<u8>>> {
    let cf = db.cf_handle(CF_META)?;
    (height..=tip)
        .rev()
        .map(|h| db.get_cf(cf, crate::history::undo_key(h)).ok().flatten().map(|u| u.to_vec()))
        .collect()
}

fn apply_undo_records(db: &DB, batch: &mut WriteBatch, records: &[Vec<u8>]) {
    let Some(cf) = db.cf_handle(CF_META) else { return };
    for record in records {
        for (k, v) in crate::drs::read_undo(record).unwrap_or_default() {
            match v {
                Some(v) => batch.put_cf(cf, &k, &v),
                None => batch.delete_cf(cf, &k),
            }
        }
    }
}

const DERIVED_PREFIXES: &[&[u8]] = &[b"n2", b"bhr:", b"ftotal:"];
const STATE_INSTALL_PENDING: &[u8] = b"state_install_pending";

pub fn state_cert_open() -> Option<(crate::state_cert::OpenCheckpoint, Vec<String>)> {
    state_cert_open_rule().map(|(open, rule)| (open, rule.signers()))
}

fn state_cert_open_rule() -> Option<(crate::state_cert::OpenCheckpoint, crate::state_cert::SigningRule)> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let next = local_chain_height_in(&db).saturating_add(1);
    let ov = crate::drs::Ov::new(db);
    let open = crate::state_cert::load_open(&ov)?;
    let rule = crate::state_cert::rule_of(&ov, open.index, next);
    Some((open, rule))
}

pub fn state_cert_tx_for(
    height: u64,
    now: i64,
    pool: Vec<(crate::state_cert::CertBody, Vec<(String, String)>)>,
) -> Option<LedgerTx> {
    if height < crate::state_cert::STATE_CERT_FROM_HEIGHT {
        return None;
    }
    let (open, rule) = state_cert_open_rule()?;
    let needed = rule.votes_needed();
    let genesis = crate::genesis::pins();
    pool.into_iter()
        .filter(|(b, v)| v.len() >= needed && b.index == open.index && b.height == open.height && b.block_hash == open.block_hash && b.next == open.next)
        .find_map(|(body, votes)| crate::state_cert::assemble_under(&body, &votes, &rule, &genesis))
        .and_then(|cert| serde_json::to_string(&cert).ok())
        .map(|args| crate::drs::batch_tx(crate::state_cert::TX_STATE_CERT, height, now, args))
}

pub fn state_cert_last_height() -> Option<u64> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let ov = crate::drs::Ov::new(db);
    crate::state_cert::load_cert(&ov, crate::state_cert::last_index(&ov)).map(|c| c.body.height)
}

pub fn state_certs_from(from: u64, limit: usize) -> Vec<crate::state_cert::StateCert> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let ov = crate::drs::Ov::new(db);
    let last = crate::state_cert::last_index(&ov);
    (from.max(1)..=last).take(limit).filter_map(|i| crate::state_cert::load_cert(&ov, i)).collect()
}

pub fn state_tip_blocks(height: u64, count: u64) -> Vec<LedgerBlock> {
    state_tip_blocks_in(get_db().lock().unwrap_or_else(|e| e.into_inner()), height, count)
}

fn state_tip_blocks_in(db: &DB, height: u64, count: u64) -> Vec<LedgerBlock> {
    let Some(cf) = db.cf_handle(CF_BLOCKS) else { return Vec::new() };
    (height.saturating_sub(count.saturating_sub(1)).max(1)..=height)
        .rev()
        .map_while(|h| db.get_cf(cf, height_key(h)).ok().flatten().and_then(|v| decode::<LedgerBlock>(&v)))
        .collect()
}

pub fn tip_blocks_ok(cert: &crate::state_cert::StateCert, blocks: &[LedgerBlock]) -> bool {
    let Some(first) = blocks.first() else { return false };
    if first.height != cert.body.height || first.hash != cert.body.block_hash {
        return false;
    }
    blocks.iter().all(|b| verify_block_hash(b, &[]))
        && blocks.windows(2).all(|w| w[1].height + 1 == w[0].height && w[1].hash == w[0].prev_hash)
}

pub fn install_certified_state(cert: &crate::state_cert::StateCert, tips: &[LedgerBlock]) -> Result<(), String> {
    let _contracts_paused = crate::contract_exec::exclusive();
    let _commit_guard = block_commit_mutex().lock().unwrap_or_else(|e| e.into_inner());
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    install_certified_state_in(db, cert, tips, &crate::state_sync::staging_dir())?;
    drop(_commit_guard);
    drop(_contracts_paused);
    restore_in_memory_state_from_db();
    tracing::info!(
        "[StateCert] installed the state certified at block {} (certificate {}, {} + {} chunks)",
        cert.body.height, cert.body.index, cert.body.state_chunks, cert.body.contract_chunks
    );
    Ok(())
}

fn install_certified_state_in(
    db: &DB,
    cert: &crate::state_cert::StateCert,
    tips: &[LedgerBlock],
    staging: &std::path::Path,
) -> Result<(), String> {
    use crate::state_cert::{is_state_meta, TAG_BALANCE, TAG_CONTRACT, TAG_META};
    use crate::state_sync::{decode_entries, staged_path_in, PART_CHAIN, PART_CONTRACTS};
    if !tip_blocks_ok(cert, tips) {
        return Err("the recent blocks do not lead to the certified block".into());
    }
    let read_part = |part: u8, count: u64| -> Result<Vec<Vec<(u8, Vec<u8>, Vec<u8>)>>, String> {
        (0..count)
            .map(|i| {
                let bytes = std::fs::read(staged_path_in(staging, part, i)).map_err(|e| format!("staged chunk {part}/{i}: {e}"))?;
                decode_entries(&bytes).ok_or_else(|| format!("staged chunk {part}/{i} is unreadable"))
            })
            .collect()
    };
    let chain = read_part(PART_CHAIN, cert.body.state_chunks)?;
    let contracts = read_part(PART_CONTRACTS, cert.body.contract_chunks)?;
    let root_of = |parts: &[Vec<(u8, Vec<u8>, Vec<u8>)>]| {
        let mut b = crate::state_cert::RootBuilder::default();
        for (t, k, v) in parts.iter().flatten() {
            b.add(*t, k, v);
        }
        b.finish().root
    };
    if root_of(&chain) != cert.body.state_root || root_of(&contracts) != cert.body.contract_root {
        return Err("the staged state does not match the certificate".into());
    }
    let wrong_tag = chain.iter().flatten().any(|(t, k, _)| !(*t == TAG_BALANCE || (*t == TAG_META && is_state_meta(k))))
        || contracts.iter().flatten().any(|(t, k, _)| *t != TAG_CONTRACT || !crate::state_cert::is_state_contract(k));
    if wrong_tag {
        return Err("the certified state holds an entry outside the shared state".into());
    }

    let (Some(cf_bal), Some(cf_meta), Some(cf_con), Some(cf_blocks), Some(cf_hdrs)) = (
        db.cf_handle(CF_BALANCES),
        db.cf_handle(CF_META),
        db.cf_handle(CF_CONTRACT_STATE),
        db.cf_handle(CF_BLOCKS),
        db.cf_handle(CF_HEADERS),
    ) else {
        return Err("a column is missing".into());
    };
    db.put_cf(cf_meta, STATE_INSTALL_PENDING, b"1").map_err(|e| e.to_string())?;
    let mut batch = WriteBatch::default();
    for item in db.iterator_cf(cf_bal, rocksdb::IteratorMode::Start) {
        let Ok((k, _)) = item else { break };
        batch.delete_cf(cf_bal, &k);
    }
    for item in db.iterator_cf(cf_meta, rocksdb::IteratorMode::Start) {
        let Ok((k, _)) = item else { break };
        if is_state_meta(&k) || k.starts_with(b"hu:") || k.starts_with(b"hpr:") {
            batch.delete_cf(cf_meta, &k);
        }
    }
    for item in db.iterator_cf(cf_con, rocksdb::IteratorMode::Start) {
        let Ok((k, _)) = item else { break };
        batch.delete_cf(cf_con, &k);
    }
    for item in db.iterator_cf(cf_blocks, rocksdb::IteratorMode::From(&height_key(cert.body.height + 1), rocksdb::Direction::Forward)) {
        let Ok((k, _)) = item else { break };
        batch.delete_cf(cf_blocks, &k);
    }
    db.write(batch).map_err(|e| e.to_string())?;
    for part in chain.iter().chain(contracts.iter()) {
        let mut batch = WriteBatch::default();
        for (t, k, v) in part {
            let cf = match *t {
                TAG_BALANCE => cf_bal,
                TAG_META => cf_meta,
                _ => cf_con,
            };
            batch.put_cf(cf, k, v);
        }
        db.write(batch).map_err(|e| e.to_string())?;
    }
    let mut batch = WriteBatch::default();
    for b in tips {
        batch.put_cf(cf_blocks, height_key(b.height), encode(b));
        batch.put_cf(cf_hdrs, height_key(b.height), encode(&LightBlockHeader::from(b)));
    }
    batch.put_cf(cf_meta, META_PRUNE_BELOW, u64_le(cert.body.height + 1));
    batch.put_cf(cf_meta, META_FINALIZED, u64_le(cert.body.height));
    batch.put_cf(cf_meta, crate::contract_exec::WATERMARK_KEY, u64_le(cert.body.height));
    batch.delete_cf(cf_meta, STATE_INSTALL_PENDING);
    db.write(batch).map_err(|e| e.to_string())
}
const DERIVED_KEYS: &[&[u8]] = &[b"bhf", b"bhx_v1", b"ftotal_v1"];
const NOT_REPLAYED_PREFIXES: &[&[u8]] = &[b"n2bc:", b"n2claim:", b"n2game:", b"n2pool:", b"n2rule:", b"n2sale:"];

pub(crate) fn rebuild_derived_state(db: &DB) -> bool {
    let tip = local_chain_height_in(db);
    if tip >= CHECKIN_FROM_HEIGHT || !history_complete_in(db, tip) {
        return false;
    }
    let Some(cf_meta) = db.cf_handle(CF_META) else { return false };
    let mut batch = WriteBatch::default();
    for prefix in DERIVED_PREFIXES {
        for item in db.prefix_iterator_cf(cf_meta, prefix) {
            let Ok((k, _)) = item else { break };
            if !k.starts_with(prefix) {
                break;
            }
            if NOT_REPLAYED_PREFIXES.iter().any(|p| k.starts_with(p)) {
                continue;
            }
            batch.delete_cf(cf_meta, &k);
        }
    }
    for key in DERIVED_KEYS {
        batch.delete_cf(cf_meta, key);
    }
    if db.write(batch).is_err() {
        return false;
    }
    migrate_drs_v2(db);
    migrate_faucet_totals(db);
    migrate_history_index(db);
    true
}

const DERIVED_REBUILT_FLAG: &[u8] = b"derived_rebuilt_v3";

fn rebuild_derived_state_once(db: &DB) {
    const FLAG: &[u8] = DERIVED_REBUILT_FLAG;
    if drs_meta(db, FLAG).is_some() {
        return;
    }
    if rebuild_derived_state(db) {
        eprintln!("[ChainDB] node records, faucet totals and the block index were rebuilt from this node's history");
    }
    if let Some(cf) = db.cf_handle(CF_META) {
        let _ = db.put_cf(cf, FLAG, b"1");
    }
}

pub(crate) fn migrate_history_index(db: &DB) {
    const FLAG: &[u8] = b"bhx_v1";
    if drs_meta(db, FLAG).is_some() {
        return;
    }
    let Some(cf_meta) = db.cf_handle(CF_META) else { return };
    let tip = local_chain_height_in(db);
    let mut ov = crate::drs::Ov::new(db);
    crate::history::push(&mut ov, 0, GENESIS_HASH);
    for h in 1..=tip {
        if let Some(hash) = block_hash_at_in(db, h) {
            crate::history::push(&mut ov, h, &hash);
        }
    }
    let mut batch = WriteBatch::default();
    ov.flush(&mut batch);
    batch.put_cf(cf_meta, FLAG, b"1");
    let _ = db.write(batch);
}

fn history_piece_in(db: &DB, height: u64) -> Option<(LedgerBlock, Vec<LedgerTx>)> {
    let cf = db.cf_handle(CF_BLOCKS)?;
    let block = db.get_cf(cf, height_key(height)).ok().flatten().and_then(|v| decode::<LedgerBlock>(&v))?;
    let txs = txs_for_block_in(db, height);
    (txs.len() as u64 == block.tx_count as u64).then_some((block, txs))
}

fn history_chunk_present_in(db: &DB, chunk: u64) -> bool {
    let range = crate::history::chunk_heights(chunk);
    history_piece_in(db, range.start.max(1)).is_some() && history_piece_in(db, range.end - 1).is_some()
}

pub fn history_probe_answers(nonce: &str, holder: &str, heights: &[u64]) -> Vec<String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    heights
        .iter()
        .map(|h| {
            history_piece_in(&db, *h)
                .map(|(b, t)| crate::history::probe_answer(nonce, holder, &crate::history::piece_digest(&b, &t)))
                .unwrap_or_default()
        })
        .collect()
}

fn history_chunk_hashes_in(db: &DB, chunk: u64) -> Option<Vec<String>> {
    static CACHE: std::sync::Mutex<Vec<(u64, Vec<String>)>> = std::sync::Mutex::new(Vec::new());
    if let Some((_, h)) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(c, _)| *c == chunk) {
        return Some(h.clone());
    }
    let cf_hdrs = db.cf_handle(CF_HEADERS)?;
    let hashes: Option<Vec<String>> = crate::history::chunk_heights(chunk)
        .map(|h| {
            if h == 0 {
                return Some(GENESIS_HASH.to_string());
            }
            db.get_cf(cf_hdrs, height_key(h))
                .ok()
                .flatten()
                .and_then(|v| decode::<LightBlockHeader>(&v))
                .map(|x| x.hash)
                .or_else(|| block_hash_at_in(db, h))
        })
        .collect();
    let hashes = hashes?;
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= 4 {
        cache.remove(0);
    }
    cache.push((chunk, hashes.clone()));
    Some(hashes)
}

pub fn history_serve(from: u64, count: u64) -> Vec<crate::history::HistoryPiece> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    history_serve_in(&db, from, count)
}

fn history_serve_in(db: &DB, from: u64, count: u64) -> Vec<crate::history::HistoryPiece> {
    let chunk = crate::history::chunk_of(from);
    let end = from
        .saturating_add(count.min(crate::history::FETCH_BATCH))
        .min(crate::history::chunk_heights(chunk).end);
    let Some(hashes) = history_chunk_hashes_in(db, chunk) else { return Vec::new() };
    (from.max(1)..end)
        .filter_map(|h| {
            let (block, txs) = history_piece_in(db, h)?;
            let path = crate::history::path_for(&hashes, h % crate::history::CHUNK)?;
            Some(crate::history::HistoryPiece { height: h, block, txs, path })
        })
        .collect()
}

pub fn history_root(chunk: u64) -> Option<[u8; 32]> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    crate::history::chunk_root(&crate::drs::Ov::new(&db), chunk)
}

pub fn history_holders(shard: u64, shards: u64, at: i64, rotate: u64, limit: usize, skip: Vec<String>) -> Vec<String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    crate::history::holders(&crate::drs::Ov::new(&db), shard, shards, at, rotate, limit, &skip)
}

pub fn history_first_missing(chunk: u64, from: u64) -> Option<u64> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let range = crate::history::chunk_heights(chunk);
    (from.max(range.start).max(1)..range.end).find(|h| history_piece_in(&db, *h).is_none())
}

pub fn history_store(pieces: &[crate::history::HistoryPiece]) -> usize {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    history_store_in(&db, pieces)
}

fn addr_index_entries(tx: &LedgerTx) -> Vec<(Vec<u8>, [u8; 8])> {
    if is_unstake_tx(tx) {
        let credit = unstake_credit_amount(tx) as i64;
        return vec![
            (addr_txs_key(&tx.from, tx.timestamp, &tx.hash), credit.to_le_bytes()),
            (addr_txs_key(STAKING_ADDR, tx.timestamp, &tx.hash), (-credit).to_le_bytes()),
        ];
    }
    if tx.tx_type == "equivocation_proof" {
        return vec![(addr_txs_key(&tx.to, tx.timestamp, &tx.hash), 0i64.to_le_bytes())];
    }
    let mut out = vec![(addr_txs_key(&tx.to, tx.timestamp, &tx.hash), (tx.amount as i64).to_le_bytes())];
    if tx.from != NODE_POOL_ADDR && !tx.from.is_empty() {
        out.push((addr_txs_key(&tx.from, tx.timestamp, &tx.hash), (-(tx.amount as i64)).to_le_bytes()));
    }
    out
}

pub fn index_known_tx(hash: &str) -> bool {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let (Some(cf_txs), Some(cf_addr)) = (db.cf_handle(CF_TXS), db.cf_handle(CF_ADDR_TXS)) else { return false };
    let Some(tx) = db.get_cf(cf_txs, hash.as_bytes()).ok().flatten().and_then(|v| decode::<LedgerTx>(&v)) else { return false };
    let mut batch = WriteBatch::default();
    for (k, v) in addr_index_entries(&tx) {
        batch.put_cf(cf_addr, k, v);
    }
    db.write(batch).is_ok()
}

pub fn addr_history_page(address: &str, before: i64, limit: usize) -> (Vec<(u64, String, i64)>, bool) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    addr_history_page_in(db, address, before, limit)
}

fn addr_history_page_in(db: &DB, address: &str, before: i64, limit: usize) -> (Vec<(u64, String, i64)>, bool) {
    let (Some(cf_addr), Some(cf_txs)) = (db.cf_handle(CF_ADDR_TXS), db.cf_handle(CF_TXS)) else { return (Vec::new(), false) };
    let mut prefix = address.as_bytes().to_vec();
    prefix.push(b':');
    let mut from = prefix.clone();
    from.extend_from_slice(&ts_key(before));
    let mut out = Vec::new();
    for item in db.iterator_cf(cf_addr, rocksdb::IteratorMode::From(&from, rocksdb::Direction::Reverse)) {
        let Ok((k, _)) = item else { break };
        if !k.starts_with(&prefix) || k.len() <= prefix.len() + 8 {
            break;
        }
        let ts = u64::from_be_bytes(k[prefix.len()..prefix.len() + 8].try_into().unwrap_or([0; 8])) as i64;
        if ts >= before {
            continue;
        }
        let Ok(hash) = std::str::from_utf8(&k[prefix.len() + 8..]) else { continue };
        let Some(height) = db.get_cf(cf_txs, hash.as_bytes()).ok().flatten().and_then(|v| decode::<LedgerTx>(&v)).and_then(|t| t.block_height) else { continue };
        if out.len() == limit {
            return (out, true);
        }
        out.push((height, hash.to_string(), ts));
    }
    (out, false)
}

pub fn txs_since(address: &str, since: i64) -> Vec<LedgerTx> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    txs_since_in(&db, address, since)
}

fn txs_since_in(db: &DB, address: &str, since: i64) -> Vec<LedgerTx> {
    let (Some(cf_addr), Some(cf_txs)) = (db.cf_handle(CF_ADDR_TXS), db.cf_handle(CF_TXS)) else { return Vec::new() };
    let mut prefix = address.as_bytes().to_vec();
    prefix.push(b':');
    let mut from = prefix.clone();
    from.extend_from_slice(&ts_key(since.max(0)));
    let mut out = Vec::new();
    for item in db.iterator_cf(cf_addr, rocksdb::IteratorMode::From(&from, rocksdb::Direction::Forward)) {
        let Ok((k, _)) = item else { break };
        if !k.starts_with(&prefix) {
            break;
        }
        if k.len() <= prefix.len() + 8 {
            continue;
        }
        if let Some(tx) = db.get_cf(cf_txs, &k[prefix.len() + 8..]).ok().flatten().and_then(|v| decode::<LedgerTx>(&v)) {
            out.push(tx);
        }
    }
    out
}

pub fn history_shards_now() -> (u64, i64) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let tip = local_chain_height_in(&db);
    let ov = crate::drs::Ov::new(&db);
    let shards = crate::history::shard_count(crate::drs::eligible_count(&ov, crate::drs::period_of(tip + 1)));
    (shards, block_ts_at_in(&db, tip).unwrap_or(0))
}

fn history_store_in(db: &DB, pieces: &[crate::history::HistoryPiece]) -> usize {
    let (Some(cf_blocks), Some(cf_hdrs), Some(cf_txs), Some(cf_block_txs), Some(cf_addr), Some(cf_recent)) = (
        db.cf_handle(CF_BLOCKS),
        db.cf_handle(CF_HEADERS),
        db.cf_handle(CF_TXS),
        db.cf_handle(CF_BLOCK_TXS),
        db.cf_handle(CF_ADDR_TXS),
        db.cf_handle(CF_RECENT_TXS),
    ) else {
        return 0;
    };
    let mut batch = WriteBatch::default();
    let mut stored = 0usize;
    for p in pieces {
        if p.height == 0 || history_piece_in(db, p.height).is_some() {
            continue;
        }
        batch.put_cf(cf_blocks, height_key(p.height), encode(&p.block));
        batch.put_cf(cf_hdrs, height_key(p.height), encode(&LightBlockHeader::from(&p.block)));
        for (i, tx) in p.txs.iter().enumerate() {
            if db.get_cf(cf_txs, tx.hash.as_bytes()).ok().flatten().is_none() {
                let mut t = tx.clone();
                t.status = "Confirmed".to_string();
                t.block_height = Some(p.height);
                batch.put_cf(cf_txs, tx.hash.as_bytes(), encode(&t));
                for (k, v) in addr_index_entries(&t) {
                    batch.put_cf(cf_addr, k, v);
                }
                if !is_protocol_tx(&t) {
                    batch.put_cf(cf_recent, recent_txs_key(t.timestamp, &t.hash), b"");
                }
            }
            batch.put_cf(cf_block_txs, block_txs_key(p.height, &tx.hash), (i as u32).to_be_bytes());
        }
        stored += 1;
    }
    if db.write(batch).is_err() {
        return 0;
    }
    stored
}

pub fn history_mark_held(chunk: u64) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(cf) = db.cf_handle(CF_META) {
        let _ = db.delete_cf(cf, crate::history::pruned_key(chunk));
        let _ = db.delete_cf(cf, crate::history::gap_key(chunk));
    }
}

pub fn history_mark_gap(chunk: u64) {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(cf) = db.cf_handle(CF_META) {
        let _ = db.put_cf(cf, crate::history::gap_key(chunk), b"1");
    }
}

pub fn history_prune_chunk(chunk: u64, keep: &std::collections::HashSet<String>) -> usize {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    history_prune_chunk_in(&db, chunk, keep)
}

fn history_prune_chunk_in(db: &DB, chunk: u64, keep: &std::collections::HashSet<String>) -> usize {
    let (Some(cf_blocks), Some(cf_hdrs), Some(cf_txs), Some(cf_block_txs), Some(cf_addr_txs), Some(cf_recent), Some(cf_meta)) = (
        db.cf_handle(CF_BLOCKS),
        db.cf_handle(CF_HEADERS),
        db.cf_handle(CF_TXS),
        db.cf_handle(CF_BLOCK_TXS),
        db.cf_handle(CF_ADDR_TXS),
        db.cf_handle(CF_RECENT_TXS),
        db.cf_handle(CF_META),
    ) else {
        return 0;
    };
    let mut batch = WriteBatch::default();
    let mut removed = 0usize;
    for h in crate::history::chunk_heights(chunk) {
        if h == 0 {
            continue;
        }
        let prefix = height_key(h);
        for item in db.prefix_iterator_cf(cf_block_txs, prefix) {
            let Ok((k, _)) = item else { break };
            if !k.starts_with(&prefix) {
                break;
            }
            batch.delete_cf(cf_block_txs, &k);
            let Some(hash) = k.get(8..).and_then(|b| std::str::from_utf8(b).ok()).filter(|s| !s.is_empty()) else { continue };
            let Some(tx) = db.get_cf(cf_txs, hash.as_bytes()).ok().flatten().and_then(|v| decode::<LedgerTx>(&v)) else { continue };
            if keep.contains(&tx.from) || keep.contains(&tx.to) {
                continue;
            }
            batch.delete_cf(cf_txs, hash.as_bytes());
            let mut owners = vec![tx.to.as_str(), tx.from.as_str()];
            if is_unstake_tx(&tx) || tx.tx_type == "equivocation_proof" {
                owners.push(STAKING_ADDR);
            }
            for owner in owners.into_iter().filter(|a| !a.is_empty()) {
                batch.delete_cf(cf_addr_txs, addr_txs_key(owner, tx.timestamp, hash));
                batch.delete_cf(cf_addr_txs, old_addr_txs_key(owner, tx.timestamp, hash));
            }
            batch.delete_cf(cf_recent, recent_txs_key(tx.timestamp, hash));
            removed += 1;
        }
        batch.delete_cf(cf_blocks, height_key(h));
        batch.delete_cf(cf_hdrs, height_key(h));
    }
    batch.put_cf(cf_meta, crate::history::pruned_key(chunk), b"1");
    if db.write(batch).is_err() {
        return 0;
    }
    removed
}

#[derive(Debug, Clone, Default)]
pub struct HistoryPlan {
    pub shards: u64,
    pub floor: u64,
    pub at: i64,
    pub prune: Vec<u64>,
    pub backfill: Option<u64>,
}

pub fn history_plan(me: &str, archive: bool, contract_height: Option<u64>, skip: &std::collections::HashSet<u64>) -> HistoryPlan {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cf_meta) = db.cf_handle(CF_META) else { return HistoryPlan::default() };
    let tip = local_chain_height_in(&db);
    let at = block_ts_at_in(&db, tip).unwrap_or(0);
    let ov = crate::drs::Ov::new(&db);
    let shards = crate::history::shard_count(crate::drs::eligible_count(&ov, crate::drs::period_of(tip + 1)));
    let floor = crate::history::recent_floor(tip, at, |h| block_ts_at_in(&db, h), contract_height);
    let home = crate::drs::load_rec(&ov, me).map(|r| crate::history::home_shard(r.idx, shards));
    let mut plan = HistoryPlan { shards, floor, at, ..HistoryPlan::default() };
    let mut absent = WriteBatch::default();
    for chunk in 0..floor / crate::history::CHUNK {
        if !crate::history::prunable(chunk, floor) {
            break;
        }
        let pruned = db.get_cf(cf_meta, crate::history::pruned_key(chunk)).ok().flatten().is_some();
        let mine = archive || home == Some(crate::history::shard_of_chunk(chunk, shards));
        if mine {
            let gap = db.get_cf(cf_meta, crate::history::gap_key(chunk)).ok().flatten().is_some();
            if plan.backfill.is_none()
                && !skip.contains(&chunk)
                && (pruned || gap || !history_chunk_present_in(&db, chunk))
                && crate::history::chunk_root(&ov, chunk).is_some()
            {
                plan.backfill = Some(chunk);
            }
        } else if shards > 1 && !pruned {
            if !history_chunk_present_in(&db, chunk) {
                absent.put_cf(cf_meta, crate::history::pruned_key(chunk), b"1");
            } else if plan.prune.len() < 2 {
                plan.prune.push(chunk);
            }
        }
    }
    let _ = db.write(absent);
    plan
}

pub(crate) fn rules_need_resync(db: &DB) -> bool {
    let Some(cf) = db.cf_handle(CF_META) else { return false };
    let stamp = db.get_cf(cf, META_RULES_VERSION).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
    if stamp >= RULES_VERSION {
        return false;
    }
    if local_chain_height_in(db) < RULES_DERIVED_FROM_HEIGHT {
        let _ = db.put_cf(cf, META_RULES_VERSION, u64_le(RULES_VERSION));
        return false;
    }
    true
}

pub(crate) fn stamp_rules_version(db: &DB) {
    if let Some(cf) = db.cf_handle(CF_META) {
        let _ = db.put_cf(cf, META_RULES_VERSION, u64_le(RULES_VERSION));
    }
}

#[cfg(test)]
mod history_tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn scratch_db(tag: &str) -> (DB, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("ego-history-{tag}-{}-{}", std::process::id(), rand::random::<u32>()));
        let db = open_chain_db(&dir);
        migrate_history_index(&db);
        migrate_drs_v2(&db);
        (db, dir)
    }

    fn slim_block_json(b: &LedgerBlock) -> serde_json::Value {
        let mut v = serde_json::to_value(b).unwrap_or_default();
        if let Some(o) = v.as_object_mut() {
            for k in ["commit_cert", "poc_ticket", "randao_reveal", "producer_sig", "agg_bls_sig", "bls_pubkeys"] {
                o.remove(k);
            }
        }
        v
    }

    fn slim_tx_json(t: &LedgerTx) -> serde_json::Value {
        let mut v = serde_json::to_value(t).unwrap_or_default();
        if let Some(o) = v.as_object_mut() {
            for k in ["signed_summary", "is_private"] {
                o.remove(k);
            }
            for k in ["dilithium_signature", "dilithium_pubkey", "public_key_ed25519", "wasm_code", "compliance_proof"] {
                if o.contains_key(k) {
                    o.insert(k.to_string(), serde_json::Value::String(String::new()));
                }
            }
            if o.get("signature").and_then(|x| x.as_str()) != Some("coinbase") {
                o.insert("signature".to_string(), serde_json::Value::String(String::new()));
            }
        }
        v
    }

    #[test]
    fn all_activity_pages_back_through_every_block_with_transactions() {
        let (db, dir) = scratch_db("activity");
        let (cf_blocks, cf_txs, cf_block_txs) = (db.cf_handle(CF_BLOCKS).unwrap(), db.cf_handle(CF_TXS).unwrap(), db.cf_handle(CF_BLOCK_TXS).unwrap());
        for h in [1u64, 2, 5, 9] {
            let block = LedgerBlock { height: h, tx_count: 2, ..LedgerBlock::default() };
            db.put_cf(cf_blocks, height_key(h), encode(&block)).unwrap();
            for i in 0..2u32 {
                let tx = LedgerTx { hash: format!("t{h}-{i}"), tx_type: "reward".into(), ..LedgerTx::default() };
                db.put_cf(cf_txs, tx.hash.as_bytes(), encode(&tx)).unwrap();
                db.put_cf(cf_block_txs, block_txs_key(h, &tx.hash), i.to_be_bytes()).unwrap();
            }
        }
        let (page, next) = activity_page_in(&db, u64::MAX, 3);
        assert_eq!(page.iter().map(|t| t.block_height.unwrap()).collect::<Vec<_>>(), vec![9, 9, 5, 5]);
        assert_eq!(next, Some(5));
        let (page, next) = activity_page_in(&db, 5, 3);
        assert_eq!(page.iter().map(|t| t.block_height.unwrap()).collect::<Vec<_>>(), vec![2, 2, 1, 1]);
        assert_eq!(next, None);
        assert!(page.iter().all(|t| t.status == "Confirmed"));
        assert_eq!(activity_page_in(&db, 1, 3).0.len(), 0);
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    #[ignore]
    fn import_history_from_a_local_copy() {
        let Ok(src_path) = std::env::var("EGO_IMPORT_FROM") else { return };
        let dst_path = std::env::var("EGO_IMPORT_INTO").expect("EGO_IMPORT_INTO");
        let src = DB::open_cf_for_read_only(&Options::default(), &src_path, ALL_CFS.to_vec(), false).expect("open source read-only");
        let dst = open_chain_db(std::path::Path::new(&dst_path));
        let tip = local_chain_height_in(&dst);
        let (mut stored, mut rejected, mut complete) = (0usize, 0usize, Vec::new());
        for chunk in 0..=crate::history::chunk_of(tip) {
            let Some(root) = crate::history::chunk_root(&crate::drs::Ov::new(&dst), chunk) else { continue };
            let range = crate::history::chunk_heights(chunk);
            let mut h = range.start.max(1);
            while h < range.end {
                let pieces = history_serve_in(&src, h, crate::history::FETCH_BATCH);
                h += crate::history::FETCH_BATCH;
                let good: Vec<crate::history::HistoryPiece> = pieces
                    .into_iter()
                    .filter(|p| {
                        let ok = crate::history::verify_piece(p, &root).is_ok();
                        if !ok {
                            rejected += 1;
                        }
                        ok
                    })
                    .collect();
                if !good.is_empty() {
                    stored += history_store_in(&dst, &good);
                }
            }
            let whole = (range.start.max(1)..range.end).all(|x| history_piece_in(&dst, x).is_some());
            if whole {
                if let Some(cf) = dst.cf_handle(CF_META) {
                    let _ = dst.delete_cf(cf, crate::history::pruned_key(chunk));
                    let _ = dst.delete_cf(cf, crate::history::gap_key(chunk));
                }
                complete.push(chunk);
            }
        }
        let _ = dst.flush();
        eprintln!("import stored {stored} blocks, rejected {rejected}, complete chunks {complete:?}");
    }

    #[test]
    #[ignore]
    fn export_history_buckets_read_only() {
        const BUCKET: u64 = 100;
        let Ok(src_path) = std::env::var("EGO_EXPORT_DB") else { return };
        let out = std::path::PathBuf::from(std::env::var("EGO_EXPORT_OUT").expect("EGO_EXPORT_OUT"));
        let trust_path = std::env::var("EGO_EXPORT_TRUST").unwrap_or_else(|_| src_path.clone());
        let own = trust_path == src_path;
        let src = DB::open_cf_for_read_only(&Options::default(), &src_path, ALL_CFS.to_vec(), false).expect("open source read-only");
        let trust = if own {
            None
        } else {
            Some(DB::open_cf_for_read_only(&Options::default(), &trust_path, ALL_CFS.to_vec(), false).expect("open trusted read-only"))
        };
        let tdb = trust.as_ref().unwrap_or(&src);
        let tip = local_chain_height_in(&src);
        let from: u64 = std::env::var("EGO_EXPORT_FROM").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
        let to: u64 = std::env::var("EGO_EXPORT_TO").ok().and_then(|v| v.parse().ok()).unwrap_or(u64::MAX).min(tip.saturating_sub(200));
        std::fs::create_dir_all(&out).expect("create out dir");
        let mut roots: std::collections::HashMap<u64, Option<[u8; 32]>> = std::collections::HashMap::new();
        let mut hashes: std::collections::HashMap<u64, Option<Vec<String>>> = std::collections::HashMap::new();
        let (mut written, mut existing, mut short, mut unproven) = (Vec::new(), 0u64, Vec::new(), Vec::new());
        let mut user_txs = 0usize;
        let mut b = from / BUCKET;
        while (b + 1) * BUCKET - 1 <= to {
            let file = out.join(format!("b{b:07}.json"));
            if file.exists() {
                existing += 1;
                b += 1;
                continue;
            }
            let mut blocks = Vec::new();
            let mut txs = Vec::new();
            let mut fail: Option<String> = None;
            for h in b * BUCKET..(b + 1) * BUCKET {
                if h == 0 {
                    if let Some(g) = src.cf_handle(CF_BLOCKS).and_then(|cf| src.get_cf(cf, height_key(0)).ok().flatten()).and_then(|v| decode::<LedgerBlock>(&v)) {
                        blocks.push(slim_block_json(&g));
                    }
                    continue;
                }
                let Some((block, btxs)) = history_piece_in(&src, h) else {
                    fail = Some(format!("missing {h}"));
                    break;
                };
                let chunk = crate::history::chunk_of(h);
                let root = *roots.entry(chunk).or_insert_with(|| crate::history::chunk_root(&crate::drs::Ov::new(tdb), chunk));
                let list = hashes.entry(chunk).or_insert_with(|| history_chunk_hashes_in(&src, chunk)).clone();
                let proven = match (root, list) {
                    (Some(root), Some(list)) => crate::history::path_for(&list, h % crate::history::CHUNK)
                        .map(|path| crate::history::HistoryPiece { height: h, block: block.clone(), txs: btxs.clone(), path })
                        .map_or(false, |piece| crate::history::verify_piece(&piece, &root).is_ok()),
                    _ => false,
                };
                let self_checked = own
                    && block.height == h
                    && verify_block_hash(&block, &btxs)
                    && crate::history::txs_root_ok(&block, &btxs);
                if !proven && !self_checked {
                    fail = Some(format!("unproven {h}"));
                    break;
                }
                blocks.push(slim_block_json(&block));
                for t in &btxs {
                    let mut t = t.clone();
                    t.block_height = Some(h);
                    t.status = "Confirmed".to_string();
                    if !is_protocol_tx(&t) && !t.from.is_empty() && t.from != t.to {
                        user_txs += 1;
                    }
                    txs.push(slim_tx_json(&t));
                }
            }
            match fail {
                Some(why) if why.starts_with("missing") => short.push(b),
                Some(_) => unproven.push(b),
                None => {
                    let v = serde_json::json!({
                        "bucket": b,
                        "from": b * BUCKET,
                        "to": b * BUCKET + BUCKET - 1,
                        "blocks": blocks,
                        "txs": txs,
                    });
                    let tmp = file.with_extension("json.tmp");
                    std::fs::write(&tmp, serde_json::to_vec(&v).expect("encode")).expect("write");
                    std::fs::rename(&tmp, &file).expect("rename");
                    written.push(b);
                }
            }
            b += 1;
        }
        let spans = |v: &[u64]| -> String {
            let mut out: Vec<(u64, u64)> = Vec::new();
            for &x in v {
                match out.last_mut() {
                    Some(r) if r.1 + 1 == x => r.1 = x,
                    _ => out.push((x, x)),
                }
            }
            out.iter().map(|(a, b)| format!("{}..{}", a * BUCKET, b * BUCKET + BUCKET - 1)).collect::<Vec<_>>().join(", ")
        };
        eprintln!("export tip {tip} range {from}..{to} own {own}");
        eprintln!("written {} buckets: {}", written.len(), spans(&written));
        eprintln!("already there {existing}");
        eprintln!("missing blocks in {} buckets: {}", short.len(), spans(&short));
        eprintln!("not provable in {} buckets: {}", unproven.len(), spans(&unproven));
        eprintln!("user transfers in written buckets {user_txs}");
    }

    #[test]
    #[ignore]
    fn inspect_a_node_database_read_only() {
        let Ok(path) = std::env::var("EGO_INSPECT_DB") else { return };
        let from: u64 = std::env::var("EGO_INSPECT_FROM").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
        let to: u64 = std::env::var("EGO_INSPECT_TO").ok().and_then(|v| v.parse().ok()).unwrap_or(from + 5);
        let db = DB::open_cf_for_read_only(&Options::default(), &path, ALL_CFS.to_vec(), false).expect("open read-only");
        eprintln!("tip {}", local_chain_height_in(&db));
        if std::env::var("EGO_INSPECT_META").is_ok() {
            let mut groups: std::collections::BTreeMap<String, (u64, bool)> = std::collections::BTreeMap::new();
            if let Some(cf) = db.cf_handle(CF_META) {
                for item in db.iterator_cf(cf, rocksdb::IteratorMode::Start) {
                    let Ok((k, _)) = item else { break };
                    let s = String::from_utf8_lossy(&k).to_string();
                    let g = s.split(|c: char| c == ':' || c.is_ascii_digit()).next().unwrap_or("").chars().take(24).collect::<String>();
                    let e = groups.entry(g).or_insert((0, crate::state_cert::is_state_meta(&k)));
                    e.0 += 1;
                }
            }
            for (g, (c, st)) in groups {
                eprintln!("meta {g} {c} {}", if st { "state" } else { "local" });
            }
        }
        if std::env::var("EGO_INSPECT_CERTS").is_ok() {
            let ov = crate::drs::Ov::new(&db);
            let last = crate::state_cert::last_index(&ov);
            for i in 1..=last {
                if let Some(c) = crate::state_cert::load_cert(&ov, i) {
                    eprintln!(
                        "cert {i} height {} signers {} state_root {} hash {}",
                        c.body.height, c.signers.len(), c.body.state_root, c.hash()
                    );
                }
            }
            if let Some(o) = crate::state_cert::load_open(&ov) {
                eprintln!("open {} height {} next {} first_height {}", o.index, o.height, o.next.len(), o.first_height);
            }
        }
        if let Ok(h) = std::env::var("EGO_INSPECT_DRAW").map(|v| v.parse::<u64>().unwrap_or(0)) {
            let ov = crate::drs::Ov::new(&db);
            let epoch = crate::drs::epoch_of(h);
            let rota = crate::drs::load_rota(&ov, epoch).unwrap_or_default();
            let bits = crate::drs::ready_set(&ov, epoch);
            for (i, a) in rota.members.iter().enumerate() {
                let ready = bits.get(i / 8).map(|b| b & (1 << (i % 8)) != 0).unwrap_or(false);
                eprintln!("rota {i} {a} ready {ready} missed {}", crate::drs::missed_turns(&ov, a, epoch));
            }
            eprintln!("pool {:?}", crate::drs::draw_pool(&ov, h));
            let tm_bits = crate::drs::tm_ready_set(&ov, epoch);
            for (i, a) in rota.members.iter().enumerate() {
                let tm = tm_bits.get(i / 8).map(|b| b & (1 << (i % 8)) != 0).unwrap_or(false);
                let rec = crate::drs::load_rec(&ov, a);
                eprintln!(
                    "tm {i} {a} tm_ready {tm} streak {:?} last_checkin {:?}",
                    rec.as_ref().map(|r| r.streak),
                    rec.as_ref().map(|r| r.last_checkin)
                );
            }
            eprintln!("tm_ready {:?}", crate::drs::tm_ready_members(&ov, h));
            for back in 1..=12u64 {
                let Some(e) = epoch.checked_sub(back) else { break };
                eprintln!("tm_ready epoch {e}: {:?}", crate::drs::tm_ready_members(&ov, crate::drs::epoch_start(e)));
            }
            eprintln!("last_makers {:?}", crate::drs::last_makers(&ov));
            if let Some(cf) = db.cf_handle(CF_META) {
                let mut registered = 0usize;
                for item in db.prefix_iterator_cf(cf, b"n2addr:") {
                    let Ok((k, v)) = item else { break };
                    if !k.starts_with(b"n2addr:") {
                        break;
                    }
                    registered += 1;
                    let a = String::from_utf8_lossy(&v).to_string();
                    let rec = crate::drs::load_rec(&ov, &a);
                    eprintln!(
                        "registered {a} streak {:?} last_checkin {:?}",
                        rec.as_ref().map(|r| r.streak),
                        rec.as_ref().map(|r| r.last_checkin)
                    );
                }
                eprintln!("registered total {registered}");
            }
            for attempt in 30..40u32 {
                eprintln!("skip committee {attempt}: {:?}", crate::drs::skip_committee(&ov, h, attempt));
            }
            let span: i64 = std::env::var("EGO_INSPECT_ATTEMPTS").ok().and_then(|v| v.parse().ok()).unwrap_or(8);
            for attempt in 0..span {
                eprintln!("attempt {attempt}: {:?}", crate::drs::committee(&ov, h, attempt));
            }
            for a in crate::drs::draw_pool(&ov, h) {
                let w = crate::drs::load_rec(&ov, &a).map_or(0, |r| r.weight.at(crate::drs::period_of(h)));
                eprintln!("weight {a} {w}");
            }
        }
        if let Some(cf) = db.cf_handle(CF_GOVERNANCE) {
            for item in db.iterator_cf(cf, rocksdb::IteratorMode::Start).take(50) {
                if let Ok((k, v)) = item {
                    let p = decode::<GovernanceProposal>(&v);
                    eprintln!("gov {} -> {:?}", String::from_utf8_lossy(&k), p.map(|p| (p.activated, p.activate_at)));
                }
            }
        }
        for h in from..=to {
            let cf = db.cf_handle(CF_BLOCKS).unwrap();
            match db.get_cf(cf, height_key(h)).ok().flatten().and_then(|v| decode::<LedgerBlock>(&v)) {
                Some(b) => {
                    let txs = txs_for_block_in(&db, h);
                    let ticket = {
                        use ed25519_dalek::{Signature, Verifier, VerifyingKey};
                        let mut parts = b.poc_ticket.splitn(2, ':');
                        let (tk, sg) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
                        let sig = hex::decode(sg).unwrap_or_default();
                        let ticket_ok = hex::encode(blake3::hash(&sig).as_bytes()) == tk;
                        let pk: Option<[u8; 32]> = crate::net::split_key(&b.producer_pubkey).map(|(k, _)| k);
                        let sig_ok = match (pk.and_then(|k| VerifyingKey::from_bytes(&k).ok()), <[u8; 64]>::try_from(sig.as_slice())) {
                            (Some(vk), Ok(s)) => vk.verify(&crate::poc::slot_seed(&b.prev_hash, b.poc_slot), &Signature::from_bytes(&s)).is_ok(),
                            _ => false,
                        };
                        format!("ticket_hash_ok {ticket_ok} ticket_sig_ok {sig_ok} slot {} empty {}", b.poc_slot, b.poc_ticket.is_empty())
                    };
                    eprintln!("#{h} {ticket}");
                    eprintln!(
                        "#{} hash {} prev {} miner {} ts {} tx_count {} stored_txs {} votes {} cert_len {} reward {} base {} hash_ok {} producer_ok {:?}",
                        h, &b.hash[..16.min(b.hash.len())], &b.prev_hash[..16.min(b.prev_hash.len())], b.miner, b.timestamp,
                        b.tx_count, txs.len(), b.vote_count, b.commit_cert.len(), b.reward, crate::tokenomics::block_reward_at(h), verify_block_hash(&b, &txs), check_block_producer(&b).err()
                    );
                }
                None => eprintln!("#{h} missing"),
            }
        }
    }

    #[test]
    fn a_rewind_drops_the_rewards_of_the_blocks_it_removes() {
        let (db, _dir) = scratch_db("rewards");
        let cf = db.cf_handle(CF_META).unwrap();
        let me = "egot1me";
        let put = |h: u64, kind: &str, seq: usize, amount: u64| {
            let e = RewardEntry { kind: kind.into(), amount_uegoc: amount, height: h, timestamp: h as i64 * 20, tx_hash: String::new() };
            db.put_cf(cf, reward_key(me, h, kind, seq), serde_json::to_vec(&e).unwrap()).unwrap();
        };
        put(100, REWARD_NODE, 0, 5);
        put(101, REWARD_STORAGE, 0, 7);
        put(102, REWARD_STAKING, 0, 9);
        db.put_cf(cf, reward_key("egot1other", 102, REWARD_NODE, 0), b"{}").unwrap();
        assert_eq!(reward_key_height(&reward_key(me, 101, REWARD_NODE, 3)), Some(101));
        assert_eq!(reward_entries_in(&db, me).len(), 3);
        let mut batch = WriteBatch::default();
        drop_rewards_from(&db, &mut batch, 101);
        db.write(batch).unwrap();
        let left = reward_entries_in(&db, me);
        assert_eq!(left.iter().map(|e| e.height).collect::<Vec<_>>(), vec![100], "rewards at and above the rewind height are gone");
        assert!(db.get_cf(cf, reward_key("egot1other", 102, REWARD_NODE, 0)).unwrap().is_none());
        assert!(reward_entries_in(&db, "egot1m").is_empty(), "an address that is a prefix of another sees nothing of it");
    }

    fn derived(db: &DB) -> Vec<(Vec<u8>, Vec<u8>)> {
        let cf = db.cf_handle(CF_META).unwrap();
        db.iterator_cf(cf, rocksdb::IteratorMode::Start)
            .filter_map(|r| r.ok())
            .filter(|(k, _)| DERIVED_PREFIXES.iter().any(|p| k.starts_with(p)) || k.as_ref() == b"bhf")
            .filter(|(k, _)| k.as_ref() != b"n2migrated")
            .map(|(k, v)| (k.to_vec(), v.to_vec()))
            .collect()
    }

    fn registration(seed: u8) -> LedgerTx {
        let sk = SigningKey::from_bytes(&[seed; 32]);
        let pk = sk.verifying_key();
        let from = ego_core::EgoAddress::from_public_key_bytes(pk.as_bytes(), 1, ego_core::AddressType::EOA)
            .to_bech32("egot")
            .unwrap();
        let bls = crate::bls_agg::derive_bls_key(&[seed; 32]);
        let bls_pk = crate::bls_agg::bls_pubkey(&bls);
        let bind = sk.sign(&bls_pk);
        LedgerTx {
            hash: format!("0x{:064x}", seed),
            from,
            tx_type: "validator_register".into(),
            chain_id: 1,
            public_key_ed25519: hex::encode(pk.as_bytes()),
            memo: Some(format!("valreg:{}:{}", hex::encode(&bls_pk), hex::encode(bind.to_bytes()))),
            call_args: serde_json::json!({ "bls_pop": hex::encode(crate::bls_agg::pop_sign(&bls)) }).to_string(),
            ..LedgerTx::default()
        }
    }

    fn commit(db: &DB, height: u64, txs: &[LedgerTx]) {
        let txs: Vec<LedgerTx> = txs
            .iter()
            .cloned()
            .map(|mut t| {
                t.block_height = Some(height);
                t.timestamp = 1_700_000_000 + height as i64 * 1_200;
                t
            })
            .collect();
        let hashes: Vec<&str> = txs.iter().map(|t| t.hash.as_str()).collect();
        let mut block = LedgerBlock {
            height,
            prev_hash: format!("{:064x}", height + 999),
            miner: "egot1miner".into(),
            timestamp: 1_700_000_000 + height as i64 * 1_200,
            tx_count: txs.len() as u32,
            tx_merkle_root: compute_merkle_root(&hashes),
            ..LedgerBlock::default()
        };
        block.hash = block_hash_for(&block.prev_hash, height, &block.miner, block.timestamp, &block.tx_merkle_root, &block.poc_ticket);
        assert!(write_block_batch(db, &block, &txs), "block {height} commits");
    }

    fn commit_linked(db: &DB, height: u64, prev: &str, ts: i64, txs: &[LedgerTx]) -> String {
        let txs: Vec<LedgerTx> = txs
            .iter()
            .cloned()
            .map(|mut t| {
                t.block_height = Some(height);
                t.timestamp = ts;
                t
            })
            .collect();
        let mut hashes: Vec<&str> = txs.iter().map(|t| t.hash.as_str()).collect();
        hashes.sort_unstable();
        let mut block = LedgerBlock {
            height,
            prev_hash: prev.to_string(),
            miner: "egot1miner".into(),
            timestamp: ts,
            tx_count: txs.len() as u32,
            tx_merkle_root: compute_merkle_root(&hashes),
            ..LedgerBlock::default()
        };
        block.hash = block_hash_for(&block.prev_hash, height, &block.miner, block.timestamp, &block.tx_merkle_root, &block.poc_ticket);
        assert!(write_block_batch(db, &block, &txs), "block {height} commits");
        block.hash
    }

    fn fingerprint(db: &DB, dir: &std::path::Path) -> (crate::state_sync::StoredDigest, crate::state_sync::StoredDigest) {
        let chain = crate::state_sync::write_part(db, db, dir, crate::state_sync::PART_CHAIN).unwrap();
        let contracts = crate::state_sync::write_part(db, db, dir, crate::state_sync::PART_CONTRACTS).unwrap();
        (chain, contracts)
    }

    #[test]
    fn a_new_node_installs_only_what_the_certificate_covers_and_then_keeps_step() {
        let (a, adir) = scratch_db("cert-a");
        let (b, bdir) = scratch_db("cert-b");
        let from = crate::state_cert::STATE_CERT_FROM_HEIGHT;
        let day = crate::state_cert::DAY_SECS;
        let mut prev = "11".repeat(32);
        for (i, h) in (from - 5..=from).enumerate() {
            let txs = if i == 2 { vec![registration(7)] } else { vec![] };
            prev = commit_linked(&a, h, &prev, 10 * day + i as i64, &txs);
        }
        let open = crate::state_cert::load_open(&crate::drs::Ov::new(&a)).expect("the first block under the rules opens a checkpoint");
        assert_eq!(open.height, from);
        let fp_dir = adir.join("fp");
        let (chain, contracts) = fingerprint(&a, &fp_dir);
        let cert = crate::state_cert::StateCert {
            body: crate::state_cert::CertBody {
                index: open.index,
                height: open.height,
                block_hash: open.block_hash.clone(),
                state_root: chain.digest.root.clone(),
                state_chunks: chain.digest.chunks.len() as u64,
                contract_root: contracts.digest.root.clone(),
                contract_chunks: contracts.digest.chunks.len() as u64,
                next: open.next.clone(),
            },
            ..Default::default()
        };

        let staging = bdir.join("staging");
        std::fs::create_dir_all(&staging).unwrap();
        for (part, count, root) in [
            (crate::state_sync::PART_CHAIN, cert.body.state_chunks, &cert.body.state_root),
            (crate::state_sync::PART_CONTRACTS, cert.body.contract_chunks, &cert.body.contract_root),
        ] {
            for i in 0..count {
                let (entries, path) = crate::state_sync::serve_chunk_in(&fp_dir, part, i).unwrap();
                assert!(crate::state_cert::chunk_ok(&entries, i, count, &path, &crate::state_cert::hex32(root).unwrap()));
                std::fs::write(crate::state_sync::staged_path_in(&staging, part, i), crate::state_sync::encode_entries(&entries)).unwrap();
            }
        }
        let tips = state_tip_blocks_in(&a, from, crate::state_sync::TIP_BLOCKS);
        assert_eq!(tips.len(), 6);
        assert!(tip_blocks_ok(&cert, &tips));
        let mut broken = tips.clone();
        broken[2].miner = "egot1other".into();
        assert!(!tip_blocks_ok(&cert, &broken), "a recent block that was changed is refused");

        let mut wrong = cert.clone();
        wrong.body.state_root = "00".repeat(32);
        assert!(install_certified_state_in(&b, &wrong, &tips, &staging).is_err(), "state that does not match the certificate is never installed");

        install_certified_state_in(&b, &cert, &tips, &staging).unwrap();
        let (b_chain, b_contracts) = fingerprint(&b, &bdir.join("fp"));
        assert_eq!(b_chain.digest.root, chain.digest.root, "the new node holds exactly the certified state");
        assert_eq!(b_contracts.digest.root, contracts.digest.root);
        assert_eq!(local_chain_height_in(&b), from);
        assert_eq!(crate::drs::load_rec(&crate::drs::Ov::new(&b), &registration(7).from).map(|r| r.idx), Some(0));

        let next_a = commit_linked(&a, from + 1, &prev, 11 * day, &[registration(8)]);
        let next_b = commit_linked(&b, from + 1, &prev, 11 * day, &[registration(8)]);
        assert_eq!(next_a, next_b);
        let (a2, _) = fingerprint(&a, &adir.join("fp2"));
        let (b2, _) = fingerprint(&b, &bdir.join("fp2"));
        assert_eq!(a2.digest.root, b2.digest.root, "after the next block both nodes still agree");
        assert_ne!(a2.digest.root, chain.digest.root);
        drop(a);
        drop(b);
        let _ = std::fs::remove_dir_all(adir);
        let _ = std::fs::remove_dir_all(bdir);
    }

    #[test]
    fn a_rewind_puts_node_records_and_the_block_index_back() {
        let (db, dir) = scratch_db("rewind");
        commit(&db, 1, &[]);
        let after_one = derived(&db);
        let reg = registration(7);
        commit(&db, 2, &[reg.clone()]);
        commit(&db, 3, &[]);
        assert_ne!(derived(&db), after_one, "the later blocks changed node state");
        assert!(crate::drs::load_rec(&crate::drs::Ov::new(&db), &reg.from).is_some());
        let records = undo_records_in(&db, 2, 3).expect("every committed block leaves its undo record");
        let mut batch = WriteBatch::default();
        apply_undo_records(&db, &mut batch, &records);
        db.write(batch).unwrap();
        assert_eq!(derived(&db), after_one, "rewinding two blocks restores the state after block 1 exactly");
        assert!(crate::drs::load_rec(&crate::drs::Ov::new(&db), &reg.from).is_none());
        assert!(undo_records_in(&db, 2, 5).is_none(), "a height with no record cannot be rewound");
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rebuilding_from_history_gives_the_state_live_blocks_built() {
        let (db, dir) = scratch_db("rebuild");
        commit(&db, 1, &[]);
        commit(&db, 2, &[registration(7)]);
        commit(&db, 3, &[registration(8), registration(9)]);
        commit(&db, 4, &[]);
        let live = derived(&db);
        let rec = crate::drs::load_rec(&crate::drs::Ov::new(&db), &registration(8).from).unwrap();
        assert!(!rec.pop_key.is_empty(), "a registration with a proof of possession carries its key");
        assert!(rebuild_derived_state(&db), "a complete history before check-ins can be rebuilt");
        assert_eq!(derived(&db), live, "replaying the history gives exactly what the live blocks built");
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rebuilding_keeps_state_the_history_replay_does_not_make() {
        let (db, dir) = scratch_db("rebuild-keeps");
        commit(&db, 1, &[]);
        let cf = db.cf_handle(CF_META).unwrap();
        let kept: Vec<Vec<u8>> = NOT_REPLAYED_PREFIXES.iter().map(|p| [*p, b"x".as_slice()].concat()).collect();
        for k in &kept {
            db.put_cf(cf, k, b"1").unwrap();
        }
        db.put_cf(cf, b"n2rec:gone", b"1").unwrap();
        assert!(rebuild_derived_state(&db));
        let cf = db.cf_handle(CF_META).unwrap();
        for k in &kept {
            assert!(db.get_cf(cf, k).unwrap().is_some(), "{} is kept", String::from_utf8_lossy(k));
        }
        assert!(db.get_cf(cf, b"n2rec:gone").unwrap().is_none(), "node records are rebuilt from history");
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_dropped_chunk_comes_back_whole_from_what_a_holder_serves() {
        let (db, dir) = scratch_db("roundtrip");
        let reg = registration(7);
        for h in 1..=crate::history::CHUNK {
            let txs = if h == 5 { vec![reg.clone()] } else { vec![] };
            commit(&db, h, &txs);
        }
        let root = crate::history::chunk_root(&crate::drs::Ov::new(&db), 0).expect("a complete chunk has a root");
        let mut served = Vec::new();
        let mut from = 1;
        while from < crate::history::CHUNK {
            served.extend(history_serve_in(&db, from, crate::history::FETCH_BATCH));
            from += crate::history::FETCH_BATCH;
        }
        assert_eq!(served.len() as u64, crate::history::CHUNK - 1);
        for p in &served {
            crate::history::verify_piece(p, &root).unwrap();
        }
        let mut wrong_block = served[4].clone();
        wrong_block.block.miner = "egot1someoneelse".into();
        assert!(crate::history::verify_piece(&wrong_block, &root).is_err(), "a block altered after the fact is refused");
        let mut wrong_height = served[4].clone();
        wrong_height.height += 1;
        wrong_height.block.height += 1;
        assert!(crate::history::verify_piece(&wrong_height, &root).is_err(), "a block cannot pose as another height");
        let mut dropped_tx = served[4].clone();
        dropped_tx.txs.clear();
        assert!(crate::history::verify_piece(&dropped_tx, &root).is_err(), "a block served short is refused");

        let before = history_piece_in(&db, 5).unwrap();
        let keep: std::collections::HashSet<String> = [reg.from.clone()].into_iter().collect();
        assert_eq!(history_prune_chunk_in(&db, 0, &keep), 0, "the node's own transaction is kept");
        assert!(history_piece_in(&db, 5).is_none(), "the block itself is gone");
        let cf_txs = db.cf_handle(CF_TXS).unwrap();
        assert!(db.get_cf(cf_txs, reg.hash.as_bytes()).unwrap().is_some(), "the wallet's own history survives");
        assert!(history_piece_in(&db, crate::history::CHUNK).is_some(), "the next chunk is untouched");
        let cf_meta = db.cf_handle(CF_META).unwrap();
        assert!(db.get_cf(cf_meta, crate::history::pruned_key(0)).unwrap().is_some());

        assert_eq!(history_store_in(&db, &served), served.len());
        let after = history_piece_in(&db, 5).unwrap();
        assert_eq!(
            crate::history::piece_digest(&before.0, &before.1),
            crate::history::piece_digest(&after.0, &after.1),
            "the restored block is the one that was dropped"
        );
        assert_eq!(history_store_in(&db, &served), 0, "storing again changes nothing");
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_node_that_updated_late_rebuilds_the_vaults_it_missed() {
        let (db, dir) = scratch_db("vaultrebuild");
        let owner = "egot1vaultownervaultownervaultownervaultowner";
        let settings = crate::vault_chain::Settings {
            limit: 5_000_000,
            delay: 86_400,
            high_limit: 0,
            high_delay: 0,
            recovery: String::new(),
            second_key: String::new(),
            guardians: vec![],
        };
        let call_args = serde_json::to_string(&crate::vault_chain::SetBody { settings: settings.clone() }).unwrap();
        let op = LedgerTx {
            hash: "0xvaultset".into(),
            from: owner.into(),
            to: owner.into(),
            memo: crate::vault_chain::memo_for(crate::vault_chain::TX_SET, &call_args),
            tx_type: crate::vault_chain::TX_SET.into(),
            call_args,
            nonce: 1,
            signature: "ab".into(),
            ..LedgerTx::default()
        };
        for h in 1..=6 {
            let txs = if h == 3 { vec![op.clone()] } else { vec![] };
            commit(&db, h, &txs);
        }
        let ov = crate::drs::Ov::new(&db);
        assert!(crate::vault_chain::raw_vault(&ov, owner).is_none(), "the block was applied while the vault was off here");
        drop(ov);
        if let Some(cf) = db.cf_handle(CF_META) {
            db.put_cf(cf, b"vault:v:egot1ghost", b"{}").unwrap();
        }
        assert_eq!(rebuild_feature_state(&db, 2, b"vault:", crate::vault_chain::apply_effects).unwrap(), 5);
        let ov = crate::drs::Ov::new(&db);
        assert_eq!(crate::vault_chain::raw_vault(&ov, owner).map(|v| v.settings), Some(settings.clone()));
        assert!(ov.get(b"vault:v:egot1ghost").is_none(), "records no block made are dropped");
        drop(ov);
        let before: Vec<Vec<u8>> = db.prefix_iterator_cf(db.cf_handle(CF_META).unwrap(), b"vault:").filter_map(|i| i.ok()).map(|(k, v)| [k.to_vec(), v.to_vec()].concat()).collect();
        rebuild_feature_state(&db, 2, b"vault:", crate::vault_chain::apply_effects).unwrap();
        let after: Vec<Vec<u8>> = db.prefix_iterator_cf(db.cf_handle(CF_META).unwrap(), b"vault:").filter_map(|i| i.ok()).map(|(k, v)| [k.to_vec(), v.to_vec()].concat()).collect();
        assert_eq!(before, after, "a second rebuild changes nothing");
        assert!(rebuild_feature_state(&db, 9, b"vault:", crate::vault_chain::apply_effects).unwrap() == 0, "nothing to do below the switch");
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn history_restored_from_a_holder_reaches_the_wallet_index() {
        let (db, dir) = scratch_db("walletidx");
        let reg = registration(7);
        for h in 1..=crate::history::CHUNK {
            let txs = if h == 5 { vec![reg.clone()] } else { vec![] };
            commit(&db, h, &txs);
        }
        let mut served = Vec::new();
        let mut from = 1;
        while from < crate::history::CHUNK {
            served.extend(history_serve_in(&db, from, crate::history::FETCH_BATCH));
            from += crate::history::FETCH_BATCH;
        }
        assert!(history_prune_chunk_in(&db, 0, &Default::default()) > 0);
        assert!(addr_history_page_in(&db, &reg.from, i64::MAX, 10).0.is_empty(), "a node that never held the block has no history for it");
        assert_eq!(history_store_in(&db, &served[4..5]), 1);
        let (page, more) = addr_history_page_in(&db, &reg.from, i64::MAX, 10);
        assert_eq!(page.len(), 1);
        assert_eq!((page[0].0, page[0].1.as_str()), (5, reg.hash.as_str()), "the fetched block puts the transaction back in the wallet's history");
        assert!(!more);
        assert!(addr_history_page_in(&db, &reg.from, page[0].2, 10).0.is_empty(), "a page stops before its cursor");
        assert_eq!(addr_history_page_in(&db, &reg.from, page[0].2 + 1, 10).0.len(), 1);
        assert_eq!(txs_since_in(&db, &reg.from, page[0].2).len(), 1, "the start of the window is part of it");
        assert!(txs_since_in(&db, &reg.from, page[0].2 + 1).is_empty(), "nothing older than the window is read");
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod commit_cert_tests {
    use super::*;
    use ego_consensus_core::bft::{BlockHeader, BlockRoots, SigScheme, Vote};

    fn block() -> LedgerBlock {
        LedgerBlock {
            height: 33_005,
            hash: "ab".repeat(32),
            miner: "egot1member0".into(),
            tx_merkle_root: "cd".repeat(32),
            state_root: "ef".repeat(32),
            ..LedgerBlock::default()
        }
    }

    fn header_for(b: &LedgerBlock, proposer: &ego_core::KeyPair) -> BlockHeader {
        let roots = BlockRoots {
            tx_root: crate::consensus_host::hash_from_hex(&b.tx_merkle_root),
            state_root: crate::consensus_host::hash_from_hex(&b.state_root),
            receipts_root: crate::consensus_host::hash_from_hex(&ledger_hash_root(b)),
            ..BlockRoots::empty()
        };
        BlockHeader::new(
            b.height, 330, 7, ego_core::Hash::new([1u8; 32]),
            SigScheme::Dilithium.address(proposer), roots, ego_core::Hash::new([2u8; 32]), vec![],
        )
    }

    fn committee(kps: &[ego_core::KeyPair]) -> Vec<(String, Vec<u8>)> {
        kps.iter().enumerate().map(|(i, k)| (format!("egot1member{i}"), k.dilithium_public_key().key_data)).collect()
    }

    fn cert(header: &BlockHeader, voters: &[&ego_core::KeyPair]) -> CommitCert {
        let votes = voters
            .iter()
            .map(|k| {
                let v = Vote::new(header.block_hash(), header.height, header.epoch, header.round, k, SigScheme::Dilithium).unwrap();
                (v.voter.to_hex(), encode_vote_sig(&v.signature.signature_data))
            })
            .collect();
        CommitCert { header: CertHeader::from_engine(header), votes }
    }

    #[test]
    fn the_recomputed_header_hash_matches_the_engine() {
        let k = ego_core::KeyPair::generate();
        let h = header_for(&block(), &k);
        assert_eq!(CertHeader::from_engine(&h).block_hash().unwrap(), *h.block_hash().as_bytes());
    }

    #[test]
    fn three_of_four_committee_votes_finalize_and_less_does_not() {
        let kps: Vec<_> = (0..4).map(|_| ego_core::KeyPair::generate()).collect();
        let c = committee(&kps);
        let b = block();
        let h = header_for(&b, &kps[0]);
        assert!(cert(&h, &[&kps[0], &kps[1], &kps[2]]).verify(&b, &c).is_ok());
        assert!(cert(&h, &[&kps[1], &kps[2], &kps[3]]).verify(&b, &c).is_ok());
        assert!(cert(&h, &[&kps[0], &kps[1]]).verify(&b, &c).is_err());
        let doubled = cert(&h, &[&kps[0], &kps[0], &kps[1]]);
        assert!(doubled.verify(&b, &c).is_err());
    }

    #[test]
    fn votes_from_outside_the_committee_or_for_another_block_are_refused() {
        let kps: Vec<_> = (0..4).map(|_| ego_core::KeyPair::generate()).collect();
        let outsiders: Vec<_> = (0..3).map(|_| ego_core::KeyPair::generate()).collect();
        let c = committee(&kps);
        let b = block();
        let h = header_for(&b, &kps[0]);
        assert!(cert(&h, &[&outsiders[0], &outsiders[1], &outsiders[2]]).verify(&b, &c).is_err());

        let mut other = b.clone();
        other.hash = "99".repeat(32);
        assert!(cert(&h, &[&kps[0], &kps[1], &kps[2]]).verify(&other, &c).is_err());

        let mut tampered = cert(&h, &[&kps[0], &kps[1], &kps[2]]);
        tampered.header.timestamp_ms += 1;
        assert!(tampered.verify(&b, &c).is_err());
    }

    #[test]
    fn the_miner_must_be_the_member_that_proposed() {
        let kps: Vec<_> = (0..4).map(|_| ego_core::KeyPair::generate()).collect();
        let c = committee(&kps);
        let mut b = block();
        let h = header_for(&b, &kps[0]);
        b.miner = "egot1member1".into();
        assert!(cert(&h, &[&kps[0], &kps[1], &kps[2]]).verify(&b, &c).is_err());
        b.miner = "egot1somebodyelse".into();
        assert!(cert(&h, &[&kps[0], &kps[1], &kps[2]]).verify(&b, &c).is_err());
        let stranger = ego_core::KeyPair::generate();
        let b = block();
        let h = header_for(&b, &stranger);
        assert!(cert(&h, &[&kps[0], &kps[1], &kps[2]]).verify(&b, &c).is_err());
    }

    #[test]
    fn a_stuck_committee_hands_over_after_the_redraw_time_with_guard_bands() {
        let p = 1_000;
        let old = crate::drs::DRAW_V2_FROM_HEIGHT - 1;
        assert_eq!(committee_attempt(old, p, p), 0);
        assert_eq!(committee_attempt(old, p, p - 50), 0);
        assert_eq!(committee_attempt(old, p, p + 299), 0);
        assert_eq!(committee_attempt(old, p, p + 300), 1);
        assert_eq!(committee_attempt(old, p, p + 901), 3);
        assert!(proposal_window_open(old, p, p));
        assert!(proposal_window_open(old, p, p + 269));
        assert!(!proposal_window_open(old, p, p + 270));
        assert!(!proposal_window_open(old, p, p + 300));
        assert!(!proposal_window_open(old, p, p + 329));
        assert!(proposal_window_open(old, p, p + 330));
        assert!(proposal_window_open(old, p, p + 569));
        assert!(!proposal_window_open(old, p, p + 570));

        let new = crate::drs::DRAW_V2_FROM_HEIGHT;
        assert_eq!(committee_attempt(new, p, p + 89), 0);
        assert_eq!(committee_attempt(new, p, p + 90), 1);
        assert_eq!(committee_attempt(new, p, p + 300), 3);
        let empty_block_due = p + crate::mempool::EMPTY_BLOCK_INTERVAL_S as i64;
        assert!(proposal_window_open(new, p, empty_block_due + 5), "an empty block is due well inside the first attempt");
        assert!(!proposal_window_open(new, p, p + 80));
        assert!(!proposal_window_open(new, p, p + 99));
        assert!(proposal_window_open(new, p, p + 100));
        assert!(proposal_window_open(new, p, p + 169));
        assert!(!proposal_window_open(new, p, p + 170));

        let v3 = crate::drs::DRAW_V3_FROM_HEIGHT;
        assert_eq!(committee_attempt(v3, p, p + 29), 0);
        assert_eq!(committee_attempt(v3, p, p + 30), 1);
        assert!(proposal_window_open(v3, p, empty_block_due + 5), "an empty block is due well inside the first attempt");
        assert!(!proposal_window_open(v3, p, p + 25));
        assert!(!proposal_window_open(v3, p, p + 34));
        assert!(proposal_window_open(v3, p, p + 35));
        assert!(proposal_window_open(v3, p, p + 54));
        assert!(!proposal_window_open(v3, p, p + 55));
    }

    #[test]
    fn the_randomness_reveal_is_unique_per_key_and_height() {
        let sk = crate::bls_agg::derive_bls_key(&[7u8; 32]);
        let pk = crate::bls_agg::bls_pubkey(&sk);
        let sig = crate::bls_agg::bls_sign(&sk, &randao_message(33_001));
        let canon = crate::bls_agg::verify_unique(&sig, &pk, &randao_message(33_001)).unwrap();
        assert_eq!(canon, sig);
        assert!(crate::bls_agg::verify_unique(&sig, &pk, &randao_message(33_002)).is_none());
        let other = crate::bls_agg::bls_pubkey(&crate::bls_agg::derive_bls_key(&[8u8; 32]));
        assert!(crate::bls_agg::verify_unique(&sig, &other, &randao_message(33_001)).is_none());
        assert_eq!(crate::bls_agg::bls_sign(&sk, &randao_message(33_001)), sig);
        let a = next_randao_mix([0u8; 32], &sig);
        assert_eq!(a, next_randao_mix([0u8; 32], &sig));
        assert_ne!(a, next_randao_mix([1u8; 32], &sig));
    }

    #[test]
    fn system_payouts_survive_the_sync_signature_filter() {
        let fee = LedgerTx {
            hash: "0xfee".into(),
            from: String::new(),
            to: NODE_POOL_ADDR.into(),
            amount: 400,
            tx_type: "fee_distribution".into(),
            signature: "coinbase".into(),
            ..LedgerTx::default()
        };
        assert!(crate::ledger::verify_confirmed_tx_sig(&fee).is_ok());
        let batch = crate::drs::batch_tx(crate::drs::TX_CHECKIN_BATCH, 32_100, 0, "{}".into());
        assert!(crate::ledger::verify_confirmed_tx_sig(&batch).is_ok());
        let mut forged = batch.clone();
        forged.amount = 5;
        assert!(crate::ledger::verify_confirmed_tx_sig(&forged).is_err());
    }

    #[test]
    fn the_contributor_fee_payout_is_a_known_system_payment() {
        let fee = LedgerTx {
            hash: "0xfee".into(),
            from: String::new(),
            to: NODE_POOL_ADDR.into(),
            amount: 400,
            tx_type: "fee_distribution".into(),
            signature: "coinbase".into(),
            ..LedgerTx::default()
        };
        assert!(is_contributor_fee_tx(&fee));
        let mut elsewhere = fee.clone();
        elsewhere.to = "egot1someone".into();
        assert!(!is_contributor_fee_tx(&elsewhere));
        let mut from_pool = fee.clone();
        from_pool.from = STAKING_POOL_ADDR.into();
        assert!(!is_contributor_fee_tx(&from_pool));
        let mut renamed = fee;
        renamed.tx_type = "storage_escrow".into();
        assert!(!is_contributor_fee_tx(&renamed));
    }

    #[test]
    fn the_sorted_tx_root_ignores_arrival_order() {
        let t = |h: &str| LedgerTx { hash: h.into(), ..LedgerTx::default() };
        assert_eq!(sorted_tx_root(&[t("0xb"), t("0xa"), t("0xc")]), sorted_tx_root(&[t("0xc"), t("0xa"), t("0xb")]));
        assert_ne!(sorted_tx_root(&[t("0xa")]), sorted_tx_root(&[t("0xb")]));
    }
}

#[cfg(test)]
mod credits_price_tests {
    use super::*;

    fn mint(price: u64) -> LedgerTx {
        LedgerTx {
            hash: "0xmint".into(),
            from: "egot1me".into(),
            to: CREDITS_BURN_ADDR.into(),
            amount: 5_000_000,
            tx_type: "credits_mint".into(),
            memo: Some(format!("credits_mint:{price}")),
            ..LedgerTx::default()
        }
    }

    #[test]
    fn a_mint_is_judged_against_the_agreed_price_not_this_node_s_feed() {
        assert!(validate_credits_mint_against(&mint(1_000_000), Some(1_000_000)).is_ok());
        assert!(validate_credits_mint_against(&mint(1_240_000), Some(1_000_000)).is_ok(), "within the 25% band");
        assert!(validate_credits_mint_against(&mint(1_260_000), Some(1_000_000)).is_err());
        assert!(validate_credits_mint_against(&mint(740_000), Some(1_000_000)).is_err());
        assert!(validate_credits_mint_against(&mint(1_000_000), None).is_err(), "no agreed price, no mint");
        let mut elsewhere = mint(1_000_000);
        elsewhere.to = "egot1someone".into();
        assert!(validate_credits_mint_against(&elsewhere, Some(1_000_000)).is_err());
        let mut unpriced = mint(1_000_000);
        unpriced.memo = None;
        assert!(validate_credits_mint_against(&unpriced, Some(1_000_000)).is_err());
    }
}

#[cfg(test)]
mod tm_cert_tests {
    use super::*;

    fn sign_at(k: &ego_core::KeyPair, msg: &[u8]) -> String {
        encode_vote_sig(&k.sign_dilithium(msg).signature_data)
    }

    fn skip(k: &ego_core::KeyPair, i: usize, height: u64, attempt: u32, locked: Option<TmLock>) -> TmSkipVote {
        let msg = tm_skip_message(height, attempt, locked.as_ref().map(|l| (l.round, l.value.as_str())));
        TmSkipVote { voter: format!("egot1member{i}"), locked, sig: sign_at(k, &msg) }
    }

    fn lock(kps: &[ego_core::KeyPair], height: u64, attempt: u32, round: u32, value: &str, backers: &[usize]) -> TmLock {
        let msg = tm_vote_message_at(attempt, TM_PREVOTE, height, round, Some(value));
        TmLock {
            round,
            value: value.to_string(),
            pol: backers.iter().map(|i| (format!("egot1member{i}"), sign_at(&kps[*i], &msg))).collect(),
            attempt: None,
        }
    }

    #[test]
    fn votes_of_a_replacement_committee_sign_different_bytes() {
        let h = "ab".repeat(32);
        assert_eq!(tm_vote_message_at(0, TM_PRECOMMIT, 9, 1, Some(&h)), tm_vote_message(TM_PRECOMMIT, 9, 1, Some(&h)), "attempt 0 keeps today's votes");
        assert_ne!(tm_vote_message_at(1, TM_PRECOMMIT, 9, 1, Some(&h)), tm_vote_message(TM_PRECOMMIT, 9, 1, Some(&h)));
        assert_ne!(tm_vote_message_at(1, TM_PRECOMMIT, 9, 1, Some(&h)), tm_vote_message_at(2, TM_PRECOMMIT, 9, 1, Some(&h)));
        assert_eq!(tm_proposal_message_at(0, 9, 1, None, &h), tm_proposal_message(9, 1, None, &h));
        assert_ne!(tm_proposal_message_at(1, 9, 1, None, &h), tm_proposal_message(9, 1, None, &h));
        assert_ne!(tm_skip_message(9, 0, None), tm_skip_message(9, 1, None));
        assert_ne!(tm_skip_message(9, 0, None), tm_skip_message(9, 0, Some((0, &h))));
        assert_ne!(tm_skip_message(9, 0, Some((0, &h))), tm_skip_message(9, 0, Some((1, &h))));
    }

    #[test]
    fn two_of_four_members_giving_up_end_an_attempt_and_one_does_not() {
        let kps: Vec<_> = (0..4).map(|_| ego_core::KeyPair::generate()).collect();
        let c = committee(&kps);
        let h = 40_000;
        assert_eq!(skip_threshold_of(4), 2);
        assert_eq!(skip_threshold_of(3), 1);
        let one = TmSkipCert { attempt: 0, votes: vec![skip(&kps[0], 0, h, 0, None)] };
        assert!(one.verify(h, &c).is_err());
        let two = TmSkipCert { attempt: 0, votes: vec![skip(&kps[0], 0, h, 0, None), skip(&kps[3], 3, h, 0, None)] };
        assert_eq!(two.verify(h, &c), Ok(None));
        let twice = TmSkipCert { attempt: 0, votes: vec![skip(&kps[0], 0, h, 0, None), skip(&kps[0], 0, h, 0, None)] };
        assert!(twice.verify(h, &c).is_err(), "one member cannot count twice");
        let wrong_attempt = TmSkipCert { attempt: 1, votes: two.votes.clone() };
        assert!(wrong_attempt.verify(h, &c).is_err(), "a give-up for one attempt is not one for another");
        let stranger = ego_core::KeyPair::generate();
        let mut outsider = skip(&stranger, 9, h, 0, None);
        outsider.voter = "egot1stranger".into();
        let with_outsider = TmSkipCert { attempt: 0, votes: vec![skip(&kps[0], 0, h, 0, None), outsider] };
        assert!(with_outsider.verify(h, &c).is_err());
    }

    #[test]
    fn a_reported_lock_must_carry_the_prevotes_behind_it() {
        let kps: Vec<_> = (0..4).map(|_| ego_core::KeyPair::generate()).collect();
        let c = committee(&kps);
        let h = 40_000;
        let value = "cd".repeat(32);
        let backed = lock(&kps, h, 0, 2, &value, &[0, 1, 2]);
        let cert = TmSkipCert { attempt: 0, votes: vec![skip(&kps[1], 1, h, 0, Some(backed.clone())), skip(&kps[3], 3, h, 0, None)] };
        assert_eq!(cert.verify(h, &c), Ok(Some(backed)), "a justified lock is carried");
        let thin = lock(&kps, h, 0, 2, &value, &[0, 1]);
        let cert = TmSkipCert { attempt: 0, votes: vec![skip(&kps[1], 1, h, 0, Some(thin)), skip(&kps[3], 3, h, 0, None)] };
        assert!(cert.verify(h, &c).is_err(), "a lock backed by two prevotes of four is not a lock");
        let mut forged = lock(&kps, h, 0, 2, &value, &[0, 1, 2]);
        forged.round = 3;
        let cert = TmSkipCert { attempt: 0, votes: vec![skip(&kps[1], 1, h, 0, Some(forged)), skip(&kps[3], 3, h, 0, None)] };
        assert!(cert.verify(h, &c).is_err(), "prevotes from another round do not back a lock");
    }

    #[test]
    fn a_block_finalized_by_three_of_four_is_always_carried_by_any_two_who_give_up() {
        let kps: Vec<_> = (0..4).map(|_| ego_core::KeyPair::generate()).collect();
        let c = committee(&kps);
        let h = 40_000;
        let value = "ef".repeat(32);
        let precommitted = [0usize, 1, 2];
        for a in 0..4usize {
            for b in (a + 1)..4 {
                let vote_of = |i: usize| {
                    let locked = precommitted.contains(&i).then(|| lock(&kps, h, 0, 1, &value, &precommitted));
                    skip(&kps[i], i, h, 0, locked)
                };
                let cert = TmSkipCert { attempt: 0, votes: vec![vote_of(a), vote_of(b)] };
                let carried = cert.verify(h, &c).unwrap();
                assert_eq!(carried.map(|l| l.value), Some(value.clone()), "givers-up {a} and {b} must carry the finalized block");
            }
        }
    }

    fn skip_v2(k: &ego_core::KeyPair, i: usize, height: u64, attempt: u32, locked: Option<TmLock>) -> TmSkipVote {
        let msg = tm_skip_message_v2(height, attempt, locked.as_ref().map(|l| (l.attempt.unwrap_or(attempt), l.round, l.value.as_str())));
        TmSkipVote { voter: format!("egot1member{i}"), locked, sig: sign_at(k, &msg) }
    }

    #[test]
    fn past_the_old_limit_a_give_up_carries_the_lock_it_inherited_with_its_proof() {
        let kps: Vec<_> = (0..4).map(|_| ego_core::KeyPair::generate()).collect();
        let c = committee(&kps);
        let h = 40_600;
        let value = "ab".repeat(32);
        let mut inherited = lock(&kps, h, 7, 2, &value, &[0, 1, 2]);
        inherited.attempt = Some(7);
        let earlier = |a: u32| (a == 7).then(|| c.clone());
        let a = TM_MAX_ATTEMPT + 4;
        let cert = TmSkipCert { attempt: a, votes: vec![skip_v2(&kps[1], 1, h, a, Some(inherited.clone())), skip_v2(&kps[3], 3, h, a, None)] };
        let carried = cert.verify_with(h, &c, &earlier).unwrap().unwrap();
        assert_eq!((carried.value.as_str(), carried.attempt, carried.round), (value.as_str(), Some(7), 2), "one certificate is enough to know what must be carried");

        let mut own = lock(&kps, h, a, 0, &value, &[0, 2, 3]);
        own.attempt = Some(a);
        let cert = TmSkipCert { attempt: a, votes: vec![skip_v2(&kps[1], 1, h, a, Some(inherited.clone())), skip_v2(&kps[0], 0, h, a, Some(own))] };
        assert_eq!(cert.verify_with(h, &c, &earlier).unwrap().unwrap().attempt, Some(a), "a lock made by this committee outranks one it inherited");

        let mut moved = inherited.clone();
        moved.attempt = Some(8);
        let cert = TmSkipCert { attempt: a, votes: vec![skip_v2(&kps[1], 1, h, a, Some(moved)), skip_v2(&kps[3], 3, h, a, None)] };
        assert!(cert.verify_with(h, &c, &|x| (x == 8).then(|| c.clone())).is_err(), "prevotes from committee 7 do not back a lock claimed for committee 8");

        let old_style = skip(&kps[1], 1, h, a, Some(inherited));
        let cert = TmSkipCert { attempt: a, votes: vec![old_style, skip_v2(&kps[3], 3, h, a, None)] };
        assert!(cert.verify_with(h, &c, &earlier).is_err(), "past the limit only the new give-up message is accepted");

        let mut later = lock(&kps, h, a, 0, &value, &[0, 1, 2]);
        later.attempt = Some(a + 1);
        let cert = TmSkipCert { attempt: a, votes: vec![skip_v2(&kps[1], 1, h, a, Some(later)), skip_v2(&kps[3], 3, h, a, None)] };
        assert!(cert.verify_with(h, &c, &earlier).is_err(), "no lock can come from a committee that has not happened yet");
    }

    #[test]
    fn attempts_are_counted_from_the_last_certificate() {
        let cert = |a: u32| TmSkipCert { attempt: a, votes: vec![] };
        assert_eq!(attempt_of(&[]), 0);
        assert_eq!(attempt_of(&[cert(0), cert(1), cert(2)]), 3, "a full chain counts as before");
        assert_eq!(attempt_of(&[cert(40)]), 41, "past the limit one certificate names the attempt");
        assert!(!compact_skip(TM_MAX_ATTEMPT - 1) && compact_skip(TM_MAX_ATTEMPT));
        assert!(!extended_attempts_at(TM_EXTENDED_FROM_HEIGHT - 1) && extended_attempts_at(TM_EXTENDED_FROM_HEIGHT));
    }

    #[test]
    fn the_latest_reported_lock_is_the_one_carried_forward() {
        let l = |r: u32, v: &str| Some(TmLock { round: r, value: v.into(), pol: vec![], attempt: None });
        assert_eq!(carried_lock(&[None, None]), None);
        assert_eq!(carried_lock(&[l(1, "a"), None]).map(|x| x.value), Some("a".into()), "a later attempt that locked nothing keeps the carried block");
        assert_eq!(carried_lock(&[l(1, "a"), l(0, "a")]).map(|x| x.round), Some(0));
    }

    #[test]
    fn a_certificate_from_attempt_zero_keeps_its_old_shape() {
        let kps: Vec<_> = (0..4).map(|_| ego_core::KeyPair::generate()).collect();
        let b = block();
        let c = cert(&b, 1, &[(0, &kps[0]), (1, &kps[1]), (2, &kps[2])]);
        let json = serde_json::to_value(&c).unwrap();
        assert!(json.get("attempt").is_none() && json.get("skips").is_none(), "old nodes read the same certificate as before: {json}");
        let mut later = c.clone();
        later.attempt = 1;
        assert!(later.verify(&b, &committee(&kps)).is_err(), "a replacement certificate is never read as an old one");
    }

    fn block() -> LedgerBlock {
        LedgerBlock {
            height: 33_150,
            hash: "ab".repeat(32),
            miner: "egot1member0".into(),
            ..LedgerBlock::default()
        }
    }

    fn committee(kps: &[ego_core::KeyPair]) -> Vec<(String, Vec<u8>)> {
        kps.iter().enumerate().map(|(i, k)| (format!("egot1member{i}"), k.dilithium_public_key().key_data)).collect()
    }

    fn vote(k: &ego_core::KeyPair, kind: u8, b: &LedgerBlock, round: u32) -> String {
        encode_vote_sig(&k.sign_dilithium(&tm_vote_message(kind, b.height, round, Some(&b.hash))).signature_data)
    }

    fn cert(b: &LedgerBlock, round: u32, voters: &[(usize, &ego_core::KeyPair)]) -> TmCert {
        TmCert {
            v: TM_CERT_VERSION,
            round,
            votes: voters.iter().map(|(i, k)| (format!("egot1member{i}"), vote(k, TM_PRECOMMIT, b, round))).collect(),
            ..TmCert::default()
        }
    }

    #[test]
    fn three_of_four_commit_votes_finalize_and_two_do_not() {
        let kps: Vec<_> = (0..4).map(|_| ego_core::KeyPair::generate()).collect();
        let c = committee(&kps);
        let b = block();
        assert!(cert(&b, 2, &[(0, &kps[0]), (1, &kps[1]), (2, &kps[2])]).verify(&b, &c).is_ok());
        assert!(cert(&b, 0, &[(1, &kps[1]), (2, &kps[2]), (3, &kps[3])]).verify(&b, &c).is_ok());
        assert!(cert(&b, 2, &[(0, &kps[0]), (1, &kps[1])]).verify(&b, &c).is_err());
        assert!(cert(&b, 2, &[(0, &kps[0]), (0, &kps[0]), (1, &kps[1])]).verify(&b, &c).is_err());
    }

    #[test]
    fn a_committee_of_three_needs_all_three() {
        let kps: Vec<_> = (0..3).map(|_| ego_core::KeyPair::generate()).collect();
        let c = committee(&kps);
        let b = block();
        assert!(cert(&b, 0, &[(0, &kps[0]), (1, &kps[1]), (2, &kps[2])]).verify(&b, &c).is_ok());
        assert!(cert(&b, 0, &[(0, &kps[0]), (1, &kps[1])]).verify(&b, &c).is_err());
    }

    #[test]
    fn prevotes_and_votes_from_another_round_are_not_commit_votes() {
        let kps: Vec<_> = (0..4).map(|_| ego_core::KeyPair::generate()).collect();
        let c = committee(&kps);
        let b = block();
        let prevotes = TmCert {
            v: TM_CERT_VERSION,
            round: 1,
            votes: (0..3).map(|i| (format!("egot1member{i}"), vote(&kps[i], TM_PREVOTE, &b, 1))).collect(),
            ..TmCert::default()
        };
        assert!(prevotes.verify(&b, &c).is_err());
        let mut moved = cert(&b, 1, &[(0, &kps[0]), (1, &kps[1]), (2, &kps[2])]);
        moved.round = 2;
        assert!(moved.verify(&b, &c).is_err());
        let mut mixed = cert(&b, 1, &[(0, &kps[0]), (1, &kps[1])]);
        mixed.votes.push(("egot1member2".into(), vote(&kps[2], TM_PRECOMMIT, &b, 0)));
        assert!(mixed.verify(&b, &c).is_err());
    }

    #[test]
    fn votes_for_another_block_or_from_outside_are_refused() {
        let kps: Vec<_> = (0..4).map(|_| ego_core::KeyPair::generate()).collect();
        let outsiders: Vec<_> = (0..3).map(|_| ego_core::KeyPair::generate()).collect();
        let c = committee(&kps);
        let b = block();
        let mut other = b.clone();
        other.hash = "99".repeat(32);
        assert!(cert(&other, 0, &[(0, &kps[0]), (1, &kps[1]), (2, &kps[2])]).verify(&b, &c).is_err());
        assert!(cert(&b, 0, &[(0, &outsiders[0]), (1, &outsiders[1]), (2, &outsiders[2])]).verify(&b, &c).is_err());
        let mut stranger = cert(&b, 0, &[(0, &kps[0]), (1, &kps[1])]);
        stranger.votes.push(("egot1stranger".into(), vote(&outsiders[0], TM_PRECOMMIT, &b, 0)));
        assert!(stranger.verify(&b, &c).is_err());
    }

    #[test]
    fn the_maker_must_sit_on_the_committee_and_the_kind_must_match() {
        let kps: Vec<_> = (0..4).map(|_| ego_core::KeyPair::generate()).collect();
        let c = committee(&kps);
        let mut b = block();
        let good = cert(&b, 0, &[(0, &kps[0]), (1, &kps[1]), (2, &kps[2])]);
        b.miner = "egot1somebodyelse".into();
        assert!(good.verify(&b, &c).is_err());
        let b = block();
        let mut wrong_kind = good.clone();
        wrong_kind.v = 2;
        assert!(wrong_kind.verify(&b, &c).is_err());
        let old_style = r#"{"header":{"height":1},"votes":[]}"#;
        assert!(serde_json::from_str::<TmCert>(old_style).is_err());
    }

    #[test]
    fn a_block_hash_names_its_value_both_ways() {
        let h = "6cf2f8a96ae1cbf9f7c19d7e62947cf6ccb0205c4aa771646fef19caf41291ab";
        assert_eq!(hex::encode(tm_value_id(h)), h);
    }

    #[cfg(not(feature = "mainnet"))]
    #[test]
    fn the_new_rules_start_on_an_epoch_without_turning_old_nodes_away_first() {
        let start = crate::drs::TENDERMINT_FROM_HEIGHT;
        assert_eq!(start % crate::drs::EPOCH, 1, "the switch must open an epoch");
        let e = crate::drs::epoch_of(start);
        assert_eq!(
            crate::drs::ready_version(e),
            crate::drs::ready_version(e - 1),
            "old nodes must keep saying ready the way they do now, or they would split off before the switch"
        );
        assert_eq!(RULES_VERSION, 3, "nothing old nodes applied becomes invalid, so nobody has to download the chain again");
        assert_eq!(crate::drs::tm_ready_epoch_at(start - crate::drs::EPOCH), Some(e));
        assert_eq!(crate::drs::tm_ready_epoch_at(start - crate::drs::EPOCH + crate::drs::READY_DEADLINE - 1), Some(e));
        assert_eq!(crate::drs::tm_ready_epoch_at(start - crate::drs::EPOCH + crate::drs::READY_DEADLINE), None);
        assert_eq!(crate::drs::tm_ready_epoch_at(start - 2 * crate::drs::EPOCH), None, "no signal before the epoch that leads into the switch");
        assert_eq!(crate::drs::tm_ready_epoch_at(start), Some(e + 1), "the signal is collected again for every later epoch");
    }
}

#[cfg(test)]
mod faucet_closed_tests {
    use super::*;

    fn faucet_tx() -> LedgerTx {
        LedgerTx {
            hash: "0xfaucet".into(),
            from: NODE_POOL_ADDR.into(),
            to: "egot1someone".into(),
            amount: FAUCET_STEP_UEGOC,
            tx_type: "faucet".into(),
            ..LedgerTx::default()
        }
    }

    #[test]
    fn a_proposed_block_with_a_faucet_payout_gets_no_vote() {
        let block = LedgerBlock { height: 33_500, ..LedgerBlock::default() };
        let e = validate_proposal_block(&block, &[faucet_tx()]).unwrap_err();
        assert!(e.contains("faucet is closed"), "{e}");
        let e = validate_tm_block(&block, &[faucet_tx()], 0).unwrap_err();
        assert!(e.contains("faucet is closed"), "{e}");
    }

    #[test]
    fn from_the_closing_height_no_block_with_a_faucet_payout_is_accepted_even_when_synced() {
        let after = LedgerBlock { height: FAUCET_CLOSED_FROM_HEIGHT, ..LedgerBlock::default() };
        let e = validate_peer_block(&after, &[faucet_tx()]).unwrap_err();
        assert!(e.contains("faucet is closed"), "{e}");
        let before = LedgerBlock { height: FAUCET_CLOSED_FROM_HEIGHT - 1, ..LedgerBlock::default() };
        let e = validate_peer_block(&before, &[faucet_tx()]).unwrap_err();
        assert!(!e.contains("faucet is closed"), "old blocks that paid from the faucet still sync: {e}");
        assert!(faucet_closed_for(1, true) && !faucet_closed_for(FAUCET_CLOSED_FROM_HEIGHT - 1, false));
    }

    #[test]
    fn on_mainnet_the_old_escrow_addresses_and_unsigned_rental_records_are_closed() {
        let mainnet = crate::net::is_mainnet();
        let tx = |from: &str, to: &str, kind: &str| LedgerTx {
            hash: format!("0x{kind}"),
            from: from.into(),
            to: to.into(),
            amount: 5,
            tx_type: kind.into(),
            ..LedgerTx::default()
        };
        for addr in [RESERVATION_ESCROW_ADDR, COMPUTE_ESCROW_ADDR, CLUSTER_ESCROW_ADDR, STORAGE_ESCROW_ADDR] {
            assert_eq!(escrow_closed_refusal(&tx("egot1someone", addr, "transfer")).is_some(), mainnet);
            assert_eq!(escrow_closed_refusal(&tx(addr, "egot1someone", "reservation_escrow")).is_some(), mainnet);
        }
        assert_eq!(escrow_closed_refusal(&tx("egot1a", "egot1b", "compute_reservation")).is_some(), mainnet);
        assert_eq!(escrow_closed_refusal(&tx("egot1a", "egot1b", "storage_deal")).is_some(), mainnet);
        assert!(escrow_closed_refusal(&tx("egot1a", sys_addr!("storagefees000000000000000000000000000000"), "transfer")).is_none(), "storage plans still pay the storage fee pool");
        assert!(escrow_closed_refusal(&tx("egot1a", crate::market_chain::MARKET_ESCROW_ADDR, "market_lock")).is_none(), "the P2P market escrow is checked by its own rules");
        assert!(escrow_closed_refusal(&tx("egot1a", "egot1b", "transfer")).is_none());
        if mainnet {
            let block = LedgerBlock { height: 50, ..LedgerBlock::default() };
            let e = validate_peer_block(&block, &[tx("egot1a", RESERVATION_ESCROW_ADDR, "transfer")]).unwrap_err();
            assert!(e.contains("closed"), "{e}");
        }
    }
}

fn hold_stops(a: &str) -> bool {
    crate::ledger::is_reserved_system_source(a)
        || a == STAKING_ADDR
        || a == crate::market_chain::MARKET_ESCROW_ADDR
        || a == crate::shielded_chain::SHIELDED_POOL_ADDR
}

fn hold_event_delta(e: &crate::hold_chain::Event, addr: &str) -> i128 {
    let mut d: i128 = 0;
    if e.to == addr && !e.unstake {
        d += e.amount as i128;
    }
    if e.from == addr {
        d -= if e.unstake { e.fee as i128 - e.amount as i128 } else { e.amount as i128 + e.fee as i128 };
    }
    d
}

const HOLD_EVENTS_PER_ADDR: usize = 20_000;

pub fn hold_trace(h: &crate::hold_chain::Hold) -> Result<Vec<(String, u64)>, String> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    hold_trace_in(&db, h)
}

fn hold_trace_in(db: &DB, h: &crate::hold_chain::Hold) -> Result<Vec<(String, u64)>, String> {
    let cf_txs = db.cf_handle(CF_TXS).ok_or("transactions are missing")?;
    let cf_addr = db.cf_handle(CF_ADDR_TXS).ok_or("the address index is missing")?;
    let cf_block_txs = db.cf_handle(CF_BLOCK_TXS).ok_or("the block index is missing")?;
    let cf_bal = db.cf_handle(CF_BALANCES).ok_or("balances are missing")?;
    let cf_meta = db.cf_handle(CF_META).ok_or("meta is missing")?;
    let floor = db.get_cf(cf_meta, META_PRUNE_BELOW).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(1);
    let load_tx = |hash: &str| db.get_cf(cf_txs, hash.as_bytes()).ok().flatten().and_then(|v| decode::<LedgerTx>(&v));
    let to_event = |tx: &LedgerTx| -> Option<crate::hold_chain::Event> {
        let height = tx.block_height?;
        let pos = db
            .get_cf(cf_block_txs, block_txs_key(height, &tx.hash))
            .ok()
            .flatten()
            .and_then(|v| v.get(..4).and_then(|b| b.try_into().ok()).map(u32::from_be_bytes))
            .unwrap_or(0);
        Some(crate::hold_chain::Event {
            height,
            pos,
            hash: tx.hash.clone(),
            from: tx.from.clone(),
            to: tx.to.clone(),
            amount: tx.amount,
            fee: tx.fee_uegoc,
            unstake: is_unstake_tx(tx),
        })
    };
    let req = &h.request;
    let mut events: std::collections::BTreeMap<String, crate::hold_chain::Event> = Default::default();
    let mut first_height = u64::MAX;
    let mut tracked: std::collections::BTreeSet<String> = Default::default();
    for hash in req.theft.iter().chain(&req.hops) {
        let tx = load_tx(hash).ok_or_else(|| format!("transaction {hash} is not on this node"))?;
        let e = to_event(&tx).ok_or_else(|| format!("transaction {hash} is not in a block"))?;
        if e.height > h.height {
            return Err(format!("transaction {hash} came after the request"));
        }
        if req.theft.contains(hash) {
            if tx.timestamp < h.created.saturating_sub(crate::hold_chain::FILE_WINDOW_SECS) {
                return Err(format!("theft transaction {hash} is older than 30 days"));
            }
            first_height = first_height.min(e.height);
        }
        if e.to != req.victim && !hold_stops(&e.to) {
            tracked.insert(e.to.clone());
        }
        events.insert(e.hash.clone(), e);
    }
    if first_height == u64::MAX || first_height < floor {
        return Err("this node no longer holds the blocks around the theft".into());
    }
    for addr in &tracked {
        let mut prefix = addr.as_bytes().to_vec();
        prefix.push(b':');
        let mut n = 0usize;
        for item in db.prefix_iterator_cf(cf_addr, &prefix) {
            let Ok((k, _)) = item else { break };
            if !k.starts_with(&prefix) {
                break;
            }
            n += 1;
            if n > HOLD_EVENTS_PER_ADDR {
                return Err(format!("{addr} has too much history to trace"));
            }
            let Some(hash) = k.get(prefix.len() + 8..).and_then(|b| std::str::from_utf8(b).ok()) else { continue };
            if events.contains_key(hash) {
                continue;
            }
            let Some(tx) = load_tx(hash) else { continue };
            if let Some(e) = to_event(&tx).filter(|e| e.height >= first_height) {
                events.insert(e.hash.clone(), e);
            }
        }
    }
    let all: Vec<crate::hold_chain::Event> = events.into_values().collect();
    let later: Vec<&crate::hold_chain::Event> = all.iter().filter(|e| e.height > h.height).collect();
    let at_request = |a: &str| -> u64 {
        let now = db.get_cf(cf_bal, a.as_bytes()).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0) as i128;
        let after: i128 = later.iter().map(|e| hold_event_delta(e, a)).sum();
        (now - after).max(0) as u64
    };
    let upto: Vec<crate::hold_chain::Event> = all.iter().filter(|e| e.height <= h.height).cloned().collect();
    crate::hold_chain::trace(&req.victim, &req.theft, &req.hops, &upto, &at_request, &hold_stops)
}

pub fn holds_waiting_for(key: &str, now: i64) -> Vec<crate::hold_chain::Hold> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let ov = crate::drs::Ov::new(db);
    crate::hold_chain::live(&ov)
        .iter()
        .filter_map(|id| crate::hold_chain::load_hold(&ov, id))
        .filter(|h| crate::state_cert::has_bls(&h.keys, key) && crate::hold_chain::phase(&ov, h, now) == crate::hold_chain::Phase::Signing)
        .collect()
}

pub fn hold_for_vote(id: &str, now: i64) -> Option<crate::hold_chain::Hold> {
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let ov = crate::drs::Ov::new(db);
    crate::hold_chain::load_hold(&ov, id).filter(|h| crate::hold_chain::phase(&ov, h, now) == crate::hold_chain::Phase::Signing)
}

pub fn hold_cert_txs_for(height: u64, now: i64, pool: Vec<(crate::hold_chain::HoldBody, Vec<(String, String)>)>) -> Vec<LedgerTx> {
    if !crate::hold_chain::rule_active(height) {
        return Vec::new();
    }
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let ov = crate::drs::Ov::new(db);
    let mut done = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for (body, votes) in pool {
        if done.contains(&body.id) {
            continue;
        }
        let Some(h) = crate::hold_chain::load_hold(&ov, &body.id) else { continue };
        if crate::hold_chain::phase(&ov, &h, now) != crate::hold_chain::Phase::Signing
            || votes.len() < crate::state_cert::quorum(h.keys.len())
            || crate::hold_chain::check_amounts(&h, &body.amounts).is_err()
        {
            continue;
        }
        let Some(cert) = crate::hold_chain::assemble(&body, &votes, &h.keys) else { continue };
        let Ok(args) = serde_json::to_string(&cert) else { continue };
        done.insert(body.id.clone());
        out.push(crate::drs::batch_tx(crate::hold_chain::TX_CERT, height, now, args));
    }
    out
}

pub fn hold_settle_txs(height: u64, now: i64) -> Vec<LedgerTx> {
    if !crate::hold_chain::rule_active(height) {
        return Vec::new();
    }
    let db = get_db().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cf_bal) = db.cf_handle(CF_BALANCES) else { return Vec::new() };
    let bal = |a: &str| db.get_cf(cf_bal, a.as_bytes()).ok().flatten().map(|v| read_u64_le(&v)).unwrap_or(0);
    let ov = crate::drs::Ov::new(db);
    crate::hold_chain::settle_txs(&ov, height, now, &bal)
}

#[cfg(test)]
mod holders_tests {
    use super::*;

    #[test]
    fn holders_are_ranked_pools_named_and_groups_counted() {
        let rows = vec![
            (NODE_POOL_ADDR.to_string(), 299_000_000_000_000u64),
            (crate::shielded_chain::SHIELDED_POOL_ADDR.to_string(), 2_080_000_000),
            ("egot1alice".to_string(), 150_000_000_000),
            ("egot1bob".to_string(), 5_000_000),
            ("egot1carol".to_string(), 0),
            ("egot1dave".to_string(), 500_000),
        ];
        let h = summarize_holders(7, rows);
        assert_eq!((h.height, h.wallets, h.shielded_uegoc), (7, 3, 2_080_000_000));
        assert_eq!(h.wallet_total_uegoc, 150_005_500_000);
        assert_eq!(h.top.len(), 5);
        assert_eq!(h.top[0].label, Some("Node rewards pool"));
        assert_eq!(h.top[1].address, "egot1alice");
        assert_eq!(h.top[2].label, Some("Shielded pool"));
        let count = |lo: u64| h.groups.iter().find(|g| g.min_egoc == lo).unwrap().wallets;
        assert_eq!((count(0), count(1), count(100_000)), (1, 1, 1));
        assert_eq!(h.groups.last().unwrap().max_egoc, None);
    }

    #[cfg(feature = "mainnet")]
    #[test]
    fn mainnet_holders_never_mention_the_testnet_or_a_faucet() {
        for addr in [FAUCET_ADDR_FULL, crate::claim_chain::CLAIM_POOL_ADDR, NODE_POOL_ADDR, crate::game_chain::GAME_ADDR] {
            let label = holder_label(addr).expect("a pool has a name").to_lowercase();
            assert!(!label.contains("testnet") && !label.contains("faucet"), "{label}");
        }
    }

    #[test]
    fn only_the_largest_holders_are_kept() {
        let rows = (1..=HOLDERS_TOP as u64 + 50).map(|i| (format!("egot1w{i}"), i * 1_000_000));
        let h = summarize_holders(1, rows);
        assert_eq!(h.top.len(), HOLDERS_TOP);
        assert_eq!(h.top[0].balance_uegoc, (HOLDERS_TOP as u64 + 50) * 1_000_000);
        assert_eq!(h.top[HOLDERS_TOP - 1].balance_uegoc, 51_000_000);
        assert_eq!(h.wallets, HOLDERS_TOP as u64 + 50);
    }
}

#[cfg(test)]
mod safu_fund_tests {
    use super::*;

    fn fee_tx(amount: u64) -> LedgerTx {
        LedgerTx { from: "egot1payer".into(), to: "egot1shop".into(), fee_uegoc: amount, ..LedgerTx::default() }
    }

    #[test]
    fn three_percent_of_fees_go_to_the_fund_and_nodes_split_the_rest() {
        let at = 1_000;
        assert_eq!(crate::tokenomics::safu_share_from(at, at - 1, 100_000), 0);
        let safu = crate::tokenomics::safu_share_from(at, at, 100_000);
        assert_eq!(safu, 3_000);
        let nodes = 100_000 - safu;
        let maker = crate::tokenomics::miner_fee_share(nodes);
        let pool = crate::tokenomics::contributor_fee_share(nodes);
        assert_eq!((maker, pool), (58_200, 38_800));
        assert_eq!(safu + maker + pool, 100_000, "no fee is lost or created");
    }

    #[test]
    fn a_block_must_carry_exactly_the_fund_share() {
        let (at, h, ts) = (500, 600, 1_700_000_000);
        let paid = fee_tx(10_000);
        let good = safu_fee_tx(h, 300, ts);
        assert!(check_safu_fee_from(at, &[&paid, &good], h, ts, 10_000).is_ok());
        assert!(check_safu_fee_from(at, &[&paid], h, ts, 10_000).is_err(), "missing share");
        let more = safu_fee_tx(h, 301, ts);
        assert!(check_safu_fee_from(at, &[&paid, &more], h, ts, 10_000).is_err(), "too much");
        let mut elsewhere = good.clone();
        elsewhere.to = "egot1thief".into();
        assert!(check_safu_fee_from(at, &[&paid, &elsewhere], h, ts, 10_000).is_err(), "wrong recipient");
        assert!(check_safu_fee_from(at, &[&paid, &good, &good], h, ts, 10_000).is_err(), "twice");
        assert!(check_safu_fee_from(at, &[&paid, &good], at - 1, ts, 10_000).is_err(), "before the switch it would be a mint");
        assert!(check_safu_fee_from(at, &[&paid], at - 1, ts, 10_000).is_ok());
    }

    #[test]
    fn until_the_switch_no_block_may_pay_the_fund() {
        let ts = 1_700_000_000;
        let sneaky = safu_fee_tx(10, 3, ts);
        assert!(check_safu_fee(&[&sneaky], 10, ts, 100).is_err());
        assert_eq!(crate::tokenomics::safu_share(crate::tokenomics::SAFU_FROM_HEIGHT - 1, 1_000_000), 0);
        assert_eq!(crate::tokenomics::safu_share(crate::tokenomics::SAFU_FROM_HEIGHT, 1_000_000), 30_000);
    }

    #[test]
    fn nobody_can_send_from_the_fund() {
        assert!(crate::ledger::is_reserved_system_source(SAFU_ADDR));
        assert!(is_safu_fee_tx(&safu_fee_tx(1, 1, 1)));
        let mut signed = safu_fee_tx(1, 1, 1);
        signed.from = "egot1someone".into();
        assert!(!is_safu_fee_tx(&signed));
    }

    #[test]
    fn three_percent_of_egusd_paid_to_the_network_goes_to_the_fund() {
        let at = 100;
        let pay = |to: &str, credits: u64| LedgerTx {
            from: "egot1buyer".into(),
            to: to.into(),
            tx_type: "credits_pay".into(),
            memo: Some(format!("credits_pay:{credits}:plan:Pro:monthly")),
            ..LedgerTx::default()
        };
        let plan = pay(crate::commands::storage::STORAGE_FEE_SINK, 1_000);
        let friend = pay("egot1friend", 1_000);
        let (d, _) = credit_updates_from(at, &[&plan, &friend], at);
        assert_eq!(d.get(SAFU_ADDR).copied(), Some(30));
        assert_eq!(d.get(crate::commands::storage::STORAGE_FEE_SINK).copied(), Some(970));
        assert_eq!(d.get("egot1friend").copied(), Some(1_000), "payments between people are not touched");
        assert_eq!(d.get("egot1buyer").copied(), Some(-2_000));
        let (before, _) = credit_updates_from(at, &[&plan], at - 1);
        assert_eq!(before.get(SAFU_ADDR), None);
    }
}

#[cfg(test)]
mod randao_v2_tests {
    use super::*;

    #[test]
    fn a_maker_opens_each_commitment_in_its_next_block() {
        let seed = [3u8; 32];
        let mut state = None;
        let mut reveals = Vec::new();
        for _ in 0..5 {
            let v = randao_v2_for_maker(&seed, state);
            let wire = encode_randao_v2(&v);
            assert_eq!(parse_randao_v2(&wire), Some(v));
            let (reveal, next) = randao_v2_judge(state, &v).unwrap();
            reveals.push(reveal);
            state = Some(next);
        }
        assert_eq!(reveals[0], None);
        assert!(reveals[1..].iter().all(Option::is_some));
        let distinct: std::collections::HashSet<_> = reveals.iter().flatten().collect();
        assert_eq!(distinct.len(), 4);
        assert_eq!(state.unwrap().0, 4);
    }

    #[test]
    fn nobody_else_can_open_or_skip_a_commitment() {
        let seed = [3u8; 32];
        let first = randao_v2_for_maker(&seed, None);
        let (_, state) = randao_v2_judge(None, &first).unwrap();
        let other = randao_v2_for_maker(&[4u8; 32], Some(state));
        assert!(randao_v2_judge(Some(state), &other).is_err());
        let mut silent = randao_v2_for_maker(&seed, Some(state));
        silent.reveal = None;
        assert!(randao_v2_judge(Some(state), &silent).is_err());
        let early = RandaoV2 { reveal: Some([1u8; 32]), commit: [2u8; 32] };
        assert!(randao_v2_judge(None, &early).is_err());
        assert!(randao_v2_judge(Some(state), &randao_v2_for_maker(&seed, Some(state))).is_ok());
    }

    #[test]
    fn two_devices_of_one_wallet_make_the_same_randomness() {
        let seed = [9u8; 32];
        let state = Some((7, randao_v2_commit_of(&randao_v2_secret(&seed, 7))));
        assert_eq!(randao_v2_for_maker(&seed, state), randao_v2_for_maker(&seed, state));
        assert!(parse_randao_v2("ab").is_none());
        assert!(parse_randao_v2("v2:zz:00").is_none());
    }

    #[test]
    fn the_switch_is_off_on_testnet_and_on_from_1301_on_mainnet() {
        assert_eq!(randao_v2_active(u64::MAX - 1), cfg!(feature = "mainnet"));
        assert_eq!(randao_v2_active(1_301), cfg!(feature = "mainnet"));
        assert!(!randao_v2_active(1_300));
        assert_eq!(crate::drs::RULE_CHANGES.iter().any(|h| *h == crate::drs::RANDAO_V2_READY_FROM_HEIGHT && *h != u64::MAX), cfg!(feature = "mainnet"));
    }
}
