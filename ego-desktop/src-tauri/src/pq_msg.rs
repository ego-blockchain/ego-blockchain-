use crate::commands::messenger::{load_contacts, save_contacts, switch_root, Contact, CONTACTS_LOCK};
use crate::p2p::P2PMessage;
use ego_wallet_core::messenger as core;

const KEY_RESEND_SECS: i64 = 24 * 3600;
const KEY_GIVE_UP_SECS: i64 = 30 * 24 * 3600;
const TELL_RESEND_SECS: i64 = 10 * 60;
const REKEY_RESEND_SECS: i64 = 10 * 60;
const REKEY_GIVE_UP_SECS: i64 = 7 * 24 * 3600;

pub struct Key {
    pub from: String,
    pub to: String,
    pub mlkem: String,
    pub dm2: bool,
    pub ed_sig: String,
    pub dil_pk: String,
    pub dil_sig: String,
}

pub struct Rekey {
    pub from: String,
    pub to: String,
    pub base: String,
    pub kem_ct: String,
    pub eph: String,
    pub confirm: String,
    pub mlkem: String,
    pub dm2: bool,
    pub ed_sig: String,
    pub dil_pk: String,
    pub dil_sig: String,
}

fn flag(b: bool) -> &'static str {
    if b { "1" } else { "0" }
}

fn told(b: bool) -> u8 {
    if b { 2 } else { 1 }
}

fn my_seed() -> Option<Vec<u8>> {
    crate::ledger::load_seed().ok().flatten().filter(|s| s.len() >= 32).map(|s| s[..32].to_vec())
}

fn pinned(addr: &str) -> Option<[u8; 32]> {
    crate::pq_chain::pinned(&crate::drs::Ov::new(crate::chain_db::global_db()), addr)
}

fn verify(ed25519: &str, kind: &str, from: &str, to: &str, fields: &[&str], s: &core::Signed, pin: Option<[u8; 32]>) -> bool {
    let Some(ed) = crate::p2p::decode_pubkey32(ed25519) else { return false };
    core::verify_both(&ed, &core::pq_bytes(kind, from, to, fields), s, pin)
}

pub fn my_dm2(seed: &[u8], me: &str) -> bool {
    match crate::account_record::stored(me, crate::account_record::SLOT_PHONE) {
        None => true,
        Some(env) => crate::account_record::open(&env, seed).map(|c| c.dm2).unwrap_or(false),
    }
}

pub fn envelope_key(to_addr: &str) -> Option<String> {
    load_contacts()
        .into_iter()
        .find(|c| c.address == to_addr && c.status == "approved" && c.peer_dm2)
        .map(|c| c.peer_mlkem)
        .filter(|k| core::valid_kem_public(k))
}

fn key_message(seed: &[u8], me: &str, to: &str, mlkem: &str, dm2: bool) -> Option<P2PMessage> {
    let s = core::sign_both(seed, &core::pq_bytes("key", me, to, &[mlkem, flag(dm2)])).ok()?;
    Some(P2PMessage::PqKey {
        from: me.into(),
        to: to.into(),
        mlkem: mlkem.into(),
        dm2,
        ed_sig: s.ed,
        dil_pk: s.dil_pk,
        dil_sig: s.dil_sig,
    })
}

fn build_rekey(seed: &[u8], me: &str, c: &Contact, mlkem: &str, dm2: bool) -> Option<(P2PMessage, [u8; 32])> {
    let ed = crate::p2p::decode_pubkey32(&c.ed25519_pubkey)?;
    let r = core::make_rekey_for(seed, me, &c.address, &c.shared_key_hex, &ed, &c.peer_mlkem)?;
    let s = core::sign_both(seed, &core::pq_bytes("rekey", me, &c.address, &[&r.base, &r.kem_ct, &r.eph, &r.confirm, mlkem, flag(dm2)])).ok()?;
    Some((
        P2PMessage::PqRekey {
            from: me.into(),
            to: c.address.clone(),
            base: r.base,
            kem_ct: r.kem_ct,
            eph: r.eph,
            confirm: r.confirm,
            mlkem: mlkem.into(),
            dm2,
            ed_sig: s.ed,
            dil_pk: s.dil_pk,
            dil_sig: s.dil_sig,
        },
        r.root,
    ))
}

