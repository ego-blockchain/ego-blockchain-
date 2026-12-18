use crate::drs::{self, Ov};
use crate::ledger::{LedgerBlock, LedgerTx};
use crate::tbls::{self, Fr, G1};
use blst::min_pk::SecretKey;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const TX_BEACON: &str = "beacon_batch";
pub const BEACON_FROM_HEIGHT: u64 = crate::net::at(u64::MAX, 1_301);
const _: () = assert!(
    BEACON_FROM_HEIGHT == u64::MAX
        || (BEACON_FROM_HEIGHT >= drs::SHORT_EPOCH_FROM_HEIGHT && (BEACON_FROM_HEIGHT - drs::SHORT_EPOCH_FROM_HEIGHT) % drs::SHORT_EPOCH == 0)
);
#[cfg(not(feature = "livetest"))]
pub const TERM_EPOCHS: u64 = 256;
#[cfg(not(feature = "livetest"))]
pub const DEAL_EPOCHS: u64 = 64;
#[cfg(not(feature = "livetest"))]
pub const COMPLAIN_EPOCHS: u64 = 32;
#[cfg(not(feature = "livetest"))]
pub const JUSTIFY_EPOCHS: u64 = 32;
#[cfg(feature = "livetest")]
pub const TERM_EPOCHS: u64 = 16;
#[cfg(feature = "livetest")]
pub const DEAL_EPOCHS: u64 = 4;
#[cfg(feature = "livetest")]
pub const COMPLAIN_EPOCHS: u64 = 2;
#[cfg(feature = "livetest")]
pub const JUSTIFY_EPOCHS: u64 = 2;
pub const FINALIZE_OFFSET: u64 = DEAL_EPOCHS + COMPLAIN_EPOCHS + JUSTIFY_EPOCHS;
const _: () = assert!(FINALIZE_OFFSET < TERM_EPOCHS);
pub const MAX_SET: usize = 64;
pub const SET_LOOKBACK_EPOCHS: u64 = 4;
pub const SET_RETRY_EPOCHS: u64 = DEAL_EPOCHS / 2;
pub const MIN_SET: usize = drs::MIN_COMMITTEE;
pub const MAX_DEALS_PER_BLOCK: usize = 4;
pub const MAX_COMPLAINTS_PER_BLOCK: usize = 64;
pub const MAX_JUSTIFIES_PER_BLOCK: usize = 64;
const STATS_KEY: &[u8] = b"n2bc:stats";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub addr: String,
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deal {
    pub term: u64,
    pub dealer: u32,
    pub commits: Vec<String>,
    pub eph: String,
    pub shares: Vec<String>,
    pub sig: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Complaint {
    pub term: u64,
    pub dealer: u32,
    pub member: u32,
    pub sig: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Justify {
    pub term: u64,
    pub dealer: u32,
    pub member: u32,
    pub share: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpochSig {
    pub epoch: u64,
    pub sig: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Batch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sig: Option<EpochSig>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deals: Vec<Deal>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub complaints: Vec<Complaint>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub justifies: Vec<Justify>,
}

impl Batch {
    pub fn is_empty(&self) -> bool {
        self.sig.is_none() && self.deals.is_empty() && self.complaints.is_empty() && self.justifies.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupKey {
    pub term: u64,
    pub n: u32,
    pub need: u32,
    pub qual: Vec<u32>,
    pub commits: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stats {
    pub made: u64,
    pub missing: u64,
    pub last_epoch: u64,
    pub last_sig: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Deal,
    Complain,
    Justify,
    Wait,
}

pub trait Store {
    fn get(&self, key: &[u8]) -> Option<Vec<u8>>;
    fn put(&mut self, key: Vec<u8>, value: Vec<u8>);
}

impl Store for Ov<'_> {
    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        Ov::get(self, key)
    }
    fn put(&mut self, key: Vec<u8>, value: Vec<u8>) {
        Ov::put(self, key, value)
    }
}

pub struct Scratch<'a, 'b> {
    base: &'a Ov<'b>,
    map: BTreeMap<Vec<u8>, Vec<u8>>,
}

impl<'a, 'b> Scratch<'a, 'b> {
    pub fn new(base: &'a Ov<'b>) -> Self {
        Self { base, map: BTreeMap::new() }
    }
}

impl Store for Scratch<'_, '_> {
    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.map.get(key).cloned().or_else(|| self.base.get(key))
    }
    fn put(&mut self, key: Vec<u8>, value: Vec<u8>) {
        self.map.insert(key, value);
    }
}

pub fn active(height: u64) -> bool {
    height >= BEACON_FROM_HEIGHT
}

fn first_epoch() -> u64 {
    drs::epoch_of(BEACON_FROM_HEIGHT)
}

pub fn term_of(epoch: u64) -> Option<u64> {
    (BEACON_FROM_HEIGHT != u64::MAX && epoch >= first_epoch()).then(|| (epoch - first_epoch()) / TERM_EPOCHS)
}

fn offset_of(epoch: u64) -> u64 {
    (epoch - first_epoch()) % TERM_EPOCHS
}

pub fn term_start_epoch(term: u64) -> u64 {
    first_epoch() + term * TERM_EPOCHS
}

pub fn need(n: usize) -> usize {
    (2 * n / 3 + 1).min(n.saturating_sub(1)).max(1)
}

pub fn phase_at(height: u64) -> Option<(u64, Phase)> {
    if !active(height) {
        return None;
    }
    let epoch = drs::epoch_of(height);
    let term = term_of(epoch)?;
    let off = offset_of(epoch);
    let phase = if off < DEAL_EPOCHS {
        Phase::Deal
    } else if off < DEAL_EPOCHS + COMPLAIN_EPOCHS {
        Phase::Complain
    } else if off < FINALIZE_OFFSET {
        Phase::Justify
    } else {
        Phase::Wait
    };
    Some((term + 1, phase))
}

pub fn sign_from(epoch: u64) -> u64 {
    let start = drs::epoch_start(epoch);
    let end = drs::epoch_start(epoch + 1).saturating_sub(1);
    let freeze = (drs::period_of(end) * drs::EPOCH).saturating_sub(drs::WEIGHT_LEAD);
    start.max(freeze)
}

pub fn message(term: u64, epoch: u64) -> Vec<u8> {
    format!("ego/beacon/v1:{}:{term}:{epoch}", crate::net::CHAIN_ID).into_bytes()
}

pub fn seed_of(sig: &[u8]) -> String {
    hex::encode(blake3::derive_key("ego beacon seed v1", sig))
}

fn set_key(term: u64) -> Vec<u8> {
    format!("n2bc:set:{term:020}").into_bytes()
}

fn deal_key(term: u64, dealer: u32) -> Vec<u8> {
    format!("n2bc:deal:{term:020}:{dealer:03}").into_bytes()
}

fn complaints_key(term: u64) -> Vec<u8> {
    format!("n2bc:cpl:{term:020}").into_bytes()
}

fn justifies_key(term: u64) -> Vec<u8> {
    format!("n2bc:jst:{term:020}").into_bytes()
}

fn group_key(term: u64) -> Vec<u8> {
    format!("n2bc:key:{term:020}").into_bytes()
}

fn sig_key(epoch: u64) -> Vec<u8> {
    format!("n2bc:sig:{epoch:020}").into_bytes()
}

fn read<T: serde::de::DeserializeOwned + Default>(s: &dyn Store, key: &[u8]) -> T {
    s.get(key).and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default()
}

fn write<T: Serialize>(s: &mut dyn Store, key: Vec<u8>, value: &T) {
    if let Ok(v) = serde_json::to_vec(value) {
        s.put(key, v);
    }
}

pub fn load_set(s: &dyn Store, term: u64) -> Vec<Member> {
    read(s, &set_key(term))
}

pub fn load_deal(s: &dyn Store, term: u64, dealer: u32) -> Option<Deal> {
    s.get(&deal_key(term, dealer)).and_then(|v| serde_json::from_slice(&v).ok())
}

pub fn load_complaints(s: &dyn Store, term: u64) -> Vec<(u32, u32)> {
    read(s, &complaints_key(term))
}

pub fn load_justifies(s: &dyn Store, term: u64) -> Vec<(u32, u32, String)> {
    read(s, &justifies_key(term))
}

pub fn load_group(s: &dyn Store, term: u64) -> Option<GroupKey> {
    s.get(&group_key(term)).and_then(|v| serde_json::from_slice(&v).ok())
}

pub fn load_sig(s: &dyn Store, epoch: u64) -> Option<Vec<u8>> {
    s.get(&sig_key(epoch))
}

pub fn stats(s: &dyn Store) -> Stats {
    read(s, STATS_KEY)
}

fn chain_tag() -> String {
    crate::net::CHAIN_ID.to_string()
}

fn share_context(term: u64, dealer: u32, member: u32) -> Vec<u8> {
    format!("{}:{term}:{dealer}:{member}", chain_tag()).into_bytes()
}

fn deal_digest(d: &Deal) -> String {
    let mut h = blake3::Hasher::new();
    for part in d.commits.iter().chain(std::iter::once(&d.eph)).chain(d.shares.iter()) {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part.as_bytes());
    }
    h.update(&(d.commits.len() as u64).to_le_bytes());
    h.update(&(d.shares.len() as u64).to_le_bytes());
    h.finalize().to_hex().to_string()
}

pub fn deal_message(d: &Deal) -> Vec<u8> {
    format!("ego/beacon/deal/v1:{}:{}:{}:{}", chain_tag(), d.term, d.dealer, deal_digest(d)).into_bytes()
}

pub fn complaint_message(term: u64, dealer: u32, member: u32) -> Vec<u8> {
    format!("ego/beacon/complaint/v1:{}:{term}:{dealer}:{member}", chain_tag()).into_bytes()
}

fn parse_commits(d: &Deal) -> Option<Vec<G1>> {
    d.commits.iter().map(|c| G1::from_hex(c)).collect()
}

fn member_key(set: &[Member], idx: u32) -> Result<Vec<u8>, String> {
    let m = set.get((idx as usize).wrapping_sub(1)).ok_or_else(|| format!("beacon member {idx} is not in the set"))?;
    hex::decode(&m.key).map_err(|_| format!("beacon member {idx} has an unreadable key"))
}

pub fn check_deal(s: &dyn Store, height: u64, d: &Deal) -> Result<(), String> {
    if phase_at(height) != Some((d.term, Phase::Deal)) {
        return Err(format!("beacon deal for term {} is outside its window at block {height}", d.term));
    }
    let set = load_set(s, d.term);
    if set.is_empty() {
        return Err(format!("term {} has no beacon set", d.term));
    }
    let key = member_key(&set, d.dealer)?;
    if load_deal(s, d.term, d.dealer).is_some() {
        return Err(format!("member {} already dealt for term {}", d.dealer, d.term));
    }
    if d.commits.len() != need(set.len()) || d.shares.len() != set.len() {
        return Err(format!("beacon deal from member {} has the wrong size", d.dealer));
    }
    if parse_commits(d).is_none() || G1::from_hex(&d.eph).is_none() {
        return Err(format!("beacon deal from member {} carries a bad point", d.dealer));
    }
    if d.shares.iter().any(|x| hex::decode(x).map_or(true, |b| b.len() != 32)) {
        return Err(format!("beacon deal from member {} carries a bad share", d.dealer));
    }
    let sig = hex::decode(&d.sig).map_err(|_| "beacon deal signature is not hex".to_string())?;
    if !crate::bls_agg::verify_shared(&sig, &key, &deal_message(d)) {
        return Err(format!("beacon deal from member {} is not signed by it", d.dealer));
    }
    Ok(())
}

pub fn check_complaint(s: &dyn Store, height: u64, c: &Complaint) -> Result<(), String> {
    if phase_at(height) != Some((c.term, Phase::Complain)) {
        return Err(format!("beacon complaint for term {} is outside its window at block {height}", c.term));
    }
    let set = load_set(s, c.term);
    let key = member_key(&set, c.member)?;
    if c.member == c.dealer || load_deal(s, c.term, c.dealer).is_none() {
        return Err(format!("member {} cannot complain about member {}", c.member, c.dealer));
    }
    if load_complaints(s, c.term).contains(&(c.dealer, c.member)) {
        return Err(format!("member {} already complained about member {}", c.member, c.dealer));
    }
    let sig = hex::decode(&c.sig).map_err(|_| "beacon complaint signature is not hex".to_string())?;
    if !crate::bls_agg::verify_shared(&sig, &key, &complaint_message(c.term, c.dealer, c.member)) {
        return Err(format!("beacon complaint from member {} is not signed by it", c.member));
    }
    Ok(())
}

pub fn check_justify(s: &dyn Store, height: u64, j: &Justify) -> Result<(), String> {
    if phase_at(height) != Some((j.term, Phase::Justify)) {
        return Err(format!("beacon answer for term {} is outside its window at block {height}", j.term));
    }
    if !load_complaints(s, j.term).contains(&(j.dealer, j.member)) {
        return Err(format!("nobody complained about member {}'s share for member {}", j.dealer, j.member));
    }
    if load_justifies(s, j.term).iter().any(|(d, m, _)| *d == j.dealer && *m == j.member) {
        return Err(format!("member {} already answered member {}", j.dealer, j.member));
    }
    let deal = load_deal(s, j.term, j.dealer).ok_or("the answered deal is missing")?;
    let commits = parse_commits(&deal).ok_or("the answered deal carries a bad point")?;
    let share = hex::decode(&j.share).ok().and_then(|b| Fr::from_le32(&b)).ok_or("the revealed share is not a number")?;
    if !tbls::share_matches(&commits, j.member as u64, &share) {
        return Err(format!("member {}'s revealed share for member {} does not match its deal", j.dealer, j.member));
    }
    Ok(())
}

fn group_points(g: &GroupKey) -> Option<Vec<G1>> {
    use std::sync::Mutex;
    static CACHE: Mutex<Option<(Vec<String>, Vec<G1>)>> = Mutex::new(None);
    if let Some((k, pts)) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        if *k == g.commits {
            return Some(pts.clone());
        }
    }
    let pts: Vec<G1> = g.commits.iter().map(|c| G1::from_hex(c)).collect::<Option<_>>()?;
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some((g.commits.clone(), pts.clone()));
    Some(pts)
}

pub fn check_sig(s: &dyn Store, height: u64, e: &EpochSig) -> Result<Vec<u8>, String> {
    if !active(height) || drs::epoch_of(height) != e.epoch || height < sign_from(e.epoch) {
        return Err(format!("beacon value for epoch {} does not belong in block {height}", e.epoch));
    }
    let term = term_of(e.epoch).ok_or("no beacon term")?;
    let group = load_group(s, term).ok_or_else(|| format!("term {term} has no beacon key"))?;
    if load_sig(s, e.epoch).is_some() {
        return Err(format!("epoch {} already has its beacon value", e.epoch));
    }
    let sig = hex::decode(&e.sig).map_err(|_| "beacon value is not hex".to_string())?;
    let pk = group_points(&group).and_then(|p| p.first().copied()).ok_or("beacon key unreadable")?;
    if !tbls::verify(&sig, &pk, &message(term, e.epoch)) {
        return Err(format!("beacon value for epoch {} does not verify", e.epoch));
    }
    Ok(sig)
}

fn record_deal(s: &mut dyn Store, d: &Deal) {
    write(s, deal_key(d.term, d.dealer), d);
}

fn record_complaint(s: &mut dyn Store, c: &Complaint) {
    let mut all = load_complaints(s, c.term);
    all.push((c.dealer, c.member));
    write(s, complaints_key(c.term), &all);
}

fn record_justify(s: &mut dyn Store, j: &Justify) {
    let mut all = load_justifies(s, j.term);
    all.push((j.dealer, j.member, j.share.clone()));
    write(s, justifies_key(j.term), &all);
}

pub fn apply_batch(s: &mut dyn Store, height: u64, b: &Batch, strict: bool) -> Result<(), String> {
    if b.deals.len() > MAX_DEALS_PER_BLOCK || b.complaints.len() > MAX_COMPLAINTS_PER_BLOCK || b.justifies.len() > MAX_JUSTIFIES_PER_BLOCK {
        return Err(format!("beacon batch in block {height} is too large"));
    }
    let fail = |e: String| if strict { Err(e) } else { Ok(()) };
    if let Some(e) = &b.sig {
        match check_sig(s, height, e) {
            Ok(sig) => s.put(sig_key(e.epoch), sig),
            Err(err) => fail(err)?,
        }
    }
    for d in &b.deals {
        match check_deal(s, height, d) {
            Ok(()) => record_deal(s, d),
            Err(err) => fail(err)?,
        }
    }
    for c in &b.complaints {
        match check_complaint(s, height, c) {
            Ok(()) => record_complaint(s, c),
            Err(err) => fail(err)?,
        }
    }
    for j in &b.justifies {
        match check_justify(s, height, j) {
            Ok(()) => record_justify(s, j),
            Err(err) => fail(err)?,
        }
    }
    Ok(())
}

pub fn is_beacon(tx: &LedgerTx) -> bool {
    tx.tx_type == TX_BEACON
}

pub fn validate(ov: &Ov, block: &LedgerBlock, txs: &[LedgerTx]) -> Result<(), String> {
    let batches: Vec<&LedgerTx> = txs.iter().filter(|t| is_beacon(t)).collect();
    let Some(tx) = batches.first() else { return Ok(()) };
    if !active(block.height) {
        return Err(format!("beacon batch {} refused: the beacon is not on at block {}", tx.hash, block.height));
    }
    if batches.len() > 1 {
        return Err(format!("block {} carries more than one beacon batch", block.height));
    }
    if !drs::is_batch_tx(tx) || tx.hash != drs::batch_hash(TX_BEACON, block.height, &tx.call_args) {
        return Err(format!("beacon batch {} is not one the rules allow in block {}", tx.hash, block.height));
    }
    let batch: Batch = serde_json::from_str(&tx.call_args).map_err(|e| format!("beacon batch unreadable: {e}"))?;
    if batch.is_empty() {
        return Err(format!("block {} carries an empty beacon batch", block.height));
    }
    apply_batch(&mut Scratch::new(ov), block.height, &batch, true)
}

fn fix_set(ov: &mut Ov, target: u64, epoch: u64) {
    let mut addrs: BTreeSet<String> = BTreeSet::new();
    let mut keys: BTreeSet<String> = BTreeSet::new();
    let mut members: Vec<Member> = Vec::new();
    for e in (epoch.saturating_sub(SET_LOOKBACK_EPOCHS)..=epoch).rev() {
        let Some(rota) = drs::load_rota(ov, e) else { continue };
        let ready = drs::ready_set(ov, e);
        let tm = drs::tm_ready_set(ov, e);
        for (i, addr) in rota.members.iter().enumerate() {
            if members.len() >= MAX_SET {
                break;
            }
            if !drs::bit(&ready, i) && !drs::bit(&tm, i) {
                continue;
            }
            if !addrs.insert(addr.clone()) {
                continue;
            }
            let Some(rec) = drs::load_rec(ov, addr) else { continue };
            if G1::from_hex(&rec.pop_key).is_none() || !keys.insert(rec.pop_key.clone()) {
                continue;
            }
            members.push(Member { addr: addr.clone(), key: rec.pop_key });
        }
    }
    if members.len() >= MIN_SET {
        write(ov, set_key(target), &members);
    }
}

pub fn qualified(s: &dyn Store, term: u64) -> Option<GroupKey> {
    let set = load_set(s, term);
    if set.is_empty() {
        return None;
    }
    let n = set.len();
    let need = need(n);
    let complaints = load_complaints(s, term);
    let justifies = load_justifies(s, term);
    let mut qual: Vec<u32> = Vec::new();
    let mut agg: Vec<G1> = vec![G1::identity(); need];
    for j in 1..=n as u32 {
        let Some(deal) = load_deal(s, term, j) else { continue };
        let against: Vec<u32> = complaints.iter().filter(|(d, _)| *d == j).map(|(_, m)| *m).collect();
        if against.len() >= need || against.iter().any(|m| !justifies.iter().any(|(d, mm, _)| *d == j && mm == m)) {
            continue;
        }
        let Some(commits) = parse_commits(&deal).filter(|c| c.len() == need) else { continue };
        for (a, c) in agg.iter_mut().zip(commits.iter()) {
            *a = a.add(c);
        }
        qual.push(j);
    }
    if qual.len() < need || agg[0].is_identity() {
        return None;
    }
    Some(GroupKey { term, n: n as u32, need: need as u32, qual, commits: agg.iter().map(|p| p.to_hex()).collect() })
}

fn prune(ov: &mut Ov, term: u64) {
    let n = load_set(ov, term).len() as u32;
    for j in 1..=n {
        ov.del(deal_key(term, j));
    }
    ov.del(complaints_key(term));
    ov.del(justifies_key(term));
    ov.del(group_key(term));
    ov.del(set_key(term));
}

pub fn apply_block(ov: &mut Ov, block: &LedgerBlock, txs: &[&LedgerTx]) -> Option<String> {
    let h = block.height;
    if !active(h) {
        return None;
    }
    let epoch = drs::epoch_of(h);
    let term = term_of(epoch)?;
    if h == drs::epoch_start(epoch) {
        match offset_of(epoch) {
            0 => {
                fix_set(ov, term + 1, epoch);
                if term >= 1 {
                    prune(ov, term - 1);
                }
            }
            FINALIZE_OFFSET => {
                if let Some(g) = qualified(ov, term + 1) {
                    write(ov, group_key(term + 1), &g);
                }
            }
            off if off < SET_RETRY_EPOCHS && load_set(ov, term + 1).is_empty() => {
                fix_set(ov, term + 1, epoch);
            }
            _ => {}
        }
    }
    if let Some(tx) = txs.iter().find(|t| is_beacon(t) && drs::is_batch_tx(t)) {
        if let Ok(batch) = serde_json::from_str::<Batch>(&tx.call_args) {
            let _ = apply_batch(ov, h, &batch, false);
        }
    }
    if !drs::ends_epoch(h) {
        return None;
    }
    let sig = load_sig(ov, epoch);
    if sig.is_some() || load_group(ov, term).is_some() {
        let mut st = stats(ov);
        match &sig {
            Some(s) => {
                st.made += 1;
                st.last_epoch = epoch;
                st.last_sig = hex::encode(s);
            }
            None => st.missing += 1,
        }
        write(ov, STATS_KEY.to_vec(), &st);
    }
    ov.del(sig_key(epoch));
    sig.map(|s| seed_of(&s))
}

pub fn member_index(s: &dyn Store, term: u64, key_hex: &str) -> Option<u32> {
    load_set(s, term).iter().position(|m| m.key == key_hex).map(|i| i as u32 + 1)
}

fn poly_for(sk: &SecretKey, term: u64, need: usize) -> Vec<Fr> {
    let skb = sk.to_bytes();
    let chain = chain_tag();
    (0..need as u64)
        .map(|k| tbls::wide_from("ego beacon poly v1", &[&skb, chain.as_bytes(), &term.to_le_bytes(), &k.to_le_bytes()]))
        .collect()
}

pub fn build_deal(s: &dyn Store, term: u64, sk: &SecretKey) -> Option<Deal> {
    let set = load_set(s, term);
    let me = member_index(s, term, &hex::encode(crate::bls_agg::bls_pubkey(sk)))?;
    let f = poly_for(sk, term, need(set.len()));
    let eph_secret = tbls::wide_from("ego beacon eph v1", &[&sk.to_bytes(), chain_tag().as_bytes(), &term.to_le_bytes()]);
    let mut shares = Vec::with_capacity(set.len());
    for (i, m) in set.iter().enumerate() {
        let x = i as u32 + 1;
        let pk = G1::from_hex(&m.key)?;
        shares.push(hex::encode(tbls::seal_share(&tbls::eval(&f, x as u64), &eph_secret, &pk, &share_context(term, me, x))));
    }
    let mut d = Deal {
        term,
        dealer: me,
        commits: tbls::commit(&f).iter().map(|c| c.to_hex()).collect(),
        eph: G1::generator().mul(&eph_secret).to_hex(),
        shares,
        sig: String::new(),
    };
    d.sig = hex::encode(crate::bls_agg::sign_shared(sk, &deal_message(&d)));
    Some(d)
}

fn received_share(s: &dyn Store, term: u64, dealer: u32, me: u32, my_secret: &Fr) -> Option<Fr> {
    let deal = load_deal(s, term, dealer)?;
    let commits = parse_commits(&deal)?;
    let revealed = load_justifies(s, term).into_iter().find(|(d, m, _)| *d == dealer && *m == me).map(|(_, _, x)| x);
    let share = match revealed {
        Some(x) => Fr::from_le32(&hex::decode(x).ok()?)?,
        None => {
            let eph = G1::from_hex(&deal.eph)?;
            let sealed = hex::decode(deal.shares.get((me as usize).checked_sub(1)?)?).ok()?;
            tbls::open_share(&sealed, my_secret, &eph, &share_context(term, dealer, me))?
        }
    };
    tbls::share_matches(&commits, me as u64, &share).then_some(share)
}

pub fn my_share(s: &dyn Store, term: u64, sk: &SecretKey) -> Option<(u32, Fr)> {
    let group = load_group(s, term)?;
    let me = member_index(s, term, &hex::encode(crate::bls_agg::bls_pubkey(sk)))?;
    let secret = tbls::secret_of(sk)?;
    let mut total = Fr::zero();
    for j in &group.qual {
        total = total.add(&received_share(s, term, *j, me, &secret)?);
    }
    Some((me, total))
}

fn my_share_cached(s: &dyn Store, term: u64, sk: &SecretKey) -> Option<(u32, Fr)> {
    use std::sync::Mutex;
    static CACHE: Mutex<Option<(GroupKey, (u32, Fr))>> = Mutex::new(None);
    let group = load_group(s, term)?;
    if let Some((g, v)) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        if *g == group {
            return Some(*v);
        }
    }
    let v = my_share(s, term, sk)?;
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some((group, v));
    Some(v)
}

