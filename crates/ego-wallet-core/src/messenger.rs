use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use ml_kem::ml_kem_768::{Ciphertext, DecapsulationKey, EncapsulationKey};
use ml_kem::{Decapsulate, KeyExport, TryKeyInit};
use sha2::{Digest, Sha512};
use x25519_dalek::{PublicKey, StaticSecret};

pub const KEM_PUBLIC_LEN: usize = 1184;
pub const KEM_CT_LEN: usize = 1088;
const PQ_TAG: &str = "ego/messenger-pq/v1";
const CONTACT_TAG: &str = "ego/contact/v1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rekey {
    pub base: String,
    pub kem_ct: String,
    pub eph: String,
    pub confirm: String,
    pub root: [u8; 32],
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Signed {
    pub ed: String,
    pub dil_pk: String,
    pub dil_sig: String,
}

fn seed32(seed: &[u8]) -> Option<&[u8]> {
    (seed.len() >= 32).then(|| &seed[..32])
}

pub fn kem_key(seed: &[u8]) -> Option<DecapsulationKey> {
    let seed = seed32(seed)?;
    let mut s = [0u8; 64];
    s[..32].copy_from_slice(&blake3::derive_key("ego ml-kem-768 messenger d v1", seed));
    s[32..].copy_from_slice(&blake3::derive_key("ego ml-kem-768 messenger z v1", seed));
    Some(DecapsulationKey::from_seed(s.into()))
}

pub fn kem_public_hex(seed: &[u8]) -> Option<String> {
    Some(hex::encode(kem_key(seed)?.encapsulation_key().to_bytes()))
}

pub fn valid_kem_public(hex_key: &str) -> bool {
    hex::decode(hex_key)
        .ok()
        .filter(|raw| raw.len() == KEM_PUBLIC_LEN)
        .is_some_and(|raw| EncapsulationKey::new_from_slice(&raw).is_ok())
}

pub fn kem_digest(hex_key: &str) -> String {
    if hex_key.is_empty() {
        return String::new();
    }
    hex::encode(&blake3::derive_key("ego ml-kem-768 digest v1", hex_key.trim().as_bytes())[..16])
}

fn encapsulate(peer_hex: &str, m: [u8; 32]) -> Option<(Vec<u8>, [u8; 32])> {
    let raw = hex::decode(peer_hex).ok().filter(|r| r.len() == KEM_PUBLIC_LEN)?;
    let ek = EncapsulationKey::new_from_slice(&raw).ok()?;
    let (ct, ss) = ek.encapsulate_deterministic(&m.into());
    Some((ct.to_vec(), ss.into()))
}

fn decapsulate(dk: &DecapsulationKey, ct: &[u8]) -> Option<[u8; 32]> {
    if ct.len() != KEM_CT_LEN {
        return None;
    }
    let ct = Ciphertext::try_from(ct).ok()?;
    Some(dk.decapsulate(&ct).into())
}

pub fn x25519_secret(seed: &[u8]) -> Option<StaticSecret> {
    let expanded = Sha512::digest(seed32(seed)?);
    let mut sk = [0u8; 32];
    sk.copy_from_slice(&expanded[..32]);
    Some(StaticSecret::from(sk))
}

pub fn ed25519_to_x25519(ed: &[u8; 32]) -> Option<PublicKey> {
    let point = curve25519_dalek::edwards::CompressedEdwardsY(*ed).decompress()?;
    Some(PublicKey::from(point.to_montgomery().to_bytes()))
}

fn lp_hash(context: &str, parts: &[&[u8]]) -> [u8; 32] {
    let mut h = blake3::Hasher::new_derive_key(context);
    for p in parts {
        h.update(&(p.len() as u64).to_le_bytes());
        h.update(p);
    }
    *h.finalize().as_bytes()
}

fn new_root(old: &[u8], kem_ss: &[u8; 32], x_ss: &[u8; 32], kem_ct: &[u8], eph: &[u8; 32], lower: &str, upper: &str) -> [u8; 32] {
    let ct_hash = blake3::hash(kem_ct);
    lp_hash(
        "ego messenger pq root v1",
        &[old, kem_ss, x_ss, ct_hash.as_bytes(), eph, lower.as_bytes(), upper.as_bytes()],
    )
}

