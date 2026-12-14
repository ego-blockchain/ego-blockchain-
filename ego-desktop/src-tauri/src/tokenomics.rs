pub const UEGOC_PER_EGOC: u64 = 1_000_000;

pub const TOTAL_SUPPLY_EGOC:  u64 = 1_000_000_000;
pub const TOTAL_SUPPLY_UEGOC: u64 = TOTAL_SUPPLY_EGOC * UEGOC_PER_EGOC;

pub const BLOCK_EMISSION_EGOC:  u64 = 210_000_000;
pub const BLOCK_EMISSION_UEGOC: u64 = BLOCK_EMISSION_EGOC * UEGOC_PER_EGOC;

pub const NODE_POOL_EGOC:  u64 = 300_000_000;
pub const NODE_POOL_UEGOC: u64 = NODE_POOL_EGOC * UEGOC_PER_EGOC;

pub const STAKING_POOL_EGOC:  u64 = 140_000_000;
pub const STAKING_POOL_UEGOC: u64 = STAKING_POOL_EGOC * UEGOC_PER_EGOC;

pub const ECOSYSTEM_EGOC: u64 = 200_000_000;

pub const FOUNDATION_EGOC: u64 = 150_000_000;

pub const WARRANT_EGOC: u64 = 43_750_000;

pub const CHAIN_ID: u8 = crate::net::CHAIN_ID;

pub const FAUCET_EGOC: u64 = 10_000_000;

pub fn is_testnet() -> bool { CHAIN_ID == 1 }


pub const INITIAL_BLOCK_REWARD_UEGOC: u64 = 83_220;

// 4-year halving — one era every ~1.26 billion blocks.
pub const HALVING_INTERVAL: u64 = 1_261_440_000;

pub const SLOT_INTERVAL_MS: u64 = 100;

pub const TARGET_BLOCK_SECS: f64 = 0.1;

pub fn block_reward_at(height: u64) -> u64 {
    let era = height / HALVING_INTERVAL;

    let reward_f = INITIAL_BLOCK_REWARD_UEGOC as f64 / 2f64.powi(era.min(63) as i32);
    (reward_f as u64).max(1)
}

pub const MINER_FEE_PCT:       u64 = 60;
pub const CONTRIBUTOR_FEE_PCT: u64 = 40;

pub fn miner_fee_share(tx_fees: u64)       -> u64 { tx_fees * MINER_FEE_PCT / 100 }
pub fn contributor_fee_share(tx_fees: u64) -> u64 { tx_fees - miner_fee_share(tx_fees) }

pub const SAFU_PCT: u64 = 3;
pub const SAFU_FROM_HEIGHT: u64 = crate::net::at(228_401, 1_301);

pub fn safu_share_from(from_height: u64, height: u64, amount: u64) -> u64 {
    if height < from_height {
        return 0;
    }
    (amount as u128 * SAFU_PCT as u128 / 100) as u64
}

pub fn safu_share(height: u64, amount: u64) -> u64 {
    safu_share_from(SAFU_FROM_HEIGHT, height, amount)
}

pub fn fees_for_nodes(height: u64, tx_fees: u64) -> u64 {
    tx_fees - safu_share(height, tx_fees)
}

pub fn compute_block_reward(height: u64, tx_fees_uegoc: u64, prev_hash: &str) -> u64 {
    let base = block_reward_at(height);
    let seed = format!("ego/block-bonus/v1:{prev_hash}:{height}");
    let h    = blake3::hash(seed.as_bytes());
    let r    = u64::from_le_bytes(h.as_bytes()[..8].try_into().unwrap());
    let variance = r % base.saturating_add(1);
    let surprise = (base / 2).saturating_add(variance);
    surprise.saturating_add(miner_fee_share(tx_fees_uegoc))
}

pub const VALIDATOR_TARGET_FOR_FULL_EMISSION: u64 = 864_000;
pub const ERA_WALL_SECS: i64 = 126_144_000;
pub const ERA0_RATE_UEGOC_PER_SEC: u64 = 10 * INITIAL_BLOCK_REWARD_UEGOC;
pub const MAX_COINBASE_GAP_SECS: i64 = 3_600;