async fn deliver(c: Contact, msg: P2PMessage) {
    if !c.endpoint.is_empty() && crate::p2p::send_message(&c.endpoint, &msg).await.is_ok() {
        return;
    }
    let Some(sealed) = crate::p2p::seal_dm(&c.address, &c.ed25519_pubkey, &msg) else { return };
    if let Ok(data) = serde_json::to_vec(&sealed) {
        crate::p2p::publish_gossip(crate::p2p::DM_TOPIC, data).await;
    }
}

async fn my_address() -> String {
    tokio::task::spawn_blocking(|| crate::ledger::Ledger::load().address).await.unwrap_or_default()
}

pub(crate) async fn pin_of(addr: &str) -> Option<[u8; 32]> {
    let addr = addr.to_string();
    tokio::task::spawn_blocking(move || pinned(&addr)).await.ok().flatten()
}

pub async fn tick() {
    let me = my_address().await;
    if me.is_empty() {
        return;
    }
    let Some(seed) = tokio::task::spawn_blocking(my_seed).await.ok().flatten() else { return };
    let Some(my_kem) = core::kem_public_hex(&seed) else { return };
    let dm2 = {
        let (s, m) = (seed.clone(), me.clone());
        tokio::task::spawn_blocking(move || my_dm2(&s, &m)).await.unwrap_or(false)
    };
    let now = chrono::Utc::now().timestamp();
    let mut outgoing = Vec::new();
    {
        let _cg = CONTACTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut contacts = load_contacts();
        let mut dirty = false;
        for c in contacts.iter_mut() {
            if c.status != "approved" || c.shared_key_hex.len() != 64 || c.address == me {
                continue;
            }
            if !c.prev_key_hex.is_empty() && now > c.prev_until {
                c.prev_key_hex.clear();
                c.prev_recv_chain.clear();
                dirty = true;
            }
            let upper = me.as_str() > c.address.as_str();
            let tell = if c.pq {
                c.told_dm2 != told(dm2) && now - c.pq_key_sent_at >= TELL_RESEND_SECS
            } else if upper {
                if c.pq_key_first == 0 {
                    c.pq_key_first = now;
                    dirty = true;
                }
                now - c.pq_key_first <= KEY_GIVE_UP_SECS && now - c.pq_key_sent_at >= KEY_RESEND_SECS
            } else {
                false
            };
            if tell {
                if let Some(m) = key_message(&seed, &me, &c.address, &my_kem, dm2) {
                    c.pq_key_sent_at = now;
                    c.told_dm2 = told(dm2);
                    dirty = true;
                    outgoing.push((c.clone(), m));
                }
            }
            if c.pq || upper || c.peer_mlkem.is_empty() {
                continue;
            }
            if c.rekey_msg.is_empty() || c.told_dm2 != told(dm2) {
                if let Some((m, root)) = build_rekey(&seed, &me, c, &my_kem, dm2) {
                    c.rekey_msg = serde_json::to_string(&m).unwrap_or_default();
                    c.rekey_root = hex::encode(root);
                    if c.rekey_started == 0 {
                        c.rekey_started = now;
                    }
                    c.rekey_sent_at = 0;
                    c.told_dm2 = told(dm2);
                    dirty = true;
                }
            }
            if !c.rekey_msg.is_empty() && now - c.rekey_started <= REKEY_GIVE_UP_SECS && now - c.rekey_sent_at >= REKEY_RESEND_SECS {
                if let Ok(m) = serde_json::from_str::<P2PMessage>(&c.rekey_msg) {
                    c.rekey_sent_at = now;
                    dirty = true;
                    outgoing.push((c.clone(), m));
                }
            }
        }
        if dirty {
            let _ = save_contacts(&contacts);
        }
    }
    for (c, m) in outgoing {
        tokio::spawn(deliver(c, m));
    }
}

