use crate::app::AppState;
use crate::drs::Ov;
use crate::error::EgoDesktopError;
use crate::ledger::{Ledger, LedgerTx};
use crate::pool_chain::{self as pc, Grant, Pause, Rekey};
use serde::Serialize;
use tauri::State;

const LIST_LIMIT: usize = 200;

fn err(e: impl std::fmt::Display) -> EgoDesktopError {
    EgoDesktopError::InvalidInput(e.to_string())
}

#[derive(Debug, Serialize)]
pub struct PoolView {
    pub name: String,
    pub address: String,
    pub balance: u64,
    pub waiting: u64,
    pub granted: u64,
    pub grantable_now: u64,
}

#[derive(Debug, Serialize)]
pub struct PauseView {
    pub feature: String,
    pub pause: Pause,
    pub on: bool,
}

#[derive(Debug, Serialize)]
pub struct GrantView {
    #[serde(flatten)]
    pub grant: Grant,
    pub dao_vote: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct PoolsStatus {
    pub active: bool,
    pub me: String,
    pub pool_key: String,
    pub backup_key: String,
    pub is_pool_key: bool,
    pub is_backup_key: bool,
    pub rekey: Option<Rekey>,
    pub now: i64,
    pub wait_secs: i64,
    pub monthly_cap: u64,
    pub cap_left: u64,
    pub foundation_released: u64,
    pub max_pause_secs: i64,
    pub warrant_to: String,
    pub pools: Vec<PoolView>,
    pub pauses: Vec<PauseView>,
    pub grants: Vec<GrantView>,
}

fn status_now() -> PoolsStatus {
    let me = Ledger::load().address;
    let ov = Ov::new(crate::chain_db::global_db());
    let s = pc::setup();
    let now = chrono::Utc::now().timestamp();
    let pool_key = pc::pool_key(&ov, s);
    let pools = pc::POOLS
        .iter()
        .filter_map(|p| {
            let address = pc::pool_addr(p)?.to_string();
            let balance = crate::chain_db::balance_of(&address);
            Some(PoolView {
                name: p.to_string(),
                balance,
                waiting: pc::owed(&ov, p),
                granted: pc::granted(&ov, p),
                grantable_now: pc::grantable(&ov, s, p, now, balance),
                address,
            })
        })
        .collect();
    let pauses = pc::PAUSABLE
        .iter()
        .map(|f| {
            let pause = pc::pause(&ov, f);
            PauseView { feature: f.to_string(), on: pause.until > now, pause }
        })
        .collect();
    let grants = ov
        .committed_keys(pc::INDEX_PREFIX, LIST_LIMIT, |_| false)
        .iter()
        .filter_map(|k| pc::index_id(k))
        .filter_map(|id| pc::load_grant(&ov, &id))
        .map(|g| GrantView { dao_vote: pc::vote_holding(&ov, &g.id), grant: g })
        .collect();
    PoolsStatus {
        active: pc::active(),
        is_pool_key: !pool_key.is_empty() && me == pool_key,
        is_backup_key: !s.keys.backup_key.is_empty() && me == s.keys.backup_key,
        backup_key: s.keys.backup_key.clone(),
        rekey: pc::pending_rekey(&ov),
        wait_secs: pc::WAIT_SECS,
        monthly_cap: pc::monthly_cap(),
        cap_left: pc::cap_left(&ov, now),
        foundation_released: pc::foundation_released(s.genesis_ts, now),
        max_pause_secs: pc::MAX_PAUSE_SECS,
        warrant_to: pc::warrant_to(&ov, s),
        pool_key,
        me,
        now,
        pools,
        pauses,
        grants,
    }
}

#[tauri::command]
pub async fn get_pools() -> Result<PoolsStatus, EgoDesktopError> {
    tokio::task::spawn_blocking(status_now).await.map_err(err)
}

async fn submit(state: &AppState, tx_type: &str, body: &impl Serialize) -> Result<String, EgoDesktopError> {
    if !pc::active() {
        return Err(err("Pool grants exist only on mainnet"));
    }
    let _guard = crate::ledger::TX_MUTEX.lock().await;
    let mut ledger = Ledger::load();
    if ledger.address.is_empty() {
        return Err(EgoDesktopError::WalletError("wallet not initialized".into()));
    }
    let call_args = serde_json::to_string(body).map_err(err)?;
    let memo = pc::memo_for(tx_type, &call_args).ok_or(err(format!("{tx_type} is not a pool transaction")))?;
    let fee = crate::tokenomics::fee_for_tx_with_staking("transfer", ledger.staked_amount > 0);
    let kp = state.get_keypair().ok_or(EgoDesktopError::WalletError("wallet not initialized".into()))?;
    let mut tx = LedgerTx {
        from: ledger.address.clone(),
        to: ledger.address.clone(),
        amount: 0,
        memo: Some(memo),
        timestamp: chrono::Utc::now().timestamp(),
        status: "Pending".into(),
        nonce: crate::ledger::next_nonce_for(&ledger.address, ledger.nonce),
        fee_uegoc: fee,
        chain_id: crate::net::CHAIN_ID,
        tx_type: tx_type.to_string(),
        call_args,
        ..LedgerTx::default()
    };
    crate::ledger::seal_tx(&mut tx, &kp, true);
    crate::ledger::verify_incoming_tx(&tx).map_err(err)?;
    ledger.nonce = tx.nonce;
    let hash = tx.hash.clone();
    crate::commands::credits::queue_tx(tx, ledger).await;
    Ok(hash)
}

#[tauri::command]
pub async fn pool_grant(pool: String, to: String, amount: u64, purpose: String, state: State<'_, AppState>) -> Result<String, EgoDesktopError> {
    let body = pc::GrantBody { pool, to: to.trim().to_string(), amount, purpose: purpose.trim().to_string() };
    pc::check_grant(&body).map_err(err)?;
    let hash = submit(&state, pc::TX_GRANT, &body).await?;
    Ok(pc::grant_id(&hash))
}

#[tauri::command]
pub async fn pool_cancel(id: String, state: State<'_, AppState>) -> Result<String, EgoDesktopError> {
    submit(&state, pc::TX_CANCEL, &pc::IdBody { id: id.trim().to_string() }).await
}

#[tauri::command]
pub async fn pool_pause(feature: String, secs: i64, state: State<'_, AppState>) -> Result<String, EgoDesktopError> {
    submit(&state, pc::TX_PAUSE, &pc::PauseBody { feature, secs }).await
}

#[tauri::command]
pub async fn pool_rekey(new_key: String, state: State<'_, AppState>) -> Result<String, EgoDesktopError> {
    submit(&state, pc::TX_REKEY, &pc::RekeyBody { new_key: new_key.trim().to_string() }).await
}