pub fn my_partial(s: &dyn Store, next: u64, sk: &SecretKey) -> Option<(u64, u32, u64, Vec<u8>)> {
    let (term, epoch) = wants_partial(s, next)?;
    let (me, share) = my_share_cached(s, term, sk)?;
    let sig = tbls::sign(&share, &message(term, epoch))?;
    Some((term, me, epoch, sig.to_vec()))
}

pub fn partial_acceptable(s: &dyn Store, next: u64, epoch: u64) -> bool {
    let now = drs::epoch_of(next);
    (epoch == now || epoch == now + 1)
        && term_of(epoch).map_or(false, |t| load_group(s, t).is_some())
        && load_sig(s, epoch).is_none()
}

pub fn deal_due(s: &dyn Store, term: u64, sk: &SecretKey) -> Option<Deal> {
    let me = member_index(s, term, &hex::encode(crate::bls_agg::bls_pubkey(sk)))?;
    if load_deal(s, term, me).is_some() {
        return None;
    }
    build_deal(s, term, sk)
}

pub fn complaints_due(s: &dyn Store, term: u64, sk: &SecretKey) -> Vec<Complaint> {
    let Some(me) = member_index(s, term, &hex::encode(crate::bls_agg::bls_pubkey(sk))) else { return Vec::new() };
    let Some(secret) = tbls::secret_of(sk) else { return Vec::new() };
    let made = load_complaints(s, term);
    let n = load_set(s, term).len() as u32;
    (1..=n)
        .filter(|j| *j != me && !made.contains(&(*j, me)) && load_deal(s, term, *j).is_some())
        .filter(|j| received_share(s, term, *j, me, &secret).is_none())
        .map(|j| Complaint { term, dealer: j, member: me, sig: hex::encode(crate::bls_agg::sign_shared(sk, &complaint_message(term, j, me))) })
        .collect()
}