pub async fn on_key(k: Key) {
    let me = my_address().await;
    if me.is_empty() || k.to != me || k.from == me || !core::valid_kem_public(&k.mlkem) {
        return;
    }
    let pin = pin_of(&k.from).await;
    let now = chrono::Utc::now().timestamp();
    let kick = {
        let _cg = CONTACTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut contacts = load_contacts();
        let Some(c) = contacts.iter_mut().find(|c| c.address == k.from && c.status == "approved") else { return };
        let s = core::Signed { ed: k.ed_sig.clone(), dil_pk: k.dil_pk.clone(), dil_sig: k.dil_sig.clone() };
        if !verify(&c.ed25519_pubkey, "key", &k.from, &k.to, &[&k.mlkem, flag(k.dm2)], &s, pin) {
            eprintln!("[Messenger-PQ] Key from {} has a bad signature; ignored", &k.from[..k.from.len().min(12)]);
            return;
        }
        c.peer_dm2 = k.dm2;
        let lower = me.as_str() < k.from.as_str();
        let kick = if c.peer_mlkem != k.mlkem {
            c.peer_mlkem = k.mlkem.clone();
            if !c.pq {
                c.rekey_msg.clear();
                c.rekey_root.clear();
                c.rekey_started = 0;
            }
            lower && !c.pq
        } else if lower && !c.pq {
            c.rekey_sent_at = 0;
            if now - c.rekey_started > REKEY_GIVE_UP_SECS {
                c.rekey_started = now;
            }
            true
        } else {
            false
        };
        let _ = save_contacts(&contacts);
        kick
    };
    if kick {
        eprintln!("[Messenger-PQ] Got the ML-KEM key of {}; starting the post-quantum switch", &k.from[..k.from.len().min(12)]);
        tick().await;
    }
}

pub async fn on_rekey(r: Rekey) {
    let me = my_address().await;
    if me.is_empty() || r.to != me || me.as_str() <= r.from.as_str() {
        return;
    }
    let pin = pin_of(&r.from).await;
    let Some(seed) = tokio::task::spawn_blocking(my_seed).await.ok().flatten() else { return };
    let now = chrono::Utc::now().timestamp();
    let reply = {
        let _cg = CONTACTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut contacts = load_contacts();
        let Some(c) = contacts.iter_mut().find(|c| c.address == r.from && c.status == "approved") else { return };
        let s = core::Signed { ed: r.ed_sig.clone(), dil_pk: r.dil_pk.clone(), dil_sig: r.dil_sig.clone() };
        let fields = [r.base.as_str(), &r.kem_ct, &r.eph, &r.confirm, &r.mlkem, flag(r.dm2)];
        if !verify(&c.ed25519_pubkey, "rekey", &r.from, &r.to, &fields, &s, pin) {
            eprintln!("[Messenger-PQ] Switch request from {} has a bad signature; ignored", &r.from[..r.from.len().min(12)]);
            return;
        }
        if core::valid_kem_public(&r.mlkem) {
            c.peer_mlkem = r.mlkem.clone();
            c.peer_dm2 = r.dm2;
        }
        let (old_hex, from_current) = if core::base_of(&c.shared_key_hex) == r.base {
            (c.shared_key_hex.clone(), true)
        } else if !c.prev_key_hex.is_empty() && now <= c.prev_until && core::base_of(&c.prev_key_hex) == r.base {
            (c.prev_key_hex.clone(), false)
        } else {
            let _ = save_contacts(&contacts);
            eprintln!("[Messenger-PQ] Switch request from {} is for a key we no longer hold; ignored", &r.from[..r.from.len().min(12)]);
            return;
        };
        let Some(root) = core::accept_rekey(&seed, &me, &r.from, &old_hex, &r.kem_ct, &r.eph, &r.confirm) else {
            let _ = save_contacts(&contacts);
            eprintln!("[Messenger-PQ] Switch request from {} does not confirm; ignored", &r.from[..r.from.len().min(12)]);
            return;
        };
        if c.shared_key_hex != hex::encode(root) {
            switch_root(c, root, from_current, now);
            eprintln!("[Messenger-PQ] Conversation with {} moved to a post-quantum key", &r.from[..r.from.len().min(12)]);
        }
        let _ = save_contacts(&contacts);
        let c = contacts.iter().find(|c| c.address == r.from).cloned().unwrap_or_default();
        (c, P2PMessage::PqRekeyAck { from: me.clone(), to: r.from.clone(), confirm: core::tag(&root, "ack") })
    };
    deliver(reply.0, reply.1).await;
}

