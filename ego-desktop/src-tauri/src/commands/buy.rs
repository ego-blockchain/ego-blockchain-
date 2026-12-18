use crate::commands::wallet::{payments_proxy_base, proxy_client, proxy_error};
use crate::error::EgoDesktopError;
use crate::ledger::{BuyRecord, Ledger};
use crate::sale_chain::Voucher;
use std::collections::HashMap;
use std::sync::Mutex;

const RESEND_SECS: i64 = 60;
const CHECK_PENDING_FOR_SECS: i64 = 3 * 86_400;

fn net_err(e: impl ToString) -> EgoDesktopError {
    EgoDesktopError::NetworkError(e.to_string())
}

fn open_or_err() -> Result<(), EgoDesktopError> {
    if crate::sale_chain::active() {
        Ok(())
    } else {
        Err(EgoDesktopError::ConfigError("Buy opens with the Ego mainnet".into()))
    }
}

fn my_address() -> Result<String, EgoDesktopError> {
    let a = Ledger::load().address;
    if a.is_empty() {
        return Err(EgoDesktopError::WalletError("Open a wallet first".into()));
    }
    Ok(a)
}

async fn get_json(path: &str) -> Result<serde_json::Value, EgoDesktopError> {
    let json: serde_json::Value = proxy_client()
        .get(format!("{}{}", payments_proxy_base(), path))
        .send()
        .await
        .map_err(net_err)?
        .json()
        .await
        .map_err(net_err)?;
    match proxy_error(&json) {
        Some(e) => Err(e),
        None => Ok(json),
    }
}

async fn post_json(path: &str, body: serde_json::Value) -> Result<serde_json::Value, EgoDesktopError> {
    let json: serde_json::Value = proxy_client()
        .post(format!("{}{}", payments_proxy_base(), path))
        .json(&body)
        .send()
        .await
        .map_err(net_err)?
        .json()
        .await
        .map_err(net_err)?;
    match proxy_error(&json) {
        Some(e) => Err(e),
        None => Ok(json),
    }
}

fn micro(v: &serde_json::Value) -> u64 {
    v.as_str().and_then(|s| s.parse().ok()).or_else(|| v.as_u64()).unwrap_or(0)
}

fn save_record(rec: &BuyRecord) {
    let mut l = Ledger::load();
    match l.buy_records.iter_mut().find(|r| r.payment_id == rec.payment_id) {
        Some(r) => *r = rec.clone(),
        None => l.buy_records.push(rec.clone()),
    }
    let _ = l.save();
}

fn record(payment_id: &str) -> Option<BuyRecord> {
    Ledger::load().buy_records.into_iter().find(|r| r.payment_id == payment_id)
}

pub fn voucher_fits(rec: &BuyRecord, v: &Voucher, sale: &str, chain_id: u8) -> Result<(), String> {
    if v.to != rec.address {
        return Err("the voucher pays another wallet".into());
    }
    if v.amount == 0 || v.amount > rec.egoc_micro {
        return Err("the voucher amount does not match the purchase".into());
    }
    crate::sale_chain::voucher_ok(v, sale, chain_id)
}

#[tauri::command]
pub async fn buy_config() -> Result<serde_json::Value, EgoDesktopError> {
    open_or_err()?;
    let cfg = get_json("/buy/config").await?;
    if cfg["sale_wallet"].as_str() != Some(crate::sale_chain::sale_addr()) {
        return Err(EgoDesktopError::ConfigError(
            "The payment server's sale wallet is not the one this chain pays from, so buying is stopped to keep your money safe".into(),
        ));
    }
    Ok(cfg)
}

