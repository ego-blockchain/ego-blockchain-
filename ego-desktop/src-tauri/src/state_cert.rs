use crate::drs::Ov;
use crate::ledger::{LedgerBlock, LedgerTx};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const STATE_CERT_FROM_HEIGHT: u64 = crate::net::at(32_650, 750);
pub const CERT_DRAW_V2_FROM_HEIGHT: u64 = crate::net::at(32_815, STATE_CERT_FROM_HEIGHT);
pub const CERT_RETRY_BLOCKS: u64 = 300;
pub const CERT_FALLBACK_BLOCKS: u64 = 2_000;
pub const CERT_LAST_RESORT_BLOCKS: u64 = 30_000;
pub const CERT_COMMITTEE: usize = 128;
pub const CERT_PQ_FROM_HEIGHT: u64 = crate::net::at(u64::MAX, STATE_CERT_FROM_HEIGHT);

pub fn cert_pq_active(height: u64) -> bool {
    height >= CERT_PQ_FROM_HEIGHT
}

pub fn split_entry(entry: &str) -> (&str, Option<&str>) {
    match entry.split_once('.') {
        Some((bls, pin)) => (bls, Some(pin)),
        None => (entry, None),
    }
}

pub fn entry_for(pop_key: &str, pin: Option<[u8; 32]>) -> String {
    match pin {
        Some(p) => format!("{pop_key}.{}", hex::encode(p)),
        None => pop_key.to_string(),
    }
}

pub fn has_bls(entries: &[String], bls_hex: &str) -> bool {
    entries.iter().any(|e| split_entry(e).0 == bls_hex)
}

fn split_sig(sig: &str) -> (&str, Option<(&str, &str)>) {
    let mut parts = sig.splitn(3, '.');
    let bls = parts.next().unwrap_or_default();
    match (parts.next(), parts.next()) {
        (Some(pk), Some(s)) => (bls, Some((pk, s))),
        _ => (bls, None),
    }
}

pub fn hybrid_sig(bls_sig_hex: &str, dil_pk_hex: &str, dil_sig_hex: &str) -> String {
    format!("{bls_sig_hex}.{dil_pk_hex}.{dil_sig_hex}")
}

fn dil_ok(pin_hex: &str, pk_hex: &str, sig_hex: &str, msg: &[u8]) -> bool {
    let (Ok(pk), Ok(sig)) = (hex::decode(pk_hex), hex::decode(sig_hex)) else { return false };
    blake3::hash(&pk).to_hex().as_str() == pin_hex && ego_core::dilithium_verify(&pk, msg, &sig).unwrap_or(false)
}
pub const CHUNK_ENTRIES: usize = 4096;
pub const DAY_SECS: i64 = 86_400;
pub const TX_STATE_CERT: &str = "state_cert";
pub const TAG_BALANCE: u8 = 1;
pub const TAG_META: u8 = 2;
pub const TAG_CONTRACT: u8 = 3;
#[cfg(feature = "mainnet")]
pub const STATE_CERT_ANCHORS: &[(u64, &str)] = &[];
#[cfg(not(feature = "mainnet"))]
pub const STATE_CERT_ANCHORS: &[(u64, &str)] = &[
    (1, "cda691751e0b56e24ef1706b3af4e149c0a51f90c996d47b9fc4b85b7b2c200c"),
    (2, "cffc024048f1b24c2a3dcdb61f9cf763b38ef1f5c5d1548de3b550998ef50785"),
    (3, "40221698858e16745ba554397803beb32bab9e2f5c3e019b4c1933b10e50dbfa"),
    (11, "2994bb77df372e925d0f02b65639eadcd2f710f29dbe94aa3666b82015d28bd0"),
    (13, "4a6ae6eba482f8e752c81b3569b0bce02e3aa6860759e1dba94f8327eb2fa819"),
    (16, "118168372afc04a36fbf19148d6a4f1bb313d0f1b397f943ccb43f4ff61dbfc0"),
    (20, "cf99c3e41f70588cb9a9481dac2e3cd602f96c222020e705a8651e8334685cc7"),
    (23, "151431b1ab7c8118d054ab83cefe0b61e9ab24e9ab94ee1a27300b92ac5eb627"),
    (26, "a51b5848c3209f3ca7d8e5817ece7dcd3889ce23f6336af6db7571e7165f510f"),
    (52, "2d935280e859ff66c848a558d7aa07d691eb87e09a8b6fbd90e76b587cacffae"),
];
const KEY_DAY: &[u8] = b"sc:day";
const KEY_OPEN: &[u8] = b"sc:open";
const KEY_LAST: &[u8] = b"sc:last";

const STATE_META_KEYS: &[&[u8]] = &[b"bhf", b"randao_mix", b"latest_height"];
const STATE_META_PREFIXES: &[&[u8]] = &[
    b"n2",
    b"s2",
    b"s3",
    b"bhr:",
    b"ftotal:",
    b"sc:",
    b"shielded:",
    b"market:",
    b"nonce:",
    b"stake:",
    b"stakemeta:",
    b"val_active:",
    b"val_seated:",
    b"val_jailed:",
    b"val_dil:",
    b"val_bls:",
    b"bls_reg:",
    b"faucet_mark:",
    b"credits:",
    b"escrow_rel",
    b"sfile:",
    b"sproof:",
    b"price_rep:",
    b"storage_proven:",
    b"poc_proof:",
    b"dao:",
    b"vault:",
    b"hold:",
    b"pq:",
    b"rnd:",
];
const NOT_STATE: &[&[u8]] = &[b"n2migrated"];

pub fn is_state_meta(key: &[u8]) -> bool {
    !NOT_STATE.contains(&key) && (STATE_META_KEYS.contains(&key) || STATE_META_PREFIXES.iter().any(|p| key.starts_with(p)))
}

pub fn is_state_contract(key: &[u8]) -> bool {
    !key.starts_with(b"u:")
}

fn cert_key(index: u64) -> Vec<u8> {
    format!("sc:cert:{index:012}").into_bytes()
}

fn u64_of(v: &[u8]) -> u64 {
    v.get(..8).and_then(|b| b.try_into().ok()).map(u64::from_le_bytes).unwrap_or(0)
}

fn feed(h: &mut blake3::Hasher, tag: u8, key: &[u8], value: &[u8]) {
    h.update(&[tag]);
    h.update(&(key.len() as u32).to_le_bytes());
    h.update(key);
    h.update(&(value.len() as u32).to_le_bytes());
    h.update(value);
}

fn chunk_hasher() -> blake3::Hasher {
    let mut h = blake3::Hasher::new();
    h.update(b"ego/state/chunk/v1:");
    h
}

pub fn chunk_hash(entries: &[(u8, Vec<u8>, Vec<u8>)]) -> [u8; 32] {
    let mut h = chunk_hasher();
    for (tag, k, v) in entries {
        feed(&mut h, *tag, k, v);
    }
    *h.finalize().as_bytes()
}

fn node(l: &[u8; 32], r: &[u8; 32]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(b"ego/state/node/v1:");
    h.update(l);
    h.update(r);
    *h.finalize().as_bytes()
}

fn layer_up(nodes: &[[u8; 32]]) -> Vec<[u8; 32]> {
    nodes.chunks(2).map(|p| if p.len() == 2 { node(&p[0], &p[1]) } else { p[0] }).collect()
}

pub fn merkle_root(leaves: &[[u8; 32]]) -> [u8; 32] {
    if leaves.is_empty() {
        return [0u8; 32];
    }
    let mut layer = leaves.to_vec();
    while layer.len() > 1 {
        layer = layer_up(&layer);
    }
    layer[0]
}

pub fn merkle_path(leaves: &[[u8; 32]], index: usize) -> Vec<[u8; 32]> {
    let mut path = Vec::new();
    let mut layer = leaves.to_vec();
    let mut i = index;
    while layer.len() > 1 {
        if let Some(s) = layer.get(i ^ 1) {
            path.push(*s);
        }
        layer = layer_up(&layer);
        i /= 2;
    }
    path
}