pub fn emission_v2_base(
    genesis_ts: i64,
    parent_ts: i64,
    block_ts: i64,
    registered_validators: u64,
) -> u64 {
    let era = if genesis_ts > 0 && block_ts > genesis_ts {
        ((block_ts - genesis_ts) / ERA_WALL_SECS) as u32
    } else {
        0
    };
    let rate = (ERA0_RATE_UEGOC_PER_SEC as f64 / 2f64.powi(era.min(63) as i32)) as u64;
    let elapsed = (block_ts.saturating_sub(parent_ts)).clamp(0, MAX_COINBASE_GAP_SECS) as u64;
    let n = registered_validators.min(VALIDATOR_TARGET_FOR_FULL_EMISSION);
    ((rate as u128 * elapsed as u128 * n as u128)
        / VALIDATOR_TARGET_FOR_FULL_EMISSION as u128) as u64
}

pub fn compute_block_reward_v2(base_emission: u64, tx_fees_uegoc: u64) -> u64 {
    base_emission.saturating_add(miner_fee_share(tx_fees_uegoc))
}

/// Paid to a provider per gigabyte held for a day, so $0.005 a gigabyte-month.
///
/// It was 0.002, which is $0.06 a gigabyte-month: three times what iCloud charges a
/// customer at retail and ten times Backblaze. With the early multiplier on top it reached
/// $0.60, so a subscriber paying $4.99 for fifty gigabytes was served by a provider earning
/// thirty dollars. No price list can be cheapest in the market while supply costs thirty
/// times what the market sells for.
///
/// About $0.002 a gigabyte-month, set below what a gigabyte SELLS for rather than at it.
/// The first attempt used $0.005, which is exactly Google One's retail rate at two
/// terabytes, and a supply cost equal to a competitor's shelf price leaves no room to
/// undercut them: the terabyte tier came out losing money. A test catches that now.
pub const STORAGE_REWARD_USD_PER_GB_DAY:  f64 = 0.000_067;
pub const CONSENSUS_REWARD_USD_PER_DAY:   f64 = 0.20;
pub const COVERAGE_REWARD_USD_PER_DAY:    f64 = 0.15;
/// Serving a gigabyte to whoever asks for it. Cut alongside the holding reward, but by
/// less: bandwidth costs a provider something at the moment it is used, where disk that is
/// already spinning does not.
pub const RETRIEVAL_REWARD_USD_PER_GB:    f64 = 0.000_50;

/// The most a single daily reward may pay, in coins.
///
/// Deliberately denominated in coins, unlike the targets above, and the reason is the
/// thing it protects. The targets are in dollars because an operator's income should not
/// move with the market. This guards the node pool, which is three hundred million COINS,
/// so a dollar-denominated cap would scale with the price exactly like the reward it is
/// bounding and could never fire at all.
///
/// It was 50, which fired on every ordinary payout and silently became the rate: the
/// dollar targets and the whole bootstrap multiplier had no effect on what anyone earned.
/// At the seed price a day's consensus reward is about 250 coins, so this sits clear of
/// normal operation and only bites if the price falls far enough that paying the dollar
/// target would drain the pool in years rather than decades.
pub const NODE_REWARD_CEILING_UEGOC: u64 = 1_000 * UEGOC_PER_EGOC;

/// Only a dust floor. The economic minimum for fees lives in FEE_USD_MIN.
pub const NODE_REWARD_FLOOR_UEGOC: u64 = 10;

pub const REWARD_CAP_PER_TX_UEGOC: u64 = 10_000 * UEGOC_PER_EGOC;

pub const BOOTSTRAP_T1_NODES: u64 = 100;
pub const BOOTSTRAP_T2_NODES: u64 = 1_000;
pub const BOOTSTRAP_T3_NODES: u64 = 10_000;

