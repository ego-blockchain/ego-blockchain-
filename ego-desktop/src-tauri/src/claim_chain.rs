use crate::drs::Ov;
use crate::ledger::{LedgerBlock, LedgerTx};
use crate::pool_chain::Payout;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

pub const TX_CLAIM: &str = "testnet_claim";
pub const CLAIM_POOL_ADDR: &str = sys_addr!("testnetclaim0000000000000000000000000000");
pub const CLAIM_SECS: i64 = 365 * 86_400;
pub const CLAIM_FROM_HEIGHT: u64 = crate::drs::CHECKIN_FROM_HEIGHT;
pub const TESTNET_CHAIN_ID: u32 = 1;
pub const TESTNET_HRP: &str = "egot";

const SNAPSHOT_JSON: &str = include_str!("../testnet_snapshot.json");
const CLAIMED_PREFIX: &[u8] = b"n2claim:a:";
const SWEPT_KEY: &[u8] = b"n2claim:swept";
const DIGEST_DOMAIN: &[u8] = b"ego/testnet-snapshot/v1:";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    #[serde(default)]
    pub height: u64,
    #[serde(default)]
    pub block_hash: String,
    #[serde(default)]
    pub balances: Vec<(String, u64)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claimed {
    pub tx: String,
    pub to: String,
    pub amount: u64,
    pub height: u64,
}

pub fn active() -> bool {
    crate::net::is_mainnet()
}

pub fn snapshot() -> &'static Snapshot {
    static SNAP: OnceLock<Snapshot> = OnceLock::new();
    SNAP.get_or_init(|| serde_json::from_str(SNAPSHOT_JSON).unwrap_or_default())
}

fn table() -> &'static HashMap<String, u64> {
    static TABLE: OnceLock<HashMap<String, u64>> = OnceLock::new();
    TABLE.get_or_init(|| index(snapshot()))
}

fn index(s: &Snapshot) -> HashMap<String, u64> {
    let mut out = HashMap::new();
    for (a, v) in &s.balances {
        let e = out.entry(a.clone()).or_insert(0u64);
        *e = e.saturating_add(*v);
    }
    out
}

pub fn owed_to(testnet_addr: &str) -> u64 {
    table().get(testnet_addr).copied().unwrap_or(0)
}

pub fn total_of(s: &Snapshot) -> u64 {
    s.balances.iter().fold(0u64, |t, (_, v)| t.saturating_add(*v))
}

pub fn total() -> u64 {
    if active() {
        total_of(snapshot())
    } else {
        0
    }
}

pub fn digest_of(s: &Snapshot) -> String {
    let mut m = DIGEST_DOMAIN.to_vec();
    m.extend_from_slice(serde_json::to_string(s).unwrap_or_default().as_bytes());
    blake3::hash(&m).to_hex().to_string()
}

pub fn digest() -> String {
    digest_of(snapshot())
}

pub fn deadline(genesis_ts: i64) -> i64 {
    if genesis_ts <= 0 {
        return i64::MAX;
    }
    genesis_ts.saturating_add(CLAIM_SECS)
}

pub fn is_testnet_addr(a: &str) -> bool {
    match bech32::decode(a) {
        Ok((hrp, data, _)) => hrp == TESTNET_HRP && !data.is_empty() && a == a.to_ascii_lowercase(),
        Err(_) => false,
    }
}

pub fn snapshot_problems(s: &Snapshot) -> Vec<String> {
    let mut out = Vec::new();
    if s.balances.is_empty() {
        out.push("the testnet snapshot (testnet_snapshot.json) is empty".to_string());
        return out;
    }
    if s.height == 0 || s.block_hash.is_empty() {
        out.push("the testnet snapshot does not name the block it was taken at".to_string());
    }
    let mut seen = HashSet::new();
    let mut last = "";
    for (a, v) in &s.balances {
        if !is_testnet_addr(a) {
            out.push(format!("testnet snapshot entry {a} is not a testnet address"));
        }
        if *v == 0 {
            out.push(format!("testnet snapshot entry {a} carries nothing"));
        }
        if !seen.insert(a.as_str()) {
            out.push(format!("testnet snapshot names {a} twice"));
        }
        if a.as_str() < last {
            out.push("the testnet snapshot is not sorted by address".to_string());
        }
        last = a.as_str();
    }
    if total_of(s) >= crate::tokenomics::NODE_POOL_UEGOC {
        out.push("the testnet snapshot holds more than the node reward pool it is paid from".to_string());
    }
    out
}

