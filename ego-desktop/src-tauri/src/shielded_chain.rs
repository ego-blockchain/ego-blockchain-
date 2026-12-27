use crate::chain_db::{self, decode, encode, read_u64_le, u64_le, CF_BALANCES, CF_META};
use crate::ledger::LedgerTx;
use crate::shielded::{
    from_digest, is_denomination, leaf_for, recipient_digest, to_digest, verify_proof_bytes,
    DENOMINATIONS_UEGOC, POOL_TREE_DEPTH, ROOT_HISTORY,
};
use ego_stark::merkle::IncrementalTree;
use rocksdb::{Direction, IteratorMode, WriteBatch, DB};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

pub const SHIELDED_POOL_ADDR: &str = sys_addr!("shieldedpool000000000000000000000000000");
pub const FEATURE_SHIELDED_POOL: &str = "shielded_pool";
pub const TX_SHIELD: &str = "shield";
pub const TX_UNSHIELD: &str = "unshield";

const MEMO_PREFIX: &str = "shield:";
const HASH_PREFIX: &[u8] = b"ego/unshield/v1:";
const KEY_STATE: &[u8] = b"shielded:state";
const KEY_LEAF: &[u8] = b"shielded:leaf:";
const KEY_CIDX: &[u8] = b"shielded:cidx:";
const KEY_NF: &[u8] = b"shielded:nf:";
const KEY_HIST: &[u8] = b"shielded:hist:";
const HIST_KEEP_BLOCKS: u64 = 256;
const REBUILD_TRIES: u32 = 5;

pub fn rule_active(height: u64) -> bool {
    if let Ok(v) = std::env::var("EGO_SHIELDED_POOL_HEIGHT") {
        if let Ok(h) = v.parse::<u64>() {
            return height >= h;
        }
    }
    if chain_db::is_feature_enabled(FEATURE_SHIELDED_POOL) {
        return true;
    }
    !matches!(
        std::env::var("EGO_SHIELDED_POOL").as_deref().map(str::trim),
        Ok("0") | Ok("off") | Ok("OFF") | Ok("false") | Ok("False")
    )
}

pub fn rule_active_at_tip() -> bool {
    rule_active(chain_db::local_chain_height().saturating_add(1))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PoolState {
    pub depth: u8,
    pub next_index: u64,
    pub frontier: Vec<[u8; 32]>,
    pub root: [u8; 32],
    pub recent_roots: Vec<[u8; 32]>,
    pub balance_uegoc: u64,
    #[serde(default)]
    pub outstanding: Vec<u64>,
    #[serde(default)]
    pub stray_uegoc: u64,
}

pub fn denomination_index(amount_uegoc: u64) -> Option<usize> {
    DENOMINATIONS_UEGOC.iter().position(|d| *d == amount_uegoc)
}

impl PoolState {
    pub fn empty() -> Self {
        let t = IncrementalTree::new(POOL_TREE_DEPTH);
        let root = from_digest(&t.root());
        Self {
            depth: POOL_TREE_DEPTH as u8,
            next_index: 0,
            frontier: t.frontier().iter().map(from_digest).collect(),
            root,
            recent_roots: vec![root],
            balance_uegoc: 0,
            outstanding: vec![0; DENOMINATIONS_UEGOC.len()],
            stray_uegoc: 0,
        }
    }

    fn normalise(&mut self) {
        if self.outstanding.len() != DENOMINATIONS_UEGOC.len() {
            self.outstanding.resize(DENOMINATIONS_UEGOC.len(), 0);
        }
    }

    pub fn note_added(&mut self, amount_uegoc: u64) {
        self.normalise();
        if let Some(i) = denomination_index(amount_uegoc) {
            self.outstanding[i] = self.outstanding[i].saturating_add(1);
        }
    }

    pub fn note_spent(&mut self, amount_uegoc: u64) -> bool {
        self.normalise();
        match denomination_index(amount_uegoc) {
            Some(i) if self.outstanding[i] > 0 => {
                self.outstanding[i] -= 1;
                true
            }
            _ => false,
        }
    }

    pub fn has_note(&self, amount_uegoc: u64) -> bool {
        denomination_index(amount_uegoc)
            .and_then(|i| self.outstanding.get(i))
            .is_some_and(|n| *n > 0)
    }

    pub fn strand(&mut self, amount_uegoc: u64) {
        self.stray_uegoc = self.stray_uegoc.saturating_add(amount_uegoc);
    }

    pub fn accounted_uegoc(&self) -> u64 {
        self.balance_uegoc.saturating_add(self.stray_uegoc)
    }

    pub fn counted_uegoc(&self) -> u128 {
        self.outstanding
            .iter()
            .zip(DENOMINATIONS_UEGOC.iter())
            .map(|(n, d)| *n as u128 * *d as u128)
            .sum()
    }

    pub fn capacity(&self) -> u64 {
        1u64 << self.depth
    }

    pub fn is_full(&self) -> bool {
        self.next_index >= self.capacity()
    }

    pub fn is_known_root(&self, root: &[u8; 32]) -> bool {
        self.recent_roots.contains(root)
    }

    fn tree(&self) -> Result<IncrementalTree, String> {
        IncrementalTree::from_parts(
            self.depth as usize,
            self.next_index as usize,
            self.frontier.iter().map(|f| to_digest(f)).collect::<Result<Vec<_>, _>>()?,
            to_digest(&self.root)?,
        )
    }

    pub fn insert(&mut self, leaf: [u8; 32]) -> Result<u64, String> {
        let mut t = self.tree()?;
        let index = t.insert(to_digest(&leaf)?)?;
        let (_, next, frontier, root) = t.parts();
        self.next_index = next as u64;
        self.frontier = frontier.iter().map(from_digest).collect();
        self.root = from_digest(&root);
        self.recent_roots.push(self.root);
        if self.recent_roots.len() > ROOT_HISTORY {
            self.recent_roots.remove(0);
        }
        Ok(index as u64)
    }
}

fn key(prefix: &[u8], suffix: &[u8]) -> Vec<u8> {
    let mut k = Vec::with_capacity(prefix.len() + suffix.len());
    k.extend_from_slice(prefix);
    k.extend_from_slice(suffix);
    k
}

fn leaf_key(index: u64) -> Vec<u8> {
    key(KEY_LEAF, &index.to_be_bytes())
}

fn cidx_key(commitment: &[u8; 32]) -> Vec<u8> {
    key(KEY_CIDX, commitment)
}

fn nf_key(nullifier: &[u8; 32]) -> Vec<u8> {
    key(KEY_NF, nullifier)
}

fn hist_key(height: u64) -> Vec<u8> {
    key(KEY_HIST, &height.to_be_bytes())
}

fn read_state(db: &DB) -> PoolState {
    let mut state = db
        .cf_handle(CF_META)
        .and_then(|cf| db.get_cf(cf, KEY_STATE).ok().flatten())
        .and_then(|v| decode::<PoolState>(&v))
        .unwrap_or_else(PoolState::empty);
    state.normalise();
    state
}

fn leaf_index_in(db: &DB, commitment: &[u8; 32]) -> Option<u64> {
    let cf = db.cf_handle(CF_META)?;
    let v = db.get_cf(cf, cidx_key(commitment)).ok().flatten()?;
    let bytes: [u8; 8] = v.as_slice().try_into().ok()?;
    Some(u64::from_be_bytes(bytes))
}

fn nullifier_spent_in(db: &DB, nullifier: &[u8; 32]) -> bool {
    db.cf_handle(CF_META)
        .and_then(|cf| db.get_cf(cf, nf_key(nullifier)).ok().flatten())
        .is_some()
}

pub fn state() -> PoolState {
    let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
    read_state(db)
}

pub fn leaf_index_of(commitment: &[u8; 32]) -> Option<u64> {
    let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
    leaf_index_in(db, commitment)
}

pub fn leaf_at(index: u64) -> Option<[u8; 32]> {
    let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_META)?;
    let v = db.get_cf(cf, leaf_key(index)).ok().flatten()?;
    v.as_slice().try_into().ok()
}

pub fn is_nullifier_spent(nullifier: &[u8; 32]) -> bool {
    let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
    nullifier_spent_in(db, nullifier)
}

pub fn leaves() -> Vec<[u8; 32]> {
    let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cf) = db.cf_handle(CF_META) else { return vec![] };
    let mut out = Vec::new();
    for item in db.iterator_cf(cf, IteratorMode::From(KEY_LEAF, Direction::Forward)) {
        let Ok((k, v)) = item else { break };
        if !k.starts_with(KEY_LEAF) {
            break;
        }
        if let Ok(leaf) = <[u8; 32]>::try_from(v.as_ref()) {
            out.push(leaf);
        }
    }
    out
}

pub fn leaves_from(from: u64, limit: usize) -> Vec<[u8; 32]> {
    let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cf) = db.cf_handle(CF_META) else { return vec![] };
    let mut out = Vec::new();
    let mut expected = from;
    for item in db.iterator_cf(cf, IteratorMode::From(&leaf_key(from), Direction::Forward)) {
        if out.len() >= limit {
            break;
        }
        let Ok((k, v)) = item else { break };
        if k.as_ref() != leaf_key(expected).as_slice() {
            break;
        }
        let Ok(leaf) = <[u8; 32]>::try_from(v.as_ref()) else { break };
        out.push(leaf);
        expected += 1;
    }
    out
}

pub fn deposit_is_proposable(
    height: u64,
    tx: &LedgerTx,
    seen_commitments: &mut HashSet<[u8; 32]>,
) -> Result<(), String> {
    if !rule_active(height) {
        return Err("the shielded pool is not active at this height".into());
    }
    let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
    let state = read_state(db);
    validate_deposit_in(db, &state, tx, seen_commitments)
}

/// Serialises every write to the pool. `chain_db`'s `lock()` hands out a shared `&DB`
/// rather than taking a mutex, so a background rebuild would otherwise interleave with a
/// block being applied and leave the tree and the balance describing different histories.
fn pool_write_lock() -> &'static std::sync::Mutex<()> {
    static L: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    L.get_or_init(|| std::sync::Mutex::new(()))
}

pub fn rebuild_from_chain() -> Result<PoolState, String> {
    for _ in 0..REBUILD_TRIES {
        if let Some(state) = rebuild_at_tip()? {
            return Ok(state);
        }
    }
    Err("new blocks kept arriving while the pool was being checked".into())
}

fn rebuild_at_tip() -> Result<Option<PoolState>, String> {
    let floor = chain_db::pruned_below();
    if floor > 1 {
        return Err(format!(
            "this node holds no blocks below {floor}, so the pool cannot be rebuilt from its own history"
        ));
    }
    let tip = {
        let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
        chain_db::local_chain_height_in(&db)
    };
    let _guard = pool_write_lock().lock().unwrap_or_else(|e| e.into_inner());
    // Replaying a history with holes in it produces a confident wrong answer: the deposits
    // that were pruned away simply do not appear, so the pool concludes it holds nothing
    // and overwrites a state that was correct. Refusing leaves the existing state alone.
    if let Some(missing) = chain_db::first_missing_height(tip) {
        return Err(format!(
            "block {missing} is not on this node, so replaying the chain would undercount the pool"
        ));
    }
    let mut replay = PoolReplay::new();

    for height in 1..=tip {
        let txs = chain_db::get_txs_for_block(height);
        // Having the block is not the same as having everything in it. A block whose index
        // lists fewer transactions than the block itself claims replays as a block that
        // never carried them: the deposits are all found, the withdrawals that spent them
        // are not, and the pool concludes it holds far more than its address does. Refusing
        // leaves the existing state alone, which is the only honest answer when the history
        // this node can read is not the history that was applied.
        if let Some(claimed) = chain_db::block_tx_count_at(height) {
            if (txs.len() as u64) < claimed {
                return Err(format!(
                    "block {height} says it carries {claimed} transaction(s) but this node can                      read {}, so replaying the chain would miss what they did to the pool",
                    txs.len()
                ));
            }
        }
        replay.add(height, &txs)?;
    }

    let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
    if chain_db::local_chain_height_in(&db) != tip {
        return Ok(None);
    }
    replay.store(&db)?;
    Ok(Some(replay.state))
}