pub fn tag(root: &[u8; 32], label: &str) -> String {
    let mut h = blake3::Hasher::new_derive_key("ego messenger pq confirm v1");
    h.update(label.as_bytes());
    h.update(root);
    hex::encode(&h.finalize().as_bytes()[..16])
}

pub fn base_of(key_hex: &str) -> String {
    let mut h = blake3::Hasher::new_derive_key("ego messenger pq base v1");
    h.update(&hex::decode(key_hex).unwrap_or_default());
    hex::encode(&h.finalize().as_bytes()[..16])
}

pub fn rekey_randomness(seed: &[u8], old_hex: &str, peer: &str, peer_kem_hex: &str) -> Option<([u8; 32], [u8; 32])> {
    let seed = seed32(seed)?;
    let parts: [&[u8]; 4] = [seed, old_hex.as_bytes(), peer.as_bytes(), peer_kem_hex.as_bytes()];
    Some((lp_hash("ego messenger pq rekey m v1", &parts), lp_hash("ego messenger pq rekey eph v1", &parts)))
}

pub fn make_rekey(
    me: &str,
    peer: &str,
    shared_hex: &str,
    peer_ed25519: &[u8; 32],
    peer_kem_hex: &str,
    m: [u8; 32],
    eph_bytes: [u8; 32],
) -> Option<Rekey> {
    let old = hex::decode(shared_hex).ok().filter(|k| k.len() == 32)?;
    let (kem_ct, kem_ss) = encapsulate(peer_kem_hex, m)?;
    let their_x = ed25519_to_x25519(peer_ed25519)?;
    let eph_secret = StaticSecret::from(eph_bytes);
    let eph = PublicKey::from(&eph_secret).to_bytes();
    let shared = eph_secret.diffie_hellman(&their_x);
    if !shared.was_contributory() {
        return None;
    }
    let root = new_root(&old, &kem_ss, shared.as_bytes(), &kem_ct, &eph, me, peer);
    Some(Rekey {
        base: base_of(shared_hex),
        kem_ct: hex::encode(&kem_ct),
        eph: hex::encode(eph),
        confirm: tag(&root, "rekey"),
        root,
    })
}

pub fn make_rekey_for(seed: &[u8], me: &str, peer: &str, shared_hex: &str, peer_ed25519: &[u8; 32], peer_kem_hex: &str) -> Option<Rekey> {
    let (m, eph) = rekey_randomness(seed, shared_hex, peer, peer_kem_hex)?;
    make_rekey(me, peer, shared_hex, peer_ed25519, peer_kem_hex, m, eph)
}

#[allow(clippy::too_many_arguments)]
pub fn accept_rekey(seed: &[u8], me: &str, from: &str, old_hex: &str, kem_ct_hex: &str, eph_hex: &str, confirm: &str) -> Option<[u8; 32]> {
    let old = hex::decode(old_hex).ok().filter(|k| k.len() == 32)?;
    let kem_ct = hex::decode(kem_ct_hex).ok()?;
    let eph: [u8; 32] = hex::decode(eph_hex).ok()?.try_into().ok()?;
    let kem_ss = decapsulate(&kem_key(seed)?, &kem_ct)?;
    let shared = x25519_secret(seed)?.diffie_hellman(&PublicKey::from(eph));
    if !shared.was_contributory() {
        return None;
    }
    let root = new_root(&old, &kem_ss, shared.as_bytes(), &kem_ct, &eph, from, me);
    (tag(&root, "rekey") == confirm).then_some(root)
}

pub fn pq_bytes(kind: &str, from: &str, to: &str, fields: &[&str]) -> Vec<u8> {
    let mut out = PQ_TAG.as_bytes().to_vec();
    for f in [kind, from, to].iter().chain(fields.iter()) {
        out.extend_from_slice(&(f.len() as u32).to_be_bytes());
        out.extend_from_slice(f.as_bytes());
    }
    out
}

pub fn key_digest(shared_hex: &str) -> String {
    hex::encode(blake3::derive_key("ego contact key digest v1", shared_hex.trim().as_bytes()))
}