#[tauri::command]
pub async fn buy_card(usd: f64) -> Result<BuyRecord, EgoDesktopError> {
    open_or_err()?;
    let address = my_address()?;
    let r = post_json("/buy/card", serde_json::json!({ "usd": usd, "address": address })).await?;
    let rec = BuyRecord {
        payment_id: r["payment_id"].as_str().unwrap_or_default().to_string(),
        method: "card".into(),
        address,
        usd: r["usd"].as_f64().unwrap_or(usd),
        egoc_micro: micro(&r["egoc_micro"]),
        created: chrono::Utc::now().timestamp(),
        status: "pending".into(),
        deposit_address: r["checkout_url"].as_str().unwrap_or_default().to_string(),
        ..BuyRecord::default()
    };
    if rec.payment_id.is_empty() || rec.deposit_address.is_empty() {
        return Err(net_err("The payment server did not open a checkout"));
    }
    save_record(&rec);
    Ok(rec)
}

#[tauri::command]
pub async fn buy_crypto(coin: String, amount: f64) -> Result<BuyRecord, EgoDesktopError> {
    open_or_err()?;
    let address = my_address()?;
    let r = post_json("/buy/crypto", serde_json::json!({ "coin": coin, "amount": amount, "address": address })).await?;
    let rec = BuyRecord {
        payment_id: r["payment_id"].as_str().unwrap_or_default().to_string(),
        method: "crypto".into(),
        address,
        usd: r["usd"].as_f64().unwrap_or(0.0),
        egoc_micro: micro(&r["egoc_micro"]),
        created: chrono::Utc::now().timestamp(),
        status: "pending".into(),
        deposit_address: r["deposit_address"].as_str().unwrap_or_default().to_string(),
        deposit_extra_id: r["deposit_extra_id"].as_str().unwrap_or_default().to_string(),
        pay_coin: coin.to_uppercase(),
        pay_amount: amount,
        ..BuyRecord::default()
    };
    if rec.payment_id.is_empty() || rec.deposit_address.is_empty() {
        return Err(net_err("The payment server did not give a deposit address"));
    }
    save_record(&rec);
    Ok(rec)
}

pub async fn refresh(payment_id: &str) -> Result<BuyRecord, EgoDesktopError> {
    let mut rec = record(payment_id).ok_or_else(|| EgoDesktopError::WalletError("Unknown purchase".into()))?;
    if rec.voucher.is_none() {
        let s = get_json(&format!("/buy/status/{}", payment_id)).await?;
        if let Some(status) = s["status"].as_str() {
            rec.status = status.to_string();
        }
        if let Some(v) = s.get("voucher").filter(|v| !v.is_null()).and_then(|v| serde_json::from_value::<Voucher>(v.clone()).ok()) {
            voucher_fits(&rec, &v, crate::sale_chain::sale_addr(), crate::net::CHAIN_ID)
                .map_err(|e| EgoDesktopError::WalletError(format!("The payment server sent a voucher this chain would refuse: {e}")))?;
            rec.egoc_micro = v.amount;
            rec.voucher = Some(v);
            rec.status = "paid".into();
        }
        save_record(&rec);
    }
    if rec.voucher.is_some() && rec.status != "received" {
        let id = rec.payment_id.clone();
        tokio::task::spawn_blocking(move || send_claim(&id)).await.ok();
        rec = record(payment_id).unwrap_or(rec);
    }
    Ok(rec)
}

#[tauri::command]
pub async fn buy_check(payment_id: String) -> Result<BuyRecord, EgoDesktopError> {
    open_or_err()?;
    refresh(&payment_id).await
}

#[tauri::command]
pub async fn buy_list() -> Result<Vec<BuyRecord>, EgoDesktopError> {
    let mut list = Ledger::load().buy_records;
    list.sort_by(|a, b| b.created.cmp(&a.created));
    Ok(list)
}