pub async fn on_ack(from: String, to: String, confirm: String) {
    let me = my_address().await;
    if me.is_empty() || to != me || me.as_str() >= from.as_str() {
        return;
    }
    let now = chrono::Utc::now().timestamp();
    let _cg = CONTACTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut contacts = load_contacts();
    let Some(c) = contacts.iter_mut().find(|c| c.address == from && c.status == "approved") else { return };
    let Some(root) = hex::decode(&c.rekey_root).ok().and_then(|b| <[u8; 32]>::try_from(b).ok()) else { return };
    if core::tag(&root, "ack") != confirm {
        return;
    }
    switch_root(c, root, true, now);
    let _ = save_contacts(&contacts);
    eprintln!("[Messenger-PQ] Conversation with {} moved to a post-quantum key", &from[..from.len().min(12)]);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ed_hex(seed: &[u8; 32]) -> String {
        hex::encode(ego_core::KeyPair::from_bytes(seed).unwrap().ed25519_public_key().as_bytes())
    }

    #[test]
    fn the_desktop_and_the_shared_core_agree_on_keys_and_signatures() {
        let seed = [11u8; 32];
        let kp = ego_core::KeyPair::from_bytes(&seed).unwrap();
        let msg = core::pq_bytes("rekey", "egot1aaa", "egot1zzz", &["b", "k", "e", "c", "m", "1"]);
        let s = core::sign_both(&seed, &msg).unwrap();
        assert_eq!(s.ed, hex::encode(kp.sign_ed25519(&msg).signature_data));
        assert_eq!(s.dil_pk, hex::encode(kp.dilithium_public_key().as_bytes()));
        assert_eq!(s.dil_sig, hex::encode(kp.sign_dilithium(&msg).signature_data));
        let pin = Some(*blake3::hash(kp.dilithium_public_key().as_bytes()).as_bytes());
        assert!(verify(&ed_hex(&seed), "rekey", "egot1aaa", "egot1zzz", &["b", "k", "e", "c", "m", "1"], &s, pin));
        assert!(!verify(&ed_hex(&seed), "rekey", "egot1aaa", "egot1zzz", &["b", "k", "e", "c", "m", "0"], &s, pin));
        assert!(!verify(&ed_hex(&[12u8; 32]), "rekey", "egot1aaa", "egot1zzz", &["b", "k", "e", "c", "m", "1"], &s, pin));
    }

    #[test]
    fn the_desktop_identity_key_opens_what_the_core_seals() {
        let seed = [2u8; 32];
        let secret = core::x25519_secret(&seed).unwrap();
        let mine = {
            use sha2::{Digest, Sha512};
            let e = Sha512::digest(seed);
            let mut sk = [0u8; 32];
            sk.copy_from_slice(&e[..32]);
            x25519_dalek::StaticSecret::from(sk)
        };
        assert_eq!(secret.to_bytes(), mine.to_bytes());
        let ed = crate::p2p::decode_pubkey32(&ed_hex(&seed)).unwrap();
        let kem = core::kem_public_hex(&seed).unwrap();
        let sealed = core::seal(&ed, Some(&kem), b"{}", [4u8; 32], [5u8; 32], [6u8; 12]).unwrap();
        assert_eq!(core::open(&seed, &sealed.eph_pub, &hex::encode([6u8; 12]), &sealed.ct).as_deref(), Some(&b"{}"[..]));
    }

    #[test]
    fn the_wire_messages_round_trip() {
        let m = P2PMessage::PqRekeyAck { from: "a".into(), to: "b".into(), confirm: "c".into() };
        let s = serde_json::to_string(&m).unwrap();
        assert!(s.contains("\"type\":\"pq_rekey_ack\""));
        assert!(matches!(serde_json::from_str::<P2PMessage>(&s).unwrap(), P2PMessage::PqRekeyAck { .. }));
        let k = P2PMessage::PqKey { from: "a".into(), to: "b".into(), mlkem: "m".into(), dm2: true, ed_sig: "s".into(), dil_pk: String::new(), dil_sig: String::new() };
        let text = serde_json::to_string(&k).unwrap();
        assert!(text.contains("\"type\":\"pq_key\"") && text.contains("\"dm2\":true"));
    }
}