#[derive(Debug, Clone, Copy)]
pub struct ContactFields<'a> {
    pub kind: &'a str,
    pub from: &'a str,
    pub to: &'a str,
    pub name: &'a str,
    pub ed25519: &'a str,
    pub kyber: &'a str,
    pub shared_key: &'a str,
    pub endpoint: &'a str,
    pub extra: &'a str,
}

pub fn contact_bytes(f: &ContactFields) -> Vec<u8> {
    let digest = key_digest(f.shared_key);
    let mut out = CONTACT_TAG.as_bytes().to_vec();
    for part in [f.kind, f.from, f.to, f.name, f.ed25519, f.kyber, digest.as_str(), f.endpoint, f.extra] {
        out.extend_from_slice(&(part.len() as u32).to_be_bytes());
        out.extend_from_slice(part.as_bytes());
    }
    out
}

pub fn sign_both(seed: &[u8], message: &[u8]) -> Result<Signed, String> {
    use ed25519_dalek::Signer;
    let seed = seed32(seed).ok_or("The seed must be 32 bytes.")?;
    let key: [u8; 32] = seed.try_into().map_err(|_| "The seed must be 32 bytes.")?;
    let ed = ed25519_dalek::SigningKey::from_bytes(&key).sign(message).to_bytes();
    Ok(Signed {
        ed: hex::encode(ed),
        dil_pk: hex::encode(crate::dilithium::public_key(seed)?),
        dil_sig: hex::encode(crate::dilithium::sign(seed, message)?),
    })
}

pub fn verify_ed25519(ed25519: &[u8; 32], message: &[u8], sig_hex: &str) -> bool {
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};
    let Some(sig) = hex::decode(sig_hex).ok().and_then(|b| <[u8; 64]>::try_from(b).ok()) else { return false };
    VerifyingKey::from_bytes(ed25519).is_ok_and(|vk| vk.verify(message, &Signature::from_bytes(&sig)).is_ok())
}

