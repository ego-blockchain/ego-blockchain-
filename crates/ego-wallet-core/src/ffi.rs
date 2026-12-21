//! C functions for the iPhone wallet. Results are JSON strings the caller
//! frees with `ego_wallet_string_free`; on failure the JSON is
//! `{"error": "..."}`. Declared in include/ego_wallet_core.h.

use std::ffi::{c_char, CString};

fn to_c(json: serde_json::Value) -> *mut c_char {
    CString::new(json.to_string()).map(CString::into_raw).unwrap_or(std::ptr::null_mut())
}

fn error(message: &str) -> *mut c_char {
    to_c(serde_json::json!({ "error": message }))
}

/// # Safety
/// `seed` must point to `seed_len` readable bytes.
unsafe fn seed_from<'a>(seed: *const u8, seed_len: usize) -> Option<&'a [u8]> {
    (!seed.is_null() && seed_len == 32).then(|| std::slice::from_raw_parts(seed, seed_len))
}

/// The addresses of every built-in chain for a 32-byte Ego seed, as a JSON
/// array of {chain, symbol, address, address_type, explorer_prefix}.
///
/// # Safety
/// `seed` must point to `seed_len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn ego_wallet_addresses(seed: *const u8, seed_len: usize) -> *mut c_char {
    let Some(seed) = seed_from(seed, seed_len) else {
        return error("The seed must be 32 bytes.");
    };
    match crate::derive::external_addresses(seed) {
        Ok(list) => to_c(serde_json::to_value(list).unwrap_or_default()),
        Err(e) => error(&e),
    }
}

#[derive(serde::Deserialize)]
struct EvmRequest {
    chain: String,
    nonce: u64,
    /// The node's eth_gasPrice in wei, as a decimal string; Ego Desktop's 20% is added here.
    gas_price: String,
    to: String,
    /// What the person typed, like "0.25".
    amount: String,
    decimals: u32,
    /// The token contract for USDT, USDC and other tokens.
    contract: Option<String>,
}

fn sign_evm(seed: &[u8], request: &str) -> Result<serde_json::Value, String> {
    use crate::evm;
    let r: EvmRequest = serde_json::from_str(request).map_err(|e| format!("Bad request: {e}"))?;
    let path = evm::key_path(&r.chain).ok_or("That chain isn't supported.")?;
    let chain_id = evm::chain_id(&r.chain).ok_or("That chain isn't supported.")?;
    let node_price: u128 = r.gas_price.parse().map_err(|_| "Bad gas price.")?;
    let gas_price = evm::gas_price_with_buffer(node_price);
    let amount = evm::parse_amount(&r.amount, r.decimals)?;
    if amount == 0 {
        return Err("Enter an amount above zero.".into());
    }
    let recipient = evm::parse_address(&r.to)?;
    let (to, value, data, gas_limit) = match &r.contract {
        Some(contract) => (evm::parse_address(contract)?, 0, evm::erc20_transfer_calldata(&r.to, amount)?, evm::gas_limit(true)),
        None => (recipient, amount, Vec::new(), evm::gas_limit(false)),
    };
    let key = crate::derive::secp_privkey(seed, path);
    let signed = evm::sign_legacy(&key, chain_id, r.nonce, gas_price, gas_limit, &to, value, &data)?;
    Ok(serde_json::json!({
        "raw": signed.raw,
        "hash": signed.hash,
        "from": crate::derive::addr_evm(seed, path)?,
        "gas_price": gas_price.to_string(),
        "gas_limit": gas_limit.to_string(),
        "fee": (gas_price * gas_limit).to_string(),
        "amount_units": amount.to_string(),
    }))
}

/// Signs an Ethereum or BNB Chain transfer as Ego Desktop would. `request` is
/// JSON: {chain, nonce, gas_price, to, amount, decimals, contract?}. Returns
/// {raw, hash, from, gas_price, gas_limit, fee, amount_units}; amounts in wei
/// or token units as decimal strings. Nothing is sent.
///
/// # Safety
/// `seed` must point to `seed_len` readable bytes; `request` must be a
/// NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn ego_wallet_sign_evm(seed: *const u8, seed_len: usize, request: *const c_char) -> *mut c_char {
    let Some(seed) = seed_from(seed, seed_len) else {
        return error("The seed must be 32 bytes.");
    };
    if request.is_null() {
        return error("No request.");
    }
    let request = std::ffi::CStr::from_ptr(request).to_string_lossy();
    match sign_evm(seed, &request) {
        Ok(v) => to_c(v),
        Err(e) => error(&e),
    }
}

#[derive(serde::Deserialize)]
struct UtxoRequest {
    chain: String,
    to: String,
    amount: String,
    /// Satoshis per virtual byte.
    fee_rate: u64,
    utxos: Vec<crate::utxo::Utxo>,
}