struct PoolReplay {
    state: PoolState,
    entries: BTreeMap<Vec<u8>, Vec<u8>>,
    seen_commitments: HashSet<[u8; 32]>,
    seen_nullifiers: HashSet<[u8; 32]>,
}

impl PoolReplay {
    fn new() -> Self {
        Self {
            state: PoolState::empty(),
            entries: BTreeMap::new(),
            seen_commitments: HashSet::new(),
            seen_nullifiers: HashSet::new(),
        }
    }

    fn add(&mut self, height: u64, txs: &[LedgerTx]) -> Result<(), String> {
        for tx in txs {
            if is_deposit(tx) {
                let Some(commitment) = parse_shield_memo(&tx.memo) else {
                    self.state.strand(tx.amount);
                    continue;
                };
                if !is_denomination(tx.amount) || !self.seen_commitments.insert(commitment) {
                    self.state.strand(tx.amount);
                    continue;
                }
                let leaf = leaf_for(&commitment, tx.amount);
                let index = self.state.insert(leaf)?;
                self.entries.insert(leaf_key(index), leaf.to_vec());
                self.entries.insert(cidx_key(&commitment), index.to_be_bytes().to_vec());
                self.state.balance_uegoc = self.state.balance_uegoc.saturating_add(tx.amount);
                self.state.note_added(tx.amount);
            } else if is_unshield(tx) {
                let Ok(body) = parse_unshield_body(&tx.call_args) else { continue };
                let nullifiers = unshield_nullifiers(tx);
                if nullifiers.iter().any(|n| self.seen_nullifiers.contains(n)) {
                    continue;
                }
                for n in nullifiers {
                    self.seen_nullifiers.insert(n);
                    self.entries.insert(nf_key(&n), u64_le(height).to_vec());
                }
                for sp in &body.spends {
                    self.state.note_spent(sp.amount_uegoc);
                }
                self.state.balance_uegoc = self.state.balance_uegoc.saturating_sub(tx.amount);
            }
        }
        Ok(())
    }

    fn store(&self, db: &DB) -> Result<(), String> {
        let Some(cf) = db.cf_handle(CF_META) else { return Err("no meta column family".into()) };
        let mut batch = WriteBatch::default();
        for prefix in [KEY_LEAF, KEY_CIDX] {
            for item in db.iterator_cf(cf, IteratorMode::From(prefix, Direction::Forward)) {
                let Ok((k, _)) = item else { break };
                if !k.starts_with(prefix) {
                    break;
                }
                if !self.entries.contains_key(k.as_ref()) {
                    batch.delete_cf(cf, k.as_ref());
                }
            }
        }
        for (k, v) in &self.entries {
            if db.get_cf(cf, k).ok().flatten().as_ref() != Some(v) {
                batch.put_cf(cf, k, v);
            }
        }
        if read_state(db) != self.state || self.state == PoolState::empty() {
            put_state(cf, &mut batch, &self.state);
        }
        db.write(batch).map_err(|e| format!("pool rebuild write: {e}"))
    }
}

fn put_state(cf: &rocksdb::ColumnFamily, batch: &mut WriteBatch, state: &PoolState) {
    if *state == PoolState::empty() {
        batch.delete_cf(cf, KEY_STATE);
    } else {
        batch.put_cf(cf, KEY_STATE, encode(state));
    }
}

pub struct PoolRepair {
    pub leaves_before: u64,
    pub leaves_after: u64,
    pub changed: bool,
}

pub fn verify_from_state() -> Result<u64, String> {
    let (st, leaves, on_chain) = {
        let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
        let st = read_state(&db);
        let Some(cf) = db.cf_handle(CF_META) else { return Err("no state column".into()) };
        let mut leaves: Vec<[u8; 32]> = Vec::with_capacity(st.next_index as usize);
        for item in db.iterator_cf(cf, IteratorMode::From(KEY_LEAF, Direction::Forward)) {
            let Ok((k, v)) = item else { break };
            if !k.starts_with(KEY_LEAF) {
                break;
            }
            if k.as_ref() != leaf_key(leaves.len() as u64).as_slice() {
                return Err(format!("leaf {} is missing from the pool", leaves.len()));
            }
            let leaf = <[u8; 32]>::try_from(v.as_ref()).map_err(|_| format!("leaf {} is malformed", leaves.len()))?;
            leaves.push(leaf);
        }
        (st, leaves, pool_address_balance(&db))
    };
    if leaves.len() as u64 != st.next_index {
        return Err(format!("the pool records {} leaves but holds {}", st.next_index, leaves.len()));
    }
    let mut t = IncrementalTree::new(st.depth as usize);
    for l in &leaves {
        t.insert(to_digest(l)?)?;
    }
    if from_digest(&t.root()) != st.root {
        return Err("the pool's leaves do not rebuild its root".into());
    }
    let frontier: Vec<[u8; 32]> = t.frontier().iter().map(from_digest).collect();
    if frontier != st.frontier {
        return Err("the pool's leaves do not rebuild its frontier".into());
    }
    if st.accounted_uegoc() != on_chain {
        return Err(format!("the pool accounts for {} uEGOC but its address holds {on_chain}", st.accounted_uegoc()));
    }
    if st.counted_uegoc() != st.balance_uegoc as u128 {
        return Err(format!("unspent notes are worth {} uEGOC but the pool holds {}", st.counted_uegoc(), st.balance_uegoc));
    }
    Ok(st.next_index)
}

pub fn repair_pool_state() -> Option<PoolRepair> {
    let before = state();
    match rebuild_from_chain() {
        Ok(after) => {
            let changed = after.root != before.root || after.next_index != before.next_index;
            if changed {
                tracing::warn!(
                    "[Shielded] pool state rebuilt from the chain: leaves {} -> {}, root {} -> {}",
                    before.next_index, after.next_index,
                    hex::encode(&before.root[..8]), hex::encode(&after.root[..8]),
                );
            } else {
                tracing::info!("[Shielded] pool state agrees with the chain ({} leaves)", after.next_index);
            }
            report_reconciliation();
            Some(PoolRepair {
                leaves_before: before.next_index,
                leaves_after: after.next_index,
                changed,
            })
        }
        Err(e) if e.contains("holds no blocks below") || e.contains("is not on this node") => match verify_from_state() {
            Ok(leaves) => {
                tracing::info!(
                    "[Shielded] this node keeps only part of the history ({e}), so the pool was checked from state: {leaves} leaves rebuild its root and its address balance matches"
                );
                Some(PoolRepair { leaves_before: before.next_index, leaves_after: before.next_index, changed: false })
            }
            Err(why) => {
                tracing::error!("[Shielded] the pool state does not check out on its own ({why}); asking a peer for the pool state");
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async {
                        let tip = chain_db::local_chain_height();
                        crate::p2p::request_snapshot_from_peers(crate::p2p::snapshot_request_height(tip)).await;
                    });
                }
                None
            }
        },
        Err(e) => {
            // A node that fast-synced has no history below its snapshot and never will. That
            // is how fast sync works, not a fault, and saying ERROR every time a reorg asks
            // it to check made a healthy node look broken. A node whose blocks are present
            // but unreadable is a different matter and still worth the louder line.
            if e.contains("holds no blocks below") {
                tracing::info!(
                    "[Shielded] this node fast-synced, so it cannot check the pool against its own history ({e}). Asking a peer for the pool state instead."
                );
            } else {
                tracing::error!("[Shielded] could not rebuild the pool from the chain: {e}");
            }
            // Refusing is right — a replay over a history this node cannot read in full
            // invents a number rather than finding one — but refusing alone leaves the pool
            // wrong for ever, because nothing else ever revisits it. The pool state travels
            // inside a state snapshot, so a node that cannot verify its own history can still
            // be put right by one that has it. Ask, the same way a node that pruned its
            // blocks already does.
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async {
                    let tip = chain_db::local_chain_height();
                    crate::p2p::request_snapshot_from_peers(
                        crate::p2p::snapshot_request_height(tip),
                    )
                    .await;
                });
            }
            None
        }
    }
}

const REPAIR_COOLDOWN_SECS: i64 = 300;
static REPAIR_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static LAST_REPAIR_TS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

pub fn request_pool_repair() {
    use std::sync::atomic::Ordering;
    // Under the test harness this would rewrite pool state from another thread at an
    // arbitrary moment, which no test asserting a before/after pair can survive. The
    // repair itself is covered by calling `repair_pool_state` directly.
    if cfg!(test) {
        return;
    }
    let now = chrono::Utc::now().timestamp();
    let last = LAST_REPAIR_TS.load(Ordering::Relaxed);
    if last != 0 && now.saturating_sub(last) < REPAIR_COOLDOWN_SECS {
        return;
    }
    let floor = chain_db::pruned_below();
    if floor > 1 {
        LAST_REPAIR_TS.store(now, Ordering::Relaxed);
        tracing::error!(
            "[Shielded] this node fast-synced and holds no blocks below {floor}, so it cannot verify the pool from its own history. Asking peers for a fresh state snapshot."
        );
        // The pool state travels inside a snapshot, so a node that cannot rebuild from its
        // own blocks can still be repaired by one that has the history. Ask rather than
        // waiting for someone to notice the log line.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async {
                let tip = chain_db::local_chain_height();
                crate::p2p::request_snapshot_from_peers(crate::p2p::snapshot_request_height(tip)).await;
            });
        }
        warn_operator_pool_unverifiable(floor);
        return;
    }
    if REPAIR_PENDING.swap(true, Ordering::SeqCst) {
        return;
    }
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            handle.spawn_blocking(run_pool_repair);
        }
        Err(_) => {
            if std::thread::Builder::new()
                .name("shielded-repair".into())
                .spawn(run_pool_repair)
                .is_err()
            {
                REPAIR_PENDING.store(false, Ordering::SeqCst);
            }
        }
    }
}

fn run_pool_repair() {
    use std::sync::atomic::Ordering;
    LAST_REPAIR_TS.store(chrono::Utc::now().timestamp(), Ordering::Relaxed);
    tracing::warn!("[Shielded] the pool ledger disagrees with its address balance, replaying the chain");
    repair_pool_state();
    REPAIR_PENDING.store(false, Ordering::SeqCst);
}

fn warn_operator_pool_unverifiable(floor: u64) {
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if WARNED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    if let Some(app) = crate::p2p::APP_HANDLE.get() {
        crate::commands::notifications::notify(
            app,
            "Shielded pool cannot be verified here",
            &format!(
                "This node fast-synced and has no blocks below {floor}, so it cannot check the shielded pool against its own history. Sync it from a node that holds the full chain before shielding more coins."
            ),
        );
    }
}

fn report_reconciliation() {
    let (recorded, stray, on_chain) = {
        let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
        let state = read_state(db);
        (state.accounted_uegoc(), state.stray_uegoc, pool_address_balance(db))
    };
    if recorded == on_chain {
        tracing::info!(
            "[Shielded] pool accounting agrees with the chain at {recorded} uEGOC ({stray} stranded)"
        );
        return;
    }
    if recorded > on_chain {
        tracing::error!(
            "[Shielded] the pool ledger claims {recorded} uEGOC but its address holds only {on_chain}, so {} uEGOC of notes are backed by nothing",
            recorded - on_chain
        );
        return;
    }
    let short = on_chain - recorded;
    tracing::error!(
        "[Shielded] the pool address holds {on_chain} uEGOC but replaying this node's history accounts for only {recorded}, so {short} uEGOC of history is missing here"
    );
    if let Some(app) = crate::p2p::APP_HANDLE.get() {
        crate::commands::notifications::notify(
            app,
            "Shielded pool needs a full history",
            &format!(
                "This node is missing the blocks that explain {} EGOC in the shielded pool, so it cannot verify pool balances. Let it finish syncing from the network before shielding more coins.",
                short / 1_000_000
            ),
        );
    }
}

