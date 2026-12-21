use crate::chain_db::{read_u64_le, u64_le, CF_META, NODE_POOL_ADDR};
use crate::ledger::{LedgerBlock, LedgerTx};
use rocksdb::{WriteBatch, DB};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const CHECKIN_FROM_HEIGHT: u64 = crate::net::at(32_000, 100);
pub const DRS_FROM_HEIGHT: u64 = crate::net::at(32_601, 701);
pub const FAST_START_HEIGHT: u64 = crate::net::at(32_350, 450);
const FAST_START_RECOUNT_MAX: u64 = 100_000;

pub fn min_streak(period: u64) -> u32 {
    if period >= period_of(FAST_START_HEIGHT) { 1 } else { MIN_STREAK }
}
pub const EPOCH: u64 = 100;
pub const SHORT_EPOCH: u64 = 20;
pub const SHORT_EPOCH_FROM_HEIGHT: u64 = crate::net::at(40_601, 1_301);
const SHORT_EPOCH_FIRST: u64 = (SHORT_EPOCH_FROM_HEIGHT - 1) / EPOCH;
const _: () = assert!(SHORT_EPOCH_FROM_HEIGHT % EPOCH == 1);
pub const SHORT_READY_DEADLINE: u64 = 18;
pub const WEIGHT_LEAD: u64 = 50;
pub const COMMITTEE_SIZE: usize = 32;
pub const MIN_COMMITTEE: usize = 3;
pub const BLOCK_COMMITTEE: usize = 4;
pub const WIDE_COMMITTEE: usize = 8;
pub const WIDE_POOL_MIN: usize = 16;
pub const WIDE_COMMITTEE_FROM_HEIGHT: u64 = SHORT_EPOCH_FROM_HEIGHT;
pub const WIDE_LAST_MAKERS_KEEP: usize = 32;
pub const DRAW_V2_FROM_HEIGHT: u64 = crate::net::at(32_640, 740);
pub const READY_V2_EPOCH: u64 = crate::net::at(328, 9);
pub const READY_V3_EPOCH: u64 = crate::net::at(329, 10);
pub const DRAW_V3_FROM_HEIGHT: u64 = crate::net::at(32_851, 951);
pub const LAST_MAKERS_KEEP: usize = 16;
pub const SPLIT_FROM_HEIGHT: u64 = crate::net::at(32_901, 1_001);
pub const TENDERMINT_FROM_HEIGHT: u64 = crate::net::at(33_101, 1);
pub const SKIP_FROM_HEIGHT: u64 = crate::net::at(39_523, 1);
pub const GENESIS_COMMITTEE_UNTIL_HEIGHT: u64 = crate::net::at(0, 1_301);
pub const WIDEN_FROM_HEIGHT: u64 = crate::net::at(42_292, 1_301);
pub const WIDEN_FROM_ATTEMPT: u32 = 2;
pub const WIDEN_ANCHORED_ATTEMPTS: u32 = 32;
pub const WIDEN_V2_FROM_HEIGHT: u64 = crate::net::at(42_311, 1_301);
pub const WIDEN_V2_ANCHORED_ATTEMPTS: u32 = 8;
pub const TM_CARRY_FROM_HEIGHT: u64 = crate::net::at(42_397, 1_301);
const TM_CARRY_EPOCHS: u64 = 16;
pub const LIVE_SEATS_FROM_HEIGHT: u64 = crate::net::at(79_841, 1_301);
const LIVE_SEAT_EPOCHS: u64 = 3;
pub const PROVEN_DRAW_FROM_HEIGHT: u64 = crate::net::at(300_401, 1_301);
pub const PROVEN_WIDE_EVERY: u32 = 4;
const WIDEN_READY_EPOCHS: u64 = 8;
const WIDEN_MAX_OUTSIDERS: usize = 512;
pub const RULE_CHANGES: &[u64] = &[crate::net::at(32_801, 901), crate::net::at(32_901, 1_001), DRAW_V3_FROM_HEIGHT, SPLIT_FROM_HEIGHT, PAY_V2_READY_FROM_HEIGHT, MACHINE_READY_FROM_HEIGHT, MACHINE_RESERVE_READY_FROM_HEIGHT, SAFU_READY_FROM_HEIGHT, RANDAO_V2_READY_FROM_HEIGHT, PROVEN_DRAW_READY_FROM_HEIGHT];

pub const PROVEN_DRAW_READY_FROM_HEIGHT: u64 = PROVEN_DRAW_FROM_HEIGHT.saturating_add(SHORT_EPOCH);
pub const RANDAO_V2_FROM_HEIGHT: u64 = crate::net::at(u64::MAX, 1_301);
pub const RANDAO_V2_READY_FROM_HEIGHT: u64 = RANDAO_V2_FROM_HEIGHT.saturating_add(SHORT_EPOCH);
const _: () = assert!(RANDAO_V2_FROM_HEIGHT == u64::MAX || (RANDAO_V2_FROM_HEIGHT - SHORT_EPOCH_FROM_HEIGHT) % SHORT_EPOCH == 0);
pub const SAFU_READY_FROM_HEIGHT: u64 = crate::tokenomics::SAFU_FROM_HEIGHT.saturating_add(SHORT_EPOCH);
const _: () = assert!(crate::tokenomics::SAFU_FROM_HEIGHT == u64::MAX || (crate::tokenomics::SAFU_FROM_HEIGHT - SHORT_EPOCH_FROM_HEIGHT) % SHORT_EPOCH == 0);
const KEY_STORAGE_TOTAL: &[u8] = b"n2swt";
const KEY_LAST_MAKERS: &[u8] = b"n2last";

pub fn ready_version(epoch: u64) -> u32 {
    let first = epoch_start(epoch);
    1 + RULE_CHANGES.iter().filter(|h| **h <= first).count() as u32
}

pub const EARLY_SAFU_READY_FROM_HEIGHT: u64 = crate::net::at(224_061, SAFU_READY_FROM_HEIGHT);

pub fn early_safu_ready_message(epoch: u64, seed: &str) -> Option<Vec<u8>> {
    let first = epoch_start(epoch);
    (EARLY_SAFU_READY_FROM_HEIGHT..SAFU_READY_FROM_HEIGHT)
        .contains(&first)
        .then(|| format!("ego/ready/v{}:{epoch}:{seed}", ready_version(epoch) + 1).into_bytes())
}
pub const MISS_RULE_FROM_HEIGHT: u64 = crate::net::at(32_750, 0);
pub const MISS_LIMIT: u32 = 2;
pub const MISS_RULE_UNTIL_HEIGHT: u64 = crate::net::at(32_766, 0);

pub fn miss_rule_active(height: u64) -> bool {
    (MISS_RULE_FROM_HEIGHT..MISS_RULE_UNTIL_HEIGHT).contains(&height)
}
pub const MISS_RULE_V2_FROM_HEIGHT: u64 = crate::net::at(u64::MAX, 1_301);
pub const MISS_LIMIT_V2: u32 = 3;
pub const MISS_CAP_V2: u32 = 8;

pub fn miss_rule_v2_active(height: u64) -> bool {
    height >= MISS_RULE_V2_FROM_HEIGHT
}

pub fn miss_floor(pool: usize) -> usize {
    (MIN_COMMITTEE + 2).max(pool - pool / 3)
}
pub const ROTA_LEN: usize = 128;
pub const READY_DEADLINE: u64 = 90;
pub const CHECKIN_INTERVAL_SECS: i64 = 12 * 3600;
pub const STREAK_GAP_SECS: i64 = 26 * 3600;
pub const MIN_STREAK: u32 = 4;
pub const UPTIME_CAP: u64 = 60;
pub const STORAGE_POINTS_PER_GB: u64 = 10;
pub const STORAGE_CAP: u64 = 10_000;
pub const COVERAGE_POINTS_PER_WITNESS: u64 = 2;
pub const COVERAGE_CAP_WITNESSES: u64 = 20;
pub const COVERAGE_VALID_SECS: i64 = 8 * 86_400;
pub const COVERAGE_MIN_SPACING_SECS: i64 = 6 * 86_400;
pub const MAX_WITNESSES: usize = 32;
pub const MAX_COVERAGE_PROOFS_PER_BLOCK: usize = 512;
pub const TX_COVERAGE_BATCH: &str = "coverage_batch";
pub const NODE_REWARD_PER_DAY_UEGOC: u64 = 50_000 * 1_000_000;
pub const CHECKIN_HALVING_START_TS: i64 = if cfg!(feature = "mainnet") { crate::net::GENESIS_TS } else { 1_792_382_606 };
pub const CHECKIN_HALVING_SECS: i64 = 1_461 * 86_400;

pub fn node_reward_per_day_at(at: i64) -> u64 {
    let era = at.saturating_sub(CHECKIN_HALVING_START_TS).max(0) / CHECKIN_HALVING_SECS;
    if era >= 64 { 0 } else { NODE_REWARD_PER_DAY_UEGOC >> era }
}

pub const NODE_PAY_V2_FROM_HEIGHT: u64 = crate::net::at(117_781, 1_301);
pub const PAY_V2_READY_FROM_HEIGHT: u64 = NODE_PAY_V2_FROM_HEIGHT + SHORT_EPOCH;
pub const PAY_V2_RESTART_HEIGHT: u64 = crate::net::at(117_786, 1_301);
const _: () = assert!((NODE_PAY_V2_FROM_HEIGHT - SHORT_EPOCH_FROM_HEIGHT) % SHORT_EPOCH == 0);
const PAY_V2_CLEAR_MAX: usize = 1_000_000;
pub const NODE_REWARD_V2_PER_DAY_UEGOC: u64 = 13_689_253_948;
pub const NODE_PAY_ERAS: i64 = 30;
pub const RANK_PAY_SETTLE_SECS: i64 = STREAK_GAP_SECS + 3_600;
pub const EARLY_RANKS: u64 = 100;
pub const MIDDLE_RANKS: u64 = 1_000;
pub const LATE_RANKS: u64 = 10_000;

pub const MACHINE_RULE_FROM_HEIGHT: u64 = crate::net::at(192_341, 1_301);
pub const MACHINE_READY_FROM_HEIGHT: u64 = MACHINE_RULE_FROM_HEIGHT.saturating_add(SHORT_EPOCH);
const _: () = assert!(MACHINE_RULE_FROM_HEIGHT == u64::MAX || (MACHINE_RULE_FROM_HEIGHT - SHORT_EPOCH_FROM_HEIGHT) % SHORT_EPOCH == 0);
pub const TX_MACHINE_BIND: &str = "machine_bind";
pub const NODES_PAID_PER_MACHINE: usize = 2;
pub const MACHINE_IDLE_SECS: i64 = 7 * 86_400;
pub const MACHINE_REBIND_SECS: i64 = CHECKIN_INTERVAL_SECS;
pub const MACHINE_BIND_RETRY_SECS: i64 = 600;
pub const MACHINE_RESERVE_FROM_HEIGHT: u64 = crate::net::at(193_781, 1_301);
pub const MACHINE_RESERVE_READY_FROM_HEIGHT: u64 = MACHINE_RESERVE_FROM_HEIGHT.saturating_add(SHORT_EPOCH);
const _: () = assert!(MACHINE_RESERVE_FROM_HEIGHT == u64::MAX || (MACHINE_RESERVE_FROM_HEIGHT - SHORT_EPOCH_FROM_HEIGHT) % SHORT_EPOCH == 0);
pub const MACHINE_RESERVE_WEIGHT: u64 = 1;

#[cfg(test)]
thread_local! {
    static TEST_MACHINE_RULE_FROM: std::cell::Cell<u64> = const { std::cell::Cell::new(u64::MAX) };
    static TEST_MACHINE_RESERVE_FROM: std::cell::Cell<u64> = const { std::cell::Cell::new(u64::MAX) };
}

fn machine_rule_from() -> u64 {
    #[cfg(test)]
    {
        let from = TEST_MACHINE_RULE_FROM.with(|c| c.get());
        if from != u64::MAX {
            return from;
        }
    }
    MACHINE_RULE_FROM_HEIGHT
}

pub fn machine_rule_active(height: u64) -> bool {
    let from = machine_rule_from();
    from != u64::MAX && height >= from
}

fn machine_reserve_from() -> u64 {
    #[cfg(test)]
    {
        let from = TEST_MACHINE_RESERVE_FROM.with(|c| c.get());
        if from != u64::MAX {
            return from;
        }
    }
    MACHINE_RESERVE_FROM_HEIGHT
}

fn machine_reserve_in_period(period: u64) -> bool {
    let from = machine_reserve_from();
    from != u64::MAX && period > period_of(from)
}

fn machine_rule_in_period(period: u64) -> bool {
    let from = machine_rule_from();
    from != u64::MAX && period > period_of(from)
}

pub fn node_reward_per_day(height: u64, at: i64) -> u64 {
    if height < NODE_PAY_V2_FROM_HEIGHT {
        return node_reward_per_day_at(at);
    }
    let era = at.saturating_sub(CHECKIN_HALVING_START_TS).max(0) / CHECKIN_HALVING_SECS;
    if era >= NODE_PAY_ERAS { 0 } else { NODE_REWARD_V2_PER_DAY_UEGOC >> era }
}

pub const STAKE_PAY_PER_DAY_UEGOC: u64 = 47_912_388_819;
const STAKE_SCALE: u128 = 1_000_000_000_000_000_000;
const STAKE_MIGRATE_MAX: usize = 100_000;

pub fn stake_per_day(height: u64, at: i64) -> u64 {
    if height < NODE_PAY_V2_FROM_HEIGHT {
        return 0;
    }
    let era = at.saturating_sub(CHECKIN_HALVING_START_TS).max(0) / CHECKIN_HALVING_SECS;
    if era >= NODE_PAY_ERAS { 0 } else { STAKE_PAY_PER_DAY_UEGOC >> era }
}

pub fn early_mult_milli(rank: u64) -> u64 {
    if rank < EARLY_RANKS {
        10_000
    } else if rank < MIDDLE_RANKS {
        7_000 - 5_500 * (rank - EARLY_RANKS) / (MIDDLE_RANKS - EARLY_RANKS)
    } else if rank < LATE_RANKS {
        1_500 - 500 * (rank - MIDDLE_RANKS) / (LATE_RANKS - MIDDLE_RANKS)
    } else {
        1_000
    }
}
pub const MAX_CHECKINS_PER_BLOCK: usize = 2_048;
pub const MAX_EXPIRIES_PER_BLOCK: usize = 20_000;
pub const ANCHOR_MAX_AGE: u64 = 300;
pub const TREE_LEVELS: u32 = 8;
const TREE_FANOUT_BITS: u32 = 4;
const TREE_FANOUT: u64 = 1 << TREE_FANOUT_BITS;
pub const TX_CHECKIN_BATCH: &str = "checkin_batch";
pub const TX_READY_BATCH: &str = "ready_batch";
pub const TX_TM_READY_BATCH: &str = "tm_ready_batch";
const GB: u64 = 1_000_000_000;
const KEY_COUNT: &[u8] = b"n2count";
const KEY_ELIGIBLE: &[u8] = b"n2elig";
const KEY_PAY_SINCE: &[u8] = b"n2pays";
const KEY_RANK_NEXT: &[u8] = b"n2rkn";
const KEY_PAY_BASE_TOTAL: &[u8] = b"n2pbt";
const KEY_PAY_STORAGE_TOTAL: &[u8] = b"n2pst";

const KEY_STAKE_ACC: &[u8] = b"n2sk";

