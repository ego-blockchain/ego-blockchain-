use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use bech32::{ToBase32, Variant};
use blake2::{Blake2s256, Digest as _};
use ed25519_dalek::{Signature, VerifyingKey};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::net::Ipv4Addr;
use tokio::sync::RwLock;

const ANNOUNCE_DOMAIN: &str = "ego/gateway/v1";
const FRESH_SECS: i64 = 2 * 60 * 60;
const CLOCK_SKEW_SECS: i64 = 300;
const ANNOUNCE_GAP_SECS: i64 = 10 * 60;
const MAX_GATEWAYS: usize = 10_000;
const LIST_LIMIT: usize = 100;
const LIST_REBUILD_SECS: i64 = 30;
const CACHE_CONTROL: &str = "public, max-age=300, stale-while-revalidate=3600";
pub const GW_ZONE: &str = "gw.egoblockchain.com";
const CERT_DOMAIN: &str = "ego/cert/v1";
const CHECK_AGAIN_SECS: i64 = 10 * 60;
const CHECKS_AT_ONCE: usize = 8;
const CHECK_TIMEOUT_SECS: u64 = 10;
const CHECKED_MAX: usize = 100_000;

#[derive(Debug, Clone, Deserialize)]
pub struct CheckRequest {
    pub endpoint: String,
}

static CHECKED: Lazy<RwLock<HashMap<String, (i64, bool)>>> = Lazy::new(|| RwLock::new(HashMap::new()));
static CHECKING: Lazy<tokio::sync::Semaphore> = Lazy::new(|| tokio::sync::Semaphore::new(CHECKS_AT_ONCE));
static PROBE: Lazy<Option<reqwest::Client>> = Lazy::new(|| {
    reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .tls_info(true)
        .timeout(std::time::Duration::from_secs(CHECK_TIMEOUT_SECS))
        .build()
        .ok()
});

async fn served_cert(ip: Ipv4Addr, port: u16) -> Option<String> {
    use sha2::{Digest, Sha256};
    let client = PROBE.as_ref()?;
    let resp = client.get(format!("https://{ip}:{port}/health")).send().await.ok()?;
    let der = resp.extensions().get::<reqwest::tls::TlsInfo>()?.peer_certificate()?.to_vec();
    Some(hex::encode(Sha256::digest(&der)))
}

#[derive(Debug, PartialEq)]
pub enum Served {
    Same,
    Other(String),
    Nothing,
}

pub fn compare_served(announced: &str, served: Option<String>) -> Served {
    match served {
        Some(fp) if fp == announced => Served::Same,
        Some(fp) => Served::Other(fp),
        None => Served::Nothing,
    }
}

pub fn caller_ip(headers: &HeaderMap) -> Option<Ipv4Addr> {
    headers.get("x-real-ip")?.to_str().ok()?.trim().parse().ok()
}

pub fn may_check(endpoint: &str, caller: Option<Ipv4Addr>) -> Result<(Ipv4Addr, u16), &'static str> {
    let (ip, port) = parse_endpoint(endpoint).ok_or("The address must look like https://<public IPv4>:<port>/rpc.")?;
    match caller {
        None => Err("This server can't tell where the request came from."),
        Some(c) if c != ip => Err("A node can only ask for its own address to be checked."),
        Some(_) => Ok((ip, port)),
    }
}

async fn reaches(ip: Ipv4Addr, port: u16) -> bool {
    let Some(client) = PROBE.as_ref() else { return false };
    match client.get(format!("https://{ip}:{port}/health")).send().await {
        Ok(resp) if resp.status().is_success() => resp
            .json::<serde_json::Value>()
            .await
            .map(|v| v["service"] == "ego-gateway")
            .unwrap_or(false),
        _ => false,
    }
}

pub async fn handle_check(headers: HeaderMap, Json(req): Json<CheckRequest>) -> impl IntoResponse {
    let now = chrono::Utc::now().timestamp();
    let (ip, port) = match may_check(&req.endpoint, caller_ip(&headers)) {
        Ok(target) => target,
        Err(e) => return (StatusCode::FORBIDDEN, Json(json!({ "error": e }))),
    };
    if let Some((at, reachable)) = CHECKED.read().await.get(&req.endpoint).copied() {
        if now - at < CHECK_AGAIN_SECS {
            return (StatusCode::OK, Json(json!({ "reachable": reachable, "checked_at": at })));
        }
    }
    let Ok(_permit) = CHECKING.try_acquire() else {
        return (StatusCode::TOO_MANY_REQUESTS, Json(json!({ "error": "Busy checking other nodes, try again later." })));
    };
    let reachable = reaches(ip, port).await;
    let mut checked = CHECKED.write().await;
    if checked.len() >= CHECKED_MAX {
        checked.retain(|_, (at, _)| now - *at < CHECK_AGAIN_SECS);
    }
    checked.insert(req.endpoint, (now, reachable));
    (StatusCode::OK, Json(json!({ "reachable": reachable, "checked_at": now })))
}