pub fn answers_due(s: &dyn Store, term: u64, sk: &SecretKey) -> Vec<Justify> {
    let Some(me) = member_index(s, term, &hex::encode(crate::bls_agg::bls_pubkey(sk))) else { return Vec::new() };
    let Some(deal) = load_deal(s, term, me) else { return Vec::new() };
    let answered = load_justifies(s, term);
    let f = poly_for(sk, term, deal.commits.len());
    load_complaints(s, term)
        .into_iter()
        .filter(|(d, m)| *d == me && !answered.iter().any(|(ad, am, _)| ad == d && am == m))
        .map(|(_, m)| Justify { term, dealer: me, member: m, share: hex::encode(tbls::eval(&f, m as u64).to_le32()) })
        .collect()
}

pub fn verify_partial(s: &dyn Store, epoch: u64, member: u32, sig: &[u8]) -> bool {
    let Some(term) = term_of(epoch) else { return false };
    let Some(group) = load_group(s, term) else { return false };
    if member == 0 || member > group.n {
        return false;
    }
    let Some(points) = group_points(&group) else { return false };
    tbls::verify(sig, &tbls::commitment_at(&points, member as u64), &message(term, epoch))
}

pub fn wants_partial(s: &dyn Store, height: u64) -> Option<(u64, u64)> {
    let epoch = drs::epoch_of(height);
    let term = term_of(epoch)?;
    (active(height) && height >= sign_from(epoch) && load_group(s, term).is_some() && load_sig(s, epoch).is_none()).then_some((term, epoch))
}

