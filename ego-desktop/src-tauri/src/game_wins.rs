use crate::drs::Ov;
use crate::game_chain::{self, Claim, Win, BATCH, DAY_SECS, GAME_ADDR, MAX_WINS_PER_CLAIM, TX_GAME_CLAIM};
use crate::ledger::{LedgerBlock, LedgerTx};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const IDLE_SECS: i64 = 60;
pub const RESEND_SECS: i64 = 600;
const DAY_END_SECS: i64 = 300;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    pub day: u64,
    pub level: u32,
    pub moves: String,
    pub points: u64,
    pub at: i64,
    #[serde(default)]
    pub sent_at: i64,
}

fn path(addr: &str) -> PathBuf {
    let name: String = addr.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    crate::ledger::data_dir().join(format!("game_wins_{}_{name}.json", crate::net::NAME))
}

pub fn load(addr: &str) -> Vec<Saved> {
    load_from(&path(addr))
}

pub fn save(addr: &str, wins: &[Saved]) -> std::io::Result<()> {
    save_to(&path(addr), wins)
}

fn load_from(file: &Path) -> Vec<Saved> {
    std::fs::read(file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save_to(file: &Path, wins: &[Saved]) -> std::io::Result<()> {
    if wins.is_empty() {
        return match std::fs::remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    crate::utils::atomic_write(file, &serde_json::to_vec(wins).unwrap_or_default())
}

pub fn add(wins: &mut Vec<Saved>, win: Saved) {
    if wins.iter().any(|w| (w.day, w.level) == (win.day, win.level) && w.points >= win.points) {
        return;
    }
    wins.retain(|w| (w.day, w.level) != (win.day, win.level));
    wins.push(win);
}

pub fn prune(ov: &Ov, addr: &str, wins: &mut Vec<Saved>, now: i64) {
    let p = game_chain::player(ov, addr);
    wins.retain(|w| game_chain::day_ok(w.day, now) && p.day <= w.day && p.on(w.day).best_of(w.level).map_or(true, |b| b.points < w.points));
}

pub fn unsent(wins: &[Saved], now: i64) -> Vec<&Saved> {
    wins.iter().filter(|w| w.sent_at == 0 || now - w.sent_at >= RESEND_SECS).collect()
}

pub fn due(wins: &[Saved], clock_running: bool, now: i64) -> bool {
    let list = unsent(wins, now);
    let Some(last) = list.iter().map(|w| w.at).max() else { return false };
    let into_day = now.rem_euclid(DAY_SECS);
    !clock_running
        || list.len() >= MAX_WINS_PER_CLAIM
        || now - last >= IDLE_SECS
        || DAY_SECS - into_day <= DAY_END_SECS
        || list.iter().any(|w| w.day < game_chain::day_of(now))
}

pub fn next_claim(wins: &[Saved], now: i64) -> Option<Claim> {
    let list = unsent(wins, now);
    let day = list.iter().map(|w| w.day).min()?;
    let wins = list
        .iter()
        .filter(|w| w.day == day)
        .take(MAX_WINS_PER_CLAIM)
        .map(|w| Win { level: w.level, moves: w.moves.clone() })
        .collect();
    Some(Claim { game: BATCH.into(), day, wins, ..Claim::default() })
}

pub fn mark_sent(wins: &mut [Saved], claim: &Claim, now: i64) {
    for w in wins.iter_mut().filter(|w| w.day == claim.day && claim.wins.iter().any(|c| c.level == w.level)) {
        w.sent_at = now;
    }
}

pub fn draft(addr: &str, claim: &Claim) -> LedgerTx {
    let call_args = serde_json::to_string(claim).unwrap_or_default();
    LedgerTx {
        from: addr.to_string(),
        to: GAME_ADDR.to_string(),
        memo: Some(game_chain::claim_memo(&call_args)),
        tx_type: TX_GAME_CLAIM.to_string(),
        call_args,
        ..LedgerTx::default()
    }
}

pub fn lay_over(ov: &mut Ov, net: &str, addr: &str, wins: &[Saved], height: u64, now: i64, balance: &dyn Fn(&str) -> u64) {
    let mut left: Vec<Saved> = wins.iter().cloned().map(|w| Saved { sent_at: 0, ..w }).collect();
    while let Some(claim) = next_claim(&left, now) {
        let block = LedgerBlock { height, timestamp: now, ..LedgerBlock::default() };
        game_chain::settle_on(ov, net, &block, &[&draft(addr, &claim)], balance, balance);
        left.retain(|w| w.day != claim.day || !claim.wins.iter().any(|c| c.level == w.level));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine as _};

    const NET: &str = "testnet";
    const A: &str = "egot1kim";
    const T0: i64 = 20_810 * DAY_SECS + 10 * 3_600;

    fn chain() -> Ov<'static> {
        let mut ov = Ov::memory();
        ov.put(b"n2rule:on:0000000002".to_vec(), 1u64.to_le_bytes().to_vec());
        ov.put(format!("n2game:hold:{A}").into_bytes(), 1u64.to_le_bytes().to_vec());
        ov
    }

    fn saved(ov: &Ov, day: u64, level: u32, at: i64) -> Saved {
        let l = game_chain::nodelink::level(NET, day, level);
        let mut moves = Vec::new();
        for (k, (&m, &a)) in l.tiles.iter().zip(&l.answer).enumerate() {
            for _ in 0..game_chain::nodelink::taps_between(m, a) {
                moves.push(k as u8);
            }
        }
        let moves = STANDARD.encode(moves);
        let claim = Claim { game: BATCH.into(), day, wins: vec![Win { level, moves: moves.clone() }], ..Claim::default() };
        let c = game_chain::check(ov, NET, &draft(A, &claim), 10, at).unwrap();
        Saved { day, level, moves, points: c.points, at, sent_at: 0 }
    }

    #[test]
    fn saved_wins_show_at_once_and_match_what_the_chain_pays() {
        let day = game_chain::day_of(T0);
        let rich = |_: &str| 500_000_000_000;
        let mut ov = chain();
        let mut wins: Vec<Saved> = (0..25).map(|i| saved(&ov, day, i, T0)).collect();
        let mut shown = chain();
        lay_over(&mut shown, NET, A, &wins, 10, T0, &rich);
        assert_eq!(game_chain::player(&shown, A).levels.len(), 25);
        let mut height = 10;
        while let Some(claim) = next_claim(&wins, T0) {
            assert!(claim.wins.len() <= MAX_WINS_PER_CLAIM);
            let b = LedgerBlock { height, timestamp: T0, ..LedgerBlock::default() };
            game_chain::settle_on(&mut ov, NET, &b, &[&draft(A, &claim)], &rich, &rich);
            mark_sent(&mut wins, &claim, T0);
            height += 1;
        }
        assert_eq!(height, 12, "25 wins go out in two claims");
        assert_eq!(game_chain::player(&ov, A), game_chain::player(&shown, A));
        prune(&ov, A, &mut wins, T0);
        assert!(wins.is_empty(), "wins on the chain are forgotten");
    }

    #[test]
    fn wins_are_sent_when_full_idle_new_or_near_midnight() {
        let day = game_chain::day_of(T0);
        let one = |at: i64| Saved { day, level: at as u32 % 1000, moves: String::new(), points: 1, at, sent_at: 0 };
        assert!(!due(&[], true, T0));
        assert!(!due(&[one(T0)], true, T0 + 5));
        assert!(due(&[one(T0)], false, T0), "the first win starts the 24 hours at once");
        assert!(due(&[one(T0)], true, T0 + IDLE_SECS));
        let full: Vec<Saved> = (0..MAX_WINS_PER_CLAIM as i64).map(|i| one(T0 + i)).collect();
        assert!(due(&full, true, T0 + 20));
        let late = (day as i64 + 1) * DAY_SECS - 100;
        assert!(due(&[one(late)], true, late));
        assert!(due(&[one(late + 90)], true, late + 110), "yesterday's wins go out first");
        let sent = Saved { sent_at: T0, ..one(T0) };
        assert!(!due(&[sent.clone()], true, T0 + IDLE_SECS));
        assert!(due(&[sent], true, T0 + RESEND_SECS), "a claim that got lost is sent again");
    }

    #[test]
    fn a_better_solve_replaces_a_saved_one_and_old_days_are_dropped() {
        let day = game_chain::day_of(T0);
        let mut wins = Vec::new();
        let w = |points: u64| Saved { day, level: 3, moves: points.to_string(), points, at: T0, sent_at: 0 };
        add(&mut wins, w(100));
        add(&mut wins, w(90));
        assert_eq!(wins, vec![w(100)]);
        add(&mut wins, w(120));
        assert_eq!(wins, vec![w(120)]);
        prune(&chain(), A, &mut wins, T0 + 2 * DAY_SECS);
        assert!(wins.is_empty());
    }

    #[test]
    fn saved_wins_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("w.json");
        let wins = vec![Saved { day: 1, level: 2, moves: "AA==".into(), points: 5, at: 9, sent_at: 0 }];
        save_to(&file, &wins).unwrap();
        assert_eq!(load_from(&file), wins);
        save_to(&file, &[]).unwrap();
        assert!(!file.exists());
        save_to(&file, &[]).unwrap();
        assert!(load_from(&file).is_empty());
    }
}
