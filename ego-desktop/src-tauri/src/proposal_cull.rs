use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

pub const SEARCH_MS: u128 = 1_500;
pub const REFUSED_SECS: i64 = 1_800;
const REFUSED_MAX: usize = 20_000;

pub struct Culled<T> {
    pub keep: Vec<T>,
    pub bad: Vec<T>,
    pub undecided: Vec<T>,
}

pub fn keep_valid<T: Clone>(
    items: Vec<T>,
    mut ok: impl FnMut(&[T]) -> bool,
    mut time_left: impl FnMut() -> bool,
) -> Culled<T> {
    let mut out = Culled { keep: Vec::new(), bad: Vec::new(), undecided: Vec::new() };
    let mut todo = vec![items];
    while let Some(mut chunk) = todo.pop() {
        if chunk.is_empty() {
            continue;
        }
        if !time_left() {
            out.undecided.append(&mut chunk);
            continue;
        }
        let before = out.keep.len();
        out.keep.extend(chunk.iter().cloned());
        if ok(&out.keep) {
            continue;
        }
        out.keep.truncate(before);
        if chunk.len() == 1 {
            out.bad.append(&mut chunk);
        } else {
            let right = chunk.split_off(chunk.len() / 2);
            todo.push(right);
            todo.push(chunk);
        }
    }
    out
}

fn refused() -> std::sync::MutexGuard<'static, HashMap<String, i64>> {
    static REFUSED: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
    REFUSED.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

pub fn refuse(hash: &str, now: i64) {
    let mut r = refused();
    if r.len() >= REFUSED_MAX {
        r.retain(|_, until| *until > now);
        if r.len() >= REFUSED_MAX {
            r.clear();
        }
    }
    r.insert(hash.to_string(), now + REFUSED_SECS);
}

pub fn is_refused(hash: &str, now: i64) -> bool {
    refused().get(hash).is_some_and(|until| *until > now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bad_ones_are_found_and_the_rest_stay_in_order() {
        let mut runs = 0;
        let c = keep_valid(
            (0..100).collect(),
            |s| {
                runs += 1;
                !s.contains(&13) && !s.contains(&77)
            },
            || true,
        );
        assert_eq!(c.bad, vec![13, 77]);
        assert_eq!(c.keep, (0..100).filter(|n| *n != 13 && *n != 77).collect::<Vec<_>>());
        assert!(c.undecided.is_empty());
        assert!(runs < 40, "{runs} runs");
    }

    #[test]
    fn a_good_set_costs_one_run() {
        let mut runs = 0;
        let c = keep_valid(vec![1, 2, 3], |_| { runs += 1; true }, || true);
        assert_eq!((c.keep.len(), runs), (3, 1));
    }

    #[test]
    fn running_out_of_time_keeps_only_what_was_proven_good() {
        let mut left = 3;
        let c = keep_valid((0..8).collect(), |s| !s.contains(&0), || { left -= 1; left >= 0 });
        assert!(c.keep.is_empty() && c.bad.is_empty());
        assert_eq!(c.undecided.len(), 8);
    }

    #[test]
    fn a_refused_hash_is_let_in_again_later() {
        refuse("0xcull-test", 1_000);
        assert!(is_refused("0xcull-test", 1_001));
        assert!(!is_refused("0xcull-test", 1_000 + REFUSED_SECS));
        assert!(!is_refused("0xcull-other", 1_001));
    }
}