#[derive(Debug, Clone, Deserialize)]
pub struct Announcement {
    pub endpoint: String,
    pub cert_sha256: String,
    pub node: String,
    pub ts: i64,
    pub pubkey: String,
    pub sig: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Listed {
    pub endpoint: String,
    pub cert_sha256: String,
    pub node: String,
    pub ts: i64,
    pub pubkey: String,
    pub sig: String,
}

static GATEWAYS: Lazy<RwLock<HashMap<String, Listed>>> = Lazy::new(|| RwLock::new(HashMap::new()));
static LIST_CACHE: Lazy<RwLock<(i64, String)>> = Lazy::new(|| RwLock::new((0, String::new())));

fn is_public(ip: &Ipv4Addr) -> bool {
    let o = ip.octets();
    !(ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() || ip.is_broadcast()
        || ip.is_multicast() || ip.is_documentation() || o[0] == 0 || (o[0] == 100 && (64..128).contains(&o[1])) || o[0] >= 240)
}

pub fn parse_endpoint(endpoint: &str) -> Option<(Ipv4Addr, u16)> {
    let rest = endpoint.strip_prefix("https://")?.strip_suffix("/rpc")?;
    let (host, port) = rest.rsplit_once(':')?;
    let ip: Ipv4Addr = host.parse().ok()?;
    let port: u16 = port.parse().ok()?;
    (is_public(&ip) && port >= 1024 && format!("https://{ip}:{port}/rpc") == endpoint).then_some((ip, port))
}

pub fn gateway_label(name: &str) -> Option<&str> {
    let label = name.strip_suffix(GW_ZONE)?.strip_suffix('.')?;
    (!label.is_empty() && !label.contains('.') && label.len() <= 63).then_some(label)
}

pub fn cert_request_bytes(domain: &str, ts: i64, csr_hex: &str) -> Vec<u8> {
    format!("{CERT_DOMAIN}\n{domain}\n{ts}\n{csr_hex}").into_bytes()
}

pub fn may_issue_signed(domain: &str, csr_hex: &str, pubkey_hex: &str, sig_hex: &str, ts: i64, now: i64) -> Result<String, &'static str> {
    let label = gateway_label(domain).ok_or("Certificates are issued only for gateway names under gw.egoblockchain.com.")?;
    if signed_cert_request(domain, csr_hex, pubkey_hex, sig_hex, ts, now)? != label {
        return Err("A gateway can only ask for a certificate for its own name.");
    }
    Ok(label.to_string())
}

pub fn signed_cert_request(domain: &str, csr_hex: &str, pubkey_hex: &str, sig_hex: &str, ts: i64, now: i64) -> Result<String, &'static str> {
    if (ts - now).abs() > CLOCK_SKEW_SECS {
        return Err("The request's time is off by more than five minutes.");
    }
    let (pk, owner) = owner_of(pubkey_hex).ok_or("The public key is not the wallet key this network uses.")?;
    let sig: [u8; 64] = hex::decode(sig_hex).ok().and_then(|v| v.try_into().ok()).ok_or("The signature is not 64 bytes of hex.")?;
    let key = VerifyingKey::from_bytes(&pk).map_err(|_| "The public key is not valid.")?;
    key.verify_strict(&cert_request_bytes(domain, ts, csr_hex), &Signature::from_bytes(&sig))
        .map_err(|_| "The request is not signed by that key.")?;
    Ok(owner)
}

pub async fn listed(node: &str, pubkey_hex: &str, now: i64) -> bool {
    GATEWAYS.read().await.values().any(|g| g.node == node && g.pubkey == pubkey_hex && now - g.ts < FRESH_SECS)
}

pub async fn ip_for_name(name: &str) -> Option<[u8; 4]> {
    let label = gateway_label(name)?;
    let now = chrono::Utc::now().timestamp();
    GATEWAYS
        .read()
        .await
        .values()
        .filter(|g| g.node == label && now - g.ts < FRESH_SECS)
        .max_by_key(|g| g.ts)
        .and_then(|g| parse_endpoint(&g.endpoint))
        .map(|(ip, _)| ip.octets())
}