pub fn combine_for(s: &dyn Store, height: u64, partials: &[(u32, Vec<u8>)]) -> Option<EpochSig> {
    let (term, epoch) = wants_partial(s, height)?;
    let group = load_group(s, term)?;
    let need = group.need as usize;
    let mut sorted: Vec<(u32, Vec<u8>)> = partials.to_vec();
    sorted.sort_by_key(|(m, _)| *m);
    sorted.dedup_by_key(|(m, _)| *m);
    if sorted.len() < need {
        return None;
    }
    let attempt = |parts: &[(u32, Vec<u8>)]| -> Option<EpochSig> {
        let xs: Vec<(u64, Vec<u8>)> = parts.iter().take(need).map(|(m, p)| (*m as u64, p.clone())).collect();
        let sig = tbls::combine(&xs)?;
        let e = EpochSig { epoch, sig: hex::encode(sig) };
        check_sig(s, height, &e).ok().map(|_| e)
    };
    attempt(&sorted).or_else(|| {
        let good: Vec<(u32, Vec<u8>)> = sorted.iter().filter(|(m, p)| verify_partial(s, epoch, *m, p)).cloned().collect();
        (good.len() >= need).then(|| attempt(&good)).flatten()
    })
}

pub fn build_batch(
    ov: &Ov,
    height: u64,
    partials: &[(u32, Vec<u8>)],
    deals: Vec<Deal>,
    complaints: Vec<Complaint>,
    justifies: Vec<Justify>,
) -> Option<Batch> {
    if !active(height) {
        return None;
    }
    let mut scratch = Scratch::new(ov);
    let mut batch = Batch::default();
    if let Some(e) = combine_for(&scratch, height, partials) {
        scratch.put(sig_key(e.epoch), hex::decode(&e.sig).unwrap_or_default());
        batch.sig = Some(e);
    }
    for d in deals {
        if batch.deals.len() >= MAX_DEALS_PER_BLOCK {
            break;
        }
        if check_deal(&scratch, height, &d).is_ok() {
            record_deal(&mut scratch, &d);
            batch.deals.push(d);
        }
    }
    for c in complaints {
        if batch.complaints.len() >= MAX_COMPLAINTS_PER_BLOCK {
            break;
        }
        if check_complaint(&scratch, height, &c).is_ok() {
            record_complaint(&mut scratch, &c);
            batch.complaints.push(c);
        }
    }
    for j in justifies {
        if batch.justifies.len() >= MAX_JUSTIFIES_PER_BLOCK {
            break;
        }
        if check_justify(&scratch, height, &j).is_ok() {
            record_justify(&mut scratch, &j);
            batch.justifies.push(j);
        }
    }
    (!batch.is_empty()).then_some(batch)
}