fn staker_key(addr: &str) -> Vec<u8> {
    format!("n2st:{addr}").into_bytes()
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Staker {
    pub principal: u64,
    pub lock_days: u32,
    pub act_milli: u64,
    pub points: u128,
    pub snap: u128,
    pub owed: u64,
}

impl Staker {
    fn encode(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(60);
        v.extend_from_slice(&self.principal.to_le_bytes());
        v.extend_from_slice(&self.lock_days.to_le_bytes());
        v.extend_from_slice(&self.act_milli.to_le_bytes());
        v.extend_from_slice(&self.points.to_le_bytes());
        v.extend_from_slice(&self.snap.to_le_bytes());
        v.extend_from_slice(&self.owed.to_le_bytes());
        v
    }

    fn decode(b: &[u8]) -> Option<Self> {
        if b.len() < 60 {
            return None;
        }
        Some(Self {
            principal: u64::from_le_bytes(b[0..8].try_into().ok()?),
            lock_days: u32::from_le_bytes(b[8..12].try_into().ok()?),
            act_milli: u64::from_le_bytes(b[12..20].try_into().ok()?),
            points: u128::from_le_bytes(b[20..36].try_into().ok()?),
            snap: u128::from_le_bytes(b[36..52].try_into().ok()?),
            owed: u64::from_le_bytes(b[52..60].try_into().ok()?),
        })
    }

    fn pending(&self, r: u128) -> u64 {
        (self.points.saturating_mul(r.saturating_sub(self.snap)) / STAKE_SCALE).min(u64::MAX as u128) as u64
    }
}

pub fn load_staker(ov: &Ov, addr: &str) -> Option<Staker> {
    ov.get(&staker_key(addr)).and_then(|v| Staker::decode(&v))
}

pub fn stake_acc(ov: &Ov) -> (u128, i64, u128) {
    match ov.get(KEY_STAKE_ACC) {
        Some(v) if v.len() >= 40 => (
            u128::from_le_bytes(v[0..16].try_into().unwrap_or([0; 16])),
            i64::from_le_bytes(v[16..24].try_into().unwrap_or([0; 8])),
            u128::from_le_bytes(v[24..40].try_into().unwrap_or([0; 16])),
        ),
        _ => (0, 0, 0),
    }
}

fn put_stake_acc(ov: &mut Ov, r: u128, last: i64, total: u128) {
    let mut v = Vec::with_capacity(40);
    v.extend_from_slice(&r.to_le_bytes());
    v.extend_from_slice(&last.to_le_bytes());
    v.extend_from_slice(&total.to_le_bytes());
    ov.put(KEY_STAKE_ACC.to_vec(), v);
}

pub fn lock_milli(lock_days: u32) -> u64 {
    crate::tokenomics::effective_apr_bps(lock_days) * 1_000 / crate::tokenomics::STAKING_APR_BPS.max(1)
}

pub fn activity_of(rec: &NodeRec, at: i64) -> u64 {
    if rec.streak >= MIN_STREAK && at.saturating_sub(rec.last_checkin) <= STREAK_GAP_SECS {
        2_000 + storage_points(rec, at) * 1_000 / STORAGE_CAP
    } else {
        1_000
    }
}

pub fn activity_milli(ov: &Ov, addr: &str, at: i64) -> u64 {
    load_rec(ov, addr).map_or(1_000, |rec| activity_of(&rec, at))
}

pub fn stake_points(principal: u64, lock_days: u32, act_milli: u64) -> u128 {
    principal as u128 * lock_milli(lock_days) as u128 * act_milli as u128 / 1_000_000
}

pub fn stake_point_rate_bps(height: u64, at: i64, total_points: u128) -> u64 {
    let base = crate::tokenomics::STAKING_APR_BPS;
    if total_points == 0 {
        return base;
    }
    let budget = stake_per_day(height, at) as u128 * 365 * 10_000 / total_points;
    (base as u128).min(budget) as u64
}

fn accrue_stake(ov: &mut Ov, height: u64, at: i64) {
    let (r, last, total) = stake_acc(ov);
    let dt = if last == 0 { 0 } else { at.saturating_sub(last).clamp(0, 86_400) as u128 };
    let mut next = r;
    if total > 0 && dt > 0 {
        let nominal = STAKE_SCALE * crate::tokenomics::STAKING_APR_BPS as u128 * dt
            / (10_000 * crate::tokenomics::SECONDS_PER_YEAR as u128);
        let budget = stake_per_day(height, at) as u128 * dt * STAKE_SCALE / (86_400 * total);
        next = r.saturating_add(nominal.min(budget));
    }
    if next != r || last != at {
        put_stake_acc(ov, next, at, total);
    }
}

fn set_staker(ov: &mut Ov, addr: &str, principal: u64, lock_days: u32, act_milli: u64) {
    let (r, last, total) = stake_acc(ov);
    let old = load_staker(ov, addr);
    let mut st = old.unwrap_or_default();
    if old.is_some() {
        st.owed = st.owed.saturating_add(st.pending(r));
    }
    st.snap = r;
    let old_points = old.map_or(0, |o| o.points);
    st.principal = principal;
    st.lock_days = lock_days;
    st.act_milli = act_milli;
    st.points = stake_points(principal, lock_days, act_milli);
    ov.put(staker_key(addr), st.encode());
    put_stake_acc(ov, r, last, total.saturating_sub(old_points).saturating_add(st.points));
}

fn remove_staker(ov: &mut Ov, addr: &str) {
    if let Some(st) = load_staker(ov, addr) {
        let (r, last, total) = stake_acc(ov);
        put_stake_acc(ov, r, last, total.saturating_sub(st.points));
        ov.del(staker_key(addr));
    }
}

pub fn stake_owed(ov: &Ov, addr: &str) -> u64 {
    let (r, _, _) = stake_acc(ov);
    load_staker(ov, addr).map_or(0, |st| st.owed.saturating_add(st.pending(r)))
}

fn committed_stake(ov: &Ov, addr: &str) -> u64 {
    ov.get(format!("stake:{addr}").as_bytes()).map(|v| read_u64_le(&v)).unwrap_or(0)
}

fn migrate_stakers(ov: &mut Ov, at: i64) {
    let keys = ov.committed_keys(b"stakemeta:", STAKE_MIGRATE_MAX, |_| false);
    for key in keys {
        let Some(addr) = std::str::from_utf8(&key[b"stakemeta:".len()..]).ok().map(str::to_string) else { continue };
        let Some(meta) = ov.get(&key) else { continue };
        if meta.len() < 12 {
            continue;
        }
        let lock_days = u32::from_le_bytes(meta[8..12].try_into().unwrap_or([0; 4]));
        let principal = committed_stake(ov, &addr);
        if principal > 0 {
            let act = activity_milli(ov, &addr, at);
            set_staker(ov, &addr, principal, lock_days, act);
        }
    }
}

fn apply_stake_changes(ov: &mut Ov, txs: &[&LedgerTx], at: i64) {
    for tx in txs {
        if crate::chain_db::is_stake_tx(tx) {
            let prev = load_staker(ov, &tx.from).map_or_else(|| committed_stake(ov, &tx.from), |s| s.principal);
            let act = activity_milli(ov, &tx.from, at);
            set_staker(ov, &tx.from, prev.saturating_add(tx.amount), crate::chain_db::stake_lock_days_of(tx), act);
        } else if crate::chain_db::is_unstake_tx(tx) {
            remove_staker(ov, &tx.from);
        }
    }
}

fn rank_key(addr: &str) -> Vec<u8> {
    format!("n2rk:{addr}").into_bytes()
}

fn pay_base_key(addr: &str) -> Vec<u8> {
    format!("n2pb:{addr}").into_bytes()
}

fn pay_storage_key(addr: &str) -> Vec<u8> {
    format!("n2ps:{addr}").into_bytes()
}

pub fn rank_of(ov: &Ov, addr: &str) -> Option<u64> {
    ov.get(&rank_key(addr)).map(|v| read_u64_le(&v))
}

pub fn ranks_given(ov: &Ov) -> u64 {
    ov.get(KEY_RANK_NEXT).map(|v| read_u64_le(&v)).unwrap_or(0)
}

fn rank_or_assign(ov: &mut Ov, addr: &str) -> u64 {
    if let Some(rank) = rank_of(ov, addr) {
        return rank;
    }
    let rank = ranks_given(ov);
    ov.put(rank_key(addr), u64_le(rank).to_vec());
    ov.put(KEY_RANK_NEXT.to_vec(), u64_le(rank + 1).to_vec());
    rank
}

fn clear_pay_v2(ov: &mut Ov) {
    for key in [KEY_PAY_SINCE, KEY_STAKE_ACC, KEY_RANK_NEXT, KEY_PAY_BASE_TOTAL, KEY_PAY_STORAGE_TOTAL] {
        if ov.get(key).is_some() {
            ov.del(key.to_vec());
        }
    }
    for prefix in [&b"n2st:"[..], &b"n2rk:"[..], &b"n2pb:"[..], &b"n2ps:"[..]] {
        for key in ov.committed_keys(prefix, PAY_V2_CLEAR_MAX, |_| false) {
            ov.del(key);
        }
    }
}

pub fn rank_pay_since(ov: &Ov) -> Option<i64> {
    ov.get(KEY_PAY_SINCE).map(|v| read_u64_le(&v) as i64)
}

pub fn rank_pay_ready(ov: &Ov, at: i64) -> bool {
    rank_pay_since(ov).map_or(false, |since| at >= since.saturating_add(RANK_PAY_SETTLE_SECS))
}

pub fn pay_weights(ov: &Ov, addr: &str, period: u64) -> (u64, u64, u64, u64) {
    (
        versioned(ov, &pay_base_key(addr)).at(period),
        versioned(ov, KEY_PAY_BASE_TOTAL).at(period),
        versioned(ov, &pay_storage_key(addr)).at(period),
        versioned(ov, KEY_PAY_STORAGE_TOTAL).at(period),
    )
}

pub fn storage_points_total(ov: &Ov, period: u64) -> u64 {
    versioned(ov, KEY_STORAGE_TOTAL).at(period)
}

pub fn point_parts(rec: &NodeRec, at: i64) -> (u64, u64, u64) {
    let uptime = (rec.streak as u64).min(UPTIME_CAP);
    let coverage = if at <= rec.coverage_at.saturating_add(COVERAGE_VALID_SECS) {
        (rec.coverage as u64).min(COVERAGE_CAP_WITNESSES) * COVERAGE_POINTS_PER_WITNESS
    } else {
        0
    };
    (uptime, storage_points(rec, at), coverage)
}

pub fn daily_estimate(ov: &Ov, addr: &str, height: u64, at: i64) -> (u64, u64) {
    let period = period_of(height);
    let budget = node_reward_per_day(height, at) as u128;
    let (b, bt, s, st) = if rank_pay_ready(ov, at) {
        let (pb, pbt, ps, pst) = pay_weights(ov, addr, period);
        (pb as u128, pbt as u128, ps as u128, pst as u128)
    } else {
        let w = load_rec(ov, addr).map_or(0, |r| r.weight.at(period)) as u128;
        let tw = total_weight(ov, period) as u128;
        let st = (versioned(ov, KEY_STORAGE_TOTAL).at(period) as u128).min(tw);
        let s = (versioned(ov, &storage_w_key(addr)).at(period) as u128).min(w);
        (w - s, tw - st, s, st)
    };
    let both = bt > 0 && st > 0;
    let share = |x: u128, t: u128| match (t > 0, both) {
        (false, _) => 0,
        (true, true) => budget / 2 * x / t,
        (true, false) => budget * x / t,
    };
    (share(b, bt) as u64, share(s, st) as u64)
}

fn set_pay(ov: &mut Ov, key: &[u8], total_key: &[u8], period: u64, value: u64) {
    let mut own = versioned(ov, key);
    if own.next == value {
        return;
    }
    let old = own.next;
    own.set(period, value);
    ov.put(key.to_vec(), own.encode());
    let mut total = versioned(ov, total_key);
    total.add(period, value as i128 - old as i128);
    ov.put(total_key.to_vec(), total.encode());
}
const KEY_MIGRATED: &[u8] = b"n2migrated";

pub fn period_of(height: u64) -> u64 {
    (height + WEIGHT_LEAD) / EPOCH
}

pub fn epoch_of(height: u64) -> u64 {
    if height < SHORT_EPOCH_FROM_HEIGHT {
        height.saturating_sub(1) / EPOCH
    } else {
        SHORT_EPOCH_FIRST + (height - SHORT_EPOCH_FROM_HEIGHT) / SHORT_EPOCH
    }
}

pub fn epoch_start(epoch: u64) -> u64 {
    if epoch < SHORT_EPOCH_FIRST {
        epoch.saturating_mul(EPOCH).saturating_add(1)
    } else {
        (epoch - SHORT_EPOCH_FIRST).saturating_mul(SHORT_EPOCH).saturating_add(SHORT_EPOCH_FROM_HEIGHT)
    }
}

pub fn epoch_offset(height: u64) -> u64 {
    height.saturating_add(1).saturating_sub(epoch_start(epoch_of(height)))
}

pub fn ready_deadline(epoch: u64) -> u64 {
    if epoch < SHORT_EPOCH_FIRST { READY_DEADLINE } else { SHORT_READY_DEADLINE }
}

pub fn ready_open(height: u64) -> bool {
    epoch_offset(height) <= ready_deadline(epoch_of(height))
}

pub fn ends_epoch(height: u64) -> bool {
    epoch_of(height.saturating_add(1)) != epoch_of(height)
}

pub fn committee_size(height: u64, pool: usize) -> usize {
    let wide = height >= WIDE_COMMITTEE_FROM_HEIGHT && pool >= WIDE_POOL_MIN;
    (if wide { WIDE_COMMITTEE } else { BLOCK_COMMITTEE }).min(pool)
}

pub fn last_makers_keep(height: u64) -> usize {
    if height >= WIDE_COMMITTEE_FROM_HEIGHT { WIDE_LAST_MAKERS_KEEP } else { LAST_MAKERS_KEEP }
}

pub fn first_drs_epoch() -> u64 {
    epoch_of(DRS_FROM_HEIGHT)
}

fn rec_key(addr: &str) -> Vec<u8> {
    format!("n2rec:{addr}").into_bytes()
}

fn miss_key(addr: &str) -> Vec<u8> {
    format!("n2miss:{addr}").into_bytes()
}

pub fn misses_now(ov: &Ov, addr: &str, epoch: u64) -> u32 {
    ov.get(&miss_key(addr))
        .filter(|v| v.len() == 12)
        .map(|v| {
            let at = read_u64_le(&v[..8]);
            let count = u32::from_le_bytes(v[8..12].try_into().unwrap_or([0; 4]));
            let faded = epoch.saturating_sub(at).min(u64::from(u32::MAX)) as u32;
            count.saturating_sub(faded)
        })
        .unwrap_or(0)
}

fn leave_out_missing(ov: &Ov, height: u64, pool: Vec<String>) -> Vec<String> {
    let room = pool.len().saturating_sub(miss_floor(pool.len()));
    if room == 0 {
        return pool;
    }
    let epoch = epoch_of(height);
    let mut missing: Vec<(u32, String)> = pool
        .iter()
        .map(|a| (misses_now(ov, a, epoch), a.clone()))
        .filter(|(m, _)| *m >= MISS_LIMIT_V2)
        .collect();
    missing.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let out: BTreeSet<String> = missing.into_iter().take(room).map(|(_, a)| a).collect();
    pool.into_iter().filter(|a| !out.contains(a)).collect()
}

pub fn missed_turns(ov: &Ov, addr: &str, epoch: u64) -> u32 {
    ov.get(&miss_key(addr))
        .filter(|v| v.len() == 12 && read_u64_le(&v[..8]) == epoch)
        .map(|v| u32::from_le_bytes(v[8..12].try_into().unwrap_or([0; 4])))
        .unwrap_or(0)
}

pub fn record_turns(ov: &mut Ov, height: u64, missed: &[String], miner: &str) {
    let v2 = miss_rule_v2_active(height);
    if !v2 && !miss_rule_active(height) {
        return;
    }
    count_turns(ov, epoch_of(height), missed, miner, v2);
}

fn count_turns(ov: &mut Ov, epoch: u64, missed: &[String], miner: &str, v2: bool) {
    for addr in missed.iter().filter(|a| a.as_str() != miner) {
        let count = if v2 {
            misses_now(ov, addr, epoch).saturating_add(1).min(MISS_CAP_V2)
        } else {
            missed_turns(ov, addr, epoch).saturating_add(1)
        };
        let mut v = epoch.to_le_bytes().to_vec();
        v.extend_from_slice(&count.to_le_bytes());
        ov.put(miss_key(addr), v);
    }
    if !miner.is_empty() && ov.get(&miss_key(miner)).is_some() {
        ov.del(miss_key(miner));
    }
}

pub fn proposer_order(group: &[String], height: u64) -> Vec<String> {
    let n = group.len();
    (0..n).map(|r| group[(height.wrapping_add(r as u64) % n as u64) as usize].clone()).collect()
}

pub fn skipped_before(group: &[String], height: u64, miner: &str) -> Vec<String> {
    let order = proposer_order(group, height);
    match order.iter().position(|a| a == miner) {
        Some(turn) => order[..turn].to_vec(),
        None => Vec::new(),
    }
}

fn addr_key(idx: u64) -> Vec<u8> {
    format!("n2addr:{idx:016x}").into_bytes()
}

fn tree_key(level: u32, index: u64) -> Vec<u8> {
    format!("n2t:{level:02}:{index:016x}").into_bytes()
}

fn expiry_key(ts: i64, addr: &str) -> Vec<u8> {
    format!("n2x:{:016x}:{addr}", ts.max(0) as u64).into_bytes()
}

fn rota_key(epoch: u64) -> Vec<u8> {
    format!("n2rota:{epoch:020}").into_bytes()
}

fn storage_w_key(addr: &str) -> Vec<u8> {
    format!("n2sw:{addr}").into_bytes()
}

pub fn storage_points(rec: &NodeRec, at: i64) -> u64 {
    if at <= rec.storage_until {
        (rec.storage_bytes / GB).saturating_mul(STORAGE_POINTS_PER_GB).min(STORAGE_CAP)
    } else {
        0
    }
}

pub fn split_pay(budget: u128, base: u128, base_total: u128, storage: u128, storage_total: u128) -> u128 {
    match (base_total > 0, storage_total > 0) {
        (true, true) => budget / 2 * base / base_total + budget / 2 * storage / storage_total,
        (true, false) => budget * base / base_total,
        (false, true) => budget * storage / storage_total,
        (false, false) => 0,
    }
}

fn ready_key(epoch: u64) -> Vec<u8> {
    format!("n2ready:{epoch:020}").into_bytes()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Versioned {
    pub active: u64,
    pub next: u64,
    pub from: u64,
}

impl Versioned {
    pub fn at(&self, period: u64) -> u64 {
        if period >= self.from { self.next } else { self.active }
    }

    fn roll(&mut self, period: u64) {
        if period >= self.from {
            self.active = self.next;
        }
    }

    pub fn set(&mut self, period: u64, value: u64) {
        self.roll(period);
        self.next = value;
        self.from = period + 1;
    }

    pub fn add(&mut self, period: u64, delta: i128) {
        self.roll(period);
        self.next = (self.next as i128 + delta).clamp(0, u64::MAX as i128) as u64;
        self.from = period + 1;
    }

    fn encode(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(24);
        v.extend_from_slice(&self.active.to_le_bytes());
        v.extend_from_slice(&self.next.to_le_bytes());
        v.extend_from_slice(&self.from.to_le_bytes());
        v
    }

    fn decode(b: &[u8]) -> Self {
        if b.len() < 24 {
            return Self::default();
        }
        Self { active: read_u64_le(&b[..8]), next: read_u64_le(&b[8..16]), from: read_u64_le(&b[16..24]) }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeRec {
    pub idx: u64,
    #[serde(default)]
    pub pop_key: String,
    #[serde(default)]
    pub streak: u32,
    #[serde(default)]
    pub last_checkin: i64,
    #[serde(default)]
    pub storage_bytes: u64,
    #[serde(default)]
    pub storage_until: i64,
    #[serde(default)]
    pub coverage: u32,
    #[serde(default)]
    pub coverage_at: i64,
    #[serde(default)]
    pub served: u64,
    #[serde(default)]
    pub weight: Versioned,
    #[serde(default)]
    pub earned: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Rota {
    pub seed: String,
    pub members: Vec<String>,
}

pub struct Ov<'a> {
    db: Option<&'a DB>,
    base: BTreeMap<Vec<u8>, Vec<u8>>,
    map: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
}

impl<'a> Ov<'a> {
    pub fn new(db: &'a DB) -> Self {
        Self { db: Some(db), base: BTreeMap::new(), map: BTreeMap::new() }
    }

    #[cfg(test)]
    pub fn memory() -> Ov<'static> {
        Ov { db: None, base: BTreeMap::new(), map: BTreeMap::new() }
    }

    pub fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        if let Some(v) = self.map.get(key) {
            return v.clone();
        }
        self.committed(key)
    }

    fn committed(&self, key: &[u8]) -> Option<Vec<u8>> {
        match self.db {
            Some(db) => {
                let cf = db.cf_handle(CF_META)?;
                db.get_cf(cf, key).ok().flatten()
            }
            None => self.base.get(key).cloned(),
        }
    }

    pub fn undo_record(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for key in self.map.keys() {
            out.extend_from_slice(&(key.len() as u32).to_le_bytes());
            out.extend_from_slice(key);
            match self.committed(key) {
                Some(v) => {
                    out.push(1);
                    out.extend_from_slice(&(v.len() as u32).to_le_bytes());
                    out.extend_from_slice(&v);
                }
                None => out.push(0),
            }
        }
        out
    }

    pub fn put(&mut self, key: Vec<u8>, value: Vec<u8>) {
        self.map.insert(key, Some(value));
    }

    pub fn del(&mut self, key: Vec<u8>) {
        self.map.insert(key, None);
    }

    pub fn committed_keys(&self, prefix: &[u8], limit: usize, stop: impl Fn(&[u8]) -> bool) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        match self.db {
            Some(db) => {
                let Some(cf) = db.cf_handle(CF_META) else { return out };
                for item in db.prefix_iterator_cf(cf, prefix) {
                    let Ok((k, _)) = item else { break };
                    if !k.starts_with(prefix) || out.len() >= limit || stop(&k) {
                        break;
                    }
                    out.push(k.to_vec());
                }
            }
            None => {
                for k in self.base.range(prefix.to_vec()..).map(|(k, _)| k) {
                    if !k.starts_with(prefix) || out.len() >= limit || stop(k) {
                        break;
                    }
                    out.push(k.clone());
                }
            }
        }
        out
    }

    #[cfg(test)]
    pub fn restore_memory(&mut self, undo: &[u8]) {
        for (k, v) in read_undo(undo).expect("a well-formed undo record") {
            match v {
                Some(v) => {
                    self.base.insert(k, v);
                }
                None => {
                    self.base.remove(&k);
                }
            }
        }
    }

    #[cfg(test)]
    pub fn commit_memory(&mut self) {
        for (k, v) in std::mem::take(&mut self.map) {
            match v {
                Some(v) => {
                    self.base.insert(k, v);
                }
                None => {
                    self.base.remove(&k);
                }
            }
        }
    }

    pub fn flush(self, batch: &mut WriteBatch) {
        let Some(db) = self.db else { return };
        let Some(cf) = db.cf_handle(CF_META) else { return };
        for (k, v) in self.map {
            match v {
                Some(v) => batch.put_cf(cf, k, v),
                None => batch.delete_cf(cf, k),
            }
        }
    }
}

pub fn read_undo(bytes: &[u8]) -> Option<Vec<(Vec<u8>, Option<Vec<u8>>)>> {
    fn take<'b>(bytes: &'b [u8], i: &mut usize, n: usize) -> Option<&'b [u8]> {
        let s = bytes.get(*i..i.checked_add(n)?)?;
        *i += n;
        Some(s)
    }
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let kl = u32::from_le_bytes(take(bytes, &mut i, 4)?.try_into().ok()?) as usize;
        let k = take(bytes, &mut i, kl)?.to_vec();
        let v = match take(bytes, &mut i, 1)?[0] {
            1 => {
                let vl = u32::from_le_bytes(take(bytes, &mut i, 4)?.try_into().ok()?) as usize;
                Some(take(bytes, &mut i, vl)?.to_vec())
            }
            0 => None,
            _ => return None,
        };
        out.push((k, v));
    }
    Some(out)
}

impl NodeRec {
    const FIXED: usize = 8 + 4 + 8 + 8 + 8 + 4 + 8 + 8 + 24 + 8;

    pub fn encode(&self) -> Vec<u8> {
        let key = hex::decode(&self.pop_key).unwrap_or_default();
        let mut v = Vec::with_capacity(1 + Self::FIXED + 1 + key.len());
        v.push(1u8);
        v.extend_from_slice(&self.idx.to_le_bytes());
        v.extend_from_slice(&self.streak.to_le_bytes());
        v.extend_from_slice(&self.last_checkin.to_le_bytes());
        v.extend_from_slice(&self.storage_bytes.to_le_bytes());
        v.extend_from_slice(&self.storage_until.to_le_bytes());
        v.extend_from_slice(&self.coverage.to_le_bytes());
        v.extend_from_slice(&self.coverage_at.to_le_bytes());
        v.extend_from_slice(&self.served.to_le_bytes());
        v.extend_from_slice(&self.weight.encode());
        v.extend_from_slice(&self.earned.to_le_bytes());
        v.push(key.len() as u8);
        v.extend_from_slice(&key);
        v
    }

    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.first() != Some(&1) || b.len() < 1 + Self::FIXED + 1 {
            return None;
        }
        let mut at = 1usize;
        let mut take = |n: usize| {
            let s = &b[at..at + n];
            at += n;
            s
        };
        let idx = read_u64_le(take(8));
        let streak = u32::from_le_bytes(take(4).try_into().ok()?);
        let last_checkin = read_u64_le(take(8)) as i64;
        let storage_bytes = read_u64_le(take(8));
        let storage_until = read_u64_le(take(8)) as i64;
        let coverage = u32::from_le_bytes(take(4).try_into().ok()?);
        let coverage_at = read_u64_le(take(8)) as i64;
        let served = read_u64_le(take(8));
        let weight = Versioned::decode(take(24));
        let earned = read_u64_le(take(8));
        let klen = take(1)[0] as usize;
        if b.len() < at + klen {
            return None;
        }
        let pop_key = hex::encode(&b[at..at + klen]);
        Some(Self { idx, pop_key, streak, last_checkin, storage_bytes, storage_until, coverage, coverage_at, served, weight, earned })
    }
}

pub fn load_rec(ov: &Ov, addr: &str) -> Option<NodeRec> {
    ov.get(&rec_key(addr)).and_then(|v| NodeRec::decode(&v))
}

fn save_rec(ov: &mut Ov, addr: &str, rec: &NodeRec) {
    ov.put(rec_key(addr), rec.encode());
}

#[cfg(test)]
pub fn save_rec_for_tests(ov: &mut Ov, addr: &str, rec: &NodeRec) {
    save_rec(ov, addr, rec);
}

#[cfg(test)]
pub fn seed_tm_rota_for_tests(ov: &mut Ov, epoch: u64, members: &[String], ready: &[usize]) {
    ov.put(rota_key(epoch), serde_json::to_vec(&Rota { seed: "s".into(), members: members.to_vec() }).unwrap());
    let mut bits = Vec::new();
    for i in ready {
        set_bit(&mut bits, *i);
    }
    ov.put(tm_ready_key(epoch), bits);
}

pub fn addr_at(ov: &Ov, idx: u64) -> Option<String> {
    ov.get(&addr_key(idx)).and_then(|v| String::from_utf8(v).ok())
}

pub fn node_count(ov: &Ov) -> u64 {
    ov.get(KEY_COUNT).map(|v| read_u64_le(&v)).unwrap_or(0)
}

fn versioned(ov: &Ov, key: &[u8]) -> Versioned {
    ov.get(key).map(|v| Versioned::decode(&v)).unwrap_or_default()
}

pub fn total_weight(ov: &Ov, period: u64) -> u64 {
    versioned(ov, &tree_key(TREE_LEVELS, 0)).at(period)
}

pub fn eligible_count(ov: &Ov, period: u64) -> u64 {
    versioned(ov, KEY_ELIGIBLE).at(period)
}

fn tree_add(ov: &mut Ov, idx: u64, period: u64, delta: i128) {
    for level in 0..=TREE_LEVELS {
        let key = tree_key(level, idx >> (level * TREE_FANOUT_BITS));
        let mut v = versioned(ov, &key);
        v.add(period, delta);
        ov.put(key, v.encode());
    }
}

pub fn sample(ov: &Ov, period: u64, mut r: u64) -> Option<u64> {
    if r >= total_weight(ov, period) {
        return None;
    }
    let mut index = 0u64;
    for level in (1..=TREE_LEVELS).rev() {
        let mut chosen = None;
        for c in 0..TREE_FANOUT {
            let child = index * TREE_FANOUT + c;
            let w = versioned(ov, &tree_key(level - 1, child)).at(period);
            if r < w {
                chosen = Some(child);
                break;
            }
            r -= w;
        }
        index = chosen?;
    }
    Some(index)
}

fn has_consensus_key(ov: &Ov, addr: &str) -> bool {
    crate::genesis::has_key(addr)
        || ov.get(&crate::chain_db::val_dil_key(addr)).map(|k| !k.is_empty()).unwrap_or(false)
}

pub fn weight_of(rec: &NodeRec, at: i64, keys_ok: bool, period: u64) -> u64 {
    weight_with_base(rec, at, keys_ok, period, true)
}

pub fn weight_with_base(rec: &NodeRec, at: i64, keys_ok: bool, period: u64, base: bool) -> u64 {
    if !keys_ok || rec.pop_key.is_empty() || rec.streak < min_streak(period) || at.saturating_sub(rec.last_checkin) > STREAK_GAP_SECS {
        return 0;
    }
    let storage = storage_points(rec, at);
    if !base {
        return storage;
    }
    let uptime = (rec.streak as u64).min(UPTIME_CAP);
    let coverage = if at <= rec.coverage_at.saturating_add(COVERAGE_VALID_SECS) {
        (rec.coverage as u64).min(COVERAGE_CAP_WITNESSES) * COVERAGE_POINTS_PER_WITNESS
    } else {
        0
    };
    uptime + storage + coverage
}

fn draw_weight(rec: &NodeRec, at: i64, keys_ok: bool, period: u64, base: bool, paid: u64) -> u64 {
    if base || !machine_reserve_in_period(period) || weight_with_base(rec, at, keys_ok, period, true) == 0 {
        return paid;
    }
    paid.saturating_add(MACHINE_RESERVE_WEIGHT)
}

fn counted_key(addr: &str) -> Vec<u8> {
    format!("n2cnt:{addr}").into_bytes()
}

fn next_drop(rec: &NodeRec, at: i64) -> Option<i64> {
    let mut times = Vec::new();
    if rec.streak > 0 {
        times.push(rec.last_checkin.saturating_add(STREAK_GAP_SECS) + 1);
    }
    if rec.storage_bytes >= GB {
        times.push(rec.storage_until + 1);
    }
    if rec.coverage > 0 {
        times.push(rec.coverage_at.saturating_add(COVERAGE_VALID_SECS) + 1);
    }
    times.into_iter().filter(|t| *t > at).min()
}

fn refresh(ov: &mut Ov, addr: &str, rec: &mut NodeRec, at: i64, period: u64) {
    let keys_ok = has_consensus_key(ov, addr);
    let base = earns_base(ov, addr, period);
    let paid_w = weight_with_base(rec, at, keys_ok, period, base);
    let new_w = draw_weight(rec, at, keys_ok, period, base, paid_w);
    let old_w = rec.weight.next;
    let ckey = counted_key(addr);
    let was_counted = ov.get(&ckey).map_or(old_w > 0, |v| v.first() == Some(&1));
    if new_w != old_w {
        rec.weight.set(period, new_w);
        tree_add(ov, rec.idx, period, new_w as i128 - old_w as i128);
    }
    if was_counted != (paid_w > 0) {
        let mut elig = versioned(ov, KEY_ELIGIBLE);
        elig.add(period, if paid_w > 0 { 1 } else { -1 });
        ov.put(KEY_ELIGIBLE.to_vec(), elig.encode());
    }
    if machine_reserve_in_period(period) && ov.get(&ckey).map(|v| v.first() == Some(&1)) != Some(paid_w > 0) {
        ov.put(ckey, vec![u8::from(paid_w > 0)]);
    }
    if period >= period_of(SPLIT_FROM_HEIGHT) {
        let new_s = if paid_w > 0 { storage_points(rec, at).min(paid_w) } else { 0 };
        let key = storage_w_key(addr);
        let mut sw = versioned(ov, &key);
        if sw.next != new_s {
            let old_s = sw.next;
            sw.set(period, new_s);
            ov.put(key, sw.encode());
            let mut total = versioned(ov, KEY_STORAGE_TOTAL);
            total.add(period, new_s as i128 - old_s as i128);
            ov.put(KEY_STORAGE_TOTAL.to_vec(), total.encode());
        }
    }
    if ov.get(KEY_PAY_SINCE).is_some() {
        let s = if paid_w > 0 { storage_points(rec, at).min(paid_w) } else { 0 };
        let m = if paid_w == 0 {
            0
        } else if base {
            early_mult_milli(rank_or_assign(ov, addr))
        } else {
            rank_of(ov, addr).map_or(1_000, early_mult_milli)
        };
        set_pay(ov, &pay_base_key(addr), KEY_PAY_BASE_TOTAL, period, (paid_w - s).saturating_mul(m));
        set_pay(ov, &pay_storage_key(addr), KEY_PAY_STORAGE_TOTAL, period, s.saturating_mul(m));
        if let Some(st) = load_staker(ov, addr) {
            let act = activity_of(rec, at);
            if act != st.act_milli {
                set_staker(ov, addr, st.principal, st.lock_days, act);
            }
        }
    }
    if let Some(t) = next_drop(rec, at) {
        ov.put(expiry_key(t, addr), Vec::new());
    }
}

