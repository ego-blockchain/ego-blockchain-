use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::ledger::LedgerTx;

pub const NAMES_FROM_HEIGHT: u64 = u64::MAX;
pub const FEE_PER_YEAR_UEGOC: u64 = 5_000_000;
pub const YEAR_SECS: i64 = 365 * 86_400;
pub const GRACE_SECS: i64 = 30 * 86_400;
pub const MAX_YEARS: u32 = 10;
pub const MEMO_PREFIX: &str = "eoname:";
pub const CURSOR_KEY: &[u8] = b"eon_height";
pub const KEY_PREFIX: &[u8] = b"eon:";
pub const GAP_KEY: &[u8] = b"eon:gap";
const BLOCKS_PER_PASS: u64 = 2_000;
const FETCH_GIVE_UP: u64 = 200;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NameRecord {
    pub name: String,
    pub owner: String,
    pub expires_at: i64,
    pub since_height: u64,
    pub tx_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Register { name: String, years: u32 },
    Give { name: String, to: String },
}

pub trait Get {
    fn get(&self, key: &[u8]) -> Option<Vec<u8>>;
}

impl Get for BTreeMap<Vec<u8>, Vec<u8>> {
    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        BTreeMap::get(self, key).cloned()
    }
}

pub type Writes = BTreeMap<Vec<u8>, Option<Vec<u8>>>;

pub fn is_names_key(key: &[u8]) -> bool {
    key.starts_with(KEY_PREFIX) || key == CURSOR_KEY
}

pub fn active_at(height: u64) -> bool {
    height >= NAMES_FROM_HEIGHT
}