pub fn batch_tx(height: u64, now: i64, batch: &Batch) -> Option<LedgerTx> {
    serde_json::to_string(batch).ok().map(|args| drs::batch_tx(TX_BEACON, height, now, args))
}

#[cfg(test)]
pub fn seed_set_for_tests(ov: &mut Ov, term: u64, members: &[Member]) {
    write(ov, set_key(term), &members.to_vec());
}

#[cfg(all(test, feature = "mainnet"))]
mod tests {
    use super::*;

    struct Node {
        sk: SecretKey,
        addr: String,
    }

    fn nodes(n: usize) -> Vec<Node> {
        (0..n)
            .map(|i| {
                let mut ikm = [0u8; 32];
                rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut ikm);
                Node { sk: SecretKey::key_gen(&ikm, &[]).unwrap(), addr: format!("ego1member{i}") }
            })
            .collect()
    }

    fn members(ns: &[Node]) -> Vec<Member> {
        ns.iter().map(|n| Member { addr: n.addr.clone(), key: hex::encode(crate::bls_agg::bls_pubkey(&n.sk)) }).collect()
    }

    fn height_at(term: u64, offset: u64, in_epoch: u64) -> u64 {
        drs::epoch_start(term_start_epoch(term) + offset) + in_epoch
    }

    fn block(height: u64) -> LedgerBlock {
        LedgerBlock { height, ..LedgerBlock::default() }
    }

    fn run(ov: &mut Ov, height: u64, batch: Option<&Batch>) -> Option<String> {
        let tx = batch.and_then(|b| batch_tx(height, 0, b));
        let txs: Vec<&LedgerTx> = tx.iter().collect();
        if let Some(tx) = &tx {
            validate(ov, &block(height), std::slice::from_ref(tx)).expect("the beacon batch is valid");
        }
        apply_block(ov, &block(height), &txs)
    }

    fn deal_all(ov: &mut Ov, ns: &[Node], term: u64) {
        let h = height_at(term - 1, 1, 0);
        for chunk in ns.chunks(MAX_DEALS_PER_BLOCK).enumerate() {
            let deals: Vec<Deal> = chunk.1.iter().map(|n| build_deal(&*ov, term, &n.sk).unwrap()).collect();
            let b = build_batch(ov, h + chunk.0 as u64, &[], deals, vec![], vec![]).unwrap();
            run(ov, h + chunk.0 as u64, Some(&b));
        }
    }

    fn finalize(ov: &mut Ov, term: u64) {
        run(ov, height_at(term - 1, FINALIZE_OFFSET, 0), None);
    }

    fn partials(ov: &Ov, ns: &[Node], term: u64, epoch: u64) -> Vec<(u32, Vec<u8>)> {
        ns.iter()
            .filter_map(|n| my_share(ov, term, &n.sk))
            .map(|(i, s)| (i, tbls::sign(&s, &message(term, epoch)).unwrap().to_vec()))
            .collect()
    }

    #[test]
    fn seven_members_make_one_key_and_any_five_of_them_sign_the_epoch_value() {
        let ns = nodes(7);
        let mut ov = Ov::memory();
        seed_set_for_tests(&mut ov, 1, &members(&ns));
        deal_all(&mut ov, &ns, 1);
        finalize(&mut ov, 1);
        let g = load_group(&ov, 1).expect("a group key");
        assert_eq!((g.n, g.need, g.qual.len()), (7, 5, 7));
        let epoch = term_start_epoch(1) + 3;
        let h = sign_from(epoch);
        let all = partials(&ov, &ns, 1, epoch);
        assert_eq!(all.len(), 7);
        for p in &all {
            assert!(verify_partial(&ov, epoch, p.0, &p.1));
        }
        let a = combine_for(&ov, h, &all[..5]).unwrap();
        let b = combine_for(&ov, h, &all[2..]).unwrap();
        assert_eq!(a, b, "whichever five sign, the value is the same");
        assert!(combine_for(&ov, h, &all[..4]).is_none(), "four of seven cannot make it");
        let batch = build_batch(&ov, h, &all, vec![], vec![], vec![]).unwrap();
        run(&mut ov, h, Some(&batch));
        let end = drs::epoch_start(epoch + 1) - 1;
        let seed = run(&mut ov, end, None).expect("the epoch ends on the beacon seed");
        assert_eq!(seed, seed_of(&hex::decode(&a.sig).unwrap()));
        assert_eq!(stats(&ov).made, 1);
        assert!(load_sig(&ov, epoch).is_none());
        let next = term_start_epoch(1) + 4;
        assert_eq!(run(&mut ov, drs::epoch_start(next + 1) - 1, None), None, "an epoch nobody signed falls back");
        assert_eq!(stats(&ov).missing, 1);
    }

    #[test]
    fn three_members_make_the_key_and_the_value_with_one_of_them_away() {
        assert_eq!((need(3), need(4), need(7)), (2, 3, 5));
        let ns = nodes(3);
        let mut ov = Ov::memory();
        seed_set_for_tests(&mut ov, 1, &members(&ns));
        deal_all(&mut ov, &ns[..2], 1);
        finalize(&mut ov, 1);
        let g = load_group(&ov, 1).expect("two of three dealers make the key");
        assert_eq!((g.n, g.need, g.qual.len()), (3, 2, 2));
        let epoch = term_start_epoch(1) + 3;
        let h = sign_from(epoch);
        let two = partials(&ov, &ns[1..], 1, epoch);
        assert_eq!(two.len(), 2, "the member that did not deal still holds a share");
        assert!(combine_for(&ov, h, &two[..1]).is_none(), "one member alone cannot make the value");
        let value = combine_for(&ov, h, &two).expect("two of three make the value");
        let other = combine_for(&ov, h, &partials(&ov, &ns[..2], 1, epoch)).unwrap();
        assert_eq!(value, other, "whichever two sign, the value is the same");
    }

    #[test]
    fn a_dealer_who_cheats_and_does_not_answer_is_left_out() {
        let ns = nodes(7);
        let mut ov = Ov::memory();
        seed_set_for_tests(&mut ov, 1, &members(&ns));
        let h = height_at(0, 1, 0);
        let mut bad = build_deal(&ov, 1, &ns[0].sk).unwrap();
        bad.shares[1] = hex::encode([7u8; 32]);
        bad.sig = hex::encode(crate::bls_agg::sign_shared(&ns[0].sk, &deal_message(&bad)));
        let b = build_batch(&ov, h, &[], vec![bad], vec![], vec![]).unwrap();
        run(&mut ov, h, Some(&b));
        for (i, chunk) in ns[1..].chunks(MAX_DEALS_PER_BLOCK).enumerate() {
            let deals: Vec<Deal> = chunk.iter().map(|n| build_deal(&ov, 1, &n.sk).unwrap()).collect();
            let hh = h + 1 + i as u64;
            let b = build_batch(&ov, hh, &[], deals, vec![], vec![]).unwrap();
            run(&mut ov, hh, Some(&b));
        }
        let hc = height_at(0, DEAL_EPOCHS, 0);
        let due = complaints_due(&ov, 1, &ns[1].sk);
        assert_eq!(due.iter().map(|c| c.dealer).collect::<Vec<_>>(), vec![1]);
        assert!(complaints_due(&ov, 1, &ns[2].sk).is_empty());
        let b = build_batch(&ov, hc, &[], vec![], due, vec![]).unwrap();
        run(&mut ov, hc, Some(&b));
        finalize(&mut ov, 1);
        let g = load_group(&ov, 1).unwrap();
        assert_eq!(g.qual, vec![2, 3, 4, 5, 6, 7]);
        let epoch = term_start_epoch(1);
        let all = partials(&ov, &ns, 1, epoch);
        assert_eq!(all.len(), 7, "member 2 still gets a working share without dealer 1");
        assert!(combine_for(&ov, sign_from(epoch), &all).is_some());
    }

    #[test]
    fn a_false_complaint_is_answered_and_the_dealer_stays_in() {
        let ns = nodes(7);
        let mut ov = Ov::memory();
        seed_set_for_tests(&mut ov, 1, &members(&ns));
        deal_all(&mut ov, &ns, 1);
        let hc = height_at(0, DEAL_EPOCHS, 0);
        let lie = Complaint { term: 1, dealer: 3, member: 5, sig: hex::encode(crate::bls_agg::sign_shared(&ns[4].sk, &complaint_message(1, 3, 5))) };
        let b = build_batch(&ov, hc, &[], vec![], vec![lie], vec![]).unwrap();
        run(&mut ov, hc, Some(&b));
        let hj = height_at(0, DEAL_EPOCHS + COMPLAIN_EPOCHS, 0);
        let answers = answers_due(&ov, 1, &ns[2].sk);
        assert_eq!(answers.len(), 1);
        let mut forged = answers[0].clone();
        forged.share = hex::encode(Fr::from_u64(9).to_le32());
        assert!(check_justify(&ov, hj, &forged).is_err(), "a made-up share does not match the deal");
        let b = build_batch(&ov, hj, &[], vec![], vec![], answers).unwrap();
        run(&mut ov, hj, Some(&b));
        finalize(&mut ov, 1);
        assert_eq!(load_group(&ov, 1).unwrap().qual.len(), 7);
        assert_eq!(partials(&ov, &ns, 1, term_start_epoch(1)).len(), 7);
    }

    #[test]
    fn the_rules_refuse_items_outside_their_window_or_from_the_wrong_key() {
        let ns = nodes(7);
        let mut ov = Ov::memory();
        seed_set_for_tests(&mut ov, 1, &members(&ns));
        let d = build_deal(&ov, 1, &ns[0].sk).unwrap();
        assert!(check_deal(&ov, height_at(0, DEAL_EPOCHS, 0), &d).is_err(), "deals close after the deal window");
        assert!(check_deal(&ov, height_at(0, 0, 0), &d).is_ok());
        let mut stolen = d.clone();
        stolen.dealer = 2;
        assert!(check_deal(&ov, height_at(0, 0, 0), &stolen).is_err(), "a deal signed by member 1 cannot count for member 2");
        let mut shrunk = d.clone();
        shrunk.commits.pop();
        assert!(check_deal(&ov, height_at(0, 0, 0), &shrunk).is_err());
        let h = height_at(0, 0, 0);
        let b = Batch { deals: vec![d.clone(), d.clone()], ..Batch::default() };
        let tx = batch_tx(h, 0, &b).unwrap();
        assert!(validate(&ov, &block(h), &[tx]).is_err(), "the same deal twice in one block");
        let one = batch_tx(h, 0, &Batch { deals: vec![d], ..Batch::default() }).unwrap();
        assert!(validate(&ov, &block(h), &[one.clone(), one.clone()]).is_err(), "two beacon batches in one block");
        assert!(validate(&ov, &block(h), &[]).is_ok());
        let empty = batch_tx(h, 0, &Batch::default()).unwrap();
        assert!(validate(&ov, &block(h), &[empty]).is_err());
        assert!(validate(&ov, &block(BEACON_FROM_HEIGHT - 1), &[batch_tx(BEACON_FROM_HEIGHT - 1, 0, &Batch { deals: vec![], sig: Some(EpochSig { epoch: 0, sig: String::new() }), ..Batch::default() }).unwrap()]).is_err());
    }

    #[test]
    fn an_epoch_value_counts_only_in_its_own_epoch_once_the_weights_are_fixed() {
        let ns = nodes(7);
        let mut ov = Ov::memory();
        seed_set_for_tests(&mut ov, 1, &members(&ns));
        deal_all(&mut ov, &ns, 1);
        finalize(&mut ov, 1);
        let epoch = term_start_epoch(1) + 2;
        let all = partials(&ov, &ns, 1, epoch);
        let e = combine_for(&ov, sign_from(epoch), &all).unwrap();
        assert!(check_sig(&ov, sign_from(epoch), &e).is_ok());
        assert!(check_sig(&ov, drs::epoch_start(epoch + 1), &e).is_err(), "too late");
        if sign_from(epoch) > drs::epoch_start(epoch) {
            assert!(check_sig(&ov, sign_from(epoch) - 1, &e).is_err(), "too early");
        }
        let other = term_start_epoch(1) + 5;
        let wrong = EpochSig { epoch: other, sig: e.sig.clone() };
        assert!(check_sig(&ov, sign_from(other), &wrong).is_err(), "a value signed for another epoch");
        for epoch in term_start_epoch(1)..term_start_epoch(1) + 20 {
            let from = sign_from(epoch);
            assert!(from >= drs::epoch_start(epoch) && from < drs::epoch_start(epoch + 1));
            let end = drs::epoch_start(epoch + 1) - 1;
            assert!(from >= (drs::period_of(end) * drs::EPOCH).saturating_sub(drs::WEIGHT_LEAD), "signing starts once the draw's weights are fixed");
        }
    }

    #[test]
    fn a_term_with_too_few_dealers_has_no_key_and_old_terms_are_cleared() {
        let ns = nodes(7);
        let mut ov = Ov::memory();
        seed_set_for_tests(&mut ov, 1, &members(&ns));
        let h = height_at(0, 0, 0);
        let deals: Vec<Deal> = ns[..4].iter().map(|n| build_deal(&ov, 1, &n.sk).unwrap()).collect();
        let b = build_batch(&ov, h, &[], deals, vec![], vec![]).unwrap();
        run(&mut ov, h, Some(&b));
        finalize(&mut ov, 1);
        assert!(load_group(&ov, 1).is_none(), "four dealers are fewer than the five needed");
        run(&mut ov, height_at(2, 0, 0), None);
        assert!(load_set(&ov, 1).is_empty());
        assert!(load_deal(&ov, 1, 1).is_none());
    }

    fn seat_ready(ov: &mut Ov, ns: &[Node], epoch: u64, ready: &[usize]) {
        let addrs: Vec<String> = ns.iter().map(|n| n.addr.clone()).collect();
        for n in ns {
            drs::seed_pop_key_for_tests(ov, &n.addr, &hex::encode(crate::bls_agg::bls_pubkey(&n.sk)));
        }
        drs::seed_rota_for_tests(ov, epoch, &addrs, ready);
    }

    #[test]
    fn a_member_that_missed_the_ready_signal_of_the_term_start_still_joins_the_next_key() {
        let ns = nodes(MIN_SET + 1);
        let mut ov = Ov::memory();
        let e = term_start_epoch(1);
        let all: Vec<usize> = (0..ns.len()).collect();
        seat_ready(&mut ov, &ns, e - 2, &all);
        seat_ready(&mut ov, &ns, e, &all[1..]);
        run(&mut ov, drs::epoch_start(e), None);
        let set = load_set(&ov, 2);
        assert_eq!(set.len(), ns.len(), "the node ready two epochs earlier is kept");
        assert_eq!(set[0].addr, ns[1].addr, "the nodes ready now come first");
        assert_eq!(set.last().unwrap().addr, ns[0].addr);
        let later = term_start_epoch(2);
        seat_ready(&mut ov, &ns, later - SET_LOOKBACK_EPOCHS - 1, &all);
        seat_ready(&mut ov, &ns, later, &all[1..]);
        run(&mut ov, drs::epoch_start(later), None);
        let set = load_set(&ov, 3);
        assert_eq!(set.len(), ns.len() - 1);
        assert!(set.iter().all(|m| m.addr != ns[0].addr), "a node not ready within the look-back is left out");
    }

    #[test]
    fn a_term_start_with_too_few_ready_tries_again_in_the_next_epochs() {
        let ns = nodes(MIN_SET);
        let mut ov = Ov::memory();
        let e = term_start_epoch(1);
        let all: Vec<usize> = (0..ns.len()).collect();
        seat_ready(&mut ov, &ns, e, &all[1..]);
        run(&mut ov, drs::epoch_start(e), None);
        assert!(load_set(&ov, 2).is_empty(), "one short of the minimum at the term start");
        seat_ready(&mut ov, &ns, e + 1, &all);
        run(&mut ov, drs::epoch_start(e + 1), None);
        assert_eq!(load_set(&ov, 2).len(), ns.len(), "the next epoch fixes the set");
        let d = build_deal(&ov, 2, &ns[0].sk).unwrap();
        assert!(check_deal(&ov, drs::epoch_start(e + 1) + 1, &d).is_ok(), "deals are still open");
        let members_before = load_set(&ov, 2);
        seat_ready(&mut ov, &ns, e + 2, &all[2..]);
        run(&mut ov, drs::epoch_start(e + 2), None);
        assert_eq!(load_set(&ov, 2), members_before, "a fixed set is not redrawn");
    }
}