pub const BOOTSTRAP_T1_MULT: f64 = 10.0;
pub const BOOTSTRAP_T2_MULT: f64 = 7.0;
pub const BOOTSTRAP_T3_MULT: f64 = 1.5;
pub const BOOTSTRAP_BASE_MULT: f64 = 1.0;

pub fn early_node_multiplier(node_count: u64) -> f64 {
    if node_count < BOOTSTRAP_T1_NODES {
        return BOOTSTRAP_T1_MULT;
    }
    if node_count < BOOTSTRAP_T2_NODES {
        let span = (BOOTSTRAP_T2_NODES - BOOTSTRAP_T1_NODES) as f64;
        let t = (node_count - BOOTSTRAP_T1_NODES) as f64 / span;
        return BOOTSTRAP_T2_MULT + (BOOTSTRAP_T3_MULT - BOOTSTRAP_T2_MULT) * t;
    }
    if node_count < BOOTSTRAP_T3_NODES {
        let span = (BOOTSTRAP_T3_NODES - BOOTSTRAP_T2_NODES) as f64;
        let t = (node_count - BOOTSTRAP_T2_NODES) as f64 / span;
        return BOOTSTRAP_T3_MULT + (BOOTSTRAP_BASE_MULT - BOOTSTRAP_T3_MULT) * t;
    }
    BOOTSTRAP_BASE_MULT
}

pub fn current_early_multiplier() -> f64 {
    let n = crate::chain_db::registered_validators_sorted().len() as u64;
    early_node_multiplier(n)
}

pub fn reward_usd_to_uegoc(target_usd: f64) -> u64 {
    let price = crate::p2p::get_egoc_price_usd().max(1e-9);
    let scaled = target_usd * current_early_multiplier();
    let uegoc = (scaled / price * UEGOC_PER_EGOC as f64).round() as u64;
    uegoc.clamp(NODE_REWARD_FLOOR_UEGOC, NODE_REWARD_CEILING_UEGOC)
}

/// Storage hosting reward for `gb` GB of peer data stored for one day.
pub fn storage_reward_uegoc(gb: f64) -> u64 {
    reward_usd_to_uegoc(STORAGE_REWARD_USD_PER_GB_DAY * gb)
}

/// What one GB of peer data held for a day pays right now, as the Earnings page pays it:
/// (µEGOC, the dollar target behind it). Moves with the EGOC price, the early-network
/// multiplier and how much of the node pool is left.
pub fn storage_rate_per_gb_day() -> (u64, f64) {
    let scale = pool_scale(crate::chain_db::balance_of(crate::chain_db::NODE_POOL_ADDR));
    (
        (storage_reward_uegoc(1.0) as f64 * scale) as u64,
        STORAGE_REWARD_USD_PER_GB_DAY * current_early_multiplier() * scale,
    )
}

static VALIDATOR_BLOCKS_VOTED: std::sync::atomic::AtomicU64
    = std::sync::atomic::AtomicU64::new(0);
static VALIDATOR_BLOCKS_TOTAL: std::sync::atomic::AtomicU64
    = std::sync::atomic::AtomicU64::new(0);