fn last_sent() -> &'static Mutex<HashMap<String, i64>> {
    static M: std::sync::OnceLock<Mutex<HashMap<String, i64>>> = std::sync::OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn send_claim(payment_id: &str) {
    if !crate::sale_chain::active() {
        return;
    }
    let Some(mut rec) = record(payment_id) else { return };
    let Some(v) = rec.voucher.clone() else { return };
    let ov = crate::drs::Ov::new(crate::chain_db::global_db());
    if let Some(u) = crate::sale_chain::used(&ov, &v.id) {
        if rec.status != "received" {
            rec.status = "received".into();
            rec.claim_tx = u.tx;
            save_record(&rec);
            tracing::info!("[Sale] {} uEGOC from purchase {} are in the wallet", u.amount, rec.payment_id);
        }
        return;
    }
    let ledger = Ledger::load();
    if ledger.address != rec.address {
        return;
    }
    let now = chrono::Utc::now().timestamp();
    {
        let mut m = last_sent().lock().unwrap_or_else(|e| e.into_inner());
        if now - m.get(payment_id).copied().unwrap_or(0) < RESEND_SECS {
            return;
        }
        m.insert(payment_id.to_string(), now);
    }
    if let Some(pending) = crate::mempool::get_mempool()
        .peek_all()
        .into_iter()
        .find(|t| t.from == rec.address && crate::sale_chain::is_sale_claim(t) && t.call_args.contains(&v.id))
    {
        tauri::async_runtime::spawn(async move { crate::p2p::broadcast_pending_tx(pending).await });
        return;
    }
    let Some(seed) = crate::p2p::get_ed25519_seed() else { return };
    let nonce = crate::ledger::next_nonce_for(&ledger.address, ledger.nonce);
    let Some(tx) = crate::sale_chain::claim_tx(&seed, &ledger.address, &v, nonce, now) else { return };
    match crate::mempool::get_mempool().push(tx.clone()) {
        Ok(()) => {
            let mut l = Ledger::load();
            l.nonce = nonce;
            let _ = l.save();
            rec.claim_tx = tx.hash.clone();
            rec.status = "claiming".into();
            save_record(&rec);
            tracing::info!("[Sale] claiming {} uEGOC for purchase {}", v.amount, rec.payment_id);
            tauri::async_runtime::spawn(async move { crate::p2p::broadcast_pending_tx(tx).await });
        }
        Err(e) => tracing::warn!("[Sale] claim for purchase {} not sent: {e}", rec.payment_id),
    }
}

pub async fn tick() {
    if !crate::sale_chain::active() {
        return;
    }
    let now = chrono::Utc::now().timestamp();
    for rec in Ledger::load().buy_records {
        if rec.status == "received" {
            continue;
        }
        if rec.voucher.is_some() {
            let id = rec.payment_id.clone();
            tokio::task::spawn_blocking(move || send_claim(&id)).await.ok();
        } else if rec.status == "pending" && now - rec.created < CHECK_PENDING_FOR_SECS {
            let _ = refresh(&rec.payment_id).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_takes_only_a_voucher_for_its_own_wallet_and_amount() {
        if !crate::net::is_mainnet() {
            return;
        }
        let seed = [41u8; 32];
        let kp = ego_core::KeyPair::from_bytes(&seed).unwrap();
        let sale = kp.derive_bech32_address(0, ego_core::AddressType::EOA, "ego").unwrap();
        let me = ego_core::KeyPair::from_bytes(&[7u8; 32]).unwrap().derive_bech32_address(0, ego_core::AddressType::EOA, "ego").unwrap();
        let rec = BuyRecord { payment_id: "cs_1".into(), address: me.clone(), egoc_micro: 1_000_000, ..BuyRecord::default() };
        let good = crate::sale_chain::sign_voucher(&seed, &sale, 0, &"ab".repeat(32), &me, 1_000_000);
        assert!(voucher_fits(&rec, &good, &sale, 0).is_ok());
        let less = crate::sale_chain::sign_voucher(&seed, &sale, 0, &"ab".repeat(32), &me, 900_000);
        assert!(voucher_fits(&rec, &less, &sale, 0).is_ok(), "a crypto payment that swapped for less pays less");
        let more = crate::sale_chain::sign_voucher(&seed, &sale, 0, &"ab".repeat(32), &me, 2_000_000);
        assert!(voucher_fits(&rec, &more, &sale, 0).is_err());
        let other = crate::sale_chain::sign_voucher(&seed, &sale, 0, &"ab".repeat(32), &sale, 1_000_000);
        assert!(voucher_fits(&rec, &other, &sale, 0).is_err());
    }
}
