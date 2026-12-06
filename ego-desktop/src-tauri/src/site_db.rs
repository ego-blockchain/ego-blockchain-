use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

pub const RULES_PATH: &str = "/ego-db.json";
pub const HIDDEN: &str = "_hidden";
pub const MAX_VALUE_BYTES: usize = 64 * 1024;
const DEFAULT_VALUE_BYTES: usize = 4 * 1024;
const MAX_KEY: usize = 128;
const MAX_COLLECTIONS: usize = 32;
const MAX_RECORDS_PER_COLLECTION: usize = 20_000;
const OWN_SITE_BYTES: u64 = 100 * 1024 * 1024;
const AUTHOR_WRITES_PER_MINUTE: u32 = 30;
const SITE_WRITES_PER_MINUTE: u32 = 600;
const MAX_ANSWER_BYTES: usize = 2 * 1024 * 1024;
const MAX_LIST: usize = 500;
const CLOCK_SKEW_MS: i64 = 10 * 60 * 1000;
const WRITE_WAIT: Duration = Duration::from_secs(12);
const READ_WAIT: Duration = Duration::from_millis(2_500);
const POLL: Duration = Duration::from_millis(150);
const SYNC_EVERY: Duration = Duration::from_secs(600);
const PRIVATE_PREFIX: &str = "enc1:";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Collection {
    #[serde(default)]
    pub write: String,
    #[serde(default)]
    pub private: bool,
    #[serde(default)]
    pub max_bytes: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Rules {
    #[serde(default)]
    pub collections: BTreeMap<String, Collection>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DbRecord {
    pub site: String,
    pub owner: String,
    pub col: String,
    pub author: String,
    pub key: String,
    pub value: String,
    pub ts: i64,
    #[serde(default)]
    pub deleted: bool,
    pub pubkey: String,
    pub sig: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub dil_pubkey: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub dil_sig: String,
}

type Table = BTreeMap<String, DbRecord>;

fn valid_col_name(c: &str) -> bool {
    (1..=40).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-') && !c.starts_with('_')
}

pub fn parse_rules(bytes: &[u8]) -> Result<Rules, String> {
    let rules: Rules = serde_json::from_slice(bytes).map_err(|e| format!("ego-db.json is not valid: {e}"))?;
    if rules.collections.is_empty() {
        return Err("ego-db.json lists no collections.".into());
    }
    if rules.collections.len() > MAX_COLLECTIONS {
        return Err(format!("ego-db.json can list at most {MAX_COLLECTIONS} collections."));
    }
    for (name, c) in &rules.collections {
        if !valid_col_name(name) {
            return Err(format!("\"{name}\" can't be a collection name. Use lowercase letters, digits, - and _."));
        }
        if c.write != "owner" && c.write != "anyone" {
            return Err(format!("Collection \"{name}\" needs \"write\": \"owner\" or \"anyone\"."));
        }
        if c.max_bytes.is_some_and(|m| m == 0 || m > MAX_VALUE_BYTES) {
            return Err(format!("max_bytes for \"{name}\" must be between 1 and {MAX_VALUE_BYTES}."));
        }
    }
    Ok(rules)
}

pub fn signing_bytes(r: &DbRecord) -> Vec<u8> {
    let mut b = format!("ego/site-db/v1\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n", r.site, r.owner, r.col, r.author, r.key, r.ts, r.deleted).into_bytes();
    b.extend_from_slice(r.value.as_bytes());
    b
}

fn clean(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && !s.chars().any(|c| c.is_control())
}

pub fn well_formed(r: &DbRecord) -> bool {
    crate::eo_names::valid_name(&r.site)
        && clean(&r.owner, 90)
        && clean(&r.author, 90)
        && clean(&r.key, MAX_KEY)
        && (r.col == HIDDEN || valid_col_name(&r.col))
        && r.value.len() <= MAX_VALUE_BYTES * 2
        && r.ts > 0
}

pub fn verify(r: &DbRecord, pin: Option<[u8; 32]>, now: i64) -> bool {
    let bytes = signing_bytes(r);
    crate::sharding::signed_by(&r.author, &r.pubkey, &r.sig, &bytes)
        && crate::site_mirror::pq_signature_ok(&r.dil_pubkey, &r.dil_sig, &bytes, pin, now)
}

pub fn allowed(rules: &Rules, r: &DbRecord) -> Result<(), String> {
    if r.col == HIDDEN {
        if r.author != r.owner {
            return Err("Only the site owner can hide records.".into());
        }
        if r.key.splitn(3, '/').count() != 3 {
            return Err("A hidden mark needs collection/author/key.".into());
        }
        return Ok(());
    }
    let c = rules.collections.get(&r.col).ok_or_else(|| format!("This site has no collection called \"{}\".", r.col))?;
    if c.write == "owner" && r.author != r.owner {
        return Err(format!("Only the site owner can write to \"{}\".", r.col));
    }
    let max = c.max_bytes.unwrap_or(DEFAULT_VALUE_BYTES).min(MAX_VALUE_BYTES);
    let size = if c.private { r.value.len() * 3 / 4 } else { r.value.len() };
    if !r.deleted && size > max + 64 {
        return Err(format!("This record is {size} bytes; \"{}\" allows {max}.", r.col));
    }
    if !r.deleted && !c.private && serde_json::from_str::<Value>(&r.value).is_err() {
        return Err("The value must be JSON.".into());
    }
    if c.private && !r.deleted && !r.value.starts_with(PRIVATE_PREFIX) {
        return Err(format!("\"{}\" is private, so its records must be encrypted.", r.col));
    }
    Ok(())
}

fn root() -> PathBuf {
    crate::ledger::data_dir().join("sitedb")
}

fn table_path(site: &str, col: &str) -> Option<PathBuf> {
    (crate::eo_names::valid_name(site) && (col == HIDDEN || valid_col_name(col))).then(|| root().join(site).join(format!("{col}.json")))
}

fn store_lock() -> &'static Mutex<()> {
    static L: OnceLock<Mutex<()>> = OnceLock::new();
    L.get_or_init(Default::default)
}

fn load_table(site: &str, col: &str) -> Table {
    table_path(site, col).and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save_table(site: &str, col: &str, t: &Table) -> Result<(), String> {
    let path = table_path(site, col).ok_or("Bad collection name.")?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let bytes = serde_json::to_vec(t).map_err(|e| e.to_string())?;
    crate::utils::atomic_write(&path, &bytes).map_err(|e| e.to_string())
}

fn row_key(r: &DbRecord) -> String {
    format!("{}/{}", r.author, r.key)
}

pub fn merge(table: &mut Table, r: DbRecord) -> bool {
    let k = row_key(&r);
    if table.get(&k).is_some_and(|old| old.ts >= r.ts) {
        return false;
    }
    table.insert(k, r);
    true
}

fn site_db_bytes(site: &str) -> u64 {
    std::fs::read_dir(root().join(site))
        .map(|d| d.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum())
        .unwrap_or(0)
}

fn record_bytes(r: &DbRecord) -> u64 {
    (r.value.len() + r.key.len() + r.author.len() + r.pubkey.len() + r.sig.len() + r.dil_pubkey.len() + r.dil_sig.len() + 200) as u64
}

fn allowed_bytes(owner: &str, me: &str, site: &str, now: i64) -> u64 {
    let plan = crate::site_mirror::plan_bytes(owner, now);
    if plan == 0 {
        return if owner == me { OWN_SITE_BYTES } else { 0 };
    }
    let used = crate::site_mirror::held_site_bytes(owner).saturating_add(crate::site_mirror::held_site_names(owner).iter().filter(|n| n.as_str() != site).map(|n| site_db_bytes(n)).sum());
    plan.saturating_sub(used)
}

fn writes() -> &'static Mutex<HashMap<String, (i64, u32)>> {
    static W: OnceLock<Mutex<HashMap<String, (i64, u32)>>> = OnceLock::new();
    W.get_or_init(Default::default)
}

fn under_limit(key: String, limit: u32, now: i64) -> bool {
    let minute = now / 60;
    let mut map = writes().lock().unwrap_or_else(|e| e.into_inner());
    if map.len() > 50_000 {
        map.retain(|_, (m, _)| *m == minute);
    }
    let e = map.entry(key).or_insert((minute, 0));
    if e.0 != minute {
        *e = (minute, 0);
    }
    e.1 += 1;
    e.1 <= limit
}

pub fn i_keep(owner: &str, me: &str, now: i64) -> bool {
    !me.is_empty() && (owner == me || crate::site_mirror::keeps(owner, me, now))
}

fn local_rules(owner: &str, me: &str, site: &str) -> Result<Rules, String> {
    let m = if owner == me { crate::site_mirror::own_manifest(me, site) } else { crate::site_mirror::held_manifest(owner, site) };
    let m = m.ok_or("This computer doesn't have the site's files yet.")?;
    let f = m.files.iter().find(|f| f.path == RULES_PATH).ok_or("This site has no ego-db.json, so it has no database.")?;
    let bytes = if owner == me { crate::site_mirror::own_file(me, &f.cid) } else { crate::site_mirror::held_file(&f.cid) };
    parse_rules(&bytes.ok_or("ego-db.json isn't on this computer yet.")?)
}

fn check(r: &DbRecord, owner: &str, rules: &Rules, now_ms: i64) -> Result<(), String> {
    if !well_formed(r) {
        return Err("This record is not well formed.".into());
    }
    if r.owner != owner {
        return Err("This record was written for another owner of the name.".into());
    }
    if r.ts > now_ms + CLOCK_SKEW_MS {
        return Err("This record is dated in the future. Check the computer's clock.".into());
    }
    if !verify(r, crate::site_mirror::owner_pin(&r.author), now_ms / 1000) {
        return Err("The signature on this record is not valid.".into());
    }
    allowed(rules, r)
}

fn keep(r: DbRecord, me: &str, now_ms: i64, rate_limited: bool) -> Result<bool, String> {
    let now = now_ms / 1000;
    let owner = crate::eo_names::owner_of(&r.site, now).ok_or("Nobody owns this .eo name.")?;
    if !i_keep(&owner, me, now) {
        return Err("This computer doesn't keep this site.".into());
    }
    let rules = local_rules(&owner, me, &r.site)?;
    check(&r, &owner, &rules, now_ms)?;
    if rate_limited
        && (!under_limit(format!("{}|{}", r.site, r.author), AUTHOR_WRITES_PER_MINUTE, now) || !under_limit(r.site.clone(), SITE_WRITES_PER_MINUTE, now))
    {
        return Err("Too many writes right now. Try again in a minute.".into());
    }
    let _guard = store_lock().lock().unwrap_or_else(|e| e.into_inner());
    if site_db_bytes(&r.site).saturating_add(record_bytes(&r)) > allowed_bytes(&owner, me, &r.site, now) {
        return Err("This site's database is full. The owner needs a bigger hosting plan.".into());
    }
    let mut table = load_table(&r.site, &r.col);
    if table.len() >= MAX_RECORDS_PER_COLLECTION && !table.contains_key(&row_key(&r)) {
        return Err(format!("\"{}\" is full ({MAX_RECORDS_PER_COLLECTION} records).", r.col));
    }
    let (site, col) = (r.site.clone(), r.col.clone());
    let changed = merge(&mut table, r);
    if changed {
        save_table(&site, &col, &table)?;
    }
    Ok(changed)
}

pub fn host_write(r: DbRecord) -> Result<bool, String> {
    let me = crate::ledger::Ledger::load().address;
    keep(r, &me, chrono::Utc::now().timestamp_millis(), true)
}

pub fn host_answer(site: &str, cols: &[String], since: i64, limit: usize) -> Option<Vec<DbRecord>> {
    let me = crate::ledger::Ledger::load().address;
    let owner = crate::eo_names::owner_of(site, chrono::Utc::now().timestamp())?;
    if !i_keep(&owner, &me, chrono::Utc::now().timestamp()) {
        return None;
    }
    let mut all: Vec<DbRecord> = cols
        .iter()
        .take(4)
        .flat_map(|c| load_table(site, c).into_values())
        .filter(|r| r.ts > since && r.owner == owner)
        .collect();
    all.sort_by(|a, b| b.ts.cmp(&a.ts));
    let mut out = Vec::new();
    let mut bytes = 0usize;
    for r in all.into_iter().take(limit.clamp(1, MAX_LIST * 2)) {
        bytes += record_bytes(&r) as usize;
        if bytes > MAX_ANSWER_BYTES {
            break;
        }
        out.push(r);
    }
    Some(out)
}

fn cache() -> &'static Mutex<HashMap<(String, String), Table>> {
    static C: OnceLock<Mutex<HashMap<(String, String), Table>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

fn answers() -> &'static Mutex<HashMap<String, i64>> {
    static A: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
    A.get_or_init(Default::default)
}

