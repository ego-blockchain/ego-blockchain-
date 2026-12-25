use crate::app::AppState;
use crate::eo_names::{self, NameRecord};
use crate::error::EgoDesktopError;
use crate::ledger::{Ledger, LedgerTx};
use serde::Serialize;
use tauri::State;

#[derive(Debug, Serialize)]
pub struct EoNameInfo {
    pub name: String,
    pub valid: bool,
    pub switched_on: bool,
    pub synced: bool,
    pub owner: Option<String>,
    pub expires_at: Option<i64>,
    pub mine: bool,
    pub available: bool,
    pub in_grace: bool,
    pub pending: bool,
    pub price_per_year_uegoc: u64,
    pub max_years: u32,
    pub url: String,
    pub confirmed: bool,
    pub problem: Option<String>,
}

fn pending_for(from: &str, name: &str) -> bool {
    let tag = format!(":{name}:");
    crate::mempool::get_mempool()
        .peek_all()
        .into_iter()
        .any(|t| t.from == from && eo_names::is_name_tx(&t) && t.memo.as_deref().is_some_and(|m| m.contains(&tag)))
}

fn switched_on() -> bool {
    eo_names::active_at(crate::chain_db::latest_block_info().0.saturating_add(1))
}

async fn info(name: &str) -> Result<EoNameInfo, EgoDesktopError> {
    let n = name.to_string();
    let (me, on) = tokio::task::spawn_blocking(move || (Ledger::load().address, switched_on()))
        .await
        .map_err(|e| EgoDesktopError::WalletError(e.to_string()))?;
    let valid = eo_names::valid_name(name);
    let looked = if valid && on { crate::eo_web::chain_record(name).await } else { Ok(None) };
    tokio::task::spawn_blocking(move || info_from(&n, &me, looked))
        .await
        .map_err(|e| EgoDesktopError::WalletError(e.to_string()))
}

fn info_from(name: &str, me: &str, looked: Result<Option<NameRecord>, String>) -> EoNameInfo {
    let now = chrono::Utc::now().timestamp();
    let valid = eo_names::valid_name(name);
    let confirmed = looked.is_ok();
    let problem = looked.as_ref().err().cloned();
    let rec = looked.ok().flatten();
    let mine = rec.as_ref().is_some_and(|r| r.owner == me);
    let live = rec.as_ref().is_some_and(|r| now <= r.expires_at);
    let in_grace = rec.as_ref().is_some_and(|r| now > r.expires_at && now <= r.expires_at + eo_names::GRACE_SECS);
    EoNameInfo {
        name: name.to_string(),
        valid,
        switched_on: switched_on(),
        synced: eo_names::synced(),
        owner: rec.as_ref().filter(|_| live || in_grace).map(|r| r.owner.clone()),
        expires_at: rec.as_ref().map(|r| r.expires_at),
        mine,
        available: valid && confirmed && (mine || rec.is_none() || (!live && !in_grace)),
        in_grace,
        pending: !me.is_empty() && valid && pending_for(me, name),
        price_per_year_uegoc: eo_names::FEE_PER_YEAR_UEGOC,
        max_years: eo_names::MAX_YEARS,
        url: if rec.is_some() { crate::eo_web::url(name) } else { crate::eo_web::host_url(name) },
        confirmed,
        problem,
    }
}

#[tauri::command]
pub async fn eo_name_info(name: String) -> Result<EoNameInfo, EgoDesktopError> {
    let name = name.trim().trim_end_matches(".eo").to_lowercase();
    info(&name).await
}

#[tauri::command]
pub async fn my_eo_names() -> Result<Vec<NameRecord>, EgoDesktopError> {
    tokio::task::spawn_blocking(|| {
        let me = Ledger::load().address;
        if me.is_empty() {
            return Vec::new();
        }
        eo_names::names_of(&me)
    })
    .await
    .map_err(|e| EgoDesktopError::WalletError(e.to_string()))
}

#[tauri::command]
pub async fn eo_db_usage(name: String) -> Result<crate::site_db::Usage, EgoDesktopError> {
    let name = name.trim().trim_end_matches(".eo").to_lowercase();
    tokio::task::spawn_blocking(move || crate::site_db::usage(&name))
        .await
        .map_err(|e| EgoDesktopError::WalletError(e.to_string()))
}

#[tauri::command]
pub async fn site_copies(name: String, refresh: bool) -> Result<crate::site_copies::SiteCopies, EgoDesktopError> {
    crate::site_copies::check(name, refresh).await.map_err(EgoDesktopError::InvalidInput)
}

#[tauri::command]
pub fn eo_site_url(name: String) -> String {
    crate::eo_web::url(name.trim().trim_end_matches(".eo"))
}

#[tauri::command]
pub fn eo_sharing() -> bool {
    crate::eo_web::sharing()
}

#[tauri::command]
pub fn set_eo_sharing(on: bool) -> Result<(), EgoDesktopError> {
    crate::eo_web::set_sharing(on).map_err(EgoDesktopError::InvalidInput)
}