fn sign_utxo(seed: &[u8], request: &str) -> Result<serde_json::Value, String> {
    use crate::utxo;
    let r: UtxoRequest = serde_json::from_str(request).map_err(|e| format!("Bad request: {e}"))?;
    let net = utxo::network(&r.chain).ok_or("That chain isn't supported.")?;
    if r.fee_rate == 0 || r.fee_rate > 1_000 {
        return Err("Bad fee rate.".into());
    }
    let amount = crate::evm::parse_amount(&r.amount, 8)?;
    let amount = u64::try_from(amount).map_err(|_| "That amount is too large.")?;
    let key = crate::derive::secp_privkey(seed, net.key_path);
    let (signed, from) = if net == utxo::DOGECOIN {
        (utxo::sign_doge(&key, &r.to, amount, &r.utxos)?, crate::derive::addr_doge(seed)?)
    } else {
        (utxo::sign_p2wpkh(&key, net, &r.to, amount, &r.utxos, r.fee_rate)?, crate::derive::addr_btc_like(seed, net.key_path, net.hrp)?)
    };
    Ok(serde_json::json!({
        "raw": signed.raw,
        "hash": signed.txid,
        "from": from,
        "fee": signed.fee.to_string(),
        "change": signed.change.to_string(),
        "inputs": signed.inputs,
        "amount_units": amount.to_string(),
    }))
}

/// Signs a Bitcoin or Litecoin transfer from the wallet's P2WPKH address.
/// `request` is JSON: {chain, to, amount, fee_rate, utxos: [{txid, vout, value}]}.
/// Returns {raw, hash, from, fee, change, inputs, amount_units}; sats as
/// decimal strings. Nothing is sent.
///
/// # Safety
/// `seed` must point to `seed_len` readable bytes; `request` must be a
/// NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn ego_wallet_sign_utxo(seed: *const u8, seed_len: usize, request: *const c_char) -> *mut c_char {
    let Some(seed) = seed_from(seed, seed_len) else {
        return error("The seed must be 32 bytes.");
    };
    if request.is_null() {
        return error("No request.");
    }
    let request = std::ffi::CStr::from_ptr(request).to_string_lossy();
    match sign_utxo(seed, &request) {
        Ok(v) => to_c(v),
        Err(e) => error(&e),
    }
}

#[derive(serde::Deserialize)]
struct TransferRequest {
    chain: String,
    to: String,
    amount: String,
    // Solana
    recent_blockhash: Option<String>,
    // XRP
    sequence: Option<u32>,
    last_ledger: Option<u32>,
    destination_tag: Option<u32>,
    // Tron
    block_number: Option<u64>,
    block_id: Option<String>,
    block_time: Option<u64>,
    now_ms: Option<u64>,
    // Cardano
    utxos: Option<Vec<crate::cardano::Utxo>>,
    ttl: Option<u64>,
}

fn sign_transfer(seed: &[u8], request: &str) -> Result<serde_json::Value, String> {
    use crate::{cardano, derive, solana, tron, xrp};
    let r: TransferRequest = serde_json::from_str(request).map_err(|e| format!("Bad request: {e}"))?;
    let missing = |what: &str| format!("Missing {what}.");
    let decimals = match r.chain.as_str() { "SOL" => 9, "XRP" | "TRX" | "ADA" => 6, _ => return Err("That chain isn't supported.".into()) };
    let units = crate::evm::parse_amount(&r.amount, decimals)?;
    let units = u64::try_from(units).map_err(|_| "That amount is too large.")?;
    if units == 0 {
        return Err("Enter an amount above zero.".into());
    }
    let (raw, hash, fee, from, change) = match r.chain.as_str() {
        "SOL" => {
            let s = solana::sign_transfer(&derive::ed25519_seed32(seed, solana::KEY_PATH), &r.to, units, r.recent_blockhash.as_deref().ok_or_else(|| missing("blockhash"))?)?;
            (s.raw, s.hash, solana::FEE, derive::addr_sol(seed)?, 0)
        }
        "XRP" => {
            let p = xrp::Payment {
                to: &r.to,
                drops: units,
                sequence: r.sequence.ok_or_else(|| missing("sequence"))?,
                last_ledger: r.last_ledger.ok_or_else(|| missing("ledger"))?,
                destination_tag: r.destination_tag,
            };
            let s = xrp::sign_payment(&derive::secp_privkey(seed, xrp::KEY_PATH), &p)?;
            (s.raw, s.hash, xrp::FEE_DROPS, derive::addr_xrp(seed)?, 0)
        }
        "TRX" => {
            let block = tron::BlockRef::from_block(
                r.block_number.ok_or_else(|| missing("block"))?,
                r.block_id.as_deref().ok_or_else(|| missing("block"))?,
                r.block_time.ok_or_else(|| missing("block"))?,
                r.now_ms.ok_or_else(|| missing("time"))?,
            )?;
            let s = tron::sign_transfer(&derive::secp_privkey(seed, tron::KEY_PATH), &r.to, units, &block)?;
            (s.raw, s.hash, 0, derive::addr_trx(seed)?, 0)
        }
        _ => {
            let own = derive::addr_ada(seed)?;
            let utxos = r.utxos.ok_or_else(|| missing("coins"))?;
            let s = cardano::sign_transfer(&derive::ed25519_seed32(seed, cardano::KEY_PATH), &own, &r.to, units, &utxos, r.ttl.ok_or_else(|| missing("ttl"))?)?;
            (s.raw, s.hash, s.fee, own, s.change)
        }
    };
    Ok(serde_json::json!({
        "raw": raw, "hash": hash, "from": from,
        "fee": fee.to_string(), "change": change.to_string(), "amount_units": units.to_string(),
    }))
}