pub fn announcement_bytes(endpoint: &str, cert_sha256: &str, ts: i64) -> Vec<u8> {
    format!("{ANNOUNCE_DOMAIN}\n{endpoint}\n{cert_sha256}\n{ts}").into_bytes()
}

pub fn owner_of(pubkey_hex: &str) -> Option<([u8; 32], String)> {
    let bytes = hex::decode(pubkey_hex).ok()?;
    let ed: [u8; 32] = bytes.get(..32)?.try_into().ok()?;
    match (crate::is_mainnet(), bytes.len()) {
        (false, 32) => Some((ed, address_of(&ed))),
        (true, 64) => Some((ed, hybrid_address_of(&ed, &bytes[32..]))),
        _ => None,
    }
}

fn hybrid_address_of(ed: &[u8; 32], pq_hash: &[u8]) -> String {
    let mut hasher = Blake2s256::new();
    hasher.update(b"ego/addr/hybrid/v1");
    hasher.update(0u32.to_le_bytes());
    hasher.update(ed);
    hasher.update(pq_hash);
    let digest = hasher.finalize();
    let mut payload = vec![0b001u8 << 5];
    payload.extend_from_slice(&digest[..20]);
    bech32::encode("ego", payload.to_base32(), Variant::Bech32m).unwrap_or_default()
}

pub fn address_of(pubkey: &[u8; 32]) -> String {
    let mut hasher = Blake2s256::new();
    hasher.update(b"ego/addr/v1");
    hasher.update(1u32.to_le_bytes());
    hasher.update(pubkey);
    let digest = hasher.finalize();
    let mut payload = vec![0b001u8 << 5];
    payload.extend_from_slice(&digest[..20]);
    bech32::encode("egot", payload.to_base32(), Variant::Bech32m).unwrap_or_default()
}

pub fn check(a: &Announcement, now: i64) -> Result<(), &'static str> {
    if parse_endpoint(&a.endpoint).is_none() {
        return Err("The endpoint must be https://<public IPv4>:<port>/rpc.");
    }
    if (a.ts - now).abs() > CLOCK_SKEW_SECS {
        return Err("The announcement's time is off by more than five minutes.");
    }
    if a.cert_sha256.len() != 64 || !a.cert_sha256.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()) {
        return Err("cert_sha256 must be 64 lowercase hex characters.");
    }
    let (pk, owner) = owner_of(&a.pubkey).ok_or("pubkey must be the wallet key this network uses (32 bytes of hex, 64 on mainnet).")?;
    let sig: [u8; 64] = hex::decode(&a.sig).ok().and_then(|v| v.try_into().ok()).ok_or("sig must be 64 bytes of hex.")?;
    let key = VerifyingKey::from_bytes(&pk).map_err(|_| "pubkey is not a valid Ed25519 key.")?;
    key.verify_strict(&announcement_bytes(&a.endpoint, &a.cert_sha256, a.ts), &Signature::from_bytes(&sig))
        .map_err(|_| "The signature doesn't match the announcement.")?;
    if owner != a.node {
        return Err("node isn't the address of pubkey.");
    }
    Ok(())
}

pub async fn handle_register(headers: HeaderMap, Json(a): Json<Announcement>) -> impl IntoResponse {
    let now = chrono::Utc::now().timestamp();
    if let Err(e) = check(&a, now) {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": e })));
    }
    if let Some(prev) = GATEWAYS.read().await.get(&a.endpoint) {
        if prev.pubkey == a.pubkey && prev.cert_sha256 == a.cert_sha256 && now - prev.ts < ANNOUNCE_GAP_SECS {
            return (StatusCode::OK, Json(json!({ "listed": true, "next_in": ANNOUNCE_GAP_SECS - (now - prev.ts) })));
        }
    }
    let (ip, port) = match may_check(&a.endpoint, caller_ip(&headers)) {
        Ok(target) => target,
        Err(e) => return (StatusCode::FORBIDDEN, Json(json!({ "error": e }))),
    };
    let Ok(_permit) = CHECKING.try_acquire() else {
        return (StatusCode::TOO_MANY_REQUESTS, Json(json!({ "error": "Busy checking other nodes, try again later." })));
    };
    match compare_served(&a.cert_sha256, served_cert(ip, port).await) {
        Served::Same => list(a, now).await,
        Served::Other(fp) => {
            GATEWAYS.write().await.retain(|k, g| !(k == &a.endpoint && g.cert_sha256 != fp));
            (StatusCode::CONFLICT, Json(json!({ "error": "This address answers with another computer's certificate, so phones would reach a different computer. It is not listed." })))
        }
        Served::Nothing => (StatusCode::BAD_REQUEST, Json(json!({ "error": "Nothing answered at this address from the internet, so it is not listed." }))),
    }
}