pub fn is_claim(tx: &LedgerTx) -> bool {
    tx.tx_type == TX_CLAIM
}

fn derive(key: &[u8], chain_id: u32, hrp: &str, legacy: bool) -> String {
    let addr = if legacy {
        ego_core::EgoAddress::from_dilithium_pk(key, chain_id, ego_core::AddressType::EOA)
    } else {
        ego_core::EgoAddress::from_public_key_bytes(key, chain_id, ego_core::AddressType::EOA)
    };
    addr.to_bech32(hrp).unwrap_or_default()
}

pub fn testnet_twins(from: &str, ed25519_pubkey_hex: &str, dilithium_pubkey_hex: &str) -> Vec<String> {
    let chain = crate::net::CHAIN_ID as u32;
    let Some(ed) = hex::decode(ed25519_pubkey_hex).ok().filter(|e| e.len() == 32) else { return Vec::new() };
    let dil = hex::decode(dilithium_pubkey_hex).ok().filter(|d| !d.is_empty());
    let pq = dil.as_deref().map(ego_core::pq_key_hash);
    if !crate::net::key_owns_with(from, &ed, pq.as_ref(), chain) {
        return Vec::new();
    }
    let mut out = vec![derive(&ed, TESTNET_CHAIN_ID, TESTNET_HRP, false)];
    if let Some(d) = dil {
        out.push(derive(&d, TESTNET_CHAIN_ID, TESTNET_HRP, true));
    }
    out
}

pub fn testnet_twin_owed(ov: &Ov, owed: &dyn Fn(&str) -> u64, from: &str, ed25519_pubkey_hex: &str, dilithium_pubkey_hex: &str, tx_hash: &str) -> Option<String> {
    testnet_twins(from, ed25519_pubkey_hex, dilithium_pubkey_hex)
        .into_iter()
        .find(|t| owed(t) > 0 && claimed(ov, t).map_or(true, |c| c.tx == tx_hash))
}

fn claimed_key(testnet_addr: &str) -> Vec<u8> {
    [CLAIMED_PREFIX, testnet_addr.as_bytes()].concat()
}

pub fn claimed(ov: &Ov, testnet_addr: &str) -> Option<Claimed> {
    ov.get(&claimed_key(testnet_addr)).and_then(|v| serde_json::from_slice(&v).ok())
}

pub fn swept(ov: &Ov) -> bool {
    ov.get(SWEPT_KEY).is_some()
}

pub fn well_formed(tx: &LedgerTx) -> Result<(), String> {
    if !is_claim(tx) {
        return Err(format!("{} is not a testnet claim", tx.tx_type));
    }
    if tx.to != CLAIM_POOL_ADDR || tx.amount != 0 || tx.fee_uegoc != 0 {
        return Err("a testnet claim is a zero-amount, zero-fee transaction to the claim pool".into());
    }
    if !tx.call_args.is_empty() {
        return Err("a testnet claim carries no arguments".into());
    }
    Ok(())
}

pub fn check(ov: &Ov, genesis_ts: i64, owed: &dyn Fn(&str) -> u64, tx: &LedgerTx, height: u64, at: i64) -> Result<(String, u64), String> {
    well_formed(tx)?;
    if height < CLAIM_FROM_HEIGHT {
        return Err(format!("testnet claims open at block {CLAIM_FROM_HEIGHT}"));
    }
    if at >= deadline(genesis_ts) {
        return Err("the year for claiming testnet coins is over".into());
    }
    let twins = testnet_twins(&tx.from, &tx.public_key_ed25519, &tx.dilithium_pubkey);
    if twins.is_empty() {
        return Err("the claim is not signed by keys that own its sender".to_string());
    }
    let held: Vec<String> = twins.into_iter().filter(|t| owed(t) > 0).collect();
    let Some(first) = held.first() else {
        return Err(format!("{} held no coins in the testnet snapshot", testnet_twins(&tx.from, &tx.public_key_ed25519, &tx.dilithium_pubkey).join(" and ")));
    };
    match held.iter().find(|t| claimed(ov, t).map_or(true, |c| c.tx == tx.hash)) {
        Some(twin) => Ok((twin.clone(), owed(twin))),
        None => Err(format!("the coins of {first} were already claimed in {}", claimed(ov, first).map(|c| c.tx).unwrap_or_default())),
    }
}

pub fn admit(tx: &LedgerTx) -> Result<(), String> {
    if !active() || !is_claim(tx) {
        return Ok(());
    }
    let ov = Ov::new(crate::chain_db::global_db());
    let next = crate::chain_db::local_chain_height().saturating_add(1);
    check(&ov, crate::net::GENESIS_TS, &owed_to, tx, next, chrono::Utc::now().timestamp()).map(|_| ())
}