pub fn repair_pool_state_after_reorg(height: u64) {
    let Some(repair) = repair_pool_state() else { return };
    if !repair.changed {
        return;
    }
    tracing::warn!(
        "[Shielded] the pool was out of step with the chain after a reorg at height {} —          rebuilt from {} leaves to {}",
        height, repair.leaves_before, repair.leaves_after,
    );
    let lost = repair.leaves_before.saturating_sub(repair.leaves_after);
    if let Some(app) = crate::p2p::APP_HANDLE.get() {
        crate::commands::notifications::notify(
            app,
            "Shielded balance rebuilt",
            &format!(
                "This node moved onto a different chain, so {lost} shielded deposit(s) it was                  tracking are no longer in the history. Those coins are back in your ordinary                  balance; shielded notes from them can no longer be spent."
            ),
        );
        use tauri::Manager;
        let _ = app.emit_all("ego://shielded-rebuilt", serde_json::json!({
            "leaves_before": repair.leaves_before,
            "leaves_after": repair.leaves_after,
            "height": height,
        }));
    }
}

pub struct ShieldedPoolRootProbe;

impl ShieldedPoolRootProbe {
    pub fn current_root_of(leaves: &[[u8; 32]]) -> [u8; 32] {
        let mut t = IncrementalTree::new(POOL_TREE_DEPTH);
        for l in leaves {
            let Ok(d) = to_digest(l) else { return [0u8; 32] };
            if t.insert(d).is_err() {
                return [0u8; 32];
            }
        }
        from_digest(&t.root())
    }
}

pub fn is_deposit(tx: &LedgerTx) -> bool {
    tx.to == SHIELDED_POOL_ADDR
}

pub fn is_unshield(tx: &LedgerTx) -> bool {
    tx.from == SHIELDED_POOL_ADDR
}

pub fn touches_pool(tx: &LedgerTx) -> bool {
    is_deposit(tx) || is_unshield(tx)
}

pub fn unshield_is_well_formed(tx: &LedgerTx) -> bool {
    is_unshield(tx)
        && tx.tx_type == TX_UNSHIELD
        && tx.signature.is_empty()
        && tx.public_key_ed25519.is_empty()
        && parse_unshield_body(&tx.call_args).is_ok_and(|b| b.tx_hash() == tx.hash)
}

pub fn credited_to_recipient(tx: &LedgerTx) -> u64 {
    if is_unshield(tx) {
        tx.amount.saturating_sub(tx.fee_uegoc)
    } else {
        tx.amount
    }
}

pub fn shield_memo(commitment: &[u8; 32]) -> String {
    format!("{MEMO_PREFIX}{}", hex::encode(commitment))
}

pub fn parse_shield_memo(memo: &Option<String>) -> Option<[u8; 32]> {
    let hex_part = memo.as_deref()?.strip_prefix(MEMO_PREFIX)?;
    if hex_part.len() != 64 {
        return None;
    }
    hex::decode(hex_part).ok()?.try_into().ok()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnshieldSpend {
    pub root: String,
    pub nullifier: String,
    pub amount_uegoc: u64,
    pub fee_uegoc: u64,
    pub proof: String,
}

impl UnshieldSpend {
    pub fn root_bytes(&self) -> Result<[u8; 32], String> {
        UnshieldBody::bytes32("root", &self.root)
    }
    pub fn nullifier_bytes(&self) -> Result<[u8; 32], String> {
        UnshieldBody::bytes32("nullifier", &self.nullifier)
    }
    pub fn proof_bytes(&self) -> Result<Vec<u8>, String> {
        hex::decode(&self.proof).map_err(|_| "unshield proof is not hex".to_string())
    }
}

pub const MAX_UNSHIELD_SPENDS: usize = 16;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnshieldBody {
    pub spends: Vec<UnshieldSpend>,
    pub recipient: String,
    pub amount_uegoc: u64,
    pub fee_uegoc: u64,
}

impl UnshieldBody {
    pub fn canonical_json(&self) -> String {
        serde_json::to_string(self).expect("a struct of strings and integers")
    }

    pub fn tx_hash(&self) -> String {
        let mut m = HASH_PREFIX.to_vec();
        m.extend_from_slice(self.canonical_json().as_bytes());
        format!("0x{}", ego_core::hash_data(&m).to_hex())
    }

    pub(crate) fn bytes32(field: &str, value: &str) -> Result<[u8; 32], String> {
        hex::decode(value)
            .ok()
            .and_then(|v| v.try_into().ok())
            .ok_or_else(|| format!("unshield {field} is not 32 hex bytes"))
    }

    pub fn totals(&self) -> (u64, u64) {
        self.spends.iter().fold((0u64, 0u64), |(a, f), sp| {
            (a.saturating_add(sp.amount_uegoc), f.saturating_add(sp.fee_uegoc))
        })
    }
}

pub fn parse_unshield_body(call_args: &str) -> Result<UnshieldBody, String> {
    serde_json::from_str::<UnshieldBody>(call_args).map_err(|e| format!("unshield body: {e}"))
}

pub fn unshield_nullifiers(tx: &LedgerTx) -> Vec<[u8; 32]> {
    if !is_unshield(tx) {
        return Vec::new();
    }
    let Ok(body) = parse_unshield_body(&tx.call_args) else { return Vec::new() };
    body.spends.iter().filter_map(|sp| sp.nullifier_bytes().ok()).collect()
}

fn recipient_is_acceptable(addr: &str) -> Result<(), String> {
    if addr != addr.trim() || addr.is_empty() {
        return Err("unshield recipient is empty or padded".into());
    }
    if !addr.starts_with(crate::net::ADDR_PREFIX) || addr.len() < 10 || addr.len() > 100 {
        return Err(format!("unshield recipient is not a {} address", crate::net::NAME));
    }
    if !addr.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()) {
        return Err("unshield recipient has characters outside bech32".into());
    }
    if crate::ledger::is_reserved_system_source(addr) {
        return Err("unshield recipient is a system address".into());
    }
    Ok(())
}

fn validate_deposit_in(
    db: &DB,
    state: &PoolState,
    tx: &LedgerTx,
    seen_commitments: &mut HashSet<[u8; 32]>,
) -> Result<(), String> {
    let commitment = parse_shield_memo(&tx.memo)
        .ok_or_else(|| format!("transfer {} to the shielded pool carries no shield:<commitment> memo", tx.hash))?;
    if !is_denomination(tx.amount) {
        return Err(format!("shield {} of {} uEGOC is not a denomination", tx.hash, tx.amount));
    }
    if state.is_full() {
        return Err(format!("shield {} refused: the commitment tree is full", tx.hash));
    }
    if leaf_index_in(db, &commitment).is_some() || !seen_commitments.insert(commitment) {
        return Err(format!("shield {} repeats a commitment already in the tree", tx.hash));
    }
    Ok(())
}

fn validate_unshield_in(
    db: &DB,
    state: &PoolState,
    tx: &LedgerTx,
    seen_nullifiers: &mut HashSet<[u8; 32]>,
) -> Result<(), String> {
    if tx.tx_type != TX_UNSHIELD {
        return Err(format!("tx {} from the shielded pool is not an unshield", tx.hash));
    }
    let body = parse_unshield_body(&tx.call_args)?;
    if tx.hash != body.tx_hash() {
        return Err(format!("unshield {} body/hash mismatch", tx.hash));
    }
    if tx.to != body.recipient || tx.amount != body.amount_uegoc || tx.fee_uegoc != body.fee_uegoc {
        return Err(format!("unshield {} fields disagree with its body", tx.hash));
    }
    if !tx.signature.is_empty() || !tx.public_key_ed25519.is_empty() || tx.nonce != 0 {
        return Err(format!("unshield {} must carry no signature and no nonce", tx.hash));
    }
    if body.spends.is_empty() {
        return Err(format!("unshield {} spends nothing", tx.hash));
    }
    if body.spends.len() > MAX_UNSHIELD_SPENDS {
        return Err(format!(
            "unshield {} spends {} notes, over the {} limit",
            tx.hash, body.spends.len(), MAX_UNSHIELD_SPENDS
        ));
    }
    let (total_amount, total_fee) = body.totals();
    if total_amount != tx.amount {
        return Err(format!(
            "unshield {} spends {} uEGOC but claims {}",
            tx.hash, total_amount, tx.amount
        ));
    }
    if total_fee != tx.fee_uegoc {
        return Err(format!(
            "unshield {} fee shares total {} uEGOC but the tx charges {}",
            tx.hash, total_fee, tx.fee_uegoc
        ));
    }
    if tx.fee_uegoc < crate::mempool::MIN_FEE_UEGOC || tx.fee_uegoc >= tx.amount {
        return Err(format!("unshield {} fee {} uEGOC is out of range", tx.hash, tx.fee_uegoc));
    }
    recipient_is_acceptable(&tx.to)?;
    let mut wanted: std::collections::HashMap<u64, u64> = std::collections::HashMap::new();
    let recipient = recipient_digest(&tx.to);
    for sp in &body.spends {
        if !is_denomination(sp.amount_uegoc) {
            return Err(format!(
                "unshield {} spends {} uEGOC, which is not a denomination",
                tx.hash, sp.amount_uegoc
            ));
        }
        let root = sp.root_bytes()?;
        if !state.is_known_root(&root) {
            return Err(format!("unshield {} proves against a root the pool does not have", tx.hash));
        }
        let nullifier = sp.nullifier_bytes()?;
        if nullifier_spent_in(db, &nullifier) || !seen_nullifiers.insert(nullifier) {
            return Err(format!("unshield {} spends a note that is already spent", tx.hash));
        }
        let held = denomination_index(sp.amount_uegoc)
            .and_then(|i| state.outstanding.get(i).copied())
            .unwrap_or(0);
        let want = wanted.entry(sp.amount_uegoc).or_insert(0);
        *want += 1;
        if *want > held {
            return Err(if held == 0 {
                format!(
                    "unshield {} claims a {} uEGOC note but the pool holds none of that size",
                    tx.hash, sp.amount_uegoc
                )
            } else {
                format!(
                    "unshield {} spends {} notes of {} uEGOC but the pool holds only {}",
                    tx.hash, want, sp.amount_uegoc, held
                )
            });
        }
        let proof = sp.proof_bytes()?;
        if !verify_proof_bytes(&proof, root, nullifier, sp.amount_uegoc, recipient, sp.fee_uegoc) {
            return Err(format!("unshield {} proof does not verify", tx.hash));
        }
    }
    if tx.amount > state.balance_uegoc {
        return Err(format!(
            "unshield {} of {} uEGOC exceeds the pool's {} uEGOC",
            tx.hash, tx.amount, state.balance_uegoc
        ));
    }
    Ok(())
}

pub fn verify_incoming_deposit(tx: &LedgerTx) -> Result<(), String> {
    if !rule_active_at_tip() {
        return Err("the shielded pool is not active on this chain".into());
    }
    let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
    let state = read_state(db);
    validate_deposit_in(db, &state, tx, &mut HashSet::new())
}

/// Can this node validate the withdrawal against the pool exactly as it stands now? This
/// is the question to ask before putting one in a block, because a block is judged by the
/// pool the committee holds, not by the one the sender held.
pub fn unshield_is_valid_now(tx: &LedgerTx) -> Result<(), String> {
    if !rule_active_at_tip() {
        return Err("the shielded pool is not active on this chain".into());
    }
    let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
    let state = read_state(db);
    validate_unshield_in(db, &state, tx, &mut HashSet::new())
}