pub fn on_data(site: String, records: Vec<DbRecord>) {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let now = now_ms / 1000;
    let Some(owner) = crate::eo_names::owner_of(&site, now) else { return };
    let me = crate::ledger::Ledger::load().address;
    let host = i_keep(&owner, &me, now);
    let mut fresh = Vec::new();
    for r in records.into_iter().take(MAX_LIST * 2) {
        if r.site != site || r.owner != owner || !well_formed(&r) || r.ts > now_ms + CLOCK_SKEW_MS {
            continue;
        }
        if !verify(&r, crate::site_mirror::owner_pin(&r.author), now) {
            continue;
        }
        fresh.push(r);
    }
    if host {
        for r in fresh.iter().cloned() {
            let _ = keep(r, &me, now_ms, false);
        }
    }
    let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
    if c.len() > 400 {
        c.clear();
    }
    for r in fresh {
        let t = c.entry((site.clone(), r.col.clone())).or_default();
        merge(t, r);
    }
    answers().lock().unwrap_or_else(|e| e.into_inner()).insert(site, now_ms);
}

fn acks() -> &'static Mutex<HashMap<String, (bool, String)>> {
    static A: OnceLock<Mutex<HashMap<String, (bool, String)>>> = OnceLock::new();
    A.get_or_init(Default::default)
}