/// Signs a Solana, XRP, Tron or Cardano transfer. `request` is JSON with
/// {chain, to, amount} and what that chain needs: Solana {recent_blockhash};
/// XRP {sequence, last_ledger, destination_tag?}; Tron {block_number,
/// block_id, block_time, now_ms}; Cardano {utxos: [{tx_hash, tx_index, value}],
/// ttl}. Returns {raw, hash, from, fee, change, amount_units}. Nothing is sent.
///
/// # Safety
/// `seed` must point to `seed_len` readable bytes; `request` must be a
/// NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn ego_wallet_sign_transfer(seed: *const u8, seed_len: usize, request: *const c_char) -> *mut c_char {
    let Some(seed) = seed_from(seed, seed_len) else {
        return error("The seed must be 32 bytes.");
    };
    if request.is_null() {
        return error("No request.");
    }
    let request = std::ffi::CStr::from_ptr(request).to_string_lossy();
    match sign_transfer(seed, &request) {
        Ok(v) => to_c(v),
        Err(e) => error(&e),
    }
}

#[derive(serde::Deserialize)]
struct IouRequest {
    kind: String,
    mainnet_address: String,
    testnet_address: String,
    password: String,
    now: i64,
    pay_symbol: Option<String>,
    pay_amount: Option<f64>,
    pay_usd_price: Option<f64>,
    presale_price: Option<f64>,
    session_id: Option<String>,
    egoc_amount: Option<f64>,
    usd_amount: Option<f64>,
}

fn presale_iou(request: &str) -> Result<serde_json::Value, String> {
    use crate::presale;
    let r: IouRequest = serde_json::from_str(request).map_err(|e| format!("Bad request: {e}"))?;
    let buyer = presale::Buyer { mainnet_address: &r.mainnet_address, testnet_address: &r.testnet_address };
    let need = |v: Option<f64>, what: &str| v.ok_or_else(|| format!("Missing {what}."));
    match r.kind.as_str() {
        "crypto" => presale::crypto_iou(
            &buyer,
            r.pay_symbol.as_deref().ok_or("Missing coin.")?,
            need(r.pay_amount, "amount")?,
            need(r.pay_usd_price, "coin price")?,
            need(r.presale_price, "pre-sale price")?,
            &r.password,
            r.now,
        ),
        "stripe" => presale::stripe_iou(
            &buyer,
            r.session_id.as_deref().ok_or("Missing session.")?,
            need(r.egoc_amount, "EGOC amount")?,
            need(r.usd_amount, "USD amount")?,
            &r.password,
            r.now,
        ),
        _ => Err("Unknown kind.".into()),
    }
}

/// Writes a pre-sale IOU exactly as Ego Desktop does. `request` is JSON:
/// {kind: "crypto"|"stripe", mainnet_address, testnet_address, password, now,
/// crypto: pay_symbol, pay_amount, pay_usd_price, presale_price; stripe:
/// session_id, egoc_amount, usd_amount}. Returns the IOU file's JSON.
///
/// # Safety
/// `request` must be a NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn ego_wallet_presale_iou(request: *const c_char) -> *mut c_char {
    if request.is_null() {
        return error("No request.");
    }
    match presale_iou(&std::ffi::CStr::from_ptr(request).to_string_lossy()) {
        Ok(v) => to_c(v),
        Err(e) => error(&e),
    }
}

/// The allocation record inside an IOU file, given its password.
///
/// # Safety
/// Both arguments must be NUL-terminated strings.
#[no_mangle]
pub unsafe extern "C" fn ego_wallet_presale_open(iou: *const c_char, password: *const c_char) -> *mut c_char {
    if iou.is_null() || password.is_null() {
        return error("No IOU.");
    }
    let iou = std::ffi::CStr::from_ptr(iou).to_string_lossy();
    let password = std::ffi::CStr::from_ptr(password).to_string_lossy();
    let parsed: serde_json::Value = match serde_json::from_str(&iou) {
        Ok(v) => v,
        Err(e) => return error(&format!("Invalid IOU file: {e}")),
    };
    match crate::presale::open_iou(&parsed, &password) {
        Ok(v) => to_c(v),
        Err(e) => error(&e),
    }
}