/// Whether to take a withdrawal off the wire and pass it on.
///
/// A root this node has not got is not a bad proof, it is a node that has not finished
/// reading the chain: the deposit that produced that root is in a block it has yet to
/// apply. Refusing here does not merely skip the transaction, it stops this node relaying
/// it, so a withdrawal built on one machine never reaches another sitting a few blocks
/// behind. From the outside it looks as though shielded transactions do not travel between
/// machines at all, while working perfectly between nodes that share one.
///
/// Passing it on is safe because nothing here decides a block: a proposer asks
/// `unshield_is_valid_now` and leaves out what it cannot verify.
pub fn verify_incoming_unshield(tx: &LedgerTx) -> Result<(), String> {
    match unshield_is_valid_now(tx) {
        Ok(()) => Ok(()),
        Err(e) => {
            let behind = crate::p2p::network_tip() > chain_db::local_chain_height();
            if behind && e.contains("a root the pool does not have") {
                return Ok(());
            }
            Err(e)
        }
    }
}

pub fn validate_block_shielded_txs(height: u64, txs: &[LedgerTx]) -> Result<(), String> {
    if !txs.iter().any(touches_pool) {
        return Ok(());
    }
    if !rule_active(height) {
        return Err(format!(
            "block {height} carries shielded transactions but the shielded pool is not active"
        ));
    }
    let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
    let mut state = read_state(db);
    let mut seen_nullifiers = HashSet::new();
    let mut seen_commitments = HashSet::new();
    for tx in txs {
        if is_deposit(tx) {
            validate_deposit_in(db, &state, tx, &mut seen_commitments)?;
            let commitment = parse_shield_memo(&tx.memo)
                .ok_or_else(|| format!("shield {} lost its commitment", tx.hash))?;
            state
                .insert(leaf_for(&commitment, tx.amount))
                .map_err(|e| format!("shield {} could not enter the tree: {e}", tx.hash))?;
            state.balance_uegoc = state.balance_uegoc.saturating_add(tx.amount);
            state.note_added(tx.amount);
        } else if is_unshield(tx) {
            validate_unshield_in(db, &state, tx, &mut seen_nullifiers)?;
            state.balance_uegoc = state.balance_uegoc.saturating_sub(tx.amount);
            if let Ok(body) = parse_unshield_body(&tx.call_args) {
                for sp in &body.spends {
                    state.note_spent(sp.amount_uegoc);
                }
            }
        }
    }
    Ok(())
}

fn record_deposit(
    db: &DB,
    state: &mut PoolState,
    seen: &mut HashSet<[u8; 32]>,
    tx: &LedgerTx,
) -> Result<(u64, [u8; 32], [u8; 32]), String> {
    let commitment = parse_shield_memo(&tx.memo)
        .ok_or_else(|| "the memo carries no readable commitment".to_string())?;
    if !is_denomination(tx.amount) {
        return Err(format!("{} uEGOC is not a note denomination", tx.amount));
    }
    if leaf_index_in(db, &commitment).is_some() || !seen.insert(commitment) {
        return Err("the commitment is already in the tree".to_string());
    }
    let leaf = leaf_for(&commitment, tx.amount);
    let index = state.insert(leaf)?;
    state.balance_uegoc = state.balance_uegoc.saturating_add(tx.amount);
    state.note_added(tx.amount);
    Ok((index, commitment, leaf))
}

pub fn apply_block(db: &DB, batch: &mut WriteBatch, height: u64, txs: &[&LedgerTx]) {
    let _guard = pool_write_lock().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cf) = db.cf_handle(CF_META) else { return };
    let mut state = read_state(db);
    let mut changed = false;
    let mut seen_commitments: HashSet<[u8; 32]> = HashSet::new();
    let mut seen_nullifiers: HashSet<[u8; 32]> = HashSet::new();
    for tx in txs {
        if is_deposit(tx) {
            match record_deposit(db, &mut state, &mut seen_commitments, tx) {
                Ok((index, commitment, leaf)) => {
                    batch.put_cf(cf, leaf_key(index), leaf);
                    batch.put_cf(cf, cidx_key(&commitment), index.to_be_bytes());
                    changed = true;
                }
                Err(reason) => {
                    if tx.amount > 0 {
                        state.strand(tx.amount);
                        changed = true;
                        crate::invariants::report(crate::invariants::Violation::StrandedDeposit {
                            height,
                            hash: tx.hash.clone(),
                            amount_uegoc: tx.amount,
                            reason,
                        });
                    }
                }
            }
        } else if is_unshield(tx) {
            let Ok(body) = parse_unshield_body(&tx.call_args) else { continue };
            let nullifiers = unshield_nullifiers(tx);
            if nullifiers.len() != body.spends.len() {
                tracing::error!(
                    "[Shielded] block #{height}: withdrawal {} has unreadable nullifiers, not recorded",
                    tx.hash
                );
                continue;
            }
            if nullifiers.iter().any(|n| nullifier_spent_in(db, n) || seen_nullifiers.contains(n)) {
                tracing::error!(
                    "[Shielded] block #{height}: withdrawal {} spends a spent note, not recorded",
                    tx.hash
                );
                continue;
            }
            for n in &nullifiers {
                seen_nullifiers.insert(*n);
                batch.put_cf(cf, nf_key(n), u64_le(height));
            }
            if tx.amount > state.balance_uegoc {
                crate::invariants::report(crate::invariants::Violation::OutstandingNotes {
                    height,
                    detail: format!(
                        "withdrawal {} takes {} uEGOC but the pool only records {}",
                        tx.hash, tx.amount, state.balance_uegoc
                    ),
                });
            }
            state.balance_uegoc = state.balance_uegoc.saturating_sub(tx.amount);
            for sp in &body.spends {
                if !state.note_spent(sp.amount_uegoc) {
                    crate::invariants::report(crate::invariants::Violation::OutstandingNotes {
                        height,
                        detail: format!(
                            "withdrawal {} spent a {} uEGOC note the pool never held",
                            tx.hash, sp.amount_uegoc
                        ),
                    });
                }
            }
            changed = true;
        }
    }
    if changed {
        put_state(cf, batch, &state);
        batch.put_cf(cf, hist_key(height), encode(&state));
        let floor = if crate::net::is_mainnet() {
            height.saturating_sub(HIST_KEEP_BLOCKS)
        } else {
            crate::chain_db::finality_floor_height(db)
        };
        prune_history(db, batch, floor);
    }
}

fn prune_history(db: &DB, batch: &mut WriteBatch, floor: u64) {
    if floor == 0 {
        return;
    }
    let Some(cf) = db.cf_handle(CF_META) else { return };
    let mut newest_below: Option<Box<[u8]>> = None;
    for item in db.iterator_cf(cf, IteratorMode::From(KEY_HIST, Direction::Forward)) {
        let Ok((k, _)) = item else { break };
        if !k.starts_with(KEY_HIST) || k.len() < KEY_HIST.len() + 8 {
            break;
        }
        let mut hb = [0u8; 8];
        hb.copy_from_slice(&k[KEY_HIST.len()..KEY_HIST.len() + 8]);
        if u64::from_be_bytes(hb) > floor {
            break;
        }
        if let Some(older) = newest_below.replace(k) {
            batch.delete_cf(cf, older.as_ref());
        }
    }
}

fn pool_address_balance(db: &DB) -> u64 {
    db.cf_handle(CF_BALANCES)
        .and_then(|cf| db.get_cf(cf, SHIELDED_POOL_ADDR.as_bytes()).ok().flatten())
        .map(|v| read_u64_le(&v))
        .unwrap_or(0)
}

pub fn check_invariants(db: &DB, height: u64) {
    let state = read_state(db);
    if state.next_index == 0 && state.accounted_uegoc() == 0 {
        return;
    }
    let on_chain = pool_address_balance(db);
    // One mismatch, not one per block. Nothing here recomputes the pool: it reads the same
    // two numbers back and finds them still unequal, so applying a run of blocks reported
    // the identical violation once for each. Every report writes to the console
    // synchronously, and a few thousand of those during a resync is enough to stop the
    // process answering at all. Report when the pair changes, say so when it is put right,
    // and stay quiet in between.
    static REPORTED: std::sync::Mutex<Option<(u64, u64)>> = std::sync::Mutex::new(None);
    let pair = (state.accounted_uegoc(), on_chain);
    if on_chain != state.accounted_uegoc() {
        let fresh = {
            let mut r = REPORTED.lock().unwrap_or_else(|e| e.into_inner());
            let fresh = *r != Some(pair);
            *r = Some(pair);
            fresh
        };
        if fresh {
            crate::invariants::report(crate::invariants::Violation::ShieldedPoolMismatch {
                height,
                recorded_uegoc: pair.0,
                on_chain_uegoc: pair.1,
            });
        }
        request_pool_repair();
    } else {
        let was = {
            let mut r = REPORTED.lock().unwrap_or_else(|e| e.into_inner());
            r.take()
        };
        if was.is_some() {
            tracing::info!("[Shielded] the pool and its address agree again at {on_chain} uEGOC");
        }
    }

    let counted = state.counted_uegoc();
    if counted != state.balance_uegoc as u128 {
        crate::invariants::report(crate::invariants::Violation::OutstandingNotes {
            height,
            detail: format!(
                "{} unspent notes are worth {counted} uEGOC but the pool holds {}",
                state.outstanding.iter().sum::<u64>(),
                state.balance_uegoc
            ),
        });
    }
}

pub fn rollback(db: &DB, batch: &mut WriteBatch, from_height: u64, removed: &[LedgerTx]) {
    let _guard = pool_write_lock().lock().unwrap_or_else(|e| e.into_inner());
    let Some(cf) = db.cf_handle(CF_META) else { return };
    let current = read_state(db);

    let mut restored: Option<PoolState> = None;
    if from_height > 0 {
        let upper = hist_key(from_height - 1);
        for item in db.iterator_cf(cf, IteratorMode::From(&upper, Direction::Reverse)) {
            let Ok((k, v)) = item else { break };
            if k.starts_with(KEY_HIST) {
                restored = decode::<PoolState>(&v);
            }
            break;
        }
    }
    let restored = restored.unwrap_or_else(PoolState::empty);

    let start = hist_key(from_height);
    for item in db.iterator_cf(cf, IteratorMode::From(&start, Direction::Forward)) {
        let Ok((k, _)) = item else { break };
        if !k.starts_with(KEY_HIST) {
            break;
        }
        batch.delete_cf(cf, k.as_ref());
    }

    for index in restored.next_index..current.next_index {
        batch.delete_cf(cf, leaf_key(index));
    }

    for tx in removed {
        if is_deposit(tx) {
            if let Some(commitment) = parse_shield_memo(&tx.memo) {
                batch.delete_cf(cf, cidx_key(&commitment));
            }
        }
        for nullifier in unshield_nullifiers(tx) {
            batch.delete_cf(cf, nf_key(&nullifier));
        }
    }

    if current != restored {
        put_state(cf, batch, &restored);
    }
}

pub fn reverse_balance_delta(tx: &LedgerTx, out: &mut std::collections::HashMap<String, i128>) -> bool {
    if !is_unshield(tx) {
        return false;
    }
    *out.entry(tx.to.clone()).or_insert(0) -= credited_to_recipient(tx) as i128;
    *out.entry(SHIELDED_POOL_ADDR.to_string()).or_insert(0) += tx.amount as i128;
    true
}