fn ack_key(site: &str, col: &str, author: &str, key: &str, ts: i64) -> String {
    format!("{site}|{col}|{author}|{key}|{ts}")
}

pub fn on_ack(site: String, col: String, author: String, key: String, ts: i64, ok: bool, error: String) {
    let mut a = acks().lock().unwrap_or_else(|e| e.into_inner());
    if a.len() > 5_000 {
        a.clear();
    }
    let k = ack_key(&site, &col, &author, &key, ts);
    if a.get(&k).is_some_and(|(was_ok, _)| *was_ok) {
        return;
    }
    a.insert(k, (ok, error.chars().take(200).collect()));
}

fn hosts_of(owner: &str, me: &str) -> Vec<String> {
    let mut out = vec![owner.to_string()];
    out.extend(crate::chain_db::hosting_plan_hosts(owner));
    let mut seen = HashSet::new();
    out.retain(|a| a != me && !a.is_empty() && seen.insert(a.clone()));
    out
}

fn my_seed() -> Option<Vec<u8>> {
    crate::ledger::load_seed().ok().flatten().filter(|s| s.len() >= 32).map(|s| s[..32].to_vec())
}

fn private_key(seed: &[u8], site: &str, col: &str) -> [u8; 32] {
    let mut material = seed.to_vec();
    material.extend_from_slice(site.as_bytes());
    material.push(0);
    material.extend_from_slice(col.as_bytes());
    blake3::derive_key("ego site-db private v1", &material)
}

