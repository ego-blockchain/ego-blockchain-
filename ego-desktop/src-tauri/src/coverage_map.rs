use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

pub const TOPIC: &str = "ego-phone-coverage-v1";
const KEEP_DAYS: i64 = 7;
const MAX_CELLS: usize = 200_000;
const MAX_PER_CELL_DAY: usize = 50;
const MAX_REPORTS_PER_CALL: usize = 50;
const MAX_BATCH: usize = 500;
const MAX_WAITING: usize = 20_000;
const MAX_PER_SOURCE_HOUR: usize = 5_000;
const MAX_CELLS_ANSWERED: usize = 2_000;
const FLUSH_SECS: u64 = 30;
const SAVE_EVERY_FLUSHES: u32 = 20;
const FILE: &str = "phone_coverage.json";

type Cell = (i32, i32);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub cell: Cell,
    pub day: i64,
    pub net: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dbm: Option<i16>,
    pub os: String,
    pub tag: String,
}

#[derive(Serialize, Deserialize)]
struct Batch {
    reports: Vec<Report>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CellSummary {
    pub cell: Cell,
    pub lat: f64,
    pub lon: f64,
    pub net: String,
    pub dbm: Option<i16>,
    pub phones: usize,
    pub android: bool,
    pub ios: bool,
    pub day: i64,
}

#[derive(Debug, PartialEq)]
enum Taken {
    New,
    Known,
    Refused,
}

#[derive(Default)]
struct Store {
    cells: BTreeMap<Cell, HashMap<(i64, String), Report>>,
    waiting: Vec<Report>,
    sources: HashMap<String, usize>,
    sources_hour: i64,
    dirty: bool,
}

static STORE: Mutex<Option<Store>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut Store) -> R) -> R {
    let mut guard = STORE.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(Store::default))
}

fn today() -> i64 {
    chrono::Utc::now().timestamp().div_euclid(86_400)
}

fn rank(net: &str) -> u8 {
    match net {
        "5g" => 4,
        "4g" => 3,
        "3g" => 2,
        "2g" => 1,
        _ => 0,
    }
}