pub fn read_nullifier_height(nullifier: &[u8; 32]) -> Option<u64> {
    let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
    let cf = db.cf_handle(CF_META)?;
    db.get_cf(cf, nf_key(nullifier)).ok().flatten().map(|v| read_u64_le(&v))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shielded::{Note, ShieldedPool};
    use rand::rngs::StdRng;
    use rand::{RngCore, SeedableRng};
    use crate::shielded::TEST_ENV_LOCK as DB_TESTS;

    fn note(value: u64, tag: u8) -> Note {
        Note::new(value, [tag; 32], [tag.wrapping_add(1); 32])
    }

    fn deposit_tx(n: &Note) -> LedgerTx {
        LedgerTx {
            hash: format!("0x{}", hex::encode(n.commitment())),
            from: sys_addr!("depositor").into(),
            to: SHIELDED_POOL_ADDR.into(),
            amount: n.value_uegoc(),
            memo: Some(shield_memo(&n.commitment())),
            tx_type: TX_SHIELD.into(),
            fee_uegoc: 1_000,
            ..LedgerTx::default()
        }
    }

    #[test]
    fn the_memo_round_trips_and_rejects_the_rest() {
        let c = note(1_000_000, 1).commitment();
        assert_eq!(parse_shield_memo(&Some(shield_memo(&c))), Some(c));
        assert_eq!(parse_shield_memo(&Some("shield:abcd".into())), None);
        assert_eq!(parse_shield_memo(&Some(format!("shield:{}", "zz".repeat(32)))), None);
        assert_eq!(parse_shield_memo(&Some("hello".into())), None);
        assert_eq!(parse_shield_memo(&None), None);
    }

    #[test]
    fn the_persisted_state_grows_the_same_tree_as_the_model() {
        let mut state = PoolState::empty();
        let mut model = ShieldedPool::new(POOL_TREE_DEPTH);
        assert_eq!(state.root, model.current_root());
        for i in 1..=5u8 {
            let c = note(1_000_000, i).commitment();
            let index = state.insert(leaf_for(&c, 1_000_000)).unwrap();
            assert_eq!(index, model.deposit(c, 1_000_000).unwrap() as u64);
            assert_eq!(state.root, model.current_root(), "leaf {i}");
            assert!(state.is_known_root(&state.root));
        }
        assert_eq!(state.next_index, 5);
        let again: PoolState = decode(&encode(&state)).unwrap();
        assert_eq!(again, state);
    }

    #[test]
    fn note_counts_track_deposits_and_refuse_to_go_negative() {
        let mut st = PoolState::empty();
        assert_eq!(st.counted_uegoc(), 0);
        assert!(!st.has_note(1_000_000));

        st.note_added(1_000_000);
        st.note_added(1_000_000);
        st.note_added(10_000_000_000);
        assert!(st.has_note(1_000_000));
        assert!(st.has_note(10_000_000_000));
        assert!(!st.has_note(100_000_000), "nobody deposited one of those");
        assert_eq!(st.counted_uegoc(), 2 * 1_000_000 + 10_000_000_000);

        assert!(st.note_spent(1_000_000));
        assert!(st.note_spent(1_000_000));
        assert!(!st.note_spent(1_000_000), "the third spend has nothing to spend");
        assert!(!st.has_note(1_000_000));
        assert_eq!(st.counted_uegoc(), 10_000_000_000);

        assert!(!st.note_spent(12_345));
        assert!(!st.has_note(12_345));
    }

    #[test]
    fn note_counts_survive_a_state_written_before_they_existed() {
        let mut st = PoolState::empty();
        st.outstanding.clear();
        st.note_added(1_000_000);
        assert!(st.has_note(1_000_000));
        assert_eq!(st.outstanding.len(), DENOMINATIONS_UEGOC.len());
    }

    #[test]
    fn a_withdrawal_of_a_size_nobody_deposited_is_refused() {
        let _g = DB_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("EGO_SHIELDED_POOL_HEIGHT", "0");
        let mut rng = StdRng::from_entropy();
        let recipient = sys_addr!("qw508d6qejxtdg4y5r3zarvary0c5xw7k").to_string();
        let fee = 1_000u64;
        let state = state();

        let mut nullifier = [0u8; 32];
        rng.fill_bytes(&mut nullifier);
        let body = UnshieldBody {
            spends: vec![UnshieldSpend {
                root: hex::encode(state.root),
                nullifier: hex::encode(nullifier),
                amount_uegoc: 10_000_000_000,
                fee_uegoc: fee,
                proof: hex::encode([0u8; 128]),
            }],
            recipient: recipient.clone(),
            amount_uegoc: 10_000_000_000,
            fee_uegoc: fee,
        };
        let tx = LedgerTx {
            hash: body.tx_hash(),
            from: SHIELDED_POOL_ADDR.into(),
            to: recipient,
            amount: body.amount_uegoc,
            fee_uegoc: fee,
            tx_type: TX_UNSHIELD.into(),
            call_args: body.canonical_json(),
            ..LedgerTx::default()
        };
        let err = verify_incoming_unshield(&tx).unwrap_err();
        assert!(
            err.contains("holds none of that size"),
            "expected the note count to refuse it, got: {err}"
        );
        std::env::remove_var("EGO_SHIELDED_POOL_HEIGHT");
    }

    #[test]
    fn a_synced_block_keeps_its_withdrawals() {
        let body = UnshieldBody {
            spends: vec![UnshieldSpend {
                root: hex::encode([1u8; 32]),
                nullifier: hex::encode([2u8; 32]),
                amount_uegoc: 1_000_000,
                fee_uegoc: 1_000,
                proof: hex::encode([0u8; 64]),
            }],
            recipient: sys_addr!("qw508d6qejxtdg4y5r3zarvary0c5xw7k").into(),
            amount_uegoc: 1_000_000,
            fee_uegoc: 1_000,
        };
        let tx = LedgerTx {
            hash: body.tx_hash(),
            from: SHIELDED_POOL_ADDR.into(),
            to: body.recipient.clone(),
            amount: body.amount_uegoc,
            fee_uegoc: body.fee_uegoc,
            tx_type: TX_UNSHIELD.into(),
            call_args: body.canonical_json(),
            block_height: Some(7),
            ..LedgerTx::default()
        };
        assert!(
            crate::ledger::verify_confirmed_tx_sig(&tx).is_ok(),
            "sync filters block transactions through this check; refusing the unsigned              withdrawal left every block that carried one short of its tx_count for ever",
        );
        let mut tampered = tx.clone();
        tampered.call_args = tampered.call_args.replace("1000000", "2000000");
        assert!(crate::ledger::verify_confirmed_tx_sig(&tampered).is_err());
        let mut signed = tx.clone();
        signed.signature = "ab".into();
        assert!(crate::ledger::verify_confirmed_tx_sig(&signed).is_err());
    }

    fn random_denomination(rng: &mut StdRng) -> u64 {
        DENOMINATIONS_UEGOC[(rng.next_u64() % DENOMINATIONS_UEGOC.len() as u64) as usize]
    }

    #[test]
    fn the_frontier_and_the_full_tree_agree_over_random_deposits() {
        let mut rng = StdRng::from_entropy();
        let mut model = ShieldedPool::new(POOL_TREE_DEPTH);
        let mut state = PoolState::empty();
        assert_eq!(state.root, model.current_root());

        for step in 0..64u64 {
            let amount = random_denomination(&mut rng);
            let n = Note::random(amount, &mut rng);
            let c = n.commitment();

            let model_index = model.deposit(c, amount).unwrap() as u64;
            let state_index = state.insert(leaf_for(&c, amount)).unwrap();
            state.balance_uegoc = state.balance_uegoc.saturating_add(amount);
            state.note_added(amount);

            assert_eq!(state_index, model_index, "leaf index at step {step}");
            assert_eq!(state.root, model.current_root(), "root at step {step}");
            assert_eq!(state.balance_uegoc, model.balance(), "balance at step {step}");
            assert_eq!(
                state.counted_uegoc(),
                state.balance_uegoc as u128,
                "counted notes at step {step}"
            );
            assert!(state.is_known_root(&state.root));
            assert!(model.is_known_root(&model.current_root()));
        }
        assert_eq!(state.next_index, 64);
    }

    #[test]
    fn the_root_windows_age_identically() {
        let mut rng = StdRng::from_entropy();
        let mut model = ShieldedPool::new(POOL_TREE_DEPTH);
        let mut state = PoolState::empty();
        let mut roots = Vec::new();
        for _ in 0..(ROOT_HISTORY + 5) {
            let amount = random_denomination(&mut rng);
            let n = Note::random(amount, &mut rng);
            model.deposit(n.commitment(), amount).unwrap();
            state.insert(leaf_for(&n.commitment(), amount)).unwrap();
            roots.push(state.root);
        }
        assert_eq!(state.recent_roots.len(), ROOT_HISTORY);
        for r in roots.iter().rev().take(ROOT_HISTORY) {
            assert!(state.is_known_root(r), "a recent root must still be accepted");
            assert!(model.is_known_root(r));
        }
        for r in roots.iter().take(5) {
            assert!(!state.is_known_root(r), "an aged root must be refused");
            assert!(!model.is_known_root(r));
        }
    }

    fn pool_entries(db: &DB) -> Vec<(Vec<u8>, Vec<u8>)> {
        let cf = db.cf_handle(CF_META).unwrap();
        db.iterator_cf(cf, IteratorMode::Start)
            .flatten()
            .filter(|(k, _)| k.starts_with(b"shielded:"))
            .map(|(k, v)| (k.to_vec(), v.to_vec()))
            .collect()
    }

    #[test]
    fn checking_the_pool_at_startup_changes_nothing_a_block_wrote() {
        let _g = DB_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("EGO_SHIELDED_POOL_HEIGHT", "0");
        let dir = tempfile::tempdir().unwrap();
        let mut opts = rocksdb::Options::default();
        opts.create_if_missing(true);
        opts.create_missing_column_families(true);
        let db = DB::open_cf(&opts, dir.path(), [CF_META]).unwrap();

        PoolReplay::new().store(&db).unwrap();
        assert!(pool_entries(&db).is_empty(), "a pool nobody used leaves no record, so every node agrees");
        let cf = db.cf_handle(CF_META).unwrap();
        db.put_cf(cf, KEY_STATE, encode(&PoolState::empty())).unwrap();
        PoolReplay::new().store(&db).unwrap();
        assert!(pool_entries(&db).is_empty(), "the empty record an older start wrote is cleared");

        let notes: Vec<Note> = (1..=3).map(|i| note(1_000_000, i)).collect();
        let body = UnshieldBody {
            spends: vec![UnshieldSpend {
                root: "00".repeat(32),
                nullifier: "11".repeat(32),
                amount_uegoc: 1_000_000,
                fee_uegoc: 1_000,
                proof: "22".repeat(8),
            }],
            recipient: sys_addr!("qw508d6qejxtdg4y5r3zarvary0c5xw7k").to_string(),
            amount_uegoc: 1_000_000,
            fee_uegoc: 1_000,
        };
        let withdrawal = LedgerTx {
            hash: body.tx_hash(),
            from: SHIELDED_POOL_ADDR.into(),
            to: body.recipient.clone(),
            amount: 1_000_000,
            tx_type: TX_UNSHIELD.into(),
            call_args: serde_json::to_string(&body).unwrap(),
            fee_uegoc: 1_000,
            ..LedgerTx::default()
        };
        let stray = LedgerTx { memo: Some("unreadable".into()), ..deposit_tx(&note(1_000_000, 9)) };
        let blocks = [
            (10u64, vec![deposit_tx(&notes[0]), deposit_tx(&notes[1])]),
            (11, vec![stray, deposit_tx(&notes[2])]),
            (12, vec![withdrawal]),
        ];
        let mut replay = PoolReplay::new();
        for (h, txs) in &blocks {
            let mut batch = WriteBatch::default();
            apply_block(&db, &mut batch, *h, &txs.iter().collect::<Vec<_>>());
            db.write(batch).unwrap();
            replay.add(*h, txs).unwrap();
        }
        let written = pool_entries(&db);
        assert_eq!(read_state(&db).next_index, 3);
        assert!(nullifier_spent_in(&db, &[0x11; 32]), "the withdrawal was recorded");
        replay.store(&db).unwrap();
        assert_eq!(pool_entries(&db), written, "a restart must leave the certified state exactly as the blocks made it");

        db.put_cf(cf, leaf_key(1), [7u8; 32]).unwrap();
        db.put_cf(cf, leaf_key(50), [7u8; 32]).unwrap();
        db.delete_cf(cf, KEY_STATE).unwrap();
        replay.store(&db).unwrap();
        assert_eq!(pool_entries(&db), written, "a damaged pool is put back as the blocks made it");
        std::env::remove_var("EGO_SHIELDED_POOL_HEIGHT");
    }

    #[test]
    fn a_rollback_lands_where_a_fresh_pool_would() {
        let _g = DB_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("EGO_SHIELDED_POOL_HEIGHT", "0");
        let mut rng = StdRng::from_entropy();
        let base = 700_000_000 + (rng.next_u64() % 1_000_000);

        let before_leaves = leaves();
        let before_state = state();

        let mut blocks: Vec<Vec<LedgerTx>> = Vec::new();
        for b in 0..3u64 {
            let mut txs = Vec::new();
            for _ in 0..=(rng.next_u64() % 3) {
                let amount = random_denomination(&mut rng);
                txs.push(deposit_tx(&Note::random(amount, &mut rng)));
            }
            {
                let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
                let mut batch = WriteBatch::default();
                apply_block(db, &mut batch, base + b, &txs.iter().collect::<Vec<_>>());
                db.write(batch).unwrap();
            }
            blocks.push(txs);
        }

        let grown = state();
        assert!(grown.next_index > before_state.next_index);
        let rebuilt = ShieldedPool::from_leaves(POOL_TREE_DEPTH, &leaves()).unwrap();
        assert_eq!(grown.root, rebuilt.current_root(), "frontier disagrees with the full tree");

        let removed: Vec<LedgerTx> = blocks[1..].iter().flatten().cloned().collect();
        {
            let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
            let mut batch = WriteBatch::default();
            rollback(db, &mut batch, base + 1, &removed);
            db.write(batch).unwrap();
        }

        let after = state();
        let surviving = leaves();
        let fresh = ShieldedPool::from_leaves(POOL_TREE_DEPTH, &surviving).unwrap();
        assert_eq!(after.root, fresh.current_root(), "rollback root");
        assert_eq!(after.next_index as usize, surviving.len(), "rollback leaf count");
        assert_eq!(
            after.counted_uegoc(),
            after.balance_uegoc as u128,
            "note counts must still add up after a rollback"
        );
        let expected_balance: u64 = before_state.balance_uegoc
            + blocks[0].iter().map(|t| t.amount).sum::<u64>();
        assert_eq!(after.balance_uegoc, expected_balance, "rollback balance");
        for tx in &removed {
            let c = parse_shield_memo(&tx.memo).unwrap();
            assert_eq!(leaf_index_of(&c), None, "a rolled-back commitment must be forgotten");
        }
        for tx in &blocks[0] {
            let c = parse_shield_memo(&tx.memo).unwrap();
            assert!(leaf_index_of(&c).is_some(), "a surviving commitment must stay indexed");
        }

        {
            let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
            let mut batch = WriteBatch::default();
            rollback(db, &mut batch, base, &blocks[0].clone());
            db.write(batch).unwrap();
        }
        assert_eq!(leaves(), before_leaves);
        assert_eq!(state().root, before_state.root);
        std::env::remove_var("EGO_SHIELDED_POOL_HEIGHT");
    }

    #[test]
    fn the_unshield_hash_is_over_the_canonical_body() {
        let body = UnshieldBody {
            spends: vec![UnshieldSpend {
                root: "00".repeat(32),
                nullifier: "11".repeat(32),
                amount_uegoc: 1_000_000,
                fee_uegoc: 1_000,
                proof: "22".repeat(8),
            }],
            recipient: "egot1someone".into(),
            amount_uegoc: 1_000_000,
            fee_uegoc: 1_000,
        };
        let reordered = r#"{"fee_uegoc":1000,"recipient":"egot1someone","amount_uegoc":1000000,"spends":[{"proof":"2222222222222222","fee_uegoc":1000,"amount_uegoc":1000000,"nullifier":"1111111111111111111111111111111111111111111111111111111111111111","root":"0000000000000000000000000000000000000000000000000000000000000000"}]}"#;
        let parsed = parse_unshield_body(reordered).unwrap();
        assert_eq!(parsed, body);
        assert_eq!(parsed.tx_hash(), body.tx_hash());
        let mut other = body.clone();
        other.fee_uegoc += 1;
        assert_ne!(other.tx_hash(), body.tx_hash());
    }

    #[test]
    fn a_withdrawal_credits_the_recipient_net_of_the_fee() {
        let tx = LedgerTx {
            from: SHIELDED_POOL_ADDR.into(),
            to: sys_addr!("someone").into(),
            amount: 1_000_000,
            fee_uegoc: 1_000,
            tx_type: TX_UNSHIELD.into(),
            ..LedgerTx::default()
        };
        assert_eq!(credited_to_recipient(&tx), 999_000);
        let mut out = std::collections::HashMap::new();
        assert!(reverse_balance_delta(&tx, &mut out));
        assert_eq!(out[sys_addr!("someone")], -999_000);
        assert_eq!(out[SHIELDED_POOL_ADDR], 1_000_000);
        assert!(!reverse_balance_delta(&deposit_tx(&note(1_000_000, 3)), &mut out));
    }

    #[test]
    fn recipients_are_checked_for_shape_and_reservation() {
        assert!(recipient_is_acceptable(sys_addr!("qw508d6qejxtdg4y5r3zarvary0c5xw7k")).is_ok());
        assert!(recipient_is_acceptable(SHIELDED_POOL_ADDR).is_err());
        assert!(recipient_is_acceptable(sys_addr!("staking000000000000000000000000000000000")).is_err());
        assert!(recipient_is_acceptable(" egot1qw508d6qejxtdg4y5r3zarvary0c5xw7k").is_err());
        assert!(recipient_is_acceptable(if crate::net::is_mainnet() { "egot1qw508d6qejxtdg4y5r3zarvary0c5xw7k" } else { "ego1qw508d6qejxtdg4y5r3zarvary0c5xw7k" }).is_err());
        assert!(recipient_is_acceptable("egot1QW508").is_err());
        assert!(recipient_is_acceptable("").is_err());
    }

    #[test]
    fn a_block_with_shielded_txs_is_refused_while_the_pool_is_inactive() {
        let _g = DB_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("EGO_SHIELDED_POOL_HEIGHT", "1000000000");
        let txs = vec![deposit_tx(&note(1_000_000, 9))];
        let err = validate_block_shielded_txs(5, &txs).unwrap_err();
        assert!(err.contains("not active"), "{err}");
        std::env::set_var("EGO_SHIELDED_POOL_HEIGHT", "0");
        assert!(validate_block_shielded_txs(5, &[]).is_ok());
        std::env::remove_var("EGO_SHIELDED_POOL_HEIGHT");
    }

    #[test]
    fn deposits_are_validated_applied_and_rolled_back() {
        let _g = DB_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("EGO_SHIELDED_POOL_HEIGHT", "0");
        let mut rng = StdRng::from_entropy();
        let a = Note::random(1_000_000, &mut rng);
        let b = Note::random(10_000_000, &mut rng);
        let bad_amount = LedgerTx { amount: 1_500_000, ..deposit_tx(&a) };
        let no_memo = LedgerTx { memo: None, ..deposit_tx(&a) };
        let height = 900_000_000 + (rng.next_u64() % 1_000_000);

        let before = state();
        assert!(validate_block_shielded_txs(height, &[bad_amount]).is_err());
        assert!(validate_block_shielded_txs(height, &[no_memo]).is_err());
        assert!(validate_block_shielded_txs(height, &[deposit_tx(&a), deposit_tx(&a)]).is_err(), "twice in one block");
        assert!(validate_block_shielded_txs(height, &[deposit_tx(&a), deposit_tx(&b)]).is_ok());

        {
            let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
            let mut batch = WriteBatch::default();
            let txs = [deposit_tx(&a), deposit_tx(&b)];
            apply_block(db, &mut batch, height, &txs.iter().collect::<Vec<_>>());
            db.write(batch).unwrap();
        }
        let after = state();
        assert_eq!(after.next_index, before.next_index + 2);
        assert_eq!(after.balance_uegoc, before.balance_uegoc + 11_000_000);
        assert_eq!(leaf_index_of(&a.commitment()), Some(before.next_index));
        assert_eq!(leaf_index_of(&b.commitment()), Some(before.next_index + 1));
        assert_eq!(leaves().len() as u64, after.next_index);
        assert!(validate_block_shielded_txs(height + 1, &[deposit_tx(&a)]).is_err(), "already in the tree");

        {
            let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
            let mut batch = WriteBatch::default();
            rollback(db, &mut batch, height, &[deposit_tx(&a), deposit_tx(&b)]);
            db.write(batch).unwrap();
        }
        let restored = state();
        assert_eq!(restored.next_index, before.next_index);
        assert_eq!(restored.root, before.root);
        assert_eq!(restored.balance_uegoc, before.balance_uegoc);
        assert_eq!(leaf_index_of(&a.commitment()), None);
        assert_eq!(leaves().len() as u64, before.next_index);
        std::env::remove_var("EGO_SHIELDED_POOL_HEIGHT");
    }

    #[test]
    fn a_fast_synced_node_refuses_to_rebuild_the_pool_from_blocks_it_lacks() {
        let _g = DB_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let before = state();
        {
            let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
            let cf = db.cf_handle(CF_META).unwrap();
            db.put_cf(cf, b"prune_below", u64_le(28_874)).unwrap();
        }
        let err = rebuild_from_chain().unwrap_err();
        assert!(err.contains("28874"), "the refusal names the floor: {err}");
        if verify_from_state().is_ok() {
            let repair = repair_pool_state().expect("a pool that checks out from state is verified");
            assert!(!repair.changed, "checking from state never rewrites the pool");
        } else {
            assert!(repair_pool_state().is_none(), "a pool that fails its own check is not repaired from blocks it lacks");
        }
        assert_eq!(state(), before, "a node that cannot rebuild must not overwrite the pool");
        {
            let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
            let cf = db.cf_handle(CF_META).unwrap();
            db.delete_cf(cf, b"prune_below").unwrap();
        }
        assert_eq!(chain_db::pruned_below(), 1);
    }

    #[test]
    fn stranded_money_keeps_the_pool_and_its_address_in_step() {
        let mut st = PoolState::empty();
        st.balance_uegoc = 5_000_000;
        assert_eq!(st.accounted_uegoc(), 5_000_000);
        st.strand(2_000_000);
        assert_eq!(st.balance_uegoc, 5_000_000, "no note was created for it");
        assert_eq!(st.accounted_uegoc(), 7_000_000, "the coins are still at the address");
        st.strand(u64::MAX);
        assert_eq!(st.accounted_uegoc(), u64::MAX, "the total never wraps");
        let again: PoolState = decode(&encode(&st)).unwrap();
        assert_eq!(again, st);
    }

    #[test]
    fn a_state_written_before_stranding_existed_reads_back_as_none() {
        let mut raw = serde_json::to_value(PoolState::empty()).unwrap();
        raw.as_object_mut().unwrap().remove("stray_uegoc");
        let st: PoolState = serde_json::from_value(raw).unwrap();
        assert_eq!(st.stray_uegoc, 0);
        assert_eq!(st.accounted_uegoc(), 0);
    }

    #[test]
    fn a_deposit_with_no_commitment_is_stranded_not_dropped() {
        let _g = DB_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("EGO_SHIELDED_POOL_HEIGHT", "0");
        let mut rng = StdRng::from_entropy();
        let a = Note::random(1_000_000, &mut rng);
        let height = 900_000_000 + (rng.next_u64() % 1_000_000);
        let no_memo = LedgerTx { memo: None, ..deposit_tx(&a) };

        let before = state();
        {
            let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
            let mut batch = WriteBatch::default();
            apply_block(db, &mut batch, height, &[&no_memo]);
            db.write(batch).unwrap();
        }
        let after = state();
        assert_eq!(after.next_index, before.next_index, "no leaf can be built without a commitment");
        assert_eq!(after.balance_uegoc, before.balance_uegoc, "no note was recorded");
        assert_eq!(
            after.accounted_uegoc(),
            before.accounted_uegoc() + 1_000_000,
            "the coins reached the pool address, so the pool has to account for them"
        );

        {
            let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
            let mut batch = WriteBatch::default();
            rollback(db, &mut batch, height, &[no_memo]);
            db.write(batch).unwrap();
        }
        assert_eq!(state().accounted_uegoc(), before.accounted_uegoc());
        std::env::remove_var("EGO_SHIELDED_POOL_HEIGHT");
    }

    #[test]
    fn a_deposit_and_a_spend_of_it_can_share_one_block() {
        let _g = DB_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("EGO_SHIELDED_POOL_HEIGHT", "0");
        let mut rng = StdRng::from_entropy();
        let recipient = sys_addr!("qw508d6qejxtdg4y5r3zarvary0c5xw7k").to_string();
        let height = 950_000_000 + (rng.next_u64() % 1_000_000);
        let fee = 1_000u64;

        let old = Note::random(100_000_000, &mut rng);
        {
            let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
            let mut batch = WriteBatch::default();
            apply_block(db, &mut batch, height, &[&deposit_tx(&old)]);
            db.write(batch).unwrap();
        }

        let fresh = Note::random(100_000_000, &mut rng);
        let fresh_deposit = deposit_tx(&fresh);

        let mut all = leaves();
        all.push(leaf_for(&fresh.commitment(), 100_000_000));
        let pool = ShieldedPool::from_leaves(POOL_TREE_DEPTH, &all).unwrap();
        let index = leaf_index_of(&old.commitment()).unwrap() as usize;
        let w = crate::shielded::prove_withdrawal(
            &pool, &old, index, recipient_digest(&recipient), fee,
        ).unwrap();

        let body = UnshieldBody {
            spends: vec![UnshieldSpend {
                root: hex::encode(w.root),
                nullifier: hex::encode(w.nullifier),
                amount_uegoc: w.amount_uegoc,
                fee_uegoc: fee,
                proof: hex::encode(&w.proof),
            }],
            recipient: recipient.clone(),
            amount_uegoc: w.amount_uegoc,
            fee_uegoc: fee,
        };
        let withdrawal = LedgerTx {
            hash: body.tx_hash(),
            from: SHIELDED_POOL_ADDR.into(),
            to: recipient.clone(),
            amount: w.amount_uegoc,
            fee_uegoc: fee,
            tx_type: TX_UNSHIELD.into(),
            call_args: body.canonical_json(),
            ..LedgerTx::default()
        };

        let block = vec![fresh_deposit.clone(), withdrawal];
        let verdict = validate_block_shielded_txs(height + 1, &block);
        {
            let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
            let mut batch = WriteBatch::default();
            rollback(db, &mut batch, height, &[deposit_tx(&old)]);
            db.write(batch).unwrap();
        }
        assert!(
            verdict.is_ok(),
            "a withdrawal proved against a root that includes a deposit in the same block must              validate: the dry run has to advance the root history as apply_block does: {:?}",
            verdict.err(),
        );
        std::env::remove_var("EGO_SHIELDED_POOL_HEIGHT");
    }

    #[test]
    fn one_withdrawal_can_spend_several_notes_at_once() {
        let _g = DB_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("EGO_SHIELDED_POOL_HEIGHT", "0");
        let mut rng = StdRng::from_entropy();
        let recipient = sys_addr!("qw508d6qejxtdg4y5r3zarvary0c5xw7k").to_string();
        let height = 950_000_000 + (rng.next_u64() % 1_000_000);

        let notes: Vec<Note> = vec![
            Note::random(100_000_000, &mut rng),
            Note::random(100_000_000, &mut rng),
            Note::random(10_000_000, &mut rng),
        ];
        {
            let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
            let mut batch = WriteBatch::default();
            let txs: Vec<LedgerTx> = notes.iter().map(deposit_tx).collect();
            apply_block(db, &mut batch, height, &txs.iter().collect::<Vec<_>>());
            db.write(batch).unwrap();
        }

        let pool = ShieldedPool::from_leaves(POOL_TREE_DEPTH, &leaves()).unwrap();
        let shares = [400u64, 400, 200];
        let total_fee: u64 = shares.iter().sum();
        let spends: Vec<UnshieldSpend> = notes
            .iter()
            .zip(shares.iter())
            .map(|(n, share)| {
                let index = leaf_index_of(&n.commitment()).unwrap() as usize;
                let w = crate::shielded::prove_withdrawal(
                    &pool, n, index, recipient_digest(&recipient), *share,
                ).unwrap();
                UnshieldSpend {
                    root: hex::encode(w.root),
                    nullifier: hex::encode(w.nullifier),
                    amount_uegoc: w.amount_uegoc,
                    fee_uegoc: *share,
                    proof: hex::encode(&w.proof),
                }
            })
            .collect();
        let total: u64 = spends.iter().map(|sp| sp.amount_uegoc).sum();
        assert_eq!(total, 210_000_000, "three notes make an amount no single note could");

        let body = UnshieldBody {
            spends,
            recipient: recipient.clone(),
            amount_uegoc: total,
            fee_uegoc: total_fee,
        };
        let tx = LedgerTx {
            hash: body.tx_hash(),
            from: SHIELDED_POOL_ADDR.into(),
            to: recipient.clone(),
            amount: total,
            fee_uegoc: total_fee,
            tx_type: TX_UNSHIELD.into(),
            call_args: body.canonical_json(),
            ..LedgerTx::default()
        };
        assert!(verify_incoming_unshield(&tx).is_ok(), "a three-note withdrawal must verify");

        let mut repeated = body.clone();
        repeated.spends[1] = repeated.spends[0].clone();
        let repeated_tx = LedgerTx {
            hash: repeated.tx_hash(),
            call_args: repeated.canonical_json(),
            ..tx.clone()
        };
        assert!(
            verify_incoming_unshield(&repeated_tx).unwrap_err().contains("already spent"),
            "spending the same note twice inside one withdrawal must be refused",
        );

        let mut skimmed = body.clone();
        skimmed.spends.pop();
        let skimmed_tx = LedgerTx {
            hash: skimmed.tx_hash(),
            call_args: skimmed.canonical_json(),
            ..tx.clone()
        };
        assert!(
            verify_incoming_unshield(&skimmed_tx).unwrap_err().contains("claims"),
            "the spends must add up to the amount the transaction moves",
        );

        {
            let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
            let mut batch = WriteBatch::default();
            apply_block(db, &mut batch, height + 1, &[&tx]);
            db.write(batch).unwrap();
        }
        for n in &notes {
            assert!(is_nullifier_spent(&n.nullifier()), "every note in the withdrawal is spent");
        }
        assert!(
            verify_incoming_unshield(&tx).unwrap_err().contains("already spent"),
            "the withdrawal cannot be replayed",
        );
        std::env::remove_var("EGO_SHIELDED_POOL_HEIGHT");
    }

    #[test]
    fn a_withdrawal_needs_a_real_proof_and_spends_once() {
        let _g = DB_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("EGO_SHIELDED_POOL_HEIGHT", "0");
        let mut rng = StdRng::from_entropy();
        let n = Note::random(1_000_000, &mut rng);
        let height = 950_000_000 + (rng.next_u64() % 1_000_000);
        let recipient = sys_addr!("qw508d6qejxtdg4y5r3zarvary0c5xw7k").to_string();
        let fee = 1_000u64;

        let before = state();
        {
            let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
            let mut batch = WriteBatch::default();
            let txs = [deposit_tx(&n)];
            apply_block(db, &mut batch, height, &txs.iter().collect::<Vec<_>>());
            db.write(batch).unwrap();
        }
        let index = leaf_index_of(&n.commitment()).unwrap() as usize;
        let pool = ShieldedPool::from_leaves(POOL_TREE_DEPTH, &leaves()).unwrap();
        let w = crate::shielded::prove_withdrawal(
            &pool,
            &n,
            index,
            recipient_digest(&recipient),
            fee,
        )
        .unwrap();
        let proof_bytes = w.proof.clone();
        let body = UnshieldBody {
            spends: vec![UnshieldSpend {
                root: hex::encode(w.root),
                nullifier: hex::encode(w.nullifier),
                amount_uegoc: w.amount_uegoc,
                fee_uegoc: fee,
                proof: hex::encode(&proof_bytes),
            }],
            recipient: recipient.clone(),
            amount_uegoc: w.amount_uegoc,
            fee_uegoc: fee,
        };
        let tx = LedgerTx {
            hash: body.tx_hash(),
            from: SHIELDED_POOL_ADDR.into(),
            to: recipient.clone(),
            amount: w.amount_uegoc,
            fee_uegoc: fee,
            tx_type: TX_UNSHIELD.into(),
            call_args: body.canonical_json(),
            ..LedgerTx::default()
        };
        assert!(verify_incoming_unshield(&tx).is_ok());
        assert!(validate_block_shielded_txs(height + 1, &[tx.clone(), tx.clone()]).is_err(), "twice in one block");

        let redirected = LedgerTx { to: sys_addr!("qw508d6qejxtdg4y5r3zarvary0c5xw7l").into(), ..tx.clone() };
        assert!(verify_incoming_unshield(&redirected).is_err(), "fields disagree with the body");
        let mut rebodied = body.clone();
        rebodied.recipient = sys_addr!("qw508d6qejxtdg4y5r3zarvary0c5xw7l").into();
        let redirected = LedgerTx {
            hash: rebodied.tx_hash(),
            to: rebodied.recipient.clone(),
            call_args: rebodied.canonical_json(),
            ..tx.clone()
        };
        assert!(verify_incoming_unshield(&redirected).unwrap_err().contains("does not verify"));
        let mut pricier = body.clone();
        pricier.fee_uegoc = fee + 1;
        pricier.spends[0].fee_uegoc = fee + 1;
        let pricier_tx = LedgerTx {
            hash: pricier.tx_hash(),
            fee_uegoc: fee + 1,
            call_args: pricier.canonical_json(),
            ..tx.clone()
        };
        assert!(verify_incoming_unshield(&pricier_tx).unwrap_err().contains("does not verify"));
        let signed = LedgerTx { signature: "ab".into(), ..tx.clone() };
        assert!(verify_incoming_unshield(&signed).is_err());

        {
            let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
            let mut batch = WriteBatch::default();
            let txs = [tx.clone()];
            apply_block(db, &mut batch, height + 1, &txs.iter().collect::<Vec<_>>());
            db.write(batch).unwrap();
        }
        assert!(is_nullifier_spent(&w.nullifier));
        assert_eq!(read_nullifier_height(&w.nullifier), Some(height + 1));
        assert_eq!(state().balance_uegoc, before.balance_uegoc);
        assert!(verify_incoming_unshield(&tx).unwrap_err().contains("already spent"));

        {
            let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
            let mut batch = WriteBatch::default();
            rollback(db, &mut batch, height, &[deposit_tx(&n), tx.clone()]);
            db.write(batch).unwrap();
        }
        assert!(!is_nullifier_spent(&w.nullifier));
        assert_eq!(state(), before);
        std::env::remove_var("EGO_SHIELDED_POOL_HEIGHT");
    }

    fn apply(height: u64, txs: &[LedgerTx]) {
        let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
        let mut batch = WriteBatch::default();
        apply_block(db, &mut batch, height, &txs.iter().collect::<Vec<_>>());
        db.write(batch).unwrap();
    }

    fn unapply(height: u64, txs: &[LedgerTx]) {
        let db = chain_db::get_db().lock().unwrap_or_else(|e| e.into_inner());
        let mut batch = WriteBatch::default();
        rollback(db, &mut batch, height, txs);
        db.write(batch).unwrap();
    }

    #[test]
    fn leaves_page_in_tree_order_and_stop_at_the_end() {
        let _g = DB_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("EGO_SHIELDED_POOL_HEIGHT", "0");
        let mut rng = StdRng::from_entropy();
        let notes: Vec<Note> = (0..3).map(|_| Note::random(1_000_000, &mut rng)).collect();
        let txs: Vec<LedgerTx> = notes.iter().map(deposit_tx).collect();
        let height = 910_000_000 + (rng.next_u64() % 1_000_000);
        let start = state().next_index;

        apply(height, &txs);
        assert_eq!(leaves_from(0, usize::MAX), leaves());
        assert_eq!(leaves_from(start, 2), vec![notes[0].leaf(), notes[1].leaf()]);
        assert_eq!(leaves_from(start + 2, 10), vec![notes[2].leaf()]);
        assert!(leaves_from(start + 3, 10).is_empty());
        assert!(leaves_from(start, 0).is_empty());

        unapply(height, &txs);
        assert!(leaves_from(start, 10).is_empty());
        std::env::remove_var("EGO_SHIELDED_POOL_HEIGHT");
    }

    #[test]
    fn a_proposal_takes_one_deposit_per_commitment_and_none_already_in_the_tree() {
        let _g = DB_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("EGO_SHIELDED_POOL_HEIGHT", "0");
        let mut rng = StdRng::from_entropy();
        let a = Note::random(1_000_000, &mut rng);
        let b = Note::random(10_000_000, &mut rng);
        let twin = LedgerTx { hash: "0xtwin".into(), from: sys_addr!("someoneelse").into(), ..deposit_tx(&a) };
        let height = 920_000_000 + (rng.next_u64() % 1_000_000);

        let mut seen = HashSet::new();
        assert!(deposit_is_proposable(height, &deposit_tx(&a), &mut seen).is_ok());
        assert!(deposit_is_proposable(height, &twin, &mut seen).is_err(), "twice in one proposal");
        assert!(deposit_is_proposable(height, &deposit_tx(&b), &mut seen).is_ok());
        assert!(
            validate_block_shielded_txs(height, &[deposit_tx(&a), twin.clone()]).is_err(),
            "the block the guard keeps out is one validators refuse",
        );

        apply(height, &[deposit_tx(&a)]);
        assert!(
            deposit_is_proposable(height + 1, &twin, &mut HashSet::new()).is_err(),
            "a twin left in the mempool after the first landed",
        );
        assert!(deposit_is_proposable(height + 1, &deposit_tx(&b), &mut HashSet::new()).is_ok());
        let bad = LedgerTx { amount: 1_500_000, ..deposit_tx(&b) };
        assert!(deposit_is_proposable(height + 1, &bad, &mut HashSet::new()).is_err());

        unapply(height, &[deposit_tx(&a)]);
        std::env::remove_var("EGO_SHIELDED_POOL_HEIGHT");
        std::env::set_var("EGO_SHIELDED_POOL_HEIGHT", "999999999999");
        assert!(deposit_is_proposable(height, &deposit_tx(&a), &mut HashSet::new()).is_err());
        std::env::remove_var("EGO_SHIELDED_POOL_HEIGHT");
    }
    fn extension_dir() -> std::path::PathBuf {
        std::path::PathBuf::from(std::env::var("EGO_EXT_E2E").expect("EGO_EXT_E2E names the exchange folder"))
    }

    #[test]
    #[ignore]
    fn extension_phase_one_deposits_the_note_and_exports_the_pool() {
        let _g = DB_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let dir = extension_dir();
        let note: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("note.json")).unwrap()).unwrap();
        let commitment: [u8; 32] = hex::decode(note["commitment"].as_str().unwrap()).unwrap().try_into().unwrap();
        let value = note["value_uegoc"].as_u64().unwrap();
        let height = 940_000_000 + (StdRng::from_entropy().next_u64() % 1_000_000);
        let deposit = LedgerTx {
            hash: format!("0x{}", hex::encode(commitment)),
            from: sys_addr!("extensiondepositor").into(),
            to: SHIELDED_POOL_ADDR.into(),
            amount: value,
            memo: Some(shield_memo(&commitment)),
            tx_type: TX_SHIELD.into(),
            fee_uegoc: 1_000,
            ..LedgerTx::default()
        };
        assert!(validate_block_shielded_txs(height, &[deposit.clone()]).is_ok());
        apply(height, &[deposit.clone()]);
        let st = state();
        assert_eq!(leaf_index_of(&commitment), Some(st.next_index - 1));
        let pool = serde_json::json!({
            "height": height,
            "deposit": deposit,
            "leaves": leaves().iter().map(hex::encode).collect::<Vec<_>>(),
            "root": hex::encode(st.root),
            "recent_roots": st.recent_roots.iter().map(hex::encode).collect::<Vec<_>>(),
            "leaf_count": st.next_index,
            "balance_uegoc": st.balance_uegoc,
        });
        std::fs::write(dir.join("pool.json"), serde_json::to_vec_pretty(&pool).unwrap()).unwrap();
    }

    #[test]
    #[ignore]
    fn extension_phase_two_the_node_accepts_the_extensions_withdrawal() {
        let _g = DB_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let dir = extension_dir();
        let pool: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("pool.json")).unwrap()).unwrap();
        let height = pool["height"].as_u64().unwrap();
        let deposit: LedgerTx = serde_json::from_value(pool["deposit"].clone()).unwrap();
        let submitted: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("unshield.json")).unwrap()).unwrap();
        let tx: LedgerTx = serde_json::from_value(submitted["params"]["tx"].clone())
            .expect("the node parses the transaction exactly as the extension submitted it");

        let before = state();
        let result = crate::ledger::verify_incoming_tx(&tx);
        let applied = result.is_ok();
        if applied {
            assert!(validate_block_shielded_txs(height + 1, &[tx.clone()]).is_ok());
            apply(height + 1, &[tx.clone()]);
            for n in unshield_nullifiers(&tx) {
                assert!(is_nullifier_spent(&n));
            }
            assert_eq!(state().balance_uegoc, before.balance_uegoc - tx.amount);
            assert!(crate::ledger::verify_incoming_tx(&tx).is_err(), "the same withdrawal cannot be replayed");
            assert_eq!(credited_to_recipient(&tx), tx.amount - tx.fee_uegoc);
            unapply(height + 1, &[tx.clone()]);
        }
        unapply(height, &[deposit]);
        assert!(applied, "the node refused the extension's withdrawal: {result:?}");
    }
    #[test]
    #[ignore]
    fn desktop_import_phase_one_seals_old_and_new_desktop_notes() {
        let _g = DB_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let dir = extension_dir();
        let mut rng = StdRng::from_entropy();
        let mut seed = [0u8; 32];
        rng.fill_bytes(&mut seed);
        let legacy = Note::random(10_000_000, &mut rng);
        let derived = crate::shielded::derive_note(&seed, crate::shielded::NOTE_DOMAIN_DESKTOP, 2, 1_000_000);
        let height = 950_000_000 + (rng.next_u64() % 1_000_000);
        let deposits: Vec<LedgerTx> = [&legacy, &derived].iter().map(|n| deposit_tx(n)).collect();
        assert!(validate_block_shielded_txs(height, &deposits).is_ok());
        apply(height, &deposits);

        let stored = vec![crate::commands::shielded::StoredNote {
            note: legacy.clone(),
            commitment: hex::encode(legacy.commitment()),
            created_at: 1_790_000_000,
            deposit_tx: deposits[0].hash.clone(),
            spent_tx: None,
            spent_at: None,
            cancelled_at: None,
            index: None,
            domain: None,
        }];
        let sealed = crate::commands::shielded::seal_notes(&seed, &stored).unwrap();
        let address = ego_core::KeyPair::from_bytes(&seed)
            .unwrap()
            .derive_address(1, ego_core::AddressType::EOA)
            .to_bech32("egot")
            .unwrap();
        let st = state();
        let pool = serde_json::json!({
            "seed": hex::encode(seed),
            "address": address,
            "sealed_hex": hex::encode(&sealed),
            "legacy_commitment": hex::encode(legacy.commitment()),
            "derived_commitment": hex::encode(derived.commitment()),
            "height": height,
            "deposits": deposits,
            "leaves": leaves().iter().map(hex::encode).collect::<Vec<_>>(),
            "root": hex::encode(st.root),
            "recent_roots": st.recent_roots.iter().map(hex::encode).collect::<Vec<_>>(),
            "leaf_count": st.next_index,
            "balance_uegoc": st.balance_uegoc,
        });
        std::fs::write(dir.join("pool.json"), serde_json::to_vec_pretty(&pool).unwrap()).unwrap();
    }

    #[test]
    #[ignore]
    fn desktop_import_phase_two_the_node_accepts_spending_both() {
        let _g = DB_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let dir = extension_dir();
        let pool: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("pool.json")).unwrap()).unwrap();
        let height = pool["height"].as_u64().unwrap();
        let deposits: Vec<LedgerTx> = serde_json::from_value(pool["deposits"].clone()).unwrap();
        let submitted: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("unshield.json")).unwrap()).unwrap();
        let tx: LedgerTx = serde_json::from_value(submitted["params"]["tx"].clone()).unwrap();
        let body = parse_unshield_body(&tx.call_args).unwrap();
        let result = crate::ledger::verify_incoming_tx(&tx);
        let accepted = result.is_ok();
        if accepted {
            apply(height + 1, &[tx.clone()]);
            assert_eq!(unshield_nullifiers(&tx).len(), 2);
            assert!(unshield_nullifiers(&tx).iter().all(is_nullifier_spent));
            unapply(height + 1, &[tx.clone()]);
        }
        unapply(height, &deposits);
        assert!(accepted, "the node refused the withdrawal of both desktop notes: {result:?}");
        assert_eq!(body.spends.len(), 2);
    }
}

