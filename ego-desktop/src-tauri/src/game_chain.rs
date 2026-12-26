use crate::dao_chain::Fit;
use crate::drs::Ov;
use crate::ledger::{LedgerBlock, LedgerTx};
use crate::pool_chain::Payout;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub const TX_GAME_CLAIM: &str = "game_claim";
pub const GAME_ADDR: &str = sys_addr!("gamepool00000000000000000000000000000000");
pub const NODELINK: &str = "nodelink";
pub const HOP: &str = "hop";
pub const BATCH: &str = "batch";

const UEGOC: u64 = 1_000_000;
pub const DAY_SECS: i64 = 86_400;
pub const GRACE_SECS: i64 = 600;
pub const CAP_UEGOC: u64 = 50 * UEGOC;
pub const RESERVE_EGOC: u64 = 109_500_000;
pub const FIRST_CEILING_UEGOC: u64 = 100_000 * UEGOC;
pub const CEILING_UEGOC: u64 = 50_000 * UEGOC;
pub const FIRST_PLAYERS: u64 = 100;
pub const MAINNET_FROM_HEIGHT: u64 = 1;
pub const POINTS_PER_EGOC: u64 = 100;
pub const MIN_BALANCE_UEGOC: u64 = 100 * UEGOC;
pub const MIN_PAYOUT_UEGOC: u64 = 100_000;
pub const CLAIMS_PER_DAY: u32 = 300;
pub const MAX_BODY_BYTES: usize = 48 * 1024;
pub const MAX_CLAIMS_PER_BLOCK: usize = 400;
pub const MAX_WINS_PER_CLAIM: usize = 20;
pub const LEVEL_RULES: &str = "nodelink/v2";
pub const MAX_LEVELS: u32 = 5_000;
pub const LEVELS_AHEAD: u32 = 5;
const BONUS_PER_DAY: u64 = 10;
const MAX_BONUS_DAYS: u64 = 5;
pub const HOP_RULES: &str = "blockhop/v1";
pub const HOP_MAX_TICKS: u64 = 120 * 60 * 20;
pub const MAX_HOP_TICKS_PER_BLOCK: u64 = 40 * HOP_MAX_TICKS;
pub const HOP_SLACK_TICKS: u64 = 120 * 10;
pub const HOP_WINDOW_SECS: i64 = 30 * 60;
pub const SEED_RING: u64 = 4_096;
const TOP_KEEP: usize = 10;
const KEEP_DAYS: u64 = 8;
pub const HOLD_SECS: i64 = DAY_SECS;
pub const START_EARLY_UEGOC: u64 = 30 * UEGOC;
pub const START_LATER_UEGOC: u64 = 15 * UEGOC;
pub const START_EARLY_PLAYERS: u64 = 100;
pub const START_TOTAL_UEGOC: u64 = 105 * UEGOC;
pub const STARTS_PER_DAY: u64 = 500;
pub const START_KEY_MAINNET: &str = "6624b49bcc241330b0b0f6afbb8f72f817b7c946abca1262cd745677ca398023";
const START_DOMAIN: &str = "ego/game-start/v1";
const STARTS_EVER_KEY: &[u8] = b"n2game:start:ever";
const HOLD_PREFIX: &[u8] = b"n2game:hold:";
const MEMO_DOMAIN: &[u8] = b"ego/game-claim/v1:";

const PLAYER_PREFIX: &[u8] = b"n2game:p:";
const HOP_EVER_KEY: &[u8] = b"n2game:hopever";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Win {
    pub level: u32,
    pub moves: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub game: String,
    pub day: u64,
    #[serde(default)]
    pub level: u32,
    #[serde(default)]
    pub moves: String,
    #[serde(default)]
    pub from: u64,
    #[serde(default)]
    pub packed: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wins: Vec<Win>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pass: String,
}

impl Claim {
    pub fn links(&self) -> Vec<Win> {
        match self.game.as_str() {
            NODELINK => vec![Win { level: self.level, moves: self.moves.clone() }],
            BATCH => self.wins.clone(),
            _ => Vec::new(),
        }
    }

