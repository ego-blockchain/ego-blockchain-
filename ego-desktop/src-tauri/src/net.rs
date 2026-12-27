#[cfg(not(feature = "mainnet"))]
mod id {
    pub const NAME: &str = "testnet";
    pub const APP_NAME: &str = "Ego Desktop Testnet";
    pub const APP_SLUG: &str = "ego-desktop-testnet";
    pub const APP_ID: &str = "com.ego.desktop";
    pub const CHAIN_ID: u8 = 1;
    pub const HRP: &str = "egot";
    pub const ADDR_PREFIX: &str = "egot1";
    pub const DATA_DIR: &str = "EgoDesktop";
    pub const P2P_PORT: u16 = 47393;
    pub const OTHER_P2P_PORT: u16 = 47593;
    pub const RPC_PORT: u16 = 47395;
    pub const HTTPS_PORT: u16 = 47396;
    pub const GATEWAY_PORT: u16 = 47398;
    pub const EO_WEB_PORT: u16 = 47401;
    pub const LAN_SIDEBAND_PORT: u16 = 47421;
    pub const LOCK_PORT: u16 = 47391;
    pub const SITES_HTTP_PORT: u16 = 47480;
    pub const SITES_HTTPS_PORT: u16 = 47443;
    pub const PYTHON_PORT_BASE: u16 = 47700;
    pub const SEED_PEERS: &str = include_str!("../seed_peers.txt");
    pub const VERSION_MANIFEST_URL: &str = "https://egoblockchain.com/version.json";
    pub const ORACLE_RPCS: &[&str] = &[
        "https://rpc.egoblockchain.com",
        "https://rpc2.egoblockchain.com",
        "https://rpc3.egoblockchain.com",
    ];
    pub const GENESIS_HASH: &str = "ego00000000000000000000000000000000000000000000000000000000genesis2";
    pub const GENESIS_TS: i64 = 1_744_588_800;
}

#[cfg(feature = "mainnet")]
mod id {
    pub const NAME: &str = "mainnet";
    pub const APP_NAME: &str = "Ego Desktop";
    pub const APP_SLUG: &str = "ego-desktop";
    pub const APP_ID: &str = "com.ego.mainnet";
    pub const CHAIN_ID: u8 = 0;
    pub const HRP: &str = "ego";
    pub const ADDR_PREFIX: &str = "ego1";
    pub const DATA_DIR: &str = "EgoMainnet";
    pub const P2P_PORT: u16 = 47593;
    pub const OTHER_P2P_PORT: u16 = 47393;
    pub const RPC_PORT: u16 = 47595;
    pub const HTTPS_PORT: u16 = 47596;
    pub const GATEWAY_PORT: u16 = 47598;
    pub const EO_WEB_PORT: u16 = 47601;
    pub const LAN_SIDEBAND_PORT: u16 = 47621;
    pub const LOCK_PORT: u16 = 47591;
    pub const SITES_HTTP_PORT: u16 = 47680;
    pub const SITES_HTTPS_PORT: u16 = 47643;
    pub const PYTHON_PORT_BASE: u16 = 48200;
    pub const SEED_PEERS: &str = include_str!("../seed_peers_mainnet.txt");
    pub const VERSION_MANIFEST_URL: &str = "https://egoblockchain.com/version-mainnet.json";
    pub const ORACLE_RPCS: &[&str] = &["https://rpc-mainnet.egoblockchain.com"];
    pub const GENESIS_HASH: &str = "dc9b781ed172eefab6a0ce20b5b761a8f54d88e8c2e5ffe7ff6b585e99dd8c91";
    pub const GENESIS_TS: i64 = 1_798_783_260;
}

pub use id::*;

pub const fn at(testnet: u64, mainnet: u64) -> u64 {
    if cfg!(feature = "mainnet") { mainnet } else { testnet }
}

#[cfg(not(feature = "mainnet"))]
macro_rules! sys_addr {
    ($rest:literal) => {
        concat!("egot1", $rest)
    };
}

#[cfg(feature = "mainnet")]
macro_rules! sys_addr {
    ($rest:literal) => {
        concat!("ego1", $rest)
    };
}

#[cfg(not(feature = "mainnet"))]
macro_rules! net_proto {
    ($proto:literal) => {
        $proto
    };
}

#[cfg(feature = "mainnet")]
macro_rules! net_proto {
    ($proto:literal) => {
        concat!("/mainnet", $proto)
    };
}

const TOPIC_PREFIX: &str = if cfg!(feature = "mainnet") { "mainnet/" } else { "" };

pub fn is_mainnet() -> bool {
    cfg!(feature = "mainnet")
}

pub fn accepts_address(s: &str) -> bool {
    if is_mainnet() {
        s.starts_with("ego1")
    } else {
        s.starts_with("egot1") || s.starts_with("ego1")
    }
}

pub fn hrp_of(chain_id: u32) -> &'static str {
    if chain_id == 1 {
        "egot"
    } else {
        "ego"
    }
}