fn bytes32(hex_str: &str) -> Result<[u8; 32], String> {
    hex::decode(hex_str).ok().and_then(|v| v.try_into().ok()).ok_or_else(|| "Not 32 hex bytes.".to_string())
}

#[derive(serde::Deserialize)]
struct NotesRequest {
    domain: String,
    from: u32,
    count: u32,
    #[serde(default)]
    network: Option<String>,
}

#[derive(serde::Deserialize)]
struct ValuesRequest {
    /// [commitment, leaf] pairs, hex.
    pairs: Vec<(String, String)>,
}

#[derive(serde::Deserialize)]
struct DepositRequest {
    amount_uegoc: u64,
    start_index: u32,
    #[serde(default)]
    network: Option<String>,
}

#[derive(serde::Deserialize)]
struct UnshieldRequest {
    leaves: Vec<String>,
    spends: Vec<crate::shielded::Spend>,
    recipient: String,
    fee_uegoc: u64,
    #[serde(default)]
    network: Option<String>,
}

fn shielded_call(kind: &str, seed: &[u8], request: &str) -> Result<serde_json::Value, String> {
    use crate::shielded;
    let bad = |e: serde_json::Error| format!("Bad request: {e}");
    match kind {
        "notes" => {
            let r: NotesRequest = serde_json::from_str(request).map_err(bad)?;
            let net = shielded::Network::named(r.network.as_deref())?;
            if !shielded::DOMAINS.contains(&r.domain.as_str()) || r.count > 500 {
                return Err("Bad note range.".into());
            }
            let mut out = Vec::new();
            for index in r.from..r.from.saturating_add(r.count) {
                let (c, nf) = shielded::note_ids_on(net, seed, &r.domain, index)?;
                out.push(serde_json::json!({ "index": index, "commitment": hex::encode(c), "nullifier": hex::encode(nf) }));
            }
            Ok(serde_json::Value::Array(out))
        }
        "values" => {
            let r: ValuesRequest = serde_json::from_str(request).map_err(bad)?;
            let mut out = Vec::new();
            for (c, l) in &r.pairs {
                out.push(serde_json::json!(shielded::value_of(&bytes32(c)?, &bytes32(l)?)));
            }
            Ok(serde_json::Value::Array(out))
        }
        "deposit" => {
            let r: DepositRequest = serde_json::from_str(request).map_err(bad)?;
            let net = shielded::Network::named(r.network.as_deref())?;
            let (values, remainder) = shielded::denominate(r.amount_uegoc);
            if values.is_empty() {
                return Err("Shield at least 1 EGOC; notes come in fixed sizes.".into());
            }
            let mut notes = Vec::new();
            for (i, value) in values.iter().enumerate() {
                let index = r.start_index.checked_add(i as u32).ok_or("No note index is left.")?;
                let (c, _) = shielded::note_ids_on(net, seed, shielded::PHONE_DOMAIN, index)?;
                notes.push(serde_json::json!({
                    "value_uegoc": value, "index": index, "commitment": hex::encode(c), "memo": shielded::shield_memo(&c),
                }));
            }
            Ok(serde_json::json!({ "notes": notes, "remainder_uegoc": remainder, "to": net.pool_address(), "tx_type": shielded::TX_SHIELD }))
        }
        "unshield" => {
            let r: UnshieldRequest = serde_json::from_str(request).map_err(bad)?;
            let net = shielded::Network::named(r.network.as_deref())?;
            let leaves = r.leaves.iter().map(|l| bytes32(l)).collect::<Result<Vec<_>, _>>()?;
            let body = shielded::unshield_on(net, seed, &leaves, &r.spends, &r.recipient, r.fee_uegoc)?;
            Ok(serde_json::json!({
                "hash": body.tx_hash(), "call_args": body.canonical_json(), "from": net.pool_address(),
                "to": r.recipient, "amount_uegoc": body.amount_uegoc, "fee_uegoc": body.fee_uegoc, "tx_type": shielded::TX_UNSHIELD,
            }))
        }
        _ => Err("Unknown call.".into()),
    }
}

