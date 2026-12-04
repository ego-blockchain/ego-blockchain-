use ml_kem::ml_kem_768::{Ciphertext, DecapsulationKey, EncapsulationKey};
use ml_kem::{Decapsulate, KeyExport, TryKeyInit};
use rustls::crypto::{ActiveKeyExchange, CompletedKeyExchange, SharedSecret, SupportedKxGroup};
use rustls::{Error, NamedGroup, PeerMisbehaved, ProtocolVersion};

const EK_LEN: usize = 1184;
const CT_LEN: usize = 1088;
const X_LEN: usize = 32;

fn bad_share() -> Error {
    Error::PeerMisbehaved(PeerMisbehaved::InvalidKeyShare)
}

fn random<const N: usize>() -> Result<[u8; N], Error> {
    let mut out = [0u8; N];
    getrandom::getrandom(&mut out).map_err(|_| Error::FailedToGetRandomBytes)?;
    Ok(out)
}

fn classical() -> &'static dyn SupportedKxGroup {
    rustls::crypto::ring::kx_group::X25519
}

#[derive(Debug)]
pub struct X25519MlKem768;

pub static X25519_MLKEM768: X25519MlKem768 = X25519MlKem768;

impl SupportedKxGroup for X25519MlKem768 {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
        let classical = classical().start()?;
        let dk = DecapsulationKey::from_seed(random::<64>()?.into());
        let mut pub_key = dk.encapsulation_key().to_bytes().to_vec();
        pub_key.extend_from_slice(classical.pub_key());
        Ok(Box::new(Active { classical, dk, pub_key }))
    }

    fn start_and_complete(&self, client_share: &[u8]) -> Result<CompletedKeyExchange, Error> {
        if client_share.len() != EK_LEN + X_LEN {
            return Err(bad_share());
        }
        let (pq_share, cl_share) = client_share.split_at(EK_LEN);
        let ek = EncapsulationKey::new_from_slice(pq_share).map_err(|_| bad_share())?;
        let (ct, pq_ss) = ek.encapsulate_deterministic(&random::<32>()?.into());
        let cl = classical().start_and_complete(cl_share)?;
        let mut pub_key = ct.to_vec();
        pub_key.extend_from_slice(&cl.pub_key);
        let mut secret = pq_ss.to_vec();
        secret.extend_from_slice(cl.secret.secret_bytes());
        Ok(CompletedKeyExchange {
            group: NamedGroup::X25519MLKEM768,
            pub_key,
            secret: SharedSecret::from(secret),
        })
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::X25519MLKEM768
    }

    fn usable_for_version(&self, version: ProtocolVersion) -> bool {
        version == ProtocolVersion::TLSv1_3
    }
}

struct Active {
    classical: Box<dyn ActiveKeyExchange>,
    dk: DecapsulationKey,
    pub_key: Vec<u8>,
}

impl ActiveKeyExchange for Active {
    fn complete(self: Box<Self>, peer_pub_key: &[u8]) -> Result<SharedSecret, Error> {
        if peer_pub_key.len() != CT_LEN + X_LEN {
            return Err(bad_share());
        }
        let (pq_share, cl_share) = peer_pub_key.split_at(CT_LEN);
        let ct = Ciphertext::try_from(pq_share).map_err(|_| bad_share())?;
        let pq_ss = self.dk.decapsulate(&ct);
        let cl = self.classical.complete(cl_share)?;
        let mut secret = pq_ss.to_vec();
        secret.extend_from_slice(cl.secret_bytes());
        Ok(SharedSecret::from(secret))
    }

    fn hybrid_component(&self) -> Option<(NamedGroup, &[u8])> {
        Some((self.classical.group(), self.classical.pub_key()))
    }

    fn complete_hybrid_component(self: Box<Self>, peer_pub_key: &[u8]) -> Result<SharedSecret, Error> {
        self.classical.complete(peer_pub_key)
    }

    fn pub_key(&self) -> &[u8] {
        &self.pub_key
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::X25519MLKEM768
    }
}