pub fn merkle_verify(leaf: [u8; 32], index: u64, count: u64, path: &[[u8; 32]], root: &[u8; 32]) -> bool {
    if index >= count {
        return false;
    }
    let mut cur = leaf;
    let (mut i, mut n) = (index, count);
    let mut sibs = path.iter();
    while n > 1 {
        if (i ^ 1) < n {
            let Some(s) = sibs.next() else { return false };
            cur = if i & 1 == 0 { node(&cur, s) } else { node(s, &cur) };
        }
        i /= 2;
        n = (n + 1) / 2;
    }
    sibs.next().is_none() && &cur == root
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ChunkStart {
    pub tag: u8,
    pub key: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Digest {
    pub root: String,
    pub chunks: Vec<String>,
    pub starts: Vec<ChunkStart>,
}

impl Digest {
    pub fn chunk_hashes(&self) -> Vec<[u8; 32]> {
        self.chunks.iter().map(|c| hex32(c).unwrap_or([0u8; 32])).collect()
    }
}

pub fn hex32(s: &str) -> Option<[u8; 32]> {
    hex::decode(s).ok().and_then(|b| <[u8; 32]>::try_from(b.as_slice()).ok())
}

pub struct RootBuilder {
    hasher: blake3::Hasher,
    in_chunk: usize,
    chunks: Vec<[u8; 32]>,
    starts: Vec<ChunkStart>,
}

impl Default for RootBuilder {
    fn default() -> Self {
        Self { hasher: chunk_hasher(), in_chunk: 0, chunks: Vec::new(), starts: Vec::new() }
    }
}

impl RootBuilder {
    pub fn add(&mut self, tag: u8, key: &[u8], value: &[u8]) {
        if self.in_chunk == 0 {
            self.hasher = chunk_hasher();
            self.starts.push(ChunkStart { tag, key: hex::encode(key) });
        }
        feed(&mut self.hasher, tag, key, value);
        self.in_chunk += 1;
        if self.in_chunk == CHUNK_ENTRIES {
            self.chunks.push(*self.hasher.finalize().as_bytes());
            self.in_chunk = 0;
        }
    }

    pub fn finish(mut self) -> Digest {
        if self.in_chunk > 0 {
            self.chunks.push(*self.hasher.finalize().as_bytes());
        }
        Digest {
            root: hex::encode(merkle_root(&self.chunks)),
            chunks: self.chunks.iter().map(hex::encode).collect(),
            starts: self.starts,
        }
    }
}

pub fn chunk_ok(entries: &[(u8, Vec<u8>, Vec<u8>)], index: u64, count: u64, path: &[[u8; 32]], root: &[u8; 32]) -> bool {
    let full = index + 1 < count;
    let size_ok = if full { entries.len() == CHUNK_ENTRIES } else { !entries.is_empty() && entries.len() <= CHUNK_ENTRIES };
    size_ok && merkle_verify(chunk_hash(entries), index, count, path, root)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CertBody {
    pub index: u64,
    pub height: u64,
    pub block_hash: String,
    pub state_root: String,
    pub state_chunks: u64,
    pub contract_root: String,
    pub contract_chunks: u64,
    pub next: Vec<String>,
}

impl CertBody {
    pub fn message(&self) -> Vec<u8> {
        let mut m = b"ego/state-cert/v1:".to_vec();
        m.extend_from_slice(blake3::hash(&serde_json::to_vec(self).unwrap_or_default()).as_bytes());
        m
    }

    pub fn id(&self) -> [u8; 32] {
        *blake3::hash(&self.message()).as_bytes()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Backing {
    pub signers: Vec<u32>,
    pub sig: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dil: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StateCert {
    pub body: CertBody,
    #[serde(default)]
    pub signers: Vec<u32>,
    #[serde(default)]
    pub sig: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dil: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backing: Option<Backing>,
}

impl StateCert {
    pub fn hash(&self) -> String {
        blake3::hash(&serde_json::to_vec(self).unwrap_or_default()).to_hex().to_string()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OpenCheckpoint {
    pub index: u64,
    pub height: u64,
    pub block_hash: String,
    pub next: Vec<String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub first_height: u64,
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

pub fn quorum(n: usize) -> usize {
    n * 2 / 3 + 1
}

#[cfg(test)]
pub fn signers_for(prev: Option<&StateCert>, drawn: &[String]) -> Vec<String> {
    match prev {
        Some(c) if !c.body.next.is_empty() => c.body.next.clone(),
        _ => drawn.to_vec(),
    }
}

pub fn committee_vote_ok(msg: &[u8], signer: &str, sig: &str, keys: &[String]) -> bool {
    if !keys.iter().any(|k| k == signer) {
        return false;
    }
    let (bls_pk, pin) = split_entry(signer);
    let (bls_sig, dil) = split_sig(sig);
    let bls_ok = match (hex::decode(bls_pk), hex::decode(bls_sig)) {
        (Ok(pk), Ok(s)) => crate::bls_agg::verify_shared(&s, &pk, msg),
        _ => false,
    };
    bls_ok
        && match pin {
            None => dil.is_none(),
            Some(p) => dil.is_some_and(|(pk, s)| dil_ok(p, pk, s, msg)),
        }
}

pub fn committee_signatures_ok(signers: &[u32], sig: &str, dil: &[String], keys: &[String], msg: &[u8]) -> Result<(), &'static str> {
    let pks: Vec<Vec<u8>> = signers.iter().filter_map(|p| keys.get(*p as usize).and_then(|k| hex::decode(split_entry(k).0).ok())).collect();
    let agg = hex::decode(sig).map_err(|_| "signature is not hex")?;
    if pks.len() != signers.len() || !crate::bls_agg::verify_shared_aggregate(&agg, &pks, msg) {
        return Err("signature does not verify");
    }
    let pins: Vec<Option<&str>> = signers.iter().map(|p| split_entry(&keys[*p as usize]).1).collect();
    if pins.iter().all(Option::is_none) {
        return if dil.is_empty() { Ok(()) } else { Err("carries Dilithium signatures nobody asked for") };
    }
    if dil.len() != signers.len() {
        return Err("lacks a Dilithium signature for each signer");
    }
    for (pin, d) in pins.iter().zip(dil) {
        let ok = match pin {
            None => d.is_empty(),
            Some(p) => d.split_once('.').is_some_and(|(pk, s)| dil_ok(p, pk, s, msg)),
        };
        if !ok {
            return Err("Dilithium signature does not verify");
        }
    }
    Ok(())
}

pub fn committee_assemble(msg: &[u8], votes: &[(String, String)], keys: &[String]) -> Option<(Vec<u32>, String, Vec<String>)> {
    let mut picked: Vec<(u32, Vec<u8>, String)> = keys
        .iter()
        .enumerate()
        .filter_map(|(i, k)| {
            let (_, sig) = votes.iter().find(|(s, g)| s == k && committee_vote_ok(msg, s, g, keys))?;
            let (bls, dil) = split_sig(sig);
            Some((i as u32, hex::decode(bls).ok()?, dil.map(|(pk, s)| format!("{pk}.{s}")).unwrap_or_default()))
        })
        .collect();
    picked.sort_by_key(|(i, _, _)| *i);
    let sigs: Vec<Vec<u8>> = picked.iter().map(|(_, s, _)| s.clone()).collect();
    let agg = crate::bls_agg::aggregate_shared(&sigs)?;
    let dil: Vec<String> = if picked.iter().any(|(_, _, d)| !d.is_empty()) { picked.iter().map(|(_, _, d)| d.clone()).collect() } else { Vec::new() };
    Some((picked.iter().map(|(i, _, _)| *i).collect(), hex::encode(agg), dil))
}

pub fn vote_ok(body: &CertBody, signer: &str, sig: &str, keys: &[String]) -> bool {
    committee_vote_ok(&body.message(), signer, sig, keys)
}

pub fn verify_cert(cert: &StateCert, keys: &[String]) -> Result<(), String> {
    if keys.is_empty() {
        return Err(format!("certificate {} has no committee that may sign it", cert.body.index));
    }
    if cert.signers.windows(2).any(|w| w[0] >= w[1]) || cert.signers.iter().any(|p| *p as usize >= keys.len()) {
        return Err(format!("certificate {} lists its signers out of order or out of range", cert.body.index));
    }
    if cert.signers.len() < quorum(keys.len()) {
        return Err(format!("certificate {} has {} of the {} signatures it needs", cert.body.index, cert.signers.len(), quorum(keys.len())));
    }
    committee_signatures_ok(&cert.signers, &cert.sig, &cert.dil, keys, &cert.body.message())
        .map_err(|e| format!("certificate {} {e}", cert.body.index))
}

pub fn assemble(body: &CertBody, votes: &[(String, String)], keys: &[String]) -> Option<StateCert> {
    let (signers, sig, dil) = committee_assemble(&body.message(), votes, keys)?;
    let cert = StateCert { body: body.clone(), signers, sig, dil, backing: None };
    verify_cert(&cert, keys).ok().map(|_| cert)
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SigningRule {
    pub named: Vec<String>,
    pub own: Vec<String>,
    pub handover: bool,
}

impl SigningRule {
    pub fn signers(&self) -> Vec<String> {
        let mut seen = BTreeSet::new();
        self.named.iter().chain(&self.own).filter(|k| seen.insert(k.as_str())).cloned().collect()
    }

    pub fn votes_needed(&self) -> usize {
        [&self.named, &self.own].into_iter().filter(|k| !k.is_empty()).map(|k| quorum(k.len())).min().unwrap_or(usize::MAX)
    }
}

pub fn backers_needed(n: usize) -> usize {
    n / 3 + 1
}

fn backed_by(cert: &StateCert, named: &[String]) -> Result<(), String> {
    let index = cert.body.index;
    let Some(b) = &cert.backing else {
        return Err(format!("certificate {index} changed signers without the backing of the committee before it"));
    };
    if b.signers.windows(2).any(|w| w[0] >= w[1]) || b.signers.iter().any(|p| *p as usize >= named.len()) {
        return Err(format!("certificate {index} lists its backers out of order or out of range"));
    }
    if b.signers.len() < backers_needed(named.len()) {
        return Err(format!("certificate {index} has {} of the {} backers it needs", b.signers.len(), backers_needed(named.len())));
    }
    committee_signatures_ok(&b.signers, &b.sig, &b.dil, named, &cert.body.message()).map_err(|e| format!("the backing of certificate {index} {e}"))
}

fn genesis_backs(cert: &StateCert, own: &[String], genesis: &[String]) -> Result<(), String> {
    let found = cert
        .signers
        .iter()
        .filter_map(|p| own.get(*p as usize).and_then(|k| split_entry(k).1))
        .filter(|pin| genesis.iter().any(|g| g == pin))
        .count();
    if genesis.is_empty() || found < backers_needed(genesis.len()) {
        return Err(format!("certificate {} is signed by {found} of the {} starting nodes it needs", cert.body.index, backers_needed(genesis.len())));
    }
    Ok(())
}

pub fn certified_under(cert: &StateCert, rule: &SigningRule, genesis: &[String]) -> Result<(), String> {
    if !rule.named.is_empty() && cert.backing.is_none() {
        let by_named = verify_cert(cert, &rule.named);
        if by_named.is_ok() || rule.own.is_empty() {
            return by_named;
        }
    }
    verify_cert(cert, &rule.own)?;
    if rule.handover && !rule.named.is_empty() {
        return backed_by(cert, &rule.named);
    }
    if cert.backing.is_some() {
        return Err(format!("certificate {} carries a backing nobody asked for", cert.body.index));
    }
    if rule.handover {
        return genesis_backs(cert, &rule.own, genesis);
    }
    Ok(())
}

pub fn assemble_under(body: &CertBody, votes: &[(String, String)], rule: &SigningRule, genesis: &[String]) -> Option<StateCert> {
    if !rule.named.is_empty() {
        if let Some(cert) = assemble(body, votes, &rule.named) {
            return Some(cert);
        }
    }
    if rule.own.is_empty() {
        return None;
    }
    let mut cert = assemble(body, votes, &rule.own)?;
    if rule.handover && !rule.named.is_empty() {
        let msg = body.message();
        let backers: Vec<(String, String)> = rule
            .named
            .iter()
            .filter_map(|k| votes.iter().find(|(s, g)| s == k && committee_vote_ok(&msg, s, g, &rule.named)).cloned())
            .take(backers_needed(rule.named.len()))
            .collect();
        let (signers, sig, dil) = committee_assemble(&msg, &backers, &rule.named)?;
        cert.backing = Some(Backing { signers, sig, dil });
    }
    certified_under(&cert, rule, genesis).ok().map(|_| cert)
}

fn link_rule(prev_next: &[String], cert: &StateCert) -> SigningRule {
    if crate::net::is_mainnet() {
        SigningRule { named: prev_next.to_vec(), own: cert.body.next.clone(), handover: true }
    } else {
        SigningRule { named: prev_next.to_vec(), ..SigningRule::default() }
    }
}

pub fn is_anchor_hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn anchors_with(published: Option<(u64, String)>) -> Vec<(u64, String)> {
    let mut all: Vec<(u64, String)> = STATE_CERT_ANCHORS.iter().map(|(i, h)| (*i, h.to_string())).collect();
    all.extend(published.filter(|(i, h)| *i > 0 && is_anchor_hash(h)));
    all.sort();
    all.dedup();
    all
}

pub fn start_index(anchors: &[(u64, String)]) -> Option<u64> {
    anchors.last().map(|(i, _)| *i).or_else(|| crate::net::is_mainnet().then_some(1))
}

pub fn verify_chain(certs: &[StateCert], anchors: &[(u64, String)]) -> Result<Option<StateCert>, String> {
    let Some(first) = certs.first() else { return Ok(None) };
    let Some(start) = start_index(anchors) else {
        return Err("no official certificate is known yet; egoblockchain.com names one once the first is final".into());
    };
    let Some(at) = certs.iter().position(|c| c.body.index == start) else {
        return Err(if first.body.index > start {
            format!("the certificates offered start at {}, not at the official certificate {start}", first.body.index)
        } else {
            format!("the certificates offered stop before {start}, which is already official")
        });
    };
    let mut prev: Option<StateCert> = None;
    for cert in &certs[at..] {
        if anchors.iter().any(|(i, h)| *i == cert.body.index && *h != cert.hash()) {
            return Err(format!("certificate {} is not the official one", cert.body.index));
        }
        let official = anchors.iter().any(|(i, _)| *i == cert.body.index);
        if let Some(p) = &prev {
            if cert.body.index != p.body.index + 1 {
                return Err(format!("certificate {} follows {}", cert.body.index, p.body.index));
            }
            if cert.body.height <= p.body.height {
                return Err(format!("certificate {} does not move the chain forward", cert.body.index));
            }
            if !official {
                if p.body.next.is_empty() {
                    return Err(format!("certificate {} has no committee that may sign it", cert.body.index));
                }
                certified_under(cert, &link_rule(&p.body.next, cert), &[])?;
            }
        } else if !official {
            certified_under(cert, &link_rule(&[], cert), &crate::genesis::pins())?;
        }
        prev = Some(cert.clone());
    }
    if let Some((i, _)) = anchors.last() {
        if prev.as_ref().map_or(true, |p| p.body.index < *i) {
            return Err(format!("the certificates offered stop before {i}, which is already official"));
        }
    }
    Ok(prev)
}

pub fn load_open(ov: &Ov) -> Option<OpenCheckpoint> {
    ov.get(KEY_OPEN).and_then(|v| serde_json::from_slice(&v).ok())
}

pub fn load_cert(ov: &Ov, index: u64) -> Option<StateCert> {
    ov.get(&cert_key(index)).and_then(|v| serde_json::from_slice(&v).ok())
}

pub fn last_index(ov: &Ov) -> u64 {
    ov.get(KEY_LAST).map(|v| u64_of(&v)).unwrap_or(0)
}

pub fn rule_of(ov: &Ov, index: u64, height: u64) -> SigningRule {
    let prev = if index > 1 { load_cert(ov, index - 1) } else { None };
    let open = load_open(ov).filter(|o| o.index == index);
    let drawn = open.as_ref().map(|o| o.next.clone()).unwrap_or_default();
    let waited = |blocks: u64| open.as_ref().map_or(false, |o| o.first_height > 0 && height >= o.first_height.saturating_add(blocks));
    let named = prev.map(|c| c.body.next).unwrap_or_default();
    let mainnet = crate::net::is_mainnet();
    let last_resort = waited(CERT_LAST_RESORT_BLOCKS);
    if named.is_empty() {
        let handover = mainnet && index == 1 && !last_resort && !crate::genesis::pins().is_empty();
        return SigningRule { own: drawn, handover, ..SigningRule::default() };
    }
    if drawn.is_empty() || !waited(CERT_FALLBACK_BLOCKS) {
        return SigningRule { named, ..SigningRule::default() };
    }
    if mainnet {
        return SigningRule { named, own: drawn, handover: !last_resort };
    }
    SigningRule { own: drawn, ..SigningRule::default() }
}

pub fn signers_of(ov: &Ov, index: u64, height: u64) -> Vec<String> {
    rule_of(ov, index, height).signers()
}

pub fn draw_answering(ov: &Ov, height: u64) -> Vec<String> {
    let pq = cert_pq_active(height);
    let mut keys: Vec<String> = Vec::new();
    let mut seen = BTreeSet::new();
    for addr in crate::drs::draw_pool(ov, height) {
        if keys.len() >= CERT_COMMITTEE {
            break;
        }
        let Some(rec) = crate::drs::load_rec(ov, &addr) else { continue };
        if rec.pop_key.is_empty() || !seen.insert(rec.pop_key.clone()) {
            continue;
        }
        if pq {
            if let Some(pin) = crate::pq_chain::pinned(ov, &addr) {
                keys.push(entry_for(&rec.pop_key, Some(pin)));
            }
        } else {
            keys.push(rec.pop_key);
        }
    }
    keys
}

pub fn draw_next(ov: &Ov, period: u64, seed: &str) -> Vec<String> {
    let total = crate::drs::total_weight(ov, period);
    if total == 0 {
        return Vec::new();
    }
    let mut keys: Vec<String> = Vec::new();
    let mut seen_idx = BTreeSet::new();
    let mut seen_key = BTreeSet::new();
    for j in 0..(CERT_COMMITTEE * 8) as u64 {
        if keys.len() >= CERT_COMMITTEE {
            break;
        }
        let mut h = blake3::Hasher::new();
        h.update(b"ego/state-cert/draw/v1:");
        h.update(seed.as_bytes());
        h.update(&j.to_le_bytes());
        let r = (u128::from_le_bytes(h.finalize().as_bytes()[..16].try_into().unwrap()) % total as u128) as u64;
        let Some(idx) = crate::drs::sample(ov, period, r) else { continue };
        if !seen_idx.insert(idx) {
            continue;
        }
        let Some(rec) = crate::drs::addr_at(ov, idx).and_then(|a| crate::drs::load_rec(ov, &a)) else { continue };
        if !rec.pop_key.is_empty() && seen_key.insert(rec.pop_key.clone()) {
            keys.push(rec.pop_key);
        }
    }
    keys
}

pub fn is_cert_tx(tx: &LedgerTx) -> bool {
    tx.tx_type == TX_STATE_CERT
        && tx.from.is_empty()
        && tx.to == crate::chain_db::NODE_POOL_ADDR
        && tx.amount == 0
        && tx.signature == "coinbase"
}

pub fn validate(ov: &Ov, block: &LedgerBlock, txs: &[LedgerTx]) -> Result<(), String> {
    let certs: Vec<&LedgerTx> = txs.iter().filter(|t| t.tx_type == TX_STATE_CERT).collect();
    let Some(tx) = certs.first() else { return Ok(()) };
    if certs.len() > 1 {
        return Err(format!("block {} carries more than one state certificate", block.height));
    }
    if block.height < STATE_CERT_FROM_HEIGHT
        || !is_cert_tx(tx)
        || tx.hash != crate::drs::batch_hash(TX_STATE_CERT, block.height, &tx.call_args)
    {
        return Err(format!("state certificate {} is not one the rules allow in block {}", tx.hash, block.height));
    }
    let cert: StateCert = serde_json::from_str(&tx.call_args).map_err(|e| format!("state certificate is unreadable: {e}"))?;
    let open = load_open(ov).ok_or_else(|| format!("block {} certifies a checkpoint nobody is waiting on", block.height))?;
    let b = &cert.body;
    if b.index != open.index || b.height != open.height || b.block_hash != open.block_hash || b.next != open.next {
        return Err(format!("state certificate {} does not match the checkpoint at block {}", b.index, open.height));
    }
    certified_under(&cert, &rule_of(ov, open.index, block.height), &crate::genesis::pins())
}

pub fn apply_block(ov: &mut Ov, block: &LedgerBlock, txs: &[&LedgerTx], seed: &str) -> bool {
    if block.height < STATE_CERT_FROM_HEIGHT {
        return false;
    }
    if let Some(cert) = txs
        .iter()
        .find(|t| t.tx_type == TX_STATE_CERT)
        .and_then(|t| serde_json::from_str::<StateCert>(&t.call_args).ok())
    {
        let index = cert.body.index;
        ov.put(cert_key(index), serde_json::to_vec(&cert).unwrap_or_default());
        ov.put(KEY_LAST.to_vec(), index.to_le_bytes().to_vec());
        if load_open(ov).map_or(false, |o| o.index == index) {
            ov.del(KEY_OPEN.to_vec());
        }
    }
    let day = (block.timestamp.max(0) / DAY_SECS) as u64;
    let new_day = !ov.get(KEY_DAY).map_or(false, |v| day <= u64_of(&v));
    let v2 = block.height >= CERT_DRAW_V2_FROM_HEIGHT;
    let waiting = load_open(ov);
    let retry = v2
        && waiting.as_ref().map_or(false, |o| {
            block.height == CERT_DRAW_V2_FROM_HEIGHT || block.height >= o.height.saturating_add(CERT_RETRY_BLOCKS)
        });
    if !new_day && !retry {
        return false;
    }
    if new_day {
        ov.put(KEY_DAY.to_vec(), day.to_le_bytes().to_vec());
    }
    let last = last_index(ov);
    let mut next = if v2 { draw_answering(ov, block.height) } else { draw_next(ov, crate::drs::period_of(block.height), seed) };
    if next.is_empty() {
        next = load_cert(ov, last).map(|c| c.body.next).unwrap_or_default();
    }
    let first_height = if v2 {
        waiting
            .filter(|o| o.index == last + 1)
            .map(|o| if o.first_height > 0 { o.first_height } else { o.height })
            .unwrap_or(block.height)
    } else {
        0
    };
    let open = OpenCheckpoint { index: last + 1, height: block.height, block_hash: block.hash.clone(), next, first_height };
    ov.put(KEY_OPEN.to_vec(), serde_json::to_vec(&open).unwrap_or_default());
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(n: usize) -> Vec<(u8, Vec<u8>, Vec<u8>)> {
        (0..n).map(|i| (TAG_BALANCE, format!("k{i:08}").into_bytes(), (i as u64).to_le_bytes().to_vec())).collect()
    }

    #[cfg(not(feature = "mainnet"))]
    #[test]
    #[ignore]
    fn diag_saved_certificates() {
        let Ok(path) = std::env::var("EGO_CERTS_BIN") else { return };
        let data = std::fs::read(path).unwrap();
        let mut certs = std::collections::BTreeMap::new();
        let mut i = 0usize;
        while i < data.len() {
            i += 1;
            let kl = u32::from_le_bytes(data[i..i + 4].try_into().unwrap()) as usize;
            i += 4;
            let k = data[i..i + kl].to_vec();
            i += kl;
            let vl = u32::from_le_bytes(data[i..i + 4].try_into().unwrap()) as usize;
            i += 4;
            let v = data[i..i + vl].to_vec();
            i += vl;
            if let Some(rest) = k.strip_prefix(b"sc:cert:") {
                let idx: u64 = String::from_utf8_lossy(rest).parse().unwrap();
                certs.insert(idx, serde_json::from_slice::<StateCert>(&v).unwrap());
            }
        }
        for (i, h) in STATE_CERT_ANCHORS {
            println!("DIAG anchor {i} matches saved cert: {}", certs.get(i).map_or(false, |c| c.hash() == *h));
        }
        let all: Vec<StateCert> = certs.values().cloned().collect();
        println!("DIAG real chain with built-in anchors: {:?}", verify_chain(&all, &anchors_with(None)).map(|c| c.map(|c| c.body.index)));
        let from_top: Vec<StateCert> = certs.range(20..).map(|(_, c)| c.clone()).collect();
        println!("DIAG real chain from 20: {:?}", verify_chain(&from_top, &anchors_with(None)).map(|c| c.map(|c| c.body.index)));
        let old_way = vec![(1u64, STATE_CERT_ANCHORS[0].1.to_string()), (2, STATE_CERT_ANCHORS[1].1.to_string()), (3, STATE_CERT_ANCHORS[2].1.to_string())];
        println!("DIAG real chain with only 1-3: {:?}", verify_chain(&all, &old_way).map(|c| c.map(|c| c.body.index)));
        let newest_anchor = STATE_CERT_ANCHORS.last().map(|(i, _)| *i).unwrap_or(0);
        let mut fallbacks = Vec::new();
        for (i, c) in certs.range(newest_anchor + 1..) {
            let Some(p) = certs.get(&(i - 1)) else { continue };
            let by_prev = verify_cert(c, &p.body.next).is_ok();
            let by_own = verify_cert(c, &c.body.next).is_ok();
            println!("DIAG cert {i} height {} signers {} prev_next {} own_next {} by_prev {by_prev} by_own {by_own} hash {}", c.body.height, c.signers.len(), p.body.next.len(), c.body.next.len(), c.hash());
            if !by_prev {
                fallbacks.push((*i, c.hash()));
            }
        }
        for (i, h) in &fallbacks {
            println!("DIAG chain if only {i} is published: {:?}", verify_chain(&all, &anchors_with(Some((*i, h.clone())))).map(|c| c.map(|c| c.body.index)));
        }
    }

    #[test]
    fn every_chunk_of_the_state_proves_itself_against_the_root() {
        for n in [1usize, CHUNK_ENTRIES, CHUNK_ENTRIES + 1, CHUNK_ENTRIES * 5 + 7] {
            let all = entries(n);
            let mut b = RootBuilder::default();
            for (t, k, v) in &all {
                b.add(*t, k, v);
            }
            let d = b.finish();
            let root = hex32(&d.root).unwrap();
            let hashes = d.chunk_hashes();
            let count = hashes.len() as u64;
            assert_eq!(count as usize, (n + CHUNK_ENTRIES - 1) / CHUNK_ENTRIES);
            for (i, part) in all.chunks(CHUNK_ENTRIES).enumerate() {
                let path = merkle_path(&hashes, i);
                assert!(chunk_ok(part, i as u64, count, &path, &root), "chunk {i} of {count}");
                assert_eq!(d.starts[i].key, hex::encode(&part[0].1));
                let mut forged = part.to_vec();
                forged[0].2 = b"x".to_vec();
                assert!(!chunk_ok(&forged, i as u64, count, &path, &root), "an altered value is refused");
                if part.len() > 1 {
                    assert!(!chunk_ok(&part[1..], i as u64, count, &path, &root), "a chunk served short is refused");
                }
                if count > 1 {
                    let j = (i as u64 + 1) % count;
                    assert!(!chunk_ok(part, j, count, &path, &root), "a chunk cannot pose as another");
                }
            }
        }
    }

    fn body(index: u64, next: Vec<String>) -> CertBody {
        CertBody { index, height: 100 * index, block_hash: format!("{index:064x}"), state_root: "aa".repeat(32), state_chunks: 3, next, ..CertBody::default() }
    }

    fn bls(seed: u8) -> blst::min_pk::SecretKey {
        crate::bls_agg::derive_bls_key(&[seed; 32])
    }

    fn bls_votes(b: &CertBody, keys: &[blst::min_pk::SecretKey]) -> Vec<(String, String)> {
        keys.iter()
            .map(|k| (hex::encode(crate::bls_agg::bls_pubkey(k)), hex::encode(crate::bls_agg::sign_shared(k, &b.message()))))
            .collect()
    }

    fn keys(s: &[blst::min_pk::SecretKey]) -> Vec<String> {
        s.iter().map(|k| hex::encode(crate::bls_agg::bls_pubkey(k))).collect()
    }

    fn hybrid(seed: u8) -> (blst::min_pk::SecretKey, ego_core::KeyPair) {
        (bls(seed), ego_core::KeyPair::from_bytes(&[seed; 32]).unwrap())
    }

    fn hybrid_keys(s: &[(blst::min_pk::SecretKey, ego_core::KeyPair)]) -> Vec<String> {
        s.iter()
            .map(|(b, k)| entry_for(&hex::encode(crate::bls_agg::bls_pubkey(b)), Some(*blake3::hash(k.dilithium_public_key().as_bytes()).as_bytes())))
            .collect()
    }

    fn hybrid_votes(b: &CertBody, s: &[(blst::min_pk::SecretKey, ego_core::KeyPair)]) -> Vec<(String, String)> {
        let msg = b.message();
        s.iter()
            .zip(hybrid_keys(s))
            .map(|((bk, kp), entry)| {
                let sig = hybrid_sig(
                    &hex::encode(crate::bls_agg::sign_shared(bk, &msg)),
                    &hex::encode(kp.dilithium_public_key().as_bytes()),
                    &hex::encode(kp.sign_dilithium(&msg).signature_data),
                );
                (entry, sig)
            })
            .collect()
    }

    #[test]
    fn a_hybrid_committee_needs_both_signatures() {
        let c: Vec<_> = (40..46).map(hybrid).collect();
        let committee = hybrid_keys(&c);
        let b = body(5, committee.clone());
        let votes = hybrid_votes(&b, &c);
        assert!(votes.iter().all(|(e, s)| vote_ok(&b, e, s, &committee)));
        let cert = assemble(&b, &votes, &committee).unwrap();
        assert_eq!(cert.dil.len(), cert.signers.len());
        assert!(verify_cert(&cert, &committee).is_ok());

        let bls_only: Vec<(String, String)> = votes.iter().map(|(e, s)| (e.clone(), s.split('.').next().unwrap().to_string())).collect();
        assert!(!vote_ok(&b, &bls_only[0].0, &bls_only[0].1, &committee), "a BLS signature alone no longer counts");
        assert!(assemble(&b, &bls_only, &committee).is_none());

        let mut stripped = cert.clone();
        stripped.dil.clear();
        assert!(verify_cert(&stripped, &committee).is_err());
        let mut swapped = cert.clone();
        swapped.dil.swap(0, 1);
        assert!(verify_cert(&swapped, &committee).is_err());
        let other = body(6, committee.clone());
        let mut moved = cert.clone();
        moved.dil = assemble(&other, &hybrid_votes(&other, &c), &committee).unwrap().dil;
        assert!(verify_cert(&moved, &committee).is_err(), "Dilithium signatures from another certificate do not fit");
    }

    #[test]
    fn certificates_without_dilithium_keep_their_bytes_and_hash() {
        let c1: Vec<blst::min_pk::SecretKey> = (1..7).map(bls).collect();
        let b = body(1, keys(&c1));
        let cert = assemble(&b, &bls_votes(&b, &c1), &keys(&c1)).unwrap();
        assert!(cert.dil.is_empty());
        assert!(!serde_json::to_string(&cert).unwrap().contains("\"dil\""));
        let old = r#"{"body":{"index":1,"height":1,"block_hash":"","state_root":"","state_chunks":0,"contract_root":"","contract_chunks":0,"next":[]},"signers":[],"sig":""}"#;
        let parsed: StateCert = serde_json::from_str(old).unwrap();
        assert_eq!(serde_json::to_string(&parsed).unwrap(), old);
        assert_eq!(cert_pq_active(u64::MAX - 1), cfg!(feature = "mainnet"));
    }

    #[test]
    fn a_new_node_follows_the_certificates_from_the_official_one_to_today() {
        let c1: Vec<blst::min_pk::SecretKey> = (1..7).map(bls).collect();
        let c2: Vec<blst::min_pk::SecretKey> = (10..16).map(bls).collect();
        let c3: Vec<blst::min_pk::SecretKey> = (20..26).map(bls).collect();

        let b1 = body(1, keys(&c2));
        let first = signers_for(None, &keys(&c1));
        assert_eq!(first, keys(&c1), "the first certificate is signed by the committee drawn at its own checkpoint");
        assert!(assemble(&b1, &bls_votes(&b1, &c1[..4]), &first).is_none(), "four of six is not two thirds");
        let cert1 = assemble(&b1, &bls_votes(&b1, &c1[..5]), &first).unwrap();

        let b2 = body(2, keys(&c3));
        let committee2 = signers_for(Some(&cert1), &keys(&c1));
        assert_eq!(committee2, keys(&c2), "after that, each certificate names who signs the next");
        let cert2 = assemble(&b2, &bls_votes(&b2, &c2[..5]), &committee2).unwrap();
        assert!(assemble(&b2, &bls_votes(&b2, &c3), &committee2).is_none(), "the next committee cannot sign early");

        let b3 = body(3, keys(&c3));
        let cert3 = assemble(&b3, &bls_votes(&b3, &c3), &signers_for(Some(&cert2), &[])).unwrap();
        let chain = vec![cert1.clone(), cert2.clone(), cert3.clone()];
        let official = vec![(1, cert1.hash())];
        assert_eq!(verify_chain(&chain, &official).unwrap().unwrap().body.index, 3);

        assert!(verify_chain(&chain, &[]).is_err(), "with nothing official there is nothing to start from");
        assert!(verify_chain(&chain, &[(1, "00".repeat(32))]).is_err(), "a first certificate that is not the official one is refused");
        assert!(verify_chain(&[cert2.clone(), cert3.clone()], &official).is_err(), "the chain must start at the official certificate");

        let attacker: Vec<blst::min_pk::SecretKey> = (40..46).map(bls).collect();
        let mut fake_body = b1.clone();
        fake_body.state_root = "bb".repeat(32);
        fake_body.next = keys(&attacker);
        let fake1 = assemble(&fake_body, &bls_votes(&fake_body, &attacker), &keys(&attacker)).unwrap();
        let fake2 = assemble(&b2, &bls_votes(&b2, &attacker), &keys(&attacker)).unwrap();
        assert!(verify_chain(&[fake1, fake2], &official).is_err(), "a made-up chain that signs itself is refused");

        let mut forged = cert2.clone();
        forged.body.state_root = "bb".repeat(32);
        assert!(verify_chain(&[cert1.clone(), forged], &official).is_err(), "a changed state root breaks the signature");
        let resigned = assemble(&b2, &bls_votes(&b2, &c1), &keys(&c1)).unwrap();
        assert!(verify_chain(&[cert1.clone(), resigned], &official).is_err(), "an old committee cannot sign once it has handed over");

        let later = vec![(2, cert2.hash())];
        assert_eq!(verify_chain(&[cert2.clone(), cert3.clone()], &later).unwrap().unwrap().body.index, 3, "the website may name a newer certificate to start from");
        let both = vec![(1, cert1.hash()), (2, cert2.hash())];
        assert!(verify_chain(&chain, &both).is_ok());
        assert!(verify_chain(&[cert1.clone()], &both).is_err(), "a chain that stops before an official certificate is refused");
        let disagree = vec![(1, cert1.hash()), (2, cert3.hash())];
        assert!(verify_chain(&chain, &disagree).is_err(), "every official certificate on the way must match");
    }

    #[cfg(feature = "mainnet")]
    #[test]
    fn mainnet_names_no_testnet_certificate_and_starts_from_its_own_first_one() {
        assert!(anchors_with(None).is_empty());
        assert_eq!(start_index(&anchors_with(None)), Some(1));
        assert_eq!(start_index(&anchors_with(Some((9, "ab".repeat(32))))), Some(9), "the website may name a newer one");
    }

    #[test]
    fn a_first_certificate_counts_when_enough_starting_nodes_signed_it() {
        let c: Vec<_> = (100..105).map(hybrid).collect();
        let own = hybrid_keys(&c);
        let pin = |i: usize| split_entry(&own[i]).1.unwrap().to_string();
        let b = body(1, own.clone());
        let rule = SigningRule { own: own.clone(), handover: true, ..SigningRule::default() };
        let votes = hybrid_votes(&b, &c);
        let starting = vec![pin(0), pin(1), "cc".repeat(32)];
        let cert = assemble_under(&b, &votes, &rule, &starting).unwrap();
        assert!(cert.backing.is_none());
        assert!(certified_under(&cert, &rule, &starting).is_ok());
        assert!(assemble_under(&b, &votes[1..], &rule, &starting).is_none(), "one of three starting nodes is not enough");
        assert!(certified_under(&cert, &rule, &["cc".repeat(32), "dd".repeat(32), "ee".repeat(32)]).is_err(), "strangers cannot start a chain of their own");
        assert!(certified_under(&cert, &rule, &[]).is_err());
    }

    #[test]
    fn a_change_of_signers_needs_a_third_of_the_committee_before() {
        let before: Vec<_> = (110..116).map(hybrid).collect();
        let after: Vec<_> = (120..124).map(hybrid).collect();
        let named = hybrid_keys(&before);
        let own = hybrid_keys(&after);
        let b = body(7, own.clone());
        let rule = SigningRule { named: named.clone(), own: own.clone(), handover: true };
        assert_eq!(rule.signers().len(), 10);
        assert_eq!(rule.votes_needed(), 3);
        let mut votes = hybrid_votes(&b, &after);
        assert!(assemble_under(&b, &votes, &rule, &[]).is_none(), "the new committee alone cannot take over");
        votes.extend(hybrid_votes(&b, &before[..2]));
        assert!(assemble_under(&b, &votes, &rule, &[]).is_none(), "two of six is not more than a third");
        votes.extend(hybrid_votes(&b, &before[2..4]));
        let cert = assemble_under(&b, &votes, &rule, &[]).unwrap();
        assert_eq!(cert.backing.as_ref().unwrap().signers.len(), 3, "it carries no more backers than it needs");
        assert!(certified_under(&cert, &rule, &[]).is_ok());
        let round: StateCert = serde_json::from_str(&serde_json::to_string(&cert).unwrap()).unwrap();
        assert_eq!(round, cert);

        let mut bare = cert.clone();
        bare.backing = None;
        assert!(certified_under(&bare, &rule, &[]).is_err());
        let last_resort = SigningRule { handover: false, ..rule.clone() };
        assert!(certified_under(&bare, &last_resort, &[]).is_ok());
        assert!(certified_under(&cert, &last_resort, &[]).is_err());
        let mut fewer = cert.clone();
        fewer.backing.as_mut().unwrap().signers.pop();
        assert!(certified_under(&fewer, &rule, &[]).is_err());
        let other = body(8, own.clone());
        let mut moved = cert.clone();
        let mut other_votes = hybrid_votes(&other, &after);
        other_votes.extend(hybrid_votes(&other, &before[..3]));
        moved.backing = assemble_under(&other, &other_votes, &rule, &[]).unwrap().backing;
        assert!(certified_under(&moved, &rule, &[]).is_err(), "backing given to another certificate does not count");

        votes.extend(hybrid_votes(&b, &before[4..]));
        let by_named = assemble_under(&b, &votes, &rule, &[]).unwrap();
        assert!(by_named.backing.is_none(), "when the named committee is back it simply signs");
        assert!(certified_under(&by_named, &rule, &[]).is_ok());

        let c1 = StateCert { body: body(6, named), ..StateCert::default() };
        let joined = verify_chain(&[c1.clone(), cert.clone()], &[(6, c1.hash())]);
        assert_eq!(joined.is_ok(), crate::net::is_mainnet(), "on mainnet a new node checks the change by itself");
        assert!(verify_chain(&[c1.clone(), bare], &[(6, c1.hash())]).is_err());
    }

    #[cfg(not(feature = "mainnet"))]
    #[test]
    fn only_well_formed_published_certificates_are_used() {
        let h = "ab".repeat(32);
        let built_in = vec![
            (1u64, "cda691751e0b56e24ef1706b3af4e149c0a51f90c996d47b9fc4b85b7b2c200c".to_string()),
            (2u64, "cffc024048f1b24c2a3dcdb61f9cf763b38ef1f5c5d1548de3b550998ef50785".to_string()),
            (3u64, "40221698858e16745ba554397803beb32bab9e2f5c3e019b4c1933b10e50dbfa".to_string()),
            (11u64, "2994bb77df372e925d0f02b65639eadcd2f710f29dbe94aa3666b82015d28bd0".to_string()),
            (13u64, "4a6ae6eba482f8e752c81b3569b0bce02e3aa6860759e1dba94f8327eb2fa819".to_string()),
            (16u64, "118168372afc04a36fbf19148d6a4f1bb313d0f1b397f943ccb43f4ff61dbfc0".to_string()),
            (20u64, "cf99c3e41f70588cb9a9481dac2e3cd602f96c222020e705a8651e8334685cc7".to_string()),
            (23u64, "151431b1ab7c8118d054ab83cefe0b61e9ab24e9ab94ee1a27300b92ac5eb627".to_string()),
            (26u64, "a51b5848c3209f3ca7d8e5817ece7dcd3889ce23f6336af6db7571e7165f510f".to_string()),
            (52u64, "2d935280e859ff66c848a558d7aa07d691eb87e09a8b6fbd90e76b587cacffae".to_string()),
        ];
        assert_eq!(anchors_with(None), built_in, "this release names checkpoints 1, 2, 3 and the fallback checkpoints 11, 13, 16, 20, 23, 26 and 52 itself");
        let mut with_four = built_in.clone();
        with_four.push((4, h.clone()));
        with_four.sort();
        assert_eq!(anchors_with(Some((4, h.clone()))), with_four);
        assert_eq!(start_index(&anchors_with(Some((4, h.clone())))), Some(52), "a new node starts from the newest official checkpoint");
        assert_eq!(start_index(&anchors_with(Some((53, h.clone())))), Some(53), "the website can name a newer one");
        assert_eq!(anchors_with(Some((1, "cda691751e0b56e24ef1706b3af4e149c0a51f90c996d47b9fc4b85b7b2c200c".into()))), built_in, "the website naming the same one adds nothing");
        assert_eq!(anchors_with(Some((0, h.clone()))), built_in);
        assert_eq!(anchors_with(Some((4, "AB".repeat(32)))), built_in);
        assert_eq!(anchors_with(Some((4, "ab".repeat(31)))), built_in);
        assert!(STATE_CERT_ANCHORS.iter().all(|(_, h)| is_anchor_hash(h)));
    }

    #[test]
    fn a_block_may_carry_only_the_certificate_the_open_checkpoint_asked_for() {
        crate::genesis::leave_out_founders_for_tests();
        let c1: Vec<blst::min_pk::SecretKey> = (1..5).map(bls).collect();
        let from = STATE_CERT_FROM_HEIGHT;
        let blk = |h: u64, ts: i64| LedgerBlock { height: h, timestamp: ts, hash: format!("{h:064x}"), ..LedgerBlock::default() };
        let mut ov = Ov::memory();
        apply_block(&mut ov, &blk(from, 10), &[], "s");
        let mut open = load_open(&ov).unwrap();
        open.next = keys(&c1);
        ov.put(KEY_OPEN.to_vec(), serde_json::to_vec(&open).unwrap());
        ov.commit_memory();
        assert_eq!(signers_of(&ov, 1, from + 1), keys(&c1));
        let body = CertBody { index: 1, height: open.height, block_hash: open.block_hash.clone(), state_root: "aa".repeat(32), state_chunks: 2, next: open.next.clone(), ..CertBody::default() };
        let signed = |b: &CertBody| assemble(b, &bls_votes(b, &c1), &keys(&c1)).unwrap();
        let tx_of = |c: &StateCert, h: u64| crate::drs::batch_tx(TX_STATE_CERT, h, 20, serde_json::to_string(c).unwrap());
        let cert = signed(&body);
        let next = blk(from + 1, 20);
        assert!(validate(&ov, &next, &[tx_of(&cert, from + 1)]).is_ok());
        let mut moved = body.clone();
        moved.height += 1;
        assert!(validate(&ov, &next, &[tx_of(&signed(&moved), from + 1)]).is_err(), "a certificate for another block is refused");
        let mut later = body.clone();
        later.index = 2;
        assert!(validate(&ov, &next, &[tx_of(&signed(&later), from + 1)]).is_err(), "a certificate out of turn is refused");
        assert!(validate(&ov, &next, &[tx_of(&cert, from + 1), tx_of(&cert, from + 1)]).is_err());
        let mut tampered = tx_of(&cert, from + 1);
        tampered.hash = "0x00".into();
        assert!(validate(&ov, &next, &[tampered]).is_err());
        assert!(assemble(&body, &bls_votes(&body, &c1[..2]), &keys(&c1)).is_none(), "two of four is not enough");
        let outsiders: Vec<blst::min_pk::SecretKey> = (30..34).map(bls).collect();
        let by_outsiders = assemble(&body, &bls_votes(&body, &outsiders), &keys(&outsiders)).unwrap();
        assert!(validate(&ov, &next, &[tx_of(&by_outsiders, from + 1)]).is_err(), "only the drawn committee can sign");
        let mut forged = cert.clone();
        forged.signers.truncate(2);
        assert!(validate(&ov, &next, &[tx_of(&forged, from + 1)]).is_err(), "too few signatures is refused");
        let early = blk(from - 1, 5);
        assert!(validate(&Ov::memory(), &early, &[tx_of(&cert, from - 1)]).is_err(), "no certificates before the rules start");
        let ctx = tx_of(&cert, from + 1);
        apply_block(&mut ov, &next, &[&ctx], "s");
        ov.commit_memory();
        assert!(validate(&ov, &blk(from + 2, 30), &[tx_of(&cert, from + 2)]).is_err(), "a certificate lands once");
        apply_block(&mut ov, &blk(from + 3, DAY_SECS + 40), &[], "s");
        ov.commit_memory();
        let reopened = load_open(&ov).unwrap();
        assert_eq!((reopened.index, reopened.next.clone()), (2, keys(&c1)), "with nobody to draw, the last committee carries on");
        assert_eq!(signers_of(&ov, 2, from + 4), keys(&c1));
    }

    fn answering_network(ov: &mut Ov, height: u64, ready: &[usize]) -> Vec<String> {
        let epoch = crate::drs::epoch_of(height);
        let members: Vec<String> = (0..6).map(|i| format!("egot1cert{i}")).collect();
        crate::drs::seed_rota_for_tests(ov, epoch, &members, ready);
        let mut pops = Vec::new();
        for (i, m) in members.iter().enumerate() {
            let pop = hex::encode(crate::bls_agg::bls_pubkey(&bls(60 + i as u8)));
            crate::drs::seed_pop_key_for_tests(ov, m, &pop);
            pops.push(pop);
        }
        ov.commit_memory();
        ready.iter().map(|i| pops[*i].clone()).collect()
    }

    #[cfg(not(feature = "mainnet"))]
    #[test]
    fn an_unsigned_checkpoint_is_redrawn_from_the_nodes_that_answer() {
        let blk = |h: u64, ts: i64| LedgerBlock { height: h, timestamp: ts, hash: format!("{h:064x}"), ..LedgerBlock::default() };
        let mut ov = Ov::memory();
        let before = CERT_DRAW_V2_FROM_HEIGHT - 50;
        apply_block(&mut ov, &blk(before, 10), &[], "s");
        ov.commit_memory();
        let old = load_open(&ov).unwrap();
        assert_eq!(old.first_height, 0, "before the new rules a checkpoint is written exactly as before");
        assert!(!serde_json::to_string(&old).unwrap().contains("first_height"));

        let answering = answering_network(&mut ov, CERT_DRAW_V2_FROM_HEIGHT, &[1, 2, 4]);
        assert!(!apply_block(&mut ov, &blk(CERT_DRAW_V2_FROM_HEIGHT - 1, 20), &[], "s"), "same day, still the old rules: nothing moves");
        assert!(apply_block(&mut ov, &blk(CERT_DRAW_V2_FROM_HEIGHT, 30), &[], "s"), "the new rules redraw a waiting checkpoint at once");
        ov.commit_memory();
        let redrawn = load_open(&ov).unwrap();
        assert_eq!((redrawn.index, redrawn.height), (1, CERT_DRAW_V2_FROM_HEIGHT));
        assert_eq!(redrawn.next, answering, "only nodes that are ready and answering are asked to sign");
        assert_eq!(redrawn.first_height, before, "the checkpoint remembers when it first opened");
        assert_eq!(signers_of(&ov, 1, CERT_DRAW_V2_FROM_HEIGHT + 1), answering);

        assert!(!apply_block(&mut ov, &blk(CERT_DRAW_V2_FROM_HEIGHT + CERT_RETRY_BLOCKS - 1, 40), &[], "s"));
        assert!(apply_block(&mut ov, &blk(CERT_DRAW_V2_FROM_HEIGHT + CERT_RETRY_BLOCKS, 50), &[], "s"), "still unsigned after the retry interval: draw again");
        ov.commit_memory();
        assert_eq!(load_open(&ov).unwrap().first_height, before);
    }

    #[cfg(feature = "mainnet")]
    #[test]
    fn the_first_mainnet_checkpoint_is_signed_by_both_keys_of_the_nodes_that_answer() {
        crate::genesis::leave_out_founders_for_tests();
        let blk = |h: u64, ts: i64| LedgerBlock { height: h, timestamp: ts, hash: format!("{h:064x}"), ..LedgerBlock::default() };
        let mut ov = Ov::memory();
        let answering = answering_network(&mut ov, STATE_CERT_FROM_HEIGHT, &[0, 2, 3, 5]);
        let mut pins = Vec::new();
        for i in [0usize, 2, 3, 5] {
            let pin = *blake3::hash(&[i as u8; 8]).as_bytes();
            ov.put(format!("pq:egot1cert{i}").into_bytes(), pin.to_vec());
            pins.push(pin);
        }
        ov.commit_memory();
        assert!(!apply_block(&mut ov, &blk(STATE_CERT_FROM_HEIGHT - 1, 10), &[], "s"));
        assert!(apply_block(&mut ov, &blk(STATE_CERT_FROM_HEIGHT, 10), &[], "s"));
        ov.commit_memory();
        let open = load_open(&ov).unwrap();
        assert_eq!(open.index, 1);
        let expected: Vec<String> = answering.iter().zip(&pins).map(|(k, p)| entry_for(k, Some(*p))).collect();
        assert_eq!(open.next, expected, "every member of the first committee is named with its Dilithium pin");
        assert_eq!(signers_of(&ov, 1, STATE_CERT_FROM_HEIGHT + 1), expected);
    }

    #[test]
    fn a_checkpoint_whose_signers_are_gone_can_be_signed_by_its_own_draw_after_a_long_wait() {
        let mut ov = Ov::memory();
        let gone: Vec<blst::min_pk::SecretKey> = (70..74).map(bls).collect();
        let cert1 = StateCert { body: body(1, keys(&gone)), ..StateCert::default() };
        ov.put(cert_key(1), serde_json::to_vec(&cert1).unwrap());
        ov.put(KEY_LAST.to_vec(), 1u64.to_le_bytes().to_vec());
        let here: Vec<blst::min_pk::SecretKey> = (80..84).map(bls).collect();
        let first = CERT_DRAW_V2_FROM_HEIGHT + 10;
        let open = OpenCheckpoint { index: 2, height: first + 600, block_hash: "ab".repeat(32), next: keys(&here), first_height: first };
        ov.put(KEY_OPEN.to_vec(), serde_json::to_vec(&open).unwrap());
        ov.commit_memory();
        assert_eq!(signers_of(&ov, 2, first + CERT_FALLBACK_BLOCKS - 1), keys(&gone), "until the wait is over the named committee must sign");
        let after = rule_of(&ov, 2, first + CERT_FALLBACK_BLOCKS);
        assert_eq!(after.own, keys(&here), "after it, the checkpoint's own draw may");
        assert_eq!((after.named.clone(), after.handover), if crate::net::is_mainnet() { (keys(&gone), true) } else { (Vec::new(), false) });
        let last = rule_of(&ov, 2, first + CERT_LAST_RESORT_BLOCKS);
        assert_eq!((last.own, last.handover), (keys(&here), false));
    }

    #[test]
    fn a_new_node_trusts_an_official_certificate_even_when_its_signers_changed() {
        let c1: Vec<blst::min_pk::SecretKey> = (1..5).map(bls).collect();
        let c2: Vec<blst::min_pk::SecretKey> = (10..14).map(bls).collect();
        let fresh: Vec<blst::min_pk::SecretKey> = (20..24).map(bls).collect();
        let b1 = body(1, keys(&c2));
        let cert1 = assemble(&b1, &bls_votes(&b1, &c1), &keys(&c1)).unwrap();
        let b2 = body(2, keys(&fresh));
        let by_own_draw = assemble(&b2, &bls_votes(&b2, &fresh), &keys(&fresh)).unwrap();
        assert!(verify_chain(&[cert1.clone(), by_own_draw.clone()], &[(1, cert1.hash())]).is_err(), "without the website naming it, a certificate signed by others is refused");
        let both = vec![(1, cert1.hash()), (2, by_own_draw.hash())];
        assert_eq!(verify_chain(&[cert1, by_own_draw], &both).unwrap().unwrap().body.index, 2, "once it is official it is taken on the website's word");
    }

    #[test]
    fn a_new_node_checks_from_the_newest_official_certificate_so_older_handovers_do_not_matter() {
        let c1: Vec<blst::min_pk::SecretKey> = (1..5).map(bls).collect();
        let c2: Vec<blst::min_pk::SecretKey> = (10..14).map(bls).collect();
        let c3: Vec<blst::min_pk::SecretKey> = (20..24).map(bls).collect();
        let c4: Vec<blst::min_pk::SecretKey> = (30..34).map(bls).collect();
        let c5: Vec<blst::min_pk::SecretKey> = (40..44).map(bls).collect();
        let b1 = body(1, keys(&c2));
        let cert1 = assemble(&b1, &bls_votes(&b1, &c1), &keys(&c1)).unwrap();
        let b2 = body(2, keys(&c3));
        let fallback2 = assemble(&b2, &bls_votes(&b2, &c3), &keys(&c3)).unwrap();
        let b3 = body(3, keys(&c4));
        let cert3 = assemble(&b3, &bls_votes(&b3, &c3), &keys(&c3)).unwrap();
        let b4 = body(4, keys(&c5));
        let fallback4 = assemble(&b4, &bls_votes(&b4, &c5), &keys(&c5)).unwrap();
        let b5 = body(5, keys(&c1));
        let cert5 = assemble(&b5, &bls_votes(&b5, &c5), &keys(&c5)).unwrap();
        let chain = vec![cert1.clone(), fallback2.clone(), cert3.clone(), fallback4.clone(), cert5.clone()];

        let only_first_and_second = vec![(1, cert1.hash()), (2, fallback2.hash())];
        assert!(verify_chain(&chain, &only_first_and_second).is_err(), "a later handover nobody named is still refused");
        let named = vec![(1, cert1.hash()), (2, fallback2.hash()), (4, fallback4.hash())];
        assert_eq!(verify_chain(&chain, &named).unwrap().unwrap().body.index, 5, "from the newest official one the rest follows");
        assert_eq!(verify_chain(&chain[3..], &named).unwrap().unwrap().body.index, 5, "a node only needs the certificates from the newest official one on");
        assert!(verify_chain(&chain[..3], &named).is_err(), "certificates that stop before the newest official one are refused");
        assert!(verify_chain(&chain[4..], &named).is_err(), "certificates that start after it are refused");
        let mut forged = cert5.clone();
        forged.body.state_root = "bb".repeat(32);
        assert!(verify_chain(&[fallback4, forged], &named).is_err(), "after the official one every signature is checked again");
    }

    #[test]
    fn only_shared_chain_state_is_fingerprinted() {
        for k in [&b"nonce:egot1x"[..], b"n2rec:egot1x", b"shielded:state", b"market:o:1", b"latest_height", b"sc:open", b"bhf", b"escrow_relc:d:a"] {
            assert!(is_state_meta(k), "{}", String::from_utf8_lossy(k));
        }
        for k in [&b"n2migrated"[..], b"pvotes:1", b"faucet_drops:egot1x", b"proof:a:b:1", b"finalized_height", b"tx_count", b"hu:0001", b"hpr:1", b"validator_ed25519:x", b"contract_exec_height", b"pin_lockout"] {
            assert!(!is_state_meta(k), "{}", String::from_utf8_lossy(k));
        }
    }

    #[test]
    fn a_new_day_opens_a_checkpoint_and_a_late_one_moves_it() {
        let mut ov = Ov::memory();
        let blk = |h: u64, ts: i64| LedgerBlock { height: h, timestamp: ts, hash: format!("{h:064x}"), ..LedgerBlock::default() };
        let from = STATE_CERT_FROM_HEIGHT;
        assert!(!apply_block(&mut ov, &blk(from - 1, 0), &[], "s"));
        assert!(apply_block(&mut ov, &blk(from, 10), &[], "s"), "the first block under the rules opens checkpoint 1");
        ov.commit_memory();
        assert_eq!(load_open(&ov).unwrap().index, 1);
        assert!(!apply_block(&mut ov, &blk(from + 1, 20), &[], "s"), "the same day opens nothing");
        assert!(apply_block(&mut ov, &blk(from + 2, DAY_SECS + 5), &[], "s"));
        ov.commit_memory();
        let open = load_open(&ov).unwrap();
        assert_eq!((open.index, open.height), (1, from + 2), "an unsigned checkpoint moves to the newest day");
        let cert = StateCert { body: CertBody { index: 1, height: open.height, block_hash: open.block_hash.clone(), ..CertBody::default() }, ..StateCert::default() };
        let tx = LedgerTx { tx_type: TX_STATE_CERT.into(), call_args: serde_json::to_string(&cert).unwrap(), ..LedgerTx::default() };
        assert!(apply_block(&mut ov, &blk(from + 3, 2 * DAY_SECS), &[&tx], "s"));
        ov.commit_memory();
        assert_eq!(last_index(&ov), 1);
        assert_eq!(load_open(&ov).unwrap().index, 2, "after a certificate lands the next day opens the next one");
    }
}
