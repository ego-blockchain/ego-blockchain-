use crate::commands::wallet::{payments_proxy_base, proxy_client, proxy_error};
use crate::error::EgoDesktopError;
use crate::ledger::Ledger;

fn net_err(e: impl ToString) -> EgoDesktopError {
    EgoDesktopError::NetworkError(e.to_string())
}

fn my_address() -> String {
    Ledger::load().address
}

async fn read(resp: reqwest::Response) -> Result<serde_json::Value, EgoDesktopError> {
    let json: serde_json::Value = resp.json().await.map_err(net_err)?;
    match proxy_error(&json) {
        Some(e) => Err(e),
        None => Ok(json),
    }
}

#[tauri::command]
pub async fn game_day(full: Option<bool>) -> Result<serde_json::Value, EgoDesktopError> {
    let address = tokio::task::spawn_blocking(my_address).await.unwrap_or_default();
    let lite = if full.unwrap_or(false) { "0" } else { "1" };
    let resp = proxy_client()
        .get(format!("{}/game/day", payments_proxy_base()))
        .query(&[("net", crate::net::NAME), ("address", address.as_str()), ("lite", lite)])
        .send()
        .await
        .map_err(net_err)?;
    read(resp).await
}

#[tauri::command]
pub async fn game_solve(day: u64, level: u32, moves: Vec<u32>) -> Result<serde_json::Value, EgoDesktopError> {
    let address = tokio::task::spawn_blocking(my_address).await.unwrap_or_default();
    if address.is_empty() {
        return Err(EgoDesktopError::WalletError("Open a wallet first".into()));
    }
    let resp = proxy_client()
        .post(format!("{}/game/solve", payments_proxy_base()))
        .json(&serde_json::json!({
            "net": crate::net::NAME,
            "address": address,
            "day": day,
            "level": level,
            "moves": moves,
        }))
        .send()
        .await
        .map_err(net_err)?;
    read(resp).await
}

#[tauri::command]
pub async fn game_top() -> Result<serde_json::Value, EgoDesktopError> {
    let resp = proxy_client()
        .get(format!("{}/game/top", payments_proxy_base()))
        .query(&[("net", crate::net::NAME)])
        .send()
        .await
        .map_err(net_err)?;
    read(resp).await
}

#[tauri::command]
pub async fn game_hop_start() -> Result<serde_json::Value, EgoDesktopError> {
    let address = tokio::task::spawn_blocking(my_address).await.unwrap_or_default();
    if address.is_empty() {
        return Err(EgoDesktopError::WalletError("Open a wallet first".into()));
    }
    let resp = proxy_client()
        .post(format!("{}/game/hop/start", payments_proxy_base()))
        .json(&serde_json::json!({ "net": crate::net::NAME, "address": address }))
        .send()
        .await
        .map_err(net_err)?;
    read(resp).await
}

#[tauri::command]
pub async fn game_hop_finish(run: String, packed: String) -> Result<serde_json::Value, EgoDesktopError> {
    let address = tokio::task::spawn_blocking(my_address).await.unwrap_or_default();
    if address.is_empty() {
        return Err(EgoDesktopError::WalletError("Open a wallet first".into()));
    }
    let resp = proxy_client()
        .post(format!("{}/game/hop/finish", payments_proxy_base()))
        .json(&serde_json::json!({
            "net": crate::net::NAME,
            "address": address,
            "run": run,
            "packed": packed,
        }))
        .send()
        .await
        .map_err(net_err)?;
    read(resp).await
}

#[tauri::command]
pub async fn game_hop_top() -> Result<serde_json::Value, EgoDesktopError> {
    let address = tokio::task::spawn_blocking(my_address).await.unwrap_or_default();
    let resp = proxy_client()
        .get(format!("{}/game/hop/top", payments_proxy_base()))
        .query(&[("net", crate::net::NAME), ("address", address.as_str())])
        .send()
        .await
        .map_err(net_err)?;
    read(resp).await
}