#[cfg(test)]
mod replay_order_tests {
    use super::*;

    /// The commitment tree is ordered, so replaying a block's deposits in a different order
    /// than they were applied yields the same leaves under a different root. A withdrawal is
    /// anchored to the root the wallet saw, so once a rebuild moves the root the spend can
    /// never be validated again and sits pending for ever. This is the property that broke:
    /// the block index is keyed by transaction hash, and reading it back gave hash order
    /// while the live pool had used block order.
    #[test]
    fn the_same_deposits_in_another_order_do_not_rebuild_the_same_root() {
        // Deliberately not in sorted order, because that is the whole point: the index the
        // rebuild reads is keyed by hash, so it hands them back sorted.
        let commitments: Vec<[u8; 32]> = [5u8, 3, 6, 1, 4, 2].iter().map(|i| [*i; 32]).collect();

        let mut applied = PoolState::empty();
        for c in &commitments {
            applied.insert(leaf_for(c, 1_000_000)).unwrap();
        }

        let mut by_hash = commitments.clone();
        by_hash.sort();
        assert_ne!(by_hash, commitments, "the test needs the two orders to differ");

        let mut replayed = PoolState::empty();
        for c in &by_hash {
            replayed.insert(leaf_for(c, 1_000_000)).unwrap();
        }

        assert_eq!(
            applied.next_index, replayed.next_index,
            "the same deposits are the same count either way, which is why the leaf count \
             looked healthy while the root had moved",
        );
        assert_ne!(
            applied.root, replayed.root,
            "if these matched, order would not matter and there would be nothing to fix",
        );
        assert!(
            !replayed.is_known_root(&applied.root),
            "a withdrawal anchored to the applied root is unspendable against the replayed tree",
        );
    }

    #[test]
    fn replaying_in_the_applied_order_lands_on_the_same_root() {
        let commitments: Vec<[u8; 32]> = [5u8, 3, 6, 1, 4, 2].iter().map(|i| [*i; 32]).collect();
        let build = |order: &[[u8; 32]]| {
            let mut s = PoolState::empty();
            for c in order {
                s.insert(leaf_for(c, 1_000_000)).unwrap();
            }
            s
        };
        let applied = build(&commitments);
        let replayed = build(&commitments);
        assert_eq!(applied.root, replayed.root);
        assert!(
            replayed.is_known_root(&applied.root),
            "a withdrawal anchored before the rebuild still validates after it",
        );
    }
}