pub fn valid_name(name: &str) -> bool {
    (3..=63).contains(&name.len())
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn valid_addr(s: &str) -> bool {
    (s.starts_with("egot1") || s.starts_with("ego1"))
        && (20..=100).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

pub fn price_uegoc(years: u32) -> u64 {
    FEE_PER_YEAR_UEGOC.saturating_mul(years as u64)
}

pub fn register_memo(name: &str, years: u32) -> String {
    format!("{MEMO_PREFIX}reg:{name}:{years}")
}

pub fn give_memo(name: &str, to: &str) -> String {
    format!("{MEMO_PREFIX}give:{name}:{to}")
}

pub fn is_name_tx(tx: &LedgerTx) -> bool {
    matches!(tx.tx_type.as_str(), "" | "transfer") && tx.memo.as_deref().is_some_and(|m| m.starts_with(MEMO_PREFIX))
}

pub fn parse(tx: &LedgerTx) -> Option<Action> {
    if !is_name_tx(tx) || tx.from.is_empty() || tx.from != tx.to || tx.amount != 0 {
        return None;
    }
    let mut parts = tx.memo.as_deref()?.strip_prefix(MEMO_PREFIX)?.split(':');
    let kind = parts.next()?;
    let name = parts.next()?.to_string();
    let arg = parts.next()?;
    if parts.next().is_some() || !valid_name(&name) {
        return None;
    }
    match kind {
        "reg" => {
            if arg.is_empty() || arg.starts_with('0') || !arg.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let years: u32 = arg.parse().ok()?;
            (1..=MAX_YEARS).contains(&years).then_some(Action::Register { name, years })
        }
        "give" => (valid_addr(arg) && arg != tx.from).then(|| Action::Give { name, to: arg.to_string() }),
        _ => None,
    }
}

pub fn name_key(name: &str) -> Vec<u8> {
    format!("eon:n:{name}").into_bytes()
}

pub fn owner_prefix(owner: &str) -> Vec<u8> {
    format!("eon:o:{owner}:").into_bytes()
}

fn owner_key(owner: &str, name: &str) -> Vec<u8> {
    let mut k = owner_prefix(owner);
    k.extend_from_slice(name.as_bytes());
    k
}

fn read(base: &dyn Get, writes: &Writes, key: &[u8]) -> Option<NameRecord> {
    let bytes = match writes.get(key) {
        Some(v) => v.clone(),
        None => base.get(key),
    }?;
    serde_json::from_slice(&bytes).ok()
}

fn put(writes: &mut Writes, rec: &NameRecord) {
    writes.insert(name_key(&rec.name), Some(serde_json::to_vec(rec).unwrap_or_default()));
    writes.insert(owner_key(&rec.owner, &rec.name), Some(Vec::new()));
}

pub fn apply_block(base: &dyn Get, height: u64, timestamp: i64, txs: &[LedgerTx]) -> Writes {
    if !active_at(height) {
        return Writes::new();
    }
    apply_rules(base, height, timestamp, txs)
}

fn apply_rules(base: &dyn Get, height: u64, timestamp: i64, txs: &[LedgerTx]) -> Writes {
    let mut writes = Writes::new();
    let mut ordered: Vec<&LedgerTx> = txs.iter().filter(|t| is_name_tx(t)).collect();
    ordered.sort_by(|a, b| (a.from.as_str(), a.nonce, a.hash.as_str()).cmp(&(b.from.as_str(), b.nonce, b.hash.as_str())));
    let longest = MAX_YEARS as i64 * YEAR_SECS;
    for tx in ordered {
        let Some(action) = parse(tx) else { continue };
        match action {
            Action::Register { name, years } => {
                if tx.fee_uegoc < price_uegoc(years) {
                    continue;
                }
                let added = years as i64 * YEAR_SECS;
                let rec = match read(base, &writes, &name_key(&name)) {
                    Some(cur) if cur.owner == tx.from => NameRecord {
                        expires_at: cur.expires_at.max(timestamp).saturating_add(added),
                        tx_hash: tx.hash.clone(),
                        ..cur
                    },
                    Some(cur) if timestamp <= cur.expires_at.saturating_add(GRACE_SECS) => continue,
                    taken => {
                        if let Some(old) = taken {
                            writes.insert(owner_key(&old.owner, &name), None);
                        }
                        NameRecord {
                            name: name.clone(),
                            owner: tx.from.clone(),
                            expires_at: timestamp.saturating_add(added),
                            since_height: height,
                            tx_hash: tx.hash.clone(),
                        }
                    }
                };
                if rec.expires_at.saturating_sub(timestamp) > longest {
                    continue;
                }
                put(&mut writes, &rec);
            }
            Action::Give { name, to } => {
                let Some(cur) = read(base, &writes, &name_key(&name)) else { continue };
                if cur.owner != tx.from || timestamp > cur.expires_at {
                    continue;
                }
                writes.insert(owner_key(&cur.owner, &name), None);
                put(&mut writes, &NameRecord { owner: to, since_height: height, tx_hash: tx.hash.clone(), ..cur });
            }
        }
    }
    writes
}

struct MetaGet;

impl Get for MetaGet {
    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        crate::chain_db::meta_get(key)
    }
}

pub fn record(name: &str) -> Option<NameRecord> {
    MetaGet.get(&name_key(name)).and_then(|b| serde_json::from_slice(&b).ok())
}

pub fn owner_of(name: &str, now: i64) -> Option<String> {
    record(name).filter(|r| now <= r.expires_at).map(|r| r.owner)
}

pub fn names_of(owner: &str) -> Vec<NameRecord> {
    let prefix = owner_prefix(owner);
    crate::chain_db::meta_scan(&prefix, 1_000)
        .into_iter()
        .filter_map(|(k, _)| record(std::str::from_utf8(&k[prefix.len()..]).ok()?))
        .filter(|r| r.owner == owner)
        .collect()
}

pub fn complete() -> bool {
    crate::chain_db::meta_get(GAP_KEY).is_none()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerAnswer {
    pub name: String,
    pub answerer: String,
    pub record: Option<NameRecord>,
    pub cursor: u64,
    pub pubkey: String,
    pub signature: String,
}

pub fn answer_bytes(a: &PeerAnswer) -> Vec<u8> {
    let rec = a.record.as_ref().map(|r| serde_json::to_string(r).unwrap_or_default()).unwrap_or_default();
    format!("ego/eo-name-answer/v1
{}
{}
{}
{}", a.name, a.answerer, a.cursor, rec).into_bytes()
}

pub fn answer_signed(a: &PeerAnswer) -> bool {
    a.record.as_ref().map_or(true, |r| r.name == a.name) && crate::sharding::signed_by(&a.answerer, &a.pubkey, &a.signature, &answer_bytes(a))
}

pub fn agree(answers: &[PeerAnswer]) -> Option<Option<NameRecord>> {
    let mut seen = std::collections::HashSet::new();
    let records: Vec<&Option<NameRecord>> = answers.iter().filter(|a| seen.insert(a.answerer.as_str())).map(|a| &a.record).collect();
    let first = *records.first()?;
    (records.len() >= 2 && records.iter().all(|r| *r == first)).then(|| first.clone())
}

pub fn cursor() -> u64 {
    let floor = NAMES_FROM_HEIGHT.saturating_sub(1);
    crate::chain_db::get_meta_u64(CURSOR_KEY).unwrap_or(floor).max(floor)
}

pub fn cursor_if_active() -> Option<u64> {
    (NAMES_FROM_HEIGHT != u64::MAX).then(cursor)
}

pub fn synced() -> bool {
    let (tip, _) = crate::chain_db::latest_block_info();
    !active_at(tip.saturating_add(1)) || cursor() >= crate::chain_db::finalized_height().min(tip)
}

enum Step {
    Advanced,
    Idle,
    Fetch(u64),
}

static FETCHED: Mutex<BTreeMap<u64, (String, Vec<LedgerTx>)>> = Mutex::new(BTreeMap::new());
static FETCH_FAILS: AtomicU64 = AtomicU64::new(0);

pub fn catch_up() -> u64 {
    if NAMES_FROM_HEIGHT == u64::MAX {
        return 0;
    }
    let mut work = 0;
    while work < BLOCKS_PER_PASS {
        match step() {
            Step::Advanced => work += 1,
            Step::Fetch(h) if backfill(h) => work += 1,
            Step::Fetch(_) | Step::Idle => break,
        }
    }
    work
}

fn take_fetched(height: u64, hash: &str) -> Option<Vec<LedgerTx>> {
    let mut cache = FETCHED.lock().unwrap_or_else(|e| e.into_inner());
    let entry = cache.remove(&height);
    cache.retain(|h, _| *h > height);
    entry.filter(|(cached, _)| cached == hash).map(|(_, txs)| txs)
}

fn bound(txs: Vec<LedgerTx>) -> Vec<LedgerTx> {
    txs.into_iter()
        .filter(|t| !is_name_tx(t) || t.hash == crate::ledger::expected_standard_tx_hash(t))
        .collect()
}

fn backfill(from: u64) -> bool {
    match crate::contract_exec::fetch_verified_from(from) {
        Ok(proven) => {
            let mut cache = FETCHED.lock().unwrap_or_else(|e| e.into_inner());
            for (h, (hash, txs)) in proven {
                cache.insert(h, (hash, bound(txs)));
            }
            FETCH_FAILS.store(0, Ordering::Relaxed);
            true
        }
        Err(why) => {
            let fails = FETCH_FAILS.fetch_add(1, Ordering::Relaxed) + 1;
            if fails == 1 {
                eprintln!("[Names] block #{from} is not stored here; fetching its transactions: {why}");
            }
            if fails < FETCH_GIVE_UP {
                return false;
            }
            FETCH_FAILS.store(0, Ordering::Relaxed);
            let mut gap = Writes::new();
            gap.insert(GAP_KEY.to_vec(), Some(from.to_le_bytes().to_vec()));
            if crate::chain_db::commit_names(from, &gap).is_ok() {
                eprintln!("[Names] gave up on block #{from} ({why}); .eo names registered in it are not known here");
            }
            true
        }
    }
}

fn step() -> Step {
    let done = cursor();
    let (tip, _) = crate::chain_db::latest_block_info();
    let target = crate::chain_db::finalized_height().min(tip);
    if done >= target {
        return Step::Idle;
    }
    let h = done + 1;
    let Some(block) = crate::chain_db::get_block_by_height(h) else {
        let floor = crate::chain_db::pruned_below();
        if h < floor {
            let mut gap = Writes::new();
            gap.insert(GAP_KEY.to_vec(), Some(h.to_le_bytes().to_vec()));
            if crate::chain_db::commit_names(floor - 1, &gap).is_ok() {
                eprintln!("[Names] this node's history starts at block #{floor}, after .eo names began; it checks names with other computers");
                return Step::Advanced;
            }
        }
        return Step::Idle;
    };
    let mut txs = crate::chain_db::get_txs_for_block(h);
    if (txs.len() as u32) < block.tx_count {
        if h >= crate::chain_db::pruned_below() {
            return Step::Idle;
        }
        match take_fetched(h, &block.hash) {
            Some(fetched) => txs = fetched,
            None => return Step::Fetch(h),
        }
    }
    let writes = apply_block(&MetaGet, h, block.timestamp, &txs);
    if let Err(e) = crate::chain_db::commit_names(h, &writes) {
        eprintln!("[Names] could not save the .eo names of block #{h}: {e}");
        return Step::Idle;
    }
    let changed = writes.keys().filter(|k| k.starts_with(b"eon:n:")).count();
    if changed > 0 {
        eprintln!("[Names] block #{h}: {changed} .eo name(s) registered or changed");
    }
    Step::Advanced
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_800_000_000;

    fn tx(from: &str, nonce: u64, memo: &str, fee: u64) -> LedgerTx {
        LedgerTx {
            from: from.into(),
            to: from.into(),
            amount: 0,
            nonce,
            fee_uegoc: fee,
            memo: Some(memo.into()),
            hash: format!("0x{from}{nonce}"),
            tx_type: "transfer".into(),
            ..LedgerTx::default()
        }
    }

    fn addr(c: char) -> String {
        format!("egot1{}", c.to_string().repeat(38))
    }

    fn run(store: &mut BTreeMap<Vec<u8>, Vec<u8>>, height: u64, ts: i64, txs: &[LedgerTx]) {
        let writes = apply_rules(&*store, height, ts, txs);
        for (k, v) in writes {
            match v {
                Some(v) => {
                    store.insert(k, v);
                }
                None => {
                    store.remove(&k);
                }
            }
        }
    }

    fn rec(store: &BTreeMap<Vec<u8>, Vec<u8>>, name: &str) -> Option<NameRecord> {
        store.get(&name_key(name)).and_then(|b| serde_json::from_slice(b).ok())
    }

    fn has_index(store: &BTreeMap<Vec<u8>, Vec<u8>>, owner: &str, name: &str) -> bool {
        store.contains_key(&owner_key(owner, name))
    }

    #[test]
    fn names_follow_strict_rules() {
        assert!(valid_name("myshop"));
        assert!(valid_name("my-shop-2"));
        assert!(!valid_name("ab"));
        assert!(!valid_name("-shop"));
        assert!(!valid_name("shop-"));
        assert!(!valid_name("My-Shop"));
        assert!(!valid_name("shop.eo"));
        assert!(!valid_name(&"a".repeat(64)));
        let a = addr('a');
        assert_eq!(parse(&tx(&a, 1, &register_memo("shop", 2), 0)), Some(Action::Register { name: "shop".into(), years: 2 }));
        assert_eq!(parse(&tx(&a, 1, "eoname:reg:shop:0", 0)), None);
        assert_eq!(parse(&tx(&a, 1, "eoname:reg:shop:02", 0)), None);
        assert_eq!(parse(&tx(&a, 1, "eoname:reg:shop:11", 0)), None);
        assert_eq!(parse(&tx(&a, 1, "eoname:reg:shop:1:x", 0)), None);
        assert_eq!(parse(&tx(&a, 1, &give_memo("shop", &a), 0)), None, "giving a name to yourself is not a transfer");
        let mut to_other = tx(&a, 1, &register_memo("shop", 1), 0);
        to_other.to = addr('b');
        assert_eq!(parse(&to_other), None, "only a transaction to yourself carries a name");
        let mut paid = tx(&a, 1, &register_memo("shop", 1), 0);
        paid.amount = 1;
        assert_eq!(parse(&paid), None);
        let mut contract = tx(&a, 1, &register_memo("shop", 1), 0);
        contract.tx_type = "call".into();
        assert!(!is_name_tx(&contract));
        let mut untyped = tx(&a, 1, &register_memo("shop", 1), 0);
        untyped.tx_type = String::new();
        assert!(is_name_tx(&untyped), "plain transfers are stored with an empty type");
        assert_eq!(LedgerTx::default().tx_type, "", "the wallet builds transfers with an empty type");
    }

    #[test]
    fn first_paid_registration_wins_and_the_owner_alone_renews() {
        let (a, b) = (addr('a'), addr('b'));
        let mut s = BTreeMap::new();
        run(&mut s, 10, T0, &[tx(&a, 1, &register_memo("shop", 1), price_uegoc(1) - 1)]);
        assert!(rec(&s, "shop").is_none(), "an underpaid registration counts for nothing");

        run(&mut s, 11, T0, &[tx(&b, 1, &register_memo("shop", 1), price_uegoc(1)), tx(&a, 2, &register_memo("shop", 1), price_uegoc(1))]);
        let r = rec(&s, "shop").unwrap();
        assert_eq!(r.owner, a, "inside one block the order is fixed, so every node picks the same owner");
        assert_eq!(r.expires_at, T0 + YEAR_SECS);
        assert!(has_index(&s, &a, "shop"));
        assert!(!has_index(&s, &b, "shop"));

        run(&mut s, 12, T0 + 100, &[tx(&b, 2, &register_memo("shop", 3), price_uegoc(3))]);
        assert_eq!(rec(&s, "shop").unwrap().owner, a, "a live name cannot be taken");

        run(&mut s, 13, T0 + 100, &[tx(&a, 3, &register_memo("shop", 2), price_uegoc(2))]);
        assert_eq!(rec(&s, "shop").unwrap().expires_at, T0 + 3 * YEAR_SECS, "renewal adds to the end date");

        run(&mut s, 14, T0 + 200, &[tx(&a, 4, &register_memo("shop", MAX_YEARS), price_uegoc(MAX_YEARS))]);
        assert_eq!(rec(&s, "shop").unwrap().expires_at, T0 + 3 * YEAR_SECS, "no name is held more than ten years ahead");
    }

    #[test]
    fn an_expired_name_is_kept_for_its_owner_during_the_grace_period() {
        let (a, b) = (addr('a'), addr('b'));
        let mut s = BTreeMap::new();
        run(&mut s, 10, T0, &[tx(&a, 1, &register_memo("shop", 1), price_uegoc(1))]);
        let end = T0 + YEAR_SECS;
        run(&mut s, 11, end + GRACE_SECS, &[tx(&b, 1, &register_memo("shop", 1), price_uegoc(1))]);
        assert_eq!(rec(&s, "shop").unwrap().owner, a);
        run(&mut s, 12, end + GRACE_SECS + 1, &[tx(&b, 2, &register_memo("shop", 1), price_uegoc(1))]);
        let r = rec(&s, "shop").unwrap();
        assert_eq!(r.owner, b);
        assert_eq!(r.since_height, 12);
        assert!(!has_index(&s, &a, "shop"));
        assert!(has_index(&s, &b, "shop"));
    }

    #[test]
    fn only_the_owner_gives_a_live_name_away() {
        let (a, b, c) = (addr('a'), addr('b'), addr('c'));
        let mut s = BTreeMap::new();
        run(&mut s, 10, T0, &[tx(&a, 1, &register_memo("shop", 1), price_uegoc(1))]);
        run(&mut s, 11, T0 + 1, &[tx(&c, 1, &give_memo("shop", &c.replace('c', "d")), 0)]);
        assert_eq!(rec(&s, "shop").unwrap().owner, a);
        run(&mut s, 12, T0 + 2, &[tx(&a, 2, &give_memo("shop", &b), 0)]);
        let r = rec(&s, "shop").unwrap();
        assert_eq!(r.owner, b);
        assert_eq!(r.expires_at, T0 + YEAR_SECS, "a gift keeps the paid time");
        assert!(!has_index(&s, &a, "shop") && has_index(&s, &b, "shop"));
        run(&mut s, 13, T0 + YEAR_SECS + 1, &[tx(&b, 1, &give_memo("shop", &c), 0)]);
        assert_eq!(rec(&s, "shop").unwrap().owner, b, "an expired name cannot be given away");
    }

    fn answer(seed: u8, record: Option<NameRecord>) -> PeerAnswer {
        let kp = ego_core::KeyPair::from_bytes(&[seed; 32]).unwrap();
        let pk: [u8; 32] = kp.ed25519_public_key().as_bytes()[..32].try_into().unwrap();
        let mut a = PeerAnswer {
            name: "shop".into(),
            answerer: crate::market_chain::address_of(&pk),
            record,
            cursor: 500,
            pubkey: hex::encode(pk),
            signature: String::new(),
        };
        a.signature = hex::encode(kp.sign_ed25519(&answer_bytes(&a)).as_bytes());
        a
    }

    #[test]
    fn a_node_without_full_history_needs_two_agreeing_signed_answers() {
        let rec = |owner: &str| Some(NameRecord { name: "shop".into(), owner: owner.into(), expires_at: T0, since_height: 10, tx_hash: "0x1".into() });
        let (x, y, z) = (answer(1, rec("egot1x")), answer(2, rec("egot1x")), answer(3, rec("egot1y")));
        assert!(answer_signed(&x) && answer_signed(&y));
        assert_eq!(agree(&[x.clone()]), None, "one computer is not enough");
        assert_eq!(agree(&[x.clone(), x.clone()]), None, "the same computer twice is still one");
        assert_eq!(agree(&[x.clone(), y.clone()]), Some(rec("egot1x")));
        assert_eq!(agree(&[x.clone(), y.clone(), z]), None, "any disagreement means not confirmed");
        assert_eq!(agree(&[answer(4, None), answer(5, None)]), Some(None), "agreeing that nobody owns it counts too");
        let mut forged = x.clone();
        forged.record = rec("egot1thief");
        assert!(!answer_signed(&forged));
        let mut wrong_name = answer(6, rec("egot1x"));
        wrong_name.name = "other".into();
        assert!(!answer_signed(&wrong_name));
    }

    #[test]
    fn nothing_counts_before_the_switch() {
        assert_eq!(NAMES_FROM_HEIGHT, u64::MAX);
        let a = addr('a');
        let store: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
        assert!(apply_block(&store, 300_000, T0, &[tx(&a, 1, &register_memo("shop", 1), price_uegoc(1))]).is_empty());
        assert!(is_names_key(b"eon:n:shop"));
        assert!(is_names_key(CURSOR_KEY));
        assert!(!crate::state_cert::is_state_meta(b"eon:n:shop"), "names stay outside the certified state");
        assert!(!crate::state_cert::is_state_meta(CURSOR_KEY));
    }
}