pub fn verify_both(ed25519: &[u8; 32], message: &[u8], s: &Signed, pin: Option<[u8; 32]>) -> bool {
    if !verify_ed25519(ed25519, message, &s.ed) {
        return false;
    }
    if s.dil_pk.is_empty() || s.dil_sig.is_empty() {
        return pin.is_none();
    }
    let (Ok(pk), Ok(sig)) = (hex::decode(&s.dil_pk), hex::decode(&s.dil_sig)) else { return false };
    if !crate::dilithium::verify(&pk, message, &sig) {
        return false;
    }
    pin.is_none_or(|p| p == *blake3::hash(&pk).as_bytes())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sealed {
    pub eph_pub: String,
    pub ct: String,
}

fn v2_key(x_ss: &[u8; 32], kem_ss: &[u8; 32], eph: &[u8; 32], kem_ct: &[u8]) -> [u8; 32] {
    let ct_hash = blake3::hash(kem_ct);
    lp_hash("ego dm seal v2", &[x_ss, kem_ss, eph, ct_hash.as_bytes()])
}

pub fn seal(
    to_ed25519: &[u8; 32],
    to_kem_hex: Option<&str>,
    plaintext: &[u8],
    eph_bytes: [u8; 32],
    m: [u8; 32],
    nonce: [u8; 12],
) -> Option<Sealed> {
    let their_x = ed25519_to_x25519(to_ed25519)?;
    let eph_secret = StaticSecret::from(eph_bytes);
    let eph = PublicKey::from(&eph_secret).to_bytes();
    let x_ss = eph_secret.diffie_hellman(&their_x);
    let (key, prefix) = match to_kem_hex.filter(|k| !k.is_empty()) {
        Some(k) => {
            let (kem_ct, ss) = encapsulate(k, m)?;
            (v2_key(x_ss.as_bytes(), &ss, &eph, &kem_ct), kem_ct)
        }
        None => (blake3::derive_key("ego dm seal v1", x_ss.as_bytes()), Vec::new()),
    };
    let ct = Aes256Gcm::new_from_slice(&key).ok()?.encrypt(&Nonce::from(nonce), plaintext).ok()?;
    Some(Sealed { eph_pub: hex::encode(eph), ct: format!("{}{}", hex::encode(prefix), hex::encode(ct)) })
}

pub fn open(seed: &[u8], eph_pub: &str, nonce_hex: &str, ct_hex: &str) -> Option<Vec<u8>> {
    let eph: [u8; 32] = hex::decode(eph_pub).ok()?.try_into().ok()?;
    let nonce: [u8; 12] = hex::decode(nonce_hex).ok()?.try_into().ok()?;
    let ct = hex::decode(ct_hex).ok()?;
    let x_ss = x25519_secret(seed)?.diffie_hellman(&PublicKey::from(eph));
    let v1 = blake3::derive_key("ego dm seal v1", x_ss.as_bytes());
    if let Some(pt) = Aes256Gcm::new_from_slice(&v1).ok()?.decrypt(&Nonce::from(nonce), ct.as_ref()).ok() {
        return Some(pt);
    }
    if ct.len() <= KEM_CT_LEN + 16 {
        return None;
    }
    let (kem_ct, body) = ct.split_at(KEM_CT_LEN);
    let ss = decapsulate(&kem_key(seed)?, kem_ct)?;
    let key = v2_key(x_ss.as_bytes(), &ss, &eph, kem_ct);
    Aes256Gcm::new_from_slice(&key).ok()?.decrypt(&Nonce::from(nonce), body).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ed(seed: &[u8; 32]) -> [u8; 32] {
        ed25519_dalek::SigningKey::from_bytes(seed).verifying_key().to_bytes()
    }

    #[test]
    fn the_kem_key_comes_from_the_seed() {
        let a = kem_public_hex(&[7u8; 32]).unwrap();
        assert_eq!(a, kem_public_hex(&[7u8; 32]).unwrap());
        assert_ne!(a, kem_public_hex(&[8u8; 32]).unwrap());
        assert!(valid_kem_public(&a));
        assert!(!valid_kem_public(&a[..100]));
        assert_eq!(hex::decode(&a).unwrap().len(), KEM_PUBLIC_LEN);
    }

    #[test]
    fn a_rekey_opens_only_for_the_addressee() {
        let (lower, upper) = ([1u8; 32], [2u8; 32]);
        let old = hex::encode([9u8; 32]);
        let kem = kem_public_hex(&upper).unwrap();
        let r = make_rekey_for(&lower, "egot1aaa", "egot1zzz", &old, &ed(&upper), &kem).unwrap();
        assert_eq!(r, make_rekey_for(&lower, "egot1aaa", "egot1zzz", &old, &ed(&upper), &kem).unwrap());
        assert_eq!(accept_rekey(&upper, "egot1zzz", "egot1aaa", &old, &r.kem_ct, &r.eph, &r.confirm), Some(r.root));
        assert_eq!(accept_rekey(&lower, "egot1zzz", "egot1aaa", &old, &r.kem_ct, &r.eph, &r.confirm), None);
        assert_eq!(accept_rekey(&upper, "egot1zzz", "egot1aaa", &hex::encode([8u8; 32]), &r.kem_ct, &r.eph, &r.confirm), None);
        assert_eq!(accept_rekey(&upper, "egot1zzz", "egot1bbb", &old, &r.kem_ct, &r.eph, &r.confirm), None);
        let other = make_rekey_for(&[3u8; 32], "egot1aaa", "egot1zzz", &old, &ed(&upper), &kem).unwrap();
        assert_ne!(other.root, r.root);
    }

    #[test]
    fn envelopes_open_in_both_versions() {
        let to = [2u8; 32];
        let kem = kem_public_hex(&to).unwrap();
        let v1 = seal(&ed(&to), None, b"hello", [4u8; 32], [5u8; 32], [6u8; 12]).unwrap();
        assert_eq!(v1.eph_pub.len(), 64);
        assert_eq!(open(&to, &v1.eph_pub, &hex::encode([6u8; 12]), &v1.ct).as_deref(), Some(&b"hello"[..]));
        let v2 = seal(&ed(&to), Some(&kem), b"hello", [4u8; 32], [5u8; 32], [6u8; 12]).unwrap();
        assert_eq!(v2.eph_pub.len(), 64);
        assert_eq!(v2.ct.len(), v1.ct.len() + 2 * KEM_CT_LEN);
        assert_eq!(open(&to, &v2.eph_pub, &hex::encode([6u8; 12]), &v2.ct).as_deref(), Some(&b"hello"[..]));
        assert_eq!(open(&[3u8; 32], &v2.eph_pub, &hex::encode([6u8; 12]), &v2.ct), None);
        assert_eq!(open(&to, &v2.eph_pub, &hex::encode([6u8; 12]), &v2.ct[2 * KEM_CT_LEN..]), None);
        let old_style = blake3::derive_key("ego dm seal v1", x25519_secret(&to).unwrap().diffie_hellman(&PublicKey::from(<[u8; 32]>::try_from(hex::decode(&v2.eph_pub).unwrap()).unwrap())).as_bytes());
        assert!(Aes256Gcm::new_from_slice(&old_style).unwrap().decrypt(&Nonce::from([6u8; 12]), hex::decode(&v2.ct).unwrap().as_ref()).is_err());
    }

    #[test]
    fn fixed_vectors_for_other_apps() {
        let kem = kem_public_hex(&[7u8; 32]).unwrap();
        let f = ContactFields { kind: "request", from: "egot1a", to: "egot1b", name: "Ana", ed25519: "e", kyber: "", shared_key: "00", endpoint: "", extra: "tok" };
        let upper = [2u8; 32];
        let r = make_rekey_for(&[1u8; 32], "egot1aaa", "egot1zzz", &hex::encode([9u8; 32]), &ed(&upper), &kem_public_hex(&upper).unwrap()).unwrap();
        let v2 = seal(&ed(&upper), Some(&kem_public_hex(&upper).unwrap()), b"{}", [4u8; 32], [5u8; 32], [6u8; 12]).unwrap();
        assert_eq!(kem_digest(&kem), "0df625a033c1483fa365e6954b2685f4");
        assert_eq!(blake3::hash(&contact_bytes(&f)).to_hex().as_str(), "7d1c7d418da2eaa71239121ebda4dc7d6df90cda7696ca5815708448e37eeb67");
        assert_eq!(blake3::hash(&pq_bytes("key", "egot1a", "egot1b", &["m", "1"])).to_hex().as_str(), "e0003d272588e20c67f4fed89f4669b4bc0b0c4d93c76731183e1ee2549a55ac");
        assert_eq!(hex::encode(r.root), "0d3e54154aa5dd2515b4f26a8f475c0ee54f159f926b5527fe76c1232ac26fca");
        assert_eq!(r.confirm, "cf39362b10810819f0cbddbe159a3026");
        assert_eq!(tag(&r.root, "ack"), "2a8a558494c472904eef4f9ba22f4b4f");
        assert_eq!(base_of(&hex::encode([9u8; 32])), "c7e80d764c9ea9af1f749fbd9968ea0c");
        assert_eq!(blake3::hash(v2.ct.as_bytes()).to_hex().as_str(), "2b3bd9dce3d8eac61d8cd9e11b1a353ea07f2f4c9acb1269aa24f9df1f266c5b");
    }

    #[test]
    fn signatures_cover_every_field() {
        let seed = [11u8; 32];
        let f = ContactFields { kind: "request", from: "egot1a", to: "egot1b", name: "Ana\nB", ed25519: "e", kyber: "k", shared_key: "00", endpoint: "/ip4", extra: "tok" };
        let msg = contact_bytes(&f);
        let s = sign_both(&seed, &msg).unwrap();
        let pin = Some(*blake3::hash(&hex::decode(&s.dil_pk).unwrap()).as_bytes());
        assert!(verify_both(&ed(&seed), &msg, &s, pin));
        assert!(verify_both(&ed(&seed), &msg, &Signed { dil_pk: String::new(), dil_sig: String::new(), ..s.clone() }, None));
        assert!(!verify_both(&ed(&seed), &msg, &Signed { dil_pk: String::new(), dil_sig: String::new(), ..s.clone() }, pin));
        assert!(!verify_both(&ed(&seed), &msg, &s, Some([0u8; 32])));
        let moved = contact_bytes(&ContactFields { name: "Ana", endpoint: "B\n/ip4", ..f });
        assert_ne!(moved, msg);
        assert!(!verify_both(&ed(&seed), &moved, &s, pin));
        assert!(!verify_both(&ed(&[12u8; 32]), &msg, &s, pin));
        assert_ne!(contact_bytes(&ContactFields { shared_key: "01", ..f }), msg);
    }
}