pub fn split_key(s: &str) -> Option<([u8; 32], Option<[u8; 32]>)> {
    let b = hex::decode(s.trim()).ok()?;
    let ed: [u8; 32] = b.get(..32)?.try_into().ok()?;
    match b.len() {
        32 => Some((ed, None)),
        64 => Some((ed, b[32..].try_into().ok())),
        _ => None,
    }
}

pub fn wire_owner(key_hex: &str) -> Option<([u8; 32], String)> {
    let (ed, pq) = split_key(key_hex)?;
    let owner = match pq {
        Some(h) => key_address(&ed, Some(&h), CHAIN_ID as u32)?,
        None => crate::market_chain::address_of(&ed),
    };
    Some((ed, owner))
}

pub fn key_address(ed: &[u8], pq: Option<&[u8; 32]>, chain_id: u32) -> Option<String> {
    ego_core::EgoAddress::from_keys(ed, pq, chain_id, ego_core::AddressType::EOA)?
        .to_bech32(hrp_of(chain_id))
        .ok()
}

pub fn key_owns_with(addr: &str, ed: &[u8], pq: Option<&[u8; 32]>, chain_id: u32) -> bool {
    !addr.is_empty() && key_address(ed, pq, chain_id).as_deref() == Some(addr)
}

pub fn key_owns(addr: &str, ed: &[u8], pq: Option<&[u8; 32]>, chain_id: u32) -> bool {
    let hybrid = chain_id == ego_core::MAINNET_CHAIN_ID;
    if key_owns_with(addr, ed, pq, chain_id) {
        if let (true, Some(h)) = (hybrid, pq) {
            crate::pq_chain::learn(addr, *h);
        }
        return true;
    }
    if !hybrid {
        return false;
    }
    let Some(h) = crate::pq_chain::hint_of(addr).filter(|h| Some(h) != pq) else { return false };
    if !key_owns_with(addr, ed, Some(&h), chain_id) {
        return false;
    }
    crate::pq_chain::learn_binding(addr, ed, h);
    true
}

pub fn pq_hash_for_seed(seed: &[u8; 32]) -> Option<[u8; 32]> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Option<([u8; 32], [u8; 32])>>> = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(None));
    let tag = *blake3::hash(seed).as_bytes();
    if let Some((t, h)) = *cache.lock().unwrap_or_else(|e| e.into_inner()) {
        if t == tag {
            return Some(h);
        }
    }
    let h = ego_core::pq_key_hash_for_seed(seed).ok()?;
    *cache.lock().unwrap_or_else(|e| e.into_inner()) = Some((tag, h));
    Some(h)
}

pub fn key_hex_for(kp: &ego_core::KeyPair) -> String {
    let ed = hex::encode(kp.ed25519_public_key().as_bytes());
    if CHAIN_ID as u32 == ego_core::MAINNET_CHAIN_ID {
        format!("{ed}{}", hex::encode(kp.pq_key_hash()))
    } else {
        ed
    }
}

pub fn key_hex_for_seed(seed: &[u8; 32]) -> String {
    let ed = hex::encode(ed25519_dalek::SigningKey::from_bytes(seed).verifying_key().to_bytes());
    if CHAIN_ID as u32 != ego_core::MAINNET_CHAIN_ID {
        return ed;
    }
    match pq_hash_for_seed(seed) {
        Some(h) => format!("{ed}{}", hex::encode(h)),
        None => ed,
    }
}

pub fn wire_topic(name: &str) -> String {
    format!("{TOPIC_PREFIX}{name}")
}

pub fn logical_topic(wire: &str) -> &str {
    wire.strip_prefix(TOPIC_PREFIX).unwrap_or(wire)
}

#[derive(serde::Serialize)]
pub struct NetworkInfo {
    name: &'static str,
    chain_id: u8,
    hrp: &'static str,
    addr_prefix: &'static str,
}

#[tauri::command]
pub fn network_info() -> NetworkInfo {
    NetworkInfo { name: NAME, chain_id: CHAIN_ID, hrp: HRP, addr_prefix: ADDR_PREFIX }
}