pub fn validate_with(ov: &Ov, genesis_ts: i64, owed: &dyn Fn(&str) -> u64, block: &LedgerBlock, txs: &[LedgerTx]) -> Result<(), String> {
    let mut twins = HashSet::new();
    for tx in txs.iter().filter(|t| is_claim(t)) {
        let (twin, _) = check(ov, genesis_ts, owed, tx, block.height, block.timestamp).map_err(|e| format!("testnet claim {} refused: {e}", tx.hash))?;
        if !twins.insert(twin.clone()) {
            return Err(format!("block {} claims the coins of {twin} twice", block.height));
        }
    }
    Ok(())
}

pub fn validate(ov: &Ov, block: &LedgerBlock, txs: &[LedgerTx]) -> Result<(), String> {
    if !active() {
        if let Some(tx) = txs.iter().find(|t| is_claim(t)) {
            return Err(format!("testnet claim {} refused: claims exist only on mainnet", tx.hash));
        }
        return Ok(());
    }
    validate_with(ov, crate::net::GENESIS_TS, &owed_to, block, txs)
}

pub struct Planner {
    twins: HashSet<String>,
}

impl Planner {
    pub fn new() -> Self {
        Self { twins: HashSet::new() }
    }

    pub fn take(&mut self, ov: &Ov, tx: &LedgerTx, height: u64, at: i64) -> bool {
        if !is_claim(tx) {
            return true;
        }
        active() && self.take_with(ov, crate::net::GENESIS_TS, &owed_to, tx, height, at)
    }

    pub fn take_with(&mut self, ov: &Ov, genesis_ts: i64, owed: &dyn Fn(&str) -> u64, tx: &LedgerTx, height: u64, at: i64) -> bool {
        match check(ov, genesis_ts, owed, tx, height, at) {
            Ok((twin, _)) => self.twins.insert(twin),
            Err(_) => false,
        }
    }
}

pub fn settle_with(
    ov: &mut Ov,
    genesis_ts: i64,
    owed: &dyn Fn(&str) -> u64,
    block: &LedgerBlock,
    txs: &[&LedgerTx],
    balance: &dyn Fn(&str) -> u64,
) -> Vec<Payout> {
    let mut out = Vec::new();
    let mut left = balance(CLAIM_POOL_ADDR);
    for tx in txs.iter().filter(|t| is_claim(t)) {
        let Ok((twin, amount)) = check(ov, genesis_ts, owed, tx, block.height, block.timestamp) else { continue };
        if claimed(ov, &twin).is_some() {
            continue;
        }
        let pay = amount.min(left);
        left -= pay;
        let rec = Claimed { tx: tx.hash.clone(), to: tx.from.clone(), amount: pay, height: block.height };
        ov.put(claimed_key(&twin), serde_json::to_vec(&rec).unwrap_or_default());
        tracing::info!("[Claims] {twin} claimed {pay} uEGOC to {}", tx.from);
        if pay > 0 {
            out.push(Payout { from: CLAIM_POOL_ADDR.to_string(), to: tx.from.clone(), amount: pay, grant: tx.hash.clone() });
        }
    }
    if block.height >= CLAIM_FROM_HEIGHT && block.timestamp >= deadline(genesis_ts) && !swept(ov) {
        ov.put(SWEPT_KEY.to_vec(), block.height.to_le_bytes().to_vec());
        tracing::info!("[Claims] the claim year is over; {left} uEGOC unclaimed go to the Ecosystem pool");
        if left > 0 {
            out.push(Payout {
                from: CLAIM_POOL_ADDR.to_string(),
                to: crate::chain_db::ECOSYSTEM_ADDR.to_string(),
                amount: left,
                grant: "testnet-claims-unclaimed".to_string(),
            });
        }
    }
    out
}