pub(crate) async fn send_self_tx(state: &State<'_, AppState>, memo: String, fee: u64) -> Result<String, EgoDesktopError> {
    let _guard = crate::ledger::TX_MUTEX.lock().await;
    let mut ledger = Ledger::load();
    let from = ledger.address.clone();
    let Some(kp) = state.get_keypair() else {
        return Err(EgoDesktopError::WalletError("Wallet not initialized".into()));
    };
    let pending_out: u64 = crate::mempool::get_mempool()
        .peek_all()
        .into_iter()
        .filter(|t| t.from == from)
        .map(|t| t.amount.saturating_add(t.fee_uegoc))
        .sum();
    if crate::chain_db::balance_of(&from).saturating_sub(pending_out) < fee {
        return Err(EgoDesktopError::InvalidInput(format!(
            "This costs {:.2} EGOC and the wallet can't cover it yet.",
            fee as f64 / 1_000_000.0
        )));
    }
    let nonce = crate::ledger::next_nonce_for(&from, ledger.nonce);
    const CHAIN_ID: u8 = crate::net::CHAIN_ID;
    let summary = crate::ledger::tx_human_summary(&from, &from, 0, &memo, CHAIN_ID, nonce, fee);
    let mut tx = LedgerTx {
        from: from.clone(),
        to: from.clone(),
        amount: 0,
        memo: Some(memo),
        timestamp: chrono::Utc::now().timestamp(),
        status: "Pending".into(),
        block_height: None,
        nonce,
        fee_uegoc: fee,
        chain_id: CHAIN_ID,
        signed_summary: summary,
        ..LedgerTx::default()
    };
    crate::ledger::seal_tx(&mut tx, &kp, true);
    crate::ledger::verify_incoming_tx(&tx).map_err(EgoDesktopError::InvalidInput)?;
    crate::mempool::get_mempool().push(tx.clone()).map_err(|e| EgoDesktopError::InvalidInput(e.to_string()))?;
    crate::commands::tx_pending::add(&tx);
    ledger.nonce = nonce;
    let _ = ledger.save();
    let hash = tx.hash.clone();
    tauri::async_runtime::spawn(async move {
        crate::p2p::broadcast_pending_tx(tx).await;
    });
    Ok(hash)
}

pub(crate) fn normal_fee() -> u64 {
    let ledger = Ledger::load();
    crate::tokenomics::fee_for_tx_with_staking("transfer", ledger.staked_amount > 0)
}

#[tauri::command]
pub async fn register_eo_name(name: String, years: u32, state: State<'_, AppState>) -> Result<String, EgoDesktopError> {
    let name = name.trim().trim_end_matches(".eo").to_lowercase();
    if !eo_names::valid_name(&name) {
        return Err(EgoDesktopError::InvalidInput(
            "A .eo name has 3 to 63 characters: lowercase letters, digits and hyphens, not starting or ending with a hyphen.".into(),
        ));
    }
    if !(1..=eo_names::MAX_YEARS).contains(&years) {
        return Err(EgoDesktopError::InvalidInput(format!("Choose 1 to {} years.", eo_names::MAX_YEARS)));
    }
    let i = info(&name).await?;
    if !i.switched_on {
        return Err(EgoDesktopError::InvalidInput(".eo names are not switched on for this network yet.".into()));
    }
    if !i.synced {
        return Err(EgoDesktopError::InvalidInput("This computer is still reading .eo names from the chain. Try again shortly.".into()));
    }
    if i.pending {
        return Err(EgoDesktopError::InvalidInput(format!("A transaction for {name}.eo is already waiting for a block.")));
    }
    if let Some(p) = &i.problem {
        return Err(EgoDesktopError::InvalidInput(p.clone()));
    }
    if !i.available {
        return Err(EgoDesktopError::InvalidInput(format!("{name}.eo belongs to someone else.")));
    }
    let now = chrono::Utc::now().timestamp();
    let start = if i.mine { i.expires_at.unwrap_or(now).max(now) } else { now };
    if start + years as i64 * eo_names::YEAR_SECS - now > eo_names::MAX_YEARS as i64 * eo_names::YEAR_SECS {
        return Err(EgoDesktopError::InvalidInput(format!(
            "A name can be paid at most {} years ahead.",
            eo_names::MAX_YEARS
        )));
    }
    let fee = eo_names::price_uegoc(years).max(normal_fee());
    send_self_tx(&state, eo_names::register_memo(&name, years), fee).await
}

#[tauri::command]
pub async fn give_eo_name(name: String, to: String, state: State<'_, AppState>) -> Result<String, EgoDesktopError> {
    let name = name.trim().trim_end_matches(".eo").to_lowercase();
    let to = to.trim().to_string();
    if !eo_names::valid_addr(&to) {
        return Err(EgoDesktopError::InvalidInput("That is not an Ego address.".into()));
    }
    let i = info(&name).await?;
    let me = tokio::task::spawn_blocking(|| Ledger::load().address)
        .await
        .map_err(|e| EgoDesktopError::WalletError(e.to_string()))?;
    if to == me {
        return Err(EgoDesktopError::InvalidInput("The name is already yours.".into()));
    }
    let now = chrono::Utc::now().timestamp();
    if !i.mine || i.expires_at.unwrap_or(0) < now {
        return Err(EgoDesktopError::InvalidInput(format!("{name}.eo is not yours, or it has expired.")));
    }
    if i.pending {
        return Err(EgoDesktopError::InvalidInput(format!("A transaction for {name}.eo is already waiting for a block.")));
    }
    send_self_tx(&state, eo_names::give_memo(&name, &to), normal_fee()).await
}