fn expiry_parts(key: &[u8]) -> Option<(i64, String)> {
    let s = std::str::from_utf8(key.strip_prefix(b"n2x:".as_slice())?).ok()?;
    let (ts_hex, addr) = s.split_once(':')?;
    Some((u64::from_str_radix(ts_hex, 16).ok()? as i64, addr.to_string()))
}

fn process_expiries(ov: &mut Ov, at: i64, period: u64) {
    let due = ov.committed_keys(b"n2x:", MAX_EXPIRIES_PER_BLOCK, |k| {
        expiry_parts(k).map_or(false, |(ts, _)| ts > at)
    });
    for key in due {
        let Some((_, addr)) = expiry_parts(&key) else { continue };
        ov.del(key);
        if let Some(mut rec) = load_rec(ov, &addr) {
            refresh(ov, &addr, &mut rec, at, period);
            save_rec(ov, &addr, &rec);
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Registration {
    pub hash: String,
    pub addr: String,
    pub pop_key: Option<String>,
}

pub fn registration_pop(tx: &LedgerTx, bls_hex: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(&tx.call_args).ok()?;
    let pop = hex::decode(v.get("bls_pop")?.as_str()?).ok()?;
    let pk = hex::decode(bls_hex).ok()?;
    crate::bls_agg::pop_verify(&pk, &pop).then(|| bls_hex.to_string())
}

fn apply_registrations(ov: &mut Ov, txs: &[&LedgerTx], at: i64, period: u64) {
    let mut regs: Vec<Registration> = txs
        .iter()
        .filter_map(|tx| {
            let (addr, bls_hex) = crate::chain_db::parse_validator_registration(tx)?;
            Some(Registration { hash: tx.hash.clone(), pop_key: registration_pop(tx, &bls_hex), addr })
        })
        .collect();
    regs.sort_by(|a, b| a.hash.cmp(&b.hash));
    for reg in regs {
        let mut rec = match load_rec(ov, &reg.addr) {
            Some(r) => r,
            None => {
                let idx = node_count(ov);
                ov.put(KEY_COUNT.to_vec(), u64_le(idx + 1).to_vec());
                ov.put(addr_key(idx), reg.addr.as_bytes().to_vec());
                NodeRec { idx, ..NodeRec::default() }
            }
        };
        rec.pop_key = reg.pop_key.unwrap_or_default();
        refresh(ov, &reg.addr, &mut rec, at, period);
        save_rec(ov, &reg.addr, &rec);
    }
}

fn machine_key(addr: &str) -> Vec<u8> {
    format!("n2mach:{addr}").into_bytes()
}

fn machine_paid_key(machine: &str) -> Vec<u8> {
    format!("n2mpaid:{machine}").into_bytes()
}

fn machine_bound_key(addr: &str) -> Vec<u8> {
    format!("n2mbt:{addr}").into_bytes()
}

pub fn machine_of(ov: &Ov, addr: &str) -> Option<String> {
    ov.get(&machine_key(addr)).and_then(|v| String::from_utf8(v).ok())
}

fn machine_bound_at(ov: &Ov, addr: &str) -> Option<i64> {
    ov.get(&machine_bound_key(addr)).map(|v| read_u64_le(&v) as i64)
}

pub fn machine_paid_nodes(ov: &Ov, machine: &str) -> Vec<String> {
    ov.get(&machine_paid_key(machine)).and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default()
}

pub fn has_machine_place(ov: &Ov, addr: &str) -> bool {
    machine_of(ov, addr).is_some_and(|m| machine_paid_nodes(ov, &m).iter().any(|a| a == addr))
}

fn earns_base(ov: &Ov, addr: &str, period: u64) -> bool {
    !machine_rule_in_period(period) || has_machine_place(ov, addr)
}

pub fn is_machine_id(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn parse_machine_bind(tx: &LedgerTx) -> Option<&str> {
    (tx.tx_type == TX_MACHINE_BIND && !tx.from.is_empty() && tx.from == tx.to && tx.amount == 0 && is_machine_id(&tx.call_args))
        .then_some(tx.call_args.as_str())
}

pub fn machine_bind_check(ov: &Ov, tx: &LedgerTx, height: u64, at: i64) -> Result<(), String> {
    if !machine_rule_active(height) {
        return Err("machine registration has not started yet".into());
    }
    if parse_machine_bind(tx).is_none() {
        return Err("a machine registration names the machine as 64 lowercase hex characters and moves no coins".into());
    }
    if load_rec(ov, &tx.from).is_none() {
        return Err("only a registered node can name its machine".into());
    }
    if machine_bound_at(ov, &tx.from).is_some_and(|t| at.saturating_sub(t) < MACHINE_REBIND_SECS) {
        return Err("a node can name its machine once every 12 hours".into());
    }
    Ok(())
}

pub fn validate_machine_binds(ov: &Ov, block: &LedgerBlock, txs: &[LedgerTx]) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for tx in txs.iter().filter(|t| t.tx_type == TX_MACHINE_BIND) {
        machine_bind_check(ov, tx, block.height, block.timestamp).map_err(|e| format!("machine_bind {} refused: {e}", tx.hash))?;
        if !seen.insert(tx.from.as_str()) {
            return Err(format!("block {} names the machine of {} more than once", block.height, tx.from));
        }
    }
    Ok(())
}

pub fn admit_machine_bind(tx: &LedgerTx) -> Result<(), String> {
    if tx.tx_type != TX_MACHINE_BIND {
        return Ok(());
    }
    let height = crate::chain_db::local_chain_height().saturating_add(1);
    let ov = Ov::new(crate::chain_db::global_db());
    machine_bind_check(&ov, tx, height, chrono::Utc::now().timestamp())
}

fn machine_last_active(ov: &Ov, addr: &str) -> i64 {
    let checkin = load_rec(ov, addr).map_or(0, |r| r.last_checkin);
    checkin.max(machine_bound_at(ov, addr).unwrap_or(0))
}

fn put_machine_paid(ov: &mut Ov, machine: &str, nodes: &[String]) {
    if nodes.is_empty() {
        ov.del(machine_paid_key(machine));
    } else if let Ok(v) = serde_json::to_vec(nodes) {
        ov.put(machine_paid_key(machine), v);
    }
}

fn bind_machine(ov: &mut Ov, addr: &str, machine: &str, at: i64) {
    if let Some(old) = machine_of(ov, addr).filter(|m| m != machine) {
        let mut nodes = machine_paid_nodes(ov, &old);
        nodes.retain(|a| a != addr);
        put_machine_paid(ov, &old, &nodes);
    }
    ov.put(machine_key(addr), machine.as_bytes().to_vec());
    ov.put(machine_bound_key(addr), u64_le(at.max(0) as u64).to_vec());
    let mut nodes = machine_paid_nodes(ov, machine);
    if nodes.iter().any(|a| a == addr) {
        return;
    }
    nodes.retain(|a| machine_of(ov, a).as_deref() == Some(machine) && at.saturating_sub(machine_last_active(ov, a)) <= MACHINE_IDLE_SECS);
    if nodes.len() < NODES_PAID_PER_MACHINE {
        nodes.push(addr.to_string());
    }
    put_machine_paid(ov, machine, &nodes);
}

fn apply_machine_binds(ov: &mut Ov, txs: &[&LedgerTx], at: i64, period: u64, height: u64) {
    if !machine_rule_active(height) {
        return;
    }
    let mut binds: Vec<(&str, &str, &str)> =
        txs.iter().filter_map(|tx| Some((tx.hash.as_str(), tx.from.as_str(), parse_machine_bind(tx)?))).collect();
    binds.sort_unstable();
    let mut seen = BTreeSet::new();
    for (_, addr, machine) in binds {
        if !seen.insert(addr) {
            continue;
        }
        let Some(mut rec) = load_rec(ov, addr) else { continue };
        if machine_bound_at(ov, addr).is_some_and(|t| at.saturating_sub(t) < MACHINE_REBIND_SECS) {
            continue;
        }
        bind_machine(ov, addr, machine, at);
        refresh(ov, addr, &mut rec, at, period);
        save_rec(ov, addr, &rec);
    }
}

pub fn checkin_message(anchor: u64, anchor_hash: &str) -> Vec<u8> {
    format!("ego/checkin/v1:{anchor}:{anchor_hash}").into_bytes()
}

pub fn ready_message(epoch: u64, seed: &str) -> Vec<u8> {
    format!("ego/ready/v{}:{epoch}:{seed}", ready_version(epoch)).into_bytes()
}

pub fn checkin_due(rec: &NodeRec, at: i64) -> bool {
    rec.last_checkin == 0 || at.saturating_sub(rec.last_checkin) >= CHECKIN_INTERVAL_SECS
}

pub fn encode_members(sorted: &[u64]) -> String {
    use base64::Engine;
    let mut out = Vec::with_capacity(sorted.len() * 3);
    let mut prev = 0u64;
    for (i, &v) in sorted.iter().enumerate() {
        let mut d = if i == 0 { v } else { v - prev };
        prev = v;
        loop {
            let b = (d & 0x7f) as u8;
            d >>= 7;
            if d == 0 {
                out.push(b);
                break;
            }
            out.push(b | 0x80);
        }
    }
    base64::engine::general_purpose::STANDARD.encode(out)
}

pub fn decode_members(s: &str) -> Option<Vec<u64>> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD.decode(s).ok()?;
    let mut out = Vec::new();
    let mut cur = 0u64;
    let mut shift = 0u32;
    let mut prev = 0u64;
    for b in bytes {
        if shift > 63 {
            return None;
        }
        cur |= ((b & 0x7f) as u64) << shift;
        if b & 0x80 == 0 {
            let v = if out.is_empty() { cur } else { prev.checked_add(cur)? };
            if !out.is_empty() && cur == 0 {
                return None;
            }
            out.push(v);
            prev = v;
            cur = 0;
            shift = 0;
        } else {
            shift += 7;
        }
    }
    (shift == 0).then_some(out)
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SignedGroup {
    pub anchor: u64,
    pub sig: String,
    pub members: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CheckinBatch {
    pub groups: Vec<SignedGroup>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ReadyBatch {
    pub epoch: u64,
    pub sig: String,
    pub members: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "crate::rule_switch::lenient")]
    pub signals: Vec<crate::rule_switch::SwitchSignal>,
}

pub fn batch_tx(kind: &str, height: u64, timestamp: i64, call_args: String) -> LedgerTx {
    LedgerTx {
        hash: batch_hash(kind, height, &call_args),
        from: String::new(),
        to: NODE_POOL_ADDR.to_string(),
        amount: 0,
        timestamp,
        status: "Confirmed".to_string(),
        block_height: Some(height),
        tx_type: kind.to_string(),
        signature: "coinbase".to_string(),
        call_args,
        ..LedgerTx::default()
    }
}

pub fn batch_hash(kind: &str, height: u64, call_args: &str) -> String {
    format!("0x{}", blake3::hash(format!("{kind}:{height}:{call_args}").as_bytes()).to_hex())
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CoverageProof {
    pub prover: u64,
    pub challenge: u64,
    pub witnesses: String,
    pub sig: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CoverageBatch {
    pub proofs: Vec<CoverageProof>,
}

pub fn witness_message(beacon_id: &str) -> Vec<u8> {
    format!("ego/witness/v1:{beacon_id}").into_bytes()
}

pub fn is_batch_tx(tx: &LedgerTx) -> bool {
    (tx.tx_type == TX_CHECKIN_BATCH
        || tx.tx_type == TX_READY_BATCH
        || tx.tx_type == TX_TM_READY_BATCH
        || tx.tx_type == TX_COVERAGE_BATCH
        || tx.tx_type == crate::state_cert::TX_STATE_CERT
        || tx.tx_type == crate::hold_chain::TX_CERT
        || tx.tx_type == crate::beacon_chain::TX_BEACON)
        && tx.from.is_empty()
        && tx.to == NODE_POOL_ADDR
        && tx.amount == 0
        && tx.signature == "coinbase"
}

fn anchor_hash_ok(height: u64, anchor: u64, block_hash_at: &impl Fn(u64) -> Option<String>) -> Result<String, String> {
    if anchor == 0 || anchor % EPOCH != 0 || anchor >= height || height - anchor > ANCHOR_MAX_AGE {
        return Err(format!("check-in anchor {anchor} is not a recent epoch boundary for block {height}"));
    }
    block_hash_at(anchor).ok_or_else(|| format!("check-in anchor {anchor} is not on this chain"))
}

pub fn validate_batches(
    ov: &Ov,
    block: &LedgerBlock,
    txs: &[LedgerTx],
    block_hash_at: impl Fn(u64) -> Option<String>,
) -> Result<(), String> {
    let checkins: Vec<&LedgerTx> = txs.iter().filter(|t| t.tx_type == TX_CHECKIN_BATCH).collect();
    let readies: Vec<&LedgerTx> = txs.iter().filter(|t| t.tx_type == TX_READY_BATCH).collect();
    let coverages: Vec<&LedgerTx> = txs.iter().filter(|t| t.tx_type == TX_COVERAGE_BATCH).collect();
    let tm_readies: Vec<&LedgerTx> = txs.iter().filter(|t| t.tx_type == TX_TM_READY_BATCH).collect();
    if checkins.len() > 1 || readies.len() > 1 || coverages.len() > 1 || tm_readies.len() > 1 {
        return Err(format!("block {} carries more than one batch of a kind", block.height));
    }
    for tx in checkins.iter().chain(readies.iter()).chain(coverages.iter()).chain(tm_readies.iter()) {
        if block.height < CHECKIN_FROM_HEIGHT || !is_batch_tx(tx) || tx.hash != batch_hash(&tx.tx_type, block.height, &tx.call_args) {
            return Err(format!("batch tx {} is not one the rules allow in block {}", tx.hash, block.height));
        }
    }
    if let Some(tx) = checkins.first() {
        let batch: CheckinBatch = serde_json::from_str(&tx.call_args).map_err(|e| format!("check-in batch unreadable: {e}"))?;
        let count = node_count(ov);
        let mut seen: BTreeSet<u64> = BTreeSet::new();
        let mut total = 0usize;
        for g in &batch.groups {
            let members = decode_members(&g.members).ok_or("check-in members unreadable")?;
            if members.is_empty() {
                return Err("an empty check-in group".into());
            }
            total += members.len();
            if total > MAX_CHECKINS_PER_BLOCK {
                return Err(format!("more than {MAX_CHECKINS_PER_BLOCK} check-ins in one block"));
            }
            let hash = anchor_hash_ok(block.height, g.anchor, &block_hash_at)?;
            let mut pks = Vec::with_capacity(members.len());
            for idx in &members {
                if *idx >= count || !seen.insert(*idx) {
                    return Err(format!("check-in for node {idx} is unknown or repeated"));
                }
                let addr = addr_at(ov, *idx).ok_or("check-in for an unindexed node")?;
                let rec = load_rec(ov, &addr).ok_or("check-in for a node with no record")?;
                let pk = hex::decode(&rec.pop_key).ok().filter(|k| k.len() == 48).ok_or_else(|| {
                    format!("{addr} has no proven BLS key")
                })?;
                pks.push(pk);
            }
            let sig = hex::decode(&g.sig).map_err(|_| "check-in signature not hex".to_string())?;
            if !crate::bls_agg::verify_shared_aggregate(&sig, &pks, &checkin_message(g.anchor, &hash)) {
                return Err(format!("check-in group at anchor {} does not verify", g.anchor));
            }
        }
    }
    if let Some(tx) = coverages.first() {
        let batch: CoverageBatch = serde_json::from_str(&tx.call_args).map_err(|e| format!("coverage batch unreadable: {e}"))?;
        if batch.proofs.is_empty() || batch.proofs.len() > MAX_COVERAGE_PROOFS_PER_BLOCK {
            return Err("coverage batch is empty or too large".into());
        }
        let count = node_count(ov);
        let mut provers: BTreeSet<u64> = BTreeSet::new();
        for p in &batch.proofs {
            if p.prover >= count || !provers.insert(p.prover) {
                return Err(format!("coverage proof for node {} is unknown or repeated", p.prover));
            }
            if p.challenge == 0 || p.challenge >= block.height || block.height - p.challenge > ANCHOR_MAX_AGE {
                return Err(format!("coverage proof answers block {}, not a recent one", p.challenge));
            }
            let hash = block_hash_at(p.challenge).ok_or("coverage proof answers a block this chain does not have")?;
            let prover = addr_at(ov, p.prover).ok_or("coverage proof for an unindexed node")?;
            let witnesses = decode_members(&p.witnesses).ok_or("coverage witnesses unreadable")?;
            if witnesses.is_empty() || witnesses.len() > MAX_WITNESSES || witnesses.contains(&p.prover) {
                return Err("coverage proof has no witnesses, too many, or witnesses itself".into());
            }
            let mut pks = Vec::with_capacity(witnesses.len());
            for w in &witnesses {
                let addr = addr_at(ov, *w).ok_or("coverage witness is not indexed")?;
                let rec = load_rec(ov, &addr).ok_or("coverage witness has no record")?;
                pks.push(hex::decode(&rec.pop_key).ok().filter(|k| k.len() == 48).ok_or("coverage witness has no proven BLS key")?);
            }
            let sig = hex::decode(&p.sig).map_err(|_| "coverage signature not hex".to_string())?;
            let beacon = crate::coverage_proof::beacon_id_for(&hash, &prover);
            if !crate::bls_agg::verify_shared_aggregate(&sig, &pks, &witness_message(&beacon)) {
                return Err(format!("coverage proof for {prover} does not verify"));
            }
        }
    }
    if let Some(tx) = readies.first() {
        let batch: ReadyBatch = serde_json::from_str(&tx.call_args).map_err(|e| format!("ready batch unreadable: {e}"))?;
        if batch.epoch != epoch_of(block.height) + 1 || !ready_open(block.height) {
            return Err(format!("ready batch for epoch {} in block {}", batch.epoch, block.height));
        }
        let rota = load_rota(ov, batch.epoch).ok_or("ready batch for an epoch with no rota")?;
        let positions = decode_members(&batch.members).ok_or("ready members unreadable")?;
        if positions.is_empty() {
            return Err("an empty ready batch".into());
        }
        let mut pks = Vec::with_capacity(positions.len());
        for p in &positions {
            let addr = rota.members.get(*p as usize).ok_or("ready position outside the rota")?;
            let rec = load_rec(ov, addr).ok_or("ready from a node with no record")?;
            pks.push(hex::decode(&rec.pop_key).ok().filter(|k| k.len() == 48).ok_or("ready from a node with no proven BLS key")?);
        }
        let sig = hex::decode(&batch.sig).map_err(|_| "ready signature not hex".to_string())?;
        let early = early_safu_ready_message(batch.epoch, &rota.seed);
        if !crate::bls_agg::verify_shared_aggregate(&sig, &pks, &ready_message(batch.epoch, &rota.seed))
            && !early.map_or(false, |m| crate::bls_agg::verify_shared_aggregate(&sig, &pks, &m))
        {
            return Err("ready batch does not verify".into());
        }
    }
    if let Some(tx) = tm_readies.first() {
        let batch: ReadyBatch = serde_json::from_str(&tx.call_args).map_err(|e| format!("consensus readiness batch unreadable: {e}"))?;
        if tm_ready_epoch_at(block.height) != Some(batch.epoch) {
            return Err(format!("consensus readiness for epoch {} is not open in block {}", batch.epoch, block.height));
        }
        let rota = load_rota(ov, batch.epoch).ok_or("consensus readiness for an epoch with no rota")?;
        let positions = decode_members(&batch.members).ok_or("consensus readiness members unreadable")?;
        if positions.is_empty() {
            return Err("an empty consensus readiness batch".into());
        }
        let mut pks = Vec::with_capacity(positions.len());
        for p in &positions {
            let addr = rota.members.get(*p as usize).ok_or("consensus readiness position outside the rota")?;
            let rec = load_rec(ov, addr).ok_or("consensus readiness from a node with no record")?;
            pks.push(hex::decode(&rec.pop_key).ok().filter(|k| k.len() == 48).ok_or("consensus readiness from a node with no proven BLS key")?);
        }
        let sig = hex::decode(&batch.sig).map_err(|_| "consensus readiness signature not hex".to_string())?;
        if !crate::bls_agg::verify_shared_aggregate(&sig, &pks, &tm_ready_message(batch.epoch, &rota.seed)) {
            return Err("consensus readiness batch does not verify".into());
        }
    }
    Ok(())
}

pub fn load_rota(ov: &Ov, epoch: u64) -> Option<Rota> {
    ov.get(&rota_key(epoch)).and_then(|v| serde_json::from_slice(&v).ok())
}

pub fn ready_set(ov: &Ov, epoch: u64) -> Vec<u8> {
    ov.get(&ready_key(epoch)).unwrap_or_default()
}

pub(crate) fn bit(bits: &[u8], i: usize) -> bool {
    bits.get(i / 8).map(|b| b & (1 << (i % 8)) != 0).unwrap_or(false)
}

pub(crate) fn set_bit(bits: &mut Vec<u8>, i: usize) {
    if bits.len() <= i / 8 {
        bits.resize(i / 8 + 1, 0);
    }
    bits[i / 8] |= 1 << (i % 8);
}

fn draw_rota(ov: &Ov, period: u64, epoch: u64, seed: &str) -> Vec<String> {
    let total = total_weight(ov, period);
    if total == 0 {
        return Vec::new();
    }
    let cooldown = eligible_count(ov, period) / (2 * COMMITTEE_SIZE as u64);
    let mut picked: Vec<String> = Vec::new();
    let mut set: BTreeSet<String> = BTreeSet::new();
    let mut deferred: Vec<String> = Vec::new();
    let draws = (ROTA_LEN * 8) as u64;
    for j in 0..draws {
        if picked.len() >= ROTA_LEN {
            break;
        }
        let mut h = blake3::Hasher::new();
        h.update(b"ego/rota/v2:");
        h.update(seed.as_bytes());
        h.update(&epoch.to_le_bytes());
        h.update(&j.to_le_bytes());
        let r = (u128::from_le_bytes(h.finalize().as_bytes()[..16].try_into().unwrap()) % total as u128) as u64;
        let Some(idx) = sample(ov, period, r) else { continue };
        let Some(addr) = addr_at(ov, idx) else { continue };
        if !set.insert(addr.clone()) {
            continue;
        }
        let rested = cooldown == 0
            || load_rec(ov, &addr).map_or(true, |rec| rec.served == 0 || rec.served.saturating_sub(1) + cooldown < epoch);
        if rested {
            picked.push(addr);
        } else {
            deferred.push(addr);
        }
    }
    for addr in deferred {
        if picked.len() >= ROTA_LEN {
            break;
        }
        picked.push(addr);
    }
    picked
}

pub struct Applied {
    pub credits: Vec<(String, u64)>,
}

pub fn apply_block(
    ov: &mut Ov,
    block: &LedgerBlock,
    txs: &[&LedgerTx],
    pool_balance: u64,
    rota_seed: &str,
) -> Applied {
    let at = block.timestamp;
    let period = period_of(block.height);
    let mut credits: Vec<(String, u64)> = Vec::new();
    if block.height == NODE_PAY_V2_FROM_HEIGHT || block.height == PAY_V2_RESTART_HEIGHT {
        clear_pay_v2(ov);
    }
    if block.height >= NODE_PAY_V2_FROM_HEIGHT && ov.get(KEY_PAY_SINCE).is_none() {
        ov.put(KEY_PAY_SINCE.to_vec(), u64_le(at.max(0) as u64).to_vec());
        put_stake_acc(ov, 0, at, 0);
        migrate_stakers(ov, at);
    }
    if block.height >= NODE_PAY_V2_FROM_HEIGHT && ov.get(KEY_PAY_SINCE).is_some() {
        accrue_stake(ov, block.height, at);
        apply_stake_changes(ov, txs, at);
    }
    if block.height >= CHECKIN_FROM_HEIGHT {
        process_expiries(ov, at, period);
    }
    apply_registrations(ov, txs, at, period);
    apply_machine_binds(ov, txs, at, period, block.height);
    if block.height == FAST_START_HEIGHT || block.height == SPLIT_FROM_HEIGHT {
        recount_all(ov, at, period);
    }
    if block.height < CHECKIN_FROM_HEIGHT {
        return Applied { credits };
    }

    if let Some(tx) = txs.iter().find(|t| t.tx_type == TX_CHECKIN_BATCH) {
        if let Ok(batch) = serde_json::from_str::<CheckinBatch>(&tx.call_args) {
            let total_w = total_weight(ov, period) as u128;
            let split = block.height >= SPLIT_FROM_HEIGHT;
            let storage_total = if split { (versioned(ov, KEY_STORAGE_TOTAL).at(period) as u128).min(total_w) } else { 0 };
            let per_checkin = node_reward_per_day(block.height, at) as u128 * CHECKIN_INTERVAL_SECS as u128 / 86_400;
            let rank_pay = rank_pay_ready(ov, at);
            let pay_base_total = versioned(ov, KEY_PAY_BASE_TOTAL).at(period) as u128;
            let pay_storage_total = versioned(ov, KEY_PAY_STORAGE_TOTAL).at(period) as u128;
            let mut members: Vec<u64> = batch.groups.iter().filter_map(|g| decode_members(&g.members)).flatten().collect();
            members.sort_unstable();
            members.dedup();
            let mut pool_left = pool_balance as u128;
            for idx in members {
                let Some(addr) = addr_at(ov, idx) else { continue };
                let Some(mut rec) = load_rec(ov, &addr) else { continue };
                if !checkin_due(&rec, at) {
                    continue;
                }
                let w = rec.weight.at(period) as u128;
                let pay = if rank_pay {
                    let pb = versioned(ov, &pay_base_key(&addr)).at(period) as u128;
                    let ps = versioned(ov, &pay_storage_key(&addr)).at(period) as u128;
                    split_pay(per_checkin, pb, pay_base_total, ps, pay_storage_total).min(pool_left)
                } else if split {
                    let s = (versioned(ov, &storage_w_key(&addr)).at(period) as u128).min(w);
                    split_pay(per_checkin, w - s, total_w - storage_total, s, storage_total).min(pool_left)
                } else if total_w > 0 {
                    (per_checkin * w / total_w).min(pool_left)
                } else {
                    0
                };
                pool_left -= pay;
                rec.streak = if rec.streak > 0 && at.saturating_sub(rec.last_checkin) <= STREAK_GAP_SECS {
                    rec.streak.saturating_add(1)
                } else {
                    1
                };
                rec.last_checkin = at;
                rec.earned = rec.earned.saturating_add(pay as u64);
                refresh(ov, &addr, &mut rec, at, period);
                save_rec(ov, &addr, &rec);
                if pay > 0 {
                    credits.push((addr, pay as u64));
                }
            }
        }
    }

    if let Some(tx) = txs.iter().find(|t| t.tx_type == TX_READY_BATCH) {
        if let Ok(batch) = serde_json::from_str::<ReadyBatch>(&tx.call_args) {
            if let Some(positions) = decode_members(&batch.members) {
                let mut bits = ready_set(ov, batch.epoch);
                for p in positions {
                    set_bit(&mut bits, p as usize);
                }
                ov.put(ready_key(batch.epoch), bits);
            }
        }
    }

    if let Some(tx) = txs.iter().find(|t| t.tx_type == TX_TM_READY_BATCH) {
        if let Ok(batch) = serde_json::from_str::<ReadyBatch>(&tx.call_args) {
            if let Some(positions) = decode_members(&batch.members) {
                let mut bits = tm_ready_set(ov, batch.epoch);
                for p in positions {
                    set_bit(&mut bits, p as usize);
                }
                ov.put(tm_ready_key(batch.epoch), bits);
            }
            crate::rule_switch::apply_signals(ov, &batch);
        }
    }
    crate::rule_switch::on_block(ov, block.height);

    if let Some(tx) = txs.iter().find(|t| t.tx_type == TX_COVERAGE_BATCH) {
        if let Ok(batch) = serde_json::from_str::<CoverageBatch>(&tx.call_args) {
            for p in batch.proofs {
                let Some(prover) = addr_at(ov, p.prover) else { continue };
                let live: BTreeSet<u64> = decode_members(&p.witnesses)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|w| *w != p.prover)
                    .filter(|w| addr_at(ov, *w).map_or(false, |a| is_live_in(ov, &a, at, period)))
                    .collect();
                record_coverage(ov, &prover, live.len() as u64, at, block.height);
            }
        }
    }

    if block.height >= DRS_FROM_HEIGHT {
        if let Some(mut rec) = load_rec(ov, &block.miner) {
            rec.served = epoch_of(block.height) + 1;
            save_rec(ov, &block.miner, &rec);
        }
        record_maker(ov, block.height, &block.miner);
    }

    if ends_epoch(block.height) {
        let next_epoch = epoch_of(block.height) + 2;
        if next_epoch >= first_drs_epoch() && ov.get(&rota_key(next_epoch)).is_none() {
            let rota = Rota { seed: rota_seed.to_string(), members: draw_rota(ov, period, next_epoch, rota_seed) };
            if let Ok(v) = serde_json::to_vec(&rota) {
                ov.put(rota_key(next_epoch), v);
            }
        }
    }
    Applied { credits }
}

pub fn record_coverage(ov: &mut Ov, addr: &str, witnesses: u64, at: i64, height: u64) {
    if height < CHECKIN_FROM_HEIGHT {
        return;
    }
    let Some(mut rec) = load_rec(ov, addr) else { return };
    if rec.coverage_at > 0 && at.saturating_sub(rec.coverage_at) < COVERAGE_MIN_SPACING_SECS {
        return;
    }
    rec.coverage = witnesses.min(u32::MAX as u64) as u32;
    rec.coverage_at = at;
    refresh(ov, addr, &mut rec, at, period_of(height));
    save_rec(ov, addr, &rec);
}

pub fn record_storage(ov: &mut Ov, addr: &str, bytes: u64, until: i64, at: i64, height: u64) {
    if height < CHECKIN_FROM_HEIGHT {
        return;
    }
    let Some(mut rec) = load_rec(ov, addr) else { return };
    rec.storage_bytes = bytes;
    rec.storage_until = until;
    refresh(ov, addr, &mut rec, at, period_of(height));
    save_rec(ov, addr, &rec);
}

pub fn coverage_spacing_ok(ov: &Ov, addr: &str, at: i64) -> bool {
    load_rec(ov, addr).map_or(true, |rec| rec.coverage_at == 0 || at.saturating_sub(rec.coverage_at) >= COVERAGE_MIN_SPACING_SECS)
}

pub fn is_live(ov: &Ov, addr: &str, at: i64) -> bool {
    load_rec(ov, addr).map_or(false, |rec| rec.streak >= MIN_STREAK && at.saturating_sub(rec.last_checkin) <= STREAK_GAP_SECS)
}

pub fn node_online_secs(ov: &Ov, addr: &str, at: i64) -> u64 {
    match load_rec(ov, addr) {
        Some(rec) if rec.streak >= MIN_STREAK && at.saturating_sub(rec.last_checkin) <= STREAK_GAP_SECS => {
            rec.streak as u64 * CHECKIN_INTERVAL_SECS as u64
        }
        _ => 0,
    }
}

pub fn is_live_in(ov: &Ov, addr: &str, at: i64, period: u64) -> bool {
    load_rec(ov, addr).map_or(false, |rec| rec.streak >= min_streak(period) && at.saturating_sub(rec.last_checkin) <= STREAK_GAP_SECS)
}

fn recount_all(ov: &mut Ov, at: i64, period: u64) {
    let count = node_count(ov);
    if count > FAST_START_RECOUNT_MAX {
        return;
    }
    for idx in 0..count {
        let Some(addr) = addr_at(ov, idx) else { continue };
        let Some(mut rec) = load_rec(ov, &addr) else { continue };
        refresh(ov, &addr, &mut rec, at, period);
        save_rec(ov, &addr, &rec);
    }
}

#[cfg(test)]
pub fn seed_rota_for_tests(ov: &mut Ov, epoch: u64, members: &[String], ready: &[usize]) {
    ov.put(rota_key(epoch), serde_json::to_vec(&Rota { seed: "s".into(), members: members.to_vec() }).unwrap());
    let mut bits = Vec::new();
    for i in ready {
        set_bit(&mut bits, *i);
    }
    ov.put(ready_key(epoch), bits);
}

#[cfg(test)]
pub fn seed_pop_key_for_tests(ov: &mut Ov, addr: &str, pop: &str) {
    let mut rec = load_rec(ov, addr).unwrap_or_default();
    rec.pop_key = pop.to_string();
    save_rec(ov, addr, &rec);
}

#[cfg(test)]
pub fn seed_weight_for_tests(ov: &mut Ov, addr: &str, weight: u64) {
    let mut rec = load_rec(ov, addr).unwrap_or_default();
    rec.weight.set(0, weight);
    save_rec(ov, addr, &rec);
}

pub fn ready_members(ov: &Ov, height: u64) -> Vec<String> {
    let epoch = epoch_of(height);
    let rota = load_rota(ov, epoch).unwrap_or_default();
    let bits = ready_set(ov, epoch);
    rota.members
        .iter()
        .enumerate()
        .filter(|(i, _)| bit(&bits, *i))
        .map(|(_, a)| a.clone())
        .collect()
}

fn tm_ready_key(epoch: u64) -> Vec<u8> {
    format!("n2tmready:{epoch:020}").into_bytes()
}

pub fn tm_ready_message(epoch: u64, seed: &str) -> Vec<u8> {
    format!("ego/ready/tendermint/v1:{epoch}:{seed}").into_bytes()
}

pub fn tm_ready_set(ov: &Ov, epoch: u64) -> Vec<u8> {
    ov.get(&tm_ready_key(epoch)).unwrap_or_default()
}

pub fn tm_ready_epoch_at(height: u64) -> Option<u64> {
    let next = epoch_of(height) + 1;
    (ready_open(height) && epoch_start(next) >= TENDERMINT_FROM_HEIGHT).then_some(next)
}

fn tm_ready_in(ov: &Ov, epoch: u64) -> Vec<String> {
    let rota = load_rota(ov, epoch).unwrap_or_default();
    let bits = crate::rule_switch::eligible(ov, epoch, tm_ready_set(ov, epoch));
    rota.members
        .iter()
        .enumerate()
        .filter(|(i, _)| bit(&bits, *i))
        .map(|(_, a)| a.clone())
        .collect()
}

pub fn tm_ready_members(ov: &Ov, height: u64) -> Vec<String> {
    let epoch = epoch_of(height);
    let mut ready = tm_ready_in(ov, epoch);
    if ready.len() < MIN_COMMITTEE && height < GENESIS_COMMITTEE_UNTIL_HEIGHT {
        let genesis = crate::genesis::addresses();
        if genesis.len() >= MIN_COMMITTEE {
            return genesis;
        }
    }
    if ready.len() >= MIN_COMMITTEE || epoch <= SHORT_EPOCH_FIRST {
        return ready;
    }
    let reach = if height >= TM_CARRY_FROM_HEIGHT { TM_CARRY_EPOCHS } else { 1 };
    for e in (epoch.saturating_sub(reach)..epoch).rev().filter(|e| *e >= SHORT_EPOCH_FIRST) {
        for a in tm_ready_in(ov, e) {
            if !ready.contains(&a) {
                ready.push(a);
            }
        }
        if ready.len() >= MIN_COMMITTEE {
            break;
        }
    }
    ready
}

pub fn tendermint_active(ov: &Ov, height: u64) -> bool {
    height >= TENDERMINT_FROM_HEIGHT && tm_ready_members(ov, height).len() >= MIN_COMMITTEE
}

pub fn draw_pool(ov: &Ov, height: u64) -> Vec<String> {
    let pool = ready_pool(ov, height);
    if miss_rule_v2_active(height) {
        leave_out_missing(ov, height, pool)
    } else {
        pool
    }
}

fn ready_pool(ov: &Ov, height: u64) -> Vec<String> {
    if tendermint_active(ov, height) {
        return tm_ready_members(ov, height);
    }
    let epoch = epoch_of(height);
    let ready = ready_members(ov, height);
    let mut pool = if ready.len() >= MIN_COMMITTEE {
        ready
    } else {
        load_rota(ov, epoch).unwrap_or_default().members
    };
    if miss_rule_active(height) {
        let answering: Vec<String> = pool.iter().filter(|a| missed_turns(ov, a, epoch) < MISS_LIMIT).cloned().collect();
        if answering.len() >= MIN_COMMITTEE {
            pool = answering;
        }
    }
    pool
}

pub fn last_makers(ov: &Ov) -> Vec<String> {
    ov.get(KEY_LAST_MAKERS).and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default()
}

pub fn record_maker(ov: &mut Ov, height: u64, miner: &str) {
    if height < DRAW_V3_FROM_HEIGHT || miner.is_empty() {
        return;
    }
    let mut list = last_makers(ov);
    list.insert(0, miner.to_string());
    list.truncate(last_makers_keep(height));
    if let Ok(v) = serde_json::to_vec(&list) {
        ov.put(KEY_LAST_MAKERS.to_vec(), v);
    }
}

pub fn maker_cooldown(pool_len: usize) -> usize {
    (pool_len / 2).min(LAST_MAKERS_KEEP)
}

pub fn proposer_of(group: &[String], height: u64, round: u32) -> Option<&String> {
    if group.is_empty() {
        return None;
    }
    group.get((height.wrapping_add(round as u64) % group.len() as u64) as usize)
}

fn draw_hash(seed: &str, height: u64, attempt: i64, pick: usize) -> u128 {
    let mut h = blake3::Hasher::new();
    h.update(b"ego/committee-draw/v3:");
    h.update(seed.as_bytes());
    h.update(&height.to_le_bytes());
    h.update(&attempt.to_le_bytes());
    h.update(&(pick as u64).to_le_bytes());
    u128::from_le_bytes(h.finalize().as_bytes()[..16].try_into().unwrap())
}

fn weighted_pick(candidates: &[(String, u64)], r: u128) -> usize {
    let total: u128 = candidates.iter().map(|(_, w)| *w as u128).sum();
    let mut r = r % total.max(1);
    for (i, (_, w)) in candidates.iter().enumerate() {
        if r < *w as u128 {
            return i;
        }
        r -= *w as u128;
    }
    candidates.len().saturating_sub(1)
}

fn weighted_committee(ov: &Ov, height: u64, attempt: i64, seed: &str, pool: Vec<String>) -> Vec<String> {
    let period = period_of(height);
    let size = committee_size(height, pool.len());
    let mut remaining: Vec<(String, u64)> = pool
        .into_iter()
        .map(|a| {
            let w = load_rec(ov, &a).map_or(0, |r| r.weight.at(period));
            (a, w.max(1))
        })
        .collect();
    let recent: Vec<String> = last_makers(ov).into_iter().take(maker_cooldown(remaining.len())).collect();
    let mut order: Vec<String> = Vec::with_capacity(size);
    for pick in 0..size {
        if remaining.is_empty() {
            break;
        }
        let r = draw_hash(seed, height, attempt, pick);
        let idx = if pick == 0 {
            let rested: Vec<usize> = remaining
                .iter()
                .enumerate()
                .filter(|(_, (a, _))| !recent.contains(a))
                .map(|(i, _)| i)
                .collect();
            if rested.is_empty() {
                weighted_pick(&remaining, r)
            } else {
                let cands: Vec<(String, u64)> = rested.iter().map(|i| remaining[*i].clone()).collect();
                rested[weighted_pick(&cands, r)]
            }
        } else {
            weighted_pick(&remaining, r)
        };
        order.push(remaining.remove(idx).0);
    }
    seat_in_turn(height, order)
}

fn seat_in_turn(height: u64, order: Vec<String>) -> Vec<String> {
    let n = order.len();
    let mut rotated = vec![String::new(); n];
    for (k, a) in order.into_iter().enumerate() {
        rotated[(height as usize).wrapping_add(k) % n] = a;
    }
    rotated
}

pub fn widened(height: u64, attempt: u32) -> bool {
    height >= WIDEN_FROM_HEIGHT && attempt >= WIDEN_FROM_ATTEMPT
}

pub fn anchored_attempts(height: u64) -> u32 {
    if height >= WIDEN_V2_FROM_HEIGHT { WIDEN_V2_ANCHORED_ATTEMPTS } else { WIDEN_ANCHORED_ATTEMPTS }
}

fn anchored(height: u64, attempt: u32) -> bool {
    attempt.saturating_sub(WIDEN_FROM_ATTEMPT) < anchored_attempts(height)
}

pub fn extra_seats(base: usize) -> usize {
    let minority = base.saturating_sub(1) / 2;
    (3 * minority + 1).saturating_sub(base).max(1)
}

fn tolerates_minority(base: usize) -> bool {
    let minority = base.saturating_sub(1) / 2;
    crate::chain_db::quorum_of(base) <= base - minority
}

pub fn extra_seats_at(height: u64, base: usize) -> usize {
    if height >= WIDEN_V2_FROM_HEIGHT && tolerates_minority(base) { 0 } else { extra_seats(base) }
}

fn can_vote(ov: &Ov, addr: &str) -> bool {
    crate::genesis::dilithium_pubkey_for(addr).is_some()
        || ov.get(&crate::chain_db::val_dil_key(addr)).map_or(false, |k| !k.is_empty())
}

fn recently_live(ov: &Ov, height: u64) -> BTreeSet<String> {
    let epoch = epoch_of(height);
    let mut live: BTreeSet<String> = last_makers(ov).into_iter().collect();
    for back in 0..=LIVE_SEAT_EPOCHS {
        if let Some(e) = epoch.checked_sub(back) {
            live.extend(tm_ready_in(ov, e));
        }
    }
    live
}

fn outsiders(ov: &Ov, height: u64, inside: &[String]) -> Vec<String> {
    let all = any_outsiders(ov, height, inside);
    if height < LIVE_SEATS_FROM_HEIGHT {
        return all;
    }
    let live = recently_live(ov, height);
    let kept: Vec<String> = all.iter().filter(|a| live.contains(*a)).cloned().collect();
    if kept.is_empty() || inside.len() + kept.len() < MIN_COMMITTEE {
        return all;
    }
    kept
}

pub fn proven_draw(height: u64) -> bool {
    height >= PROVEN_DRAW_FROM_HEIGHT
}

fn made_lately(ov: &Ov, from: &[String]) -> Vec<String> {
    let made: BTreeSet<String> = last_makers(ov).into_iter().collect();
    from.iter().filter(|a| made.contains(*a)).cloned().collect()
}

fn seat_outsiders(ov: &Ov, height: u64, inside: &[String], proven: bool) -> Vec<String> {
    let out = outsiders(ov, height, inside);
    if !proven {
        return out;
    }
    let proven = made_lately(ov, &out);
    if proven.is_empty() { out } else { proven }
}

pub fn wide_fresh_attempt(height: u64, attempt: u32) -> bool {
    let fresh = attempt.saturating_sub(WIDEN_FROM_ATTEMPT).saturating_sub(anchored_attempts(height));
    fresh % PROVEN_WIDE_EVERY == PROVEN_WIDE_EVERY - 1
}

fn fresh_candidates(ov: &Ov, height: u64, attempt: u32, everyone: Vec<String>, proven: bool) -> Vec<String> {
    if !proven || wide_fresh_attempt(height, attempt) {
        return everyone;
    }
    let proven = made_lately(ov, &everyone);
    if proven.len() >= MIN_COMMITTEE { proven } else { everyone }
}

fn any_outsiders(ov: &Ov, height: u64, inside: &[String]) -> Vec<String> {
    let epoch = epoch_of(height);
    let mut seen: BTreeSet<String> = inside.iter().cloned().collect();
    let earlier: Vec<String> = (1..=WIDEN_READY_EPOCHS)
        .filter_map(|back| epoch.checked_sub(back))
        .flat_map(|e| tm_ready_in(ov, e))
        .collect();
    let rota = load_rota(ov, epoch).map(|r| r.members).unwrap_or_default();
    let mut out = Vec::new();
    for a in earlier.into_iter().chain(last_makers(ov)).chain(rota) {
        if out.len() >= WIDEN_MAX_OUTSIDERS {
            break;
        }
        if seen.insert(a.clone()) && can_vote(ov, &a) {
            out.push(a);
        }
    }
    out
}

fn widen_hash(seed: &str, height: u64, attempt: u32, pick: usize) -> u128 {
    let mut h = blake3::Hasher::new();
    h.update(b"ego/committee-widen/v1:");
    h.update(seed.as_bytes());
    h.update(&height.to_le_bytes());
    h.update(&attempt.to_le_bytes());
    h.update(&(pick as u64).to_le_bytes());
    u128::from_le_bytes(h.finalize().as_bytes()[..16].try_into().unwrap())
}

fn draw_from(ov: &Ov, height: u64, attempt: u32, seed: &str, from: Vec<String>, count: usize) -> Vec<String> {
    let period = period_of(height);
    let mut remaining: Vec<(String, u64)> = from
        .into_iter()
        .map(|a| {
            let w = load_rec(ov, &a).map_or(0, |r| r.weight.at(period));
            (a, w.max(1))
        })
        .collect();
    let mut picked = Vec::with_capacity(count);
    for pick in 0..count {
        if remaining.is_empty() {
            break;
        }
        let idx = weighted_pick(&remaining, widen_hash(seed, height, attempt, pick));
        picked.push(remaining.remove(idx).0);
    }
    picked
}

fn widened_committee(ov: &Ov, height: u64, attempt: u32, seed: &str, pool: &[String], base: Vec<String>, proven: bool) -> Vec<String> {
    if anchored(height, attempt) {
        let seats = extra_seats_at(height, base.len());
        if seats == 0 {
            return base;
        }
        let extra = draw_from(ov, height, attempt, seed, seat_outsiders(ov, height, &base, proven), seats);
        if extra.is_empty() {
            return base;
        }
        let mut order = base;
        order.extend(extra);
        return seat_in_turn(height, order);
    }
    let mut everyone = pool.to_vec();
    everyone.extend(outsiders(ov, height, pool));
    let fresh = draw_from(ov, height, attempt, seed, fresh_candidates(ov, height, attempt, everyone, proven), MIN_COMMITTEE);
    if fresh.len() < MIN_COMMITTEE {
        return base;
    }
    seat_in_turn(height, fresh)
}

pub fn committee(ov: &Ov, height: u64, attempt: i64) -> Vec<String> {
    let epoch = epoch_of(height);
    let rota = load_rota(ov, epoch).unwrap_or_default();
    let pool = draw_pool(ov, height);
    if height >= DRAW_V3_FROM_HEIGHT {
        return weighted_committee(ov, height, attempt, &rota.seed, pool);
    }
    let size = BLOCK_COMMITTEE.min(pool.len());
    if pool.len() <= size {
        return pool;
    }
    if height < DRAW_V2_FROM_HEIGHT && attempt <= 0 {
        return pool[..size].to_vec();
    }
    let mut ranked: Vec<([u8; 32], String)> = pool
        .into_iter()
        .map(|a| {
            let mut h = blake3::Hasher::new();
            if height >= DRAW_V2_FROM_HEIGHT {
                h.update(b"ego/committee-draw/v2:");
                h.update(rota.seed.as_bytes());
                h.update(&height.to_le_bytes());
            } else {
                h.update(b"ego/committee-redraw/v1:");
                h.update(rota.seed.as_bytes());
                h.update(&epoch.to_le_bytes());
            }
            h.update(&attempt.to_le_bytes());
            h.update(a.as_bytes());
            (*h.finalize().as_bytes(), a)
        })
        .collect();
    ranked.sort();
    ranked.into_iter().take(size).map(|(_, a)| a).collect()
}

pub fn skip_committee(ov: &Ov, height: u64, attempt: u32) -> Vec<String> {
    skip_committee_at(ov, height, attempt, proven_draw(height))
}

fn skip_committee_at(ov: &Ov, height: u64, attempt: u32, proven: bool) -> Vec<String> {
    let rota = load_rota(ov, epoch_of(height)).unwrap_or_default();
    let full = draw_pool(ov, height);
    let recent = last_makers(ov);
    let answering: Vec<String> = full.iter().filter(|a| recent.contains(a)).cloned().collect();
    let pool = if answering.len() >= MIN_COMMITTEE { answering } else { full.clone() };
    let base = weighted_committee(ov, height, i64::from(attempt), &rota.seed, pool);
    if !widened(height, attempt) || base.is_empty() {
        return base;
    }
    widened_committee(ov, height, attempt, &rota.seed, &full, base, proven)
}

pub fn rota_position(ov: &Ov, epoch: u64, addr: &str) -> Option<(usize, String)> {
    let rota = load_rota(ov, epoch)?;
    let pos = rota.members.iter().position(|a| a == addr)?;
    Some((pos, rota.seed))
}

pub fn migrate(db: &DB, mut blocks: Vec<(u64, i64, Vec<LedgerTx>)>) {
    let mut ov = Ov::new(db);
    if ov.get(KEY_MIGRATED).is_some() {
        return;
    }
    replay_registrations(&mut ov, &mut blocks);
    ov.put(KEY_MIGRATED.to_vec(), b"1".to_vec());
    let mut batch = WriteBatch::default();
    ov.flush(&mut batch);
    let _ = db.write(batch);
}

fn replay_registrations(ov: &mut Ov, blocks: &mut [(u64, i64, Vec<LedgerTx>)]) {
    blocks.sort_by_key(|(h, _, _)| *h);
    for (height, at, txs) in blocks.iter() {
        let refs: Vec<&LedgerTx> = txs.iter().collect();
        apply_registrations(ov, &refs, *at, period_of(*height));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_staker_earns_the_node_bonus_only_for_its_current_online_run() {
        let mut ov = Ov::memory();
        assert_eq!(node_online_secs(&ov, "egot1n", 1_000), 0);
        let rec = NodeRec { idx: 0, streak: MIN_STREAK - 1, last_checkin: 1_000, ..NodeRec::default() };
        save_rec(&mut ov, "egot1n", &rec);
        assert_eq!(node_online_secs(&ov, "egot1n", 1_000), 0, "too new a run");
        let rec = NodeRec { streak: 10, ..rec };
        save_rec(&mut ov, "egot1n", &rec);
        assert_eq!(node_online_secs(&ov, "egot1n", 1_000), 10 * CHECKIN_INTERVAL_SECS as u64);
        assert_eq!(node_online_secs(&ov, "egot1n", 1_000 + STREAK_GAP_SECS + 1), 0, "gone offline");
    }

    #[test]
    fn an_online_node_doubles_its_staking_reward() {
        let year = crate::tokenomics::SECONDS_PER_YEAR;
        let base = crate::tokenomics::staking_reward_uegoc(1_000_000_000, 365, year);
        assert_eq!(base, 225_000_000);
        assert_eq!(crate::tokenomics::node_staking_bonus_uegoc(1_000_000_000, 365, year), base);
        assert_eq!(crate::tokenomics::node_staking_bonus_uegoc(1_000_000_000, 365, year / 2), base / 2);
        assert_eq!(crate::tokenomics::node_apr_bps(365), 4_500);
        assert_eq!(crate::tokenomics::node_apr_bps(30), 2_500);
    }

    use super::*;

    #[cfg(not(feature = "mainnet"))]
    #[test]
    fn consent_to_the_new_consensus_is_checked_and_recorded_only_in_its_window() {
        let mut ov = Ov::memory();
        let sks: Vec<_> = (0..4u8).map(|i| crate::bls_agg::derive_bls_key(&[i + 1; 32])).collect();
        let addrs: Vec<String> = (0..4).map(|i| format!("egot1tm{i}")).collect();
        for (i, a) in addrs.iter().enumerate() {
            let pop_key = hex::encode(crate::bls_agg::bls_pubkey(&sks[i]));
            save_rec(&mut ov, a, &NodeRec { idx: i as u64, pop_key, ..NodeRec::default() });
        }
        let e = epoch_of(TENDERMINT_FROM_HEIGHT);
        let rota = Rota { seed: "seed".into(), members: addrs.clone() };
        ov.put(rota_key(e), serde_json::to_vec(&rota).unwrap());
        ov.commit_memory();
        let signed = |signers: &[usize], msg: &dyn Fn(u64) -> Vec<u8>| -> String {
            let sigs: Vec<Vec<u8>> = signers.iter().map(|i| crate::bls_agg::sign_shared(&sks[*i], &msg(e))).collect();
            let ids: Vec<u64> = signers.iter().map(|i| *i as u64).collect();
            let agg = crate::bls_agg::aggregate_shared(&sigs).unwrap();
            serde_json::to_string(&ReadyBatch { epoch: e, sig: hex::encode(agg), members: encode_members(&ids), ..ReadyBatch::default() }).unwrap()
        };
        let good = signed(&[0, 1, 2], &|ep| tm_ready_message(ep, "seed"));
        let old_kind = signed(&[0, 1, 2], &|ep| ready_message(ep, "seed"));
        let ts = 1_900_000_000i64;
        let check = |ov: &Ov, height: u64, args: &str| {
            let tx = batch_tx(TX_TM_READY_BATCH, height, ts, args.to_string());
            validate_batches(ov, &block(height, ts), &[tx], |_| None)
        };
        let open = TENDERMINT_FROM_HEIGHT - EPOCH + 5;
        assert!(check(&ov, open, &good).is_ok(), "{:?}", check(&ov, open, &good));
        assert!(check(&ov, open, &old_kind).is_err(), "a signature on the old ready message is not consent to the new consensus");
        assert!(check(&ov, TENDERMINT_FROM_HEIGHT - EPOCH + READY_DEADLINE + 1, &good).is_err(), "after the window closes");
        assert!(check(&ov, TENDERMINT_FROM_HEIGHT - 2 * EPOCH + 5, &good).is_err(), "before the epoch that leads into the switch");
        let forged = signed(&[0, 1], &|ep| tm_ready_message(ep, "seed")).replace("\"members\":\"", "\"members\":\"x");
        assert!(check(&ov, open, &forged).is_err());
        assert!(!tendermint_active(&ov, TENDERMINT_FROM_HEIGHT));
        let tx = batch_tx(TX_TM_READY_BATCH, open, ts, good);
        let _ = apply_block(&mut ov, &block(open, ts), &[&tx], 0, "seed");
        assert_eq!(tm_ready_members(&ov, TENDERMINT_FROM_HEIGHT), addrs[..3].to_vec());
        assert!(tendermint_active(&ov, TENDERMINT_FROM_HEIGHT));
        assert_eq!(draw_pool(&ov, TENDERMINT_FROM_HEIGHT), addrs[..3].to_vec());
    }

    #[cfg(not(feature = "mainnet"))]
    #[test]
    fn the_new_consensus_runs_only_when_three_nodes_are_ready_under_it() {
        let mut ov = Ov::memory();
        let h = TENDERMINT_FROM_HEIGHT;
        let e = epoch_of(h);
        let rota = Rota { seed: "s".into(), members: (0..5).map(|i| format!("egot1n{i}")).collect() };
        ov.put(rota_key(e), serde_json::to_vec(&rota).unwrap());
        let mut old_ready = Vec::new();
        for i in 0..5 {
            set_bit(&mut old_ready, i);
        }
        ov.put(ready_key(e), old_ready);
        assert!(!tendermint_active(&ov, h), "being ready under the old rules does not count");
        let mut bits = Vec::new();
        set_bit(&mut bits, 0);
        set_bit(&mut bits, 3);
        ov.put(tm_ready_key(e), bits.clone());
        assert!(!tendermint_active(&ov, h), "two nodes on the new rules are not enough");
        assert_eq!(draw_pool(&ov, h).len(), 5, "until then everyone ready keeps making blocks the old way");
        set_bit(&mut bits, 4);
        ov.put(tm_ready_key(e), bits);
        assert!(tendermint_active(&ov, h));
        assert!(!tendermint_active(&ov, h - 1), "the epoch before keeps the old rules");
        assert_eq!(tm_ready_members(&ov, h), vec!["egot1n0", "egot1n3", "egot1n4"]);
        assert_eq!(draw_pool(&ov, h), tm_ready_members(&ov, h), "old nodes are left out of the draw");
        let mut seated = committee(&ov, h, 0);
        seated.sort();
        assert_eq!(seated, vec!["egot1n0", "egot1n3", "egot1n4"], "with three ready nodes the committee is all three");
    }

    #[test]
    fn an_undo_record_puts_every_touched_key_back() {
        let mut ov = Ov::memory();
        ov.put(b"n2a".to_vec(), b"1".to_vec());
        ov.put(b"n2b".to_vec(), b"2".to_vec());
        ov.commit_memory();
        ov.put(b"n2a".to_vec(), b"9".to_vec());
        ov.del(b"n2b".to_vec());
        ov.put(b"n2c".to_vec(), b"3".to_vec());
        let undo = ov.undo_record();
        ov.commit_memory();
        ov.restore_memory(&undo);
        assert_eq!(ov.get(b"n2a"), Some(b"1".to_vec()));
        assert_eq!(ov.get(b"n2b"), Some(b"2".to_vec()));
        assert_eq!(ov.get(b"n2c"), None);
        assert!(read_undo(&undo[..undo.len() - 1]).is_none(), "a cut-off record is refused");
    }

    #[test]
    fn a_weight_set_in_one_period_only_counts_from_the_next() {
        let mut v = Versioned::default();
        v.set(5, 10);
        assert_eq!(v.at(5), 0);
        assert_eq!(v.at(6), 10);
        v.set(5, 12);
        assert_eq!(v.at(5), 0);
        assert_eq!(v.at(6), 12);
        v.add(9, -2);
        assert_eq!(v.at(9), 12);
        assert_eq!(v.at(10), 10);
        assert_eq!(v.at(1_000), 10);
        assert_eq!(Versioned::decode(&v.encode()), v);
    }

    #[test]
    fn node_records_round_trip_in_binary() {
        let rec = NodeRec {
            idx: 9_999_999,
            pop_key: KEY.into(),
            streak: 61,
            last_checkin: 1_900_000_123,
            storage_bytes: 5 * GB,
            storage_until: 1_900_086_400,
            coverage: 7,
            coverage_at: 1_899_999_000,
            served: 341,
            weight: Versioned { active: 3, next: 4, from: 5 },
            earned: 123_456_789,
        };
        assert_eq!(NodeRec::decode(&rec.encode()).unwrap(), rec);
        assert!(NodeRec::decode(&[]).is_none());
        let bare = NodeRec { idx: 1, ..NodeRec::default() };
        assert_eq!(NodeRec::decode(&bare.encode()).unwrap(), bare);
    }

    #[test]
    fn member_lists_round_trip_compactly() {
        let ids: Vec<u64> = vec![0, 1, 5, 127, 128, 70_000, 9_999_999];
        let s = encode_members(&ids);
        assert_eq!(decode_members(&s).unwrap(), ids);
        assert!(decode_members(&encode_members(&[3, 3])).is_none());
        let many: Vec<u64> = (0..2_048u64).map(|i| i * 4_000).collect();
        assert!(encode_members(&many).len() < 2_048 * 4);
    }

    const KEY: &str = "a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5";

    fn network(n: usize) -> (Ov<'static>, Vec<String>) {
        let mut ov = Ov::memory();
        let mut addrs = Vec::new();
        for i in 0..n {
            let addr = format!("egot1simnode{i:06}");
            let idx = node_count(&ov);
            ov.put(KEY_COUNT.to_vec(), u64_le(idx + 1).to_vec());
            ov.put(addr_key(idx), addr.as_bytes().to_vec());
            ov.put(crate::chain_db::val_dil_key(&addr), vec![1u8; 8]);
            save_rec(&mut ov, &addr, &NodeRec { idx, pop_key: KEY.into(), ..NodeRec::default() });
            addrs.push(addr);
        }
        ov.commit_memory();
        (ov, addrs)
    }

    fn block(height: u64, ts: i64) -> LedgerBlock {
        LedgerBlock { height, timestamp: ts, miner: "egot1simminer".into(), ..LedgerBlock::default() }
    }

    fn checkins(height: u64, ids: &[u64]) -> LedgerTx {
        let batch = CheckinBatch {
            groups: vec![SignedGroup { anchor: height / EPOCH * EPOCH, sig: "00".into(), members: encode_members(ids) }],
        };
        batch_tx(TX_CHECKIN_BATCH, height, 0, serde_json::to_string(&batch).unwrap())
    }

    fn run(ov: &mut Ov, height: u64, ts: i64, ids: &[u64]) -> Vec<(String, u64)> {
        let tx = checkins(height, ids);
        let b = block(height, ts);
        let out = apply_block(ov, &b, &[&tx], u64::MAX, "seed").credits;
        ov.commit_memory();
        out
    }

    #[test]
    fn from_the_fast_start_one_check_in_is_enough_and_the_first_draw_sees_it() {
        let (mut ov, _) = network(6);
        let all: Vec<u64> = (0..6).collect();
        let t0 = 1_900_000_000i64;
        run(&mut ov, CHECKIN_FROM_HEIGHT, t0, &all);
        assert_eq!(total_weight(&ov, period_of(FAST_START_HEIGHT)), 0, "one check-in earns nothing before the fast start");
        apply_block(&mut ov, &block(FAST_START_HEIGHT, t0 + 3_600), &[], u64::MAX, "seed");
        ov.commit_memory();
        assert_eq!(total_weight(&ov, period_of(FAST_START_HEIGHT) + 1), 6, "the fast start counts everyone who checked in");
        let draw_height = (first_drs_epoch() - 1) * EPOCH;
        assert!(FAST_START_HEIGHT < draw_height && draw_height < DRS_FROM_HEIGHT);
        apply_block(&mut ov, &block(draw_height, t0 + 7_200), &[], u64::MAX, "seed");
        ov.commit_memory();
        let rota = load_rota(&ov, first_drs_epoch()).expect("the first open group is drawn");
        assert_eq!(rota.members.len(), 6, "every node that checked in is in the first draw");
    }

    #[test]
    fn nodes_earn_weight_after_two_days_and_lose_it_when_they_stop() {
        let (mut ov, addrs) = network(40);
        let all: Vec<u64> = (0..40).collect();
        let base = CHECKIN_FROM_HEIGHT;
        let t0 = 1_900_000_000i64;
        for k in 0..MIN_STREAK as u64 {
            run(&mut ov, base + k * EPOCH, t0 + k as i64 * CHECKIN_INTERVAL_SECS, &all);
        }
        let later = base + MIN_STREAK as u64 * EPOCH;
        let period = period_of(later);
        assert_eq!(eligible_count(&ov, period), 40);
        assert_eq!(total_weight(&ov, period), 40 * MIN_STREAK as u64);

        let paid = run(&mut ov, later, t0 + MIN_STREAK as i64 * CHECKIN_INTERVAL_SECS, &all);
        let per_checkin = (node_reward_per_day_at(t0 + MIN_STREAK as i64 * CHECKIN_INTERVAL_SECS) as u128 * CHECKIN_INTERVAL_SECS as u128 / 86_400) as u64;
        let sum: u64 = paid.iter().map(|(_, p)| *p).sum();
        assert_eq!(paid.len(), 40);
        assert!(sum <= per_checkin && sum + 40 >= per_checkin, "{sum} vs budget {per_checkin}");

        let half: Vec<u64> = (0..20).collect();
        let mut h = later + EPOCH;
        let mut ts = t0 + (MIN_STREAK as i64 + 1) * CHECKIN_INTERVAL_SECS;
        for _ in 0..4 {
            run(&mut ov, h, ts, &half);
            h += EPOCH;
            ts += CHECKIN_INTERVAL_SECS;
        }
        let p = period_of(h + EPOCH);
        run(&mut ov, h, ts, &[]);
        assert_eq!(eligible_count(&ov, p), 20);
        assert!(load_rec(&ov, &addrs[30]).unwrap().weight.at(p) == 0);
        assert!(load_rec(&ov, &addrs[3]).unwrap().weight.at(p) > 0);
    }

    #[test]
    fn a_checkin_too_soon_is_not_counted_twice() {
        let (mut ov, addrs) = network(3);
        let t0 = 1_900_000_000i64;
        run(&mut ov, CHECKIN_FROM_HEIGHT, t0, &[0, 1, 2]);
        run(&mut ov, CHECKIN_FROM_HEIGHT + 1, t0 + 60, &[0, 1, 2]);
        assert_eq!(load_rec(&ov, &addrs[0]).unwrap().streak, 1);
        run(&mut ov, CHECKIN_FROM_HEIGHT + 2, t0 + CHECKIN_INTERVAL_SECS, &[0]);
        assert_eq!(load_rec(&ov, &addrs[0]).unwrap().streak, 2);
        assert_eq!(load_rec(&ov, &addrs[1]).unwrap().streak, 1);
    }

    #[test]
    fn sampling_follows_weight_and_never_picks_a_weightless_node() {
        let mut ov = Ov::memory();
        let weights = [0u64, 10, 0, 30, 60];
        for (i, w) in weights.iter().enumerate() {
            tree_add(&mut ov, i as u64, 7, *w as i128);
        }
        ov.commit_memory();
        assert_eq!(total_weight(&ov, 8), 100);
        assert_eq!(total_weight(&ov, 7), 0);
        let mut hits = [0u64; 5];
        for r in 0..100u64 {
            hits[sample(&ov, 8, r).unwrap() as usize] += 1;
        }
        assert_eq!(hits, [0, 10, 0, 30, 60]);
        assert!(sample(&ov, 8, 100).is_none());
        let big = (1u64 << 32) - 1;
        assert_eq!(big >> (TREE_LEVELS * TREE_FANOUT_BITS), 0);
        tree_add(&mut ov, big, 9, 5);
        ov.commit_memory();
        assert_eq!(sample(&ov, 10, 100), Some(big));
    }

    #[test]
    fn the_rota_is_distinct_weighted_and_rests_recent_members() {
        let (mut ov, addrs) = network(400);
        let all: Vec<u64> = (0..400).collect();
        let t0 = 1_900_000_000i64;
        for k in 0..MIN_STREAK as u64 {
            run(&mut ov, CHECKIN_FROM_HEIGHT + k * EPOCH, t0 + k as i64 * CHECKIN_INTERVAL_SECS, &all);
        }
        let period = period_of(CHECKIN_FROM_HEIGHT + MIN_STREAK as u64 * EPOCH);
        let epoch = 500u64;
        let rota = draw_rota(&ov, period, epoch, "mix-a");
        assert_eq!(rota.len(), ROTA_LEN);
        let uniq: BTreeSet<&String> = rota.iter().collect();
        assert_eq!(uniq.len(), ROTA_LEN);
        assert_eq!(rota, draw_rota(&ov, period, epoch, "mix-a"));
        assert_ne!(rota, draw_rota(&ov, period, epoch, "mix-b"));

        for a in &rota[..COMMITTEE_SIZE] {
            let mut rec = load_rec(&ov, a).unwrap();
            rec.served = epoch + 1;
            save_rec(&mut ov, a, &rec);
        }
        ov.commit_memory();
        let next = draw_rota(&ov, period, epoch + 1, "mix-c");
        let rested_first = &next[..ROTA_LEN - COMMITTEE_SIZE];
        assert!(rested_first.iter().all(|a| !rota[..COMMITTEE_SIZE].contains(a)));
        assert!(addrs.len() == 400);
    }

    #[test]
    fn the_committee_is_the_ready_part_of_the_rota_and_rotates_on_redraw() {
        crate::genesis::leave_out_founders_for_tests();
        let old_epoch = (DRAW_V2_FROM_HEIGHT - 1) / EPOCH - 1;
        let new_epoch = DRAW_V2_FROM_HEIGHT / EPOCH + 1;
        let mut ov = Ov::memory();
        let members: Vec<String> = (0..ROTA_LEN).map(|i| format!("egot1seat{i:03}")).collect();
        let rota = Rota { seed: "s".into(), members: members.clone() };
        for e in [old_epoch, new_epoch] {
            ov.put(rota_key(e), serde_json::to_vec(&rota).unwrap());
        }
        ov.commit_memory();
        let old_h = old_epoch * EPOCH + 5;
        let new_h = new_epoch * EPOCH + 5;
        assert!(old_h < DRAW_V2_FROM_HEIGHT && new_h >= DRAW_V2_FROM_HEIGHT);
        assert_eq!(committee(&ov, old_h, 0), members[..BLOCK_COMMITTEE].to_vec(), "with nobody ready the first drawn make up the group");
        let mut bits = Vec::new();
        for i in (0..ROTA_LEN).filter(|i| i % 2 == 1) {
            set_bit(&mut bits, i);
        }
        for e in [old_epoch, new_epoch] {
            ov.put(ready_key(e), bits.clone());
        }
        ov.commit_memory();
        let ready: Vec<String> = members.iter().enumerate().filter(|(i, _)| i % 2 == 1).map(|(_, a)| a.clone()).collect();
        assert_eq!(committee(&ov, old_h, 0), ready[..BLOCK_COMMITTEE].to_vec(), "before the new draw, the first attempt takes the first ready nodes");
        assert_eq!(committee(&ov, old_h, 1), committee(&ov, old_h + 1, 1), "before the new draw, every height gets the same redraw");

        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut firsts: BTreeSet<Vec<String>> = BTreeSet::new();
        for k in 0..60u64 {
            let h = new_h + k;
            let c = committee(&ov, h, 0);
            assert_eq!(c, committee(&ov, h, 0), "every node draws the same group");
            assert_eq!(c.len(), BLOCK_COMMITTEE);
            assert!(c.iter().all(|a| ready.contains(a)), "only ready nodes are drawn");
            assert_ne!(c, committee(&ov, h, 1), "a redraw changes the group");
            firsts.insert(c.clone());
            seen.extend(c);
        }
        assert!(firsts.len() > 40, "the first group changes from block to block ({} different in 60)", firsts.len());
        assert!(seen.len() > ready.len() * 3 / 4, "blocks rotate through the ready nodes ({} of {})", seen.len(), ready.len());

        let mut three = Vec::new();
        for i in [3usize, 40, 90] {
            set_bit(&mut three, i);
        }
        ov.put(ready_key(new_epoch), three);
        ov.commit_memory();
        assert_eq!(committee(&ov, new_h, 7), vec![members[3].clone(), members[40].clone(), members[90].clone()], "three ready nodes are enough");
        assert!(committee(&Ov::memory(), new_h, 0).is_empty(), "no founders are added when nobody was drawn");
    }

    #[test]
    fn check_in_pay_halves_every_four_years_and_never_drains_the_pool() {
        let start = CHECKIN_HALVING_START_TS;
        assert_eq!(node_reward_per_day_at(start - 86_400), NODE_REWARD_PER_DAY_UEGOC, "before the clock starts the full pool is paid");
        assert_eq!(node_reward_per_day_at(start), NODE_REWARD_PER_DAY_UEGOC);
        assert_eq!(node_reward_per_day_at(start + CHECKIN_HALVING_SECS - 1), NODE_REWARD_PER_DAY_UEGOC, "the first four years pay what nodes are paid today");
        assert_eq!(node_reward_per_day_at(start + CHECKIN_HALVING_SECS), NODE_REWARD_PER_DAY_UEGOC / 2);
        assert_eq!(node_reward_per_day_at(start + 2 * CHECKIN_HALVING_SECS), NODE_REWARD_PER_DAY_UEGOC / 4);
        assert_eq!(node_reward_per_day_at(start + 70 * CHECKIN_HALVING_SECS), 0);
        let total: u128 = (0..64).map(|e| node_reward_per_day_at(start + e * CHECKIN_HALVING_SECS) as u128 * 1_461).sum();
        assert!(total < crate::tokenomics::NODE_POOL_UEGOC as u128 / 2 + NODE_REWARD_PER_DAY_UEGOC as u128 * 1_461, "{} EGOC over all time", total / 1_000_000);
        assert!(total < crate::tokenomics::NODE_POOL_UEGOC as u128, "check-in pay alone never empties the node pool");
    }

    #[test]
    fn the_turns_skipped_before_a_block_s_maker_are_the_ones_that_count() {
        let g: Vec<String> = ["a", "b", "c", "d"].iter().map(|s| s.to_string()).collect();
        assert_eq!(proposer_order(&g, 8), vec!["a", "b", "c", "d"], "height 8 starts the order at 8 % 4 = 0");
        assert_eq!(proposer_order(&g, 9), vec!["b", "c", "d", "a"]);
        assert!(skipped_before(&g, 9, "b").is_empty(), "the first in line made it, nobody skipped");
        assert_eq!(skipped_before(&g, 9, "d"), vec!["b", "c"]);
        assert!(skipped_before(&g, 9, "z").is_empty(), "a maker outside the group skips nobody");
    }

    #[cfg(not(feature = "mainnet"))]
    #[test]
    fn the_missed_turn_rule_only_ever_applied_between_32750_and_32765() {
        let h = MISS_RULE_FROM_HEIGHT + 1;
        let e = epoch_of(h);
        assert_eq!(e, epoch_of(MISS_RULE_UNTIL_HEIGHT + 20), "the test stays inside one epoch");
        let mut ov = Ov::memory();
        let members: Vec<String> = (0..6).map(|i| format!("egot1n{i}")).collect();
        ov.put(rota_key(e), serde_json::to_vec(&Rota { seed: "s".into(), members: members.clone() }).unwrap());
        let mut bits = Vec::new();
        for i in 0..6 {
            set_bit(&mut bits, i);
        }
        ov.put(ready_key(e), bits);
        ov.commit_memory();
        let silent = members[0].clone();
        record_turns(&mut ov, h, &[silent.clone()], &members[1]);
        record_turns(&mut ov, h + 1, &[silent.clone()], &members[2]);
        ov.commit_memory();
        assert_eq!(missed_turns(&ov, &silent, e), 2);
        for x in h + 2..MISS_RULE_UNTIL_HEIGHT {
            for attempt in 0..3 {
                assert!(!committee(&ov, x, attempt).contains(&silent), "while the rule ran, two misses left a node out");
            }
        }
        assert!(
            (MISS_RULE_UNTIL_HEIGHT..MISS_RULE_UNTIL_HEIGHT + 20).any(|x| committee(&ov, x, 0).contains(&silent)),
            "from 32,766 nobody is left out for missed turns"
        );
        assert_eq!(draw_pool(&ov, MISS_RULE_UNTIL_HEIGHT).len(), 6);
        record_turns(&mut ov, MISS_RULE_UNTIL_HEIGHT, &[members[3].clone()], &members[1]);
        ov.commit_memory();
        assert_eq!(missed_turns(&ov, &members[3], e), 0, "and no new misses are counted");
        let mut old = Ov::memory();
        record_turns(&mut old, MISS_RULE_FROM_HEIGHT - 1, &[silent.clone()], &members[1]);
        old.commit_memory();
        assert_eq!(missed_turns(&old, &silent, epoch_of(MISS_RULE_FROM_HEIGHT - 1)), 0, "nothing is counted before the rule starts");
    }

    #[test]
    fn nodes_that_keep_missing_their_turn_are_left_out_but_never_below_the_floor() {
        assert_eq!(miss_floor(4), 5);
        assert_eq!(miss_floor(6), 5);
        assert_eq!(miss_floor(9), 6);
        assert_eq!(miss_floor(30), 20);
        let e = 50;
        let pool: Vec<String> = (0..9).map(|i| format!("n{i}")).collect();
        let mut ov = Ov::memory();
        let silent = [pool[0].clone(), pool[1].clone(), pool[2].clone(), pool[3].clone()];
        for _ in 0..3 {
            count_turns(&mut ov, e, &silent, &pool[8], true);
            ov.commit_memory();
        }
        count_turns(&mut ov, e, &[pool[0].clone()], &pool[8], true);
        ov.commit_memory();
        assert_eq!(misses_now(&ov, &pool[0], e), 4);
        let h = epoch_start(e);
        let kept = leave_out_missing(&ov, h, pool.clone());
        assert_eq!(kept.len(), 6, "at most a third of the pool is left out");
        assert!(!kept.contains(&pool[0]), "the worst first");
        assert!(!kept.contains(&pool[1]) && !kept.contains(&pool[2]), "then by address");
        assert!(kept.contains(&pool[3]), "the floor keeps the fourth");
        let small: Vec<String> = pool[..5].to_vec();
        assert_eq!(leave_out_missing(&ov, h, small.clone()), small, "a pool of five is never cut");
        assert_eq!(misses_now(&ov, &pool[0], e + 1), 3, "misses fade one per epoch");
        assert_eq!(misses_now(&ov, &pool[1], e + 1), 2);
        let back = leave_out_missing(&ov, epoch_start(e + 1), pool.clone());
        assert_eq!(back.len(), 8, "the next epoch only the worst is still out");
        for _ in 0..20 {
            count_turns(&mut ov, e, &[pool[5].clone()], &pool[8], true);
            ov.commit_memory();
        }
        assert_eq!(misses_now(&ov, &pool[5], e), MISS_CAP_V2, "a long silence is capped so the node can come back");
        assert_eq!(misses_now(&ov, &pool[5], e + MISS_CAP_V2 as u64), 0);
        count_turns(&mut ov, e, &[], &pool[0], true);
        ov.commit_memory();
        assert_eq!(misses_now(&ov, &pool[0], e), 0, "making a block clears the count");
        assert!(!miss_rule_v2_active(crate::net::at(u64::MAX - 1, 1_300)));
        assert_eq!(miss_rule_v2_active(1_301), cfg!(feature = "mainnet"), "mainnet only");
    }

    fn weighted_network(weights: &[u64]) -> (Ov<'static>, Vec<String>, u64) {
        crate::genesis::leave_out_founders_for_tests();
        let e = epoch_of(DRAW_V3_FROM_HEIGHT) + 1;
        let mut ov = Ov::memory();
        let members: Vec<String> = (0..weights.len()).map(|i| format!("egot1w{i}")).collect();
        let all: Vec<usize> = (0..weights.len()).collect();
        seed_rota_for_tests(&mut ov, e, &members, &all);
        for (m, w) in members.iter().zip(weights) {
            seed_weight_for_tests(&mut ov, m, *w);
        }
        ov.commit_memory();
        (ov, members, e * EPOCH + 1)
    }

    fn simulate(ov: &mut Ov, members: &[String], first: u64, blocks: u64) -> Vec<u64> {
        let mut counts = vec![0u64; members.len()];
        let mut recent: Vec<String> = Vec::new();
        for h in first..first + blocks {
            let group = committee(ov, h, 0);
            assert_eq!(group, committee(ov, h, 0), "every node draws the same group");
            assert_eq!(group.len(), BLOCK_COMMITTEE.min(members.len()));
            let mut unique = group.clone();
            unique.sort();
            unique.dedup();
            assert_eq!(unique.len(), group.len(), "a group holds distinct nodes");
            let proposer = proposer_of(&group, h, 0).unwrap().clone();
            assert!(!recent.contains(&proposer), "a node that just made a block waits its turn (h={h}, {proposer}, recent {recent:?})");
            counts[members.iter().position(|m| *m == proposer).unwrap()] += 1;
            recent.insert(0, proposer.clone());
            recent.truncate(maker_cooldown(members.len()));
            record_maker(ov, h, &proposer);
            ov.commit_memory();
        }
        counts
    }

    #[test]
    fn the_best_drs_makes_the_most_blocks_but_everyone_ready_gets_a_turn() {
        let (mut ov, members, first) = weighted_network(&[1_000, 10, 10, 10, 10, 10]);
        let counts = simulate(&mut ov, &members, first, 90);
        assert!(counts[1..].iter().all(|c| counts[0] > *c), "the highest DRS makes the most blocks: {counts:?}");
        assert!(counts.iter().all(|c| *c >= 3), "every ready node makes blocks: {counts:?}");
        assert!(counts[0] <= 90 / (maker_cooldown(6) as u64 + 1) + 1, "the cooldown stops one node from taking every block: {counts:?}");
        assert_eq!(last_makers(&ov).len(), LAST_MAKERS_KEEP);
    }

    #[test]
    fn equal_drs_shares_the_blocks_evenly_and_a_redraw_changes_the_group() {
        let (mut ov, members, first) = weighted_network(&[50, 50, 50, 50, 50, 50]);
        let counts = simulate(&mut ov, &members, first, 99);
        assert!(counts.iter().all(|c| *c >= 10), "equal scores share evenly: {counts:?}");
        let h = first + 50;
        let a0 = committee(&ov, h, 0);
        let a1 = committee(&ov, h, 1);
        assert_ne!(a0, a1, "a stalled attempt draws a different group");
        assert_eq!(proposer_of(&a0, h, 1), Some(&a0[(h as usize + 1) % 4]), "the next round hands the block to the next drawn node");
        let mut before = Ov::memory();
        record_maker(&mut before, DRAW_V3_FROM_HEIGHT - 1, "egot1x");
        before.commit_memory();
        assert!(last_makers(&before).is_empty(), "nothing is recorded before the rule starts");
    }

    #[test]
    fn a_replacement_committee_is_drawn_the_same_everywhere_from_nodes_that_made_blocks_lately() {
        let (mut ov, members, first) = weighted_network(&[50, 50, 50, 50, 50, 50, 50, 50]);
        let h = first + 20;
        for i in 0..LAST_MAKERS_KEEP {
            record_maker(&mut ov, h - 1, &members[i % 5]);
        }
        ov.commit_memory();
        let c1 = skip_committee(&ov, h, 1);
        assert_eq!(c1, skip_committee(&ov, h, 1), "every node draws the same replacement");
        assert_eq!(c1.len(), BLOCK_COMMITTEE);
        assert!(c1.iter().all(|a| members[..5].contains(a)), "only nodes that made blocks lately are drawn: {c1:?}");
        assert!((2..8).any(|a| skip_committee(&ov, h, a) != c1), "later attempts draw other groups");

        let (quiet, members, first) = weighted_network(&[50, 50, 50, 50, 50, 50]);
        let c = skip_committee(&quiet, first + 1, 1);
        assert_eq!(c.len(), BLOCK_COMMITTEE, "with no recent makers the whole pool is drawn from");
        assert!(c.iter().all(|a| members.contains(a)));
    }

    #[cfg(not(feature = "mainnet"))]
    #[test]
    fn short_epochs_follow_the_last_long_one_without_a_gap() {
        let s = SHORT_EPOCH_FROM_HEIGHT;
        let e0 = epoch_of(s);
        assert_eq!(epoch_of(s - 1), e0 - 1);
        assert_eq!(epoch_start(e0 - 1), s - EPOCH);
        assert_eq!((epoch_start(e0), epoch_start(e0 + 1), epoch_start(e0 + 2)), (s, s + SHORT_EPOCH, s + 2 * SHORT_EPOCH));
        assert_eq!((epoch_of(s + SHORT_EPOCH - 1), epoch_of(s + SHORT_EPOCH)), (e0, e0 + 1));
        for h in 33_000..s {
            let e = (h - 1) / EPOCH;
            assert_eq!(epoch_of(h), e, "before the switch nothing moves (h={h})");
            assert_eq!(epoch_offset(h), h - e * EPOCH);
            assert_eq!(ready_open(h), h - e * EPOCH <= READY_DEADLINE);
            assert_eq!(ends_epoch(h), h % EPOCH == 0);
            assert_eq!(epoch_start(e), e * EPOCH + 1);
        }
        for h in s - 3 * EPOCH..s + 10 * SHORT_EPOCH {
            let e = epoch_of(h);
            assert!(epoch_start(e) <= h && h < epoch_start(e + 1), "h={h} sits inside its epoch");
            assert!((1..=epoch_start(e + 1) - epoch_start(e)).contains(&epoch_offset(h)));
            assert_eq!(ends_epoch(h), h + 1 == epoch_start(e + 1));
        }
        assert!(ends_epoch(s - 1) && ends_epoch(s + SHORT_EPOCH - 1) && !ends_epoch(s));
        assert_eq!(tm_ready_epoch_at(s - EPOCH + READY_DEADLINE - 1), Some(e0), "the last long epoch keeps its long window");
        assert_eq!(tm_ready_epoch_at(s - EPOCH + READY_DEADLINE), None);
        assert_eq!(tm_ready_epoch_at(s), Some(e0 + 1));
        assert_eq!(tm_ready_epoch_at(s + SHORT_READY_DEADLINE - 1), Some(e0 + 1));
        assert_eq!(tm_ready_epoch_at(s + SHORT_READY_DEADLINE), None, "a short epoch closes readiness two blocks before it ends");
        assert_eq!(tm_ready_epoch_at(s + SHORT_EPOCH), Some(e0 + 2));
        assert_eq!(ready_version(e0 + 5), ready_version(e0 - 1), "no rule change hides in the new numbering");
    }

    #[test]
    fn every_short_epoch_has_its_rota_drawn_two_epochs_ahead() {
        let (mut ov, _) = network(6);
        let s = SHORT_EPOCH_FROM_HEIGHT;
        let e0 = epoch_of(s);
        let apply = |ov: &mut Ov, h: u64| {
            let _ = apply_block(ov, &block(h, 1_900_000_000 + h as i64), &[], 0, &format!("seed{h}"));
            ov.commit_memory();
        };
        apply(&mut ov, s - EPOCH - 1);
        assert!(load_rota(&ov, e0).is_some(), "the old rule draws the first short epoch");
        apply(&mut ov, s - 1);
        assert!(load_rota(&ov, e0 + 1).is_some(), "and the one after it, from the last long epoch");
        for h in s..s + SHORT_EPOCH - 1 {
            apply(&mut ov, h);
        }
        assert!(load_rota(&ov, e0 + 2).is_none(), "nothing is drawn inside an epoch");
        apply(&mut ov, s + SHORT_EPOCH - 1);
        assert_eq!(load_rota(&ov, e0 + 2).map(|r| r.seed), Some(format!("seed{}", s + SHORT_EPOCH - 1)));
        apply(&mut ov, s + 2 * SHORT_EPOCH - 1);
        assert!(load_rota(&ov, e0 + 3).is_some());
        assert!(load_rota(&ov, e0 + 4).is_none());
    }

    #[test]
    fn committees_widen_to_eight_only_for_a_big_pool_after_the_switch() {
        let s = WIDE_COMMITTEE_FROM_HEIGHT;
        assert_eq!(committee_size(s - 1, 100), BLOCK_COMMITTEE);
        assert_eq!(committee_size(s, WIDE_POOL_MIN - 1), BLOCK_COMMITTEE, "a small network keeps committees of four");
        assert_eq!(committee_size(s, WIDE_POOL_MIN), WIDE_COMMITTEE);
        assert_eq!(committee_size(s, 3), 3, "three nodes still make blocks");
        assert_eq!(crate::chain_db::quorum_of(WIDE_COMMITTEE), 6);
        assert_eq!(crate::chain_db::skip_threshold_of(WIDE_COMMITTEE), 3, "three give-ups move a wide committee on");

        let e = epoch_of(s + 3 * SHORT_EPOCH);
        let h = epoch_start(e) + 1;
        let mut ov = Ov::memory();
        let members: Vec<String> = (0..20).map(|i| format!("egot1wide{i:02}")).collect();
        seed_rota_for_tests(&mut ov, e, &members, &(0..20).collect::<Vec<_>>());
        for m in &members {
            seed_weight_for_tests(&mut ov, m, 50);
        }
        ov.commit_memory();
        let c = committee(&ov, h, 0);
        let mut unique = c.clone();
        unique.sort();
        unique.dedup();
        assert_eq!((c.len(), unique.len()), (WIDE_COMMITTEE, WIDE_COMMITTEE));
        for i in 0..40 {
            record_maker(&mut ov, h, &members[i % 20]);
        }
        ov.commit_memory();
        assert_eq!(last_makers(&ov).len(), WIDE_LAST_MAKERS_KEEP);
        assert_eq!(skip_committee(&ov, h, 1).len(), WIDE_COMMITTEE, "replacements are drawn from the last 32 makers");

        let mut small = Ov::memory();
        seed_rota_for_tests(&mut small, e, &members[..10], &(0..10).collect::<Vec<_>>());
        small.commit_memory();
        assert_eq!(committee(&small, h, 0).len(), BLOCK_COMMITTEE);
    }

    fn stuck_pool_network() -> (Ov<'static>, Vec<String>, Vec<String>, u64) {
        stuck_pool_network_with(10)
    }

    fn stuck_pool_network_with(outside: usize) -> (Ov<'static>, Vec<String>, Vec<String>, u64) {
        widen_network(WIDEN_FROM_HEIGHT, &["egot1pooldead", "egot1poolm", "egot1poolp"], outside)
    }

    fn widen_network(h: u64, pool: &[&str], outside: usize) -> (Ov<'static>, Vec<String>, Vec<String>, u64) {
        let e = epoch_of(h);
        let pool: Vec<String> = pool.iter().map(|s| s.to_string()).collect();
        let others: Vec<String> = (0..outside).map(|i| format!("egot1outside{i}")).collect();
        let mut members = pool.clone();
        members.extend(others.iter().cloned());
        members.push("egot1nokey".into());
        let mut ov = Ov::memory();
        ov.put(rota_key(e), serde_json::to_vec(&Rota { seed: "s".into(), members: members.clone() }).unwrap());
        let mut bits = Vec::new();
        for i in 0..pool.len() {
            set_bit(&mut bits, i);
        }
        ov.put(tm_ready_key(e), bits);
        for m in &members {
            seed_weight_for_tests(&mut ov, m, 50);
            if m != "egot1nokey" {
                ov.put(crate::chain_db::val_dil_key(m), vec![1u8; 8]);
            }
        }
        ov.commit_memory();
        (ov, pool, others, h)
    }

    fn live_seats_network(h: u64) -> (Ov<'static>, Vec<String>, Vec<String>, Vec<String>) {
        let (mut ov, pool, others, _) = widen_network(h, &["egot1pooldead", "egot1poolm", "egot1poolp"], 6);
        let recent: Vec<String> = others[..2].to_vec();
        let gone: Vec<String> = others[2..].to_vec();
        let makers: Vec<String> = pool.iter().chain(recent.iter()).cloned().collect();
        ov.put(KEY_LAST_MAKERS.to_vec(), serde_json::to_vec(&makers).unwrap());
        ov.commit_memory();
        (ov, pool, recent, gone)
    }

    #[test]
    fn extra_seats_and_fresh_committees_go_only_to_nodes_seen_lately() {
        let h = LIVE_SEATS_FROM_HEIGHT;
        let (ov, pool, recent, gone) = live_seats_network(h);
        for attempt in WIDEN_FROM_ATTEMPT..WIDEN_FROM_ATTEMPT + 60 {
            let c = skip_committee(&ov, h, attempt);
            assert!(c.iter().all(|a| !gone.contains(a)), "attempt {attempt} drew a node not seen lately: {c:?}");
            assert!(c.len() >= MIN_COMMITTEE);
        }
        let seats: BTreeSet<String> = (WIDEN_FROM_ATTEMPT..WIDEN_FROM_ATTEMPT + 60)
            .flat_map(|a| skip_committee(&ov, h, a))
            .filter(|a| !pool.contains(a))
            .collect();
        assert_eq!(seats, recent.iter().cloned().collect::<BTreeSet<_>>(), "the seats outside the pool rotate among the recent nodes");
    }

    #[cfg(not(feature = "mainnet"))]
    #[test]
    fn before_the_switch_any_registered_node_can_take_a_seat() {
        let h = LIVE_SEATS_FROM_HEIGHT - 1;
        let (ov, _, _, gone) = live_seats_network(h);
        let drawn: BTreeSet<String> = (WIDEN_FROM_ATTEMPT..WIDEN_FROM_ATTEMPT + 80).flat_map(|a| skip_committee(&ov, h, a)).collect();
        assert!(gone.iter().any(|g| drawn.contains(g)), "the old draw is unchanged below the switch");
    }

    #[test]
    fn with_nobody_seen_lately_the_old_draw_stays() {
        let h = LIVE_SEATS_FROM_HEIGHT;
        let (ov, pool, others, _) = widen_network(h, &["egot1pooldead", "egot1poolm", "egot1poolp"], 6);
        let out = outsiders(&ov, h, &pool);
        assert_eq!(out.len(), others.len(), "no node outside the pool was seen lately, so nothing is filtered");
    }

    fn proven_network(outside_makers: &[&str], ready_earlier: &[&str]) -> (Ov<'static>, Vec<String>, u64) {
        let h = 296_342;
        let e = epoch_of(h);
        let pool: Vec<String> = ["egot1me", "egot1zskw", "egot1mxa"].iter().map(|s| s.to_string()).collect();
        let mut members = pool.clone();
        members.extend(outside_makers.iter().map(|s| s.to_string()));
        members.extend(ready_earlier.iter().map(|s| s.to_string()));
        let mut ov = Ov::memory();
        ov.put(rota_key(e), serde_json::to_vec(&Rota { seed: "s".into(), members: members.clone() }).unwrap());
        ov.put(rota_key(e - 1), serde_json::to_vec(&Rota { seed: "s0".into(), members: members.clone() }).unwrap());
        let mut now = Vec::new();
        for i in 0..pool.len() {
            set_bit(&mut now, i);
        }
        ov.put(tm_ready_key(e), now);
        let mut before = Vec::new();
        for i in 0..members.len() {
            set_bit(&mut before, i);
        }
        ov.put(tm_ready_key(e - 1), before);
        for m in &members {
            seed_weight_for_tests(&mut ov, m, 50);
            ov.put(crate::chain_db::val_dil_key(m), vec![1u8; 8]);
        }
        let mut makers: Vec<String> = Vec::new();
        for _ in 0..8 {
            makers.extend(pool.iter().cloned());
            makers.extend(outside_makers.iter().map(|s| s.to_string()));
        }
        makers.truncate(WIDE_LAST_MAKERS_KEEP);
        ov.put(KEY_LAST_MAKERS.to_vec(), serde_json::to_vec(&makers).unwrap());
        ov.commit_memory();
        (ov, pool, h)
    }

    fn fresh_attempts(h: u64) -> std::ops::Range<u32> {
        let first = WIDEN_FROM_ATTEMPT + anchored_attempts(h);
        first..first + 120
    }

    #[test]
    fn fresh_committees_leave_out_ready_nodes_that_never_make_blocks() {
        let silent = ["egot1q346", "egot1a8x4", "egot1mac"];
        let (ov, pool, h) = proven_network(&[], &silent);
        let mut old_drew_silent = false;
        let mut wide_drew_silent = false;
        for attempt in fresh_attempts(h) {
            let old = skip_committee_at(&ov, h, attempt, false);
            old_drew_silent |= old.iter().any(|a| silent.contains(&a.as_str()));
            let c = skip_committee_at(&ov, h, attempt, true);
            assert_eq!(c.len(), MIN_COMMITTEE);
            assert_eq!(c, skip_committee_at(&ov, h, attempt, true), "every node draws the same committee");
            if wide_fresh_attempt(h, attempt) {
                wide_drew_silent |= c.iter().any(|a| silent.contains(&a.as_str()));
            } else {
                let mut sorted = c.clone();
                sorted.sort();
                let mut p = pool.clone();
                p.sort();
                assert_eq!(sorted, p, "attempt {attempt} draws only the nodes that made blocks lately");
            }
        }
        assert!(old_drew_silent, "the old draw keeps seating nodes that never vote");
        assert!(wide_drew_silent, "every few attempts the draw still reaches everyone, so newcomers and a dead maker cannot wedge it");
    }

    #[test]
    fn the_seat_outside_the_pool_goes_to_a_recent_maker() {
        let (ov, pool, h) = proven_network(&["egot1maker4"], &["egot1q346", "egot1a8x4"]);
        for attempt in WIDEN_FROM_ATTEMPT..WIDEN_FROM_ATTEMPT + anchored_attempts(h) {
            let c = skip_committee_at(&ov, h, attempt, true);
            let extra: Vec<&String> = c.iter().filter(|a| !pool.contains(a)).collect();
            assert!(extra.iter().all(|a| a.as_str() == "egot1maker4"), "attempt {attempt} seated {extra:?}");
        }
        let seen: BTreeSet<String> = (WIDEN_FROM_ATTEMPT..WIDEN_FROM_ATTEMPT + anchored_attempts(h))
            .flat_map(|a| skip_committee_at(&ov, h, a, false))
            .filter(|a| !pool.contains(a))
            .collect();
        assert!(seen.len() > 1, "before the rule the seat went to any node seen lately: {seen:?}");
    }

    #[test]
    fn a_dead_recent_maker_cannot_stop_the_chain() {
        let silent = ["egot1q346", "egot1a8x4"];
        let alive_outside = ["egot1new1", "egot1new2", "egot1new3"];
        let mut ready: Vec<&str> = silent.to_vec();
        ready.extend(alive_outside);
        let (ov, pool, h) = proven_network(&[], &ready);
        let answering: BTreeSet<String> = [pool[1].clone(), pool[2].clone()]
            .into_iter()
            .chain(alive_outside.iter().map(|s| s.to_string()))
            .collect();
        let mut finished_at = None;
        for attempt in 1..fresh_attempts(h).end {
            let c = skip_committee_at(&ov, h, attempt, true);
            let n = c.iter().filter(|a| answering.contains(*a)).count();
            if n >= crate::chain_db::quorum_of(c.len()) {
                finished_at = Some(attempt);
                break;
            }
            assert!(n >= crate::chain_db::skip_threshold_of(c.len()), "attempt {attempt} can be passed on: {c:?}");
        }
        assert!(finished_at.is_some(), "the draws that reach everyone find three that answer");
    }

    #[test]
    fn with_too_few_recent_makers_the_fresh_draw_reaches_everyone() {
        let (mut ov, _, h) = proven_network(&[], &["egot1q346", "egot1a8x4", "egot1mac"]);
        ov.put(KEY_LAST_MAKERS.to_vec(), serde_json::to_vec(&vec!["egot1me".to_string(), "egot1zskw".to_string()]).unwrap());
        ov.commit_memory();
        for attempt in fresh_attempts(h) {
            assert_eq!(skip_committee_at(&ov, h, attempt, true), skip_committee_at(&ov, h, attempt, false), "attempt {attempt}");
        }
    }

    #[test]
    fn one_fresh_attempt_in_four_reaches_everyone_and_the_rule_waits_for_its_height() {
        let h = 296_342;
        let wide = fresh_attempts(h).filter(|a| wide_fresh_attempt(h, *a)).count();
        assert_eq!(wide, 120 / PROVEN_WIDE_EVERY as usize);
        assert!(!proven_draw(PROVEN_DRAW_FROM_HEIGHT - 1) && proven_draw(PROVEN_DRAW_FROM_HEIGHT));
        assert_eq!(epoch_start(epoch_of(PROVEN_DRAW_FROM_HEIGHT)), PROVEN_DRAW_FROM_HEIGHT, "the rule starts on the first block of an epoch");
        assert_eq!(epoch_start(epoch_of(PROVEN_DRAW_FROM_HEIGHT) + 1), PROVEN_DRAW_READY_FROM_HEIGHT);
        assert!(RULE_CHANGES.contains(&PROVEN_DRAW_READY_FROM_HEIGHT), "outdated nodes are not counted ready once it starts");
    }

    #[test]
    fn extra_seats_keep_a_minority_of_dead_members_passable() {
        assert_eq!(extra_seats(3), 1);
        assert_eq!(extra_seats(4), 1);
        assert_eq!(extra_seats(5), 2);
        assert_eq!(extra_seats(8), 2);
        for c in 3..=16usize {
            let n = c + extra_seats(c);
            let dead = (c - 1) / 2;
            let q = crate::chain_db::quorum_of(n);
            let t = crate::chain_db::skip_threshold_of(n);
            assert!(t <= c - dead, "with {dead} of {c} away the rest can still pass a widened committee on");
            assert!(q <= n - dead, "with {dead} of {c} away a widened committee can still finish once its new seats answer");
        }
    }

    #[cfg(not(feature = "mainnet"))]
    #[test]
    fn a_stuck_three_node_pool_hands_the_block_to_nodes_outside_it() {
        let (ov, pool, others, h) = stuck_pool_network();
        assert_eq!(draw_pool(&ov, h), pool);
        let mut c1 = skip_committee(&ov, h, 1);
        c1.sort();
        let mut sorted_pool = pool.clone();
        sorted_pool.sort();
        assert_eq!(c1, sorted_pool, "the first redraw still comes from the pool");

        let mut outside_seen = BTreeSet::new();
        for attempt in WIDEN_FROM_ATTEMPT..WIDEN_FROM_ATTEMPT + WIDEN_ANCHORED_ATTEMPTS {
            let c = skip_committee(&ov, h, attempt);
            assert_eq!(c, skip_committee(&ov, h, attempt), "every node draws the same widened committee");
            assert_eq!(c.len(), pool.len() + 1);
            assert!(pool.iter().all(|p| c.contains(p)), "the nodes still answering keep their seats");
            let extra: Vec<&String> = c.iter().filter(|a| !pool.contains(a)).collect();
            assert_eq!(extra.len(), 1);
            assert!(others.contains(extra[0]), "the new seat goes to a node that can sign: {extra:?}");
            outside_seen.insert(extra[0].clone());
        }
        assert!(outside_seen.len() >= others.len() / 2, "attempts keep drawing other outside nodes: {outside_seen:?}");

        let mut fresh_without_dead = false;
        for attempt in WIDEN_FROM_ATTEMPT + WIDEN_ANCHORED_ATTEMPTS..WIDEN_FROM_ATTEMPT + WIDEN_ANCHORED_ATTEMPTS + 40 {
            let c = skip_committee(&ov, h, attempt);
            assert_eq!(c.len(), MIN_COMMITTEE);
            assert!(!c.iter().any(|a| a == "egot1nokey"));
            fresh_without_dead |= !c.contains(&pool[0]) && c.iter().any(|a| others.contains(a));
        }
        assert!(fresh_without_dead, "after the anchored attempts whole new committees are drawn");

        let before = WIDEN_FROM_HEIGHT - 1;
        assert!(!widened(before, 5) && !widened(h, 1) && widened(h, 2));
    }

    #[test]
    fn with_one_pool_member_gone_every_widened_committee_can_be_passed_on_until_one_finishes() {
        let (ov, pool, others, h) = stuck_pool_network();
        let live: BTreeSet<String> = [pool[1].clone(), pool[2].clone(), others[3].clone(), others[7].clone()].into_iter().collect();
        let mut finished_at = None;
        for attempt in WIDEN_FROM_ATTEMPT..WIDEN_FROM_ATTEMPT + WIDEN_ANCHORED_ATTEMPTS {
            let c = skip_committee(&ov, h, attempt);
            let present = c.iter().filter(|a| live.contains(*a)).count();
            assert!(present >= crate::chain_db::skip_threshold_of(c.len()), "attempt {attempt} can be passed on: {c:?}");
            if present >= crate::chain_db::quorum_of(c.len()) {
                finished_at = Some(attempt);
                break;
            }
        }
        assert!(finished_at.is_some(), "an outside node that answers finishes the block");
    }

    #[cfg(not(feature = "mainnet"))]
    #[test]
    fn two_of_three_pool_members_unable_still_end_in_a_committee_of_three_that_answer() {
        let (ov, pool, others, h) = stuck_pool_network_with(2);
        let able: BTreeSet<String> = [pool[1].clone(), others[0].clone(), others[1].clone()].into_iter().collect();
        let mut finished_at = None;
        for attempt in 1..WIDEN_FROM_ATTEMPT + WIDEN_ANCHORED_ATTEMPTS + 200 {
            let c = skip_committee(&ov, h, attempt);
            let answering = c.iter().filter(|a| able.contains(*a)).count();
            if answering >= crate::chain_db::quorum_of(c.len()) {
                finished_at = Some(attempt);
                break;
            }
            assert!(answering >= crate::chain_db::skip_threshold_of(c.len()), "attempt {attempt} can be passed on: {c:?}");
        }
        let at = finished_at.expect("three answering nodes make the block without the two that stopped");
        assert!(at >= WIDEN_FROM_ATTEMPT + WIDEN_ANCHORED_ATTEMPTS, "only whole new committees can leave both out (finished at {at})");
    }

    #[cfg(not(feature = "mainnet"))]
    #[test]
    fn from_the_second_rule_four_seat_committees_get_no_outside_seat_and_fresh_ones_come_sooner() {
        let v1 = WIDEN_V2_FROM_HEIGHT - 1;
        let v2 = WIDEN_V2_FROM_HEIGHT;
        assert_eq!((extra_seats_at(v1, 4), extra_seats_at(v2, 4)), (1, 0), "a seat added to four only makes finishing harder");
        assert_eq!((extra_seats_at(v2, 3), extra_seats_at(v2, 5), extra_seats_at(v2, 8)), (1, 2, 2));
        assert_eq!((anchored_attempts(v1), anchored_attempts(v2)), (WIDEN_ANCHORED_ATTEMPTS, WIDEN_V2_ANCHORED_ATTEMPTS));
        assert!(WIDEN_V2_FROM_HEIGHT > WIDEN_FROM_HEIGHT);

        let (ov, pool, others, h) = widen_network(v2, &["egot1me", "egot1tc5p", "egot1tzz8", "egot1a8x4"], 1);
        let base = skip_committee(&ov, h, 1);
        for attempt in WIDEN_FROM_ATTEMPT..WIDEN_FROM_ATTEMPT + WIDEN_V2_ANCHORED_ATTEMPTS {
            let mut c = skip_committee(&ov, h, attempt);
            c.sort();
            let mut p = pool.clone();
            p.sort();
            assert_eq!(c, p, "a pool of four redraws itself without an outside seat");
        }
        assert_eq!(base.len(), 4);
        let able: BTreeSet<String> = ["egot1me".to_string(), "egot1tc5p".to_string(), others[0].clone()].into_iter().collect();
        let mut finished_at = None;
        for attempt in 1..WIDEN_FROM_ATTEMPT + WIDEN_V2_ANCHORED_ATTEMPTS + 200 {
            let c = skip_committee(&ov, h, attempt);
            let answering = c.iter().filter(|a| able.contains(*a)).count();
            if answering >= crate::chain_db::quorum_of(c.len()) {
                finished_at = Some(attempt);
                break;
            }
            assert!(answering >= crate::chain_db::skip_threshold_of(c.len()), "attempt {attempt} can be passed on: {c:?}");
        }
        let at = finished_at.expect("the three that answer make the block");
        assert!(at < WIDEN_FROM_ATTEMPT + WIDEN_V2_ANCHORED_ATTEMPTS + 60, "fresh committees start after eight anchored attempts (finished at {at})");
    }

    #[test]
    fn a_short_epoch_with_too_few_ready_keeps_the_nodes_ready_one_epoch_before() {
        let mut ov = Ov::memory();
        let e0 = epoch_of(SHORT_EPOCH_FROM_HEIGHT);
        let names = |r: std::ops::Range<usize>| -> Vec<String> { r.map(|i| format!("egot1carry{i}")).collect() };
        let seat = |ov: &mut Ov, e: u64, members: &[String], ready: &[usize]| {
            ov.put(rota_key(e), serde_json::to_vec(&Rota { seed: "s".into(), members: members.to_vec() }).unwrap());
            let mut bits = Vec::new();
            for i in ready {
                set_bit(&mut bits, *i);
            }
            ov.put(tm_ready_key(e), bits);
        };
        seat(&mut ov, e0, &names(0..5), &[0, 1]);
        seat(&mut ov, e0 + 1, &names(0..5), &[0, 1, 2, 3]);
        seat(&mut ov, e0 + 2, &names(0..6), &[5]);
        seat(&mut ov, e0 + 3, &names(0..6), &[1, 2, 5]);
        ov.commit_memory();
        assert_eq!(tm_ready_members(&ov, epoch_start(e0)).len(), 2, "the first short epoch keeps the old rule");
        assert_eq!(tm_ready_members(&ov, epoch_start(e0 + 1)), names(0..4));
        let carried = tm_ready_members(&ov, epoch_start(e0 + 2));
        assert_eq!(carried, vec!["egot1carry5", "egot1carry0", "egot1carry1", "egot1carry2", "egot1carry3"]);
        assert!(tendermint_active(&ov, epoch_start(e0 + 2)), "one thin epoch does not drop back to the old engine");
        assert_eq!(tm_ready_members(&ov, epoch_start(e0 + 3)), vec!["egot1carry1", "egot1carry2", "egot1carry5"], "with three ready, only they are drawn");
    }

    #[cfg(not(feature = "mainnet"))]
    #[test]
    fn from_the_carry_rule_thin_epochs_reach_back_until_three_have_been_ready() {
        let mut ov = Ov::memory();
        let e = epoch_of(TM_CARRY_FROM_HEIGHT);
        let names: Vec<String> = (0..5).map(|i| format!("egot1thin{i}")).collect();
        let seat = |ov: &mut Ov, e: u64, ready: &[usize]| {
            ov.put(rota_key(e), serde_json::to_vec(&Rota { seed: "s".into(), members: names.clone() }).unwrap());
            let mut bits = Vec::new();
            for i in ready {
                set_bit(&mut bits, *i);
            }
            ov.put(tm_ready_key(e), bits);
        };
        seat(&mut ov, e, &[0, 1]);
        seat(&mut ov, e - 1, &[0, 1]);
        seat(&mut ov, e - 2, &[]);
        seat(&mut ov, e - 3, &[0, 2, 3]);
        seat(&mut ov, e - 4, &[4]);
        ov.commit_memory();
        let h = epoch_start(e).max(TM_CARRY_FROM_HEIGHT);
        assert_eq!(tm_ready_members(&ov, h), vec!["egot1thin0", "egot1thin1", "egot1thin2", "egot1thin3"], "it stops at the first epoch that makes three");
        assert!(tendermint_active(&ov, h), "two thin epochs in a row no longer drop back to the old engine");
        assert_eq!(tm_ready_members(&ov, TM_CARRY_FROM_HEIGHT - 1).len(), 2, "before the rule only one epoch back counts");

        let mut empty = Ov::memory();
        empty.put(rota_key(e), serde_json::to_vec(&Rota { seed: "s".into(), members: names.clone() }).unwrap());
        empty.commit_memory();
        assert!(tm_ready_members(&empty, h).is_empty(), "nothing ready anywhere stays nothing");
    }

    #[test]
    fn the_split_pays_each_half_by_its_own_weights_and_leaves_nothing_idle() {
        assert_eq!(split_pay(1000, 10, 40, 0, 2000), 125, "a node without storage shares the uptime half");
        assert_eq!(split_pay(1000, 10, 40, 500, 2000), 250, "a storage node earns from both halves");
        assert_eq!(split_pay(1000, 10, 40, 0, 0), 250, "with no storage anywhere the whole budget goes by uptime");
        assert_eq!(split_pay(1000, 0, 0, 500, 2000), 250, "with no uptime weight anywhere the whole budget goes by storage");
        assert_eq!(split_pay(1000, 0, 0, 0, 0), 0);
    }

    #[test]
    fn the_daily_pool_is_split_between_uptime_and_storage_from_the_activation() {
        let (mut ov, addrs) = network(4);
        let t0 = 1_900_000_000i64;
        for a in &addrs[2..] {
            let mut rec = load_rec(&ov, a).unwrap();
            rec.storage_bytes = 100 * GB;
            rec.storage_until = t0 + 400 * 86_400;
            save_rec(&mut ov, a, &rec);
        }
        ov.commit_memory();
        let all: Vec<u64> = (0..4).collect();
        let step = CHECKIN_INTERVAL_SECS;
        let budget = |ts: i64| node_reward_per_day_at(ts) as u128 * CHECKIN_INTERVAL_SECS as u128 / 86_400;
        let pay_of = |paid: &[(String, u64)], a: &str| paid.iter().find(|(x, _)| x == a).map(|(_, p)| *p as u128).unwrap_or(0);
        run(&mut ov, SPLIT_FROM_HEIGHT - 2 * EPOCH, t0, &all);
        let before = run(&mut ov, SPLIT_FROM_HEIGHT - EPOCH, t0 + step, &all);
        let b0 = budget(t0 + step);
        assert!(pay_of(&before, &addrs[0]) * 50 < b0, "before the split a node without storage gets under 2%: {} of {b0}", pay_of(&before, &addrs[0]));
        run(&mut ov, SPLIT_FROM_HEIGHT, t0 + 2 * step, &all);
        let after = run(&mut ov, SPLIT_FROM_HEIGHT + EPOCH, t0 + 3 * step, &all);
        let b = budget(t0 + 3 * step);
        for a in &addrs[..2] {
            let p = pay_of(&after, a);
            assert!(p + 8 >= b / 8 && p <= b / 8 + 8, "a node without storage gets an eighth: {p} vs {}", b / 8);
        }
        for a in &addrs[2..] {
            let p = pay_of(&after, a);
            assert!(p + 8 >= b * 3 / 8 && p <= b * 3 / 8 + 8, "a storage node gets three eighths: {p} vs {}", b * 3 / 8);
        }
        let total: u128 = after.iter().map(|(_, p)| *p as u128).sum();
        assert!(total <= b && total + 16 >= b, "the whole budget is paid out: {total} vs {b}");
    }

    #[cfg(not(feature = "mainnet"))]
    #[test]
    fn readiness_is_signed_for_the_rules_the_node_runs() {
        assert_eq!(ready_message(READY_V2_EPOCH - 1, "s"), b"ego/ready/v1:327:s".to_vec());
        assert_eq!(ready_message(READY_V2_EPOCH, "s"), b"ego/ready/v2:328:s".to_vec());
        assert_eq!(ready_version(READY_V2_EPOCH - 1), 1);
        assert_eq!(ready_version(READY_V2_EPOCH), 2);
        let v329 = ready_version(READY_V3_EPOCH);
        assert!(v329 >= 4, "every rule change before epoch 329 raises the version: {v329}");
        assert_eq!(ready_message(READY_V3_EPOCH, "s"), format!("ego/ready/v{v329}:329:s").into_bytes());
        let after_split = epoch_of(SPLIT_FROM_HEIGHT) + 1;
        assert!(ready_version(after_split) > ready_version(epoch_of(SPLIT_FROM_HEIGHT.saturating_sub(EPOCH))), "the pool split raises the version for the epoch after it");
        let sk3 = crate::bls_agg::derive_bls_key(&[8u8; 32]);
        for v in 1..v329 {
            let sig = crate::bls_agg::sign_shared(&sk3, format!("ego/ready/v{v}:329:s").as_bytes());
            assert!(!crate::bls_agg::verify_shared(&sig, &crate::bls_agg::bls_pubkey(&sk3), &ready_message(READY_V3_EPOCH, "s")), "a node without every rule change is not drawn from epoch 329");
        }
        let sk = crate::bls_agg::derive_bls_key(&[9u8; 32]);
        let pk = crate::bls_agg::bls_pubkey(&sk);
        let old = crate::bls_agg::sign_shared(&sk, b"ego/ready/v1:328:s");
        assert!(!crate::bls_agg::verify_shared(&old, &pk, &ready_message(READY_V2_EPOCH, "s")), "a node still on the old rules is not counted ready");
    }

    #[test]
    #[ignore]
    fn cost_per_block_at_scale() {
        let n = 100_000usize;
        let t = std::time::Instant::now();
        let (mut ov, _) = network(n);
        eprintln!("setup {n} nodes: {:?}", t.elapsed());
        let t0 = 1_900_000_000i64;
        for k in 0..MIN_STREAK as u64 {
            for chunk in (0..n as u64).collect::<Vec<_>>().chunks(MAX_CHECKINS_PER_BLOCK) {
                run(&mut ov, CHECKIN_FROM_HEIGHT + k * EPOCH, t0 + k as i64 * CHECKIN_INTERVAL_SECS, chunk);
            }
        }
        let ids: Vec<u64> = (0..MAX_CHECKINS_PER_BLOCK as u64).collect();
        let h = CHECKIN_FROM_HEIGHT + MIN_STREAK as u64 * EPOCH;
        let t = std::time::Instant::now();
        run(&mut ov, h, t0 + MIN_STREAK as i64 * CHECKIN_INTERVAL_SECS, &ids);
        eprintln!("one block with {} check-ins: {:?}", ids.len(), t.elapsed());
        let period = period_of(h + EPOCH);
        let t = std::time::Instant::now();
        let rota = draw_rota(&ov, period, 900, "seed");
        eprintln!("rota of {} from {} nodes: {:?}", rota.len(), eligible_count(&ov, period), t.elapsed());
    }

    #[test]
    fn weight_needs_a_proven_key_a_streak_and_a_recent_checkin() {
        let mut rec = NodeRec { idx: 0, pop_key: "ab".into(), streak: MIN_STREAK, last_checkin: 1_000, ..NodeRec::default() };
        assert_eq!(weight_of(&rec, 1_000, true, 0), MIN_STREAK as u64);
        assert_eq!(weight_of(&rec, 1_000, false, 0), 0);
        assert_eq!(weight_of(&rec, 1_000 + STREAK_GAP_SECS + 1, true, 0), 0);
        rec.streak = 500;
        rec.storage_bytes = 3 * GB;
        rec.storage_until = 2_000;
        rec.coverage = 50;
        rec.coverage_at = 1_000;
        assert_eq!(weight_of(&rec, 1_500, true, 0), UPTIME_CAP + 30 + COVERAGE_CAP_WITNESSES * 2);
        assert_eq!(weight_of(&rec, 2_001, true, 0), UPTIME_CAP + COVERAGE_CAP_WITNESSES * 2);
        rec.pop_key.clear();
        assert_eq!(weight_of(&rec, 1_500, true, 0), 0);
    }
}


#[cfg(all(test, not(feature = "mainnet")))]
mod node_pay_v2_tests {
    use super::*;

    const KEY: &str = "aa";

    #[test]
    fn readiness_matches_what_the_chain_recorded_around_the_switch() {
        let h = NODE_PAY_V2_FROM_HEIGHT;
        let e = epoch_of(h);
        assert_eq!(h, 117_781);
        assert_eq!(epoch_start(e), h, "the switch is the first block of an epoch");
        assert_eq!(e, 4265);
        for old in 4255..=4265 {
            assert_eq!(ready_message(old, "s"), format!("ego/ready/v5:{old}:s").into_bytes(), "blocks up to 117,780 carry readiness signed the old way");
        }
        assert_eq!(epoch_start(e + 1), PAY_V2_READY_FROM_HEIGHT);
        assert_eq!(ready_message(e + 1, "s"), format!("ego/ready/v6:{}:s", e + 1).into_bytes(), "from the next epoch only updated nodes are ready");
        assert_eq!(ready_version(e + 500), 6);
    }

    #[test]
    fn nodes_that_started_at_different_blocks_agree_from_the_restart_block() {
        let h = NODE_PAY_V2_FROM_HEIGHT;
        let r = PAY_V2_RESTART_HEIGHT;
        assert!(r > h && r < PAY_V2_READY_FROM_HEIGHT, "the restart sits after the switch and before readiness changes");
        let t = CHECKIN_HALVING_START_TS + 40 * 86_400;
        let (mut on_time, addrs) = network(4);
        let (mut late, _) = network(4);
        run(&mut on_time, h, t, &[]);
        run(&mut on_time, h + 1, t + 6_700, &[0, 1, 2, 3]);
        run(&mut late, h + 1, t + 6_700, &[0, 1, 2, 3]);
        assert_eq!(rank_pay_since(&on_time), Some(t));
        assert_eq!(rank_pay_since(&late), Some(t + 6_700), "a node that took the switch block on an old version starts one block late");
        for b in h + 2..r {
            let at = t + 6_700 + (b - h - 1) as i64 * 60;
            run(&mut on_time, b, at, &[]);
            run(&mut late, b, at, &[]);
        }
        let at = t + 6_700 + (r - h - 1) as i64 * 60;
        run(&mut on_time, r, at, &[]);
        run(&mut late, r, at, &[]);
        assert_eq!(rank_pay_since(&on_time), Some(at));
        assert_eq!(rank_pay_since(&late), Some(at));
        let mut keys: Vec<Vec<u8>> = vec![
            KEY_PAY_SINCE.to_vec(),
            KEY_STAKE_ACC.to_vec(),
            KEY_RANK_NEXT.to_vec(),
            KEY_PAY_BASE_TOTAL.to_vec(),
            KEY_PAY_STORAGE_TOTAL.to_vec(),
        ];
        for a in &addrs {
            keys.extend([staker_key(a), rank_key(a), pay_base_key(a), pay_storage_key(a)]);
        }
        for k in &keys {
            assert_eq!(on_time.get(k), late.get(k), "{} matches after the restart block", String::from_utf8_lossy(k));
        }
        run(&mut on_time, r + 1, at + 600, &[0, 1, 2, 3]);
        run(&mut late, r + 1, at + 600, &[0, 1, 2, 3]);
        for k in &keys {
            assert_eq!(on_time.get(k), late.get(k), "{} still matches after the next check-ins", String::from_utf8_lossy(k));
        }
    }

    #[test]
    fn early_start_marks_are_cleared_at_the_switch_block() {
        let h = NODE_PAY_V2_FROM_HEIGHT;
        let t = CHECKIN_HALVING_START_TS + 30 * 86_400;
        let (mut clean, addrs) = network(4);
        let (mut early, _) = network(4);
        early.put(KEY_PAY_SINCE.to_vec(), u64_le((t - 900) as u64).to_vec());
        put_stake_acc(&mut early, 77, t - 900, 123_456);
        early.put(staker_key(&addrs[0]), vec![9u8; 40]);
        early.put(rank_key(&addrs[1]), u64_le(3).to_vec());
        early.put(KEY_RANK_NEXT.to_vec(), u64_le(4).to_vec());
        early.put(pay_base_key(&addrs[2]), vec![7u8; 16]);
        early.put(pay_storage_key(&addrs[2]), vec![7u8; 16]);
        early.put(KEY_PAY_BASE_TOTAL.to_vec(), vec![7u8; 16]);
        early.put(KEY_PAY_STORAGE_TOTAL.to_vec(), vec![7u8; 16]);
        early.commit_memory();
        run(&mut early, h - 1, t - 10, &[]);
        run(&mut clean, h - 1, t - 10, &[]);
        assert_eq!(rank_pay_since(&early), Some(t - 900), "nothing is touched before the switch block");
        run(&mut early, h, t, &[]);
        run(&mut clean, h, t, &[]);
        assert_eq!(rank_pay_since(&early), Some(t));
        assert_eq!(rank_pay_since(&clean), Some(t));
        let mut keys: Vec<Vec<u8>> = vec![
            KEY_PAY_SINCE.to_vec(),
            KEY_STAKE_ACC.to_vec(),
            KEY_RANK_NEXT.to_vec(),
            KEY_PAY_BASE_TOTAL.to_vec(),
            KEY_PAY_STORAGE_TOTAL.to_vec(),
        ];
        for a in &addrs {
            keys.extend([staker_key(a), rank_key(a), pay_base_key(a), pay_storage_key(a)]);
        }
        for k in &keys {
            assert_eq!(early.get(k), clean.get(k), "{} matches a node that never started early", String::from_utf8_lossy(k));
        }
        run(&mut early, h + 1, t + 10, &[]);
        run(&mut clean, h + 1, t + 10, &[]);
        for k in &keys {
            assert_eq!(early.get(k), clean.get(k), "{} still matches one block later", String::from_utf8_lossy(k));
        }
    }

    fn network(n: usize) -> (Ov<'static>, Vec<String>) {
        let mut ov = Ov::memory();
        let mut addrs = Vec::new();
        for i in 0..n {
            let addr = format!("egot1paynode{i:06}");
            let idx = node_count(&ov);
            ov.put(KEY_COUNT.to_vec(), u64_le(idx + 1).to_vec());
            ov.put(addr_key(idx), addr.as_bytes().to_vec());
            ov.put(crate::chain_db::val_dil_key(&addr), vec![1u8; 8]);
            save_rec(&mut ov, &addr, &NodeRec { idx, pop_key: KEY.into(), ..NodeRec::default() });
            addrs.push(addr);
        }
        ov.commit_memory();
        (ov, addrs)
    }

    fn run(ov: &mut Ov, height: u64, ts: i64, ids: &[u64]) -> Vec<(String, u64)> {
        let batch = CheckinBatch {
            groups: vec![SignedGroup { anchor: height / EPOCH * EPOCH, sig: "00".into(), members: encode_members(ids) }],
        };
        let tx = batch_tx(TX_CHECKIN_BATCH, height, 0, serde_json::to_string(&batch).unwrap());
        let b = LedgerBlock { height, timestamp: ts, miner: "egot1simminer".into(), ..LedgerBlock::default() };
        let out = apply_block(ov, &b, &[&tx], u64::MAX, "seed").credits;
        ov.commit_memory();
        out
    }

    #[test]
    fn node_pay_totals_forty_million_over_thirty_four_year_eras() {
        let start = CHECKIN_HALVING_START_TS;
        let h = NODE_PAY_V2_FROM_HEIGHT;
        let total: u128 = (0..40).map(|e| node_reward_per_day(h, start + e * CHECKIN_HALVING_SECS) as u128 * 1_461).sum();
        let egoc = total / 1_000_000;
        assert!((39_990_000..=40_000_000).contains(&egoc), "{egoc} EGOC over all eras");
        assert_eq!(node_reward_per_day(h, start + 30 * CHECKIN_HALVING_SECS), 0, "nothing is paid after 120 years");
        assert_eq!(node_reward_per_day(h - 1, start), NODE_REWARD_PER_DAY_UEGOC, "the old rate holds until the switch");
        assert_eq!(30 * CHECKIN_HALVING_SECS / 86_400 / 1_461 * 4, 120);
    }

    #[test]
    fn the_first_hundred_places_earn_ten_times_and_it_tapers_to_one() {
        assert_eq!(early_mult_milli(0), 10_000);
        assert_eq!(early_mult_milli(99), 10_000);
        assert_eq!(early_mult_milli(100), 7_000);
        assert!(early_mult_milli(999) >= 1_500 && early_mult_milli(999) < 1_510);
        assert_eq!(early_mult_milli(1_000), 1_500);
        assert!(early_mult_milli(9_999) <= 1_001);
        assert_eq!(early_mult_milli(10_000), 1_000);
        assert_eq!(early_mult_milli(5_000_000), 1_000);
        let mut last = u64::MAX;
        for r in (0..12_000).step_by(37) {
            let m = early_mult_milli(r);
            assert!(m <= last, "the bonus never grows with a later place");
            last = m;
        }
    }

    #[test]
    fn places_go_by_join_order_and_an_early_node_out_earns_a_late_one() {
        let (mut ov, addrs) = network(2);
        let h0 = NODE_PAY_V2_FROM_HEIGHT;
        let t0 = CHECKIN_HALVING_START_TS + 86_400;
        run(&mut ov, h0, t0, &[0]);
        assert_eq!(rank_pay_since(&ov), Some(t0), "the first block from the switch marks when it began");
        assert_eq!(rank_of(&ov, &addrs[0]), Some(0));
        assert_eq!(rank_of(&ov, &addrs[1]), None, "a node that has not checked in has no place yet");
        ov.put(KEY_RANK_NEXT.to_vec(), u64_le(5_000).to_vec());
        ov.commit_memory();
        let mut h = h0 + EPOCH;
        let mut ts = t0 + CHECKIN_INTERVAL_SECS;
        while ts < t0 + RANK_PAY_SETTLE_SECS + 2 * CHECKIN_INTERVAL_SECS {
            run(&mut ov, h, ts, &[0, 1]);
            h += EPOCH;
            ts += CHECKIN_INTERVAL_SECS;
        }
        assert_eq!(rank_of(&ov, &addrs[1]), Some(5_000));
        assert!(rank_pay_ready(&ov, ts));
        let period = period_of(h);
        let w0 = load_rec(&ov, &addrs[0]).unwrap().weight.at(period) as f64;
        let w1 = load_rec(&ov, &addrs[1]).unwrap().weight.at(period) as f64;
        let paid = run(&mut ov, h, ts, &[0, 1]);
        let pay = |a: &str| paid.iter().find(|(x, _)| x == a).map(|(_, p)| *p).unwrap_or(0);
        let (early, late) = (pay(&addrs[0]), pay(&addrs[1]));
        assert!(late > 0, "a late node still earns");
        let ratio = early as f64 / late as f64;
        let want = early_mult_milli(0) as f64 / early_mult_milli(5_000) as f64 * w0 / w1;
        assert!((ratio - want).abs() < 0.05, "early {early} late {late} ratio {ratio} want {want}");
        let budget = node_reward_per_day(h, ts) as u128 * CHECKIN_INTERVAL_SECS as u128 / 86_400;
        assert!((early + late) as u128 <= budget, "the half-day budget is never exceeded");
    }

    fn stake_into(ov: &mut Ov, addr: &str, egoc: u64, lock_days: u32) {
        let mut meta = Vec::new();
        meta.extend_from_slice(&0i64.to_le_bytes());
        meta.extend_from_slice(&lock_days.to_le_bytes());
        ov.put(format!("stakemeta:{addr}").into_bytes(), meta);
        ov.put(format!("stake:{addr}").into_bytes(), u64_le(egoc * 1_000_000).to_vec());
    }

    fn day_of_blocks(ov: &mut Ov, h: &mut u64, ts: &mut i64) {
        for _ in 0..24 {
            let b = LedgerBlock { height: *h, timestamp: *ts, miner: "egot1simminer".into(), ..LedgerBlock::default() };
            apply_block(ov, &b, &[], u64::MAX, "seed");
            ov.commit_memory();
            *h += 1;
            *ts += 3_600;
        }
    }

    #[test]
    fn staking_pays_140_million_over_120_years_at_most() {
        let h = NODE_PAY_V2_FROM_HEIGHT;
        let start = CHECKIN_HALVING_START_TS;
        let total: u128 = (0..40).map(|e| stake_per_day(h, start + e * CHECKIN_HALVING_SECS) as u128 * 1_461).sum();
        let egoc = total / 1_000_000;
        assert!((139_990_000..=140_000_000).contains(&egoc), "{egoc} EGOC");
        assert_eq!(stake_per_day(h - 1, start), 0);
    }

    #[test]
    fn a_small_stake_earns_the_normal_rate_and_existing_stakes_carry_over() {
        let mut ov = Ov::memory();
        stake_into(&mut ov, "egot1staker", 1_000, 0);
        ov.commit_memory();
        let mut h = PAY_V2_RESTART_HEIGHT;
        let mut ts = CHECKIN_HALVING_START_TS + 86_400;
        day_of_blocks(&mut ov, &mut h, &mut ts);
        let st = load_staker(&ov, "egot1staker").expect("a stake from before the switch is counted");
        assert_eq!(st.principal, 1_000_000_000);
        let owed = stake_owed(&ov, "egot1staker") as f64 / 1e6;
        let want = 1_000.0 * 0.125 * 23.0 / 24.0 / 365.0;
        assert!((owed - want).abs() / want < 0.01, "owed {owed} want {want}");
    }

    #[test]
    fn when_staking_outgrows_the_budget_everyone_shares_it_and_it_is_never_exceeded() {
        let mut ov = Ov::memory();
        stake_into(&mut ov, "egot1whale1", 300_000_000, 0);
        stake_into(&mut ov, "egot1whale2", 300_000_000, 365);
        ov.commit_memory();
        let mut h = PAY_V2_RESTART_HEIGHT;
        let mut ts = CHECKIN_HALVING_START_TS + 86_400;
        day_of_blocks(&mut ov, &mut h, &mut ts);
        let a = stake_owed(&ov, "egot1whale1") as u128;
        let b = stake_owed(&ov, "egot1whale2") as u128;
        let budget = stake_per_day(h, ts) as u128;
        assert!(a + b <= budget, "{a} + {b} is more than the day's {budget}");
        assert!((a + b) * 100 >= budget * 94, "nearly the whole budget for 23 of 24 hours goes out");
        let ratio = b as f64 / a as f64;
        assert!((ratio - 1.8).abs() < 0.01, "a one-year lock counts 1.8 times: {ratio}");
        let (_, _, total) = stake_acc(&ov);
        assert!(stake_point_rate_bps(h, ts, total) < crate::tokenomics::STAKING_APR_BPS, "the rate drops below the ceiling");
    }

    #[test]
    fn an_online_node_with_a_terabyte_stakes_at_three_times_the_points() {
        let rec = NodeRec { streak: MIN_STREAK, last_checkin: 1_000, storage_bytes: 2_000 * GB, storage_until: 10_000, ..NodeRec::default() };
        assert_eq!(activity_of(&rec, 2_000), 3_000);
        let offline = NodeRec { last_checkin: 1_000 - 2 * STREAK_GAP_SECS, ..rec };
        assert_eq!(activity_of(&offline, 2_000), 1_000);
        assert_eq!(stake_points(1_000_000, 365, 3_000), 5_400_000);
    }

    #[test]
    fn before_the_switch_nothing_new_is_written() {
        let (mut ov, addrs) = network(1);
        run(&mut ov, NODE_PAY_V2_FROM_HEIGHT - 1, CHECKIN_HALVING_START_TS, &[0]);
        assert_eq!(rank_pay_since(&ov), None);
        assert_eq!(rank_of(&ov, &addrs[0]), None);
        assert_eq!(ranks_given(&ov), 0);
    }

    fn machine_node(ov: &mut Ov, addr: &str, idx: u64, at: i64) {
        ov.put(crate::chain_db::val_dil_key(addr), vec![1]);
        let rec = NodeRec { idx, pop_key: "ab".repeat(48), streak: 20, last_checkin: at, coverage: 10, coverage_at: at, ..NodeRec::default() };
        save_rec(ov, addr, &rec);
    }

    fn bind_tx(addr: &str, machine: &str, hash: &str) -> LedgerTx {
        LedgerTx {
            hash: hash.into(),
            from: addr.into(),
            to: addr.into(),
            tx_type: TX_MACHINE_BIND.into(),
            call_args: machine.into(),
            ..LedgerTx::default()
        }
    }

    fn bind_all(ov: &mut Ov, txs: &[LedgerTx], at: i64, height: u64) {
        let refs: Vec<&LedgerTx> = txs.iter().collect();
        apply_machine_binds(ov, &refs, at, period_of(height), height);
    }

    fn with_machine_rule(from: u64, f: impl FnOnce()) {
        TEST_MACHINE_RULE_FROM.with(|c| c.set(from));
        f();
        TEST_MACHINE_RULE_FROM.with(|c| c.set(u64::MAX));
    }

    fn with_machine_reserve(from: u64, f: impl FnOnce()) {
        TEST_MACHINE_RESERVE_FROM.with(|c| c.set(from));
        f();
        TEST_MACHINE_RESERVE_FROM.with(|c| c.set(u64::MAX));
    }

    fn three_on_one_machine(ov: &mut Ov, at: i64, m: &str) {
        for (i, a) in ["egot1ra", "egot1rb", "egot1rc"].iter().enumerate() {
            machine_node(ov, a, i as u64, at);
        }
        ov.put(KEY_PAY_SINCE.to_vec(), u64_le(at as u64).to_vec());
        bind_all(ov, &[bind_tx("egot1ra", m, "0x01"), bind_tx("egot1rb", m, "0x02"), bind_tx("egot1rc", m, "0x03")], at, 2_000);
    }

    #[test]
    fn a_node_without_a_place_keeps_one_draw_point_but_no_pay() {
        with_machine_rule(1_000, || {
            with_machine_reserve(1_000, || {
                let mut ov = Ov::memory();
                let at = 1_800_000_000;
                three_on_one_machine(&mut ov, at, &"5".repeat(64));
                let next = period_of(2_000) + 1;
                assert_eq!(load_rec(&ov, "egot1rc").unwrap().weight.next, MACHINE_RESERVE_WEIGHT, "it can still be drawn to make blocks");
                assert_eq!(load_rec(&ov, "egot1ra").unwrap().weight.next, FULL_BASE);
                assert_eq!(total_weight(&ov, next), 2 * FULL_BASE + MACHINE_RESERVE_WEIGHT);
                assert_eq!(eligible_count(&ov, next), 2, "the block reward counts only nodes with a place");
                let (pb, _, ps, _) = pay_weights(&ov, "egot1rc", next);
                assert_eq!((pb, ps), (0, 0), "the draw point pays nothing");
                assert_eq!(rank_of(&ov, "egot1rc"), None);
            });
        });
    }

    #[test]
    fn the_draw_point_ends_with_the_streak_and_the_count_stays_right() {
        with_machine_rule(1_000, || {
            with_machine_reserve(1_000, || {
                let mut ov = Ov::memory();
                let at = 1_800_000_000;
                three_on_one_machine(&mut ov, at, &"6".repeat(64));
                let later = at + STREAK_GAP_SECS + 60;
                let p = period_of(3_000);
                for a in ["egot1ra", "egot1rc"] {
                    let mut rec = load_rec(&ov, a).unwrap();
                    refresh(&mut ov, a, &mut rec, later, p);
                    save_rec(&mut ov, a, &rec);
                    assert_eq!(rec.weight.next, 0, "{a} went quiet");
                }
                assert_eq!(total_weight(&ov, p + 1), FULL_BASE);
                assert_eq!(eligible_count(&ov, p + 1), 1, "only egot1rb is still counted");
            });
        });
    }

    #[test]
    fn before_the_reserve_switch_a_node_without_a_place_is_not_drawn() {
        with_machine_rule(1_000, || {
            let mut ov = Ov::memory();
            let at = 1_800_000_000;
            three_on_one_machine(&mut ov, at, &"7".repeat(64));
            assert_eq!(load_rec(&ov, "egot1rc").unwrap().weight.next, 0);
            assert_eq!(ov.get(&counted_key("egot1rc")), None, "nothing new is written before the switch");
            assert_eq!(eligible_count(&ov, period_of(2_000) + 1), 2);
        });
    }

    const FULL_BASE: u64 = 20 + 10 * COVERAGE_POINTS_PER_WITNESS;

    #[test]
    fn only_two_nodes_on_one_machine_earn_base_points() {
        with_machine_rule(1_000, || {
            let mut ov = Ov::memory();
            let at = 1_800_000_000;
            let m = "a".repeat(64);
            for (i, a) in ["egot1ma", "egot1mb", "egot1mc"].iter().enumerate() {
                machine_node(&mut ov, a, i as u64, at);
            }
            ov.put(KEY_PAY_SINCE.to_vec(), u64_le(at as u64).to_vec());
            bind_all(&mut ov, &[bind_tx("egot1mc", &m, "0x03"), bind_tx("egot1ma", &m, "0x01"), bind_tx("egot1mb", &m, "0x02")], at, 2_000);
            assert_eq!(machine_paid_nodes(&ov, &m), vec!["egot1ma".to_string(), "egot1mb".to_string()], "places go in transaction hash order");
            assert_eq!(load_rec(&ov, "egot1ma").unwrap().weight.next, FULL_BASE);
            assert_eq!(load_rec(&ov, "egot1mb").unwrap().weight.next, FULL_BASE);
            assert_eq!(load_rec(&ov, "egot1mc").unwrap().weight.next, 0, "the third node keeps only storage points, and it has none");
            assert!(rank_of(&ov, "egot1ma").is_some());
            assert_eq!(rank_of(&ov, "egot1mc"), None, "a node without a place takes no early rank");
        });
    }

    #[test]
    fn a_node_without_a_place_still_earns_for_stored_files() {
        with_machine_rule(1_000, || {
            let mut ov = Ov::memory();
            let at = 1_800_000_000;
            let m = "b".repeat(64);
            for (i, a) in ["egot1sa", "egot1sb", "egot1sc"].iter().enumerate() {
                machine_node(&mut ov, a, i as u64, at);
            }
            let mut rec = load_rec(&ov, "egot1sc").unwrap();
            rec.storage_bytes = 5 * GB;
            rec.storage_until = at + 86_400;
            save_rec(&mut ov, "egot1sc", &rec);
            bind_all(&mut ov, &[bind_tx("egot1sa", &m, "0x01"), bind_tx("egot1sb", &m, "0x02"), bind_tx("egot1sc", &m, "0x03")], at, 2_000);
            assert!(!has_machine_place(&ov, "egot1sc"));
            assert_eq!(load_rec(&ov, "egot1sc").unwrap().weight.next, 5 * STORAGE_POINTS_PER_GB);
        });
    }

    #[test]
    fn an_idle_node_gives_its_place_up_after_a_week() {
        with_machine_rule(1_000, || {
            let mut ov = Ov::memory();
            let t0 = 1_800_000_000;
            let m = "c".repeat(64);
            machine_node(&mut ov, "egot1ia", 0, t0);
            machine_node(&mut ov, "egot1ib", 1, t0);
            bind_all(&mut ov, &[bind_tx("egot1ia", &m, "0x01"), bind_tx("egot1ib", &m, "0x02")], t0, 2_000);
            let later = t0 + MACHINE_IDLE_SECS + 60;
            let mut b = load_rec(&ov, "egot1ib").unwrap();
            b.last_checkin = later - 3_600;
            save_rec(&mut ov, "egot1ib", &b);
            machine_node(&mut ov, "egot1ic", 2, later);
            bind_all(&mut ov, &[bind_tx("egot1ic", &m, "0x03")], later, 9_000);
            assert_eq!(machine_paid_nodes(&ov, &m), vec!["egot1ib".to_string(), "egot1ic".to_string()]);
            assert!(!has_machine_place(&ov, "egot1ia"));
            assert_eq!(load_rec(&ov, "egot1ic").unwrap().weight.next, FULL_BASE);
        });
    }

    #[test]
    fn a_fresh_place_is_not_taken_before_its_first_check_in() {
        with_machine_rule(1_000, || {
            let mut ov = Ov::memory();
            let t0 = 1_800_000_000;
            let m = "d".repeat(64);
            for (i, a) in ["egot1fa", "egot1fb"].iter().enumerate() {
                ov.put(crate::chain_db::val_dil_key(a), vec![1]);
                save_rec(&mut ov, a, &NodeRec { idx: i as u64, pop_key: "ab".repeat(48), ..NodeRec::default() });
            }
            bind_all(&mut ov, &[bind_tx("egot1fa", &m, "0x01"), bind_tx("egot1fb", &m, "0x02")], t0, 2_000);
            machine_node(&mut ov, "egot1fc", 2, t0 + 3_600);
            bind_all(&mut ov, &[bind_tx("egot1fc", &m, "0x03")], t0 + 3_600, 2_400);
            assert_eq!(machine_paid_nodes(&ov, &m), vec!["egot1fa".to_string(), "egot1fb".to_string()]);
        });
    }

    #[test]
    fn moving_to_another_machine_frees_the_old_place() {
        with_machine_rule(1_000, || {
            let mut ov = Ov::memory();
            let t0 = 1_800_000_000;
            let (m1, m2) = ("e".repeat(64), "f".repeat(64));
            for (i, a) in ["egot1va", "egot1vb", "egot1vc"].iter().enumerate() {
                machine_node(&mut ov, a, i as u64, t0);
            }
            bind_all(&mut ov, &[bind_tx("egot1va", &m1, "0x01"), bind_tx("egot1vb", &m1, "0x02")], t0, 2_000);
            let t1 = t0 + MACHINE_REBIND_SECS;
            bind_all(&mut ov, &[bind_tx("egot1vb", &m2, "0x04"), bind_tx("egot1vc", &m1, "0x05")], t1, 3_000);
            assert_eq!(machine_paid_nodes(&ov, &m2), vec!["egot1vb".to_string()]);
            assert_eq!(machine_paid_nodes(&ov, &m1), vec!["egot1va".to_string(), "egot1vc".to_string()]);
        });
    }

    #[test]
    fn a_node_names_its_machine_at_most_once_every_12_hours() {
        with_machine_rule(1_000, || {
            let mut ov = Ov::memory();
            let t0 = 1_800_000_000;
            let (m1, m2) = ("1".repeat(64), "2".repeat(64));
            machine_node(&mut ov, "egot1ra", 0, t0);
            bind_all(&mut ov, &[bind_tx("egot1ra", &m1, "0x01")], t0, 2_000);
            let again = bind_tx("egot1ra", &m2, "0x02");
            assert!(machine_bind_check(&ov, &again, 2_010, t0 + 600).is_err());
            bind_all(&mut ov, &[again.clone()], t0 + 600, 2_010);
            assert_eq!(machine_of(&ov, "egot1ra"), Some(m1.clone()), "a refused rebind changes nothing");
            assert!(machine_bind_check(&ov, &again, 3_000, t0 + MACHINE_REBIND_SECS).is_ok());
        });
    }

    #[test]
    fn before_the_switch_nothing_changes() {
        let mut ov = Ov::memory();
        let at = 1_800_000_000;
        let m = "3".repeat(64);
        machine_node(&mut ov, "egot1pa", 0, at);
        let tx = bind_tx("egot1pa", &m, "0x01");
        assert!(machine_bind_check(&ov, &tx, 2_000, at).is_err(), "no registration before the switch");
        bind_all(&mut ov, &[tx], at, 2_000);
        assert_eq!(machine_of(&ov, "egot1pa"), None);
        let mut rec = load_rec(&ov, "egot1pa").unwrap();
        refresh(&mut ov, "egot1pa", &mut rec, at, period_of(2_000));
        assert_eq!(rec.weight.next, FULL_BASE, "a node without a machine keeps its base points");
    }

    #[test]
    fn base_points_are_withheld_only_from_the_period_after_the_switch() {
        with_machine_rule(1_000, || {
            let ov = Ov::memory();
            assert!(earns_base(&ov, "egot1x", period_of(1_000)), "nodes get a whole period to register first");
            assert!(!earns_base(&ov, "egot1x", period_of(1_000) + 1));
        });
    }

    #[test]
    fn a_block_may_name_a_node_machine_once_and_only_in_the_right_form() {
        with_machine_rule(1_000, || {
            let mut ov = Ov::memory();
            let at = 1_800_000_000;
            machine_node(&mut ov, "egot1ka", 0, at);
            let block = LedgerBlock { height: 2_000, timestamp: at, ..LedgerBlock::default() };
            let m = "4".repeat(64);
            assert!(validate_machine_binds(&ov, &block, &[bind_tx("egot1ka", &m, "0x01")]).is_ok());
            assert!(validate_machine_binds(&ov, &block, &[bind_tx("egot1ka", &m, "0x01"), bind_tx("egot1ka", &m, "0x02")]).is_err());
            assert!(validate_machine_binds(&ov, &block, &[bind_tx("egot1ka", &"A".repeat(64), "0x01")]).is_err(), "upper case is refused");
            assert!(validate_machine_binds(&ov, &block, &[bind_tx("egot1ka", "short", "0x01")]).is_err());
            assert!(validate_machine_binds(&ov, &block, &[bind_tx("egot1nobody", &m, "0x01")]).is_err(), "only registered nodes");
            let mut moves = bind_tx("egot1ka", &m, "0x01");
            moves.amount = 5;
            assert!(validate_machine_binds(&ov, &block, &[moves]).is_err(), "it moves no coins");
        });
    }
}

#[cfg(test)]
mod early_safu_ready_tests {
    use super::*;

    #[cfg(not(feature = "mainnet"))]
    #[test]
    fn both_signing_ways_count_only_between_the_two_switches() {
        let first = epoch_of(EARLY_SAFU_READY_FROM_HEIGHT);
        let after = epoch_of(SAFU_READY_FROM_HEIGHT);
        assert_eq!(epoch_start(first), 224_061);
        assert_eq!(epoch_start(after), 228_421);
        assert_eq!(early_safu_ready_message(first - 1, "s"), None);
        assert_eq!(early_safu_ready_message(after, "s"), None);
        for e in [first, first + 1, epoch_of(227_670) + 1, after - 1] {
            let v = ready_version(e);
            assert_eq!(v + 1, ready_version(after), "the early way is the way 0.3.704 signed");
            assert_eq!(early_safu_ready_message(e, "s"), Some(format!("ego/ready/v{}:{e}:s", v + 1).into_bytes()));
            assert_eq!(ready_message(e, "s"), format!("ego/ready/v{v}:{e}:s").into_bytes(), "the old way still counts");
        }
    }
}