fn valid(r: &Report, today: i64) -> bool {
    (-9_000..9_000).contains(&r.cell.0)
        && (-18_000..18_000).contains(&r.cell.1)
        && (today - 1..=today + 1).contains(&r.day)
        && rank(&r.net) > 0
        && r.dbm.map_or(true, |d| (-160..=-30).contains(&d))
        && matches!(r.os.as_str(), "android" | "ios")
        && r.tag.len() == 32
        && r.tag.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl Store {
    fn take(&mut self, r: Report, today: i64) -> Taken {
        if !valid(&r, today) {
            return Taken::Refused;
        }
        if !self.cells.contains_key(&r.cell) && self.cells.len() >= MAX_CELLS {
            return Taken::Refused;
        }
        let phones = self.cells.entry(r.cell).or_default();
        let key = (r.day, r.tag.clone());
        if let Some(old) = phones.get(&key) {
            if rank(&r.net) <= rank(&old.net) {
                return Taken::Known;
            }
        } else if phones.keys().filter(|k| k.0 == r.day).count() >= MAX_PER_CELL_DAY {
            return Taken::Known;
        }
        phones.insert(key, r);
        self.dirty = true;
        Taken::New
    }

    fn prune(&mut self, today: i64) {
        self.cells.retain(|_, phones| {
            phones.retain(|(day, _), _| today - day < KEEP_DAYS);
            !phones.is_empty()
        });
    }

    fn allow_source(&mut self, source: &str, count: usize, hour: i64) -> bool {
        if self.sources_hour != hour {
            self.sources.clear();
            self.sources_hour = hour;
        }
        let used = self.sources.entry(source.to_string()).or_default();
        if *used + count > MAX_PER_SOURCE_HOUR {
            return false;
        }
        *used += count;
        true
    }

    fn within(&self, south: i32, north: i32, west: i32, east: i32, limit: usize) -> Vec<CellSummary> {
        if south > north || west > east {
            return Vec::new();
        }
        self.cells
            .range((south, i32::MIN)..=(north, i32::MAX))
            .filter(|(cell, _)| (west..=east).contains(&cell.1))
            .filter_map(|(cell, phones)| summarize(*cell, phones))
            .take(limit)
            .collect()
    }

    fn sample(&self, limit: usize) -> Vec<CellSummary> {
        let step = self.cells.len().div_ceil(limit.max(1)).max(1);
        self.cells.iter().step_by(step).filter_map(|(cell, phones)| summarize(*cell, phones)).collect()
    }
}

fn summarize(cell: Cell, phones: &HashMap<(i64, String), Report>) -> Option<CellSummary> {
    let day = phones.keys().map(|k| k.0).max()?;
    let best = phones.values().max_by_key(|r| rank(&r.net))?.net.clone();
    let mut signals: Vec<i16> = phones.values().filter(|r| r.net == best).filter_map(|r| r.dbm).collect();
    signals.sort_unstable();
    let mut per_day: HashMap<i64, usize> = HashMap::new();
    for (d, _) in phones.keys() {
        *per_day.entry(*d).or_default() += 1;
    }
    Some(CellSummary {
        cell,
        lat: (cell.0 as f64 + 0.5) / 100.0,
        lon: (cell.1 as f64 + 0.5) / 100.0,
        net: best,
        dbm: signals.get(signals.len() / 2).copied(),
        phones: per_day.values().copied().max().unwrap_or(0),
        android: phones.values().any(|r| r.os == "android"),
        ios: phones.values().any(|r| r.os == "ios"),
        day,
    })
}

pub fn report(params: &Value) -> Result<Value, (i32, String)> {
    let reports: Vec<Report> = serde_json::from_value(params["reports"].clone())
        .map_err(|_| (-32602, "These coverage reports can't be read.".to_string()))?;
    if reports.is_empty() || reports.len() > MAX_REPORTS_PER_CALL {
        return Err((-32602, format!("Send 1 to {MAX_REPORTS_PER_CALL} coverage reports at a time.")));
    }
    let day = today();
    let (mut new, mut refused) = (0, 0);
    with(|s| {
        for r in reports {
            match s.take(r.clone(), day) {
                Taken::New => {
                    new += 1;
                    if s.waiting.len() < MAX_WAITING {
                        s.waiting.push(r);
                    }
                }
                Taken::Known => {}
                Taken::Refused => refused += 1,
            }
        }
    });
    Ok(json!({ "new": new, "refused": refused }))
}

pub fn cells(params: &Value) -> Result<Value, (i32, String)> {
    let edge = |name: &str| {
        params[name]
            .as_i64()
            .and_then(|v| i32::try_from(v).ok())
            .ok_or((-32602, format!("{name} is missing.")))
    };
    let (south, north, west, east) = (edge("south")?, edge("north")?, edge("west")?, edge("east")?);
    let found = with(|s| s.within(south, north, west, east, MAX_CELLS_ANSWERED));
    Ok(json!({ "cells": found, "today": today() }))
}

pub fn everywhere() -> Vec<CellSummary> {
    with(|s| s.sample(MAX_CELLS_ANSWERED))
}

pub fn receive_gossip(data: &[u8], source: &str) {
    let Ok(batch) = serde_json::from_slice::<Batch>(data) else { return };
    if batch.reports.is_empty() || batch.reports.len() > MAX_BATCH {
        return;
    }
    let now = chrono::Utc::now().timestamp();
    with(|s| {
        if !s.allow_source(source, batch.reports.len(), now.div_euclid(3_600)) {
            return;
        }
        for r in batch.reports {
            s.take(r, now.div_euclid(86_400));
        }
    });
}

fn file() -> std::path::PathBuf {
    crate::ledger::base_data_dir().join(FILE)
}

fn load() {
    let Ok(batch) = std::fs::read(file()).map_err(|_| ()).and_then(|d| serde_json::from_slice::<Batch>(&d).map_err(|_| ())) else { return };
    let day = today();
    with(|s| {
        for r in batch.reports {
            let kept = r.day;
            if kept <= day && day - kept < KEEP_DAYS {
                s.take(r, kept);
            }
        }
        s.dirty = false;
    });
}

fn save() {
    let reports = with(|s| {
        s.prune(today());
        std::mem::take(&mut s.dirty).then(|| s.cells.values().flat_map(|p| p.values().cloned()).collect::<Vec<_>>())
    });
    if let Some(reports) = reports {
        if let Ok(data) = serde_json::to_vec(&Batch { reports }) {
            if crate::utils::atomic_write(&file(), &data).is_err() {
                with(|s| s.dirty = true);
            }
        }
    }
}

pub async fn run() {
    let _ = tokio::task::spawn_blocking(load).await;
    let mut round = 0u32;
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(FLUSH_SECS)).await;
        let batch = with(|s| {
            let n = s.waiting.len().min(MAX_BATCH);
            s.waiting.drain(..n).collect::<Vec<_>>()
        });
        if !batch.is_empty() {
            if let Ok(data) = serde_json::to_vec(&Batch { reports: batch }) {
                crate::p2p::publish_gossip(TOPIC, data).await;
            }
        }
        round = round.wrapping_add(1);
        if round % SAVE_EVERY_FLUSHES == 0 {
            let _ = tokio::task::spawn_blocking(save).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 20_000;

    fn from(tag: u8, cell: Cell, net: &str, dbm: Option<i16>) -> Report {
        Report { cell, day: DAY, net: net.into(), dbm, os: "android".into(), tag: hex::encode([tag; 16]) }
    }

    #[test]
    fn a_phone_counts_once_per_square_and_only_a_better_network_replaces_it() {
        let mut s = Store::default();
        assert_eq!(s.take(from(1, (4266, 2116), "4g", Some(-100)), DAY), Taken::New);
        assert_eq!(s.take(from(1, (4266, 2116), "4g", Some(-90)), DAY), Taken::Known);
        assert_eq!(s.take(from(1, (4266, 2116), "5g", Some(-95)), DAY), Taken::New);
        assert_eq!(s.take(from(1, (4266, 2116), "3g", None), DAY), Taken::Known);
        assert_eq!(s.take(from(2, (4266, 2116), "5g", Some(-85)), DAY), Taken::New);
        let found = s.within(4200, 4300, 2100, 2200, 10);
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].net.as_str(), found[0].phones, found[0].dbm), ("5g", 2, Some(-85)));
        assert!(found[0].android && !found[0].ios);
        assert!((found[0].lat - 42.665).abs() < 1e-9);
    }

    #[test]
    fn bad_reports_are_refused() {
        let good = from(1, (0, 0), "4g", None);
        assert!(valid(&good, DAY));
        for bad in [
            Report { cell: (9_000, 0), ..good.clone() },
            Report { cell: (0, -18_001), ..good.clone() },
            Report { day: DAY - 2, ..good.clone() },
            Report { day: DAY + 2, ..good.clone() },
            Report { net: "wifi".into(), ..good.clone() },
            Report { dbm: Some(10), ..good.clone() },
            Report { os: "desktop".into(), ..good.clone() },
            Report { tag: "AB".repeat(16), ..good.clone() },
            Report { tag: "ab".into(), ..good.clone() },
        ] {
            assert!(!valid(&bad, DAY), "{bad:?}");
        }
        assert!(report(&json!({ "reports": [] })).is_err());
        assert!(report(&json!({ "reports": [{ "address": "egot1abc" }] })).is_err());
        assert!(cells(&json!({ "south": 1 })).is_err());
    }

    #[test]
    fn a_square_and_a_source_have_limits_and_old_days_go_away() {
        let mut s = Store::default();
        for tag in 0..60 {
            s.take(from(tag, (1, 1), "4g", None), DAY);
        }
        assert_eq!(s.within(1, 1, 1, 1, 10)[0].phones, MAX_PER_CELL_DAY);
        assert!(s.allow_source("a", MAX_PER_SOURCE_HOUR, 7));
        assert!(!s.allow_source("a", 1, 7));
        assert!(s.allow_source("b", 1, 7));
        assert!(s.allow_source("a", 1, 8));
        s.prune(DAY + KEEP_DAYS - 1);
        assert_eq!(s.cells.len(), 1);
        s.prune(DAY + KEEP_DAYS);
        assert!(s.cells.is_empty());
    }

    #[test]
    fn a_map_area_only_returns_the_squares_inside_it() {
        let mut s = Store::default();
        for cell in [(10, 10), (10, 20), (11, 10), (12, 10), (-5, -5)] {
            s.take(from(1, cell, "4g", None), DAY);
        }
        let inside: Vec<Cell> = s.within(10, 11, 5, 15, 10).into_iter().map(|c| c.cell).collect();
        assert_eq!(inside, vec![(10, 10), (11, 10)]);
        assert_eq!(s.within(-100, 100, -100, 100, 2).len(), 2);
        assert!(s.within(5, 1, 0, 0, 10).is_empty());
        assert_eq!(s.sample(10).len(), 5);
        assert_eq!(s.sample(2).iter().map(|c| c.cell).collect::<Vec<_>>(), vec![(-5, -5), (11, 10)], "a full map is thinned out evenly");
    }
}