pub fn speaks_ego(protocol_version: &str) -> bool {
    if is_mainnet() {
        protocol_version.starts_with("/mainnet/ego/") || protocol_version.starts_with("/ego/relay/")
    } else {
        protocol_version.starts_with("/ego/")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(feature = "mainnet"))]
    #[test]
    fn testnet_keeps_every_name_it_had() {
        assert_eq!(CHAIN_ID, 1);
        assert_eq!(sys_addr!("nodepool000000000000000000000000000000000"), "egot1nodepool000000000000000000000000000000000");
        assert_eq!(net_proto!("/ego/msg/1.1.0"), "/ego/msg/1.1.0");
        assert_eq!(wire_topic("ego-txs-v1"), "ego-txs-v1");
        assert_eq!(logical_topic("ego-txs-v1"), "ego-txs-v1");
        assert!(speaks_ego("/ego/identify/1.0.0"));
        assert!(accepts_address("egot1abc") && accepts_address("ego1abc"));
        assert_eq!(DATA_DIR, "EgoDesktop");
        assert_eq!(P2P_PORT, 47393);
    }

    #[cfg(feature = "mainnet")]
    #[test]
    fn mainnet_never_answers_to_testnet_names() {
        assert_eq!(CHAIN_ID, 0);
        assert_eq!(sys_addr!("nodepool000000000000000000000000000000000"), "ego1nodepool000000000000000000000000000000000");
        assert_eq!(net_proto!("/ego/msg/1.1.0"), "/mainnet/ego/msg/1.1.0");
        assert_eq!(wire_topic("ego-txs-v1"), "mainnet/ego-txs-v1");
        assert_eq!(logical_topic("mainnet/ego-txs-v1"), "ego-txs-v1");
        assert!(!speaks_ego("/ego/identify/1.0.0"), "a testnet node is foreign");
        assert!(speaks_ego("/mainnet/ego/identify/1.0.0"));
        assert!(speaks_ego("/ego/relay/1.0.0"), "the shared relay is ours");
        assert!(!accepts_address("egot1abc") && accepts_address("ego1abc"));
        assert_ne!(DATA_DIR, "EgoDesktop");
        assert_ne!(P2P_PORT, 47393);
    }

    #[test]
    fn on_mainnet_the_kyber_key_comes_back_from_the_24_words() {
        let a = ego_core::KeyPair::from_bytes(&[9u8; 32]).unwrap();
        let b = ego_core::KeyPair::from_bytes(&[9u8; 32]).unwrap();
        assert_eq!(a.kyber_public_key().key_data == b.kyber_public_key().key_data, is_mainnet());
        let other = ego_core::KeyPair::from_bytes(&[10u8; 32]).unwrap();
        assert_ne!(a.kyber_public_key().key_data, other.kyber_public_key().key_data);
        let (ct, shared) = other.encapsulate_kyber(&b.kyber_public_key().key_data).unwrap();
        assert_eq!(b.decapsulate_kyber(&ct).unwrap(), shared);
        assert_ne!(other.decapsulate_kyber(&ct).ok(), Some(shared));
    }

    #[test]
    fn a_signer_key_carries_the_dilithium_hash_only_on_mainnet() {
        let seed = [9u8; 32];
        let kp = ego_core::KeyPair::from_bytes(&seed).unwrap();
        let addr = kp.derive_bech32_address(CHAIN_ID as u32, ego_core::AddressType::EOA, HRP).unwrap();
        let (ed, pq) = split_key(&key_hex_for_seed(&seed)).unwrap();
        assert_eq!(ed.to_vec(), kp.ed25519_public_key().as_bytes().to_vec());
        assert_eq!(pq.is_some(), is_mainnet());
        assert!(key_owns_with(&addr, &ed, pq.as_ref(), CHAIN_ID as u32));
        assert_eq!(key_owns_with(&addr, &ed, None, CHAIN_ID as u32), !is_mainnet(), "on mainnet the Ed25519 key alone proves nothing");
        let other = ego_core::KeyPair::from_bytes(&[10u8; 32]).unwrap().pq_key_hash();
        if is_mainnet() {
            assert!(!key_owns_with(&addr, &ed, Some(&other), CHAIN_ID as u32), "a different Dilithium key does not own the address");
        }
        assert!(split_key("abcd").is_none());
        assert!(split_key(&"ab".repeat(48)).is_none());
    }

    #[test]
    fn each_network_keeps_its_own_ports_so_both_run_on_one_computer() {
        let ours = [LOCK_PORT, P2P_PORT, RPC_PORT, HTTPS_PORT, GATEWAY_PORT, EO_WEB_PORT, LAN_SIDEBAND_PORT, SITES_HTTP_PORT, SITES_HTTPS_PORT];
        let mut seen = std::collections::BTreeSet::new();
        for p in ours {
            assert!(seen.insert(p), "port {p} is used twice");
            assert!((LOCK_PORT..LOCK_PORT + 100).contains(&p), "port {p} is outside this network's block");
        }
        let other_lock = OTHER_P2P_PORT - (P2P_PORT - LOCK_PORT);
        assert!(LOCK_PORT.abs_diff(other_lock) >= 100, "the two networks' blocks overlap");
        let python = PYTHON_PORT_BASE..PYTHON_PORT_BASE + 500;
        assert!(python.start >= LOCK_PORT.max(other_lock) + 100, "python sites could take a node port");
    }

    #[test]
    fn addresses_derive_under_this_network() {
        let kp = ego_core::KeyPair::from_bytes(&[7u8; 32]).unwrap();
        let addr = kp.derive_bech32_address(CHAIN_ID as u32, ego_core::AddressType::EOA, HRP).unwrap();
        assert!(addr.starts_with(ADDR_PREFIX));
        assert!(accepts_address(&addr));
    }
}