async fn list(a: Announcement, now: i64) -> (StatusCode, Json<serde_json::Value>) {
    let mut gateways = GATEWAYS.write().await;
    if gateways.len() >= MAX_GATEWAYS && !gateways.contains_key(&a.endpoint) {
        gateways.retain(|_, g| now - g.ts < FRESH_SECS);
        if gateways.len() >= MAX_GATEWAYS {
            return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "error": "The bootstrap list is full. Phones still find this gateway through other gateways." })));
        }
    }
    gateways.insert(
        a.endpoint.clone(),
        Listed { endpoint: a.endpoint, cert_sha256: a.cert_sha256, node: a.node, ts: a.ts, pubkey: a.pubkey, sig: a.sig },
    );
    (StatusCode::OK, Json(json!({ "listed": true })))
}

async fn rebuild(now: i64) -> String {
    let mut gateways = GATEWAYS.write().await;
    gateways.retain(|_, g| now - g.ts < FRESH_SECS);
    let mut fresh: Vec<Listed> = gateways.values().cloned().collect();
    drop(gateways);
    fresh.sort_by(|a, b| b.ts.cmp(&a.ts));
    fresh.truncate(LIST_LIMIT);
    json!({ "gateways": fresh, "updated_at": now }).to_string()
}

pub async fn handle_list() -> Response {
    let now = chrono::Utc::now().timestamp();
    let cached = {
        let cache = LIST_CACHE.read().await;
        (now.saturating_sub(cache.0) < LIST_REBUILD_SECS && !cache.1.is_empty()).then(|| cache.1.clone())
    };
    let body = match cached {
        Some(body) => body,
        None => {
            let body = rebuild(now).await;
            *LIST_CACHE.write().await = (now, body.clone());
            body
        }
    };
    ([(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, CACHE_CONTROL)], body).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_certificate_is_issued_only_to_a_gateway_for_its_own_name() {
        let key = SigningKey::from_bytes(&[11u8; 32]);
        let pk = key.verifying_key().to_bytes();
        let me = address_of(&pk);
        let name = format!("{me}.{GW_ZONE}");
        let csr = "3082aa";
        let now = 1_800_000_000;
        let sign = |domain: &str, ts: i64| hex::encode(key.sign(&cert_request_bytes(domain, ts, csr)).to_bytes());
        assert_eq!(may_issue_signed(&name, csr, &hex::encode(pk), &sign(&name, now), now, now), Ok(me.clone()));
        let other = format!("egot1someoneelse.{GW_ZONE}");
        assert!(may_issue_signed(&other, csr, &hex::encode(pk), &sign(&other, now), now, now).is_err(), "not someone else's name");
        assert!(may_issue_signed("shop.example.com", csr, &hex::encode(pk), &sign("shop.example.com", now), now, now).is_err(), "not a hosted or outside domain");
        assert!(may_issue_signed(&name, "3082bb", &hex::encode(pk), &sign(&name, now), now, now).is_err(), "the signature covers the exact request");
        assert!(may_issue_signed(&name, csr, &hex::encode(pk), &sign(&name, now - 600), now - 600, now).is_err(), "an old request is refused");
        assert_eq!(gateway_label(&format!("a.b.{GW_ZONE}")), None, "one label only");
        assert_eq!(gateway_label(GW_ZONE), None);
    }

    #[test]
    fn the_server_only_checks_the_address_the_request_comes_from() {
        let me: Ipv4Addr = "50.66.180.231".parse().unwrap();
        assert_eq!(may_check("https://50.66.180.231:47398/rpc", Some(me)), Ok((me, 47398)));
        assert!(may_check("https://8.8.8.8:47398/rpc", Some(me)).is_err(), "no checking someone else's machine");
        assert!(may_check("https://50.66.180.231:47398/rpc", None).is_err(), "no checking without knowing the caller");
        assert!(may_check("https://192.168.1.5:47398/rpc", Some("192.168.1.5".parse().unwrap())).is_err(), "never a private address");
        assert!(may_check("https://50.66.180.231:22/rpc", Some(me)).is_err(), "never a system port");
        assert!(may_check("http://50.66.180.231:47398/health", Some(me)).is_err());
        let mut h = HeaderMap::new();
        h.insert("x-real-ip", "50.66.180.231".parse().unwrap());
        assert_eq!(caller_ip(&h), Some(me));
        h.insert("x-real-ip", "not an ip".parse().unwrap());
        assert_eq!(caller_ip(&h), None);
    }
    use ed25519_dalek::{Signer, SigningKey};

    fn announcement(key: &SigningKey, endpoint: &str, ts: i64) -> Announcement {
        let cert = "ab".repeat(32);
        let pk = key.verifying_key().to_bytes();
        Announcement {
            endpoint: endpoint.into(),
            cert_sha256: cert.clone(),
            node: address_of(&pk),
            ts,
            pubkey: hex::encode(pk),
            sig: hex::encode(key.sign(&announcement_bytes(endpoint, &cert, ts)).to_bytes()),
        }
    }

    #[test]
    fn a_signed_announcement_for_a_public_address_is_accepted() {
        let key = SigningKey::from_bytes(&[7u8; 32]);
        assert_eq!(check(&announcement(&key, "https://8.8.8.8:47398/rpc", 1_000), 1_000), Ok(()));
    }

    #[test]
    fn private_odd_or_unsigned_endpoints_are_refused() {
        let key = SigningKey::from_bytes(&[7u8; 32]);
        for bad in ["https://192.168.1.5:47398/rpc", "https://127.0.0.1:47398/rpc", "http://8.8.8.8:47398/rpc", "https://8.8.8.8:80/rpc", "https://example.com:47398/rpc", "https://8.8.8.8:47398/rpc/x"] {
            assert!(check(&announcement(&key, bad, 1_000), 1_000).is_err(), "{bad}");
        }
        let mut forged = announcement(&key, "https://8.8.8.8:47398/rpc", 1_000);
        forged.endpoint = "https://8.8.4.4:47398/rpc".into();
        assert!(check(&forged, 1_000).is_err());
        let mut wrong_node = announcement(&key, "https://8.8.8.8:47398/rpc", 1_000);
        wrong_node.node = address_of(&[9u8; 32]);
        assert!(check(&wrong_node, 1_000).is_err());
        assert!(check(&announcement(&key, "https://8.8.8.8:47398/rpc", 1_000), 2_000).is_err());
    }

    #[test]
    fn only_the_computer_that_answers_at_the_address_is_listed() {
        let mine = "ab".repeat(32);
        assert_eq!(compare_served(&mine, Some(mine.clone())), Served::Same);
        assert_eq!(compare_served(&mine, Some("cd".repeat(32))), Served::Other("cd".repeat(32)), "another computer in the same home answers");
        assert_eq!(compare_served(&mine, None), Served::Nothing);
    }

    #[tokio::test]
    async fn registering_needs_the_caller_to_be_the_address() {
        let key = SigningKey::from_bytes(&[5u8; 32]);
        let now = chrono::Utc::now().timestamp();
        let mut h = HeaderMap::new();
        h.insert("x-real-ip", "8.8.4.4".parse().unwrap());
        let resp = handle_register(h, Json(announcement(&key, "https://9.9.9.10:47398/rpc", now))).await.into_response();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert!(!GATEWAYS.read().await.contains_key("https://9.9.9.10:47398/rpc"));
    }

    #[test]
    fn the_address_matches_the_wallet_derivation() {
        let pk = SigningKey::from_bytes(&[0u8; 32]).verifying_key().to_bytes();
        assert_eq!(address_of(&pk), "egot1yzwkx349luk82ksl0xe2tm6rfwj26t7pg5apncg2");
    }

    #[tokio::test]
    async fn the_list_is_built_once_and_served_from_cache() {
        let key = SigningKey::from_bytes(&[3u8; 32]);
        let now = chrono::Utc::now().timestamp();
        let _ = list(announcement(&key, "https://9.9.9.9:47398/rpc", now), now).await;
        let first = handle_list().await;
        assert_eq!(first.headers()[header::CACHE_CONTROL], CACHE_CONTROL);
        let stamp = LIST_CACHE.read().await.0;
        let _ = handle_list().await;
        assert_eq!(LIST_CACHE.read().await.0, stamp, "a second request within 30 s reuses the cached list");
        assert!(LIST_CACHE.read().await.1.contains("9.9.9.9"));
    }
}