pub fn seal(seed: &[u8], site: &str, col: &str, plain: &str) -> Result<String, String> {
    let cipher = Aes256Gcm::new_from_slice(&private_key(seed, site, col)).map_err(|e| e.to_string())?;
    let mut nonce = [0u8; 12];
    OsRng.fill_bytes(&mut nonce);
    let ct = cipher.encrypt(Nonce::from_slice(&nonce), plain.as_bytes()).map_err(|e| e.to_string())?;
    let mut sealed = nonce.to_vec();
    sealed.extend_from_slice(&ct);
    Ok(format!("{PRIVATE_PREFIX}{}", STANDARD.encode(sealed)))
}

pub fn open(seed: &[u8], site: &str, col: &str, value: &str) -> Option<String> {
    let sealed = STANDARD.decode(value.strip_prefix(PRIVATE_PREFIX)?).ok()?;
    if sealed.len() <= 12 {
        return None;
    }
    let cipher = Aes256Gcm::new_from_slice(&private_key(seed, site, col)).ok()?;
    let plain = cipher.decrypt(Nonce::from_slice(&sealed[..12]), &sealed[12..]).ok()?;
    String::from_utf8(plain).ok()
}

fn sign(seed: &[u8], mut r: DbRecord) -> Result<DbRecord, String> {
    let arr: [u8; 32] = seed.get(..32).and_then(|s| s.try_into().ok()).ok_or("The wallet seed is missing.")?;
    let kp = ego_core::KeyPair::from_bytes(&arr).map_err(|e| e.to_string())?;
    let pk: [u8; 32] = kp.ed25519_public_key().as_bytes()[..32].try_into().map_err(|_| "Bad key.".to_string())?;
    r.author = crate::market_chain::address_of(&pk);
    r.pubkey = hex::encode(pk);
    let bytes = signing_bytes(&r);
    r.sig = hex::encode(kp.sign_ed25519(&bytes).as_bytes());
    r.dil_pubkey = hex::encode(kp.dilithium_public_key().as_bytes());
    r.dil_sig = hex::encode(kp.sign_dilithium(&bytes).signature_data);
    Ok(r)
}

