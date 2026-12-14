#[cfg(not(feature = "mainnet"))]
mod id {
    pub const NAME: &str = "testnet";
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
    pub const SEED_PEERS: &str = include_str!("../seed_peers_mainnet.txt");
    pub const VERSION_MANIFEST_URL: &str = "https://egoblockchain.com/version-mainnet.json";
    pub const ORACLE_RPCS: &[&str] = &["https://rpc-mainnet.egoblockchain.com"];
    pub const GENESIS_HASH: &str = "89903d1f53e78f92f7f2e88e53f407a72efaf6e589407bd94c8bfc5f6529240a";
    pub const GENESIS_TS: i64 = 0;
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
    fn addresses_derive_under_this_network() {
        let kp = ego_core::KeyPair::from_bytes(&[7u8; 32]).unwrap();
        let addr = kp.derive_bech32_address(CHAIN_ID as u32, ego_core::AddressType::EOA, HRP).unwrap();
        assert!(addr.starts_with(ADDR_PREFIX));
        assert!(accepts_address(&addr));
    }
}