    pub fn games(&self) -> u32 {
        if self.game == BATCH {
            self.wins.len() as u32
        } else {
            1
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Solve {
    pub level: u32,
    pub points: u64,
    pub stars: u8,
    pub taps: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Player {
    #[serde(default)]
    pub day: u64,
    #[serde(default)]
    pub levels: Vec<Solve>,
    #[serde(default)]
    pub hop_points: u64,
    #[serde(default)]
    pub hop_runs: u32,
    #[serde(default)]
    pub hop_best: u64,
    #[serde(default)]
    pub owed: u64,
    #[serde(default)]
    pub claims: u32,
    #[serde(default)]
    pub last: u64,
    #[serde(default)]
    pub mask: u32,
    #[serde(default)]
    pub hop_used: Vec<u64>,
    #[serde(default)]
    pub hop_ever: u64,
    #[serde(default)]
    pub hop_ever_day: u64,
    #[serde(default)]
    pub start_cap: u64,
    #[serde(default)]
    pub start_left: u64,
    #[serde(default)]
    pub grown: bool,
    #[serde(default)]
    pub wait_since: i64,
    #[serde(default)]
    pub wait_today: u64,
    #[serde(default)]
    pub wait_before: u64,
    #[serde(default)]
    pub reached: u32,
}

impl Player {
    pub fn on(&self, day: u64) -> Player {
        if self.day == day {
            return self.clone();
        }
        Player {
            day,
            last: self.last,
            mask: self.mask,
            hop_used: self.hop_used.clone(),
            hop_ever: self.hop_ever,
            hop_ever_day: self.hop_ever_day,
            start_cap: self.start_cap,
            start_left: self.start_left,
            grown: self.grown,
            wait_since: self.wait_since,
            reached: self.reached,
            wait_before: self.wait_before.saturating_add(self.wait_today),
            ..Player::default()
        }
    }

    pub fn starting(&self) -> bool {
        self.start_cap > 0 && !self.grown && self.start_left >= MIN_PAYOUT_UEGOC
    }

    pub fn cap(&self) -> u64 {
        if self.starting() {
            self.start_cap.min(CAP_UEGOC)
        } else {
            CAP_UEGOC
        }
    }

    pub fn waiting(&self) -> u64 {
        self.wait_before.saturating_add(self.wait_today)
    }

    pub fn points(&self) -> u64 {
        self.levels.iter().map(|s| s.points).sum::<u64>().saturating_add(self.hop_points)
    }

    pub fn played(&self, day: u64) -> bool {
        if self.mask == 0 || day > self.last {
            return false;
        }
        let k = self.last - day;
        k < 32 && (self.mask >> k) & 1 == 1
    }

    pub fn mark(&mut self, day: u64) {
        if self.mask == 0 || day > self.last {
            let shift = if self.mask == 0 { 32 } else { day - self.last };
            self.mask = if shift >= 32 { 1 } else { (self.mask << shift) | 1 };
            self.last = day;
        } else if self.last - day < 32 {
            self.mask |= 1 << (self.last - day);
        }
    }

    pub fn streak(&self, day: u64) -> u64 {
        let mut s = 0;
        while s < 31 && day > s && self.played(day - 1 - s) {
            s += 1;
        }
        s
    }

    pub fn bonus_pct(&self, day: u64) -> u64 {
        self.streak(day).min(MAX_BONUS_DAYS) * BONUS_PER_DAY
    }

    pub fn best_of(&self, level: u32) -> Option<&Solve> {
        self.levels.iter().find(|s| s.level == level)
    }

    pub fn solved_to(&self) -> u32 {
        self.levels.iter().map(|s| s.level + 1).max().unwrap_or(0)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedBlock {
    pub height: u64,
    pub hash: String,
    pub ts: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    pub claim: Claim,
    pub points: u64,
    pub stars: u8,
    pub taps: u32,
    pub metres: u64,
    pub ticks: u64,
    pub solves: Vec<Solve>,
}

pub fn active_at(ov: &Ov, height: u64) -> bool {
    if crate::net::is_mainnet() {
        return height >= MAINNET_FROM_HEIGHT;
    }
    crate::rule_switch::active_at(ov, crate::rule_switch::GAME_SWITCH, height)
}

pub fn payer() -> &'static str {
    if crate::pool_chain::active() {
        GAME_ADDR
    } else {
        crate::chain_db::ECOSYSTEM_ADDR
    }
}

pub fn reserve_uegoc() -> u64 {
    RESERVE_EGOC * UEGOC
}

pub fn ceiling(ov: &Ov) -> u64 {
    if players_ever(ov) < FIRST_PLAYERS {
        FIRST_CEILING_UEGOC
    } else {
        CEILING_UEGOC
    }
}

pub fn ceiling_left(ov: &Ov, day: u64) -> u64 {
    ceiling(ov).saturating_sub(pot_spent(ov, day))
}

pub fn is_claim(tx: &LedgerTx) -> bool {
    tx.tx_type == TX_GAME_CLAIM
}

pub fn claim_memo(body: &str) -> String {
    let mut m = MEMO_DOMAIN.to_vec();
    m.extend_from_slice(body.as_bytes());
    format!("game:{}", &blake3::hash(&m).to_hex()[..32])
}

pub fn day_of(ts: i64) -> u64 {
    ts.div_euclid(DAY_SECS).max(0) as u64
}

pub fn day_ok(day: u64, at: i64) -> bool {
    let today = day_of(at);
    day == today || (day + 1 == today && at - today as i64 * DAY_SECS < GRACE_SECS)
}

pub fn coins_for(points: u64) -> u64 {
    points.saturating_mul(UEGOC) / POINTS_PER_EGOC
}

fn player_key(addr: &str) -> Vec<u8> {
    [PLAYER_PREFIX, addr.as_bytes()].concat()
}

fn pot_key(day: u64) -> Vec<u8> {
    format!("n2game:pot:{day:010}").into_bytes()
}

fn top_key(day: u64) -> Vec<u8> {
    format!("n2game:top:{day:010}").into_bytes()
}

fn hop_top_key(day: u64) -> Vec<u8> {
    format!("n2game:hoptop:{day:010}").into_bytes()
}

fn count_key(what: &str, day: u64) -> Vec<u8> {
    format!("n2game:{what}:{day:010}").into_bytes()
}

const HOP_PLAYERS_EVER_KEY: &[u8] = b"n2game:hopn:ever";
const PLAYERS_EVER_KEY: &[u8] = b"n2game:n:ever";

pub fn players_ever(ov: &Ov) -> u64 {
    read_u64(ov, PLAYERS_EVER_KEY)
}

fn read_u64(ov: &Ov, key: &[u8]) -> u64 {
    ov.get(key).and_then(|v| v.get(..8).and_then(|b| b.try_into().ok()).map(u64::from_le_bytes)).unwrap_or(0)
}

fn add_u64(ov: &mut Ov, key: Vec<u8>, by: u64) {
    if by > 0 {
        let v = read_u64(ov, &key).saturating_add(by);
        ov.put(key, v.to_le_bytes().to_vec());
    }
}

pub fn players_on(ov: &Ov, day: u64) -> u64 {
    read_u64(ov, &count_key("n", day))
}

pub fn points_on(ov: &Ov, day: u64) -> u64 {
    read_u64(ov, &count_key("pts", day))
}

pub fn hop_players_on(ov: &Ov, day: u64) -> u64 {
    read_u64(ov, &count_key("hopn", day))
}

pub fn hop_players_ever(ov: &Ov) -> u64 {
    read_u64(ov, HOP_PLAYERS_EVER_KEY)
}

fn hold_key(addr: &str) -> Vec<u8> {
    [HOLD_PREFIX, addr.as_bytes()].concat()
}

pub fn hold_since(ov: &Ov, addr: &str) -> i64 {
    read_u64(ov, &hold_key(addr)) as i64
}

pub fn held_long(ov: &Ov, addr: &str, at: i64) -> bool {
    let since = hold_since(ov, addr);
    since > 0 && at.saturating_sub(since) >= HOLD_SECS
}

pub fn watch<'a>(ov: &mut Ov, height: u64, touched: impl Iterator<Item = &'a String>, balance: &dyn Fn(&str) -> u64) {
    if !active_at(ov, height) {
        return;
    }
    for addr in touched {
        let key = hold_key(addr);
        if ov.get(&key).is_some() && balance(addr) < MIN_BALANCE_UEGOC {
            ov.del(key);
        }
    }
}

fn start_key() -> &'static str {
    #[cfg(test)]
    {
        tests::START_KEY_TEST
    }
    #[cfg(not(test))]
    {
        if crate::net::is_mainnet() {
            START_KEY_MAINNET
        } else {
            ""
        }
    }
}

pub fn start_message(net: &str, addr: &str) -> String {
    format!("{START_DOMAIN}:{net}:{addr}")
}

pub fn pass_ok(net: &str, addr: &str, pass: &str) -> bool {
    use ed25519_dalek::{Signature, VerifyingKey};
    let Some(key) = hex::decode(start_key()).ok().and_then(|k| <[u8; 32]>::try_from(k).ok()) else { return false };
    let Some(sig) = hex::decode(pass).ok().and_then(|s| <[u8; 64]>::try_from(s).ok()) else { return false };
    VerifyingKey::from_bytes(&key)
        .map(|k| k.verify_strict(start_message(net, addr).as_bytes(), &Signature::from_bytes(&sig)).is_ok())
        .unwrap_or(false)
}

pub fn is_start_claim(tx: &LedgerTx) -> bool {
    is_start_claim_on(crate::net::NAME, tx)
}

fn is_start_claim_on(net: &str, tx: &LedgerTx) -> bool {
    is_claim(tx) && well_formed(tx).map_or(false, |c| !c.pass.is_empty() && pass_ok(net, &tx.from, &c.pass))
}

pub fn starts_ever(ov: &Ov) -> u64 {
    read_u64(ov, STARTS_EVER_KEY)
}

pub fn starts_on(ov: &Ov, day: u64) -> u64 {
    read_u64(ov, &count_key("starts", day))
}

pub fn start_cap(ov: &Ov) -> u64 {
    if starts_ever(ov) < START_EARLY_PLAYERS {
        START_EARLY_UEGOC
    } else {
        START_LATER_UEGOC
    }
}

fn start_fits(ov: &Ov, net: &str, addr: &str, p: &Player, c: &Checked) -> Result<(), String> {
    if c.claim.pass.is_empty() {
        return Ok(());
    }
    if !pass_ok(net, addr, &c.claim.pass) {
        return Err("the new-wallet pass is not valid for this wallet".into());
    }
    if p.start_cap > 0 {
        return Err("this wallet already used its new-wallet pass".into());
    }
    if starts_on(ov, c.claim.day) >= STARTS_PER_DAY {
        return Err("no more new wallets can start today".into());
    }
    if coins_for(c.points) < MIN_PAYOUT_UEGOC || ceiling_left(ov, c.claim.day) < MIN_PAYOUT_UEGOC {
        return Err("a new wallet starts with a win that pays coins".into());
    }
    Ok(())
}

fn seed_key(height: u64) -> Vec<u8> {
    format!("n2game:seed:{:05}", height % SEED_RING).into_bytes()
}

pub fn player(ov: &Ov, addr: &str) -> Player {
    ov.get(&player_key(addr)).and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default()
}

pub fn pot_spent(ov: &Ov, day: u64) -> u64 {
    read_u64(ov, &pot_key(day))
}

fn list(ov: &Ov, key: &[u8]) -> Vec<(String, u64)> {
    ov.get(key).and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default()
}

pub fn top(ov: &Ov, day: u64) -> Vec<(String, u64)> {
    list(ov, &top_key(day))
}

pub fn hop_top(ov: &Ov, day: u64) -> Vec<(String, u64)> {
    list(ov, &hop_top_key(day))
}

pub fn hop_ever(ov: &Ov) -> Vec<(String, u64)> {
    list(ov, HOP_EVER_KEY)
}

pub fn seed_block(ov: &Ov, height: u64) -> Option<SeedBlock> {
    ov.get(&seed_key(height))
        .and_then(|v| serde_json::from_slice::<SeedBlock>(&v).ok())
        .filter(|s| s.height == height)
}

pub fn hop_seed(net: &str, addr: &str, block_hash: &str) -> u64 {
    let d = Sha256::digest(format!("ego/blockhop/v1/{net}/{addr}/{block_hash}").as_bytes());
    u64::from_le_bytes(d[..8].try_into().unwrap_or([0; 8]))
}

pub fn well_formed(tx: &LedgerTx) -> Result<Claim, String> {
    if !is_claim(tx) {
        return Err(format!("{} is not a game claim", tx.tx_type));
    }
    if tx.to != GAME_ADDR || tx.amount != 0 {
        return Err("a game claim is a zero-amount transaction to the game pool".into());
    }
    if tx.call_args.len() > MAX_BODY_BYTES {
        return Err("the game claim is too large".into());
    }
    if tx.memo.as_deref() != Some(claim_memo(&tx.call_args).as_str()) {
        return Err("the game claim's memo does not commit to its moves".into());
    }
    let c: Claim = serde_json::from_str(&tx.call_args).map_err(|e| format!("the game claim cannot be read: {e}"))?;
    match c.game.as_str() {
        NODELINK if c.from == 0 && c.packed.is_empty() && c.wins.is_empty() => Ok(c),
        HOP if c.level == 0 && c.moves.is_empty() && c.wins.is_empty() => Ok(c),
        BATCH if c.level == 0 && c.moves.is_empty() && c.from == 0 && c.packed.is_empty() => {
            let mut seen = HashSet::new();
            if c.wins.is_empty() || c.wins.len() > MAX_WINS_PER_CLAIM {
                return Err(format!("a claim carries 1 to {MAX_WINS_PER_CLAIM} wins"));
            }
            if !c.wins.iter().all(|w| seen.insert(w.level)) {
                return Err("a claim carries each level once".into());
            }
            Ok(c)
        }
        _ => Err(format!("{} is not a game here", c.game)),
    }
}

pub fn check(ov: &Ov, net: &str, tx: &LedgerTx, height: u64, at: i64) -> Result<Checked, String> {
    let c = check_game(ov, net, tx, height, at)?;
    start_fits(ov, net, &tx.from, &player(ov, &tx.from), &c)?;
    Ok(c)
}

fn check_game(ov: &Ov, net: &str, tx: &LedgerTx, height: u64, at: i64) -> Result<Checked, String> {
    let claim = well_formed(tx)?;
    if !day_ok(claim.day, at) {
        return Err("that day is over".into());
    }
    let p = player(ov, &tx.from);
    if p.day > claim.day {
        return Err("that day is over for this wallet".into());
    }
    let today = p.on(claim.day);
    if today.claims.saturating_add(claim.games()) > CLAIMS_PER_DAY {
        return Err(format!("a wallet counts at most {CLAIMS_PER_DAY} games a day"));
    }
    if claim.game != HOP {
        let bonus = today.bonus_pct(claim.day);
        let mut solves = Vec::new();
        for w in claim.links() {
            if w.level >= MAX_LEVELS {
                return Err("no such level".into());
            }
            let level = nodelink::level(net, claim.day, w.level);
            let moves = STANDARD.decode(&w.moves).map_err(|_| "the moves are not base64")?;
            let taps = nodelink::replay(&level, &moves).ok_or("those moves do not connect every node")?;
            let stars = nodelink::stars_for(taps, level.par);
            let points = nodelink::points_for(level.tiles.len() as u64, stars, bonus);
            solves.push(Solve { level: w.level, points, stars, taps });
        }
        return Ok(Checked {
            points: solves.iter().map(|s| s.points).sum(),
            stars: solves.iter().map(|s| s.stars).max().unwrap_or(0),
            taps: solves.iter().map(|s| s.taps).sum(),
            metres: 0,
            ticks: 0,
            solves,
            claim,
        });
    }
    if claim.from >= height {
        return Err("the run starts at a block that is not there yet".into());
    }
    let seed = seed_block(ov, claim.from).ok_or("the run's starting block is too old or unknown")?;
    let elapsed = at.saturating_sub(seed.ts);
    if elapsed > HOP_WINDOW_SECS {
        return Err("the run's starting block is too old".into());
    }
    if p.hop_used.contains(&claim.from) {
        return Err("that run was already counted".into());
    }
    let runs = hop::unpack(&claim.packed, HOP_MAX_TICKS as usize).ok_or("those moves are not a Block Hop run")?;
    let ticks = hop::ticks_of(&runs).ok_or("those moves are not a Block Hop run")?;
    if ticks > HOP_MAX_TICKS {
        return Err("that run is too long".into());
    }
    if ticks > (elapsed.max(0) as u64).saturating_mul(hop::TICK_RATE).saturating_add(HOP_SLACK_TICKS) {
        return Err("that run is longer than the time since it started".into());
    }
    let metres = hop::replayed_metres(hop_seed(net, &tx.from, &seed.hash), &claim.packed, &runs);
    if metres == 0 {
        return Err("that run climbed nothing".into());
    }
    Ok(Checked { claim, points: metres, stars: 0, taps: 0, metres, ticks, solves: Vec::new() })
}

pub fn admit(tx: &LedgerTx) -> Result<(), String> {
    if !is_claim(tx) {
        return Ok(());
    }
    let ov = Ov::new(crate::chain_db::global_db());
    let next = crate::chain_db::local_chain_height().saturating_add(1);
    if !active_at(&ov, next) {
        return Err("game claims are not switched on in the network yet".into());
    }
    check(&ov, crate::net::NAME, tx, next, chrono::Utc::now().timestamp()).map(|_| ())
}

pub struct Planner {
    senders: HashSet<String>,
    hop_ticks: u64,
}

impl Planner {
    pub fn new() -> Self {
        Self { senders: HashSet::new(), hop_ticks: 0 }
    }

    pub fn fit(&mut self, ov: &Ov, tx: &LedgerTx, height: u64, at: i64) -> Fit {
        self.fit_on(ov, crate::net::NAME, tx, height, at)
    }

    pub fn fit_on(&mut self, ov: &Ov, net: &str, tx: &LedgerTx, height: u64, at: i64) -> Fit {
        if !is_claim(tx) {
            return Fit::Yes;
        }
        if !active_at(ov, height) {
            return Fit::Never("game claims are not switched on in the network yet".into());
        }
        if self.senders.contains(&tx.from) {
            return Fit::Later("one game claim per wallet in a block".into());
        }
        if self.senders.len() >= MAX_CLAIMS_PER_BLOCK {
            return Fit::Later("the block is full of game claims".into());
        }
        let c = match check(ov, net, tx, height, at) {
            Ok(c) => c,
            Err(e) => return Fit::Never(e),
        };
        if self.hop_ticks.saturating_add(c.ticks) > MAX_HOP_TICKS_PER_BLOCK {
            return Fit::Later("the block is full of Block Hop runs".into());
        }
        self.hop_ticks += c.ticks;
        self.senders.insert(tx.from.clone());
        Fit::Yes
    }
}

pub fn validate(ov: &Ov, block: &LedgerBlock, txs: &[LedgerTx]) -> Result<(), String> {
    validate_on(ov, crate::net::NAME, block, txs)
}

pub fn validate_on(ov: &Ov, net: &str, block: &LedgerBlock, txs: &[LedgerTx]) -> Result<(), String> {
    let claims: Vec<&LedgerTx> = txs.iter().filter(|t| is_claim(t)).collect();
    let Some(first) = claims.first() else { return Ok(()) };
    if !active_at(ov, block.height) {
        return Err(format!("game claim {} refused: game claims are not switched on yet", first.hash));
    }
    if claims.len() > MAX_CLAIMS_PER_BLOCK {
        return Err(format!("block {} carries more than {MAX_CLAIMS_PER_BLOCK} game claims", block.height));
    }
    let mut senders = HashSet::new();
    let mut hop_ticks = 0u64;
    for tx in claims {
        if !senders.insert(tx.from.as_str()) {
            return Err(format!("block {} carries two game claims from {}", block.height, tx.from));
        }
        let c = check(ov, net, tx, block.height, block.timestamp).map_err(|e| format!("game claim {} refused: {e}", tx.hash))?;
        hop_ticks = hop_ticks.saturating_add(c.ticks);
        if hop_ticks > MAX_HOP_TICKS_PER_BLOCK {
            return Err(format!("block {} carries more Block Hop play than a block may", block.height));
        }
    }
    Ok(())
}

fn bump(list: &mut Vec<(String, u64)>, addr: &str, value: u64) {
    list.retain(|(a, _)| a != addr);
    if value > 0 {
        list.push((addr.to_string(), value));
    }
    list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    list.truncate(TOP_KEEP);
}

fn put_list(ov: &mut Ov, key: Vec<u8>, list: &[(String, u64)]) {
    ov.put(key, serde_json::to_vec(list).unwrap_or_default());
}

fn open_day(ov: &mut Ov, day: u64) {
    if ov.get(&top_key(day)).is_some() || day < KEEP_DAYS {
        return;
    }
    let old = day - KEEP_DAYS;
    ov.del(top_key(old));
    ov.del(hop_top_key(old));
    ov.del(pot_key(old));
    for what in ["n", "pts", "hopn", "starts"] {
        ov.del(count_key(what, old));
    }
}

pub fn record_seed(ov: &mut Ov, block: &LedgerBlock) {
    let s = SeedBlock { height: block.height, hash: block.hash.clone(), ts: block.timestamp };
    ov.put(seed_key(block.height), serde_json::to_vec(&s).unwrap_or_default());
}

pub fn settle(ov: &mut Ov, block: &LedgerBlock, txs: &[&LedgerTx], held_before: &dyn Fn(&str) -> u64, balance: &dyn Fn(&str) -> u64) -> Vec<Payout> {
    settle_on(ov, crate::net::NAME, block, txs, held_before, balance)
}

fn pay(ov: &mut Ov, addr: &str, p: &mut Player, at: i64, rich: bool, room: u64) -> u64 {
    let mut since = hold_since(ov, addr);
    if rich && since <= 0 {
        let won_it = p.start_cap > 0 && !p.grown && p.start_left < MIN_PAYOUT_UEGOC;
        since = if won_it { at.saturating_sub(HOLD_SECS) } else { at }.max(1);
        ov.put(hold_key(addr), (since as u64).to_le_bytes().to_vec());
    }
    if p.waiting() > 0 && p.wait_since != since {
        p.owed = p.owed.saturating_sub(p.wait_today);
        p.wait_today = 0;
        p.wait_before = 0;
        p.wait_since = 0;
    }
    let aged = rich && at.saturating_sub(since) >= HOLD_SECS;
    if aged && p.start_cap > 0 {
        p.grown = true;
    }
    let due = coins_for(p.points()).min(p.cap()).saturating_sub(p.owed);
    if aged {
        let paid = due.saturating_add(p.waiting()).min(room);
        if paid < MIN_PAYOUT_UEGOC {
            return 0;
        }
        let before = paid.min(p.wait_before);
        let today = (paid - before).min(p.wait_today);
        p.wait_before -= before;
        p.wait_today -= today;
        p.owed += paid - before - today;
        return paid;
    }
    if p.starting() {
        let paid = due.min(p.start_left).min(room);
        if paid < MIN_PAYOUT_UEGOC {
            return 0;
        }
        p.owed += paid;
        p.start_left -= paid;
        return paid;
    }
    if rich && due >= MIN_PAYOUT_UEGOC {
        p.owed += due;
        p.wait_today += due;
        p.wait_since = since;
    }
    0
}

pub fn settle_on(
    ov: &mut Ov,
    net: &str,
    block: &LedgerBlock,
    txs: &[&LedgerTx],
    held_before: &dyn Fn(&str) -> u64,
    balance: &dyn Fn(&str) -> u64,
) -> Vec<Payout> {
    if !active_at(ov, block.height) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut left = balance(payer());
    let mut done = HashSet::new();
    for tx in txs.iter().filter(|t| is_claim(t)) {
        if !done.insert(tx.from.clone()) {
            continue;
        }
        let Ok(c) = check(ov, net, tx, block.height, block.timestamp) else { continue };
        let day = c.claim.day;
        let mut p = player(ov, &tx.from).on(day);
        let (points_before, runs_before, ever_before) = (p.points(), p.hop_runs, p.hop_ever);
        if p.claims == 0 {
            add_u64(ov, count_key("n", day), 1);
        }
        if p.mask == 0 {
            add_u64(ov, PLAYERS_EVER_KEY.to_vec(), 1);
        }
        p.claims += c.claim.games();
        p.mark(day);
        if c.claim.game != HOP {
            for won in &c.solves {
                if p.best_of(won.level).map_or(true, |b| won.points > b.points) {
                    p.levels.retain(|s| s.level != won.level);
                    p.levels.push(won.clone());
                }
            }
            p.levels.sort_by_key(|s| s.level);
            p.reached = p.reached.max(p.solved_to());
        } else {
            p.hop_points = p.hop_points.saturating_add(c.metres);
            p.hop_runs += 1;
            p.hop_best = p.hop_best.max(c.metres);
            let floor = block.height.saturating_sub(SEED_RING);
            p.hop_used.retain(|h| *h > floor);
            p.hop_used.push(c.claim.from);
            if c.metres > p.hop_ever {
                p.hop_ever = c.metres;
                p.hop_ever_day = day;
            }
        }
        add_u64(ov, count_key("pts", day), p.points().saturating_sub(points_before));
        if runs_before == 0 && p.hop_runs > 0 {
            add_u64(ov, count_key("hopn", day), 1);
        }
        if ever_before == 0 && p.hop_ever > 0 {
            add_u64(ov, HOP_PLAYERS_EVER_KEY.to_vec(), 1);
        }
        if !c.claim.pass.is_empty() {
            p.start_cap = start_cap(ov);
            p.start_left = START_TOTAL_UEGOC;
            add_u64(ov, STARTS_EVER_KEY.to_vec(), 1);
            add_u64(ov, count_key("starts", day), 1);
        }
        let spent = pot_spent(ov, day);
        let room = left.min(ceiling(ov).saturating_sub(spent));
        let paid = pay(ov, &tx.from, &mut p, block.timestamp, held_before(&tx.from) >= MIN_BALANCE_UEGOC, room);
        if paid > 0 {
            left -= paid;
            ov.put(pot_key(day), (spent + paid).to_le_bytes().to_vec());
            out.push(Payout { from: payer().to_string(), to: tx.from.clone(), amount: paid, grant: tx.hash.clone() });
        }
        open_day(ov, day);
        let mut t = top(ov, day);
        bump(&mut t, &tx.from, p.points());
        put_list(ov, top_key(day), &t);
        if c.claim.game == HOP {
            let mut h = hop_top(ov, day);
            bump(&mut h, &tx.from, p.hop_best);
            put_list(ov, hop_top_key(day), &h);
            let mut e = hop_ever(ov);
            bump(&mut e, &tx.from, p.hop_ever);
            put_list(ov, HOP_EVER_KEY.to_vec(), &e);
        }
        ov.put(player_key(&tx.from), serde_json::to_vec(&p).unwrap_or_default());
        tracing::info!("[Game] {} {} day {day}: {} points, {} uEGOC owed", tx.from, c.claim.game, p.points(), p.owed);
    }
    record_seed(ov, block);
    out
}

fn rows(list: &[(String, u64)]) -> Vec<serde_json::Value> {
    list.iter().map(|(a, v)| serde_json::json!({ "address": a, "value": v })).collect()
}

pub fn view(ov: &Ov, net: &str, addr: &str, height: u64, now: i64, pool_uegoc: u64) -> serde_json::Value {
    let day = day_of(now);
    let p = player(ov, addr);
    let today = p.on(day);
    let seed = seed_block(ov, height);
    serde_json::json!({
        "on": active_at(ov, height.saturating_add(1)),
        "net": net,
        "day": day,
        "level_rules": LEVEL_RULES,
        "level_count": (today.solved_to() + LEVELS_AHEAD).max(nodelink::SIZES.len() as u32).min(MAX_LEVELS),
        "hop_rules": HOP_RULES,
        "pool": payer(),
        "pool_uegoc": pool_uegoc,
        "pot_uegoc": 0,
        "spent_uegoc": pot_spent(ov, day),
        "ceiling_uegoc": ceiling(ov),
        "ceiling_left_uegoc": ceiling_left(ov, day),
        "players_ever": players_ever(ov),
        "cap_uegoc": CAP_UEGOC,
        "points_per_egoc": POINTS_PER_EGOC,
        "min_balance_uegoc": MIN_BALANCE_UEGOC,
        "min_payout_uegoc": MIN_PAYOUT_UEGOC,
        "claims_per_day": CLAIMS_PER_DAY,
        "wins_per_claim": MAX_WINS_PER_CLAIM,
        "hop_max_ticks": HOP_MAX_TICKS,
        "seed": seed,
        "me": {
            "address": addr,
            "points": today.points(),
            "owed_uegoc": today.owed,
            "cap_left_uegoc": today.cap().saturating_sub(today.owed),
            "claims": today.claims,
            "streak": p.streak(day),
            "bonus_pct": p.bonus_pct(day),
            "levels": today.levels,
            "reached": p.reached,
            "hop": { "points": today.hop_points, "runs": today.hop_runs, "best": today.hop_best, "ever": p.hop_ever, "ever_day": p.hop_ever_day },
        },
        "top": rows(&top(ov, day)),
        "yesterday": rows(&top(ov, day.saturating_sub(1))),
        "hop_top": rows(&hop_top(ov, day)),
        "hop_ever": rows(&hop_ever(ov)),
        "day_info": day_info(ov, net, addr, height, now, pool_uegoc),
        "top_info": top_info(ov, day),
        "hop_top_info": hop_top_info(ov, addr, day),
    })
}

pub fn level_count(p: &Player) -> u32 {
    (p.solved_to() + LEVELS_AHEAD).max(nodelink::SIZES.len() as u32).min(MAX_LEVELS)
}

pub fn me_info(ov: &Ov, addr: &str, day: u64, now: i64) -> serde_json::Value {
    let p = player(ov, addr);
    let t = p.on(day);
    let since = hold_since(ov, addr);
    let held = held_long(ov, addr, now);
    let rank = top(ov, day).iter().position(|(a, _)| a == addr).map(|i| i + 1);
    let levels: serde_json::Map<String, serde_json::Value> = t
        .levels
        .iter()
        .map(|s| (s.level.to_string(), serde_json::json!({ "points": s.points, "stars": s.stars, "taps": s.taps })))
        .collect();
    serde_json::json!({
        "address": addr,
        "rank": rank,
        "points": t.points(),
        "streak": p.streak(day),
        "bonus_pct": p.bonus_pct(day),
        "est_uegoc": t.owed,
        "earned_uegoc": t.owed,
        "cap_uegoc": t.cap(),
        "cap_left_uegoc": t.cap().saturating_sub(t.owed),
        "start": if t.starting() { serde_json::json!({ "cap_uegoc": t.start_cap, "left_uegoc": t.start_left }) } else { serde_json::Value::Null },
        "started": t.start_cap > 0,
        "held": held,
        "hold_until": if since > 0 && !held { serde_json::json!(since + HOLD_SECS) } else { serde_json::Value::Null },
        "waiting_uegoc": if t.wait_since == since { t.waiting() } else { 0 },
        "levels": levels,
        "reached": p.reached,
        "history": [],
    })
}

pub fn day_info(ov: &Ov, net: &str, addr: &str, height: u64, now: i64, pool_uegoc: u64) -> serde_json::Value {
    let day = day_of(now);
    let spent = pot_spent(ov, day);
    serde_json::json!({
        "net": net,
        "mode": "chain",
        "open": active_at(ov, height.saturating_add(1)),
        "opens_at": 0,
        "day": day,
        "ends_at": (day as i64 + 1) * DAY_SECS,
        "game_wallet": payer(),
        "pot_uegoc": 0,
        "left_uegoc": pool_uegoc.min(ceiling(ov).saturating_sub(spent)),
        "paid_uegoc": spent,
        "pool_uegoc": pool_uegoc,
        "ceiling_uegoc": ceiling(ov),
        "players_ever": players_ever(ov),
        "cap_uegoc": CAP_UEGOC,
        "points_per_egoc": POINTS_PER_EGOC,
        "min_balance_uegoc": MIN_BALANCE_UEGOC,
        "hold_hours": HOLD_SECS / 3_600,
        "start": {
            "on": !start_key().is_empty() && starts_on(ov, day) < STARTS_PER_DAY,
            "cap_uegoc": start_cap(ov),
            "early_left": START_EARLY_PLAYERS.saturating_sub(starts_ever(ov)),
        },
        "players": players_on(ov, day),
        "total_points": points_on(ov, day),
        "unlimited": true,
        "level_rules": LEVEL_RULES,
        "level_count": level_count(&player(ov, addr).on(day)),
        "me": if addr.is_empty() { serde_json::Value::Null } else { me_info(ov, addr, day, now) },
    })
}

pub fn top_info(ov: &Ov, day: u64) -> serde_json::Value {
    let rows = |l: Vec<(String, u64)>| -> Vec<serde_json::Value> { l.into_iter().map(|(a, v)| serde_json::json!({ "address": a, "points": v })).collect() };
    serde_json::json!({ "day": day, "top": rows(top(ov, day)), "yesterday": rows(top(ov, day.saturating_sub(1))) })
}

pub fn hop_top_info(ov: &Ov, addr: &str, day: u64) -> serde_json::Value {
    let today = hop_top(ov, day);
    let ever = hop_ever(ov);
    let place = |l: &[(String, u64)]| -> serde_json::Value {
        match l.iter().position(|(a, _)| a == addr) {
            Some(i) if !addr.is_empty() => serde_json::json!({ "rank": i + 1, "metres": l[i].1 }),
            _ => serde_json::Value::Null,
        }
    };
    let rows = |l: &[(String, u64)]| -> Vec<serde_json::Value> { l.iter().map(|(a, v)| serde_json::json!({ "address": a, "metres": v })).collect() };
    serde_json::json!({
        "day": day,
        "players_today": hop_players_on(ov, day),
        "players_ever": hop_players_ever(ov),
        "today": rows(&today),
        "ever": rows(&ever),
        "me": { "today": place(&today), "ever": place(&ever) },
    })
}

#[derive(Debug, Clone)]
pub struct Preview {
    pub checked: Checked,
    pub paid: u64,
    pub improved: bool,
    pub coins: Option<&'static str>,
}

pub fn preview(ov: &mut Ov, net: &str, tx: &LedgerTx, height: u64, now: i64, held_before: &dyn Fn(&str) -> u64, balance: &dyn Fn(&str) -> u64) -> Result<Preview, String> {
    let c = check(ov, net, tx, height, now)?;
    let prior = player(ov, &tx.from).on(c.claim.day);
    let improved = c.claim.game == HOP || c.solves.iter().any(|s| prior.best_of(s.level).map_or(true, |b| s.points > b.points));
    let block = LedgerBlock { height, timestamp: now, ..LedgerBlock::default() };
    let paid: u64 = settle_on(ov, net, &block, &[tx], held_before, balance).iter().map(|p| p.amount).sum();
    let after = player(ov, &tx.from).on(c.claim.day);
    let coins = if paid > 0 {
        None
    } else if after.waiting() > 0 && !held_long(ov, &tx.from, now) {
        Some("holding")
    } else if after.owed >= after.cap() {
        Some("cap_reached")
    } else if balance(payer()) < MIN_PAYOUT_UEGOC {
        Some("pool_empty")
    } else if ceiling_left(ov, c.claim.day) < MIN_PAYOUT_UEGOC {
        Some("day_limit")
    } else if held_before(&tx.from) < MIN_BALANCE_UEGOC {
        Some("low_balance")
    } else {
        None
    };
    Ok(Preview { checked: c, paid, improved, coins })
}

pub fn view_now(addr: &str) -> serde_json::Value {
    let ov = Ov::new(crate::chain_db::global_db());
    let height = crate::chain_db::local_chain_height();
    view(&ov, crate::net::NAME, addr, height, chrono::Utc::now().timestamp(), crate::chain_db::balance_of(payer()))
}

pub mod nodelink {
    use sha2::{Digest, Sha256};

    pub const SIZES: [(usize, usize); 10] = [(4, 4), (5, 5), (5, 5), (5, 6), (6, 6), (6, 7), (6, 8), (7, 8), (7, 8), (7, 9)];
    pub const MORE_SIZES: [(usize, usize); 7] = [(6, 8), (7, 8), (6, 7), (7, 9), (7, 8), (6, 8), (7, 9)];
    const DIRS: [(u8, i32, i32, u8); 4] = [(1, 0, -1, 4), (2, 1, 0, 8), (4, 0, 1, 1), (8, -1, 0, 2)];
    const STAR_TENTHS: [u64; 4] = [0, 10, 12, 15];

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Level {
        pub w: usize,
        pub h: usize,
        pub hub: usize,
        pub tiles: Vec<u8>,
        pub par: u32,
        pub answer: Vec<u8>,
    }

    pub fn rotate(m: u8) -> u8 {
        ((m << 1) | (m >> 3)) & 15
    }

    fn degree(m: u8) -> u32 {
        (m & 15).count_ones()
    }

    fn neighbor(i: usize, d: usize, w: usize, h: usize) -> Option<usize> {
        let x = (i % w) as i32 + DIRS[d].1;
        let y = (i / w) as i32 + DIRS[d].2;
        (x >= 0 && x < w as i32 && y >= 0 && y < h as i32).then(|| y as usize * w + x as usize)
    }

    struct Rand {
        label: String,
        counter: u64,
        block: [u8; 32],
        at: usize,
    }

    impl Rand {
        fn new(label: String) -> Self {
            Self { label, counter: 0, block: [0; 32], at: 32 }
        }

        fn below(&mut self, n: usize) -> usize {
            if self.at + 4 > 32 {
                self.block = Sha256::digest(format!("{}/{}", self.label, self.counter).as_bytes()).into();
                self.counter += 1;
                self.at = 0;
            }
            let v = u32::from_le_bytes(self.block[self.at..self.at + 4].try_into().unwrap_or([0; 4]));
            self.at += 4;
            v as usize % n
        }
    }

    fn lit(tiles: &[u8], w: usize, h: usize, hub: usize) -> Vec<bool> {
        let mut on = vec![false; tiles.len()];
        let mut stack = vec![hub];
        on[hub] = true;
        while let Some(i) = stack.pop() {
            for d in 0..4 {
                if tiles[i] & DIRS[d].0 == 0 {
                    continue;
                }
                let Some(j) = neighbor(i, d, w, h) else { continue };
                if on[j] || tiles[j] & DIRS[d].3 == 0 {
                    continue;
                }
                on[j] = true;
                stack.push(j);
            }
        }
        on
    }

    pub fn solved(tiles: &[u8], w: usize, h: usize, hub: usize) -> bool {
        for i in 0..tiles.len() {
            for d in 0..4 {
                if tiles[i] & DIRS[d].0 == 0 {
                    continue;
                }
                match neighbor(i, d, w, h) {
                    Some(j) if tiles[j] & DIRS[d].3 != 0 => {}
                    _ => return false,
                }
            }
        }
        lit(tiles, w, h, hub).into_iter().all(|b| b)
    }

    pub fn taps_between(from: u8, to: u8) -> u32 {
        let mut m = from;
        for k in 0..4 {
            if m == to {
                return k;
            }
            m = rotate(m);
        }
        0
    }

    pub fn make(label: String, w: usize, h: usize) -> Level {
        let mut rand = Rand::new(label);
        let n = w * h;
        let hub = (h / 2) * w + w / 2;
        let mut answer = vec![0u8; n];
        let mut in_tree = vec![false; n];
        in_tree[hub] = true;
        let mut frontier: Vec<(usize, usize)> = Vec::new();
        let grow = |c: usize, in_tree: &[bool], frontier: &mut Vec<(usize, usize)>| {
            for d in 0..4 {
                if let Some(t) = neighbor(c, d, w, h) {
                    if !in_tree[t] {
                        frontier.push((c, d));
                    }
                }
            }
        };
        grow(hub, &in_tree, &mut frontier);
        for _ in 1..n {
            frontier.retain(|&(c, d)| neighbor(c, d, w, h).map_or(false, |t| !in_tree[t]));
            let low: Vec<(usize, usize)> = frontier.iter().copied().filter(|&(c, _)| degree(answer[c]) < 3).collect();
            let pool = if low.is_empty() { frontier.clone() } else { low };
            let (c, d) = pool[rand.below(pool.len())];
            let Some(t) = neighbor(c, d, w, h) else { continue };
            answer[c] |= DIRS[d].0;
            answer[t] |= DIRS[d].3;
            in_tree[t] = true;
            grow(t, &in_tree, &mut frontier);
        }
        let mut tiles;
        loop {
            tiles = answer
                .iter()
                .map(|&m| {
                    let mut x = m;
                    for _ in 0..rand.below(4) {
                        x = rotate(x);
                    }
                    x
                })
                .collect::<Vec<u8>>();
            if !solved(&tiles, w, h, hub) {
                break;
            }
        }
        let par = tiles.iter().zip(&answer).map(|(&m, &a)| taps_between(m, a)).sum();
        Level { w, h, hub, tiles, par, answer }
    }

    pub fn size_at(i: u32) -> (usize, usize) {
        let i = i as usize;
        if i < SIZES.len() {
            SIZES[i]
        } else {
            MORE_SIZES[(i - SIZES.len()) % MORE_SIZES.len()]
        }
    }

    pub fn level(net: &str, day: u64, i: u32) -> Level {
        let (w, h) = size_at(i);
        make(format!("ego/nodelink/v2/{net}/{day}/{i}"), w, h)
    }

    pub fn replay(level: &Level, moves: &[u8]) -> Option<u32> {
        let n = level.tiles.len();
        if moves.is_empty() || moves.len() > n * 4 + 200 {
            return None;
        }
        let mut tiles = level.tiles.clone();
        for &i in moves {
            let i = i as usize;
            if i >= n {
                return None;
            }
            tiles[i] = rotate(tiles[i]);
        }
        solved(&tiles, level.w, level.h, level.hub).then_some(moves.len() as u32)
    }

    pub fn stars_for(taps: u32, par: u32) -> u8 {
        let three = par + 4.max(par.div_ceil(2));
        let two = par + 8.max(par);
        if taps <= three {
            3
        } else if taps <= two {
            2
        } else {
            1
        }
    }

    pub fn points_for(tiles: u64, stars: u8, bonus_pct: u64) -> u64 {
        let n = tiles * 10 * STAR_TENTHS[stars as usize % 4] * (100 + bonus_pct);
        (n + 500) / 1000
    }
}

pub mod hop {
    use std::collections::HashMap;
    use std::sync::Mutex;

    pub const TICK_RATE: u64 = 120;
    const DT: f64 = 1.0 / 120.0;
    pub const WIDTH: f64 = 360.0;
    pub const BALL_R: f64 = 11.0;
    const GRAVITY: f64 = 1900.0;
    const BOUNCE: f64 = 940.0;
    const MAX_SPEED_X: f64 = 470.0;
    const BAR_H: f64 = 6.0;
    const GRACE_TICKS: u64 = 180;
    const MAX_LAG: f64 = 620.0;
    const FALL_DEPTH: f64 = 320.0;
    const UNITS_PER_METRE: f64 = 30.0;
    const FADE_TICKS: i64 = 54;
    const SHIELD_TICKS: u64 = 720;
    const STAR_R: f64 = 13.0;
    const DRIFT: f64 = 0.9591894571091382;
    const FOLLOW: f64 = 10.0 / 120.0;
    const MAX_RISE: f64 = 110.0;

    pub struct SplitMix(u64);

    impl SplitMix {
        pub fn new(seed: u64) -> Self {
            SplitMix(seed)
        }

        pub fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        pub fn double(&mut self, low: f64, high: f64) -> f64 {
            let unit = (self.next() >> 11) as f64 / 9007199254740992.0;
            low + (high - low) * unit
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    pub enum Kind {
        Plain,
        Moving,
        Crumbling,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Death {
        Spikes,
        Bar,
        Fell,
    }

    #[derive(Debug, Clone)]
    pub struct Block {
        pub id: u64,
        pub x: f64,
        pub y: f64,
        pub w: f64,
        pub kind: Kind,
        pub vx: f64,
        pub spikes: Option<(f64, f64)>,
        pub fading: Option<u64>,
    }

    #[derive(Debug, Clone)]
    pub struct Bar {
        pub id: u64,
        pub x0: f64,
        pub x1: f64,
        pub y: f64,
        pub fading: Option<u64>,
    }

    #[derive(Debug, Clone)]
    pub struct Star {
        pub id: u64,
        pub x: f64,
        pub y: f64,
    }

    pub struct Game {
        rng: SplitMix,
        pub blocks: Vec<Block>,
        pub bars: Vec<Bar>,
        pub stars: Vec<Star>,
        next_id: u64,
        last_block: Block,
        last_star: f64,
        frontier: f64,
        pub x: f64,
        pub y: f64,
        pub vx: f64,
        pub vy: f64,
        pub floor: f64,
        pub ticks: u64,
        shield_until: u64,
        pub death: Option<Death>,
        pub start: f64,
        pub best: f64,
        pub landed: f64,
    }

    fn difficulty(height: f64) -> f64 {
        (height.max(0.0) / 6000.0).min(1.0)
    }

    fn rise_speed(height: f64) -> f64 {
        MAX_RISE.min(40.0 + height.max(0.0) * 0.01)
    }

    fn metres_of(climbed: f64) -> u64 {
        if climbed <= 0.0 {
            0
        } else {
            (climbed / UNITS_PER_METRE).floor() as u64
        }
    }

    fn fading_gone(f: Option<u64>, gone: i64) -> bool {
        f.map_or(false, |t| (t as i64) < gone)
    }

    impl Game {
        pub fn new(seed: u64) -> Self {
            let first = Block { id: 0, x: WIDTH / 2.0, y: 40.0, w: 150.0, kind: Kind::Plain, vx: 0.0, spikes: None, fading: None };
            let y = first.y + BALL_R;
            let mut g = Game {
                rng: SplitMix::new(seed),
                blocks: vec![first.clone()],
                bars: Vec::new(),
                stars: Vec::new(),
                next_id: 1,
                frontier: first.y,
                x: first.x,
                last_block: first,
                last_star: f64::NEG_INFINITY,
                y,
                vx: 0.0,
                vy: BOUNCE,
                floor: -80.0,
                ticks: 0,
                shield_until: 0,
                death: None,
                start: y,
                best: y,
                landed: y,
            };
            g.generate(g.best + 1500.0);
            g
        }

        fn add_bar(&mut self, low: &Block, high: &Block, gap: f64) {
            if low.kind == Kind::Moving || high.kind == Kind::Moving {
                return;
            }
            let pad = BALL_R * 2.0 + 12.0;
            let mut a = (low.x - low.w / 2.0 - pad, low.x + low.w / 2.0 + pad);
            let mut b = (high.x - high.w / 2.0 - pad, high.x + high.w / 2.0 + pad);
            if b.0 < a.0 {
                std::mem::swap(&mut a, &mut b);
            }
            let mut free: Vec<(f64, f64)> = Vec::new();
            let mut cursor = 0.0f64;
            for span in [a, b] {
                if span.0 > cursor {
                    free.push((cursor, span.0));
                }
                cursor = cursor.max(span.1);
            }
            if cursor < WIDTH {
                free.push((cursor, WIDTH));
            }
            let mut room: Option<(f64, f64)> = None;
            for f in free {
                if room.map_or(true, |r| f.1 - f.0 > r.1 - r.0) {
                    room = Some(f);
                }
            }
            let Some(room) = room else { return };
            if !(room.1 - room.0 >= 70.0) {
                return;
            }
            let length = (room.1 - room.0).min(self.rng.double(70.0, 150.0));
            let x0 = self.rng.double(room.0, room.1 - length);
            let y = low.y + gap * self.rng.double(0.4, 0.6);
            self.bars.push(Bar { id: self.next_id, x0, x1: x0 + length, y, fading: None });
            self.next_id += 1;
        }

        fn generate(&mut self, top: f64) {
            while self.frontier < top {
                let below = self.last_block.clone();
                let height = self.frontier - self.start;
                let d = difficulty(height);
                let gap = self.rng.double(72.0 + 34.0 * d, 112.0 + 48.0 * d);
                let y = self.frontier + gap;
                let w = 52.0f64.max(self.rng.double(66.0 - 14.0 * d, 108.0 - 26.0 * d));
                let x = self.rng.double(w / 2.0 + 4.0, WIDTH - w / 2.0 - 4.0);
                let mut kind = Kind::Plain;
                let roll = self.rng.double(0.0, 1.0);
                if height > 300.0 && roll < 0.08 + 0.27 * d {
                    kind = Kind::Moving;
                } else if height > 1200.0 && roll < 0.20 + 0.32 * d {
                    kind = Kind::Crumbling;
                }
                let mut spikes = None;
                if height > 500.0 && w >= 70.0 && kind != Kind::Crumbling && self.rng.double(0.0, 1.0) < 0.12 + 0.26 * d {
                    let length = w * self.rng.double(0.3, 0.48);
                    spikes = Some(if self.rng.double(0.0, 1.0) < 0.5 { (0.0, length) } else { (w - length, w) });
                }
                let sign = if self.rng.double(0.0, 1.0) < 0.5 { -1.0 } else { 1.0 };
                let speed = (40.0 + 90.0 * d) * sign;
                let block = Block { id: self.next_id, x, y, w, kind, vx: if kind == Kind::Moving { speed } else { 0.0 }, spikes, fading: None };
                self.next_id += 1;
                if height > 900.0 && self.rng.double(0.0, 1.0) < 0.10 + 0.22 * d {
                    self.add_bar(&below, &block, gap);
                }
                self.blocks.push(block.clone());
                self.last_block = block;
                self.frontier = y;
                if height > 400.0 && height - self.last_star > 700.0 && self.rng.double(0.0, 1.0) < 0.09 {
                    self.stars.push(Star { id: self.next_id, x, y: y + 75.0 });
                    self.next_id += 1;
                    self.last_star = height;
                }
            }
        }

        fn hits(&self, bar: &Bar) -> bool {
            let r = BALL_R;
            let nx = bar.x0.max(bar.x1.min(self.x));
            let ny = (bar.y - BAR_H / 2.0).max((bar.y + BAR_H / 2.0).min(self.y));
            let dx = self.x - nx;
            let dy = self.y - ny;
            dx * dx + dy * dy < r * r * 0.8
        }

        pub fn tick(&mut self, target: Option<f64>) {
            if self.death.is_some() {
                return;
            }
            let r = BALL_R;
            let dt = DT;
            for b in self.blocks.iter_mut().filter(|b| b.kind == Kind::Moving) {
                b.x = b.x + b.vx * dt;
                if b.x - b.w / 2.0 < 0.0 {
                    b.x = b.w / 2.0;
                    b.vx = b.vx.abs();
                }
                if b.x + b.w / 2.0 > WIDTH {
                    b.x = WIDTH - b.w / 2.0;
                    b.vx = -b.vx.abs();
                }
            }
            match target {
                Some(t) => {
                    let t = 0.0f64.max(WIDTH.min(t));
                    let wanted = (-MAX_SPEED_X).max(MAX_SPEED_X.min((t - self.x) * 6.0));
                    self.vx = self.vx + (wanted - self.vx) * FOLLOW;
                }
                None => self.vx = self.vx * DRIFT,
            }
            self.x = self.x + self.vx * dt;
            if self.x < r {
                self.x = r;
                self.vx = 0.0;
            }
            if self.x > WIDTH - r {
                self.x = WIDTH - r;
                self.vx = 0.0;
            }
            let before = self.y - r;
            self.vy = self.vy - GRAVITY * dt;
            self.y = self.y + self.vy * dt;
            let after = self.y - r;
            let shielded = self.ticks < self.shield_until;
            if self.vy < 0.0 {
                let (x, ticks) = (self.x, self.ticks);
                let found = self
                    .blocks
                    .iter()
                    .position(|b| b.fading.is_none() && before >= b.y && after <= b.y && (x - b.x).abs() <= b.w / 2.0 + r * 0.5);
                if let Some(i) = found {
                    let b = self.blocks[i].clone();
                    let mut smashed = false;
                    if let Some(s) = b.spikes {
                        let at = x - (b.x - b.w / 2.0);
                        if at >= s.0 - r * 0.4 && at <= s.1 + r * 0.4 && !shielded {
                            smashed = true;
                        }
                    }
                    if smashed {
                        self.death = Some(Death::Spikes);
                        self.ticks += 1;
                        return;
                    }
                    self.y = b.y + r;
                    self.vy = BOUNCE;
                    self.landed = self.landed.max(self.y);
                    if b.kind == Kind::Crumbling {
                        self.blocks[i].fading = Some(ticks);
                    }
                    for o in self.blocks.iter_mut() {
                        if o.y < b.y - 1.0 && o.fading.is_none() {
                            o.fading = Some(ticks);
                        }
                    }
                    for o in self.bars.iter_mut() {
                        if o.y < b.y && o.fading.is_none() {
                            o.fading = Some(ticks);
                        }
                    }
                }
            }
            for k in 0..self.bars.len() {
                if self.bars[k].fading.is_some() || !self.hits(&self.bars[k]) {
                    continue;
                }
                if shielded {
                    self.bars[k].fading = Some(self.ticks);
                } else {
                    self.death = Some(Death::Bar);
                    self.ticks += 1;
                    return;
                }
            }
            let reach = (r + STAR_R) * (r + STAR_R);
            let (x, y) = (self.x, self.y);
            if let Some(s) = self.stars.iter().position(|st| {
                let dx = st.x - x;
                let dy = st.y - y;
                dx * dx + dy * dy < reach
            }) {
                self.stars.remove(s);
                self.shield_until = self.shield_until.max(self.ticks) + SHIELD_TICKS;
            }
            self.best = self.best.max(self.y);
            if self.ticks >= GRACE_TICKS {
                self.floor = self.floor + rise_speed(self.best - self.start) * dt;
            }
            self.floor = self.floor.max(self.best - MAX_LAG);
            let gone = self.ticks as i64 - FADE_TICKS;
            let floor = self.floor;
            self.blocks.retain(|o| !(o.y < floor - 20.0 || fading_gone(o.fading, gone)));
            self.bars.retain(|o| !(o.y < floor - 20.0 || fading_gone(o.fading, gone)));
            self.stars.retain(|st| !(st.y < floor - 20.0));
            if self.y < self.floor - r || self.y < self.landed - FALL_DEPTH {
                self.death = Some(Death::Fell);
                self.ticks += 1;
                return;
            }
            self.generate(self.best + 1500.0);
            self.ticks += 1;
        }

        pub fn metres(&self) -> u64 {
            metres_of(self.landed - self.start)
        }
    }

    pub fn unpack(text: &str, max_pairs: usize) -> Option<Vec<(i32, u64)>> {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let b = STANDARD.decode(text).ok()?;
        let mut out = Vec::new();
        let mut i = 0usize;
        while i < b.len() {
            if i + 2 >= b.len() || out.len() >= max_pairs {
                return None;
            }
            let t = b[i] as i32 | ((b[i + 1] as i32) << 8);
            i += 2;
            let mut c: u64 = 0;
            let mut shift = 0u32;
            loop {
                if i >= b.len() || shift >= 35 {
                    return None;
                }
                c += ((b[i] & 0x7f) as u64) << shift;
                i += 1;
                if b[i - 1] & 0x80 == 0 {
                    break;
                }
                shift += 7;
            }
            out.push((t - 1, c));
        }
        Some(out)
    }

    pub fn pack(runs: &[(i32, u64)]) -> String {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let mut b = Vec::new();
        for &(t, c) in runs {
            let v = (t + 1) as u16;
            b.extend_from_slice(&v.to_le_bytes());
            let mut c = c;
            loop {
                let low = (c & 0x7f) as u8;
                c >>= 7;
                if c == 0 {
                    b.push(low);
                    break;
                }
                b.push(low | 0x80);
            }
        }
        STANDARD.encode(b)
    }

    pub fn ticks_of(runs: &[(i32, u64)]) -> Option<u64> {
        let mut ticks: u64 = 0;
        for &(t, c) in runs {
            if t < -1 || t > WIDTH as i32 || c < 1 {
                return None;
            }
            ticks = ticks.checked_add(c)?;
        }
        Some(ticks)
    }

    pub fn replay(seed: u64, runs: &[(i32, u64)], max_ticks: u64) -> Game {
        let mut g = Game::new(seed);
        for &(target, count) in runs {
            for _ in 0..count {
                if g.death.is_some() || g.ticks >= max_ticks {
                    return g;
                }
                g.tick(if target < 0 { None } else { Some(target as f64) });
            }
        }
        g
    }

    static MEMO: Mutex<Option<HashMap<[u8; 32], u64>>> = Mutex::new(None);

    pub fn replayed_metres(seed: u64, packed: &str, runs: &[(i32, u64)]) -> u64 {
        let mut k = seed.to_le_bytes().to_vec();
        k.extend_from_slice(packed.as_bytes());
        let key: [u8; 32] = *blake3::hash(&k).as_bytes();
        if let Some(m) = MEMO.lock().ok().and_then(|g| g.as_ref().and_then(|m| m.get(&key).copied())) {
            return m;
        }
        let metres = replay(seed, runs, super::HOP_MAX_TICKS).metres();
        if let Ok(mut g) = MEMO.lock() {
            let m = g.get_or_insert_with(HashMap::new);
            if m.len() >= 8_192 {
                m.clear();
            }
            m.insert(key, metres);
        }
        metres
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NET: &str = "testnet";
    const EGOC: u64 = UEGOC;
    const T0: i64 = 20_810 * DAY_SECS + 10 * 3_600;

    fn switched_on(ov: &mut Ov) {
        ov.put(b"n2rule:on:0000000002".to_vec(), 1u64.to_le_bytes().to_vec());
        for name in ["alice", "erin", "frank", "gina", "hal", "ivy", "jay", "kim", "lou", "mae", "lee", "max", "jo"] {
            ov.put(hold_key(&format!("egot1{name}")), 1u64.to_le_bytes().to_vec());
        }
    }

    fn block(height: u64, ts: i64) -> LedgerBlock {
        LedgerBlock { height, hash: format!("{height:064x}"), timestamp: ts, ..LedgerBlock::default() }
    }

    fn claim_tx(from: &str, body: &Claim, nonce: u64) -> LedgerTx {
        let call_args = serde_json::to_string(body).unwrap();
        LedgerTx {
            hash: format!("0x{from}{nonce}"),
            from: from.to_string(),
            to: GAME_ADDR.to_string(),
            amount: 0,
            memo: Some(claim_memo(&call_args)),
            nonce,
            fee_uegoc: 1_000,
            tx_type: TX_GAME_CLAIM.to_string(),
            call_args,
            ..LedgerTx::default()
        }
    }

    fn solution(net: &str, day: u64, i: u32) -> Vec<u8> {
        let l = nodelink::level(net, day, i);
        let mut moves = Vec::new();
        for (k, (&m, &a)) in l.tiles.iter().zip(&l.answer).enumerate() {
            for _ in 0..nodelink::taps_between(m, a) {
                moves.push(k as u8);
            }
        }
        moves
    }

    pub const START_KEY_TEST: &str = "ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c";

    fn pass_for(addr: &str) -> String {
        use ed25519_dalek::Signer;
        let key = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        hex::encode(key.sign(start_message(NET, addr).as_bytes()).to_bytes())
    }

    fn win(addr: &str, day: u64, level: u32, nonce: u64, pass: &str) -> LedgerTx {
        let body = Claim { pass: pass.into(), ..nodelink_claim(day, level, &solution(NET, day, level)) };
        claim_tx(addr, &body, nonce)
    }

    fn nodelink_claim(day: u64, level: u32, moves: &[u8]) -> Claim {
        Claim { game: NODELINK.into(), day, level, moves: STANDARD.encode(moves), ..Claim::default() }
    }

    fn digest(net: &str, day: u64, n: u32) -> String {
        let mut s = String::new();
        for i in 0..n {
            let l = nodelink::level(net, day, i);
            let tiles: Vec<String> = l.tiles.iter().map(|t| t.to_string()).collect();
            s += &format!("{},{},{},{},{}\n", l.w, l.h, l.hub, l.par, tiles.join(","));
        }
        hex::encode(Sha256::digest(s.as_bytes()))
    }

    #[test]
    fn levels_match_the_game_server_and_the_apps() {
        assert_eq!(digest("testnet", 20810, 30), "dc90839e1e4a3bb64de6eda97e3e418a6aba69837a634ac79cf95e7b577c91fe");
        assert_eq!(digest("mainnet", 20820, 30), "24226bd60ff040f87405b8f56a847c5f96aa23a4b3ef6ef51c6a5d2bfdc4ce03");
        let l = nodelink::level("testnet", 20810, 0);
        assert_eq!((l.w, l.h, l.hub, l.par), (4, 4, 10, 26));
        assert_eq!(l.tiles, vec![1, 2, 9, 4, 6, 5, 7, 10, 12, 5, 7, 14, 4, 4, 5, 9]);
    }

    #[test]
    fn points_and_stars_match_the_game_server() {
        assert_eq!(nodelink::points_for(16, 3, 0), 240);
        assert_eq!(nodelink::points_for(16, 2, 0), 192);
        assert_eq!(nodelink::points_for(25, 3, 10), 413);
        assert_eq!(nodelink::points_for(63, 2, 50), 1134);
        assert_eq!(nodelink::points_for(63, 3, 50), 1418);
        assert_eq!(nodelink::stars_for(26, 26), 3);
        assert_eq!(nodelink::stars_for(39, 26), 3);
        assert_eq!(nodelink::stars_for(40, 26), 2);
        assert_eq!(nodelink::stars_for(52, 26), 2);
        assert_eq!(nodelink::stars_for(53, 26), 1);
        assert_eq!(nodelink::stars_for(4, 0), 3);
    }

    fn bot(g: &hop::Game) -> Option<f64> {
        let mut next: Option<&hop::Block> = None;
        for b in &g.blocks {
            if b.fading.is_none() && b.y > g.landed - hop::BALL_R + 1.0 && b.spikes.is_none() && next.map_or(true, |n| b.y < n.y) {
                next = Some(b);
            }
        }
        next.map(|n| n.x.round())
    }

    fn bot_run(seed: u64, limit: u64) -> (hop::Game, Vec<(i32, u64)>) {
        let mut g = hop::Game::new(seed);
        let mut runs: Vec<(i32, u64)> = Vec::new();
        while g.death.is_none() && g.ticks < limit {
            let t = bot(&g);
            let v = t.map_or(-1, |x| x as i32);
            match runs.last_mut() {
                Some(last) if last.0 == v => last.1 += 1,
                _ => runs.push((v, 1)),
            }
            g.tick(t);
        }
        (g, runs)
    }

    #[test]
    fn block_hop_replays_the_shared_vector_to_the_last_bit() {
        let (g, runs) = bot_run(0x00C0_FFEE_1234_5678, 120 * 90);
        assert_eq!(g.ticks, 2345);
        assert_eq!(g.metres(), 110);
        assert_eq!(g.death, Some(hop::Death::Bar));
        assert_eq!(g.x, 268.64132963455387);
        assert_eq!(g.y, 3564.884980050212);
        assert_eq!(g.landed, 3377.926646716879);
        assert_eq!(g.floor, 3003.2482460668166);
        assert_eq!(runs.len(), 135);
        let again = hop::replay(0x00C0_FFEE_1234_5678, &runs, HOP_MAX_TICKS);
        assert_eq!((again.ticks, again.metres(), again.death), (g.ticks, g.metres(), g.death));
    }

    #[test]
    fn splitmix_and_run_packing_match_the_phone() {
        let mut r = hop::SplitMix::new(0);
        assert_eq!(r.next(), 0xE220_A839_7B1D_CDAF);
        assert_eq!(r.next(), 0x6E78_9E6A_A1B9_65F4);
        let bytes = STANDARD.encode([0u8, 0, 2, 11, 0, 3, 0, 0, 1, 105, 1, 1, 201, 0, 172, 2]);
        assert_eq!(hop::unpack(&bytes, 100), Some(vec![(-1, 2), (10, 3), (-1, 1), (360, 1), (200, 300)]));
        assert_eq!(hop::pack(&[(-1, 2), (10, 3), (-1, 1), (360, 1), (200, 300)]), bytes);
        assert_eq!(hop::unpack("not base64!", 100), None);
        assert_eq!(hop::unpack(&STANDARD.encode([1u8, 0]), 100), None);
        assert_eq!(hop::unpack(&STANDARD.encode([1u8, 0, 0x80]), 100), None);
        assert_eq!(hop::unpack(&bytes, 2), None);
        assert_eq!(hop::ticks_of(&[(361, 1)]), None);
        assert_eq!(hop::ticks_of(&[(5, 0)]), None);
    }

    fn batch(day: u64, levels: impl Iterator<Item = u32>) -> Claim {
        let wins = levels.map(|i| Win { level: i, moves: STANDARD.encode(solution(NET, day, i)) }).collect();
        Claim { game: BATCH.into(), day, wins, ..Claim::default() }
    }

    #[test]
    fn many_wins_in_one_claim_pay_like_one_claim_each() {
        let day = day_of(T0);
        let rich = |_: &str| 500_000 * EGOC;
        let mut one = Ov::memory();
        switched_on(&mut one);
        let mut single = 0;
        for i in 0..8 {
            single += settle_on(&mut one, NET, &block(10 + i as u64, T0), &[&win("egot1alice", day, i, i as u64 + 1, "")], &rich, &rich).iter().map(|p| p.amount).sum::<u64>();
        }
        let mut many = Ov::memory();
        switched_on(&mut many);
        let tx = claim_tx("egot1alice", &batch(day, 0..8), 1);
        let b = block(10, T0);
        validate_on(&many, NET, &b, &[tx.clone()]).unwrap();
        let paid = settle_on(&mut many, NET, &b, &[&tx], &rich, &rich);
        assert_eq!(paid.len(), 1);
        assert_eq!(paid[0].amount, single);
        assert_eq!(player(&many, "egot1alice"), player(&one, "egot1alice"));
        assert_eq!((points_on(&many, day), players_on(&many, day)), (points_on(&one, day), 1));
        assert_eq!(top(&many, day), top(&one, day));
        let again = claim_tx("egot1alice", &batch(day, 0..8), 2);
        assert!(settle_on(&mut many, NET, &block(11, T0), &[&again], &rich, &rich).is_empty(), "the same wins pay once");
    }

    #[test]
    fn a_claim_with_too_many_or_repeated_or_false_wins_is_refused() {
        let mut ov = Ov::memory();
        switched_on(&mut ov);
        let day = day_of(T0);
        let try_it = |ov: &Ov, c: &Claim| check(ov, NET, &claim_tx("egot1kim", c, 1), 10, T0).map(|c| c.solves.len());
        assert_eq!(try_it(&ov, &batch(day, 0..MAX_WINS_PER_CLAIM as u32)), Ok(MAX_WINS_PER_CLAIM));
        assert!(try_it(&ov, &batch(day, 0..MAX_WINS_PER_CLAIM as u32 + 1)).unwrap_err().contains("1 to 20"));
        assert!(try_it(&ov, &batch(day, 0..0)).unwrap_err().contains("1 to 20"));
        assert!(try_it(&ov, &batch(day, [3, 3].into_iter())).unwrap_err().contains("once"));
        let mut bad = batch(day, 0..3);
        bad.wins[1].moves = STANDARD.encode([0u8]);
        assert!(try_it(&ov, &bad).unwrap_err().contains("connect"));
        let mixed = Claim { wins: batch(day, 0..1).wins, ..nodelink_claim(day, 0, &solution(NET, day, 0)) };
        assert!(try_it(&ov, &mixed).is_err());
        let p = Player { day, claims: CLAIMS_PER_DAY - 2, ..Player::default() };
        ov.put(player_key("egot1kim"), serde_json::to_vec(&p).unwrap());
        assert!(try_it(&ov, &batch(day, 0..2)).is_ok());
        assert!(try_it(&ov, &batch(day, 0..3)).unwrap_err().contains("300"), "every win in a claim counts for the day");
    }

    #[test]
    fn a_new_wallet_can_start_with_many_wins_in_its_first_claim() {
        let mut ov = Ov::memory();
        switched_on(&mut ov);
        let day = day_of(T0);
        let poor = |_: &str| 0;
        let pool = |_: &str| 500_000 * EGOC;
        let body = Claim { pass: pass_for("egot1newbie"), ..batch(day, 0..20) };
        let paid = settle_on(&mut ov, NET, &block(10, T0), &[&claim_tx("egot1newbie", &body, 1)], &poor, &pool);
        assert_eq!(paid[0].amount, START_EARLY_UEGOC);
    }

    #[test]
    fn block_hop_runs_share_a_block_by_their_play_time() {
        let mut ov = Ov::memory();
        switched_on(&mut ov);
        let start = block(9, T0);
        record_seed(&mut ov, &start);
        let run = |who: &str| {
            let (g, runs) = bot_run(hop_seed(NET, who, &start.hash), 120 * 4);
            assert!(g.metres() > 0);
            claim_tx(who, &Claim { game: HOP.into(), day: day_of(T0), from: 9, packed: hop::pack(&runs), ..Claim::default() }, 1)
        };
        let txs: Vec<LedgerTx> = (0..60).map(|i| run(&format!("egot1p{i}"))).collect();
        let mut plan = Planner::new();
        for tx in &txs {
            assert!(matches!(plan.fit_on(&ov, NET, tx, 10, T0 + 60), Fit::Yes), "short runs are not limited to 40");
        }
        validate_on(&ov, NET, &block(10, T0 + 60), &txs).unwrap();
        plan.hop_ticks = MAX_HOP_TICKS_PER_BLOCK - 1;
        assert!(matches!(plan.fit_on(&ov, NET, &run("egot1late"), 10, T0 + 60), Fit::Later(_)));
    }

    #[test]
    fn a_full_block_of_wins_is_checked_in_time() {
        let mut ov = Ov::memory();
        switched_on(&mut ov);
        let day = day_of(T0);
        let tx = claim_tx("egot1kim", &batch(day, 20..40), 1);
        let t = std::time::Instant::now();
        for _ in 0..20 {
            check(&ov, NET, &tx, 10, T0).unwrap();
        }
        let full = t.elapsed() * (MAX_CLAIMS_PER_BLOCK as u32 / 20);
        println!("a full block of {} wins is checked in {full:?}, one claim has {} bytes", MAX_CLAIMS_PER_BLOCK * MAX_WINS_PER_CLAIM, tx.call_args.len());
        assert!(full < std::time::Duration::from_secs(if cfg!(debug_assertions) { 20 } else { 2 }));
    }

    #[test]
    fn wins_wait_until_100_egoc_are_held_for_24_hours() {
        let mut ov = Ov::memory();
        switched_on(&mut ov);
        let day = day_of(T0);
        let a = "egot1wait";
        let rich = |_: &str| 100 * EGOC;
        let pool = |_: &str| 500_000 * EGOC;
        let first = win(a, day, 0, 1, "");
        let mut trial = Ov::memory();
        switched_on(&mut trial);
        let pv = preview(&mut trial, NET, &first, 10, T0, &rich, &pool).unwrap();
        assert_eq!((pv.paid, pv.coins), (0, Some("holding")));
        assert!(settle_on(&mut ov, NET, &block(10, T0), &[&first], &rich, &pool).is_empty());
        assert_eq!(pot_spent(&ov, day), 0, "waiting coins do not use the day's limit");
        let me = me_info(&ov, a, day, T0 + 60);
        assert_eq!((me["hold_until"].as_i64(), me["held"].as_bool(), me["waiting_uegoc"].as_u64()), (Some(T0 + HOLD_SECS), Some(false), Some(2_400_000)));
        let early = win(a, day + 1, 0, 2, "");
        let t1 = (day + 1) as i64 * DAY_SECS + 5;
        assert!(t1 < T0 + HOLD_SECS);
        assert!(settle_on(&mut ov, NET, &block(11, t1), &[&early], &rich, &pool).is_empty());
        let waiting = player(&ov, a).waiting();
        assert!(waiting > 2_400_000);
        let later = win(a, day + 1, 1, 3, "");
        let paid = settle_on(&mut ov, NET, &block(12, T0 + HOLD_SECS), &[&later], &rich, &pool);
        let p = player(&ov, a);
        assert_eq!(paid[0].amount, waiting + coins_for(p.best_of(1).unwrap().points), "both days are paid with the first win after 24 hours");
        assert_eq!((p.waiting(), p.owed), (0, coins_for(p.points())));
        assert_eq!(pot_spent(&ov, day + 1), paid[0].amount);
    }

    #[test]
    fn going_under_100_egoc_starts_the_24_hours_again() {
        let mut ov = Ov::memory();
        switched_on(&mut ov);
        let day = day_of(T0);
        let a = "egot1move".to_string();
        let rich = |_: &str| 100 * EGOC;
        let pool = |_: &str| 500_000 * EGOC;
        settle_on(&mut ov, NET, &block(10, T0), &[&win(&a, day, 0, 1, "")], &rich, &pool);
        watch(&mut ov, 11, [a.clone()].iter(), &rich);
        assert_eq!(hold_since(&ov, &a), T0);
        watch(&mut ov, 12, [a.clone()].iter(), &|_| 100 * EGOC - 1);
        assert_eq!(hold_since(&ov, &a), 0);
        let t1 = T0 + HOLD_SECS;
        let next = day_of(t1);
        assert!(settle_on(&mut ov, NET, &block(13, t1), &[&win(&a, next, 0, 2, "")], &rich, &pool).is_empty());
        assert_eq!(hold_since(&ov, &a), t1);
        let p = player(&ov, &a);
        assert_eq!(p.waiting(), coins_for(p.points()), "wins from before the coins left are not carried over");
        watch(&mut ov, 14, ["egot1other".to_string()].iter(), &|_| 0);
        assert_eq!(hold_since(&ov, &a), t1);
    }

    #[test]
    fn a_new_wallet_starts_with_a_pass_and_without_coins() {
        let mut ov = Ov::memory();
        switched_on(&mut ov);
        let mut day = day_of(T0);
        let a = "egot1newbie";
        let none = |_: &str| 0u64;
        let pool = |_: &str| 500_000 * EGOC;
        let pass = pass_for(a);
        let first = win(a, day, 9, 1, &pass);
        assert!(is_start_claim_on(NET, &first), "the first claim is free");
        assert!(!is_start_claim_on(NET, &win(a, day, 9, 1, "")));
        assert!(!is_start_claim_on(NET, &win("egot1thief", day, 9, 1, &pass)), "a pass is for one wallet");
        assert!(check(&ov, NET, &win("egot1thief", day, 9, 1, &pass), 10, T0).is_err());
        assert_eq!(settle_on(&mut ov, NET, &block(10, T0), &[&first], &none, &pool).len(), 1);
        assert!(check(&ov, NET, &win(a, day, 8, 2, &pass), 11, T0).unwrap_err().contains("already used"));
        let (mut h, mut nonce, mut total) = (11, 2, player(&ov, a).owed);
        for d in 0..6u64 {
            let at = T0 + d as i64 * DAY_SECS;
            day = day_of(at);
            for level in 10..22 {
                let tx = win(a, day, level, nonce, "");
                total += settle_on(&mut ov, NET, &block(h, at), &[&tx], &none, &pool).iter().map(|p| p.amount).sum::<u64>();
                h += 1;
                nonce += 1;
            }
            assert!(player(&ov, a).owed <= START_EARLY_UEGOC);
        }
        assert!(total <= START_TOTAL_UEGOC && total > START_TOTAL_UEGOC - MIN_PAYOUT_UEGOC, "{total}");
        let at = T0 + 6 * DAY_SECS;
        day = day_of(at);
        let rich = |_: &str| 104 * EGOC;
        let paid = settle_on(&mut ov, NET, &block(h, at), &[&win(a, day, 0, nonce, "")], &rich, &pool);
        assert_eq!(paid.len(), 1, "coins won here count at once");
        assert!(player(&ov, a).grown);
        assert_eq!(player(&ov, a).cap(), CAP_UEGOC);
        watch(&mut ov, h, [a.to_string()].iter(), &|_| 0);
        assert!(settle_on(&mut ov, NET, &block(h + 1, at + 9), &[&win(a, day, 1, nonce + 1, "")], &rich, &pool).is_empty(), "only once: after that the 24 hours count");
    }

    #[test]
    fn new_wallets_get_30_then_15_a_day_and_500_start_a_day() {
        let mut ov = Ov::memory();
        switched_on(&mut ov);
        let day = day_of(T0);
        assert_eq!(start_cap(&ov), START_EARLY_UEGOC);
        ov.put(STARTS_EVER_KEY.to_vec(), START_EARLY_PLAYERS.to_le_bytes().to_vec());
        assert_eq!(start_cap(&ov), START_LATER_UEGOC);
        let a = "egot1late";
        let tx = win(a, day, 9, 1, &pass_for(a));
        assert!(check(&ov, NET, &tx, 10, T0).is_ok());
        ov.put(count_key("starts", day), STARTS_PER_DAY.to_le_bytes().to_vec());
        assert!(check(&ov, NET, &tx, 10, T0).unwrap_err().contains("today"));
    }

    #[test]
    fn a_solved_level_pays_from_the_pool_and_counts_once() {
        let mut ov = Ov::memory();
        switched_on(&mut ov);
        let day = day_of(T0);
        let a = "egot1alice";
        let moves = solution(NET, day, 0);
        let tx = claim_tx(a, &nodelink_claim(day, 0, &moves), 1);
        let b = block(10, T0);
        let c = check(&ov, NET, &tx, 10, T0).unwrap();
        assert_eq!((c.stars, c.points), (3, 240));
        validate_on(&ov, NET, &b, &[tx.clone()]).unwrap();
        let rich = |_: &str| 500 * EGOC;
        let paid = settle_on(&mut ov, NET, &b, &[&tx], &rich, &rich);
        assert_eq!(paid.len(), 1);
        assert_eq!((paid[0].from.as_str(), paid[0].to.as_str(), paid[0].amount), (payer(), a, 2_400_000));
        assert_eq!(player(&ov, a).owed, 2_400_000);
        assert_eq!(pot_spent(&ov, day), 2_400_000);
        assert_eq!(top(&ov, day), vec![(a.to_string(), 240)]);
        let again = claim_tx(a, &nodelink_claim(day, 0, &moves), 2);
        let paid = settle_on(&mut ov, NET, &block(11, T0 + 5), &[&again], &rich, &rich);
        assert!(paid.is_empty(), "the same level with the same stars pays nothing more");
        assert_eq!(player(&ov, a).claims, 2);
    }

    #[test]
    fn wrong_moves_and_wrong_days_are_refused() {
        let mut ov = Ov::memory();
        switched_on(&mut ov);
        let day = day_of(T0);
        let mut moves = solution(NET, day, 1);
        moves.pop();
        let bad = claim_tx("egot1bob", &nodelink_claim(day, 1, &moves), 1);
        assert!(check(&ov, NET, &bad, 10, T0).unwrap_err().contains("connect"));
        assert!(validate_on(&ov, NET, &block(10, T0), &[bad]).is_err());
        let old = claim_tx("egot1bob", &nodelink_claim(day - 1, 1, &solution(NET, day - 1, 1)), 1);
        assert!(check(&ov, NET, &old, 10, T0).unwrap_err().contains("day is over"));
        let start_of_day = day as i64 * DAY_SECS + 30;
        assert!(check(&ov, NET, &old, 10, start_of_day).is_ok(), "yesterday still counts in the first minutes");
        let mut forged = claim_tx("egot1bob", &nodelink_claim(day, 1, &solution(NET, day, 1)), 2);
        forged.call_args = serde_json::to_string(&nodelink_claim(day, 2, &solution(NET, day, 2))).unwrap();
        assert!(check(&ov, NET, &forged, 10, T0).unwrap_err().contains("memo"));
    }

    #[test]
    fn claims_are_refused_until_the_switch_is_on() {
        let mut ov = Ov::memory();
        if crate::net::is_mainnet() {
            assert!(!active_at(&ov, 0));
            assert!(active_at(&ov, 1), "mainnet pays game wins from its first block");
            return;
        }
        let day = day_of(T0);
        let tx = claim_tx("egot1carol", &nodelink_claim(day, 0, &solution(NET, day, 0)), 1);
        assert!(validate_on(&ov, NET, &block(10, T0), &[tx.clone()]).is_err());
        assert!(matches!(Planner::new().fit_on(&ov, NET, &tx, 10, T0), Fit::Never(_)));
        let all = |_: &str| 500 * EGOC;
        assert!(settle_on(&mut ov, NET, &block(10, T0), &[&tx], &all, &all).is_empty());
        assert!(seed_block(&ov, 10).is_none());
    }

    #[test]
    fn one_claim_per_wallet_in_a_block() {
        let mut ov = Ov::memory();
        switched_on(&mut ov);
        let day = day_of(T0);
        let a = claim_tx("egot1dan", &nodelink_claim(day, 0, &solution(NET, day, 0)), 1);
        let b = claim_tx("egot1dan", &nodelink_claim(day, 1, &solution(NET, day, 1)), 2);
        let mut plan = Planner::new();
        assert!(matches!(plan.fit_on(&ov, NET, &a, 10, T0), Fit::Yes));
        assert!(matches!(plan.fit_on(&ov, NET, &b, 10, T0), Fit::Later(_)));
        assert!(validate_on(&ov, NET, &block(10, T0), &[a, b]).unwrap_err().contains("two game claims"));
    }

    #[test]
    fn the_cap_the_pot_and_the_minimum_balance_hold() {
        let mut ov = Ov::memory();
        switched_on(&mut ov);
        let day = day_of(T0);
        let rich = |_: &str| 500 * EGOC;
        let poor = |_: &str| 99 * EGOC;
        let tx = claim_tx("egot1erin", &nodelink_claim(day, 9, &solution(NET, day, 9)), 1);
        assert!(settle_on(&mut ov, NET, &block(10, T0), &[&tx], &poor, &rich).is_empty(), "under 100 EGOC: points count, coins do not");
        assert!(player(&ov, "egot1erin").points() > 0);
        let mut h = 11;
        let mut paid_total = 0;
        for level in 10..80u32 {
            let tx = claim_tx("egot1frank", &nodelink_claim(day, level, &solution(NET, day, level)), level as u64);
            paid_total += settle_on(&mut ov, NET, &block(h, T0), &[&tx], &rich, &rich).iter().map(|p| p.amount).sum::<u64>();
            h += 1;
        }
        assert_eq!(paid_total, CAP_UEGOC);
        assert_eq!(player(&ov, "egot1frank").owed, CAP_UEGOC);
        let low_pool = |a: &str| if a == payer() { 1_000_000 } else { 500 * EGOC };
        let tx = claim_tx("egot1gina", &nodelink_claim(day, 9, &solution(NET, day, 9)), 1);
        let paid = settle_on(&mut ov, NET, &block(h, T0), &[&tx], &rich, &low_pool);
        assert_eq!(paid[0].amount, 1_000_000, "never more than the game pool holds");
        assert_eq!(paid[0].from, payer());
        ov.put(pot_key(day), (10_000 * EGOC).to_le_bytes().to_vec());
        let tx = claim_tx("egot1hal", &nodelink_claim(day, 9, &solution(NET, day, 9)), 1);
        let paid = settle_on(&mut ov, NET, &block(h + 1, T0), &[&tx], &rich, &rich);
        let level9 = coins_for(player(&ov, "egot1hal").points());
        assert_eq!(paid[0].amount, level9, "no daily pot: below the limit for all players, what was paid today does not limit the next win");
        assert_eq!(pot_spent(&ov, day), 10_000 * EGOC + level9);
    }

    #[test]
    fn all_players_together_get_100k_a_day_until_100_players_then_50k() {
        let mut ov = Ov::memory();
        switched_on(&mut ov);
        let day = day_of(T0);
        let rich = |_: &str| 500 * EGOC;
        assert_eq!((players_ever(&ov), ceiling(&ov)), (0, 100_000 * EGOC));
        ov.put(pot_key(day), (100_000 * EGOC - 1_000_000).to_le_bytes().to_vec());
        let tx = claim_tx("egot1ivy", &nodelink_claim(day, 9, &solution(NET, day, 9)), 1);
        let paid = settle_on(&mut ov, NET, &block(10, T0), &[&tx], &rich, &rich);
        assert_eq!(paid[0].amount, 1_000_000, "only what is left under today's limit");
        assert_eq!(pot_spent(&ov, day), 100_000 * EGOC);
        let tx = claim_tx("egot1jay", &nodelink_claim(day, 9, &solution(NET, day, 9)), 1);
        let pv = preview(&mut ov, NET, &tx, 11, T0, &rich, &rich).unwrap();
        assert_eq!((pv.paid, pv.coins), (0, Some("day_limit")));
        assert_eq!(players_ever(&ov), 2);
        let again = claim_tx("egot1ivy", &nodelink_claim(day, 8, &solution(NET, day, 8)), 2);
        settle_on(&mut ov, NET, &block(12, T0), &[&again], &rich, &rich);
        assert_eq!(players_ever(&ov), 2, "a wallet counts once");
        ov.put(PLAYERS_EVER_KEY.to_vec(), 98u64.to_le_bytes().to_vec());
        assert_eq!(ceiling(&ov), 100_000 * EGOC);
        let tx = claim_tx("egot1kim", &nodelink_claim(day, 9, &solution(NET, day, 9)), 1);
        settle_on(&mut ov, NET, &block(13, T0), &[&tx], &rich, &rich);
        assert_eq!((players_ever(&ov), ceiling(&ov)), (99, 100_000 * EGOC));
        let tx = claim_tx("egot1lou", &nodelink_claim(day, 9, &solution(NET, day, 9)), 1);
        settle_on(&mut ov, NET, &block(14, T0), &[&tx], &rich, &rich);
        assert_eq!((players_ever(&ov), ceiling(&ov)), (100, 50_000 * EGOC), "from the 100th player the limit is 50,000 EGOC a day");
        let next = day + 1;
        let t1 = T0 + DAY_SECS;
        ov.put(pot_key(next), (50_000 * EGOC - 1_000_000).to_le_bytes().to_vec());
        let tx = claim_tx("egot1mae", &nodelink_claim(next, 9, &solution(NET, next, 9)), 1);
        let paid = settle_on(&mut ov, NET, &block(15, t1), &[&tx], &rich, &rich);
        assert_eq!(paid[0].amount, 1_000_000);
        assert_eq!(ceiling_left(&ov, next), 0);
    }

    #[test]
    fn the_game_pool_lasts_at_least_five_years() {
        let days = reserve_uegoc() / CEILING_UEGOC;
        assert!(days >= 5 * 365, "the reserve pays {days} days at the 50,000 EGOC limit");
        assert!((FIRST_PLAYERS - 1) * CAP_UEGOC < CEILING_UEGOC, "before the 100th player the wallet cap keeps the day under the later limit");
        let pools = crate::pool_chain::genesis_balances_for(&crate::pool_chain::Keys::default());
        assert!(pools.contains(&(GAME_ADDR.to_string(), reserve_uegoc())));
        let eco = pools.iter().find(|(a, _)| a == crate::chain_db::ECOSYSTEM_ADDR).map(|(_, b)| *b).unwrap();
        assert_eq!(eco, crate::pool_chain::pool_size(crate::pool_chain::ECOSYSTEM) - reserve_uegoc());
    }

    #[test]
    fn a_streak_adds_ten_percent_a_day() {
        let mut p = Player::default();
        assert_eq!(p.bonus_pct(100), 0);
        for d in 95..100 {
            p.mark(d);
        }
        assert_eq!(p.streak(100), 5);
        assert_eq!(p.bonus_pct(100), 50);
        p.mark(140);
        assert_eq!(p.streak(141), 1);
        assert_eq!(p.streak(140), 0);
        assert!(!p.played(99));
        let mut q = Player::default();
        q.mark(7);
        q.mark(5);
        q.mark(6);
        assert_eq!(q.streak(8), 3);
    }

    #[test]
    fn a_block_hop_run_pays_by_height_once() {
        let mut ov = Ov::memory();
        switched_on(&mut ov);
        let day = day_of(T0);
        let a = "egot1ivy";
        let start = block(50, T0);
        record_seed(&mut ov, &start);
        let seed = hop_seed(NET, a, &start.hash);
        let (g, runs) = bot_run(seed, 120 * 90);
        let metres = g.metres();
        assert_eq!((g.ticks, metres, g.death), (1643, 91, Some(hop::Death::Fell)), "the same climb as the JavaScript engine");
        let body = Claim { game: HOP.into(), day, from: 50, packed: hop::pack(&runs), ..Claim::default() };
        let tx = claim_tx(a, &body, 1);
        assert!(check(&ov, NET, &tx, 51, T0 + 1).unwrap_err().contains("longer than the time"));
        let at = T0 + 600;
        let c = check(&ov, NET, &tx, 60, at).unwrap();
        assert_eq!(c.metres, metres);
        let rich = |_: &str| 500 * EGOC;
        let paid = settle_on(&mut ov, NET, &block(60, at), &[&tx], &rich, &rich);
        assert_eq!(paid.iter().map(|p| p.amount).sum::<u64>(), coins_for(metres).min(CAP_UEGOC));
        assert_eq!(hop_ever(&ov), vec![(a.to_string(), metres)]);
        let board = hop_top_info(&ov, a, day);
        assert_eq!((board["players_today"].as_u64(), board["players_ever"].as_u64()), (Some(1), Some(1)));
        assert_eq!(board["me"]["ever"]["rank"], 1);
        assert_eq!(board["today"][0]["metres"], metres);
        let twice = claim_tx(a, &body, 2);
        assert!(check(&ov, NET, &twice, 61, at).unwrap_err().contains("already counted"));
        let other = claim_tx("egot1jo", &body, 1);
        assert_eq!(check(&ov, NET, &other, 61, at).unwrap().metres, 19, "another wallet gets another climb from the same block");
        assert!(check(&ov, NET, &claim_tx(a, &Claim { from: 49, ..body.clone() }, 3), 61, at).is_err(), "an unknown starting block");
        assert!(check(&ov, NET, &claim_tx(a, &Claim { from: 50, ..body }, 4), 61, T0 + HOP_WINDOW_SECS + 1).is_err());
    }

    #[test]
    fn the_seed_ring_keeps_recent_blocks() {
        let mut ov = Ov::memory();
        record_seed(&mut ov, &block(7, T0));
        assert_eq!(seed_block(&ov, 7).unwrap().ts, T0);
        record_seed(&mut ov, &block(7 + SEED_RING, T0 + 9));
        assert!(seed_block(&ov, 7).is_none());
        assert!(seed_block(&ov, 7 + SEED_RING).is_some());
    }

    #[test]
    fn the_view_shows_the_day_and_the_top_list() {
        let mut ov = Ov::memory();
        switched_on(&mut ov);
        let day = day_of(T0);
        let tx = claim_tx("egot1kim", &nodelink_claim(day, 0, &solution(NET, day, 0)), 1);
        let rich = |_: &str| 500 * EGOC;
        settle_on(&mut ov, NET, &block(10, T0), &[&tx], &rich, &rich);
        let v = view(&ov, NET, "egot1kim", 10, T0 + 1, 900 * EGOC);
        assert_eq!(v["on"], true);
        assert_eq!(v["day"], day);
        assert_eq!(v["level_count"], 10);
        assert_eq!(v["me"]["points"], 240);
        assert_eq!(v["me"]["owed_uegoc"], 2_400_000);
        assert_eq!(v["top"][0]["address"], "egot1kim");
        assert_eq!(v["seed"]["height"], 10);
        assert_eq!(v["pool"], payer());
        assert_eq!(v["day_info"]["mode"], "chain");
        assert_eq!(v["day_info"]["me"]["points"], 240);
        assert_eq!(v["top_info"]["top"][0]["points"], 240);
        assert!(v["hop_top_info"]["today"].as_array().unwrap().is_empty());
    }

    #[test]
    fn the_last_level_stays_on_the_next_day() {
        let mut ov = Ov::memory();
        switched_on(&mut ov);
        let day = day_of(T0);
        let a = "egot1kim";
        let rich = |_: &str| 500 * EGOC;
        assert_eq!(me_info(&ov, a, day, T0)["reached"], 0);
        let tx = claim_tx(a, &nodelink_claim(day, 6, &solution(NET, day, 6)), 1);
        settle_on(&mut ov, NET, &block(10, T0), &[&tx], &rich, &rich);
        assert_eq!(me_info(&ov, a, day, T0)["reached"], 7);
        let t1 = T0 + DAY_SECS;
        let next = me_info(&ov, a, day + 1, t1);
        assert_eq!((next["reached"].as_u64(), next["points"].as_u64()), (Some(7), Some(0)));
        let tx = claim_tx(a, &nodelink_claim(day + 1, 2, &solution(NET, day + 1, 2)), 2);
        settle_on(&mut ov, NET, &block(11, t1), &[&tx], &rich, &rich);
        assert_eq!(player(&ov, a).reached, 7, "an earlier level does not take it back");
    }

    #[test]
    fn the_desktop_answers_keep_the_game_server_shape() {
        let mut ov = Ov::memory();
        switched_on(&mut ov);
        let day = day_of(T0);
        let a = "egot1lee";
        let rich = |_: &str| 500 * EGOC;
        let tx = claim_tx(a, &nodelink_claim(day, 0, &solution(NET, day, 0)), 1);
        let pv = preview(&mut ov, NET, &tx, 10, T0, &rich, &rich).unwrap();
        assert_eq!((pv.paid, pv.improved, pv.coins), (2_400_000, true, None));
        let d = day_info(&ov, NET, a, 10, T0, 5_000 * EGOC);
        assert_eq!(d["mode"], "chain");
        assert_eq!(d["open"], true);
        assert_eq!((d["players"].as_u64(), d["total_points"].as_u64()), (Some(1), Some(240)));
        assert_eq!(d["me"]["levels"]["0"]["stars"], 3);
        assert_eq!(d["me"]["rank"], 1);
        assert_eq!((d["pot_uegoc"].as_u64(), d["left_uegoc"].as_u64(), d["paid_uegoc"].as_u64()), (Some(0), Some(5_000 * EGOC), Some(2_400_000)));
        assert_eq!(d["game_wallet"], payer());
        assert_eq!(top_info(&ov, day)["top"][0]["points"], 240);
        let again = claim_tx(a, &nodelink_claim(day, 0, &solution(NET, day, 0)), 2);
        let pv = preview(&mut ov, NET, &again, 11, T0, &rich, &rich).unwrap();
        assert_eq!((pv.paid, pv.improved), (0, false));
        assert_eq!(players_on(&ov, day), 1);
        let poor = |_: &str| 5 * EGOC;
        let other = claim_tx("egot1max", &nodelink_claim(day, 0, &solution(NET, day, 0)), 1);
        assert_eq!(preview(&mut ov, NET, &other, 12, T0, &poor, &rich).unwrap().coins, Some("low_balance"));
        assert_eq!(players_on(&ov, day), 2);
    }

    #[test]
    fn the_memo_and_the_climb_seed_match_the_phone() {
        assert_eq!(claim_memo(r#"{"game":"nodelink","day":20810,"level":0,"moves":"AAEC"}"#), "game:5293af50afb69064cfe7d88a65a9d2a0");
        assert_eq!(hop_seed("testnet", "egot1ivy", &format!("{:064x}", 50)), 532_408_564_017_047_189);
        let c: Claim = serde_json::from_str(r#"{"game":"hop","day":20810,"from":50,"packed":"AAAC"}"#).unwrap();
        assert_eq!((c.game.as_str(), c.from, c.level), (HOP, 50, 0));
    }

    #[test]
    fn the_mainnet_pass_key_is_a_real_key() {
        let key: [u8; 32] = hex::decode(START_KEY_MAINNET).unwrap().try_into().unwrap();
        assert!(ed25519_dalek::VerifyingKey::from_bytes(&key).is_ok());
        assert_ne!(START_KEY_MAINNET, START_KEY_TEST);
    }

    #[test]
    fn the_game_pool_is_keyless() {
        assert!(crate::ledger::is_reserved_system_source(GAME_ADDR));
        assert!(crate::ledger::is_known_system_recipient(GAME_ADDR));
    }
}