/// Shielded EGOC as in Ego Desktop. `kind` is "notes" ({domain, from, count}
/// → [{index, commitment, nullifier}]), "values" ({pairs: [[commitment,
/// leaf]]} → [value or null]), "deposit" ({amount_uegoc, start_index} →
/// {notes: [{value_uegoc, index, commitment, memo}], remainder_uegoc, to,
/// tx_type}, phone domain) or "unshield" ({leaves, spends: [{domain, index,
/// value_uegoc, leaf_index}], recipient, fee_uegoc} → {hash, call_args, from,
/// to, amount_uegoc, fee_uegoc, tx_type}, with STARK proofs). Nothing is sent.
///
/// # Safety
/// `seed` must point to `seed_len` readable bytes; `kind` and `request` must be
/// NUL-terminated strings.
#[no_mangle]
pub unsafe extern "C" fn ego_wallet_shielded(kind: *const c_char, seed: *const u8, seed_len: usize, request: *const c_char) -> *mut c_char {
    let Some(seed) = seed_from(seed, seed_len) else {
        return error("The seed must be 32 bytes.");
    };
    if kind.is_null() || request.is_null() {
        return error("No request.");
    }
    let kind = std::ffi::CStr::from_ptr(kind).to_string_lossy();
    let request = std::ffi::CStr::from_ptr(request).to_string_lossy();
    match shielded_call(&kind, seed, &request) {
        Ok(v) => to_c(v),
        Err(e) => error(&e),
    }
}

/// The wallet's Dilithium (ML-DSA-44) public key for a 32-byte Ego seed, the
/// same key Ego Desktop makes from it: {"public_key": hex}.
///
/// # Safety
/// `seed` must point to `seed_len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn ego_wallet_dilithium_public_key(seed: *const u8, seed_len: usize) -> *mut c_char {
    let Some(seed) = seed_from(seed, seed_len) else {
        return error("The seed must be 32 bytes.");
    };
    match crate::dilithium::public_key(seed) {
        Ok(pk) => to_c(serde_json::json!({ "public_key": hex::encode(pk) })),
        Err(e) => error(&e),
    }
}

/// Signs `message` (a transaction's signing bytes) with the wallet's Dilithium
/// key, deterministically and with an empty context as Ego Desktop does:
/// {"signature": hex}.
///
/// # Safety
/// `seed` must point to `seed_len` readable bytes and `message` to
/// `message_len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn ego_wallet_dilithium_sign(
    seed: *const u8,
    seed_len: usize,
    message: *const u8,
    message_len: usize,
) -> *mut c_char {
    let Some(seed) = seed_from(seed, seed_len) else {
        return error("The seed must be 32 bytes.");
    };
    let message = if message_len == 0 {
        &[][..]
    } else if message.is_null() {
        return error("No message.");
    } else {
        std::slice::from_raw_parts(message, message_len)
    };
    match crate::dilithium::sign(seed, message) {
        Ok(sig) => to_c(serde_json::json!({ "signature": hex::encode(sig) })),
        Err(e) => error(&e),
    }
}

fn field<'a>(r: &'a serde_json::Value, name: &str) -> &'a str {
    r[name].as_str().unwrap_or_default()
}

fn ed_key(r: &serde_json::Value, name: &str) -> Result<[u8; 32], String> {
    hex::decode(field(r, name).trim())
        .ok()
        .and_then(|b| <[u8; 32]>::try_from(b).ok())
        .ok_or_else(|| format!("{name} must be a 32-byte hex key."))
}

fn pin_of(r: &serde_json::Value) -> Option<[u8; 32]> {
    hex::decode(field(r, "pin")).ok().and_then(|b| <[u8; 32]>::try_from(b).ok())
}

fn signed_of(r: &serde_json::Value, ed: &str) -> crate::messenger::Signed {
    crate::messenger::Signed {
        ed: field(r, ed).to_string(),
        dil_pk: field(r, "dil_pk").to_string(),
        dil_sig: field(r, "dil_sig").to_string(),
    }
}

fn contact_fields(r: &serde_json::Value) -> crate::messenger::ContactFields<'_> {
    crate::messenger::ContactFields {
        kind: field(r, "kind"),
        from: field(r, "from"),
        to: field(r, "to"),
        name: field(r, "name"),
        ed25519: field(r, "ed25519"),
        kyber: field(r, "kyber"),
        shared_key: field(r, "shared_key"),
        endpoint: field(r, "endpoint"),
        extra: field(r, "extra"),
    }
}

fn pq_fields(r: &serde_json::Value) -> Vec<&str> {
    r["fields"].as_array().map(|a| a.iter().filter_map(|v| v.as_str()).collect()).unwrap_or_default()
}