pub fn author_of(seed: &[u8]) -> Option<String> {
    let arr: [u8; 32] = seed.get(..32)?.try_into().ok()?;
    let kp = ego_core::KeyPair::from_bytes(&arr).ok()?;
    let pk: [u8; 32] = kp.ed25519_public_key().as_bytes()[..32].try_into().ok()?;
    Some(crate::market_chain::address_of(&pk))
}

async fn site_rules(site: &str) -> Result<(String, String, Rules), String> {
    let (me, owner, m) = crate::eo_web::resolve(site, true).await.map_err(|(_, _, msg)| msg)?;
    let f = m.files.iter().find(|f| f.path == RULES_PATH).ok_or_else(|| format!("{site}.eo has no ego-db.json, so it has no database."))?;
    let bytes = crate::eo_web::fetch(&me, &owner, site, &f.cid).await.ok_or("ego-db.json could not be fetched yet. Try again in a moment.")?;
    Ok((me, owner, parse_rules(&bytes)?))
}

pub async fn write(site: &str, col: &str, key: &str, value: &str, deleted: bool) -> Result<Value, String> {
    let (me, owner, rules) = site_rules(site).await?;
    let seed = my_seed().ok_or("Open a wallet first.")?;
    let private = rules.collections.get(col).is_some_and(|c| c.private);
    let value = if deleted {
        String::new()
    } else if private {
        seal(&seed, site, col, value)?
    } else {
        value.to_string()
    };
    let draft = DbRecord {
        site: site.to_string(),
        owner: owner.clone(),
        col: col.to_string(),
        key: key.to_string(),
        value,
        ts: chrono::Utc::now().timestamp_millis(),
        deleted,
        ..Default::default()
    };
    let r = sign(&seed, draft)?;
    allowed(&rules, &r)?;
    if !well_formed(&r) {
        return Err("Keys must be 1 to 128 characters without line breaks.".into());
    }
    let now = chrono::Utc::now().timestamp();
    let mut stored_here = false;
    if i_keep(&owner, &me, now) {
        let local = r.clone();
        tokio::task::spawn_blocking(move || host_write(local)).await.map_err(|e| e.to_string())??;
        stored_here = true;
    }
    let to = {
        let (owner, me) = (owner.clone(), me.clone());
        tokio::task::spawn_blocking(move || hosts_of(&owner, &me)).await.unwrap_or_default()
    };
    let result = json!({ "key": r.key, "ts": r.ts, "author": r.author });
    if to.is_empty() {
        return if stored_here { Ok(result) } else { Err("No computer keeps this site's database.".into()) };
    }
    let my_ep = crate::p2p::get_public_endpoint().await;
    let k = ack_key(&r.site, &r.col, &r.author, &r.key, r.ts);
    let msg = crate::p2p::P2PMessage::SiteDbWrite { record: r, requester_addr: me.clone(), requester_endpoint: my_ep };
    crate::eo_web::send_all(&me, &to, &msg, false).await;
    if stored_here {
        return Ok(result);
    }
    let started = tokio::time::Instant::now();
    let mut resent = false;
    let mut last_err = String::new();
    while started.elapsed() < WRITE_WAIT {
        if let Some((ok, err)) = acks().lock().unwrap_or_else(|e| e.into_inner()).get(&k).cloned() {
            if ok {
                return Ok(result);
            }
            last_err = err;
        }
        if !resent && started.elapsed() >= Duration::from_secs(4) {
            resent = true;
            crate::eo_web::send_all(&me, &to, &msg, true).await;
        }
        tokio::time::sleep(POLL).await;
    }
    Err(if last_err.is_empty() { "No computer that keeps this site answered. It may be offline; try again later.".into() } else { last_err })
}

pub async fn hide(site: &str, col: &str, author: &str, key: &str, unhide: bool) -> Result<Value, String> {
    if !valid_col_name(col) || author.is_empty() || key.is_empty() {
        return Err("Say which collection, author and key to hide.".into());
    }
    write(site, HIDDEN, &format!("{col}/{author}/{key}"), "true", unhide).await
}