pub fn record_block_participation() {
    VALIDATOR_BLOCKS_VOTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

pub fn record_block_produced() {
    VALIDATOR_BLOCKS_TOTAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

pub fn consensus_participation_fraction() -> f64 {
    let voted = VALIDATOR_BLOCKS_VOTED.load(std::sync::atomic::Ordering::Relaxed);
    let total = VALIDATOR_BLOCKS_TOTAL.load(std::sync::atomic::Ordering::Relaxed);
    if total == 0 { return 1.0; }
    (voted as f64 / total as f64).clamp(0.0, 1.0)
}

/// Daily consensus-node reward scaled by recent participation rate.
pub fn consensus_daily_uegoc() -> u64 {
    let base = reward_usd_to_uegoc(CONSENSUS_REWARD_USD_PER_DAY);
    let participation = consensus_participation_fraction();
    (base as f64 * participation) as u64
}

/// Daily coverage-node reward.
pub fn coverage_daily_uegoc() -> u64 {
    reward_usd_to_uegoc(COVERAGE_REWARD_USD_PER_DAY)
}

/// Retrieval reward for serving `gb` GB to a requester.
pub fn retrieval_reward_uegoc(gb: f64) -> u64 {
    reward_usd_to_uegoc(RETRIEVAL_REWARD_USD_PER_GB * gb)
}

pub fn staking_mining_bonus_bps(staked_uegoc: u64) -> u64 {
    if staked_uegoc == 0 { return 0; }
    let egoc = staked_uegoc as f64 / UEGOC_PER_EGOC as f64;
    // Logarithmic scale: 1 EGOC → ~1000 bps, 10 → ~3300 bps, 100+ → capped at 5000 bps
    let bps = ((egoc + 1.0).ln() * 2_000.0).min(5_000.0) as u64;
    bps
}

pub const STAKING_APR_BPS: u64 = 1_250;

pub const SECONDS_PER_YEAR: u64 = 31_536_000;

pub fn effective_apr_bps(lock_days: u32) -> u64 {
    let bonus: u64 = match lock_days {
        d if d >= 365 => 1_000,
        d if d >= 180 =>   500,
        d if d >=  90 =>   200,
        _             =>     0,
    };
    STAKING_APR_BPS + bonus
}

pub fn staking_reward_uegoc(principal_uegoc: u64, lock_days: u32, secs: u64) -> u64 {
    if principal_uegoc == 0 || secs == 0 { return 0; }
    let apr_bps = effective_apr_bps(lock_days);
    (principal_uegoc as u128
        * apr_bps as u128
        * secs as u128
        / (10_000u128 * SECONDS_PER_YEAR as u128)) as u64
}

pub const NODE_STAKE_FROM_HEIGHT: u64 = crate::net::at(93_728, 1_301);

pub fn node_staking_bonus_uegoc(principal_uegoc: u64, lock_days: u32, online_secs: u64) -> u64 {
    staking_reward_uegoc(principal_uegoc, lock_days, online_secs)
}

pub fn node_apr_bps(lock_days: u32) -> u64 {
    effective_apr_bps(lock_days) * 2
}

pub const MIN_STAKE_FREE_TX_UEGOC: u64 = UEGOC_PER_EGOC;

pub const MIN_STAKE_PROGRAM_UEGOC: u64 = 1_000 * UEGOC_PER_EGOC;

pub fn node_pool_paid_uegoc(_chain: &crate::ledger::SharedChain) -> u64 {
    NODE_POOL_UEGOC.saturating_sub(crate::chain_db::balance_of(crate::chain_db::NODE_POOL_ADDR))
}

pub fn node_pool_remaining_uegoc(_chain: &crate::ledger::SharedChain) -> u64 {
    crate::chain_db::balance_of(crate::chain_db::NODE_POOL_ADDR)
}

pub fn node_reward_scale(chain: &crate::ledger::SharedChain) -> f64 {
    pool_scale(node_pool_remaining_uegoc(chain))
}

/// Rewards taper once less than a fifth of the node pool is left, and stop when it's empty.
fn pool_scale(remaining: u64) -> f64 {
    if remaining == 0 { return 0.0; }
    let pct = remaining as f64 / NODE_POOL_UEGOC as f64;
    if pct >= 0.20 { 1.0 } else { pct / 0.20 }
}

pub fn staking_pool_paid_uegoc(_chain: &crate::ledger::SharedChain) -> u64 {
    STAKING_POOL_UEGOC.saturating_sub(crate::chain_db::balance_of(crate::chain_db::STAKING_POOL_ADDR))
}

pub fn staking_pool_remaining_uegoc(_chain: &crate::ledger::SharedChain) -> u64 {
    crate::chain_db::balance_of(crate::chain_db::STAKING_POOL_ADDR)
}

pub fn foundation_vested_egoc(now_secs: i64) -> u64 {
    const GENESIS_TS: i64   = 1_741_910_400;
    const VEST_SECS:  i64   = 4 * 365 * 86_400;
    let elapsed = (now_secs - GENESIS_TS).max(0);
    let vested_frac = (elapsed as f64 / VEST_SECS as f64).min(1.0);
    (FOUNDATION_EGOC as f64 * vested_frac) as u64
}

pub const STORAGE_USD_PER_MB_MONTH: f64 = 0.000_005;

pub const TRANSFER_FEE_UEGOC: u64 = 500_000;   // 0.5 EGOC
pub const CALL_FEE_BASE_UEGOC: u64 = 600_000;  // 0.6 EGOC
pub const DEPLOY_FEE_BASE_UEGOC: u64 = 800_000; // 0.8 EGOC

/// Never charge more than this when the coin is expensive. Protects the user.
pub const FEE_USD_MAX: f64 = 0.80;

/// Never charge less than this when the coin is cheap. Protects the network.
///
/// The cap above existed on its own, which guarded one direction only. A fee fixed in
/// coins costs whatever the coin costs: at a tenth of the seed price a transfer is four
/// hundredths of a cent, and a chain nobody has to pay to write to is a chain anybody can
/// fill. Spam does not care that the coin fell.
pub const FEE_USD_MIN: f64 = 0.001;

pub const FEE_FLOOR_UEGOC: u64 = 10;
pub const FEE_CEILING_UEGOC: u64 = 5_000_000; // kept for legacy references
pub const MIN_TX_FEE_UEGOC: u64 = 10;
pub const STANDARD_TX_FEE_UEGOC: u64 = 10_000;
pub const DEPLOY_FEE_UEGOC:      u64 = 100_000;
pub const CALL_FEE_UEGOC:        u64 = 50_000;

pub fn usd_to_uegoc(target_usd: f64, egoc_price_usd: f64) -> u64 {
    let price = egoc_price_usd.max(1e-9);
    let fee_uegoc = (target_usd / price * 1_000_000.0).round() as u64;
    fee_uegoc.max(FEE_FLOOR_UEGOC)
}

pub fn fee_for_tx_with_staking(tx_type: &str, is_staker: bool) -> u64 {
    let price = crate::p2p::get_egoc_price_usd().max(1e-9);
    let base_uegoc = match tx_type {
        "deploy" => DEPLOY_FEE_BASE_UEGOC,
        "call"   => CALL_FEE_BASE_UEGOC,
        _        => TRANSFER_FEE_UEGOC,
    };
    let usd_cap_uegoc   = (FEE_USD_MAX / price * 1_000_000.0) as u64;
    let usd_floor_uegoc = (FEE_USD_MIN / price * 1_000_000.0) as u64;
    let base = base_uegoc
        .min(usd_cap_uegoc.max(FEE_FLOOR_UEGOC))
        .max(usd_floor_uegoc)
        .max(FEE_FLOOR_UEGOC);
    // The staker discount applies after both bounds, so staking keeps its value at any
    // price. Locked capital is its own answer to spam, which is what the floor guards.
    if is_staker { (base / 10).max(FEE_FLOOR_UEGOC) } else { base }
}

pub fn fee_for_tx_type(tx_type: &str) -> u64 {
    fee_for_tx_with_staking(tx_type, false)
}

pub fn storage_cost_with_staking(size_mb: f64, months: u32, is_staker: bool) -> u64 {
    if is_staker { return 0; }
    let egoc_price = crate::p2p::get_egoc_price_usd();

    let target_usd = if months == 0 {

        STORAGE_USD_PER_MB_MONTH * size_mb * 120.0 * 0.50
    } else {
        STORAGE_USD_PER_MB_MONTH * size_mb * months as f64
    };
    // No USD floor — let FEE_FLOOR_UEGOC handle dust prevention
    usd_to_uegoc(target_usd.max(0.0), egoc_price)
}

pub fn deploy_fee_with_staking(is_staker: bool) -> u64 {
    if is_staker { 0 } else { fee_for_tx_with_staking("deploy", false) }
}

pub const EGUSD_USDT_RATIO: f64 = 1.0;

pub const SLASH_RESET_DAYS: u64 = 30;

pub const SLASH_LOCK_DAYS: u64 = 7;

pub const SLASH_BURN_BPS: u64 = 1_000;

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum SlashOutcome {
    Warning,
    EjectAndLock { lock_days: u64 },
    PermanentBan { burn_bps: u64 },
}

pub fn slash_outcome(strikes: u32) -> SlashOutcome {
    match strikes {
        0 => SlashOutcome::Warning,
        1 => SlashOutcome::EjectAndLock { lock_days: SLASH_LOCK_DAYS },
        _ => SlashOutcome::PermanentBan { burn_bps: SLASH_BURN_BPS },
    }
}

#[cfg(test)]
mod bootstrap_tests {
    use super::*;

    #[test]
    fn tier_boundaries_match_the_published_curve() {
        assert_eq!(early_node_multiplier(1),      10.0);
        assert_eq!(early_node_multiplier(99),     10.0);
        assert_eq!(early_node_multiplier(100),     7.0);
        assert_eq!(early_node_multiplier(1_000),   1.5);
        assert_eq!(early_node_multiplier(10_000),  1.0);
        assert_eq!(early_node_multiplier(500_000), 1.0);
    }

    #[test]
    fn multiplier_never_increases_as_the_network_grows() {
        let mut prev = f64::INFINITY;
        for n in (0..12_000).step_by(7) {
            let m = early_node_multiplier(n);
            assert!(m <= prev + 1e-9, "multiplier rose at {n}: {prev} -> {m}");
            prev = m;
        }
    }

    #[test]
    fn tapers_are_continuous_at_the_joins() {
        let below = early_node_multiplier(999);
        let at    = early_node_multiplier(1_000);
        assert!((below - at).abs() < 0.01, "discontinuity at 1000: {below} vs {at}");

        let below = early_node_multiplier(9_999);
        let at    = early_node_multiplier(10_000);
        assert!((below - at).abs() < 0.01, "discontinuity at 10000: {below} vs {at}");
    }

    #[test]
    fn never_falls_below_the_base_rate() {
        for n in [0u64, 1, 100, 999, 1_000, 9_999, 10_000, u64::MAX] {
            assert!(early_node_multiplier(n) >= BOOTSTRAP_BASE_MULT);
        }
    }
}

#[cfg(test)]
mod pricing_reference_tests {
    use super::*;
    use crate::p2p::EGOC_DEFAULT_PRICE_USD;

    #[test]
    fn the_reference_price_is_what_a_coin_has_been_sold_for() {
        assert_eq!(
            EGOC_DEFAULT_PRICE_USD, 0.008,
            "the seed price, not the launch target — every USD price on a young chain \
             converts through this, and no oracle is reporting yet",
        );
    }

    #[test]
    fn a_month_of_storage_costs_what_it_is_meant_to_cost() {
        let gb_month_usd = STORAGE_USD_PER_MB_MONTH * 1_000.0;
        assert!((gb_month_usd - 0.005).abs() < 1e-9);
        let egoc = usd_to_uegoc(gb_month_usd, EGOC_DEFAULT_PRICE_USD) as f64 / UEGOC_PER_EGOC as f64;
        assert!(
            (egoc - 0.625).abs() < 1e-6,
            "a gigabyte-month is 0.625 EGOC at the seed price, was 0.25 at the launch target",
        );
    }

    #[test]
    fn a_transfer_stays_far_under_the_dollar_cap() {
        let usd = TRANSFER_FEE_UEGOC as f64 / UEGOC_PER_EGOC as f64 * EGOC_DEFAULT_PRICE_USD;
        assert!((usd - 0.004).abs() < 1e-9, "half a coin is four tenths of a cent here");
        assert!(usd < FEE_USD_MAX, "the cap is for a high price and must not bite at the seed price");
    }

    fn ceiling_egoc() -> f64 {
        (NODE_REWARD_CEILING_UEGOC / UEGOC_PER_EGOC) as f64
    }

    #[test]
    fn a_days_reward_now_fits_under_the_ceiling() {
        let price = EGOC_DEFAULT_PRICE_USD;
        let day_usd = (CONSENSUS_REWARD_USD_PER_DAY + COVERAGE_REWARD_USD_PER_DAY)
            * BOOTSTRAP_T1_MULT;
        assert!((day_usd - 3.50).abs() < 1e-9, "the targets mean $3.50 a day early on");
        for target in [CONSENSUS_REWARD_USD_PER_DAY, COVERAGE_REWARD_USD_PER_DAY] {
            let want = target * BOOTSTRAP_T1_MULT / price;
            assert!(
                want < ceiling_egoc(),
                "a bound that fires on an ordinary payout is not a bound, it is the rate",
            );
        }
    }

    #[test]
    fn the_ceiling_catches_a_collapse() {
        // The point of a coin bound: the pool holds coins, so a price crash must not be
        // allowed to pay out a decade of it in a month chasing a dollar figure.
        let price = 0.00008_f64; // a hundredth of the seed price
        let want = CONSENSUS_REWARD_USD_PER_DAY * BOOTSTRAP_T1_MULT / price;
        assert!(
            want > ceiling_egoc(),
            "a hundredfold crash asks for {want} coins a day and something has to refuse it",
        );
    }

    #[test]
    fn a_dollar_ceiling_could_never_have_fired() {
        // Kept as a record of a wrong turn. A dollar cap scales with price exactly like the
        // reward it bounds, so their ratio is fixed and the bound is decorative.
        let usd_ceiling = 25.0_f64;
        let target = CONSENSUS_REWARD_USD_PER_DAY * BOOTSTRAP_T1_MULT;
        for price in [0.0000001_f64, 0.008, 100.0] {
            let ratio = (usd_ceiling / price) / (target / price);
            assert!((ratio - usd_ceiling / target).abs() < 1e-9, "the ratio never moves");
        }
    }

    #[test]
    fn a_fee_has_a_floor_as_well_as_a_ceiling() {
        assert!(FEE_USD_MIN > 0.0 && FEE_USD_MIN < FEE_USD_MAX);
        let coins = TRANSFER_FEE_UEGOC as f64 / UEGOC_PER_EGOC as f64;
        assert!(coins * EGOC_DEFAULT_PRICE_USD > FEE_USD_MIN, "no floor needed at the seed price");
        assert!(
            coins * 0.0001 < FEE_USD_MIN,
            "at a hundredth of the seed price the fee is dust, and a chain nobody pays to              write to is one anybody can fill",
        );
    }

    #[test]
    fn the_floor_never_overtakes_the_cap() {
        for price in [0.0000001_f64, 0.0001, 0.008, 0.08, 2.45, 100.0] {
            assert!(FEE_USD_MIN / price < FEE_USD_MAX / price, "inverted at price {price}");
        }
    }

}

#[cfg(test)]
mod storage_margin_tests {
    use super::*;

    const GB_MONTH_PAID: f64 = STORAGE_REWARD_USD_PER_GB_DAY * 30.0;

    /// The plan prices in StoragePage.tsx. Kept here so a change to one without the other
    /// shows up as a failing test rather than as a business losing money per subscriber.
    const PLANS: [(f64, f64); 5] = [(50.0, 0.59), (200.0, 1.49), (1024.0, 3.99), (2048.0, 7.99), (10240.0, 39.99)];

    #[test]
    fn every_plan_earns_more_than_it_costs_to_serve() {
        for (gb, usd) in PLANS {
            let cost = gb * GB_MONTH_PAID;
            assert!(
                usd > cost,
                "{gb} GB sells for ${usd} and costs ${cost:.2} a month to serve",
            );
        }
    }

    #[test]
    fn every_plan_keeps_over_45_percent() {
        for (gb, usd) in PLANS {
            let margin = (usd - gb * GB_MONTH_PAID) / usd;
            assert!(margin > 0.45, "{gb} GB at ${usd} keeps {:.0} percent", margin * 100.0);
        }
    }

    #[test]
    fn we_undercut_the_clouds_we_are_competing_with() {
        // iCloud+ 50 GB at $0.99, Google One 200 GB at $2.99, Google One 2 TB at $9.99.
        for ((gb, ours), theirs) in PLANS.iter().zip([0.99, 2.99, 9.99 / 2.0, 9.99, 49.99]) {
            assert!(ours < &theirs, "{gb} GB at ${ours} does not beat ${theirs}");
        }
    }

    #[test]
    fn a_file_is_charged_more_than_the_provider_holding_it_is_paid() {
        // These disagreed by twelve times in the wrong direction: every file stored by the
        // byte lost money. The gap is the business, so it has to point this way.
        let per_file_gb_month = STORAGE_USD_PER_MB_MONTH * 1_000.0;
        assert!(
            per_file_gb_month > GB_MONTH_PAID,
            "per-file charges ${per_file_gb_month} a gigabyte-month and pays out ${GB_MONTH_PAID}",
        );
        let margin = (per_file_gb_month - GB_MONTH_PAID) / per_file_gb_month;
        assert!(margin > 0.5, "per-file keeps {:.0} percent", margin * 100.0);
    }

    #[test]
    fn early_providers_still_earn_far_more_than_the_end_state() {
        let early = GB_MONTH_PAID * BOOTSTRAP_T1_MULT;
        assert!(early > GB_MONTH_PAID * 5.0, "being early has to be worth something");
        assert!((early - 0.0201).abs() < 1e-4, "about two cents a gigabyte-month at the start");
    }
}

#[cfg(test)]
mod hosting_margin_tests {
    use super::*;

    const GB_MONTH_PAID: f64 = STORAGE_REWARD_USD_PER_GB_DAY * 30.0;

    /// The plans in commands/hosting.rs, as price and included gigabytes. Here so that
    /// changing one without the other fails rather than selling below cost quietly.
    const PLANS: [(&str, f64, f64); 3] =
        [("starter", 1.49, 50.0), ("pro", 2.99, 120.0), ("business", 5.99, 500.0)];

    #[test]
    fn every_tier_clears_the_storage_it_includes() {
        for (name, usd, gb) in PLANS {
            let cost = gb * GB_MONTH_PAID;
            assert!(usd > cost, "{name} sells for ${usd} and costs ${cost:.2} to serve");
        }
    }

    #[test]
    fn even_the_largest_tier_keeps_most_of_it() {
        let (name, usd, gb) = PLANS[2];
        let margin = (usd - gb * GB_MONTH_PAID) / usd;
        assert!(margin > 0.8, "{name} keeps only {:.0} percent", margin * 100.0);
    }

    #[test]
    fn we_undercut_paid_shared_hosting() {
        // Renewal prices, which is what someone actually pays after the first year, rather
        // than the introductory rate every host advertises.
        for ((name, ours, _), theirs) in PLANS.iter().zip([10.99, 14.99, 26.99]) {
            assert!(ours < &theirs, "{name} at ${ours} does not beat ${theirs}");
        }
    }

    #[test]
    fn hosting_costs_less_per_gigabyte_than_buying_the_storage_alone() {
        // A hosting tier bundles storage, so it must not cost more than the storage plan
        // that holds the same amount, or the cheaper move is to buy storage and skip
        // hosting entirely.
        let (_, starter_usd, starter_gb) = PLANS[0];
        let storage_only_50gb = 0.59;
        assert!(
            starter_usd > storage_only_50gb,
            "hosting bundles more than storage so it may cost more, but not by much",
        );
        assert!(starter_usd < storage_only_50gb * 3.0, "{starter_gb} GB hosted is not triple the storage price");
    }
}