fn random<const N: usize>() -> Result<[u8; N], String> {
    let mut out = [0u8; N];
    getrandom::getrandom(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

fn messenger_call(kind: &str, seed: &[u8], request: &str) -> Result<serde_json::Value, String> {
    use crate::messenger as m;
    use serde_json::json;
    let r: serde_json::Value = if request.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(request).map_err(|e| format!("Bad request: {e}"))?
    };
    match kind {
        "kem_public" => Ok(json!({ "mlkem": m::kem_public_hex(seed).ok_or("The seed must be 32 bytes.")? })),
        "kem_digest" => Ok(json!({ "digest": m::kem_digest(field(&r, "key")) })),
        "base" => Ok(json!({ "base": m::base_of(field(&r, "key")) })),
        "tag" => {
            let root: [u8; 32] = hex::decode(field(&r, "root")).ok().and_then(|b| b.try_into().ok()).ok_or("root must be 32 bytes.")?;
            Ok(json!({ "tag": m::tag(&root, field(&r, "label")) }))
        }
        "make_rekey" => {
            let peer_ed = ed_key(&r, "peer_ed25519")?;
            let k = m::make_rekey_for(seed, field(&r, "me"), field(&r, "peer"), field(&r, "shared_key"), &peer_ed, field(&r, "peer_mlkem"))
                .ok_or("The contact's keys can't be used for the switch.")?;
            Ok(json!({ "base": k.base, "kem_ct": k.kem_ct, "eph": k.eph, "confirm": k.confirm, "root": hex::encode(k.root), "ack": m::tag(&k.root, "ack") }))
        }
        "accept_rekey" => {
            let root = m::accept_rekey(seed, field(&r, "me"), field(&r, "from"), field(&r, "old_key"), field(&r, "kem_ct"), field(&r, "eph"), field(&r, "confirm"))
                .ok_or("The switch does not confirm.")?;
            Ok(json!({ "root": hex::encode(root), "ack": m::tag(&root, "ack") }))
        }
        "seal" => {
            let to = ed_key(&r, "to_ed25519")?;
            let kem = Some(field(&r, "to_mlkem")).filter(|k| !k.is_empty());
            let nonce = random::<12>()?;
            let s = m::seal(&to, kem, field(&r, "plaintext").as_bytes(), random::<32>()?, random::<32>()?, nonce)
                .ok_or("The contact's key can't be used to seal.")?;
            Ok(json!({ "eph_pub": s.eph_pub, "nonce": hex::encode(nonce), "ct": s.ct }))
        }
        "open" => {
            let pt = m::open(seed, field(&r, "eph_pub"), field(&r, "nonce"), field(&r, "ct")).ok_or("This envelope is not for this wallet.")?;
            Ok(json!({ "plaintext": String::from_utf8(pt).map_err(|_| "The envelope is not text.")? }))
        }
        "pq_sign" => {
            let s = m::sign_both(seed, &m::pq_bytes(field(&r, "kind"), field(&r, "from"), field(&r, "to"), &pq_fields(&r)))?;
            Ok(json!({ "ed_sig": s.ed, "dil_pk": s.dil_pk, "dil_sig": s.dil_sig }))
        }
        "pq_verify" => {
            let ed = ed_key(&r, "ed25519")?;
            let msg = m::pq_bytes(field(&r, "kind"), field(&r, "from"), field(&r, "to"), &pq_fields(&r));
            Ok(json!({ "ok": m::verify_both(&ed, &msg, &signed_of(&r, "ed_sig"), pin_of(&r)) }))
        }
        "contact_sign" => {
            let s = m::sign_both(seed, &m::contact_bytes(&contact_fields(&r)))?;
            Ok(json!({ "ed": s.ed, "dil_pk": s.dil_pk, "dil_sig": s.dil_sig }))
        }
        "contact_verify" => {
            let ed = ed_key(&r, "ed25519")?;
            let msg = m::contact_bytes(&contact_fields(&r));
            Ok(json!({ "ok": m::verify_both(&ed, &msg, &signed_of(&r, "ed"), pin_of(&r)) }))
        }
        _ => Err(format!("Unknown messenger call {kind}.")),
    }
}

#[no_mangle]
pub unsafe extern "C" fn ego_wallet_messenger(kind: *const c_char, seed: *const u8, seed_len: usize, request: *const c_char) -> *mut c_char {
    if kind.is_null() || request.is_null() {
        return error("Missing kind or request.");
    }
    let kind = std::ffi::CStr::from_ptr(kind).to_string_lossy();
    let request = std::ffi::CStr::from_ptr(request).to_string_lossy();
    let empty = [0u8; 0];
    let seed = seed_from(seed, seed_len).unwrap_or(&empty);
    match messenger_call(&kind, seed, &request) {
        Ok(v) => to_c(v),
        Err(e) => error(&e),
    }
}

/// Frees a string returned by this library.
///
/// # Safety
/// `s` must come from this library and not be freed twice.
#[no_mangle]
pub unsafe extern "C" fn ego_wallet_string_free(s: *mut c_char) {
    if !s.is_null() {
        drop(CString::from_raw(s));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    fn call(seed: &[u8]) -> serde_json::Value {
        unsafe {
            let raw = ego_wallet_addresses(seed.as_ptr(), seed.len());
            let value = serde_json::from_str(CStr::from_ptr(raw).to_str().unwrap()).unwrap();
            ego_wallet_string_free(raw);
            value
        }
    }

    #[test]
    fn addresses_come_back_as_json() {
        let list = call(&[7u8; 32]);
        assert_eq!(list.as_array().unwrap().len(), 9);
        assert_eq!(list[0]["symbol"], "BTC");
        assert_eq!(list[0]["address"], crate::derive::external_addresses(&[7u8; 32]).unwrap()[0].address);
    }

    #[test]
    fn evm_transfers_are_signed_from_the_seed() {
        let seed = [7u8; 32];
        let to = "0x00000000000000000000000000000000000000ab";
        let eth = sign_evm(&seed, &format!(r#"{{"chain":"ETH","nonce":3,"gas_price":"10","to":"{to}","amount":"0.5","decimals":18}}"#)).unwrap();
        assert_eq!(eth["from"], crate::derive::addr_evm(&seed, "ego:ethereum:0").unwrap());
        assert_eq!(eth["gas_price"], "12", "Ego Desktop adds 20%");
        assert_eq!(eth["gas_limit"], "21000");
        assert_eq!(eth["fee"], "252000");
        assert_eq!(eth["amount_units"], "500000000000000000");
        assert!(eth["raw"].as_str().unwrap().starts_with("0xf8"));

        let usdt = sign_evm(&seed, &format!(r#"{{"chain":"ETH","nonce":3,"gas_price":"10","to":"{to}","amount":"1","decimals":6,"contract":"0xdAC17F958D2ee523a2206206994597C13D831ec7"}}"#)).unwrap();
        assert_eq!(usdt["gas_limit"], "120000");
        assert_eq!(usdt["amount_units"], "1000000");
        assert!(usdt["raw"].as_str().unwrap().contains("a9059cbb"), "token transfers call transfer()");

        let bnb = sign_evm(&seed, &format!(r#"{{"chain":"BNB","nonce":0,"gas_price":"10","to":"{to}","amount":"1","decimals":18}}"#)).unwrap();
        assert_eq!(bnb["from"], crate::derive::addr_evm(&seed, "ego:bnb:0").unwrap(), "BNB has its own key");

        for bad in [
            format!(r#"{{"chain":"ETH","nonce":0,"gas_price":"10","to":"0x12","amount":"1","decimals":18}}"#),
            format!(r#"{{"chain":"ETH","nonce":0,"gas_price":"10","to":"{to}","amount":"0","decimals":18}}"#),
            format!(r#"{{"chain":"DOGE","nonce":0,"gas_price":"10","to":"{to}","amount":"1","decimals":8}}"#),
        ] {
            assert!(sign_evm(&seed, &bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn bitcoin_and_litecoin_transfers_are_signed_from_the_seed() {
        let seed = [7u8; 32];
        let utxos = r#"[{"txid":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","vout":0,"value":120000}]"#;
        let btc = sign_utxo(&seed, &format!(r#"{{"chain":"BTC","to":"bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4","amount":"0.001","fee_rate":2,"utxos":{utxos}}}"#)).unwrap();
        assert_eq!(btc["from"], crate::derive::addr_btc_like(&seed, "ego:bitcoin:0", "bc").unwrap());
        assert_eq!(btc["amount_units"], "100000");
        assert_eq!(btc["fee"], (crate::utxo::estimated_vsize(1) * 2).to_string());
        assert_eq!(btc["inputs"], 1);
        let ltc = sign_utxo(&seed, &format!(r#"{{"chain":"LTC","to":"ltc1qr07zu594qf63xm7l7x6pu3a2v39m2z6hh5pp4t","amount":"0.001","fee_rate":2,"utxos":{utxos}}}"#)).unwrap();
        assert_eq!(ltc["from"], crate::derive::addr_btc_like(&seed, "ego:litecoin:0", "ltc").unwrap());
        assert!(sign_utxo(&seed, &format!(r#"{{"chain":"BTC","to":"ltc1qr07zu594qf63xm7l7x6pu3a2v39m2z6hh5pp4t","amount":"0.001","fee_rate":2,"utxos":{utxos}}}"#)).is_err());
        assert!(sign_utxo(&seed, &format!(r#"{{"chain":"BTC","to":"bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4","amount":"0.000000001","fee_rate":2,"utxos":{utxos}}}"#)).is_err());
    }

    #[test]
    fn every_other_chain_signs_from_the_seed() {
        let seed = [7u8; 32];
        let sol_to = bs58::encode([8u8; 32]).into_string();
        let bh = bs58::encode([9u8; 32]).into_string();
        let sol = sign_transfer(&seed, &format!(r#"{{"chain":"SOL","to":"{sol_to}","amount":"0.25","recent_blockhash":"{bh}"}}"#)).unwrap();
        assert_eq!(sol["amount_units"], "250000000");
        assert_eq!(sol["from"], crate::derive::addr_sol(&seed).unwrap());
        let xrp = sign_transfer(&seed, r#"{"chain":"XRP","to":"rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh","amount":"2","sequence":3,"last_ledger":100,"destination_tag":42}"#).unwrap();
        assert_eq!(xrp["amount_units"], "2000000");
        assert_eq!(xrp["fee"], "12");
        let trx = sign_transfer(&seed, r#"{"chain":"TRX","to":"TNXoiAJ3dct8Fjg4M9fkLFh9S2v9TXc32G","amount":"1.5","block_number":86976223,"block_id":"00000000052f26df25a3ef2c7e9b9e3a653218ed512e731e280370ebd5bea240","block_time":1791601473000,"now_ms":1791601474000}"#).unwrap();
        assert_eq!(trx["amount_units"], "1500000");
        let ada_to = crate::derive::addr_ada(&[8u8; 32]).unwrap();
        let ada = sign_transfer(&seed, &format!(r#"{{"chain":"ADA","to":"{ada_to}","amount":"2","ttl":5,"utxos":[{{"tx_hash":"{}","tx_index":0,"value":9000000}}]}}"#, "cc".repeat(32))).unwrap();
        assert_eq!(ada["from"], crate::derive::addr_ada(&seed).unwrap());
        assert!(sign_transfer(&seed, r#"{"chain":"XRP","to":"rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh","amount":"2"}"#).is_err(), "needs a sequence");
        assert!(sign_transfer(&seed, r#"{"chain":"XRP","to":"rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh","amount":"0.0000001","sequence":1,"last_ledger":2}"#).is_err());
        let doge_to = crate::derive::base58check(0x1e, &[4u8; 20]);
        let doge = sign_utxo(&seed, &format!(r#"{{"chain":"DOGE","to":"{doge_to}","amount":"5","fee_rate":1,"utxos":[{{"txid":"{}","vout":0,"value":2000000000}}]}}"#, "dd".repeat(32))).unwrap();
        assert_eq!(doge["from"], crate::derive::addr_doge(&seed).unwrap());
        assert_eq!(doge["fee"], "1000000");
    }

    #[test]
    fn shielded_calls_round_trip() {
        let seed = [7u8; 32];
        let notes = shielded_call("notes", &seed, r#"{"domain":"ios","from":0,"count":3}"#).unwrap();
        assert_eq!(notes.as_array().unwrap().len(), 3);
        let deposit = shielded_call("deposit", &seed, r#"{"amount_uegoc":11500000,"start_index":4}"#).unwrap();
        assert_eq!(deposit["notes"][0]["value_uegoc"], 10_000_000);
        assert_eq!(deposit["notes"][1]["index"], 5);
        assert_eq!(deposit["remainder_uegoc"], 500_000);
        assert!(deposit["notes"][0]["memo"].as_str().unwrap().starts_with("shield:"));
        assert!(shielded_call("deposit", &seed, r#"{"amount_uegoc":5,"start_index":0}"#).is_err());
        assert!(shielded_call("notes", &seed, r#"{"domain":"other","from":0,"count":1}"#).is_err());

        let main = shielded_call("deposit", &seed, r#"{"amount_uegoc":1000000,"start_index":0,"network":"mainnet"}"#).unwrap();
        let test = shielded_call("deposit", &seed, r#"{"amount_uegoc":1000000,"start_index":0,"network":"testnet"}"#).unwrap();
        assert_eq!(main["to"], "ego1shieldedpool000000000000000000000000000");
        assert_eq!(test["to"], "egot1shieldedpool000000000000000000000000000");
        assert_ne!(main["notes"][0]["commitment"], test["notes"][0]["commitment"]);
        let (c, _) = crate::shielded::note_ids_on(crate::shielded::Network::Mainnet, &seed, "ios", 0).unwrap();
        assert_eq!(main["notes"][0]["commitment"], hex::encode(c));
        let listed = shielded_call("notes", &seed, r#"{"domain":"ios","from":0,"count":1,"network":"mainnet"}"#).unwrap();
        assert_eq!(listed[0]["commitment"], main["notes"][0]["commitment"]);
        assert!(shielded_call("notes", &seed, r#"{"domain":"ios","from":0,"count":1,"network":"devnet"}"#).is_err());
    }

    #[test]
    fn a_wrong_size_seed_is_an_error() {
        assert!(call(&[7u8; 16])["error"].is_string());
        unsafe { ego_wallet_string_free(std::ptr::null_mut()) };
    }
}

unsafe fn text_from<'a>(ptr: *const c_char) -> Option<&'a str> {
    (!ptr.is_null()).then(|| std::ffi::CStr::from_ptr(ptr).to_str().ok()).flatten()
}

#[no_mangle]
pub unsafe extern "C" fn ego_ai_answer(question: *const c_char, last_question: *const c_char) -> *mut c_char {
    let Some(question) = text_from(question) else {
        return error("The question must be text.");
    };
    let answer = crate::ai::answer(question, text_from(last_question).filter(|t| !t.is_empty()));
    to_c(serde_json::json!({ "answer": answer }))
}