pub fn settle(ov: &mut Ov, block: &LedgerBlock, txs: &[&LedgerTx], balance: &dyn Fn(&str) -> u64) -> Vec<Payout> {
    if !active() {
        return Vec::new();
    }
    settle_with(ov, crate::net::GENESIS_TS, &owed_to, block, txs, balance)
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_800_000_000;
    const EGOC: u64 = 1_000_000;
    const H: u64 = CLAIM_FROM_HEIGHT;

    struct Holder {
        kp: ego_core::KeyPair,
        main: String,
        test: String,
    }

    fn holder() -> Holder {
        let kp = ego_core::KeyPair::generate();
        let ed = kp.ed25519_public_key();
        let main = kp.derive_bech32_address(crate::net::CHAIN_ID as u32, ego_core::AddressType::EOA, crate::net::HRP).unwrap();
        let test = derive(ed.as_bytes(), TESTNET_CHAIN_ID, TESTNET_HRP, false);
        Holder { kp, main, test }
    }

    fn claim_tx(h: &Holder, nonce: u64) -> LedgerTx {
        let mut tx = LedgerTx {
            from: h.main.clone(),
            to: CLAIM_POOL_ADDR.to_string(),
            amount: 0,
            fee_uegoc: 0,
            nonce,
            tx_type: TX_CLAIM.to_string(),
            chain_id: crate::net::CHAIN_ID,
            public_key_ed25519: hex::encode(h.kp.ed25519_public_key().as_bytes()),
            dilithium_pubkey: hex::encode(&h.kp.dilithium_public_key().key_data),
            ..LedgerTx::default()
        };
        tx.hash = format!("0xclaim{}{nonce}", &h.main[h.main.len() - 8..]);
        tx
    }

    fn block(height: u64, timestamp: i64) -> LedgerBlock {
        LedgerBlock { height, timestamp, ..LedgerBlock::default() }
    }

    fn owed_map(entries: &[(&str, u64)]) -> HashMap<String, u64> {
        entries.iter().map(|(a, v)| (a.to_string(), *v)).collect()
    }

    #[test]
    fn a_holder_claims_their_testnet_coins_once_to_the_same_key_on_mainnet() {
        let h = holder();
        let owed = owed_map(&[(&h.test, 1_234 * EGOC)]);
        let lookup = |a: &str| owed.get(a).copied().unwrap_or(0);
        let mut ov = Ov::memory();
        let tx = claim_tx(&h, 1);
        let paid = settle_with(&mut ov, T0, &lookup, &block(H + 10, T0 + 60), &[&tx], &|_| 2_000 * EGOC);
        assert_eq!(paid, vec![Payout { from: CLAIM_POOL_ADDR.into(), to: h.main.clone(), amount: 1_234 * EGOC, grant: tx.hash.clone() }]);
        let again = claim_tx(&h, 2);
        assert!(check(&ov, T0, &lookup, &again, H + 11, T0 + 120).unwrap_err().contains("already claimed"));
        assert!(settle_with(&mut ov, T0, &lookup, &block(H + 11, T0 + 120), &[&again], &|_| 766 * EGOC).is_empty());
        assert!(check(&ov, T0, &lookup, &tx, H + 11, T0 + 120).is_ok(), "the claim that paid still validates when its block is checked again");
    }

    #[test]
    fn nobody_can_claim_coins_for_a_key_they_do_not_hold() {
        let victim = holder();
        let thief = holder();
        let owed = owed_map(&[(&victim.test, 500 * EGOC)]);
        let lookup = |a: &str| owed.get(a).copied().unwrap_or(0);
        let ov = Ov::memory();
        let mut forged = claim_tx(&thief, 1);
        forged.from = victim.main.clone();
        assert!(check(&ov, T0, &lookup, &forged, H, T0).is_err());
        let own = claim_tx(&thief, 1);
        assert!(check(&ov, T0, &lookup, &own, H, T0).unwrap_err().contains("held no coins"));
    }

    #[test]
    fn a_claim_must_be_free_and_carry_nothing() {
        let h = holder();
        let owed = owed_map(&[(&h.test, EGOC)]);
        let lookup = |a: &str| owed.get(a).copied().unwrap_or(0);
        let ov = Ov::memory();
        let changes: [fn(&mut LedgerTx); 4] = [
            |t: &mut LedgerTx| t.amount = 1,
            |t: &mut LedgerTx| t.fee_uegoc = 1,
            |t: &mut LedgerTx| t.to = t.from.clone(),
            |t: &mut LedgerTx| t.call_args = "x".into(),
        ];
        for change in changes {
            let mut tx = claim_tx(&h, 1);
            change(&mut tx);
            assert!(check(&ov, T0, &lookup, &tx, H, T0).is_err());
        }
    }

    #[test]
    fn a_block_cannot_pay_the_same_testnet_address_twice() {
        let h = holder();
        let owed = owed_map(&[(&h.test, EGOC)]);
        let lookup = |a: &str| owed.get(a).copied().unwrap_or(0);
        let ov = Ov::memory();
        let txs = vec![claim_tx(&h, 1), claim_tx(&h, 2)];
        assert!(validate_with(&ov, T0, &lookup, &block(H + 5, T0), &txs).unwrap_err().contains("twice"));
        assert!(validate_with(&ov, T0, &lookup, &block(H + 5, T0), &txs[..1]).is_ok());
    }

    #[test]
    fn after_a_year_claims_stop_and_what_is_left_goes_to_the_ecosystem_pool_once() {
        let a = holder();
        let b = holder();
        let owed = owed_map(&[(&a.test, 300 * EGOC), (&b.test, 700 * EGOC)]);
        let lookup = |x: &str| owed.get(x).copied().unwrap_or(0);
        let mut ov = Ov::memory();
        let paid = settle_with(&mut ov, T0, &lookup, &block(H + 2, T0 + 10), &[&claim_tx(&a, 1)], &|_| 1_000 * EGOC);
        assert_eq!(paid.len(), 1);
        let end = deadline(T0);
        let late = claim_tx(&b, 1);
        assert!(check(&ov, T0, &lookup, &late, H + 9, end).unwrap_err().contains("year"));
        let swept_now = settle_with(&mut ov, T0, &lookup, &block(H + 9, end), &[&late], &|_| 700 * EGOC);
        assert_eq!(swept_now, vec![Payout {
            from: CLAIM_POOL_ADDR.into(),
            to: crate::chain_db::ECOSYSTEM_ADDR.into(),
            amount: 700 * EGOC,
            grant: "testnet-claims-unclaimed".into(),
        }]);
        assert!(settle_with(&mut ov, T0, &lookup, &block(H + 10, end + 5), &[], &|_| 0).is_empty());
    }

    #[test]
    fn a_proposal_takes_one_claim_per_testnet_address() {
        let h = holder();
        let stranger = holder();
        let owed = owed_map(&[(&h.test, EGOC)]);
        let lookup = |a: &str| owed.get(a).copied().unwrap_or(0);
        let mut plan = Planner::new();
        let ov = Ov::memory();
        let other = LedgerTx { tx_type: "transfer".into(), ..LedgerTx::default() };
        assert!(plan.take(&ov, &other, H, T0));
        assert!(plan.take_with(&ov, T0, &lookup, &claim_tx(&h, 1), H, T0));
        assert!(!plan.take_with(&ov, T0, &lookup, &claim_tx(&h, 2), H, T0));
        assert!(!plan.take_with(&ov, T0, &lookup, &claim_tx(&stranger, 1), H, T0));
    }

    #[test]
    fn claims_wait_for_the_block_after_which_history_is_never_rebuilt() {
        let h = holder();
        let owed = owed_map(&[(&h.test, EGOC)]);
        let lookup = |a: &str| owed.get(a).copied().unwrap_or(0);
        let mut ov = Ov::memory();
        assert!(check(&ov, T0, &lookup, &claim_tx(&h, 1), H - 1, T0).unwrap_err().contains("open at block"));
        assert!(settle_with(&mut ov, T0, &lookup, &block(H - 1, T0), &[&claim_tx(&h, 1)], &|_| EGOC).is_empty());
        assert!(settle_with(&mut ov, 0, &lookup, &block(H + 1, i64::MAX - 1), &[], &|_| EGOC).is_empty(), "no launch time set means the claim year has not started");
    }

    #[test]
    fn the_snapshot_check_finds_bad_entries() {
        let h = holder();
        let good = Snapshot { height: 5, block_hash: "ab".into(), balances: vec![(h.test.clone(), EGOC)] };
        assert!(snapshot_problems(&good).is_empty(), "{:?}", snapshot_problems(&good));
        assert!(!snapshot_problems(&Snapshot::default()).is_empty());
        let twice = Snapshot { balances: vec![(h.test.clone(), EGOC), (h.test.clone(), EGOC)], ..good.clone() };
        assert!(snapshot_problems(&twice).iter().any(|p| p.contains("twice")));
        let ego1 = derive(h.kp.ed25519_public_key().as_bytes(), 0, "ego", false);
        let mainnet_addr = Snapshot { balances: vec![(ego1, EGOC)], ..good.clone() };
        assert!(!snapshot_problems(&mainnet_addr).is_empty());
        let pool = Snapshot { balances: vec![("egot1nodepool000000000000000000000000000000000".into(), EGOC)], ..good.clone() };
        assert!(!snapshot_problems(&pool).is_empty());
        let zero = Snapshot { balances: vec![(h.test.clone(), 0)], ..good };
        assert!(snapshot_problems(&zero).iter().any(|p| p.contains("nothing")));
        assert_ne!(digest_of(&twice), digest_of(&zero));
    }
}