pub(crate) fn with_pq(mut provider: rustls::crypto::CryptoProvider) -> rustls::crypto::CryptoProvider {
    provider.kx_groups.insert(0, &X25519_MLKEM768);
    provider
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_agree_and_shares_have_the_standard_sizes() {
        let client = X25519_MLKEM768.start().unwrap();
        assert_eq!(client.pub_key().len(), EK_LEN + X_LEN);
        assert_eq!(client.group(), NamedGroup::X25519MLKEM768);
        let server = X25519_MLKEM768.start_and_complete(client.pub_key()).unwrap();
        assert_eq!(server.pub_key.len(), CT_LEN + X_LEN);
        assert_eq!(server.secret.secret_bytes().len(), 64);
        let secret = client.complete(&server.pub_key).unwrap();
        assert_eq!(secret.secret_bytes(), server.secret.secret_bytes());
    }

    #[test]
    fn the_classical_half_still_works_alone() {
        let client = X25519_MLKEM768.start().unwrap();
        let (group, share) = client.hybrid_component().unwrap();
        assert_eq!(group, NamedGroup::X25519);
        let server = classical().start_and_complete(share).unwrap();
        let secret = client.complete_hybrid_component(&server.pub_key).unwrap();
        assert_eq!(secret.secret_bytes(), server.secret.secret_bytes());
    }

    fn handshake(mut client: rustls::ClientConnection, mut server: rustls::ServerConnection) -> (Option<NamedGroup>, Option<NamedGroup>) {
        for _ in 0..20 {
            let mut buf = Vec::new();
            while client.wants_write() {
                client.write_tls(&mut buf).unwrap();
            }
            if !buf.is_empty() {
                server.read_tls(&mut &buf[..]).unwrap();
                server.process_new_packets().unwrap();
            }
            let mut back = Vec::new();
            while server.wants_write() {
                server.write_tls(&mut back).unwrap();
            }
            if !back.is_empty() {
                client.read_tls(&mut &back[..]).unwrap();
                client.process_new_packets().unwrap();
            }
            if !client.is_handshaking() && !server.is_handshaking() {
                break;
            }
        }
        assert!(!client.is_handshaking() && !server.is_handshaking());
        (
            client.negotiated_key_exchange_group().map(|g| g.name()),
            server.negotiated_key_exchange_group().map(|g| g.name()),
        )
    }

    fn provider(pq: bool) -> rustls::crypto::CryptoProvider {
        let p = rustls::crypto::ring::default_provider();
        if pq { with_pq(p) } else { p }
    }

    fn pair(client_pq: bool, server_pq: bool) -> (rustls::ClientConnection, rustls::ServerConnection) {
        let a = libp2p_identity::Keypair::generate_ed25519();
        let b = libp2p_identity::Keypair::generate_ed25519();
        let cc = crate::client_config_with(&a, Some(b.public().to_peer_id()), provider(client_pq)).unwrap();
        let sc = crate::server_config_with(&b, provider(server_pq)).unwrap();
        let name = rustls::pki_types::ServerName::try_from("l").unwrap();
        (
            rustls::ClientConnection::new(std::sync::Arc::new(cc), name).unwrap(),
            rustls::ServerConnection::new(std::sync::Arc::new(sc)).unwrap(),
        )
    }

    #[test]
    fn two_updated_nodes_agree_on_the_hybrid_and_old_nodes_still_connect() {
        let (c, s) = pair(true, true);
        assert_eq!(handshake(c, s), (Some(NamedGroup::X25519MLKEM768), Some(NamedGroup::X25519MLKEM768)));
        let (c, s) = pair(false, false);
        let before = handshake(c, s);
        assert!(before.0.is_some() && before.0 != Some(NamedGroup::X25519MLKEM768));
        let (c, s) = pair(true, false);
        assert_eq!(handshake(c, s), before);
        let (c, s) = pair(false, true);
        assert_eq!(handshake(c, s), before);
    }

    #[test]
    fn wrong_sizes_are_refused() {
        assert!(X25519_MLKEM768.start_and_complete(&[0u8; 32]).is_err());
        let client = X25519_MLKEM768.start().unwrap();
        assert!(client.complete(&[0u8; 32]).is_err());
    }
}