async fn refresh(site: &str, owner: &str, me: &str, cols: Vec<String>) {
    let before = answers().lock().unwrap_or_else(|e| e.into_inner()).get(site).copied().unwrap_or(0);
    if i_keep(owner, me, chrono::Utc::now().timestamp()) {
        let (s, c) = (site.to_string(), cols.clone());
        if let Ok(Some(local)) = tokio::task::spawn_blocking(move || host_answer(&s, &c, 0, MAX_LIST * 2)).await {
            let s = site.to_string();
            let _ = tokio::task::spawn_blocking(move || on_data(s, local)).await;
        }
    }
    let to = {
        let (owner, me) = (owner.to_string(), me.to_string());
        tokio::task::spawn_blocking(move || hosts_of(&owner, &me)).await.unwrap_or_default()
    };
    if to.is_empty() {
        return;
    }
    let msg = crate::p2p::P2PMessage::SiteDbQuery {
        site: site.to_string(),
        cols,
        since: 0,
        limit: (MAX_LIST * 2) as u32,
        requester_addr: me.to_string(),
        requester_endpoint: crate::p2p::get_public_endpoint().await,
    };
    crate::eo_web::send_all(me, &to, &msg, false).await;
    let started = tokio::time::Instant::now();
    while started.elapsed() < READ_WAIT {
        if answers().lock().unwrap_or_else(|e| e.into_inner()).get(site).copied().unwrap_or(0) > before {
            tokio::time::sleep(Duration::from_millis(300)).await;
            return;
        }
        tokio::time::sleep(POLL).await;
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Row {
    pub key: String,
    pub author: String,
    pub value: Value,
    pub ts: i64,
    pub mine: bool,
}

pub fn view(table: &Table, hidden: &Table, col: &str, author: &str, me: &str, show_mine: bool, private: Option<(&[u8], &str)>, limit: usize) -> Vec<Row> {
    let hidden_keys: HashSet<&str> = hidden.values().filter(|h| !h.deleted).filter_map(|h| h.key.strip_prefix(&format!("{col}/"))).collect();
    let mut rows: Vec<Row> = table
        .values()
        .filter(|r| !r.deleted && (author.is_empty() || r.author == author))
        .filter(|r| !hidden_keys.contains(format!("{}/{}", r.author, r.key).as_str()))
        .filter_map(|r| {
            let value = match private {
                Some((seed, site)) => {
                    if r.author != me {
                        return None;
                    }
                    serde_json::from_str(&open(seed, site, col, &r.value)?).ok()?
                }
                None => serde_json::from_str(&r.value).unwrap_or(Value::Null),
            };
            Some(Row { key: r.key.clone(), author: r.author.clone(), value, ts: r.ts, mine: show_mine && r.author == me })
        })
        .collect();
    rows.sort_by(|a, b| b.ts.cmp(&a.ts));
    rows.truncate(limit.clamp(1, MAX_LIST));
    rows
}

pub async fn list(site: &str, col: &str, author: &str, limit: usize, consented: bool) -> Result<Value, String> {
    let (me, owner, rules) = site_rules(site).await?;
    let c = rules.collections.get(col).ok_or_else(|| format!("{site}.eo has no collection called \"{col}\"."))?;
    if c.private && !consented {
        return Err("Reading private data needs your permission first. Save something to this site to allow it.".into());
    }
    refresh(site, &owner, &me, vec![col.to_string(), HIDDEN.to_string()]).await;
    let seed = if c.private { Some(my_seed().ok_or("Open a wallet first.")?) } else { None };
    let author_filter = if c.private { me.clone() } else { author.to_string() };
    let cache = cache().lock().unwrap_or_else(|e| e.into_inner());
    let empty = Table::new();
    let table = cache.get(&(site.to_string(), col.to_string())).unwrap_or(&empty);
    let hidden = cache.get(&(site.to_string(), HIDDEN.to_string())).unwrap_or(&empty);
    let rows = view(table, hidden, col, &author_filter, &me, consented, seed.as_deref().map(|s| (s, site)), limit);
    Ok(serde_json::to_value(rows).unwrap_or(Value::Null))
}

pub async fn get(site: &str, col: &str, author: &str, key: &str, consented: bool) -> Result<Value, String> {
    let me = crate::ledger::Ledger::load().address;
    let who = if author.is_empty() { me } else { author.to_string() };
    let rows = list(site, col, &who, MAX_LIST, consented).await?;
    Ok(rows.as_array().and_then(|a| a.iter().find(|r| r["key"] == key)).map(|r| r["value"].clone()).unwrap_or(Value::Null))
}

fn consent_path() -> PathBuf {
    root().join("allowed.json")
}

pub fn consented(site: &str) -> bool {
    std::fs::read(consent_path())
        .ok()
        .and_then(|b| serde_json::from_slice::<HashMap<String, bool>>(&b).ok())
        .is_some_and(|m| m.get(site).copied().unwrap_or(false))
}

pub fn set_consent(site: &str, allow: bool) {
    let mut m: HashMap<String, bool> = std::fs::read(consent_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    m.insert(site.to_string(), allow);
    let _ = std::fs::create_dir_all(root());
    if let Ok(b) = serde_json::to_vec(&m) {
        let _ = crate::utils::atomic_write(&consent_path(), &b);
    }
}

fn newest(site: &str, cols: &[String]) -> i64 {
    cols.iter().flat_map(|c| load_table(site, c).into_values().map(|r| r.ts)).max().unwrap_or(0)
}

pub async fn sync_loop() {
    tokio::time::sleep(Duration::from_secs(120)).await;
    loop {
        let jobs = tokio::task::spawn_blocking(|| {
            let me = crate::ledger::Ledger::load().address;
            let now = chrono::Utc::now().timestamp();
            let mut jobs = Vec::new();
            for (owner, site) in crate::site_mirror::held_sites() {
                if crate::eo_names::owner_of(&site, now).as_deref() != Some(owner.as_str()) || !i_keep(&owner, &me, now) {
                    continue;
                }
                let Ok(rules) = local_rules(&owner, &me, &site) else { continue };
                let mut cols: Vec<String> = rules.collections.keys().cloned().collect();
                cols.push(HIDDEN.to_string());
                for chunk in cols.chunks(4) {
                    let since = newest(&site, chunk).saturating_sub(5 * 60 * 1000);
                    jobs.push((me.clone(), owner.clone(), site.clone(), chunk.to_vec(), since));
                }
            }
            jobs
        })
        .await
        .unwrap_or_default();
        for (me, owner, site, cols, since) in jobs {
            let to = hosts_of(&owner, &me);
            if to.is_empty() {
                continue;
            }
            let msg = crate::p2p::P2PMessage::SiteDbQuery {
                site,
                cols,
                since,
                limit: (MAX_LIST * 2) as u32,
                requester_addr: me.clone(),
                requester_endpoint: crate::p2p::get_public_endpoint().await,
            };
            crate::eo_web::send_all(&me, &to, &msg, false).await;
        }
        tokio::time::sleep(SYNC_EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> Rules {
        parse_rules(br#"{"collections":{"comments":{"write":"anyone","max_bytes":200},"news":{"write":"owner"},"notes":{"write":"anyone","private":true}}}"#).unwrap()
    }

    fn signed(seed: &[u8; 32], owner: &str, col: &str, key: &str, value: &str, ts: i64) -> DbRecord {
        sign(seed, DbRecord { site: "myshop".into(), owner: owner.into(), col: col.into(), key: key.into(), value: value.into(), ts, ..Default::default() }).unwrap()
    }

    #[test]
    fn rules_files_are_checked() {
        assert_eq!(rules().collections.len(), 3);
        assert!(parse_rules(br#"{"collections":{}}"#).is_err());
        assert!(parse_rules(br#"{"collections":{"Bad Name":{"write":"anyone"}}}"#).is_err());
        assert!(parse_rules(br#"{"collections":{"x":{"write":"everyone"}}}"#).is_err());
        assert!(parse_rules(br#"{"collections":{"x":{"write":"anyone","max_bytes":999999}}}"#).is_err());
        assert!(parse_rules(br#"{"collections":{"_hidden":{"write":"anyone"}}}"#).is_err());
        assert!(parse_rules(b"not json").is_err());
    }

    #[test]
    fn records_are_signed_by_their_author_and_follow_the_rules() {
        let (owner_seed, visitor_seed) = ([5u8; 32], [6u8; 32]);
        let owner = author_of(&owner_seed).unwrap();
        let r = signed(&visitor_seed, &owner, "comments", "c1", r#"{"text":"hi"}"#, 1_000);
        assert_eq!(r.author, author_of(&visitor_seed).unwrap());
        assert!(verify(&r, None, 1));
        let pin = Some(*blake3::hash(&hex::decode(&r.dil_pubkey).unwrap()).as_bytes());
        assert!(verify(&r, pin, crate::site_mirror::DILITHIUM_REQUIRED_FROM));
        assert!(allowed(&rules(), &r).is_ok());

        let mut forged = r.clone();
        forged.value = r#"{"text":"changed"}"#.into();
        assert!(!verify(&forged, None, 1), "nobody can change a visitor's record");
        let mut stolen = r.clone();
        stolen.author = owner.clone();
        assert!(!verify(&stolen, None, 1), "a record can't claim another author");

        let news = signed(&visitor_seed, &owner, "news", "n1", r#""spam""#, 1_000);
        assert!(allowed(&rules(), &news).is_err(), "only the owner writes owner collections");
        let real_news = signed(&owner_seed, &owner, "news", "n1", r#""hello""#, 1_000);
        assert!(allowed(&rules(), &real_news).is_ok());

        let big = signed(&visitor_seed, &owner, "comments", "c2", &format!("\"{}\"", "a".repeat(400)), 1_000);
        assert!(allowed(&rules(), &big).is_err(), "max_bytes is enforced");
        let not_json = signed(&visitor_seed, &owner, "comments", "c3", "hello", 1_000);
        assert!(allowed(&rules(), &not_json).is_err());
        let unknown = signed(&visitor_seed, &owner, "orders", "o1", "1", 1_000);
        assert!(allowed(&rules(), &unknown).is_err());
        let plain_private = signed(&visitor_seed, &owner, "notes", "p1", r#""secret""#, 1_000);
        assert!(allowed(&rules(), &plain_private).is_err(), "private collections only take sealed values");
        let hide_by_visitor = signed(&visitor_seed, &owner, HIDDEN, "comments/x/c1", "true", 1_000);
        assert!(allowed(&rules(), &hide_by_visitor).is_err());
        let hide_by_owner = signed(&owner_seed, &owner, HIDDEN, &format!("comments/{}/c1", r.author), "true", 1_000);
        assert!(allowed(&rules(), &hide_by_owner).is_ok());
    }

    #[test]
    fn the_newest_write_wins_and_hidden_or_deleted_rows_drop_out() {
        let (owner_seed, a, b) = ([5u8; 32], [6u8; 32], [7u8; 32]);
        let owner = author_of(&owner_seed).unwrap();
        let mut t = Table::new();
        assert!(merge(&mut t, signed(&a, &owner, "comments", "k", r#""v1""#, 10)));
        assert!(merge(&mut t, signed(&a, &owner, "comments", "k", r#""v2""#, 20)));
        assert!(!merge(&mut t, signed(&a, &owner, "comments", "k", r#""old""#, 15)));
        assert!(merge(&mut t, signed(&b, &owner, "comments", "k", r#""bob""#, 12)));
        let me = author_of(&a).unwrap();
        let rows = view(&t, &Table::new(), "comments", "", &me, true, None, 10);
        assert_eq!(rows.len(), 2, "same key from two authors are two rows");
        assert_eq!(rows[0].value, json!("v2"));
        assert!(rows[0].mine && !rows[1].mine);
        assert!(view(&t, &Table::new(), "comments", "", &me, false, None, 10).iter().all(|r| !r.mine), "no consent, no identity");

        let mut hidden = Table::new();
        let bob = author_of(&b).unwrap();
        merge(&mut hidden, signed(&owner_seed, &owner, HIDDEN, &format!("comments/{bob}/k"), "true", 30));
        assert_eq!(view(&t, &hidden, "comments", "", &me, true, None, 10).len(), 1, "the owner can hide a record");

        let mut del = signed(&a, &owner, "comments", "k", "", 40);
        del.deleted = true;
        merge(&mut t, del);
        assert!(view(&t, &hidden, "comments", "", &me, true, None, 10).is_empty());
    }

    #[test]
    fn private_records_open_only_for_their_author() {
        let (owner_seed, a, b) = ([5u8; 32], [6u8; 32], [7u8; 32]);
        let owner = author_of(&owner_seed).unwrap();
        let sealed = seal(&a, "myshop", "notes", r#"{"pin":"1234"}"#).unwrap();
        assert!(sealed.starts_with(PRIVATE_PREFIX) && !sealed.contains("1234"));
        assert_eq!(open(&a, "myshop", "notes", &sealed).unwrap(), r#"{"pin":"1234"}"#);
        assert!(open(&b, "myshop", "notes", &sealed).is_none());
        assert!(open(&a, "othersite", "notes", &sealed).is_none());
        let r = signed(&a, &owner, "notes", "p", &sealed, 5);
        assert!(allowed(&rules(), &r).is_ok());
        let mut t = Table::new();
        merge(&mut t, r);
        let me = author_of(&a).unwrap();
        let rows = view(&t, &Table::new(), "notes", &me, &me, true, Some((&a, "myshop")), 10);
        assert_eq!(rows[0].value, json!({"pin": "1234"}));
        let other = author_of(&b).unwrap();
        assert!(view(&t, &Table::new(), "notes", &other, &other, true, Some((&b, "myshop")), 10).is_empty());
    }
}
