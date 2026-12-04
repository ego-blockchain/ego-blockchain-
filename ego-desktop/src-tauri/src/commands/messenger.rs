use crate::app::AppState;
use crate::error::EgoDesktopError;
use crate::ledger::{data_dir, Ledger};
use crate::p2p;
use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use once_cell::sync::Lazy;
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use std::fs;
use std::sync::Mutex;
use tauri::{AppHandle, Manager, State};

pub(crate) static CONTACTS_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));

fn contacts_path() -> std::path::PathBuf { data_dir().join("contacts.json") }
fn messages_path() -> std::path::PathBuf { data_dir().join("messages.json") }

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Contact {
    pub address:        String,
    pub name:           String,
    pub ed25519_pubkey: String,
    pub kyber_pubkey:   String,
    pub shared_key_hex: String,
    pub status:         String,
    pub added_at:       i64,
    pub endpoint:       String,
    #[serde(default)]
    pub all_endpoints:  Vec<String>,

    #[serde(default)]
    pub ratchet_send_chain: String,

    #[serde(default)]
    pub ratchet_recv_chain: String,

    #[serde(default)]
    pub ratchet_send_count: u64,

    #[serde(default)]
    pub ratchet_recv_count: u64,

    // Token from the card that started this request, kept so a pending_out
    // request can be re-sent later — the recipient drops requests that don't
    // carry their current token.
    #[serde(default)]
    pub bundle_token: Option<String>,

    #[serde(default)]
    pub last_request_at: i64,

    /// Contact's profile picture as a data URI, pushed to us by them. Empty
    /// falls back to their initial.
    #[serde(default)]
    pub avatar: String,

    /// When `name` last changed (unix seconds): a rename here or on the phone, or the
    /// contact renaming themselves. 0 for names that predate this field. The newest
    /// name wins when the phone and this computer disagree.
    #[serde(default)]
    pub name_at: i64,

    #[serde(default)]
    pub pq: bool,
    #[serde(default)]
    pub peer_mlkem: String,
    #[serde(default)]
    pub prev_key_hex: String,
    #[serde(default)]
    pub prev_recv_chain: String,
    #[serde(default)]
    pub prev_until: i64,
    #[serde(default)]
    pub rekey_root: String,
    #[serde(default)]
    pub rekey_msg: String,
    #[serde(default)]
    pub rekey_sent_at: i64,
    #[serde(default)]
    pub rekey_started: i64,
    #[serde(default)]
    pub pq_key_sent_at: i64,
    #[serde(default)]
    pub pq_key_first: i64,
    #[serde(default)]
    pub peer_dm2: bool,
    #[serde(default)]
    pub told_dm2: u8,
    #[serde(default)]
    pub unverified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub id:           String,
    pub from:         String,
    pub to:           String,
    pub content:      String,
    pub message_type: String,
    pub timestamp:    i64,
    pub outgoing:     bool,
    // Messages stored before this field existed have no "read" key on disk —
    // default them to already-read so upgrading never dumps a false backlog
    // of "unread" messages on the user. Freshly received messages set this
    // explicitly to false.
    #[serde(default = "default_true")]
    pub read:         bool,
    // Only meaningful on outgoing messages: whether the recipient's own
    // ReadReceipt has come back confirming they opened this message. Always
    // false for incoming messages (unused there).
    #[serde(default)]
    pub read_by_recipient: bool,
    // Only meaningful on outgoing messages: whether the recipient's node has actually taken
    // delivery and said so. The tick used to appear the moment a message was handed to the
    // network, which says nothing about whether anyone received it — and offline it was
    // simply wrong. Messages stored before this field existed default to delivered, so
    // upgrading does not strip ticks off history that has plainly arrived.
    #[serde(default = "default_true")]
    pub delivered: bool,
    #[serde(default)]
    pub reply_to: Option<String>,
    #[serde(default)]
    pub reactions: Vec<Reaction>,
    #[serde(default)]
    pub edited_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Reaction {
    pub emoji: String,
    pub from:  String,
}

pub const MSG_REPLY:    &str = "reply";
pub const MSG_REACTION: &str = "reaction";
pub const MSG_EDIT:     &str = "edit";
/// Removes one of the sender's own messages on both sides ("delete for everyone").
pub const MSG_DELETE:   &str = "delete";

/// How long a sender may still edit a message they sent.
pub const EDIT_WINDOW_SECS: i64 = 60 * 60;
/// Slack on the receiving side so an honest edit sent at 59 minutes is not
/// refused because the two machines disagree about the time.
const EDIT_CLOCK_SLACK_SECS: i64 = 5 * 60;

pub const REACTIONS: [&str; 4] = ["like", "dislike", "thanks", "heart"];

#[derive(Deserialize)]
struct ReplyBody  { reply_to: String, text: String }
#[derive(Deserialize)]
struct ReactBody  { target: String, emoji: String, #[serde(default)] remove: bool }
#[derive(Deserialize)]
struct EditBody   { target: String, text: String }
#[derive(Deserialize)]
struct DeleteBody { target: String }

fn default_true() -> bool { true }

pub(crate) fn load_contacts() -> Vec<Contact> {
    let path = contacts_path();
    if let Ok(data) = fs::read_to_string(&path) {
        if let Ok(v) = serde_json::from_str::<Vec<Contact>>(&data) {
            return v;
        }
    }
    Vec::new()
}

pub(crate) fn save_contacts(contacts: &[Contact]) -> Result<(), String> {
    let data = serde_json::to_string_pretty(contacts).map_err(|e| e.to_string())?;
    crate::utils::atomic_write(&contacts_path(), data.as_bytes()).map_err(|e| e.to_string())
}

pub(crate) fn load_messages() -> Vec<Message> {
    let path = messages_path();
    if let Ok(data) = fs::read_to_string(&path) {
        if let Ok(v) = serde_json::from_str::<Vec<Message>>(&data) {
            return v;
        }
    }
    Vec::new()
}

pub(crate) fn save_messages(msgs: &[Message]) -> Result<(), String> {
    let data = serde_json::to_string_pretty(msgs).map_err(|e| e.to_string())?;
    crate::utils::atomic_write(&messages_path(), data.as_bytes()).map_err(|e| e.to_string())
}

fn parse_contact_bundle(
    bundle: &str,
) -> Option<(String, String, String, String, String, Option<String>)> {
    let s = bundle.trim().strip_prefix("egocontact1:")?;
    let parts: Vec<&str> = s.splitn(6, ':').collect();

    if parts.len() >= 5 {
        let addr = parts[0].to_string();

        // New format (v2): addr:ed25519_b64:name_b64:endpoint_b64:token
        // Old format:      addr:ed25519_hex:kyber_hex:name_b64:shared_key_hex[:endpoint_b64]
        // Distinguish by whether parts[1] is valid hex (old) or base64 (new).
        let is_new_format = hex::decode(parts[1]).is_err();

        if is_new_format {
            let ed25519  = parts[1].to_string();
            let name     = STANDARD.decode(parts[2]).ok()
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_else(|| "Unknown".to_string());
            let endpoint = STANDARD.decode(parts[3]).ok()
                .and_then(|b| String::from_utf8(b).ok())
                .filter(|e| !e.is_empty());
            Some((addr, ed25519, String::new(), name, String::new(), endpoint))
        } else {
            let ed25519    = parts[1].to_string();
            let kyber      = parts[2].to_string();
            let name       = STANDARD.decode(parts[3]).ok()
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_else(|| "Unknown".to_string());
            let shared_key = parts[4].to_string();
            let endpoint   = parts.get(5)
                .and_then(|e| STANDARD.decode(e.trim()).ok())
                .and_then(|b| String::from_utf8(b).ok())
                .filter(|e| !e.is_empty());
            Some((addr, ed25519, kyber, name, shared_key, endpoint))
        }
    } else if parts.len() == 4 {
        let addr     = parts[0].to_string();
        let ed25519  = hex::encode(STANDARD.decode(parts[1]).unwrap_or_default());
        let name     = STANDARD.decode(parts[2]).ok()
            .and_then(|b| String::from_utf8(b).ok())
            .unwrap_or_else(|| "Unknown".to_string());
        let endpoint = STANDARD.decode(parts[3].trim()).ok()
            .and_then(|b| String::from_utf8(b).ok())
            .filter(|e| !e.is_empty());
        Some((addr, ed25519, String::new(), name, String::new(), endpoint))
    } else {
        None
    }
}

fn parse_msg_bundle(
    bundle: &str,
) -> Option<(String, String, i64, String, String, String)> {
    let s = bundle.trim().strip_prefix("egomsg1:")?;
    let parts: Vec<&str> = s.splitn(6, ':').collect();
    if parts.len() != 6 { return None; }
    Some((
        parts[0].to_string(),
        parts[1].to_string(),
        parts[2].parse::<i64>().ok()?,
        parts[3].to_string(),
        parts[4].to_string(),
        parts[5].to_string(),
    ))
}

fn init_ratchet_chain(shared_key: &[u8], for_send: bool, my_addr: &str, peer_addr: &str) -> [u8; 32] {
    let lower_is_mine = my_addr < peer_addr;

    let use_chain_1 = lower_is_mine == for_send;
    if use_chain_1 {
        blake3::derive_key("ego ratchet chain-1 v1", shared_key)
    } else {
        blake3::derive_key("ego ratchet chain-2 v1", shared_key)
    }
}

fn ratchet_advance(chain: &[u8; 32]) -> ([u8; 32], [u8; 32]) {
    let msg_key   = blake3::derive_key("ego msg key v1", chain);
    let new_chain = blake3::derive_key("ego chain next v1", chain);
    (msg_key, new_chain)
}

fn derive_send_key_and_seq(contact: &mut Contact, my_addr: &str) -> Result<([u8; 32], u64), String> {
    let shared_bytes = hex::decode(&contact.shared_key_hex)
        .map_err(|_| "Invalid shared key".to_string())?;

    if contact.ratchet_send_chain.is_empty() {
        let chain = init_ratchet_chain(&shared_bytes, true, my_addr, &contact.address);
        contact.ratchet_send_chain = hex::encode(chain);
    }

    let chain_bytes: [u8; 32] = hex::decode(&contact.ratchet_send_chain)
        .map_err(|_| "Bad send chain".to_string())?
        .try_into()
        .map_err(|_| "Bad send chain length".to_string())?;

    let (msg_key, next_chain) = ratchet_advance(&chain_bytes);
    contact.ratchet_send_chain  = hex::encode(next_chain);
    contact.ratchet_send_count += 1;
    let seq = contact.ratchet_send_count;
    Ok((msg_key, seq))
}

fn try_decrypt_ratchet(
    contact:   &mut Contact,
    my_addr:   &str,
    nonce:     &[u8],
    ct:        &[u8],
) -> Option<Vec<u8>> {
    use aes_gcm::aead::Aead;

    let shared_bytes = hex::decode(&contact.shared_key_hex).ok()?;

    if contact.ratchet_recv_chain.is_empty() {
        let chain = init_ratchet_chain(&shared_bytes, false, my_addr, &contact.address);
        contact.ratchet_recv_chain = hex::encode(chain);
    }

    let chain_bytes: [u8; 32] = hex::decode(&contact.ratchet_recv_chain)
        .ok()?.try_into().ok()?;

    const SKIP_WINDOW: u32 = 20;
    let mut chain = chain_bytes;
    for _ in 0..=SKIP_WINDOW {
        let (msg_key, next_chain) = ratchet_advance(&chain);
        let cipher = Aes256Gcm::new_from_slice(&msg_key).ok()?;
        let nonce_obj = Nonce::from_slice(nonce);
        if let Ok(pt) = cipher.decrypt(nonce_obj, ct) {
            contact.ratchet_recv_chain  = hex::encode(next_chain);
            contact.ratchet_recv_count += 1;
            return Some(pt);
        }
        chain = next_chain;
    }
    None
}

pub(crate) const PQ_GRACE_SECS: i64 = 14 * 24 * 3600;

pub(crate) fn contact_signing_bytes(msg: &p2p::P2PMessage, to: &str) -> Option<Vec<u8>> {
    use ego_wallet_core::messenger::{contact_bytes, ContactFields};
    match msg {
        p2p::P2PMessage::ContactRequest { from_addr, from_name, from_ed25519, from_kyber, from_shared_key, from_endpoint, bundle_token, .. } => {
            let token = bundle_token.clone().unwrap_or_default();
            Some(contact_bytes(&ContactFields {
                kind: "request",
                from: from_addr,
                to,
                name: from_name,
                ed25519: from_ed25519,
                kyber: from_kyber,
                shared_key: from_shared_key,
                endpoint: from_endpoint,
                extra: &token,
            }))
        }
        p2p::P2PMessage::ContactResponse { from_addr, from_name, from_ed25519, from_kyber, approved, shared_key, from_endpoint, .. } => {
            Some(contact_bytes(&ContactFields {
                kind: "response",
                from: from_addr,
                to,
                name: from_name,
                ed25519: from_ed25519,
                kyber: from_kyber,
                shared_key,
                endpoint: from_endpoint,
                extra: if *approved { "approved" } else { "declined" },
            }))
        }
        _ => None,
    }
}

pub(crate) fn sign_contact_with(seed: &[u8], mut msg: p2p::P2PMessage, to: &str) -> p2p::P2PMessage {
    let Some(bytes) = contact_signing_bytes(&msg, to) else { return msg };
    let Ok(s) = ego_wallet_core::messenger::sign_both(seed, &bytes) else { return msg };
    let sig = p2p::ContactSig { to: to.to_string(), ed: s.ed, dil_pk: s.dil_pk, dil_sig: s.dil_sig };
    match &mut msg {
        p2p::P2PMessage::ContactRequest { sig: slot, .. } | p2p::P2PMessage::ContactResponse { sig: slot, .. } => *slot = sig,
        _ => {}
    }
    msg
}

fn signed_contact(msg: p2p::P2PMessage, to: &str) -> p2p::P2PMessage {
    match crate::ledger::load_seed().ok().flatten().filter(|s| s.len() >= 32) {
        Some(seed) => sign_contact_with(&seed[..32], msg, to),
        None => msg,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ContactCheck {
    Signed,
    Unsigned,
    Bad(&'static str),
}

pub(crate) fn check_contact(msg: &p2p::P2PMessage, me: &str, pin: Option<[u8; 32]>) -> ContactCheck {
    let (from_addr, from_ed25519, sig) = match msg {
        p2p::P2PMessage::ContactRequest { from_addr, from_ed25519, sig, .. }
        | p2p::P2PMessage::ContactResponse { from_addr, from_ed25519, sig, .. } => (from_addr, from_ed25519, sig),
        _ => return ContactCheck::Bad("not a contact message"),
    };
    if sig.is_empty() {
        return ContactCheck::Unsigned;
    }
    if sig.to != me {
        return ContactCheck::Bad("it is addressed to another wallet");
    }
    let Some(ed) = p2p::decode_pubkey32(from_ed25519) else { return ContactCheck::Bad("its key is unreadable") };
    let Some(bytes) = contact_signing_bytes(msg, &sig.to) else { return ContactCheck::Bad("not a contact message") };
    if !ego_wallet_core::messenger::verify_ed25519(&ed, &bytes, &sig.ed) {
        return ContactCheck::Bad("its Ed25519 signature does not verify");
    }
    let dil = if sig.dil_pk.is_empty() && sig.dil_sig.is_empty() {
        None
    } else {
        let (Ok(pk), Ok(ds)) = (hex::decode(&sig.dil_pk), hex::decode(&sig.dil_sig)) else {
            return ContactCheck::Bad("its Dilithium part is unreadable");
        };
        if !ego_core::dilithium_verify(&pk, &bytes, &ds).unwrap_or(false) {
            return ContactCheck::Bad("its Dilithium signature does not verify");
        }
        Some(pk)
    };
    match (&dil, pin) {
        (Some(pk), Some(p)) if *blake3::hash(pk).as_bytes() != p => return ContactCheck::Bad("its Dilithium key is not the one on chain"),
        (None, Some(_)) => return ContactCheck::Bad("the wallet's Dilithium key is on chain but the message is not signed with it"),
        _ => {}
    }
    let chain = crate::tokenomics::CHAIN_ID as u32;
    let hrp = if chain == 1 { "egot" } else { "ego" };
    let ed_addr = ego_core::EgoAddress::from_public_key_bytes(&ed, chain, ego_core::AddressType::EOA).to_bech32(hrp).unwrap_or_default();
    let dil_addr = dil
        .map(|pk| ego_core::EgoAddress::from_dilithium_pk(&pk, chain, ego_core::AddressType::EOA).to_bech32(hrp).unwrap_or_default())
        .unwrap_or_default();
    if !ed_addr.is_empty() && ed_addr == *from_addr || !dil_addr.is_empty() && dil_addr == *from_addr {
        ContactCheck::Signed
    } else {
        ContactCheck::Bad("the signing key does not own the address it claims")
    }
}

fn scan_chain(start: [u8; 32], nonce: &[u8], ct: &[u8]) -> Option<(Vec<u8>, [u8; 32])> {
    const SKIP_WINDOW: u32 = 20;
    if nonce.len() != 12 {
        return None;
    }
    let mut chain = start;
    for _ in 0..=SKIP_WINDOW {
        let (msg_key, next) = ratchet_advance(&chain);
        let cipher = Aes256Gcm::new_from_slice(&msg_key).ok()?;
        if let Ok(pt) = cipher.decrypt(Nonce::from_slice(nonce), ct) {
            return Some((pt, next));
        }
        chain = next;
    }
    None
}

fn static_open(key_hex: &str, nonce: &[u8], ct: &[u8]) -> Option<Vec<u8>> {
    if nonce.len() != 12 {
        return None;
    }
    let key = hex::decode(key_hex).ok().filter(|k| k.len() == 32)?;
    Aes256Gcm::new_from_slice(&key).ok()?.decrypt(Nonce::from_slice(nonce), ct).ok()
}

pub(crate) fn switch_root(contact: &mut Contact, root: [u8; 32], keep_current: bool, now: i64) {
    if keep_current {
        contact.prev_key_hex = contact.shared_key_hex.clone();
        contact.prev_recv_chain = contact.ratchet_recv_chain.clone();
    }
    contact.shared_key_hex = hex::encode(root);
    contact.ratchet_send_chain.clear();
    contact.ratchet_recv_chain.clear();
    contact.ratchet_send_count = 0;
    contact.ratchet_recv_count = 0;
    contact.prev_until = now + PQ_GRACE_SECS;
    contact.pq = true;
    contact.rekey_root.clear();
    contact.rekey_msg.clear();
    contact.rekey_sent_at = 0;
    contact.rekey_started = 0;
    crate::account_record::changed();
}

fn open_pending(contact: &mut Contact, my_addr: &str, nonce: &[u8], ct: &[u8], now: i64) -> Option<Vec<u8>> {
    if contact.rekey_root.is_empty() {
        return None;
    }
    let root: [u8; 32] = hex::decode(&contact.rekey_root).ok()?.try_into().ok()?;
    let start = init_ratchet_chain(&root, false, my_addr, &contact.address);
    let (pt, next) = scan_chain(start, nonce, ct)?;
    switch_root(contact, root, true, now);
    contact.ratchet_recv_chain = hex::encode(next);
    contact.ratchet_recv_count = 1;
    Some(pt)
}

fn open_prev(contact: &mut Contact, my_addr: &str, nonce: &[u8], ct: &[u8], now: i64) -> Option<Vec<u8>> {
    if contact.prev_key_hex.is_empty() || now > contact.prev_until {
        return None;
    }
    let start: [u8; 32] = if contact.prev_recv_chain.is_empty() {
        init_ratchet_chain(&hex::decode(&contact.prev_key_hex).ok()?, false, my_addr, &contact.address)
    } else {
        hex::decode(&contact.prev_recv_chain).ok()?.try_into().ok()?
    };
    let (pt, next) = scan_chain(start, nonce, ct)?;
    contact.prev_recv_chain = hex::encode(next);
    Some(pt)
}

async fn resolve_endpoint(contact_addr: &str, stored_endpoint: &str) -> String {

    let cache = crate::p2p::load_peer_cache();
    if let Some(entry) = cache.iter().find(|p| p.address == contact_addr) {
        if !entry.endpoint.is_empty() {
            let cache_is_better = entry.endpoint.contains("/p2p-circuit")
                || !stored_endpoint.contains("/p2p-circuit");
            if cache_is_better && entry.endpoint != stored_endpoint {
                eprintln!(
                    "[Messenger] Cache: fresher endpoint for {}: {}",
                    contact_addr, entry.endpoint
                );
                let fresh = entry.endpoint.clone();
                {
                    let _cg = CONTACTS_LOCK.lock().unwrap();
                    let mut contacts = load_contacts();
                    if let Some(c) = contacts.iter_mut().find(|c| c.address == contact_addr) {
                        c.endpoint = fresh.clone();
                        let _ = save_contacts(&contacts);
                    }
                }
                return fresh;
            }
        }
    }

    stored_endpoint.to_string()
}

pub fn is_control_type(t: &str) -> bool {
    t == MSG_REACTION || t == MSG_EDIT || t == MSG_DELETE
}

/// Remove a message its sender asked to delete for everyone. Only the sender's own
/// messages go; one that's already gone (cleared, or deleted here first) is no error.
fn apply_delete(target: &str, who: &str) -> Result<bool, String> {
    let mut msgs = load_messages();
    if !remove_own(&mut msgs, target, who) {
        return Ok(false);
    }
    save_messages(&msgs).map_err(|e| e.to_string())?;
    Ok(true)
}

fn remove_own(msgs: &mut Vec<Message>, target: &str, who: &str) -> bool {
    let before = msgs.len();
    msgs.retain(|m| !(m.id == target && m.from == who));
    msgs.len() != before
}

/// Toggle one person's reaction on one message. Returns whether anything changed,
/// so a repeated delivery of the same reaction does not redraw the conversation.
fn apply_reaction(target: &str, who: &str, emoji: &str, remove: bool) -> Result<bool, String> {
    if !REACTIONS.contains(&emoji) {
        return Err(format!("Unknown reaction {emoji}"));
    }
    let mut msgs = load_messages();
    let m = msgs.iter_mut().find(|m| m.id == target)
        .ok_or_else(|| "No such message".to_string())?;
    let at = m.reactions.iter().position(|r| r.from == who && r.emoji == emoji);
    match (at, remove) {
        (Some(i), true)  => { m.reactions.remove(i); }
        (None,    false) => { m.reactions.push(Reaction { emoji: emoji.to_string(), from: who.to_string() }); }
        _ => return Ok(false),
    }
    save_messages(&msgs).map_err(|e| e.to_string())?;
    Ok(true)
}

/// Replace the text of a message its sender already sent. Only the sender may edit
/// it, and only inside the window: without that check on this side, anyone could
/// rewrite what the other person has already read, at any point in the future.
fn apply_edit(target: &str, who: &str, text: &str, now: i64) -> Result<bool, String> {
    let mut msgs = load_messages();
    let m = msgs.iter_mut().find(|m| m.id == target)
        .ok_or_else(|| "No such message".to_string())?;
    if m.from != who {
        return Err("Only the sender can edit a message".into());
    }
    if now - m.timestamp > EDIT_WINDOW_SECS + EDIT_CLOCK_SLACK_SECS {
        return Err("Edit window has closed".into());
    }
    if m.content == text {
        return Ok(false);
    }
    m.content   = text.to_string();
    m.edited_at = Some(now);
    save_messages(&msgs).map_err(|e| e.to_string())?;
    Ok(true)
}

pub(crate) fn receive_message_inner(bundle: &str, seq: u64) -> Result<(Message, bool), String> {
    let (from, to, ts, mtype, nonce_hex, ct_hex) = parse_msg_bundle(bundle)
        .ok_or_else(|| "Invalid message bundle — must start with egomsg1:".to_string())?;

    let now_ts               = chrono::Utc::now().timestamp();
    const MAX_AGE_SECS: i64  = 24 * 60 * 60;
    const MAX_FUTURE_SECS: i64 = 5 * 60;

    if ts > now_ts + MAX_FUTURE_SECS {
        return Err("Message timestamp is more than 5 minutes in the future".into());
    }
    if now_ts - ts > MAX_AGE_SECS {
        return Err("Message is older than 24 hours and has been rejected".into());
    }

    let nonce_bytes = hex::decode(&nonce_hex).map_err(|_| "Bad nonce".to_string())?;
    let ct_bytes    = hex::decode(&ct_hex).map_err(|_| "Bad ciphertext".to_string())?;

    let my_addr = crate::ledger::Ledger::load().address;

    if is_blocked(&from) {
        return Err("Sender is blocked".into());
    }

    let _cg = CONTACTS_LOCK.lock().unwrap();
    let mut contacts = load_contacts();
    let contact_pos = contacts.iter().position(|c| c.address == from)
        .ok_or_else(|| "Sender not found in contacts".to_string())?;

    let (content, ratchet_ok) = {
        let contact = &mut contacts[contact_pos];

        let (pt, ratchet_ok) = if let Some(pt) = try_decrypt_ratchet(contact, &my_addr, &nonce_bytes, &ct_bytes) {

            if seq > 0 && seq > contact.ratchet_recv_count {
                if seq > contact.ratchet_recv_count + 1 {
                    eprintln!(
                        "[Messenger] Seq gap from {}: expected ≤{}, got {}",
                        &from[..from.len().min(12)],
                        contact.ratchet_recv_count + 1,
                        seq
                    );
                }
                contact.ratchet_recv_count = seq;
            }
            (pt, true)
        } else if let Some(pt) = open_pending(contact, &my_addr, &nonce_bytes, &ct_bytes, now_ts) {
            eprintln!("[Messenger] {} answered on the post-quantum key; switched", &from[..from.len().min(12)]);
            (pt, true)
        } else if let Some(pt) = open_prev(contact, &my_addr, &nonce_bytes, &ct_bytes, now_ts) {
            (pt, true)
        } else {
            let pt = static_open(&contact.shared_key_hex, &nonce_bytes, &ct_bytes)
                .or_else(|| {
                    (now_ts <= contact.prev_until)
                        .then(|| static_open(&contact.prev_key_hex, &nonce_bytes, &ct_bytes))
                        .flatten()
                })
                .ok_or_else(|| "Decryption failed (ratchet and static key both failed)".to_string())?;
            (pt, false)
        };
        let text = String::from_utf8(pt)
            .map_err(|_| "Decrypted bytes are not valid UTF-8".to_string())?;
        (text, ratchet_ok)
    };

    if ratchet_ok {

        let _ = save_contacts(&contacts);
    }

    let id = format!("{}-{}", ts, &nonce_hex[..8]);

    // A reaction or an edit is not a message in its own right: it changes one that
    // already arrived. Apply it to the stored conversation and hand the caller a
    // marker it can recognise, so no receipt and no notification are raised for it.
    if is_control_type(&mtype) {
        let applied = if mtype == MSG_REACTION {
            serde_json::from_str::<ReactBody>(&content)
                .map_err(|_| "Malformed reaction".to_string())
                .and_then(|b| apply_reaction(&b.target, &from, &b.emoji, b.remove))
        } else if mtype == MSG_DELETE {
            serde_json::from_str::<DeleteBody>(&content)
                .map_err(|_| "Malformed delete".to_string())
                .and_then(|b| apply_delete(&b.target, &from))
        } else {
            serde_json::from_str::<EditBody>(&content)
                .map_err(|_| "Malformed edit".to_string())
                .and_then(|b| apply_edit(&b.target, &from, &b.text, ts))
        }?;
        let marker = Message {
            id, from: from.clone(), to, content: String::new(),
            message_type: mtype, timestamp: ts, outgoing: false,
            read: true, read_by_recipient: false, delivered: true,
            reply_to: None, reactions: Vec::new(), edited_at: None,
        };
        return Ok((marker, applied));
    }

    // A reply carries the id it answers alongside its text. Unwrap it into an
    // ordinary text message so nothing downstream has to know the wire shape.
    let (content, reply_to, mtype) = if mtype == MSG_REPLY {
        match serde_json::from_str::<ReplyBody>(&content) {
            Ok(b)  => (b.text, Some(b.reply_to), "text".to_string()),
            Err(_) => (content, None, "text".to_string()),
        }
    } else {
        (content, None, mtype)
    };

    let msg = Message {
        id,
        from:         from.clone(),
        to,
        content,
        message_type: mtype,
        timestamp:    ts,
        outgoing:     false,
        read:         false,
        read_by_recipient: false,
        delivered:    false,
        reply_to,
        reactions:    Vec::new(),
        edited_at:    None,
    };

    let mut msgs = load_messages();
    let is_new = !msgs.iter().any(|m| m.id == msg.id);
    if is_new {
        msgs.push(msg.clone());
        save_messages(&msgs).map_err(|e| e.to_string())?;
    }
    Ok((msg, is_new))
}

#[tauri::command]
pub async fn get_my_contact_bundle(
    state: State<'_, AppState>,
    my_name: Option<String>,
) -> Result<String, EgoDesktopError> {
    let keypair = state.get_keypair()
        .ok_or_else(|| EgoDesktopError::WalletError("Wallet not initialized".into()))?;

    let my_name     = resolve_my_name(my_name);
    let ledger      = Ledger::load();
    let my_addr     = ledger.address.clone();
    let ed25519_b64 = STANDARD.encode(keypair.ed25519_public_key().as_bytes());

    // Prefer a relay circuit (works across NAT); fall back to whatever the swarm
    // has (public IP or LAN IP). Both are valid endpoints — LAN works fine for
    // same-machine / local-network testing. Only block if the swarm isn't
    // running at all (truly empty endpoint).
    let current = p2p::get_public_endpoint().await;
    let public_endpoint = if current.contains("/p2p-circuit") {
        current
    } else if !current.is_empty() {
        current
    } else {
        p2p::wait_for_public_endpoint(5).await
    };
    if public_endpoint.is_empty() {
        return Err(EgoDesktopError::InvalidInput(
            "P2P network not started yet — please wait a few seconds and try again.".into(),
        ));
    }
    Ok(contact_card(&my_addr, &ed25519_b64, &my_name, &public_endpoint, &ensure_bundle_token()))
}

pub(crate) fn ensure_bundle_token() -> String {
    let mut l = Ledger::load();
    if l.bundle_token.is_empty() {
        let mut bytes = [0u8; 16];
        OsRng.fill_bytes(&mut bytes);
        l.bundle_token = hex::encode(bytes);
        let _ = l.save();
    }
    l.bundle_token
}

pub(crate) fn contact_card(addr: &str, ed25519_b64: &str, name: &str, endpoint: &str, token: &str) -> String {
    format!(
        "egocontact1:{}:{}:{}:{}:{}",
        addr,
        ed25519_b64,
        STANDARD.encode(name.as_bytes()),
        STANDARD.encode(endpoint.as_bytes()),
        token
    )
}

/// Revoke the current contact bundle by rotating the token.
/// All pending-in requests are cleared. Existing approved contacts are unaffected.
#[tauri::command]
pub async fn revoke_contact_bundle() -> Result<String, EgoDesktopError> {
    let mut ledger = Ledger::load();
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    ledger.bundle_token = hex::encode(bytes);
    ledger.save().map_err(EgoDesktopError::FileSystemError)?;

    // Clear all pending_in requests — they used the old bundle
    {
        let _cg = CONTACTS_LOCK.lock().unwrap();
        let mut contacts = load_contacts();
        contacts.retain(|c| c.status != "pending_in");
        let _ = save_contacts(&contacts);
    }

    crate::account_record::changed();
    Ok(ledger.bundle_token)
}

#[tauri::command]
pub async fn import_contact(
    _app: AppHandle,
    state: State<'_, AppState>,
    bundle: String,
    my_name: Option<String>,
) -> Result<Contact, EgoDesktopError> {
    let my_name = resolve_my_name(my_name);
    let (addr, ed25519, kyber, name, _bundle_key, endpoint_opt) =
        parse_contact_bundle(&bundle).ok_or_else(|| {
            EgoDesktopError::InvalidInput(
                "Invalid contact bundle — must start with egocontact1:".into(),
            )
        })?;

    let ed25519_for_seal = ed25519.clone();

    // Extract bundle token from 5th field (if present) to forward in ContactRequest
    let bundle_token: Option<String> = bundle.trim()
        .strip_prefix("egocontact1:")
        .and_then(|s| s.splitn(6, ':').nth(4))
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());

    let ledger  = Ledger::load();
    let my_addr = ledger.address.clone();

    if addr == my_addr {
        return Err(EgoDesktopError::InvalidInput("Cannot add yourself as a contact".into()));
    }

    let endpoint = endpoint_opt.unwrap_or_default();

    let keypair        = state.get_keypair()
        .ok_or_else(|| EgoDesktopError::WalletError("Wallet not initialized".into()))?;
    let my_ed25519_hex = hex::encode(keypair.ed25519_public_key().as_bytes());
    let my_kyber_hex   = hex::encode(keypair.kyber_public_key().as_bytes());

    // Duplicate check (pre-lock, fast path)
    {
        let contacts = load_contacts();
        if let Some(existing) = contacts.iter().find(|c| c.address == addr) {
            if existing.status == "pending_out" {
                return Err(EgoDesktopError::InvalidInput(
                    "A contact request to this address is already pending.".into(),
                ));
            }
            if existing.status == "approved" {
                return Err(EgoDesktopError::InvalidInput(
                    "This contact is already in your list.".into(),
                ));
            }
        }
    }

    let mut key_bytes = [0u8; 32];
    OsRng.fill_bytes(&mut key_bytes);
    let shared_key_hex = hex::encode(key_bytes);

    // Await outside the lock — no I/O while holding CONTACTS_LOCK.
    let current     = p2p::get_public_endpoint().await;
    let my_endpoint = if current.contains("/p2p-circuit") {
        current
    } else {
        p2p::wait_for_public_endpoint(3).await
    };

    // Save the contact FIRST — so it persists even if P2P delivery fails.
    // Re-check for duplicates inside the lock to close the TOCTOU window.
    let contact = {
        let _cg = CONTACTS_LOCK.lock().unwrap();
        let mut contacts = load_contacts();
        if let Some(existing) = contacts.iter().find(|c| c.address == addr) {
            if existing.status == "pending_out" || existing.status == "approved" {
                return Err(EgoDesktopError::InvalidInput(
                    "This contact is already in your list.".into(),
                ));
            }
        }
        let contact = Contact {
            address:            addr.clone(),
            name,
            ed25519_pubkey:     ed25519,
            kyber_pubkey:       kyber,
            shared_key_hex:     shared_key_hex.clone(),
            status:             "pending_out".to_string(),
            added_at:           chrono::Utc::now().timestamp(),
            endpoint:           endpoint.clone(),
            all_endpoints:      Vec::new(),
            ratchet_send_chain: String::new(),
            ratchet_recv_chain: String::new(),
            ratchet_send_count: 0,
            ratchet_recv_count: 0,
            bundle_token:       bundle_token.clone(),
            avatar:             String::new(),
            last_request_at:    chrono::Utc::now().timestamp(),
            name_at:            0,
            ..Default::default()
        };
        contacts.push(contact.clone());
        save_contacts(&contacts).map_err(EgoDesktopError::FileSystemError)?;
        contact
    };

    let request = p2p::P2PMessage::ContactRequest {
        from_addr:       my_addr.clone(),
        from_name:       my_name.trim().to_string(),
        from_ed25519:    my_ed25519_hex,
        from_kyber:      my_kyber_hex,
        from_shared_key: shared_key_hex,
        from_endpoint:   my_endpoint,
        bundle_token,
        sig:             Default::default(),
    };
    let request = signed_contact(request, &addr);
    if endpoint.is_empty() {
        deposit_in_relay_inbox(&my_addr, &addr, &request).await;
    } else if let Err(e) = p2p::send_message(&endpoint, &request).await {
        eprintln!("[Messenger] ContactRequest delivery deferred for {}: {}", addr, e);
        // Deposit in SOVRAN's inbox (addr = recipient), not our own.
        deposit_in_relay_inbox(&my_addr, &addr, &request).await;
    }
    // Always gossip a sealed copy too. Direct delivery can report success and
    // still be dropped on arrival (revoked token, older build), and the DHT
    // record may never land anywhere the recipient queries — while a duplicate
    // costs nothing, since the handler ignores requests from a known contact.
    if !p2p::gossip_sealed_dm(&addr, &ed25519_for_seal, &request).await {
        eprintln!("[Messenger] No usable identity key for {} — gossip fallback skipped", addr);
    }

    Ok(contact)
}

#[tauri::command]
pub async fn approve_contact_request(
    state: State<'_, AppState>,
    contact_addr: String,
    my_name: Option<String>,
) -> Result<Contact, EgoDesktopError> {
    let my_name = resolve_my_name(my_name);
    let keypair = state.get_keypair()
        .ok_or_else(|| EgoDesktopError::WalletError("Wallet not initialized".into()))?;

    let ledger      = Ledger::load();
    let my_addr     = ledger.address.clone();
    let ed25519_hex = hex::encode(keypair.ed25519_public_key().as_bytes());
    let kyber_hex   = hex::encode(keypair.kyber_public_key().as_bytes());

    let (shared_key_hex, peer_endpoint, contact) = {
        let _cg = CONTACTS_LOCK.lock().unwrap();
        let mut contacts = load_contacts();
        let pos = contacts.iter().position(|c| c.address == contact_addr && c.status == "pending_in")
            .ok_or_else(|| EgoDesktopError::NotFound("No pending request from this address".into()))?;
        let shared_key_hex = contacts[pos].shared_key_hex.clone();
        let peer_endpoint  = contacts[pos].endpoint.clone();
        contacts[pos].status = "approved".to_string();
        let contact = contacts[pos].clone();
        save_contacts(&contacts).map_err(EgoDesktopError::FileSystemError)?;
        (shared_key_hex, peer_endpoint, contact)
    };

    let my_endpoint = p2p::get_public_endpoint().await;
    let response = p2p::P2PMessage::ContactResponse {
        from_addr:     my_addr.clone(),
        from_name:     my_name.trim().to_string(),
        from_ed25519:  ed25519_hex,
        from_kyber:    kyber_hex,
        approved:      true,
        shared_key:    shared_key_hex,
        from_endpoint: my_endpoint.clone(),
        sig:           Default::default(),
    };
    let response = signed_contact(response, &contact_addr);

    if !peer_endpoint.is_empty() {
        let resolved_peer_ep = resolve_endpoint(&contact_addr, &peer_endpoint).await;
        if let Err(e) = p2p::send_message(&resolved_peer_ep, &response).await {
            eprintln!("[P2P] Could not notify requester of approval directly: {}", e);
        }

        if !my_endpoint.is_empty() {
            let registry  = crate::ledger::load_registry();
            let active_id = crate::ledger::get_active_wallet_id();
            let my_name_str = registry.wallets.iter()
                .find(|w| w.id == active_id)
                .map(|w| w.name.clone())
                .unwrap_or_else(|| my_name.trim().to_string());
            let (dil_hex, vrf_hex) = p2p::current_wallet_announce_keys();
            let endpoints = vec![my_endpoint.clone()];
            let coverage_score = crate::poc::my_coverage_score();
            let staked_amount  = crate::ledger::Ledger::load().staked_amount;
            let machine_id = crate::commands::coverage::get_machine_id_cached();
            let signature = p2p::sign_peer_announce(
                &my_addr,
                &my_endpoint,
                &endpoints,
                coverage_score,
                &dil_hex,
                &vrf_hex,
                staked_amount,
                crate::ledger::GENESIS_HASH,
                &machine_id,
            );
            let announce = p2p::P2PMessage::PeerAnnounce {
                address:   my_addr.clone(),
                name:      my_name_str,
                endpoint:  my_endpoint.clone(),
                endpoints,
                city:      None,
                country:   None,
                lat:       None,
                lon:       None,
                coverage_score,
                dilithium_pubkey: dil_hex,
                vrf_pubkey: vrf_hex,
                staked_amount,
                genesis_hash: crate::ledger::GENESIS_HASH.to_string(),
                signature,
                machine_id,
                app_version: env!("CARGO_PKG_VERSION").to_string(),
            };
            if let Err(e) = p2p::send_message(&resolved_peer_ep, &announce).await {
                eprintln!("[P2P] Could not send PeerAnnounce after approval: {}", e);
            }
        }
    }

    // Always deposit to relay mailbox so the requester receives the approval
    // even if they were offline or direct delivery was unreliable.
    // Deposit in CONTACT's inbox (contact_addr = recipient), not our own.
    deposit_in_relay_inbox(&my_addr, &contact_addr, &response).await;
    // …and a sealed copy over gossip, which is the only path that survives both
    // sides being NAT'd behind the relay.
    if !p2p::gossip_sealed_dm(&contact_addr, &contact.ed25519_pubkey, &response).await {
        eprintln!("[Messenger] No usable identity key for {} — approval gossip skipped", contact_addr);
    }

    // Now that they're approved, send our picture so they see it immediately
    // rather than an initial until we next change it.
    let avatar = Ledger::load().avatar;
    if !avatar.is_empty() {
        tokio::spawn(async move { broadcast_profile(avatar).await; });
    }

    Ok(contact)
}

/// Answer a contact request from somebody this wallet already has approved.
///
/// The two sides can fall out of step: they delete the contact, or reinstall, or move to a
/// new device, and then ask again. Their side sits on "pending" waiting for an answer, while
/// this side sees a contact it already has and says nothing — so the pair can never be
/// re-established without this wallet also deleting and starting over.
///
/// Nothing new is granted here. The contact was already approved, the shared key is the one
/// already agreed, and the reply only tells them what this side already believed.
pub async fn reconfirm_contact(contact_addr: &str) {
    let Some(keypair) = crate::app::global_app_state().get_keypair() else { return };
    let my_addr = Ledger::load().address;
    if my_addr.is_empty() {
        return;
    }

    let (shared_key_hex, peer_ed25519) = {
        let _cg = CONTACTS_LOCK.lock().unwrap();
        let contacts = load_contacts();
        let Some(c) = contacts.iter().find(|c| c.address == contact_addr && c.status == "approved")
        else {
            return;
        };
        if c.pq {
            eprintln!("[Messenger] {contact_addr} asked again, but the pair already moved to a post-quantum key; not re-sending it");
            return;
        }
        (c.shared_key_hex.clone(), c.ed25519_pubkey.clone())
    };

    let response = p2p::P2PMessage::ContactResponse {
        from_addr:     my_addr.clone(),
        from_name:     my_display_name(),
        from_ed25519:  hex::encode(keypair.ed25519_public_key().key_data),
        from_kyber:    hex::encode(keypair.kyber_public_key().as_bytes()),
        approved:      true,
        shared_key:    shared_key_hex,
        from_endpoint: p2p::get_public_endpoint().await,
        sig:           Default::default(),
    };
    let response = signed_contact(response, contact_addr);

    eprintln!("[Messenger] {contact_addr} asked again — re-confirming a contact we already hold");
    deposit_in_relay_inbox(&my_addr, contact_addr, &response).await;
    if !peer_ed25519.is_empty() {
        p2p::gossip_sealed_dm(contact_addr, &peer_ed25519, &response).await;
        p2p::sideband_sealed_dm(contact_addr, &peer_ed25519, &response).await;
    }
}

#[tauri::command]
pub async fn decline_contact_request(
    state: State<'_, AppState>,
    contact_addr: String,
    my_name: Option<String>,
) -> Result<(), EgoDesktopError> {
    let my_name = resolve_my_name(my_name);
    let keypair = state.get_keypair()
        .ok_or_else(|| EgoDesktopError::WalletError("Wallet not initialized".into()))?;

    let ledger      = Ledger::load();
    let my_addr     = ledger.address.clone();
    let ed25519_hex = hex::encode(keypair.ed25519_public_key().as_bytes());
    let kyber_hex   = hex::encode(keypair.kyber_public_key().as_bytes());

    let (shared_key_hex, peer_endpoint, peer_ed25519) = {
        let _cg = CONTACTS_LOCK.lock().unwrap();
        let mut contacts = load_contacts();
        let pos = contacts.iter().position(|c| c.address == contact_addr && c.status == "pending_in")
            .ok_or_else(|| EgoDesktopError::NotFound("No pending request from this address".into()))?;
        let shared_key_hex = contacts[pos].shared_key_hex.clone();
        let peer_endpoint  = contacts[pos].endpoint.clone();
        let peer_ed25519   = contacts[pos].ed25519_pubkey.clone();
        contacts.remove(pos);
        save_contacts(&contacts).map_err(EgoDesktopError::FileSystemError)?;
        (shared_key_hex, peer_endpoint, peer_ed25519)
    };

    let response = p2p::P2PMessage::ContactResponse {
        from_addr:     my_addr,
        from_name:     my_name.trim().to_string(),
        from_ed25519:  ed25519_hex,
        from_kyber:    kyber_hex,
        approved:      false,
        shared_key:    shared_key_hex,
        from_endpoint: String::new(),
        sig:           Default::default(),
    };
    let response = signed_contact(response, &contact_addr);
    if !peer_endpoint.is_empty() {
        if let Err(e) = p2p::send_message(&peer_endpoint, &response).await {
            eprintln!("[P2P] Could not send decline notice: {}", e);
        }
    }
    // Gossip it as well, so the requester stops waiting even when there is no
    // dialable endpoint back to them.
    p2p::gossip_sealed_dm(&contact_addr, &peer_ed25519, &response).await;

    Ok(())
}

/// Re-send outgoing contact requests that are still unanswered.
///
/// A first attempt can vanish without any error surfacing: the recipient may
/// have been offline, the relay may have dropped the circuit dial at capacity,
/// the DHT record may never have landed on a peer they later query, or the
/// request may have been delivered and then discarded on arrival. Without a
/// retry the contact sits at "Waiting for approval" forever and the only way
/// out is re-importing the card.
pub async fn resend_pending_contact_requests() {
    const RETRY_INTERVAL_SECS: i64 = 120;
    const GIVE_UP_AFTER_SECS:  i64 = 7 * 24 * 3600;

    let now = chrono::Utc::now().timestamp();
    let pending: Vec<Contact> = load_contacts()
        .into_iter()
        .filter(|c| c.status == "pending_out")
        .filter(|c| now - c.added_at < GIVE_UP_AFTER_SECS)
        .filter(|c| now - c.last_request_at.max(c.added_at) >= RETRY_INTERVAL_SECS)
        .collect();
    if pending.is_empty() {
        return;
    }

    let Some(keypair) = crate::app::global_app_state().get_keypair() else { return };
    let my_addr = Ledger::load().address;
    if my_addr.is_empty() {
        return;
    }

    let registry  = crate::ledger::load_registry();
    let active_id = crate::ledger::get_active_wallet_id();
    let my_name = registry.wallets.iter()
        .find(|w| w.id == active_id)
        .map(|w| w.name.clone())
        .unwrap_or_else(|| "Ego User".to_string());

    let my_ed25519_hex = hex::encode(keypair.ed25519_public_key().as_bytes());
    let my_kyber_hex   = hex::encode(keypair.kyber_public_key().as_bytes());
    let my_endpoint    = p2p::get_public_endpoint().await;

    for contact in pending {
        let request = p2p::P2PMessage::ContactRequest {
            from_addr:       my_addr.clone(),
            from_name:       my_name.clone(),
            from_ed25519:    my_ed25519_hex.clone(),
            from_kyber:      my_kyber_hex.clone(),
            from_shared_key: contact.shared_key_hex.clone(),
            from_endpoint:   my_endpoint.clone(),
            bundle_token:    contact.bundle_token.clone(),
            sig:             Default::default(),
        };
        let request = signed_contact(request, &contact.address);

        if contact.endpoint.is_empty() {
            deposit_in_relay_inbox(&my_addr, &contact.address, &request).await;
        } else {
            let ep = resolve_endpoint(&contact.address, &contact.endpoint).await;
            if let Err(e) = p2p::send_message(&ep, &request).await {
                eprintln!("[Messenger] Retry of contact request to {} failed: {}", contact.address, e);
                deposit_in_relay_inbox(&my_addr, &contact.address, &request).await;
            }
        }
        p2p::gossip_sealed_dm(&contact.address, &contact.ed25519_pubkey, &request).await;
        eprintln!("[Messenger] Re-sent contact request to {}", contact.address);

        {
            let _cg = CONTACTS_LOCK.lock().unwrap();
            let mut all = load_contacts();
            if let Some(c) = all.iter_mut()
                .find(|c| c.address == contact.address && c.status == "pending_out")
            {
                c.last_request_at = now;
                let _ = save_contacts(&all);
            }
        }
    }
}

#[tauri::command]
pub async fn get_contacts() -> Result<Vec<Contact>, EgoDesktopError> {
    Ok(load_contacts())
}

/// Encrypt and deliver a chat message.
/// FIX: resolves the peer's latest endpoint from the relay cache before

#[tauri::command]
pub async fn send_message(
    app: AppHandle,
    state: State<'_, AppState>,
    contact_addr: String,
    content: String,
    message_type: String,
    reply_to: Option<String>,
) -> Result<(), EgoDesktopError> {
    let ledger   = Ledger::load();
    let my_addr  = ledger.address.clone();

    // ── Phase 4: ratchet — load contacts mutably to advance the send chain ────
    // Hold CONTACTS_LOCK so ratchet send-chain advance doesn't race with

    let _cg = CONTACTS_LOCK.lock().unwrap();
    let mut contacts = load_contacts();
    let contact_pos = contacts.iter().position(|c| c.address == contact_addr && c.status == "approved")
        .ok_or_else(|| EgoDesktopError::NotFound("Contact not found or not approved".into()))?;

    let (enc_key_bytes, send_seq) = derive_send_key_and_seq(&mut contacts[contact_pos], &my_addr)
        .map_err(EgoDesktopError::CryptoError)?;

    let cipher = Aes256Gcm::new_from_slice(&enc_key_bytes)
        .map_err(|_| EgoDesktopError::CryptoError("Bad key length".into()))?;

    let mut nonce_bytes = [0u8; 12];
    OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);

    // A reply travels as its own wire type carrying the id it answers. Locally it
    // is stored as ordinary text with that id beside it, so only the wire knows
    // about the wrapper.
    let (wire_content, wire_type) = match reply_to.as_deref() {
        Some(target) => (
            serde_json::json!({ "reply_to": target, "text": content }).to_string(),
            MSG_REPLY.to_string(),
        ),
        None => (content.clone(), message_type.clone()),
    };

    let ct = cipher.encrypt(nonce, wire_content.as_bytes())
        .map_err(|e| EgoDesktopError::CryptoError(e.to_string()))?;

    let ts        = chrono::Utc::now().timestamp();
    let nonce_hex = hex::encode(nonce_bytes);
    let ct_hex    = hex::encode(&ct);
    let bundle    = format!(
        "egomsg1:{}:{}:{}:{}:{}:{}",
        my_addr, contact_addr, ts, wire_type, nonce_hex, ct_hex
    );

    let stored_endpoint = contacts[contact_pos].endpoint.clone();
    let shared_key_hex  = contacts[contact_pos].shared_key_hex.clone();
    let all_endpoints   = contacts[contact_pos].all_endpoints.clone();
    let contact_ed25519 = contacts[contact_pos].ed25519_pubkey.clone();

    save_contacts(&contacts).map_err(EgoDesktopError::FileSystemError)?;
    drop(_cg);

    let is_file_bundle  = message_type == "file_bundle";
    let raw_content     = content.clone();

    let mut msgs = load_messages();
    if !is_control_type(&message_type) {
    // The other person's iPhone shows an alert even while Ego Wallet is closed.
    crate::push_alerts::message_sent(
        contact_addr.clone(), format!("{}-{}", ts, &nonce_hex[..8]), content.clone(), is_file_bundle, shared_key_hex,
    );
    msgs.push(Message {
        id:           format!("{}-{}", ts, &nonce_hex[..8]),
        from:         my_addr.clone(),
        to:           contact_addr.clone(),
        content,
        message_type,
        timestamp:    ts,
        outgoing:     true,
        read:         true,
        read_by_recipient: false,
        delivered:    false,
        reply_to,
        reactions:    Vec::new(),
        edited_at:    None,
    });
    save_messages(&msgs).map_err(EgoDesktopError::FileSystemError)?;
    }

    let _ = app.emit_all("ego://message-sent", serde_json::json!({ "to": contact_addr }));
    let contact_addr_key = contact_addr.clone();
    let plain_link = raw_content.starts_with("egoshare1:");
    let key_to_push = move |file: &crate::ledger::StoredFile| {
        if plain_link { hex::encode(crate::ledger::unprotect_key_bytes(&file.key_nonce_hex)) } else { String::new() }
    };
    tokio::spawn(async move {

        if is_file_bundle {
            let parts: Vec<&str> = raw_content.splitn(5, ':').collect();
            if parts.len() >= 2 {
                let cid    = parts[1].to_string();
                let ledger = crate::ledger::Ledger::load();
                if let Some(file) = ledger.stored_files.iter().find(|f| f.cid == cid).cloned() {
                    let push_key = key_to_push(&file);

                    if cid.starts_with("egomfd1") {

                        if let Ok(manifest) = crate::blocks::load_manifest(&cid) {
                            if let Ok(manifest_json) = serde_json::to_string(&manifest) {
                                let manifest_msg = p2p::P2PMessage::ManifestData {
                                    manifest_cid:  cid.clone(),
                                    manifest_json,
                                    key_hex64:     push_key.clone(),
                                    file_name:     file.name.clone(),
                                    from_addr:     my_addr.clone(),
                                };
                                crate::commands::outbox::enqueue(
                                    &contact_addr_key, &stored_endpoint, &manifest_msg
                                );
                                eprintln!("[EgoSafe] ManifestData queued in outbox for {} ({} blocks)",
                                    contact_addr_key, manifest.blocks.len());
                            }
                        }
                    } else if !file.local_path.is_empty() && !file.local_path.starts_with("sender:") {

                        match std::fs::read(&file.local_path) {
                            Ok(enc_bytes) => {
                                const OUTBOX_FILE_LIMIT: usize = 3 * 1024 * 1024;
                                if enc_bytes.len() <= OUTBOX_FILE_LIMIT {
                                    use base64::Engine as _;
                                    let enc_data_b64 = base64::engine::general_purpose::STANDARD
                                        .encode(&enc_bytes);
                                    let file_data = p2p::P2PMessage::FileData {
                                        cid:           cid.clone(),
                                        enc_data_b64,
                                        file_name:     file.name.clone(),
                                        key_nonce_hex: push_key.clone(),
                                    };
                                    crate::commands::outbox::enqueue(
                                        &contact_addr_key, &stored_endpoint, &file_data
                                    );
                                    eprintln!("[EgoSafe] FileData ({} bytes) queued in outbox for {}",
                                        enc_bytes.len(), contact_addr_key);
                                } else {
                                    eprintln!("[EgoSafe] File too large for outbox ({} bytes) — direct delivery + FileRequest pull only",
                                        enc_bytes.len());
                                }
                            }
                            Err(e) => eprintln!("[EgoSafe] Cannot read file for outbox: {}", e),
                        }
                    }
                }
            }
        }

        let p2p_msg = p2p::P2PMessage::ChatMessage { bundle, seq: send_seq };
        tokio::spawn(crate::phone_mail::mirror(p2p_msg.clone()));
        if stored_endpoint.is_empty() {
            eprintln!("[Messenger] No endpoint for {} — queued in outbox + DHT inbox + gossip + local link", contact_addr_key);
            crate::commands::outbox::enqueue(&contact_addr_key, "", &p2p_msg);
            deposit_in_relay_inbox(&my_addr, &contact_addr_key, &p2p_msg).await;
            p2p::gossip_sealed_dm(&contact_addr_key, &contact_ed25519, &p2p_msg).await;
            // Every route above needs the internet. This one does not: the envelope goes out
            // on the local segment, where the person may simply be sitting in the same room.
            // It is sealed, so anyone who picks it up and is not the addressee carries it
            // without being able to read it.
            p2p::sideband_sealed_dm(&contact_addr_key, &contact_ed25519, &p2p_msg).await;
            return;
        }
        let endpoint = resolve_endpoint(&contact_addr_key, &stored_endpoint).await;
        if let Err(e) = p2p::send_message(&endpoint, &p2p_msg).await {
            eprintln!("[Messenger] direct delivery to {} failed: {} — queuing outbox + DHT inbox + gossip", contact_addr_key, e);
            crate::commands::outbox::enqueue(&contact_addr_key, &endpoint, &p2p_msg);

            deposit_in_relay_inbox(&my_addr, &contact_addr_key, &p2p_msg).await;
            p2p::gossip_sealed_dm(&contact_addr_key, &contact_ed25519, &p2p_msg).await;
            p2p::sideband_sealed_dm(&contact_addr_key, &contact_ed25519, &p2p_msg).await;
        }

        if is_file_bundle {
            let parts: Vec<&str> = raw_content.splitn(5, ':').collect();
            if parts.len() >= 2 {
                let cid    = parts[1].to_string();
                let ledger = crate::ledger::Ledger::load();
                if let Some(file) = ledger.stored_files.iter().find(|f| f.cid == cid).cloned() {
                    let push_key = key_to_push(&file);
                    if cid.starts_with("egomfd1") {
                        if let Ok(manifest) = crate::blocks::load_manifest(&cid) {
                            if let Ok(manifest_json) = serde_json::to_string(&manifest) {
                                let manifest_msg = p2p::P2PMessage::ManifestData {
                                    manifest_cid:  cid.clone(),
                                    manifest_json,
                                    key_hex64:     push_key.clone(),
                                    file_name:     file.name.clone(),
                                    from_addr:     my_addr.clone(),
                                };
                                if let Ok(()) = p2p::send_message(&endpoint, &manifest_msg).await {
                                    eprintln!("[EgoSafe] ManifestData sent directly to {}", contact_addr_key);
                                }
                            }
                        }
                    } else if !file.local_path.is_empty() && !file.local_path.starts_with("sender:") {
                        if let Ok(enc_bytes) = std::fs::read(&file.local_path) {
                            use base64::Engine as _;
                            let enc_data_b64 = base64::engine::general_purpose::STANDARD.encode(&enc_bytes);
                            let file_data = p2p::P2PMessage::FileData {
                                cid:           cid.clone(),
                                enc_data_b64,
                                file_name:     file.name.clone(),
                                key_nonce_hex: push_key.clone(),
                            };
                            if let Ok(()) = p2p::send_message(&endpoint, &file_data).await {
                                eprintln!("[EgoSafe] FileData sent directly to {} ({} bytes)", contact_addr_key, enc_bytes.len());
                            }
                        }
                    }
                }
            }
        }
    });

    let _ = &state;
    Ok(())
}

#[tauri::command]
pub async fn receive_message(
    _state: State<'_, AppState>,
    bundle: String,
) -> Result<Message, EgoDesktopError> {
    receive_message_inner(&bundle, 0) // seq=0: called from frontend, no seq context
        .map(|(msg, _)| msg)
        .map_err(EgoDesktopError::InvalidInput)
}

#[tauri::command]
pub async fn get_messages(contact_addr: String) -> Result<Vec<Message>, EgoDesktopError> {
    let ledger  = Ledger::load();
    let my_addr = ledger.address.clone();
    let mut msgs: Vec<Message> = load_messages()
        .into_iter()
        .filter(|m| {
            (m.from == contact_addr && m.to == my_addr)
                || (m.from == my_addr && m.to == contact_addr)
        })
        .collect();
    msgs.sort_by_key(|m| m.timestamp);
    Ok(msgs)
}

#[tauri::command]
pub async fn mark_messages_read(contact_addr: String) -> Result<(), EgoDesktopError> {
    let mut msgs = load_messages();
    let mut newly_read: Vec<String> = Vec::new();
    for m in msgs.iter_mut() {
        if !m.outgoing && m.from == contact_addr && !m.read {
            m.read = true;
            newly_read.push(m.id.clone());
        }
    }
    if !newly_read.is_empty() {
        save_messages(&msgs).map_err(EgoDesktopError::FileSystemError)?;
        send_read_receipt(&contact_addr, newly_read).await;
    }
    Ok(())
}

/// Tell the original sender which of their messages we just read, so their
/// UI can flip those bubbles from "Delivered" to "Read". Best-effort: same
/// delivery path as chat messages (direct, falling back to outbox + relay
/// inbox if the sender is offline right now).
async fn send_read_receipt(contact_addr: &str, message_ids: Vec<String>) {
    let my_addr = Ledger::load().address;
    if my_addr.is_empty() { return; }
    let contacts = load_contacts();
    let Some(contact) = contacts.iter().find(|c| c.address == contact_addr) else { return; };
    let msg = crate::p2p::P2PMessage::ReadReceipt {
        from: my_addr.clone(),
        to:   contact_addr.to_string(),
        message_ids,
    };
    let endpoint = resolve_endpoint(contact_addr, &contact.endpoint).await;
    if endpoint.is_empty() {
        crate::commands::outbox::enqueue(contact_addr, "", &msg);
        deposit_in_relay_inbox(&my_addr, contact_addr, &msg).await;
        crate::p2p::gossip_sealed_dm(contact_addr, &contact.ed25519_pubkey, &msg).await;
        return;
    }
    if let Err(e) = crate::p2p::send_message(&endpoint, &msg).await {
        eprintln!("[Messenger] read receipt delivery to {} failed: {} — queuing", contact_addr, e);
        crate::commands::outbox::enqueue(contact_addr, &endpoint, &msg);
        deposit_in_relay_inbox(&my_addr, contact_addr, &msg).await;
        crate::p2p::gossip_sealed_dm(contact_addr, &contact.ed25519_pubkey, &msg).await;
    }
}

/// Called when a DeliveryReceipt arrives — flips our own sent messages to that contact from
/// "sent" to "delivered". Separate from reading: delivery says their node has it, which is
/// the part a sender can be told over a one-way link without the recipient lifting a finger.
pub fn mark_messages_delivered(contact_addr: &str, message_ids: &[String]) -> usize {
    let mut msgs = load_messages();
    let mut changed = 0usize;
    for m in msgs.iter_mut() {
        if m.outgoing && m.to == contact_addr && !m.delivered && message_ids.contains(&m.id) {
            m.delivered = true;
            changed += 1;
        }
    }
    if changed > 0 {
        let _ = save_messages(&msgs);
    }
    changed
}

/// Called when a ReadReceipt arrives from a contact — flips our own sent
/// messages to that contact from "Delivered" to "Read". Returns how many
/// changed, so the caller only bothers notifying the frontend when needed.
pub fn mark_messages_read_by_recipient(contact_addr: &str, message_ids: &[String]) -> usize {
    let mut msgs = load_messages();
    let mut changed = 0usize;
    for m in msgs.iter_mut() {
        if m.outgoing && m.to == contact_addr && !m.read_by_recipient && message_ids.contains(&m.id) {
            m.read_by_recipient = true;
            changed += 1;
        }
    }
    if changed > 0 {
        let _ = save_messages(&msgs);
    }
    changed
}

#[tauri::command]
pub async fn get_unread_count() -> Result<u32, EgoDesktopError> {
    Ok(load_messages().iter().filter(|m| !m.outgoing && !m.read).count() as u32)
}

#[tauri::command]
pub async fn clear_messages() -> Result<(), EgoDesktopError> {
    crate::utils::atomic_write(&messages_path(), b"[]")
        .map_err(|e| EgoDesktopError::FileSystemError(e.to_string()))
}

#[tauri::command]
pub async fn react_to_message(
    app: AppHandle,
    state: State<'_, AppState>,
    contact_addr: String,
    message_id: String,
    emoji: String,
) -> Result<(), EgoDesktopError> {
    if !REACTIONS.contains(&emoji.as_str()) {
        return Err(EgoDesktopError::InvalidInput(format!("Unknown reaction {emoji}")));
    }
    let me = Ledger::load().address;
    let had = load_messages().iter()
        .find(|m| m.id == message_id)
        .map(|m| m.reactions.iter().any(|r| r.from == me && r.emoji == emoji))
        .unwrap_or(false);
    apply_reaction(&message_id, &me, &emoji, had).map_err(EgoDesktopError::InvalidInput)?;
    let body = serde_json::json!({ "target": message_id, "emoji": emoji, "remove": had }).to_string();
    send_message(app, state, contact_addr, body, MSG_REACTION.to_string(), None).await
}

#[tauri::command]
pub async fn edit_message(
    app: AppHandle,
    state: State<'_, AppState>,
    contact_addr: String,
    message_id: String,
    new_content: String,
) -> Result<(), EgoDesktopError> {
    if new_content.trim().is_empty() {
        return Err(EgoDesktopError::InvalidInput("An edit cannot be empty".into()));
    }
    let me  = Ledger::load().address;
    let now = chrono::Utc::now().timestamp();
    // The sender is held to the window exactly; only the receiving side allows
    // slack, and only for clock drift.
    let sent_at = load_messages().iter().find(|m| m.id == message_id).map(|m| m.timestamp)
        .ok_or_else(|| EgoDesktopError::NotFound("No such message".into()))?;
    if now - sent_at > EDIT_WINDOW_SECS {
        return Err(EgoDesktopError::InvalidInput(
            "That message is more than an hour old and can no longer be edited".into()));
    }
    apply_edit(&message_id, &me, &new_content, now).map_err(EgoDesktopError::InvalidInput)?;
    let body = serde_json::json!({ "target": message_id, "text": new_content }).to_string();
    send_message(app, state, contact_addr, body, MSG_EDIT.to_string(), None).await
}

#[tauri::command]
pub async fn delete_message(message_id: String) -> Result<(), EgoDesktopError> {
    let mut msgs = load_messages();
    msgs.retain(|m| m.id != message_id);
    save_messages(&msgs).map_err(EgoDesktopError::FileSystemError)
}

/// Delete one of your own messages here and on the other person's side.
#[tauri::command]
pub async fn delete_message_for_everyone(
    app: AppHandle,
    state: State<'_, AppState>,
    contact_addr: String,
    message_id: String,
) -> Result<(), EgoDesktopError> {
    let me = Ledger::load().address;
    if !load_messages().iter().any(|m| m.id == message_id && m.from == me) {
        return Err(EgoDesktopError::InvalidInput("Only your own messages can be deleted for everyone".into()));
    }
    apply_delete(&message_id, &me).map_err(EgoDesktopError::InvalidInput)?;
    let body = serde_json::json!({ "target": message_id }).to_string();
    send_message(app, state, contact_addr, body, MSG_DELETE.to_string(), None).await
}

/// Remove every message with one contact, leaving the contact.
#[tauri::command]
pub async fn clear_conversation(contact_addr: String) -> Result<(), EgoDesktopError> {
    let mut msgs = load_messages();
    msgs.retain(|m| m.from != contact_addr && m.to != contact_addr);
    save_messages(&msgs).map_err(EgoDesktopError::FileSystemError)
}

// ── Blocking ─────────────────────────────────────────────────────────────────
// A blocked person's messages, contact requests and picture changes are dropped.
// The list travels in the account record so the phone and this computer agree:
// each entry carries when it was decided, and the newest decision per address wins,
// so unblocking on one device isn't undone by an older block on the other.

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BlockEntry {
    pub address: String,
    pub blocked: bool,
    pub at: i64,
}

static BLOCKS_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));
const MAX_BLOCKS: usize = 1_000;

fn blocks_path() -> std::path::PathBuf { data_dir().join("blocks.json") }

/// Every block decision, blocked or since unblocked.
pub fn load_blocks() -> Vec<BlockEntry> {
    fs::read(blocks_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save_blocks(list: &[BlockEntry]) -> Result<(), String> {
    let bytes = serde_json::to_vec(list).map_err(|e| e.to_string())?;
    crate::utils::atomic_write(&blocks_path(), &bytes).map_err(|e| e.to_string())
}

pub fn is_blocked(addr: &str) -> bool {
    load_blocks().iter().any(|b| b.address == addr && b.blocked)
}

/// Fold another device's decisions in, newest per address winning. Returns how many changed.
pub fn merge_blocks(incoming: &[BlockEntry]) -> usize {
    let _g = BLOCKS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut list = load_blocks();
    let changed = fold_blocks(&mut list, incoming, chrono::Utc::now().timestamp());
    if changed > 0 {
        let _ = save_blocks(&list);
    }
    changed
}

fn fold_blocks(list: &mut Vec<BlockEntry>, incoming: &[BlockEntry], now: i64) -> usize {
    let mut changed = 0;
    for b in incoming.iter().take(MAX_BLOCKS) {
        // A decision dated in the future would win every later one, so it's ignored.
        if !crate::account_record::valid_owner(&b.address) || b.at > now + 600 {
            continue;
        }
        match list.iter_mut().find(|e| e.address == b.address) {
            Some(e) if b.at > e.at => { *e = b.clone(); changed += 1; }
            Some(_) => {}
            None => { list.push(b.clone()); changed += 1; }
        }
    }
    if changed > 0 {
        list.sort_by_key(|e| std::cmp::Reverse(e.at));
        list.truncate(MAX_BLOCKS);
    }
    changed
}

fn set_blocked(addr: &str, blocked: bool) -> Result<(), EgoDesktopError> {
    if !crate::account_record::valid_owner(addr) {
        return Err(EgoDesktopError::InvalidInput("That isn't a wallet address".into()));
    }
    let now = chrono::Utc::now().timestamp();
    {
        let _g = BLOCKS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut list = load_blocks();
        list.retain(|e| e.address != addr);
        list.insert(0, BlockEntry { address: addr.to_string(), blocked, at: now });
        list.truncate(MAX_BLOCKS);
        save_blocks(&list).map_err(EgoDesktopError::FileSystemError)?;
    }
    crate::account_record::changed();
    Ok(())
}

#[tauri::command]
pub async fn block_contact(contact_addr: String) -> Result<(), EgoDesktopError> {
    set_blocked(&contact_addr, true)
}

#[tauri::command]
pub async fn unblock_contact(contact_addr: String) -> Result<(), EgoDesktopError> {
    set_blocked(&contact_addr, false)
}

/// Addresses currently blocked.
#[tauri::command]
pub async fn get_blocked_contacts() -> Result<Vec<String>, EgoDesktopError> {
    Ok(load_blocks().into_iter().filter(|b| b.blocked).map(|b| b.address).collect())
}

#[tauri::command]
pub async fn delete_contact(
    _state: State<'_, AppState>,
    contact_addr: String,
) -> Result<(), EgoDesktopError> {
    {
        let _cg = CONTACTS_LOCK.lock().unwrap();
        let mut contacts = load_contacts();
        contacts.retain(|c| c.address != contact_addr);
        save_contacts(&contacts).map_err(EgoDesktopError::FileSystemError)?;
    }
    crate::account_record::changed();
    Ok(())
}

/// This wallet's own messenger display name.
///
/// Resolved from the ledger first, then the registry wallet name (set when the
/// wallet was created), then a plain default. There is always an answer, which
/// is why nothing needs to prompt for it — adding a contact, generating a card
/// and approving a request all just call this.
pub fn my_display_name() -> String {
    let stored = Ledger::load().display_name.trim().to_string();
    if !stored.is_empty() {
        return stored;
    }
    let registry  = crate::ledger::load_registry();
    let active_id = crate::ledger::get_active_wallet_id();
    registry.wallets.iter()
        .find(|w| w.id == active_id)
        .map(|w| w.name.trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "Ego User".to_string())
}

/// Callers may still pass a name explicitly; an absent or blank one resolves to
/// the stored display name rather than being prompted for.
fn resolve_my_name(passed: Option<String>) -> String {
    passed
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(my_display_name)
}

#[tauri::command]
pub async fn get_display_name() -> Result<String, EgoDesktopError> {
    Ok(my_display_name())
}

/// Ceiling on a stored avatar. The UI downscales to 128×128 before sending, so
/// anything past this is a UI bug — and every byte here is re-sent to every
/// contact each time the picture changes.
const MAX_AVATAR_BYTES: usize = 96 * 1024;

#[tauri::command]
pub async fn get_my_avatar() -> Result<String, EgoDesktopError> {
    Ok(Ledger::load().avatar)
}

#[tauri::command]
pub async fn set_my_avatar(data_url: String) -> Result<String, EgoDesktopError> {
    let data_url = data_url.trim().to_string();
    if !data_url.is_empty() {
        if !data_url.starts_with("data:image/") || !data_url.contains(";base64,") {
            return Err(EgoDesktopError::InvalidInput(
                "Profile picture must be a base64 image".into(),
            ));
        }
        if data_url.len() > MAX_AVATAR_BYTES {
            return Err(EgoDesktopError::InvalidInput(
                "Profile picture is too large — pick a smaller image".into(),
            ));
        }
    }

    let mut ledger = Ledger::load();
    ledger.avatar = data_url.clone();
    ledger.save().map_err(EgoDesktopError::FileSystemError)?;

    // Contacts only learn about the change if we tell them.
    let avatar = data_url.clone();
    tokio::spawn(async move { broadcast_profile(avatar).await; });

    Ok(data_url)
}

/// Push our current picture to every approved contact. Direct first, with the
/// sealed gossip fallback behind it — same delivery path as a chat message.
pub async fn broadcast_profile(avatar: String) {
    let my_addr = Ledger::load().address;
    if my_addr.is_empty() {
        return;
    }
    let contacts: Vec<Contact> = load_contacts()
        .into_iter()
        .filter(|c| c.status == "approved")
        .collect();

    for contact in contacts {
        let msg = p2p::P2PMessage::ProfileUpdate {
            from_addr: my_addr.clone(),
            avatar:    avatar.clone(),
            name:      my_display_name(),
        };
        let mut delivered = false;
        if !contact.endpoint.is_empty() {
            let ep = resolve_endpoint(&contact.address, &contact.endpoint).await;
            delivered = p2p::send_message(&ep, &msg).await.is_ok();
        }
        if !delivered {
            crate::commands::outbox::enqueue_latest(&contact.address, &contact.endpoint, &msg, "profile_update");
            p2p::gossip_sealed_dm(&contact.address, &contact.ed25519_pubkey, &msg).await;
        }
    }
}

#[tauri::command]
pub async fn set_display_name(name: String) -> Result<String, EgoDesktopError> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err(EgoDesktopError::InvalidInput("Name cannot be empty".into()));
    }
    if name.chars().count() > 32 {
        return Err(EgoDesktopError::InvalidInput("Name is too long (max 32 characters)".into()));
    }
    let mut ledger = Ledger::load();
    ledger.display_name = name.clone();
    ledger.save().map_err(EgoDesktopError::FileSystemError)?;
    crate::account_record::note_name_changed(&ledger.address, chrono::Utc::now().timestamp());
    crate::account_record::changed();
    // Contacts see the new name too; the picture goes along so older versions keep it.
    let avatar = ledger.avatar.clone();
    tokio::spawn(async move { broadcast_profile(avatar).await; });
    Ok(name)
}

/// The name to show for a peer address — in notifications, and anywhere else
/// the user should see a person rather than an address.
///
/// Read live from contacts.json on every call and never cached, so a rename
/// shows up on the very next notification without anything to invalidate.
/// Falls back to a shortened address for someone who isn't a contact yet.
/// A contact's identity key, for sealing something back to them. Empty when they are not a
/// contact, in which case there is nobody to seal to and nothing is sent.
pub fn contact_ed25519(addr: &str) -> String {
    load_contacts()
        .iter()
        .find(|c| c.address == addr)
        .map(|c| c.ed25519_pubkey.trim().to_string())
        .unwrap_or_default()
}

pub fn contact_display_name(addr: &str) -> String {
    load_contacts()
        .iter()
        .find(|c| c.address == addr)
        .map(|c| c.name.trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| short_address(addr))
}

pub fn short_address(addr: &str) -> String {
    if addr.chars().count() > 14 {
        let head: String = addr.chars().take(12).collect();
        format!("{head}…")
    } else {
        addr.to_string()
    }
}

/// Char-safe truncation. Slicing a message by byte offset panics the moment
/// someone sends an emoji that straddles the cut.
pub fn truncate_preview(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

#[tauri::command]
pub async fn rename_contact(
    contact_addr: String,
    new_name: String,
) -> Result<(), EgoDesktopError> {
    let new_name = new_name.trim().to_string();
    if new_name.is_empty() {
        return Err(EgoDesktopError::InvalidInput("Name cannot be empty".into()));
    }
    let _cg = CONTACTS_LOCK.lock().unwrap();
    let mut contacts = load_contacts();
    let contact = contacts.iter_mut().find(|c| c.address == contact_addr)
        .ok_or_else(|| EgoDesktopError::NotFound("Contact not found".into()))?;
    contact.name = new_name;
    contact.name_at = chrono::Utc::now().timestamp();
    save_contacts(&contacts).map_err(EgoDesktopError::FileSystemError)?;
    crate::account_record::changed();
    Ok(())
}

pub async fn deposit_in_relay_inbox(from_addr: &str, to_addr: &str, msg: &crate::p2p::P2PMessage) {
    crate::p2p::dht_inbox_deposit(from_addr, to_addr, msg).await;
}

pub async fn poll_relay_inbox(my_addr: &str, _app: Option<&tauri::AppHandle<tauri::Wry>>) {
    crate::p2p::dht_inbox_poll(my_addr).await;
}

#[cfg(test)]
mod display_name_tests {
    use super::*;

    #[test]
    fn preview_truncation_survives_multibyte_text() {
        // Byte-slicing "🙂" at offset 40 panics; this must not.
        let emoji = "🙂".repeat(60);
        let out = truncate_preview(&emoji, 40);
        assert_eq!(out.chars().count(), 41, "40 chars plus the ellipsis");
        assert!(out.ends_with('…'));

        assert_eq!(truncate_preview("hey", 40), "hey");
        assert_eq!(truncate_preview("", 40), "");

        let exact: String = "a".repeat(40);
        assert_eq!(truncate_preview(&exact, 40), exact, "no ellipsis at the boundary");
    }

    #[test]
    fn unknown_addresses_fall_back_to_a_short_label() {
        assert_eq!(short_address("egot1short"), "egot1short");
        let long = "egot1yqlden7hzn3fnj9abcdefghijklmnop";
        let out = short_address(long);
        assert_eq!(out, "egot1yqlden7…");
        assert!(out.chars().count() < long.chars().count());
    }
}

#[cfg(test)]
mod phone_vector_tests {
    use super::*;
    use aes_gcm::aead::Aead;

    #[test]
    fn the_phone_derives_the_same_ratchet_keys() {
        let shared = [5u8; 32];
        let send = init_ratchet_chain(&shared, true, "egot1a", "egot1b");
        assert_eq!(send, init_ratchet_chain(&shared, false, "egot1b", "egot1a"));
        let (k1, c1) = ratchet_advance(&send);
        let (_, c2) = ratchet_advance(&c1);
        let (k3, _) = ratchet_advance(&c2);
        let back = init_ratchet_chain(&shared, false, "egot1a", "egot1b");
        let (b1, _) = ratchet_advance(&back);
        let cipher = Aes256Gcm::new_from_slice(&k3).unwrap();
        let ct = cipher.encrypt(Nonce::from_slice(&[1u8; 12]), b"hello from desktop".as_ref()).unwrap();
        assert_eq!(hex::encode(k1), "3997b123a79775169fbff52b178a968fa3266e6b50ea8eb9f496b6dca934c0af");
        assert_eq!(hex::encode(k3), "2a2bf0f76ef65f416186db15771d4a26f76116afe44fafb6c9f28f18a8c8eaae");
        assert_eq!(hex::encode(b1), "1dcb7320c0899a34810b8db102e42f2ba7a961ae85825e5523c41f354fcfcf14");
        assert_eq!(hex::encode(&ct), "e57ad9294306f690ae510b1f9cb9ccf65bf048b3686d70781e580f0ec6aae9f8d5e0");
    }
}

#[cfg(test)]
mod block_and_delete_tests {
    use super::*;

    fn entry(address: &str, blocked: bool, at: i64) -> BlockEntry {
        BlockEntry { address: address.into(), blocked, at }
    }

    #[test]
    fn the_newest_block_decision_wins_across_devices() {
        let a = "egot1yqlden7hzn3fnj9abcdefghijklmnopqrstuvwx";
        let b = "egot1yzskw067qn4f8zwyh4vzxljxtv79mph8nyd3tc5p";
        assert!(crate::account_record::valid_owner(a) && crate::account_record::valid_owner(b));
        let mut here = vec![entry(a, true, 100)];
        // Unblocked later on the phone: taken.
        assert_eq!(fold_blocks(&mut here, &[entry(a, false, 200)], 1_000), 1);
        assert!(!here[0].blocked);
        // An older block from the other device doesn't undo it.
        assert_eq!(fold_blocks(&mut here, &[entry(a, true, 150)], 1_000), 0);
        assert!(!here[0].blocked);
        // New addresses are added; future-dated and malformed ones are ignored.
        assert_eq!(fold_blocks(&mut here, &[entry(b, true, 300), entry("nope", true, 300), entry(a, true, 99_999)], 1_000), 1);
        assert!(here.iter().any(|e| e.address == b && e.blocked));
        assert!(!here.iter().find(|e| e.address == a).unwrap().blocked);
    }

    fn message(id: &str, from: &str) -> Message {
        Message {
            id: id.into(), from: from.into(), to: "egot1me".into(), content: "hi".into(),
            message_type: "text".into(), timestamp: 1, outgoing: false, read: false,
            read_by_recipient: false, delivered: false, reply_to: None, reactions: Vec::new(), edited_at: None,
        }
    }

    #[test]
    fn only_the_sender_can_delete_a_message_for_everyone() {
        let mut msgs = vec![message("1-aa", "egot1them"), message("2-bb", "egot1me")];
        assert!(!remove_own(&mut msgs, "2-bb", "egot1them"), "someone else's message must stay");
        assert_eq!(msgs.len(), 2);
        assert!(remove_own(&mut msgs, "1-aa", "egot1them"));
        assert_eq!(msgs.len(), 1);
        assert!(!remove_own(&mut msgs, "1-aa", "egot1them"), "already gone is not an error");
        assert!(is_control_type(MSG_DELETE), "a delete must never show as a message");
    }

    #[test]
    fn profile_updates_from_older_versions_still_parse() {
        let old = r#"{"type":"profile_update","from_addr":"egot1x","avatar":""}"#;
        match serde_json::from_str::<crate::p2p::P2PMessage>(old) {
            Ok(crate::p2p::P2PMessage::ProfileUpdate { name, .. }) => assert!(name.is_empty()),
            other => panic!("old profile update didn't parse: {other:?}"),
        }
        let new = crate::p2p::P2PMessage::ProfileUpdate { from_addr: "egot1x".into(), avatar: String::new(), name: "Ana".into() };
        let text = serde_json::to_string(&new).unwrap();
        assert!(text.contains(r#""name":"Ana""#), "{text}");
    }
}

#[cfg(test)]
mod pq_switch_tests {
    use super::*;

    const LOWER: &str = "egot1aaa";
    const UPPER: &str = "egot1zzz";

    fn contact(peer: &str, key: [u8; 32]) -> Contact {
        Contact { address: peer.into(), shared_key_hex: hex::encode(key), status: "approved".into(), ..Default::default() }
    }

    fn seal(c: &mut Contact, me: &str, n: u8, text: &str) -> ([u8; 12], Vec<u8>) {
        let (k, _) = derive_send_key_and_seq(c, me).unwrap();
        let nonce = [n; 12];
        let ct = Aes256Gcm::new_from_slice(&k).unwrap().encrypt(Nonce::from_slice(&nonce), text.as_bytes()).unwrap();
        (nonce, ct)
    }

    fn open(c: &mut Contact, me: &str, sealed: &([u8; 12], Vec<u8>), now: i64) -> Option<String> {
        let (n, ct) = sealed;
        let pt = try_decrypt_ratchet(c, me, n, ct)
            .or_else(|| open_pending(c, me, n, ct, now))
            .or_else(|| open_prev(c, me, n, ct, now))?;
        Some(String::from_utf8(pt).unwrap())
    }

    #[test]
    fn a_conversation_survives_the_switch_in_both_directions() {
        let now = 1_000_000;
        let old = [9u8; 32];
        let root = [7u8; 32];
        let mut at_lower = contact(UPPER, old);
        let mut at_upper = contact(LOWER, old);

        let m1 = seal(&mut at_lower, LOWER, 1, "before");
        assert_eq!(open(&mut at_upper, UPPER, &m1, now).as_deref(), Some("before"));

        at_lower.rekey_root = hex::encode(root);
        switch_root(&mut at_upper, root, true, now);
        assert!(at_upper.pq);
        assert_eq!(at_upper.prev_key_hex, hex::encode(old));

        let m2 = seal(&mut at_lower, LOWER, 2, "still on the old key");
        assert_eq!(open(&mut at_upper, UPPER, &m2, now).as_deref(), Some("still on the old key"));

        let m3 = seal(&mut at_upper, UPPER, 3, "on the new key");
        assert_eq!(open(&mut at_lower, LOWER, &m3, now).as_deref(), Some("on the new key"));
        assert!(at_lower.pq);
        assert_eq!(at_lower.shared_key_hex, hex::encode(root));
        assert!(at_lower.rekey_root.is_empty());

        let m4 = seal(&mut at_lower, LOWER, 4, "both new");
        assert_eq!(open(&mut at_upper, UPPER, &m4, now).as_deref(), Some("both new"));
        let m5 = seal(&mut at_upper, UPPER, 5, "and back");
        assert_eq!(open(&mut at_lower, LOWER, &m5, now).as_deref(), Some("and back"));
    }

    #[test]
    fn the_old_key_stops_working_after_the_grace_period() {
        let now = 1_000_000;
        let old = [9u8; 32];
        let mut at_lower = contact(UPPER, old);
        let mut at_upper = contact(LOWER, old);
        switch_root(&mut at_upper, [7u8; 32], true, now);

        let late = seal(&mut at_lower, LOWER, 1, "late");
        assert_eq!(open(&mut at_upper.clone(), UPPER, &late, now + PQ_GRACE_SECS).as_deref(), Some("late"));
        assert_eq!(open(&mut at_upper, UPPER, &late, now + PQ_GRACE_SECS + 1), None);
        assert_eq!(static_open(&hex::encode([7u8; 32]), &late.0, &late.1), None);
    }

    #[test]
    fn contacts_saved_before_the_switch_still_load() {
        let old = r#"[{"address":"egot1a","name":"A","ed25519_pubkey":"","kyber_pubkey":"","shared_key_hex":"00","status":"approved","added_at":0,"endpoint":""}]"#;
        let v: Vec<Contact> = serde_json::from_str(old).unwrap();
        assert!(!v[0].pq);
        assert!(v[0].prev_key_hex.is_empty());
    }
}

#[cfg(test)]
mod contact_sig_tests {
    use super::*;

    fn addr_of(kp: &ego_core::KeyPair) -> String {
        let chain = crate::tokenomics::CHAIN_ID as u32;
        let hrp = if chain == 1 { "egot" } else { "ego" };
        ego_core::EgoAddress::from_public_key_bytes(kp.ed25519_public_key().as_bytes(), chain, ego_core::AddressType::EOA)
            .to_bech32(hrp)
            .unwrap()
    }

    fn request(from: &str, ed: &str) -> p2p::P2PMessage {
        p2p::P2PMessage::ContactRequest {
            from_addr: from.into(),
            from_name: "Ana".into(),
            from_ed25519: ed.into(),
            from_kyber: String::new(),
            from_shared_key: "11".repeat(32),
            from_endpoint: "/ip4/1.2.3.4/tcp/1".into(),
            bundle_token: Some("tok".into()),
            sig: Default::default(),
        }
    }

    #[test]
    fn a_signed_request_is_checked_end_to_end() {
        let seed = [21u8; 32];
        let kp = ego_core::KeyPair::from_bytes(&seed).unwrap();
        let me = addr_of(&kp);
        let ed = hex::encode(kp.ed25519_public_key().as_bytes());
        let pin = Some(*blake3::hash(kp.dilithium_public_key().as_bytes()).as_bytes());
        let msg = sign_contact_with(&seed, request(&me, &ed), "egot1bob");

        assert_eq!(check_contact(&msg, "egot1bob", None), ContactCheck::Signed);
        assert_eq!(check_contact(&msg, "egot1bob", pin), ContactCheck::Signed);
        assert!(matches!(check_contact(&msg, "egot1eve", None), ContactCheck::Bad(_)));
        assert!(matches!(check_contact(&msg, "egot1bob", Some([0u8; 32])), ContactCheck::Bad(_)));
        assert_eq!(check_contact(&request(&me, &ed), "egot1bob", None), ContactCheck::Unsigned);

        let mut changed = msg.clone();
        if let p2p::P2PMessage::ContactRequest { from_endpoint, .. } = &mut changed {
            *from_endpoint = "/ip4/6.6.6.6/tcp/1".into();
        }
        assert!(matches!(check_contact(&changed, "egot1bob", None), ContactCheck::Bad(_)));

        let mut no_dil = msg.clone();
        if let p2p::P2PMessage::ContactRequest { sig, .. } = &mut no_dil {
            sig.dil_pk.clear();
            sig.dil_sig.clear();
        }
        assert_eq!(check_contact(&no_dil, "egot1bob", None), ContactCheck::Signed);
        assert!(matches!(check_contact(&no_dil, "egot1bob", pin), ContactCheck::Bad(_)));
    }

    #[test]
    fn someone_else_cannot_claim_an_address() {
        let victim = ego_core::KeyPair::from_bytes(&[22u8; 32]).unwrap();
        let attacker_seed = [23u8; 32];
        let attacker = ego_core::KeyPair::from_bytes(&attacker_seed).unwrap();
        let claimed = addr_of(&victim);

        let with_own_key = sign_contact_with(&attacker_seed, request(&claimed, &hex::encode(attacker.ed25519_public_key().as_bytes())), "egot1bob");
        assert!(matches!(check_contact(&with_own_key, "egot1bob", None), ContactCheck::Bad(_)));

        let with_victim_key = sign_contact_with(&attacker_seed, request(&claimed, &hex::encode(victim.ed25519_public_key().as_bytes())), "egot1bob");
        assert!(matches!(check_contact(&with_victim_key, "egot1bob", None), ContactCheck::Bad(_)));
    }

    #[test]
    fn a_wallet_whose_address_comes_from_dilithium_still_passes() {
        let seed = [24u8; 32];
        let kp = ego_core::KeyPair::from_bytes(&seed).unwrap();
        let chain = crate::tokenomics::CHAIN_ID as u32;
        let hrp = if chain == 1 { "egot" } else { "ego" };
        let legacy = ego_core::EgoAddress::from_dilithium_pk(kp.dilithium_public_key().as_bytes(), chain, ego_core::AddressType::EOA).to_bech32(hrp).unwrap();
        let msg = sign_contact_with(&seed, request(&legacy, &hex::encode(kp.ed25519_public_key().as_bytes())), "egot1bob");
        assert_eq!(check_contact(&msg, "egot1bob", None), ContactCheck::Signed);
    }

    #[test]
    fn a_signed_answer_is_checked_too() {
        let seed = [25u8; 32];
        let kp = ego_core::KeyPair::from_bytes(&seed).unwrap();
        let me = addr_of(&kp);
        let answer = p2p::P2PMessage::ContactResponse {
            from_addr: me,
            from_name: "Bo".into(),
            from_ed25519: hex::encode(kp.ed25519_public_key().as_bytes()),
            from_kyber: String::new(),
            approved: true,
            shared_key: "22".repeat(32),
            from_endpoint: String::new(),
            sig: Default::default(),
        };
        let msg = sign_contact_with(&seed, answer, "egot1ana");
        assert_eq!(check_contact(&msg, "egot1ana", None), ContactCheck::Signed);
        let mut flipped = msg.clone();
        if let p2p::P2PMessage::ContactResponse { approved, .. } = &mut flipped {
            *approved = false;
        }
        assert!(matches!(check_contact(&flipped, "egot1ana", None), ContactCheck::Bad(_)));
        let text = serde_json::to_string(&msg).unwrap();
        assert!(text.contains("\"sig\":{"));
        let old_style = serde_json::to_string(&p2p::P2PMessage::ContactResponse {
            from_addr: "a".into(), from_name: "b".into(), from_ed25519: String::new(), from_kyber: String::new(),
            approved: true, shared_key: String::new(), from_endpoint: String::new(), sig: Default::default(),
        }).unwrap();
        assert!(!old_style.contains("sig"));
    }
}
