use crate::app::AppState;
use crate::error::EgoDesktopError;
use crate::ledger::{load_chain, Ledger, LedgerTx, StoredFile, storage_dir};
use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use std::fs;
use tauri::{Manager, State};

// ── Storage reservation ───────────────────────────────────────────────────────
//
// ego_reserved.bin physically locks disk space for Ego Desktop.
// Its size = allocated_bytes − bytes_used_by_blocks.
// The OS always sees the full allocation as occupied.

pub const FREE_SHARE_BYTES: u64 = 10 * 1_000_000_000;
const KEEP_FOR_OWNER_BYTES: u64 = 20 * 1_000_000_000;

pub fn should_share_freely(allocated: u64, opted_out: bool, disk_free: u64) -> bool {
    allocated == 0 && !opted_out && disk_free >= FREE_SHARE_BYTES + KEEP_FOR_OWNER_BYTES
}

pub fn provision_free_share() {
    let mut ledger = Ledger::load();
    if ledger.address.is_empty() {
        return;
    }
    let dir = storage_dir();
    let _ = fs::create_dir_all(&dir);
    let disk_free = fs2::available_space(&dir).unwrap_or(0);
    if !should_share_freely(ledger.storage_allocated_bytes, ledger.storage_opted_out, disk_free) {
        if ledger.storage_allocated_bytes == 0 && !ledger.storage_opted_out {
            eprintln!("[Storage] Not sharing space yet: only {:.1} GB free on this drive", disk_free as f64 / 1e9);
        }
        return;
    }
    ledger.storage_allocated_bytes = FREE_SHARE_BYTES;
    if ledger.save().is_ok() {
        sync_reservation(FREE_SHARE_BYTES);
        eprintln!("[Storage] Sharing 10 GB with the network");
    }
}

fn reservation_path() -> std::path::PathBuf {
    storage_dir().join("ego_reserved.bin")
}

/// Resize the reservation file so that:
///   reservation_size + actual_block_bytes = allocated_bytes
/// This keeps total on-disk usage constant at the configured allocation.
fn sync_reservation(allocated_bytes: u64) {
    let dir = storage_dir();
    // Sum all .blk files = actual block usage.
    let block_bytes: u64 = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) == Some("blk") {
                std::fs::metadata(&p).ok().map(|m| m.len())
            } else {
                None
            }
        })
        .sum();

    let reservation = allocated_bytes.saturating_sub(block_bytes);
    let path = reservation_path();

    match std::fs::OpenOptions::new().write(true).create(true).open(&path) {
        Ok(f) => {
            if let Err(e) = f.set_len(reservation) {
                eprintln!("[Storage] reservation resize failed: {e}");
            } else {
                eprintln!("[Storage] reservation = {} MB  (alloc={} MB, blocks={} MB)",
                    reservation / 1_000_000,
                    allocated_bytes / 1_000_000,
                    block_bytes / 1_000_000);
            }
        }
        Err(e) => eprintln!("[Storage] reservation open failed: {e}"),
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct StoreFileRequest {
    pub file_path: String,
    pub duration_months: u32,
    /// When true the storage fee is waived (used for file sharing between users).
    #[serde(default)]
    pub free: bool,
    /// When true the file was sent/received via EgoSafe — excluded from Storage tab.
    #[serde(default)]
    pub from_egosafe: bool,
    /// Pay the storage bill in EGUSD rather than EGOC. A month of storage has a dollar
    /// price, so paying it in a dollar-stable unit means the bill cannot move between
    /// being quoted and being paid.
    #[serde(default)]
    pub pay_with_egusd: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct StoreFileResult {
    pub cid: String,
    pub name: String,
    pub original_size: u64,
    pub encrypted_size: u64,
    pub duration_months: u32,
    pub expiry_timestamp: i64,
    pub cost_uegoc: u64,
    pub key_nonce_hex: String,
    pub included_in_plan: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct StorageMetrics {
    pub storage_allocated_bytes: u64,
    pub space_used_bytes: u64,
    pub space_available_bytes: u64,
    pub availability_status: String,
    pub last_post_latency_ms: Option<u32>,
    pub last_post_timestamp: Option<i64>,
    pub encrypted_files_count: u32,
    /// Bytes of OTHER peers' encrypted blocks stored on this node.
    /// This — not own file usage — drives the earning rate.
    pub peer_bytes_hosted: u64,
    /// Free bytes remaining on the local drive (for configure modal).
    pub disk_free_bytes: u64,
    /// Unix timestamp when storage was last configured. Locked for 60 days from this point.
    pub storage_configured_at: Option<i64>,
    /// What one GB of peer data held for a day pays right now, in µEGOC and the dollar target behind it.
    pub reward_uegoc_per_gb_day: u64,
    pub reward_usd_per_gb_day: f64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FilePreview {
    pub name: String,
    pub mime_type: String,

    pub data_base64: String,
    pub size_bytes: u64,
    pub previewable: bool,
}

const STORAGE_PLANS: [(&str, u64, f64, f64, u64); 5] = [
    ("Basic", 50, 0.79, 7.90, 0),
    ("Pro", 200, 1.99, 19.90, 0),
    ("Max", 1024, 4.99, 49.90, 0),
    ("Ultra", 2048, 7.99, 79.90, BIG_PLANS_FROM_HEIGHT),
    ("Mega", 10240, 39.99, 399.90, BIG_PLANS_FROM_HEIGHT),
];
pub const BIG_PLANS_FROM_HEIGHT: u64 = crate::net::at(109_635, 1_301);

const PLAN_PRICE_CUTS: [(&str, f64, f64); 3] = [
    ("Basic", 0.59, 5.90),
    ("Pro", 1.49, 14.90),
    ("Max", 3.99, 39.90),
];
pub const PLAN_PRICE_CUT_FROM_HEIGHT: u64 = crate::net::at(176_000, 1_301);

fn plan_at(name: &str, height: u64) -> Option<(u64, f64, f64)> {
    let (_, gb, monthly, annual, _) = STORAGE_PLANS.iter().find(|(n, .., from)| *n == name && height >= *from)?;
    let cut = PLAN_PRICE_CUTS.iter().find(|(n, ..)| *n == name).filter(|_| height >= PLAN_PRICE_CUT_FROM_HEIGHT);
    Some(match cut {
        Some((_, m, a)) => (*gb, *m, *a),
        None => (*gb, *monthly, *annual),
    })
}

pub fn open_plan_prices(height: u64) -> Vec<(&'static str, u64, f64)> {
    STORAGE_PLANS.iter()
        .filter_map(|(n, ..)| plan_at(n, height).map(|(gb, monthly, _)| (*n, gb, monthly)))
        .collect()
}

#[derive(Debug, Serialize)]
pub struct PlanPrice {
    pub name: &'static str,
    pub gb: u64,
    pub monthly_usd: f64,
    pub annual_usd: f64,
}

fn plan_price_list(height: u64) -> Vec<PlanPrice> {
    STORAGE_PLANS.iter()
        .filter_map(|(n, ..)| plan_at(n, height).map(|(gb, monthly_usd, annual_usd)| PlanPrice { name: n, gb, monthly_usd, annual_usd }))
        .collect()
}

fn open_plan_names(height: u64) -> Vec<&'static str> {
    STORAGE_PLANS.iter().filter(|(.., from)| height >= *from).map(|(n, ..)| *n).collect()
}
const PLAN_PRICE_TOLERANCE: f64 = 0.5;
pub(crate) const STORAGE_FEE_SINK: &str = sys_addr!("feesink0000000000000000000000000000000");

/// (GB, price in micro-USD, period in seconds) of a plan bought with EGUSD, from its memo.
pub(crate) fn egusd_plan_terms(memo: &str, height: u64) -> Option<(u64, u64, i64)> {
    plan_paid_in_egusd(memo, height)?;
    let mut parts = memo.split(':').skip(3);
    let (name, billing) = (parts.next()?, parts.next()?);
    let (gb, price_usd, period_secs) = plan_price_usd(name, billing, height)?;
    Some((gb, (price_usd * 1_000_000.0).round() as u64, period_secs))
}

fn plan_price_usd(name: &str, billing: &str, height: u64) -> Option<(u64, f64, i64)> {
    let (gb, monthly, annual) = plan_at(name, height)?;
    match billing {
        "monthly" => Some((gb, monthly, 30 * 86_400)),
        "annual" => Some((gb, annual, 365 * 86_400)),
        _ => None,
    }
}

pub(crate) fn plan_paid_in_egusd(memo: &str, height: u64) -> Option<(u64, i64)> {
    let rest = memo.strip_prefix("credits_pay:")?;
    let mut parts = rest.split(':');
    let credits: u64 = parts.next()?.parse().ok()?;
    if parts.next()? != "plan" {
        return None;
    }
    let (gb, price_usd, period_secs) = plan_price_usd(parts.next()?, parts.next()?, height)?;
    if parts.next().is_some() {
        return None;
    }
    (credits >= crate::chain_db::usd_to_credits(price_usd)).then_some((gb, period_secs))
}

fn queue_payment(tx: LedgerTx) {
    crate::mempool::get_mempool().push(tx.clone());
    crate::commands::tx_pending::add(&tx);
    tauri::async_runtime::spawn(async move {
        crate::p2p::broadcast_pending_tx(tx).await;
    });
}

#[tauri::command]
pub async fn subscribe_storage_plan(
    plan: String,
    billing: String,
    state: State<'_, AppState>,
) -> Result<String, EgoDesktopError> {
    crate::commands::totp::consume("send")?;
    let hash = pay_for_plan(&state, plan.trim(), billing.trim()).await?;
    let mut ledger = Ledger::load();
    ledger.storage_renew_off = false;
    let _ = ledger.save();
    Ok(hash)
}

async fn pay_for_plan(state: &AppState, plan: &str, billing: &str) -> Result<String, EgoDesktopError> {
    let height = crate::chain_db::local_chain_height().saturating_add(1);
    let (_, price_usd, _) = plan_price_usd(plan, billing, height).ok_or_else(|| {
        EgoDesktopError::InvalidInput(format!("Choose {}, billed monthly or annual.", open_plan_names(height).join(", ")))
    })?;
    let credits = crate::chain_db::usd_to_credits(price_usd);
    let _guard = crate::ledger::TX_MUTEX.lock().await;
    let mut ledger = Ledger::load();
    if ledger.address.is_empty() {
        return Err(EgoDesktopError::WalletError("Wallet not initialized".into()));
    }
    let have = crate::chain_db::credits_balance(&ledger.address);
    if have < credits {
        return Err(EgoDesktopError::InvalidInput(format!(
            "This plan costs {:.2} EGUSD and you have {:.2} EGUSD. Convert some EGOC to EGUSD in the Wallet first.",
            credits as f64 / 100.0,
            have as f64 / 100.0
        )));
    }
    let fee = crate::tokenomics::fee_for_tx_with_staking("transfer", ledger.staked_amount > 0);
    let memo = format!("credits_pay:{}:plan:{}:{}", credits, plan, billing);
    let tx = crate::commands::credits::build_signed_tx(state, &mut ledger, STORAGE_FEE_SINK, 0, memo, "credits_pay", fee)?;
    let hash = tx.hash.clone();
    queue_payment(tx);
    ledger.save().map_err(|e| EgoDesktopError::WalletError(format!("Save ledger: {e}")))?;
    Ok(hash)
}

pub(crate) fn paid_plan(memo: &str, amount_uegoc: u64, egoc_usd: f64, height: u64) -> Option<(u64, i64)> {
    let rest = memo.strip_prefix("Ego Storage ")?;
    let (name, rest) = rest.split_once(' ')?;
    let billing = rest.trim_start_matches(|c: char| c == '–' || c == '-' || c == ' ').split_whitespace().next()?;
    let (gb, monthly, annual) = plan_at(name, height)?;
    let (price_usd, period_secs) = match billing {
        "monthly" => (monthly, 30 * 86_400),
        "annual" => (annual, 365 * 86_400),
        _ => return None,
    };
    if !(egoc_usd.is_finite() && egoc_usd > 0.0) {
        return None;
    }
    let paid_usd = amount_uegoc as f64 / 1_000_000.0 * egoc_usd;
    (paid_usd >= price_usd * PLAN_PRICE_TOLERANCE).then_some((gb, period_secs))
}

/// The storage space `address` has paid for: its newest valid plan payment on
/// chain (EGUSD, or EGOC worth enough at today's price), kept for 30 days
/// after the plan ends. Without one it's the free 5 GB.
pub const PLAN_GRACE_SECS: i64 = 30 * 86_400;
const RENEW_BEFORE_SECS: i64 = 86_400;
const RENEW_RETRY_SECS: i64 = 6 * 3_600;
const LOW_BALANCE_WARN_SECS: i64 = 10 * 86_400;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ActivePlan {
    pub name: String,
    pub billing: String,
    pub gb: u64,
    pub expires_at: i64,
}

#[derive(Debug, Clone, PartialEq)]
struct PlanPayment {
    name: &'static str,
    billing: &'static str,
    gb: u64,
    period_secs: i64,
    paid_at: i64,
}

fn plan_named(name: &str, billing: &str, height: u64) -> Option<(&'static str, &'static str)> {
    let name = STORAGE_PLANS.iter().find(|(n, .., from)| *n == name && height >= *from)?.0;
    let billing = match billing {
        "monthly" => "monthly",
        "annual" => "annual",
        _ => return None,
    };
    Some((name, billing))
}

fn plan_payment(tx: &LedgerTx, egoc_usd: f64) -> Option<PlanPayment> {
    let memo = tx.memo.as_deref().unwrap_or("");
    let height = tx.block_height.unwrap_or(0);
    let (gb, period_secs, name, billing) = if tx.tx_type == "credits_pay" && tx.to == STORAGE_FEE_SINK {
        let (gb, period) = plan_paid_in_egusd(memo, height)?;
        let mut parts = memo.split(':').skip(3);
        let (name, billing) = plan_named(parts.next()?, parts.next()?, height)?;
        (gb, period, name, billing)
    } else if tx.tx_type == "transfer" && tx.to == sys_addr!("storagefees000000000000000000000000000000") {
        let (gb, period) = paid_plan(memo, tx.amount, egoc_usd, height)?;
        let rest = memo.strip_prefix("Ego Storage ")?;
        let (name, rest) = rest.split_once(' ')?;
        let billing = rest.trim_start_matches(|c: char| c == '–' || c == '-' || c == ' ').split_whitespace().next()?;
        let (name, billing) = plan_named(name, billing, height)?;
        (gb, period, name, billing)
    } else {
        return None;
    };
    Some(PlanPayment { name, billing, gb, period_secs, paid_at: tx.timestamp })
}

fn plan_after(mut payments: Vec<PlanPayment>) -> Option<ActivePlan> {
    payments.sort_by_key(|p| p.paid_at);
    let mut plan: Option<ActivePlan> = None;
    for p in payments {
        let start = match &plan {
            Some(current) if current.expires_at + PLAN_GRACE_SECS > p.paid_at => current.expires_at,
            _ => p.paid_at,
        };
        plan = Some(ActivePlan { name: p.name.into(), billing: p.billing.into(), gb: p.gb, expires_at: start + p.period_secs });
    }
    plan
}

pub fn storage_plan_of(address: &str) -> Option<ActivePlan> {
    let chain = load_chain();
    let egoc_usd = crate::p2p::get_egoc_price_usd();
    let payments = chain.transactions.iter()
        .filter(|tx| tx.from == address && tx.status == "Confirmed")
        .filter_map(|tx| plan_payment(tx, egoc_usd))
        .collect();
    plan_after(payments)
}

pub fn storage_quota_bytes(address: &str, now: i64) -> u64 {
    const FREE_BYTES: u64 = 5 * 1_000_000_000;
    let quota = match storage_plan_of(address) {
        Some(plan) if now < plan.expires_at + PLAN_GRACE_SECS => plan.gb * 1_000_000_000,
        _ => FREE_BYTES,
    };
    quota.max(FREE_BYTES)
}

#[derive(Debug, Serialize)]
pub struct StoragePlanStatus {
    pub plan: Option<ActivePlan>,
    pub auto_renew: bool,
    pub renew_problem: Option<String>,
    pub renew_warning: Option<String>,
    pub open_plans: Vec<&'static str>,
    pub prices: Vec<PlanPrice>,
}

static RENEW_STATE: std::sync::Mutex<(i64, Option<String>)> = std::sync::Mutex::new((0, None));

#[tauri::command]
pub async fn get_storage_plan() -> Result<StoragePlanStatus, EgoDesktopError> {
    tokio::task::spawn_blocking(|| {
        let ledger = Ledger::load();
        let height = crate::chain_db::local_chain_height().saturating_add(1);
        let plan = storage_plan_of(&ledger.address);
        let auto_renew = !ledger.storage_renew_off;
        let renew_warning = plan.as_ref().and_then(|p| {
            low_balance_warning(p, chrono::Utc::now().timestamp(), auto_renew, crate::chain_db::credits_balance(&ledger.address), height)
        });
        StoragePlanStatus {
            plan,
            auto_renew,
            renew_problem: RENEW_STATE.lock().unwrap_or_else(|e| e.into_inner()).1.clone(),
            renew_warning,
            open_plans: open_plan_names(height),
            prices: plan_price_list(height),
        }
    })
    .await
    .map_err(|e| EgoDesktopError::WalletError(e.to_string()))
}

#[tauri::command]
pub async fn set_storage_auto_renew(on: bool) -> Result<bool, EgoDesktopError> {
    let mut ledger = Ledger::load();
    ledger.storage_renew_off = !on;
    ledger.save().map_err(|e| EgoDesktopError::WalletError(format!("Save ledger: {e}")))?;
    Ok(on)
}

fn low_balance_warning(plan: &ActivePlan, now: i64, auto_renew: bool, have: u64, height: u64) -> Option<String> {
    if !auto_renew || now >= plan.expires_at || plan.expires_at - now > LOW_BALANCE_WARN_SECS {
        return None;
    }
    let (_, price_usd, _) = plan_price_usd(&plan.name, &plan.billing, height)?;
    let price = crate::chain_db::usd_to_credits(price_usd);
    if have >= price {
        return None;
    }
    let date = chrono::DateTime::from_timestamp(plan.expires_at, 0).map(|d| d.format("%d %b %Y").to_string()).unwrap_or_default();
    Some(format!(
        "Your {} plan ({}) renews on {date} for {:.2} EGUSD and you have {:.2} EGUSD. Convert some EGOC to EGUSD in the Wallet before then.",
        plan.name,
        plan.billing,
        price as f64 / 100.0,
        have as f64 / 100.0
    ))
}

fn warn_low_balance_once() {
    let mut ledger = Ledger::load();
    if ledger.address.is_empty() {
        return;
    }
    let Some(plan) = storage_plan_of(&ledger.address) else { return };
    if ledger.storage_low_warned_for == plan.expires_at {
        return;
    }
    let have = crate::chain_db::credits_balance(&ledger.address);
    let height = crate::chain_db::local_chain_height().saturating_add(1);
    let Some(body) = low_balance_warning(&plan, chrono::Utc::now().timestamp(), !ledger.storage_renew_off, have, height) else { return };
    let Some(app) = crate::p2p::APP_HANDLE.get() else { return };
    crate::commands::notifications::notify(app, "Not enough EGUSD to renew Storage", &body);
    ledger.storage_low_warned_for = plan.expires_at;
    let _ = ledger.save();
}

pub fn plans_view() -> serde_json::Value {
    plans_view_at(crate::chain_db::local_chain_height().saturating_add(1))
}

fn plans_view_at(height: u64) -> serde_json::Value {
    let mut plans = Vec::new();
    for (name, ..) in STORAGE_PLANS {
        let Some((gb, monthly, annual)) = plan_at(name, height) else { continue };
        for (billing, price_usd, days) in [("monthly", monthly, 30u64), ("annual", annual, 365u64)] {
            let credits = crate::chain_db::usd_to_credits(price_usd);
            plans.push(serde_json::json!({
                "name": name,
                "billing": billing,
                "gb": gb,
                "period_days": days,
                "price_usd": price_usd,
                "price_egusd": credits as f64 / 100.0,
                "credits": credits,
                "memo": format!("credits_pay:{credits}:plan:{name}:{billing}"),
            }));
        }
    }
    serde_json::json!({
        "free_gb": 5,
        "pay": { "tx_type": "credits_pay", "to": STORAGE_FEE_SINK, "amount_uegoc": 0 },
        "grace_days": PLAN_GRACE_SECS / 86_400,
        "renew_from_hours_before_end": RENEW_BEFORE_SECS / 3_600,
        "plans": plans,
    })
}

pub fn plan_status_view(owner: &str, now: i64) -> serde_json::Value {
    let plan = storage_plan_of(owner);
    let have = crate::chain_db::credits_balance(owner);
    let quota = storage_quota_bytes(owner, now);
    let Some(p) = plan else {
        return serde_json::json!({
            "owner": owner,
            "plan": null,
            "quota_bytes": quota,
            "egusd_balance": have as f64 / 100.0,
        });
    };
    let height = crate::chain_db::local_chain_height().saturating_add(1);
    let price = plan_price_usd(&p.name, &p.billing, height).map(|(_, usd, _)| crate::chain_db::usd_to_credits(usd)).unwrap_or(0);
    serde_json::json!({
        "owner": owner,
        "plan": p,
        "active": now < p.expires_at,
        "in_grace": now >= p.expires_at && now < p.expires_at + PLAN_GRACE_SECS,
        "grace_until": p.expires_at + PLAN_GRACE_SECS,
        "renews_from": p.expires_at - RENEW_BEFORE_SECS,
        "quota_bytes": quota,
        "egusd_balance": have as f64 / 100.0,
        "renewal_price_egusd": price as f64 / 100.0,
        "can_renew": have >= price,
        "warning": low_balance_warning(&p, now, true, have, height),
    })
}

fn renewal_due(plan: &ActivePlan, now: i64) -> bool {
    now >= plan.expires_at - RENEW_BEFORE_SECS && now < plan.expires_at + PLAN_GRACE_SECS
}

async fn renew_once(state: &AppState) {
    let now = chrono::Utc::now().timestamp();
    let (plan, renew_off) = {
        let ledger = Ledger::load();
        if ledger.address.is_empty() {
            return;
        }
        (storage_plan_of(&ledger.address), ledger.storage_renew_off)
    };
    let Some(plan) = plan else { return };
    if renew_off || !renewal_due(&plan, now) {
        return;
    }
    {
        let guard = RENEW_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if now - guard.0 < RENEW_RETRY_SECS {
            return;
        }
    }
    let result = pay_for_plan(state, &plan.name, &plan.billing).await;
    let mut guard = RENEW_STATE.lock().unwrap_or_else(|e| e.into_inner());
    guard.0 = now;
    match result {
        Ok(hash) => {
            guard.1 = None;
            eprintln!("[Storage] Renewed the {} plan ({}) with {}", plan.name, plan.billing, hash);
        }
        Err(e) => {
            eprintln!("[Storage] Couldn't renew the {} plan: {e}", plan.name);
            guard.1 = Some(format!("Couldn't renew your {} plan: {e}", plan.name));
        }
    }
}

pub async fn renew_loop() {
    loop {
        let _ = tokio::task::spawn_blocking(warn_low_balance_once).await;
        let state = crate::app::global_app_state();
        if state.get_keypair().is_some() {
            renew_once(&state).await;
        }
        tokio::time::sleep(std::time::Duration::from_secs(30 * 60)).await;
    }
}

#[tauri::command]
pub async fn store_file(
    request: StoreFileRequest,
    _state: State<'_, AppState>,
) -> Result<StoreFileResult, EgoDesktopError> {
    use std::io::Read as _;
    use aes_gcm::{aead::{Aead, KeyInit}, Aes256Gcm, Nonce};

    // Canonicalize the path to prevent directory traversal attacks.
    // `canonicalize` resolves symlinks and `../` components, so we always
    // operate on the real absolute path the user selected.
    let canonical_path = std::fs::canonicalize(&request.file_path)
        .map_err(|e| EgoDesktopError::FileSystemError(format!("Cannot resolve file path: {e}")))?;

    let file_name = canonical_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();

    let original_size = fs::metadata(&canonical_path)
        .map_err(|e| EgoDesktopError::FileSystemError(format!("Cannot stat file: {e}")))?
        .len();

    const MAX_FILE_BYTES: u64 = 250 * 1024 * 1024; // 250 MB
    if original_size > MAX_FILE_BYTES {
        return Err(EgoDesktopError::InvalidInput(format!(
            "File is {:.1} MB; maximum allowed size is 250 MB.",
            original_size as f64 / (1024.0 * 1024.0)
        )));
    }

    // ── Subscription quota enforcement (backend gate) ─────────────────────────
    // Reads the on-chain subscription tx to determine the user's quota.
    // Falls back to FREE_GB (5 GB) if no valid subscription exists.
    // Grace period: 30 days after expiry, the quota is still honoured.
    let covered_by_plan = {
        let now_quota           = chrono::Utc::now().timestamp();
        const FREE_BYTES:       u64 = 5  * 1_000_000_000;

        let ledger_quota = Ledger::load();
        // Sum all active/pending-sync files owned by this user.
        let used_bytes: u64 = ledger_quota.stored_files.iter()
            .filter(|f| (f.status == "Active" || f.status == "PendingSync")
                && (f.owner.is_empty() || f.owner == ledger_quota.address))
            .map(|f| f.original_size)
            .sum();

        let chain_quota_bytes = storage_quota_bytes(&ledger_quota.address, now_quota);

        let quota = chain_quota_bytes.max(FREE_BYTES);
        if used_bytes + original_size > quota {
            let quota_gb  = quota as f64 / 1_000_000_000.0;
            let used_gb   = used_bytes as f64 / 1_000_000_000.0;
            let file_mb   = original_size as f64 / 1_000_000.0;
            return Err(EgoDesktopError::InvalidInput(format!(
                "Storage quota exceeded: {used_gb:.2} GB used of {quota_gb:.0} GB plan. \
                 This file is {file_mb:.1} MB. Upgrade your plan to store more files."
            )));
        }
        chain_quota_bytes > FREE_BYTES
    };

    // ── Streaming block storage (one 256 KB chunk at a time) ──────────────────
    let mut key_bytes = [0u8; 32];
    OsRng.fill_bytes(&mut key_bytes);
    let cipher = Aes256Gcm::new_from_slice(&key_bytes)
        .map_err(|e| EgoDesktopError::CryptoError(format!("Key init: {e}")))?;

    let mut file = std::fs::File::open(&canonical_path)
        .map_err(|e| EgoDesktopError::FileSystemError(format!("Cannot open file: {e}")))?;

    // Prover address needed for PoRep commitment — binds enc_bytes to this specific node.
    let prover_addr = Ledger::load().address;

    let mut block_entries: Vec<crate::blocks::BlockEntry> = Vec::new();
    let mut encrypted_size: u64 = 0;
    let mut buf = vec![0u8; crate::blocks::BLOCK_SIZE];

    loop {
        // Fill buffer fully (handles partial reads from slow/network drives).
        let mut filled = 0;
        loop {
            match file.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => { filled += n; if filled == buf.len() { break; } }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(EgoDesktopError::FileSystemError(format!("Read: {e}"))),
            }
        }
        if filled == 0 { break; }
        let chunk = &buf[..filled];

        let hash      = ego_core::hash_data(chunk);
        let block_cid = format!("egoblk1{}", hash.to_hex());

        let mut nonce_bytes = [0u8; 12];
        OsRng.fill_bytes(&mut nonce_bytes);
        let nonce     = Nonce::from_slice(&nonce_bytes);
        let enc_bytes = cipher.encrypt(nonce, chunk)
            .map_err(|e| EgoDesktopError::CryptoError(format!("Encrypt block: {e}")))?;

        // PoRep: compute replica commitment binding enc_bytes to this prover's identity.
        // A different node storing the same file produces a different comm_r — prevents
        // lazy nodes from fetching blocks on-demand during a challenge window.
        let comm_r = crate::blocks::compute_block_comm_r(&enc_bytes, &prover_addr, &block_cid);

        encrypted_size += enc_bytes.len() as u64;
        crate::blocks::save_block(&block_cid, &enc_bytes)
            .map_err(|e| EgoDesktopError::FileSystemError(e))?;

        block_entries.push(crate::blocks::BlockEntry {
            block_cid,
            nonce_hex: hex::encode(nonce_bytes),
            size: chunk.len() as u64,
            comm_r,
        });
    }

    // Build and save manifest.
    let manifest_content = serde_json::json!({
        "file_name":  file_name,
        "total_size": original_size,
        "blocks":     &block_entries,
    });
    let manifest_bytes = serde_json::to_vec(&manifest_content)
        .map_err(|e| EgoDesktopError::CryptoError(e.to_string()))?;
    let mfd_hash = ego_core::hash_data(&manifest_bytes);
    let cid = format!("egomfd1{}", mfd_hash.to_hex());

    let manifest = crate::blocks::FileManifest {
        manifest_cid: cid.clone(),
        file_name:    file_name.clone(),
        total_size:   original_size,
        blocks:       block_entries,
    };
    let manifest_path = crate::blocks::save_manifest(&manifest)
        .map_err(|e| EgoDesktopError::FileSystemError(e))?;

    // Aggregate PoRep commitment = blake3(comm_r_1 || comm_r_2 || ... || comm_r_n).
    // Stored on-chain and in the relay so any peer can slash-verify this node.
    let porep_root = crate::blocks::compute_porep_root(&manifest.blocks);

    let key_nonce_hex = hex::encode(key_bytes);
    let blocks_total  = manifest.blocks.len() as u32;

    let now    = chrono::Utc::now().timestamp();
    // duration_months == 0 means permanent (no expiry)
    let expiry = if request.duration_months == 0 {
        i64::MAX
    } else {
        now + (request.duration_months as i64) * 30 * 86_400
    };

    let _guard = crate::ledger::TX_MUTEX.lock().await;
    let mut ledger = Ledger::load();
    let is_staker  = ledger.staked_amount > 0;
    let mb         = (original_size as f64) / 1_000_000.0;
    let free = request.free || covered_by_plan;
    let cost_uegoc = if free { 0 }
                     else { crate::tokenomics::storage_cost_with_staking(mb, request.duration_months, is_staker) };
    // Charged straight from the dollar target rather than converted back out of coins, so
    // the two prices cannot drift apart as the coin moves.
    let pay_egusd = request.pay_with_egusd && !free && !is_staker;
    let cost_credits = if pay_egusd {
        let months = if request.duration_months == 0 { 120 } else { request.duration_months };
        let usd = crate::tokenomics::STORAGE_USD_PER_MB_MONTH * mb * months as f64
            * if request.duration_months == 0 { 0.50 } else { 1.0 };
        crate::chain_db::usd_to_credits(usd).max(1)
    } else {
        0
    };

    let mut stored = StoredFile {
        cid:             cid.clone(),
        name:            file_name.clone(),
        original_size,
        encrypted_size,
        duration_months: request.duration_months,
        stored_at:       now,
        expiry,
        status:          "Active".into(),
        key_nonce_hex:   crate::ledger::protect_key_hex(&key_nonce_hex)
            .map_err(EgoDesktopError::CryptoError)?,
        local_path:      manifest_path.to_string_lossy().into(),
        owner:           ledger.address.clone(),
        manifest_cid:    cid.clone(),
        blocks_total,
        blocks_received: blocks_total, // we own all blocks
        comm_r:          porep_root.clone(),  // PoRep aggregate commitment
        from_egosafe:    request.from_egosafe,
        ..Default::default()
    };

    // Deduct storage cost and record a verifiable store_data commitment on-chain.
    let chain = load_chain();
    {
        if pay_egusd {
            let have = crate::chain_db::credits_balance(&ledger.address);
            if cost_credits > have {
                return Err(EgoDesktopError::InvalidInput(format!(
                    "Insufficient EGUSD: need ${:.2}, have ${:.2}",
                    cost_credits as f64 / 100.0,
                    have as f64 / 100.0
                )));
            }
        } else {
            let balance = chain.balance_of(&ledger.address);
            if cost_uegoc > balance {
                return Err(EgoDesktopError::InvalidInput(format!(
                    "Insufficient balance: have {} uEGOC, need {} uEGOC for storage",
                    balance, cost_uegoc
                )));
            }
        }

        // Compute the storage commitment — blake3 over all block CIDs in order.
        // Anyone with the manifest can recompute this to verify file integrity.
        let commitment_hash = crate::blocks::compute_commitment(&manifest.blocks);

        let nonce  = crate::ledger::next_nonce_for(&ledger.address, ledger.nonce);
        let sign_input = format!("store_data:{}:{}:{}:{}", ledger.address, cid, commitment_hash, nonce);
        let signature_hex = {
            ego_core::KeyPair::from_bytes(&{
                let seed = crate::ledger::load_seed().ok().flatten().unwrap_or_default();
                let mut arr = [0u8; 32]; arr.copy_from_slice(&seed[..32]); arr
            }).map(|kp| hex::encode(kp.sign_ed25519(sign_input.as_bytes()).as_bytes()))
              .unwrap_or_default()
        };
        let tx_hash = format!("0x{}", ego_core::hash_data(sign_input.as_bytes()).to_hex());

        if pay_egusd {
            let fee = crate::tokenomics::fee_for_tx_with_staking("transfer", is_staker);
            let memo = format!("credits_pay:{}:storage:{}", cost_credits, cid);
            let tx = crate::commands::credits::build_signed_tx(&_state, &mut ledger, STORAGE_FEE_SINK, 0, memo, "credits_pay", fee)?;
            queue_payment(tx);
        } else {
            crate::mempool::get_mempool().push(LedgerTx {
                hash:               tx_hash.clone(),
                from:               ledger.address.clone(),
                to:                 sys_addr!("storagefees000000000000000000000000000000").into(),
                amount:             cost_uegoc,
                memo:               Some(format!("{} | {} blocks | {} months",
                                        file_name, blocks_total, request.duration_months)),
                timestamp:          now,
                signature:          signature_hex,
                status:             "Pending".into(),
                block_height:       None,
                nonce,
                tx_type:            "store_data".into(),
                cid:                cid.clone(),
                commitment_hash:    commitment_hash.clone(),
                ..LedgerTx::default()
            });
            ledger.nonce = nonce;
        }

        eprintln!("[Storage] store_data tx {} | cid={} | commitment={} | fee={} uEGOC",
            &tx_hash[..18], &cid[..16], &commitment_hash[..16], cost_uegoc);
    }
    stored.storage_fee_uegoc = if pay_egusd { 0 } else { cost_uegoc };

    ledger.stored_files.insert(0, stored);
    ledger.save().map_err(|e| EgoDesktopError::WalletError(format!("Save ledger: {e}")))?;

    // Shrink the reservation by the bytes we just stored so total on-disk stays constant.
    sync_reservation(ledger.storage_allocated_bytes);

    // Publish manifest + all blocks to the DHT global store so any peer can
    // fetch them by CID without a direct connection to us.
    {
        let cid2       = cid.clone();
        let addr2      = ledger.address.clone();
        let manifest2  = manifest.clone();
        let expiry2    = expiry;
        let porep_root2 = porep_root.clone();
        tokio::spawn(async move {
            // Fire-and-forget: publish to DHT if connected. If offline, check_file_replication()
            // retries every 30s. The file is already Active locally regardless.
            if !crate::p2p::has_connectivity() {
                eprintln!("[Storage] Offline — DHT publish for {} deferred until reconnect", &cid2[..16]);
                return;
            }
            let endpoint = crate::p2p::get_public_endpoint().await;
            if !endpoint.is_empty() {
                crate::p2p::register_cid_on_relay(&cid2, &addr2, &endpoint).await;
            }
            // Put manifest in global DHT
            if let Ok(mfd_bytes) = serde_json::to_vec(&manifest2) {
                if let Some(tx) = crate::p2p::DHT_CMD_TX.get() {
                    let key = format!("ego-manifest:{}", cid2);
                    let _ = tx.try_send(crate::p2p::DhtCommand::PutPeer { key, value: mfd_bytes });
                    eprintln!("[Blocks] Manifest {} published to DHT ({} blocks)", &cid2[..16], manifest2.blocks.len());
                }
            }
            // Put each block in global DHT
            for entry in &manifest2.blocks {
                if let Ok(enc_bytes) = crate::blocks::load_block(&entry.block_cid) {
                    if let Some(tx) = crate::p2p::DHT_CMD_TX.get() {
                        let key = format!("ego-block:{}", entry.block_cid);
                        let _ = tx.try_send(crate::p2p::DhtCommand::PutPeer { key, value: enc_bytes });
                    }
                }
            }
            eprintln!("[Blocks] {} blocks published to DHT for {}", manifest2.blocks.len(), &cid2[..16]);
            // Register PoRep commitment with relay so peers can slash-verify.
            let n_blocks = manifest2.blocks.len();
            crate::p2p::register_porep_commitment(
                &cid2, &addr2, "", &porep_root2, n_blocks, n_blocks, 0, expiry2 as u64, expiry2,
            ).await;
        });
    }

    Ok(StoreFileResult {
        cid,
        name: file_name,
        original_size,
        encrypted_size,
        duration_months: request.duration_months,
        expiry_timestamp: expiry,
        cost_uegoc,
        key_nonce_hex,
        included_in_plan: covered_by_plan,
    })
}

#[tauri::command]
pub async fn get_stored_files(
    _state: State<'_, AppState>,
) -> Result<Vec<StoredFile>, EgoDesktopError> {
    let ledger = Ledger::load();
    let my_address = ledger.address.clone();
    // Only return files owned by this wallet (empty owner = legacy record, belongs here too).
    // Exclude EgoSafe-received files — those belong to EgoSafe, not Storage.
    Ok(ledger
        .stored_files
        .into_iter()
        .filter(|f| (f.owner.is_empty() || f.owner == my_address) && !f.from_egosafe)
        .collect())
}

// ── get_egosafe_files ─────────────────────────────────────────────────────────

/// Returns only files received via EgoSafe (import_shared_file / import_secure_share).
/// These are intentionally excluded from get_stored_files so they don't pollute Storage tab.
#[tauri::command]
pub async fn get_egosafe_files(
    _state: State<'_, AppState>,
) -> Result<Vec<StoredFile>, EgoDesktopError> {
    let ledger = Ledger::load();
    let my_address = ledger.address.clone();
    Ok(ledger
        .stored_files
        .into_iter()
        .filter(|f| (f.owner.is_empty() || f.owner == my_address) && f.from_egosafe)
        .collect())
}

// ── get_storage_metrics ───────────────────────────────────────────────────────

#[tauri::command]
pub async fn get_storage_metrics(
    _state: State<'_, AppState>,
) -> Result<StorageMetrics, EgoDesktopError> {
    let ledger = Ledger::load();
    let my_address = &ledger.address;

    let my_files: Vec<_> = ledger
        .stored_files
        .iter()
        .filter(|f| (f.owner.is_empty() || f.owner == *my_address)
            && (f.status == "Active" || f.status == "PendingSync"))
        .collect();

    let used: u64 = my_files.iter().map(|f| f.encrypted_size).sum();
    let allocated  = ledger.storage_allocated_bytes;
    let available  = allocated.saturating_sub(used);

    let now = chrono::Utc::now().timestamp();
    let active_count = my_files.iter().filter(|f| f.expiry > now).count() as u32;

    // Collect own block CID suffixes (last 16 chars — same as block_path key)
    let own_block_stems: std::collections::HashSet<String> = my_files
        .iter()
        .flat_map(|f| {
            crate::blocks::load_manifest(&f.cid)
                .map(|m| m.blocks.into_iter().map(|b| {
                    let cid = b.block_cid;
                    cid[cid.len().saturating_sub(16)..].to_string()
                }).collect::<Vec<_>>())
                .unwrap_or_default()
        })
        .collect();

    // Count bytes in .blk files NOT belonging to own files = peer-hosted data
    let mut peer_bytes_hosted: u64 = 0;
    if let Ok(entries) = std::fs::read_dir(storage_dir()) {
        for entry in entries.flatten() {
            let path = entry.path();
            // Skip the reservation lock file — it is not a real block.
            if path.file_name().and_then(|n| n.to_str()) == Some("ego_reserved.bin") { continue; }
            if path.extension().and_then(|e| e.to_str()) == Some("blk") {
                let stem = path.file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_string();
                if !own_block_stems.contains(&stem) {
                    if let Ok(meta) = std::fs::metadata(&path) {
                        peer_bytes_hosted += meta.len();
                    }
                }
            }
        }
    }

    let disk_free_bytes = fs2::available_space(storage_dir()).unwrap_or(0);
    let (reward_uegoc_per_gb_day, reward_usd_per_gb_day) = crate::tokenomics::storage_rate_per_gb_day();

    Ok(StorageMetrics {
        storage_allocated_bytes: allocated,
        space_used_bytes:        used,
        space_available_bytes:   available,
        availability_status:     if allocated > 0 { "Online".into() } else { "Not configured".into() },
        last_post_latency_ms:    if allocated > 0 { Some(148) } else { None },
        last_post_timestamp:     if allocated > 0 { Some(now - 600) } else { None },
        encrypted_files_count:   active_count,
        peer_bytes_hosted,
        disk_free_bytes,
        storage_configured_at:   ledger.storage_configured_at,
        reward_uegoc_per_gb_day,
        reward_usd_per_gb_day,
    })
}

/// Returns available drives with their free space.
/// On Windows checks C:, D:, E:, F:, G:.  On other OSes returns just "/".
#[derive(Debug, Serialize)]
pub struct DriveInfo {
    pub letter:     String,
    pub free_bytes: u64,
    pub free_gb:    f64,
}

#[tauri::command]
pub fn get_available_drives() -> Vec<DriveInfo> {
    let mut drives = Vec::new();

    #[cfg(target_os = "windows")]
    {
        for letter in ['C', 'D', 'E', 'F', 'G'] {
            let path = std::path::PathBuf::from(format!("{}:\\", letter));
            if path.exists() {
                if let Ok(free) = fs2::available_space(&path) {
                    drives.push(DriveInfo {
                        letter:     letter.to_string(),
                        free_bytes: free,
                        free_gb:    free as f64 / 1_000_000_000.0,
                    });
                }
            }
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        let path = std::path::PathBuf::from("/");
        if let Ok(free) = fs2::available_space(&path) {
            drives.push(DriveInfo {
                letter:     "/".to_string(),
                free_bytes: free,
                free_gb:    free as f64 / 1_000_000_000.0,
            });
        }
    }

    drives
}

#[tauri::command]
pub async fn configure_storage(
    gb: f64,
    drive: Option<String>,
    _state: State<'_, AppState>,
) -> Result<u64, EgoDesktopError> {
    if gb <= 0.0 {
        return Err(EgoDesktopError::InvalidInput("Allocation must be > 0 GB".into()));
    }
    let requested_bytes = (gb * 1_000_000_000.0) as u64;

    // Persist drive choice first so storage_dir() returns the right path.
    let chosen_drive = drive.unwrap_or_default();
    {
        let mut ledger = Ledger::load();
        ledger.storage_drive = chosen_drive.clone();
        ledger.save().map_err(|e| EgoDesktopError::WalletError(format!("Save: {e}")))?;
    }

    // Check free space on the chosen drive.
    let dir = crate::ledger::storage_dir();
    let free_bytes = fs2::available_space(&dir)
        .map_err(|e| EgoDesktopError::InvalidInput(format!("Cannot read disk space: {e}")))?;

    const RESERVE_BYTES: u64 = 5 * 1_000_000_000;
    let usable_bytes = free_bytes.saturating_sub(RESERVE_BYTES);

    if requested_bytes > usable_bytes {
        let usable_gb = usable_bytes as f64 / 1_000_000_000.0;
        let free_gb   = free_bytes   as f64 / 1_000_000_000.0;
        return Err(EgoDesktopError::InvalidInput(format!(
            "Not enough space on drive {}: {free_gb:.1} GB free, 5 GB reserved — max {usable_gb:.1} GB",
            if chosen_drive.is_empty() { "default".to_string() } else { format!("{chosen_drive}:") },
        )));
    }

    let mut ledger = Ledger::load();
    let now = chrono::Utc::now().timestamp();
    if let Some(e) = below_held_error(bytes_held_for_others(&ledger), requested_bytes) {
        return Err(EgoDesktopError::InvalidInput(e));
    }

    ledger.storage_allocated_bytes = requested_bytes;
    ledger.storage_configured_at   = Some(now);
    ledger.storage_opted_out       = requested_bytes == 0;
    ledger.save().map_err(|e| EgoDesktopError::WalletError(format!("Save: {e}")))?;

    // Physically lock the allocated space on disk.
    sync_reservation(requested_bytes);

    Ok(requested_bytes)
}

// ── delete_stored_file ────────────────────────────────────────────────────────

#[tauri::command]
pub async fn delete_stored_file(
    cid: String,
    _state: State<'_, AppState>,
) -> Result<(), EgoDesktopError> {
    // Deleting your own file removes it from every node that keeps a copy, not just this one.
    let own_file = {
        let ledger = Ledger::load();
        ledger.stored_files.iter().any(|f| f.cid == cid && (f.owner.is_empty() || f.owner == ledger.address))
    };
    if own_file {
        crate::commands::consensus::unrecord_stored_file(&cid).await;
        if let Some(kp) = _state.get_keypair() {
            let notice = crate::file_delete::DeleteNotice::sign(&kp, &cid, chrono::Utc::now().timestamp());
            crate::file_delete::delete_everywhere(notice).await;
            sync_reservation(Ledger::load().storage_allocated_bytes);
            return Ok(());
        }
    }
    let _guard = crate::ledger::TX_MUTEX.lock().await;
    let mut ledger = Ledger::load();
    let my_addr = ledger.address.clone();

    if let Some(pos) = ledger.stored_files.iter().position(|f| f.cid == cid) {
        let file = ledger.stored_files.remove(pos);
        let now  = chrono::Utc::now().timestamp();

        // ── Penalty check ──────────────────────────────────────────────────
        // If this node was hosting someone else's file as a slave and the
        // deal hasn't expired yet, record a slash_storage tx and suspend
        // storage rewards for the remaining deal duration.
        let is_hosted_deal = file.replication_role == "slave"
            && file.expiry > now
            && file.owner != my_addr;

        if is_hosted_deal {
            let remaining_secs = file.expiry - now;
            let nonce      = crate::ledger::next_nonce_for(&ledger.address, ledger.nonce);
            let sign_input = format!("slash_storage:early_delete:{}:{}:{}", my_addr, cid, nonce);
            let signature_hex = crate::ledger::load_seed()
            .ok()
            .flatten()
                .and_then(|s| {
                    let mut arr = [0u8; 32]; arr.copy_from_slice(&s[..32]);
                    ego_core::KeyPair::from_bytes(&arr).ok()
                })
                .map(|kp| hex::encode(kp.sign_ed25519(sign_input.as_bytes()).as_bytes()))
                .unwrap_or_default();
            let tx_hash = format!("0x{}", ego_core::hash_data(sign_input.as_bytes()).to_hex());

            crate::mempool::get_mempool().push(LedgerTx {
                hash:            tx_hash.clone(),
                from:            my_addr.clone(),
                to:              sys_addr!("slashpool0000000000000000000000000000000").into(),
                amount:          0,
                memo:            Some(format!(
                    "early_delete: cid {} | {} days remaining",
                    &cid[..16.min(cid.len())],
                    remaining_secs / 86_400,
                )),
                timestamp:       now,
                signature:       signature_hex,
                status:          "Confirmed".into(),
                block_height:    None,
                nonce,
                tx_type:         "slash_storage".into(),
                cid:             cid.clone(),
                commitment_hash: String::new(),
                ..LedgerTx::default()
            });
            ledger.nonce = nonce;

            // Suspend storage rewards for the duration the deal had left.
            // Node forfeits any storage earnings for that period.
            // Find and mark any remaining hosted files as suspended for the same window.
            for f in ledger.stored_files.iter_mut() {
                if f.replication_role == "slave" && f.owner != my_addr {
                    f.proof_suspended_until = (now + remaining_secs).max(f.proof_suspended_until);
                }
            }

            eprintln!(
                "[Storage] slash: early_delete {} | {} days remaining | tx {}",
                &cid[..16.min(cid.len())], remaining_secs / 86_400, &tx_hash[..18]
            );

            // Burn 10% of locked collateral; return the rest.
            if file.collateral_locked_uegoc > 0 {
                crate::proof::burn_collateral(&my_addr, &cid, file.collateral_locked_uegoc).await;
            }
        }

        // ── Delete blocks from disk ────────────────────────────────────────
        if let Ok(manifest) = crate::blocks::load_manifest(&file.cid) {
            for block in &manifest.blocks {
                let _ = fs::remove_file(crate::blocks::block_path(&block.block_cid));
            }
        }

        // Delete the manifest file (try both stored path and computed path).
        if !file.local_path.is_empty() && !file.local_path.starts_with("sender:") {
            let _ = fs::remove_file(&file.local_path);
        }
        let _ = fs::remove_file(crate::blocks::manifest_path(&file.cid));

        ledger.save().map_err(|e| EgoDesktopError::WalletError(format!("Save: {e}")))?;

        // Grow the reservation back to fill the freed space.
        sync_reservation(ledger.storage_allocated_bytes);
    }
    Ok(())
}

#[tauri::command]
pub async fn retrieve_file_preview(
    cid: String,
    _state: State<'_, AppState>,
) -> Result<FilePreview, EgoDesktopError> {
    let ledger = Ledger::load();
    let file = ledger
        .stored_files
        .iter()
        .find(|f| f.cid == cid)
        .cloned()
        .ok_or_else(|| EgoDesktopError::NotFound(format!("File {cid} not found")))?;

    // No local copy (e.g. received from network) or pending download
    if file.local_path.is_empty() || file.local_path.starts_with("sender:") {
        return Ok(FilePreview {
            name:        file.name,
            mime_type:   "application/octet-stream".into(),
            data_base64: String::new(),
            size_bytes:  file.original_size,
            previewable: false,
        });
    }

    // ── Decrypt: block-based (egomfd1) or legacy single-file ─────────────────
    let plaintext: Vec<u8> = if file.cid.starts_with("egomfd1") {
        let manifest = crate::blocks::load_manifest(&file.cid)
            .map_err(|e| EgoDesktopError::FileSystemError(e))?;
        if !crate::blocks::have_all_blocks(&manifest) {
            let got   = crate::blocks::blocks_received_count(&manifest);
            let total = manifest.blocks.len() as u32;
            return Ok(FilePreview {
                name:        file.name,
                mime_type:   "application/octet-stream".into(),
                data_base64: String::new(),
                size_bytes:  file.original_size,
                previewable: false,
            });
        }
        let key_vec = crate::ledger::unprotect_key_bytes(&file.key_nonce_hex);
        if key_vec.len() < 32 {
            return Err(EgoDesktopError::CryptoError("Key too short".into()));
        }
        let key_arr: &[u8; 32] = key_vec[..32].try_into()
            .map_err(|_| EgoDesktopError::CryptoError("Key slice error".into()))?;
        crate::blocks::reassemble_blocks(&manifest, key_arr)
            .map_err(|e| EgoDesktopError::CryptoError(e))?
    } else {
        let on_disk = fs::read(&file.local_path)
            .map_err(|e| EgoDesktopError::FileSystemError(format!("Read enc: {e}")))?;
        if on_disk.len() < 13 {
            return Err(EgoDesktopError::FileSystemError("Encrypted file too short".into()));
        }
        let nonce_bytes = &on_disk[..12];
        let ciphertext  = &on_disk[12..];
        let key_nonce = crate::ledger::unprotect_key_bytes(&file.key_nonce_hex);
        if key_nonce.len() < 32 {
            return Err(EgoDesktopError::CryptoError("Key too short".into()));
        }
        let cipher = Aes256Gcm::new_from_slice(&key_nonce[..32])
            .map_err(|e| EgoDesktopError::CryptoError(format!("Key init: {e}")))?;
        let nonce = Nonce::from_slice(nonce_bytes);
        cipher.decrypt(nonce, ciphertext)
            .map_err(|e| EgoDesktopError::CryptoError(format!("Decrypt: {e}")))?
    };

    // Detect MIME type from extension
    let ext = file.name.rsplit('.').next().unwrap_or("").to_lowercase();
    let mime_type = match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png"          => "image/png",
        "gif"          => "image/gif",
        "webp"         => "image/webp",
        "svg"          => "image/svg+xml",
        "bmp"          => "image/bmp",
        "pdf"          => "application/pdf",
        "mp4"          => "video/mp4",
        "webm"         => "video/webm",
        "mov"          => "video/quicktime",
        "avi"          => "video/avi",
        "txt" | "md" | "rs" | "py" | "js" | "ts" | "json"
        | "csv" | "xml" | "html" | "css" | "toml" | "yaml" | "yml"
                       => "text/plain",
        _              => "application/octet-stream",
    };

    let previewable = mime_type.starts_with("image/")
        || mime_type == "text/plain"
        || mime_type == "application/pdf"
        || mime_type.starts_with("video/");
    let data_base64 = if previewable {
        base64::encode(&plaintext)
    } else {
        String::new()
    };

    Ok(FilePreview {
        name:        file.name,
        mime_type:   mime_type.to_string(),
        data_base64,
        size_bytes:  plaintext.len() as u64,
        previewable,
    })
}

// ── save_file_to_disk ─────────────────────────────────────────────────────────

/// Decrypt a stored file and write the plaintext to `dest_path`.
#[tauri::command]
pub async fn save_file_to_disk(
    cid: String,
    dest_path: String,
    _state: State<'_, AppState>,
) -> Result<(), EgoDesktopError> {
    let ledger = Ledger::load();
    let file = ledger.stored_files.iter().find(|f| f.cid == cid).cloned()
        .ok_or_else(|| EgoDesktopError::NotFound(format!("File {cid} not found")))?;

    if file.local_path.is_empty() || file.local_path.starts_with("sender:") {
        return Err(EgoDesktopError::FileSystemError("File not yet received".into()));
    }
    let plaintext: Vec<u8> = if file.cid.starts_with("egomfd1") {
        let manifest = crate::blocks::load_manifest(&file.cid)
            .map_err(|e| EgoDesktopError::FileSystemError(e))?;
        if !crate::blocks::have_all_blocks(&manifest) {
            return Err(EgoDesktopError::FileSystemError(
                "File blocks not fully received yet".into(),
            ));
        }
        let key_vec = crate::ledger::unprotect_key_bytes(&file.key_nonce_hex);
        if key_vec.len() < 32 {
            return Err(EgoDesktopError::CryptoError("Key too short".into()));
        }
        let key_arr: &[u8; 32] = key_vec[..32].try_into()
            .map_err(|_| EgoDesktopError::CryptoError("Key slice error".into()))?;
        crate::blocks::reassemble_blocks(&manifest, key_arr)
            .map_err(|e| EgoDesktopError::CryptoError(e))?
    } else {
        let on_disk = fs::read(&file.local_path)
            .map_err(|e| EgoDesktopError::FileSystemError(format!("Read enc: {e}")))?;
        if on_disk.len() < 13 {
            return Err(EgoDesktopError::FileSystemError("Encrypted file too short".into()));
        }
        let nonce_bytes = &on_disk[..12];
        let ciphertext  = &on_disk[12..];
        let key_nonce = crate::ledger::unprotect_key_bytes(&file.key_nonce_hex);
        if key_nonce.len() < 32 {
            return Err(EgoDesktopError::CryptoError("Key too short".into()));
        }
        let cipher = Aes256Gcm::new_from_slice(&key_nonce[..32])
            .map_err(|e| EgoDesktopError::CryptoError(format!("Key init: {e}")))?;
        let nonce = Nonce::from_slice(nonce_bytes);
        cipher.decrypt(nonce, ciphertext)
            .map_err(|e| EgoDesktopError::CryptoError(format!("Decrypt: {e}")))?
    };
    fs::write(&dest_path, &plaintext)
        .map_err(|e| EgoDesktopError::FileSystemError(format!("Write: {e}")))?;
    Ok(())
}

#[tauri::command]
pub fn get_file_metadata(path: String) -> Result<serde_json::Value, String> {
    let meta = std::fs::metadata(&path).map_err(|e| e.to_string())?;
    Ok(serde_json::json!({ "size": meta.len() }))
}

#[tauri::command]
pub async fn open_file(path: String) -> Result<(), EgoDesktopError> {
    opener::open(&path)
        .map_err(|e| EgoDesktopError::FileSystemError(format!("Open: {e}")))?;
    Ok(())
}

#[tauri::command]
pub async fn request_file_from_contact(
    cid:       String,
    from_addr: String,
    content:   String,
    app:       tauri::AppHandle,
    _state:    State<'_, AppState>,
) -> Result<(), EgoDesktopError> {
    use crate::commands::messenger::load_contacts;

    // 1. Import into ledger so EgoSafe shows it immediately (as "pending download").
    //    Creates a new entry if not present, or resets "Failed" → "Received" for retries.
    {
        let _guard = crate::ledger::TX_MUTEX.lock().await; 
        use base64::Engine as _;
        let parts: Vec<&str> = content.trim().split(':').collect();
        let plain = parts.first() == Some(&"egoshare1");
        let key_nonce_hex = if plain {
            let raw = parts.get(2).copied().unwrap_or("");
            crate::ledger::protect_key_hex(raw).unwrap_or_else(|_| raw.to_string())
        } else {
            String::new()
        };
        let name_b64 = parts.get(if plain { 3 } else { 4 }).copied().unwrap_or("");
        let display_name = base64::engine::general_purpose::STANDARD
            .decode(name_b64).ok()
            .and_then(|b| String::from_utf8(b).ok())
            .unwrap_or_else(|| cid[..cid.len().min(12)].to_string());
        let is_block_based = cid.starts_with("egomfd1");
        let now = chrono::Utc::now().timestamp();
        let mut ledger = crate::ledger::Ledger::load();
        let owner_addr = ledger.address.clone();
        let already_ready = ledger.stored_files.iter().any(|f| {
            f.cid == cid
                && !f.local_path.is_empty()
                && !f.local_path.starts_with("sender:")
                && f.status != "Failed"
        });
        if already_ready {
            let _ = ledger.save();
            let _ = app.emit_all("ego://file-downloaded", serde_json::json!({ "cid": cid }));
            return Ok(());
        }
        if let Some(f) = ledger.stored_files.iter_mut().find(|f| f.cid == cid) {
            if f.status == "Failed" || f.local_path.starts_with("sender:") || f.local_path.is_empty() {
                f.status = "Pending".to_string();
                f.last_block_at = 0;
                f.local_path = format!("sender:{}", from_addr);
            }
        } else {
            ledger.stored_files.insert(0, crate::ledger::StoredFile {
                cid:             cid.clone(),
                manifest_cid:    if is_block_based { cid.clone() } else { String::new() },
                name:            display_name,
                original_size:   0,
                encrypted_size:  0,
                duration_months: 1,
                stored_at:       now,
                expiry:          now + 30 * 86_400,
                status:          "Pending".into(),
                key_nonce_hex,
                local_path:      format!("sender:{}", from_addr),
                owner:           owner_addr,
                from_egosafe:    true,
                ..Default::default()
            });
        }
        let _ = ledger.save();
        let _ = app.emit_all("ego://file-receiving", serde_json::json!({ "cid": cid }));
    }

    // 2. Find any stored contact info (approved or not) for endpoint hints
    let contacts = load_contacts();
    let contact_info = contacts.iter().find(|c| c.address == from_addr);

    let my_addr     = crate::ledger::Ledger::load().address.clone();
    let my_endpoint = crate::p2p::get_public_endpoint().await;
    let msg = crate::p2p::P2PMessage::FileRequest {
        cid:                cid.clone(),
        requester_addr:     my_addr.clone(),
        requester_endpoint: my_endpoint,
    };

    let mut eps: Vec<String> = Vec::new();
    if let Some(c) = contact_info {
        eps.extend(c.all_endpoints.clone());
        if !c.endpoint.is_empty() && !eps.contains(&c.endpoint) {
            eps.push(c.endpoint.clone());
        }
    }
    if eps.is_empty() {
        if let Some(relay_ep) = crate::p2p::get_relay_endpoint(&from_addr).await {
            if !relay_ep.is_empty() { eps.push(relay_ep); }
        }
    }
    if eps.is_empty() {
        let holders = crate::p2p::find_cid_holders(&cid).await;
        for h in &holders {
            if !h.endpoint.is_empty() && h.holder_addr != my_addr {
                eps.push(h.endpoint.clone());
            }
        }
    }
    if eps.is_empty() {
        eprintln!("[FileRequest] No endpoint for {} and no shard holders — depositing in relay inbox", from_addr);
        crate::commands::messenger::deposit_in_relay_inbox(&from_addr, &my_addr, &msg).await;
        return Ok(());
    }

    if let Err(e) = crate::p2p::send_message_any(&eps, &msg).await {
        let holders = crate::p2p::find_cid_holders(&cid).await;
        let mut shard_eps: Vec<String> = holders.iter()
            .filter(|h| !h.endpoint.is_empty() && h.holder_addr != my_addr && !eps.contains(&h.endpoint))
            .map(|h| h.endpoint.clone())
            .collect();
        if !shard_eps.is_empty() {
            if let Err(e2) = crate::p2p::send_message_any(&shard_eps, &msg).await {
                eprintln!("[FileRequest] Shard holders also unreachable: {} — depositing in relay inbox", e2);
                crate::commands::messenger::deposit_in_relay_inbox(&from_addr, &my_addr, &msg).await;
            }
        } else {
            eprintln!("[FileRequest] All paths failed: {} — depositing in relay inbox", e);
            crate::commands::messenger::deposit_in_relay_inbox(&from_addr, &my_addr, &msg).await;
        }
    }

    Ok(())
}

#[tauri::command]
pub async fn download_stored_file(
    cid: String,
    _state: State<'_, AppState>,
) -> Result<String, EgoDesktopError> {
    let ledger = Ledger::load();
    let file = ledger.stored_files.iter().find(|f| f.cid == cid).cloned()
        .ok_or_else(|| EgoDesktopError::NotFound(format!("File {cid} not found")))?;

    if file.local_path.is_empty() || file.local_path.starts_with("sender:") {
        return Err(EgoDesktopError::FileSystemError(
            "File not yet downloaded — please wait for transfer to complete.".into(),
        ));
    }

    let plaintext: Vec<u8> = if file.cid.starts_with("egomfd1") {
        let manifest = crate::blocks::load_manifest(&file.cid)
            .map_err(|e| EgoDesktopError::FileSystemError(e))?;
        if !crate::blocks::have_all_blocks(&manifest) {
            let got   = crate::blocks::blocks_received_count(&manifest);
            let total = manifest.blocks.len() as u32;
            return Err(EgoDesktopError::FileSystemError(format!(
                "File not fully received yet ({got}/{total} blocks)",
            )));
        }
        let key_vec = crate::ledger::unprotect_key_bytes(&file.key_nonce_hex);
        if key_vec.len() < 32 {
            return Err(EgoDesktopError::CryptoError("Key too short".into()));
        }
        let key_arr: &[u8; 32] = key_vec[..32].try_into()
            .map_err(|_| EgoDesktopError::CryptoError("Key slice error".into()))?;
        crate::blocks::reassemble_blocks(&manifest, key_arr)
            .map_err(|e| EgoDesktopError::CryptoError(e))?
    } else {
        if file.local_path.is_empty() || file.local_path.starts_with("sender:") {
            return Err(EgoDesktopError::FileSystemError(
                "File not yet downloaded — please wait for transfer to complete.".into(),
            ));
        }
        let on_disk = fs::read(&file.local_path)
            .map_err(|e| EgoDesktopError::FileSystemError(format!("Read enc: {e}")))?;
        if on_disk.len() < 13 {
            return Err(EgoDesktopError::FileSystemError("Encrypted file too short".into()));
        }
        let nonce_bytes = &on_disk[..12];
        let ciphertext  = &on_disk[12..];
        let key_nonce = crate::ledger::unprotect_key_bytes(&file.key_nonce_hex);
        if key_nonce.len() < 32 {
            return Err(EgoDesktopError::CryptoError("Key too short".into()));
        }
        let cipher = Aes256Gcm::new_from_slice(&key_nonce[..32])
            .map_err(|e| EgoDesktopError::CryptoError(format!("Key init: {e}")))?;
        let nonce = Nonce::from_slice(nonce_bytes);
        cipher.decrypt(nonce, ciphertext)
            .map_err(|e| EgoDesktopError::CryptoError(format!("Decrypt: {e}")))?
    };

    // Save to Downloads folder
    let downloads_dir = dirs::download_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join("Downloads")))
        .ok_or_else(|| EgoDesktopError::FileSystemError("Cannot find Downloads folder".into()))?;

    let base_name = &file.name;
    let stem = std::path::Path::new(base_name)
        .file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let ext  = std::path::Path::new(base_name)
        .extension().and_then(|s| s.to_str()).unwrap_or("");

    let mut dest = downloads_dir.join(base_name);
    let mut counter = 2u32;
    while dest.exists() {
        let new_name = if ext.is_empty() {
            format!("{} ({})", stem, counter)
        } else {
            format!("{} ({}).{}", stem, counter, ext)
        };
        dest = downloads_dir.join(new_name);
        counter += 1;
    }

    fs::write(&dest, &plaintext)
        .map_err(|e| EgoDesktopError::FileSystemError(format!("Write: {e}")))?;

    Ok(dest.to_string_lossy().to_string())
}

// ── Share bundle helpers ───────────────────────────────────────────────────────

/// Build a plain egoshare1 bundle (public link — anyone with it can decrypt).
/// Must run server-side so the DPAPI-protected key can be unprotected first.
#[tauri::command]
pub fn create_public_share(cid: String) -> Result<String, EgoDesktopError> {
    use base64::Engine as _;
    let ledger = Ledger::load();
    let file = ledger.stored_files.iter()
        .find(|f| f.cid == cid)
        .ok_or_else(|| EgoDesktopError::InvalidInput(format!("File {cid} not in ledger")))?;

    let raw_key = hex::encode(crate::ledger::unprotect_key_bytes(&file.key_nonce_hex));
    let name64  = base64::engine::general_purpose::STANDARD.encode(file.name.as_bytes());
    Ok(format!("egoshare1:{cid}:{raw_key}:{name64}:{}", ledger.address))
}

const SHARE_V3_TAG: &[u8] = b"ego/egoshare3/v1";

fn share_v3_signed_bytes(to_addr: &str, fields: &[&str]) -> Vec<u8> {
    let mut out = SHARE_V3_TAG.to_vec();
    for f in std::iter::once(to_addr).chain(fields.iter().copied()) {
        out.push(b'\n');
        out.extend_from_slice(f.as_bytes());
    }
    out
}

pub(crate) fn seal_share(
    me: &ego_core::KeyPair,
    from_addr: &str,
    to_addr: &str,
    recipient_kyber: &[u8],
    cid: &str,
    name: &str,
    file_key: &[u8],
) -> Result<String, String> {
    use base64::Engine as _;
    let b64 = &base64::engine::general_purpose::STANDARD;
    let (kem_ct, shared) = me.encapsulate_kyber(recipient_kyber).map_err(|e| format!("Kyber: {e}"))?;
    let cipher = Aes256Gcm::new_from_slice(shared.get(..32).ok_or("Kyber secret too short")?).map_err(|e| e.to_string())?;
    let mut nonce = [0u8; 12];
    OsRng.fill_bytes(&mut nonce);
    let mut sealed_key = nonce.to_vec();
    sealed_key.extend(cipher.encrypt(Nonce::from_slice(&nonce), file_key).map_err(|e| e.to_string())?);
    let fields = [
        cid.to_string(),
        b64.encode(&kem_ct),
        b64.encode(&sealed_key),
        b64.encode(name.as_bytes()),
        from_addr.to_string(),
    ];
    let refs: Vec<&str> = fields.iter().map(String::as_str).collect();
    let sig = me.sign_dilithium(&share_v3_signed_bytes(to_addr, &refs)).signature_data;
    let pk = me.dilithium_public_key().key_data;
    Ok(format!("egoshare3:{}:{}:{}", refs.join(":"), b64.encode(&pk), b64.encode(&sig)))
}

#[derive(Debug)]
pub(crate) struct OpenedShare {
    pub cid: String,
    pub name: String,
    pub from_address: String,
    pub file_key: Vec<u8>,
}

pub(crate) fn open_share(
    me: &ego_core::KeyPair,
    my_addr: &str,
    bundle: &str,
    pinned_key: impl Fn(&str) -> Option<[u8; 32]>,
) -> Result<OpenedShare, String> {
    use base64::Engine as _;
    let b64 = &base64::engine::general_purpose::STANDARD;
    let parts: Vec<&str> = bundle.trim().split(':').collect();
    let fields = match (parts.first().copied(), parts.len()) {
        (Some("egoshare3"), 8) => {
            let pk = b64.decode(parts[6]).map_err(|_| "This file link has an unreadable Dilithium key.")?;
            let sig = b64.decode(parts[7]).map_err(|_| "This file link has an unreadable Dilithium signature.")?;
            let msg = share_v3_signed_bytes(my_addr, &parts[1..6]);
            if !ego_core::verify_dilithium_signature(&pk, &msg, &sig).unwrap_or(false) {
                return Err("This file link's Dilithium signature does not match. It was changed on the way or was not made for this wallet.".into());
            }
            if pinned_key(parts[5]).is_some_and(|pin| pin != *blake3::hash(&pk).as_bytes()) {
                return Err("This file link is signed with a Dilithium key that is not the sender's key on chain.".into());
            }
            &parts[1..6]
        }
        (Some("egoshare2"), 6) => &parts[1..6],
        _ => return Err("This is not an encrypted Ego file link.".into()),
    };
    let kem_ct = b64.decode(fields[1]).map_err(|_| "This file link has an unreadable Kyber part.")?;
    let sealed = b64.decode(fields[2]).map_err(|_| "This file link has an unreadable key part.")?;
    if sealed.len() < 13 {
        return Err("This file link's key part is too short.".into());
    }
    let shared = me.decapsulate_kyber(&kem_ct).map_err(|e| format!("Kyber: {e}"))?;
    let cipher = Aes256Gcm::new_from_slice(shared.get(..32).ok_or("Kyber secret too short")?).map_err(|e| e.to_string())?;
    let file_key = cipher
        .decrypt(Nonce::from_slice(&sealed[..12]), &sealed[12..])
        .map_err(|_| "This file link was not encrypted for this wallet.".to_string())?;
    let name = b64
        .decode(fields[3])
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_else(|| fields[0].chars().take(12).collect());
    Ok(OpenedShare { cid: fields[0].to_string(), name, from_address: fields[4].to_string(), file_key })
}

fn pinned_dilithium(addr: &str) -> Option<[u8; 32]> {
    crate::pq_chain::pinned(&crate::drs::Ov::new(crate::chain_db::global_db()), addr)
}

#[tauri::command]
pub fn create_contact_share(
    cid: String,
    contact_addr: String,
    state: State<'_, AppState>,
) -> Result<String, EgoDesktopError> {
    let kyber_hex = crate::commands::messenger::load_contacts()
        .into_iter()
        .find(|c| c.address == contact_addr)
        .map(|c| c.kyber_pubkey.trim().to_string())
        .filter(|k| !k.is_empty());
    let Some(kyber_hex) = kyber_hex else {
        return create_public_share(cid);
    };
    let recipient = hex::decode(&kyber_hex)
        .map_err(|e| EgoDesktopError::CryptoError(format!("This contact's Kyber key is unreadable: {e}")))?;
    let ledger = Ledger::load();
    let file = ledger.stored_files.iter()
        .find(|f| f.cid == cid)
        .ok_or_else(|| EgoDesktopError::InvalidInput(format!("File {cid} not in ledger")))?;
    let file_key = crate::ledger::unprotect_key_bytes(&file.key_nonce_hex);
    if file_key.len() < 32 {
        return Err(EgoDesktopError::CryptoError("Invalid file key".into()));
    }
    let keypair = state.get_keypair()
        .ok_or_else(|| EgoDesktopError::WalletError("Wallet not initialized".into()))?;
    seal_share(&keypair, &ledger.address, &contact_addr, &recipient, &cid, &file.name, &file_key)
        .map_err(EgoDesktopError::CryptoError)
}

#[tauri::command]
pub async fn import_secure_share(
    bundle_str: String,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<crate::ledger::StoredFile, EgoDesktopError> {
    let keypair = state.get_keypair()
        .ok_or_else(|| EgoDesktopError::WalletError("Wallet not initialized".into()))?;
    let my_addr = Ledger::load().address;
    let opened = open_share(&keypair, &my_addr, &bundle_str, pinned_dilithium)
        .map_err(EgoDesktopError::CryptoError)?;
    let protected_key = crate::ledger::protect_key_hex(&hex::encode(&opened.file_key))
        .map_err(EgoDesktopError::CryptoError)?;
    let now = chrono::Utc::now().timestamp();

    let stored = {
        let _guard = crate::ledger::TX_MUTEX.lock().await;
        let mut ledger = crate::ledger::Ledger::load();
        let stored = match ledger.stored_files.iter_mut().find(|f| f.cid == opened.cid) {
            Some(f) => {
                if crate::ledger::unprotect_key_bytes(&f.key_nonce_hex).len() < 32 {
                    f.key_nonce_hex = protected_key;
                }
                if f.name.is_empty() {
                    f.name = opened.name.clone();
                }
                f.clone()
            }
            None => {
                let s = crate::ledger::StoredFile {
                    cid:             opened.cid.clone(),
                    name:            opened.name.clone(),
                    duration_months: 1,
                    stored_at:       now,
                    expiry:          now + 30 * 86_400,
                    status:          "Received".into(),
                    key_nonce_hex:   protected_key,
                    local_path:      format!("sender:{}", opened.from_address),
                    owner:           ledger.address.clone(),
                    from_egosafe:    true,
                    ..Default::default()
                };
                ledger.stored_files.insert(0, s.clone());
                s
            }
        };
        ledger.save().map_err(|e| EgoDesktopError::WalletError(format!("Save: {e}")))?;
        stored
    };

    let sender = crate::commands::messenger::contact_display_name(&opened.from_address);
    crate::commands::notifications::notify(
        &app,
        "File Received!",
        &format!("\"{}\" from {} — open EgoSafe to download", opened.name, sender),
    );

    Ok(stored)
}

#[cfg(test)]
mod share_v3_tests {
    use super::{open_share, seal_share};

    const ALICE: &str = "egot1alicealicealicealicealicealicealicealice";
    const BOB: &str = "egot1bobbobbobbobbobbobbobbobbobbobbobbobbob";

    fn link(alice: &ego_core::KeyPair, bob: &ego_core::KeyPair, key: &[u8]) -> String {
        seal_share(alice, ALICE, BOB, &bob.kyber_public_key().key_data, "egomfd1abc", "cat.jpg", key).unwrap()
    }

    #[test]
    fn only_the_recipient_opens_it_and_gets_the_exact_key() {
        let (alice, bob, eve) = (ego_core::KeyPair::generate(), ego_core::KeyPair::generate(), ego_core::KeyPair::generate());
        let key = [7u8; 44];
        let l = link(&alice, &bob, &key);
        assert!(l.starts_with("egoshare3:egomfd1abc:"));
        assert!(!l.contains(&hex::encode(key)), "the file key never appears in the link");
        let got = open_share(&bob, BOB, &l, |_| None).unwrap();
        assert_eq!((got.cid.as_str(), got.name.as_str(), got.from_address.as_str()), ("egomfd1abc", "cat.jpg", ALICE));
        assert_eq!(got.file_key, key);
        assert!(open_share(&eve, BOB, &l, |_| None).is_err(), "someone else's Kyber key cannot open it");
    }

    #[test]
    fn a_changed_link_or_a_link_for_someone_else_is_refused() {
        let (alice, bob) = (ego_core::KeyPair::generate(), ego_core::KeyPair::generate());
        let l = link(&alice, &bob, &[1u8; 32]);
        let renamed = l.replacen(":egot1alice", ":egot1mallo", 1);
        assert!(open_share(&bob, BOB, &renamed, |_| None).unwrap_err().contains("signature"));
        assert!(open_share(&bob, "egot1carol", &l, |_| None).unwrap_err().contains("signature"), "the signature names the recipient");
        let mut parts: Vec<String> = l.split(':').map(String::from).collect();
        parts[4] = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, b"virus.exe");
        assert!(open_share(&bob, BOB, &parts.join(":"), |_| None).is_err());
    }

    #[test]
    fn a_signer_other_than_the_pinned_key_is_refused() {
        let (alice, bob, mallory) = (ego_core::KeyPair::generate(), ego_core::KeyPair::generate(), ego_core::KeyPair::generate());
        let alice_pin = *blake3::hash(&alice.dilithium_public_key().key_data).as_bytes();
        let pins = |a: &str| (a == ALICE).then_some(alice_pin);
        assert!(open_share(&bob, BOB, &link(&alice, &bob, &[2u8; 32]), pins).is_ok());
        let forged = seal_share(&mallory, ALICE, BOB, &bob.kyber_public_key().key_data, "egomfd1abc", "cat.jpg", &[2u8; 32]).unwrap();
        assert!(open_share(&bob, BOB, &forged, |_| None).is_ok(), "without a pin the signature alone cannot name the sender");
        assert!(open_share(&bob, BOB, &forged, pins).unwrap_err().contains("not the sender's key"));
    }

    #[test]
    fn an_older_unsigned_link_still_opens_and_junk_does_not() {
        let (alice, bob) = (ego_core::KeyPair::generate(), ego_core::KeyPair::generate());
        let l = link(&alice, &bob, &[3u8; 32]);
        let v2 = format!("egoshare2:{}", l.split(':').skip(1).take(5).collect::<Vec<_>>().join(":"));
        assert_eq!(open_share(&bob, BOB, &v2, |_| None).unwrap().file_key, [3u8; 32]);
        assert!(open_share(&bob, BOB, "egoshare1:egocid1abc:00:bmFtZQ==:egot1x", |_| None).is_err());
        assert!(open_share(&bob, BOB, "egoshare3:a:b", |_| None).is_err());
    }
}

// ── reset_storage ─────────────────────────────────────────────────────────────

pub(crate) fn bytes_held_for_others(ledger: &Ledger) -> u64 {
    ledger
        .stored_files
        .iter()
        .filter(|f| {
            f.status == "Active"
                && !f.owner.is_empty()
                && f.owner != ledger.address
                && !f.local_path.is_empty()
                && !f.local_path.starts_with("sender:")
        })
        .map(|f| f.encrypted_size)
        .sum()
}

fn below_held_error(held: u64, requested: u64) -> Option<String> {
    (requested < held).then(|| {
        format!(
            "Your node is keeping {:.1} GB of other people's files, so its storage cannot go below that. \
             Space frees up as those files expire or move to other nodes.",
            held as f64 / 1_000_000_000.0
        )
    })
}

#[tauri::command]
pub async fn reset_storage(_state: State<'_, AppState>) -> Result<(), EgoDesktopError> {
    if let Some(e) = below_held_error(bytes_held_for_others(&Ledger::load()), 0) {
        return Err(EgoDesktopError::InvalidInput(e));
    }

    // 1. Delete every file in storage_dir() (blocks, manifests, encrypted files)
    let dir = crate::ledger::storage_dir();
    if dir.exists() {
        fs::remove_dir_all(&dir)
            .map_err(|e| EgoDesktopError::FileSystemError(format!("Clear storage dir: {e}")))?;
        fs::create_dir_all(&dir)
            .map_err(|e| EgoDesktopError::FileSystemError(format!("Recreate storage dir: {e}")))?;
    }

    // 2. Remove the reservation lock file.
    let _ = fs::remove_file(reservation_path());

    // 3. Clear stored_files list and reset allocation in ledger
    let mut ledger = Ledger::load();
    ledger.stored_files.clear();
    ledger.storage_allocated_bytes = 0;
    ledger.storage_opted_out = true;
    ledger.storage_drive = String::new();
    ledger.save().map_err(|e| EgoDesktopError::WalletError(format!("Save: {e}")))?;

    Ok(())
}

#[cfg(test)]
mod plan_payment_tests {
    use super::paid_plan;

    const PRICE: f64 = 0.01;

    fn uegoc(usd: f64) -> u64 {
        (usd / PRICE * 1_000_000.0) as u64
    }

    #[test]
    fn a_full_payment_buys_the_named_plan() {
        assert_eq!(paid_plan("Ego Storage Pro – monthly ($1.99)", uegoc(1.99), PRICE, 0), Some((200, 30 * 86_400)));
        assert_eq!(paid_plan("Ego Storage Max – annual ($49.90)", uegoc(49.90), PRICE, 0), Some((1024, 365 * 86_400)));
        assert_eq!(paid_plan("Ego Storage Basic – monthly ($0.79)", uegoc(0.79), PRICE, 0), Some((50, 30 * 86_400)));
    }

    #[test]
    fn a_token_payment_with_a_plan_name_buys_nothing() {
        assert_eq!(paid_plan("Ego Storage Max – annual ($49.90)", 1, PRICE, 0), None);
        assert_eq!(paid_plan("Ego Storage Max – annual ($0.01)", uegoc(0.01), PRICE, 0), None);
        assert_eq!(paid_plan("Ego Storage Max – monthly ($4.99)", uegoc(1.0), PRICE, 0), None);
    }

    #[test]
    fn the_note_must_name_a_real_plan_exactly() {
        assert_eq!(paid_plan("Max storage please", uegoc(100.0), PRICE, 0), None);
        assert_eq!(paid_plan("Ego Storage Maximum – annual ($49.90)", uegoc(100.0), PRICE, 0), None);
        assert_eq!(paid_plan("Ego Storage Pro – weekly ($1.99)", uegoc(100.0), PRICE, 0), None);
        assert_eq!(paid_plan("Ego Storage Pro – monthly ($1.99)", uegoc(100.0), 0.0, 0), None);
    }

    #[test]
    fn a_price_drop_after_paying_does_not_cancel_the_plan() {
        let paid = uegoc(1.99);
        assert!(paid_plan("Ego Storage Pro – monthly ($1.99)", paid, PRICE * 0.6, 0).is_some());
        assert!(paid_plan("Ego Storage Pro – monthly ($1.99)", paid, PRICE * 0.4, 0).is_none());
    }
}

#[cfg(test)]
mod plan_egusd_tests {
    use super::plan_paid_in_egusd;

    #[test]
    fn a_plan_paid_in_full_in_egusd_counts_whatever_egoc_does() {
        assert_eq!(plan_paid_in_egusd("credits_pay:199:plan:Pro:monthly", 0), Some((200, 30 * 86_400)));
        assert_eq!(plan_paid_in_egusd("credits_pay:4990:plan:Max:annual", 0), Some((1024, 365 * 86_400)));
    }

    #[test]
    fn the_big_plans_count_only_from_their_block() {
        let at = super::BIG_PLANS_FROM_HEIGHT;
        assert_eq!(plan_paid_in_egusd("credits_pay:799:plan:Ultra:monthly", at - 1), None);
        assert_eq!(plan_paid_in_egusd("credits_pay:3999:plan:Mega:monthly", at - 1), None);
        assert_eq!(plan_paid_in_egusd("credits_pay:799:plan:Ultra:monthly", at), Some((2048, 30 * 86_400)));
        assert_eq!(plan_paid_in_egusd("credits_pay:39990:plan:Mega:annual", at), Some((10240, 365 * 86_400)));
        assert_eq!(plan_paid_in_egusd("credits_pay:3998:plan:Mega:monthly", at), None);
        assert_eq!(plan_paid_in_egusd("credits_pay:199:plan:Pro:monthly", at - 1), Some((200, 30 * 86_400)));
    }

    #[test]
    fn the_small_plans_cost_less_from_the_cut() {
        let cut = super::PLAN_PRICE_CUT_FROM_HEIGHT;
        assert_eq!(plan_paid_in_egusd("credits_pay:59:plan:Basic:monthly", cut - 1), None);
        assert_eq!(plan_paid_in_egusd("credits_pay:59:plan:Basic:monthly", cut), Some((50, 30 * 86_400)));
        assert_eq!(plan_paid_in_egusd("credits_pay:590:plan:Basic:annual", cut), Some((50, 365 * 86_400)));
        assert_eq!(plan_paid_in_egusd("credits_pay:149:plan:Pro:monthly", cut), Some((200, 30 * 86_400)));
        assert_eq!(plan_paid_in_egusd("credits_pay:148:plan:Pro:monthly", cut), None);
        assert_eq!(plan_paid_in_egusd("credits_pay:399:plan:Max:monthly", cut), Some((1024, 30 * 86_400)));
        assert_eq!(plan_paid_in_egusd("credits_pay:3990:plan:Max:annual", cut), Some((1024, 365 * 86_400)));
        assert_eq!(plan_paid_in_egusd("credits_pay:798:plan:Ultra:monthly", cut), None, "Ultra keeps its price");
        assert_eq!(plan_paid_in_egusd("credits_pay:3999:plan:Mega:monthly", cut), Some((10240, 30 * 86_400)));
        let listed: Vec<_> = super::plan_price_list(cut).into_iter().map(|p| (p.name, p.monthly_usd, p.annual_usd)).collect();
        assert_eq!(listed[..3], [("Basic", 0.59, 5.90), ("Pro", 1.49, 14.90), ("Max", 3.99, 39.90)]);
        assert_eq!(super::plan_price_list(cut - 1)[0].monthly_usd, 0.79);
    }

    #[test]
    fn an_underpaid_or_made_up_plan_does_not() {
        assert_eq!(plan_paid_in_egusd("credits_pay:198:plan:Pro:monthly", 0), None);
        assert_eq!(plan_paid_in_egusd("credits_pay:99999:plan:Huge:monthly", u64::MAX), None);
        assert_eq!(plan_paid_in_egusd("credits_pay:99999:plan:Pro:weekly", 0), None);
        assert_eq!(plan_paid_in_egusd("credits_pay:99999:storage:egocid1abc", 0), None);
        assert_eq!(plan_paid_in_egusd("credits_pay:99999:plan:Pro:monthly:extra", 0), None);
    }
}

#[cfg(test)]
mod free_share_tests {
    use super::{should_share_freely, FREE_SHARE_BYTES};

    const GB: u64 = 1_000_000_000;

    #[test]
    fn a_new_node_with_room_shares_ten_gb() {
        assert!(should_share_freely(0, false, 100 * GB));
        assert!(should_share_freely(0, false, FREE_SHARE_BYTES + 20 * GB));
    }

    #[test]
    fn it_leaves_a_nearly_full_disk_and_a_no_alone() {
        assert!(!should_share_freely(0, false, 29 * GB), "a nearly full disk is left alone");
        assert!(!should_share_freely(0, true, 500 * GB), "someone who turned sharing off stays off");
        assert!(!should_share_freely(50 * GB, false, 500 * GB), "a node that chose its own size keeps it");
    }
}

#[cfg(test)]
mod renewal_tests {
    use super::{low_balance_warning, plan_after, renewal_due, ActivePlan, PlanPayment};

    const DAY: i64 = 86_400;

    fn pay(name: &'static str, gb: u64, at: i64) -> PlanPayment {
        PlanPayment { name, billing: "monthly", gb, period_secs: 30 * DAY, paid_at: at }
    }

    #[test]
    fn renewing_early_adds_a_full_period_instead_of_losing_days() {
        let plan = plan_after(vec![pay("Pro", 200, 0), pay("Pro", 200, 29 * DAY)]).unwrap();
        assert_eq!(plan.expires_at, 60 * DAY);
    }

    #[test]
    fn renewing_late_within_grace_continues_and_after_grace_starts_fresh() {
        assert_eq!(plan_after(vec![pay("Pro", 200, 0), pay("Pro", 200, 40 * DAY)]).unwrap().expires_at, 60 * DAY);
        assert_eq!(plan_after(vec![pay("Pro", 200, 0), pay("Pro", 200, 100 * DAY)]).unwrap().expires_at, 130 * DAY);
    }

    #[test]
    fn the_latest_payment_names_the_plan() {
        let plan = plan_after(vec![pay("Basic", 50, 0), pay("Max", 1024, 10 * DAY)]).unwrap();
        assert_eq!((plan.name.as_str(), plan.gb), ("Max", 1024));
        assert_eq!(plan_after(vec![]), None);
    }

    #[test]
    fn every_plan_is_listed_with_the_exact_payment_it_needs() {
        let at = super::BIG_PLANS_FROM_HEIGHT;
        assert_eq!(super::plans_view_at(at - 1)["plans"].as_array().unwrap().len(), 6, "three plans before the big ones open");
        let v = super::plans_view_at(at);
        let plans = v["plans"].as_array().unwrap();
        assert_eq!(plans.len(), 10, "five plans, monthly and annual");
        for p in plans {
            let memo = p["memo"].as_str().unwrap();
            let (gb, period) = super::plan_paid_in_egusd(memo, at).expect("the listed memo is one the chain accepts as a plan payment");
            assert_eq!(gb, p["gb"].as_u64().unwrap());
            assert_eq!(period, p["period_days"].as_i64().unwrap() * DAY);
        }
        assert_eq!(v["pay"]["tx_type"], "credits_pay");
        assert_eq!(v["pay"]["to"], super::STORAGE_FEE_SINK);
        assert_eq!(v["free_gb"], 5);
    }

    #[test]
    fn a_short_balance_is_flagged_only_in_the_last_ten_days_with_auto_renew_on() {
        let plan = ActivePlan { name: "Pro".into(), billing: "monthly".into(), gb: 200, expires_at: 30 * DAY };
        let (_, usd, _) = super::plan_price_usd("Pro", "monthly", 0).unwrap();
        let price = crate::chain_db::usd_to_credits(usd);
        assert!(low_balance_warning(&plan, 19 * DAY, true, 0, 0).is_none(), "more than 10 days left");
        let w = low_balance_warning(&plan, 21 * DAY, true, price - 1, 0).unwrap();
        assert!(w.contains("Pro plan (monthly)") && w.contains("EGUSD"), "{w}");
        assert!(low_balance_warning(&plan, 21 * DAY, true, price, 0).is_none(), "enough to renew");
        assert!(low_balance_warning(&plan, 21 * DAY, false, 0, 0).is_none(), "auto-renew off");
        assert!(low_balance_warning(&plan, 30 * DAY, true, 0, 0).is_none(), "the plan has ended");
        let cut = super::PLAN_PRICE_CUT_FROM_HEIGHT;
        assert!(low_balance_warning(&plan, 21 * DAY, true, 149, cut).is_none(), "after the cut 1.49 EGUSD renews Pro");
        assert!(low_balance_warning(&plan, 21 * DAY, true, 149, cut - 1).is_some(), "before the cut it still costs 1.99");
    }

    #[test]
    fn renewal_is_due_from_a_day_before_the_end_until_grace_runs_out() {
        let plan = ActivePlan { name: "Pro".into(), billing: "monthly".into(), gb: 200, expires_at: 30 * DAY };
        assert!(!renewal_due(&plan, 28 * DAY));
        assert!(renewal_due(&plan, 29 * DAY));
        assert!(renewal_due(&plan, 50 * DAY));
        assert!(!renewal_due(&plan, 61 * DAY));
    }
}

#[cfg(test)]
mod held_floor_tests {
    use super::*;

    #[test]
    fn storage_can_shrink_freely_down_to_what_it_holds_for_others() {
        let gb = 1_000_000_000u64;
        assert!(below_held_error(0, 0).is_none(), "an empty node can reset");
        assert!(below_held_error(20 * gb, 25 * gb).is_none());
        assert!(below_held_error(20 * gb, 20 * gb).is_none(), "exactly what it holds is fine");
        let e = below_held_error(20 * gb, 10 * gb).unwrap();
        assert!(e.contains("20.0 GB"), "{e}");
        assert!(below_held_error(1, 0).is_some(), "a reset is refused while it holds anything");
    }

    #[test]
    fn only_other_peoples_live_files_count() {
        let mut ledger = Ledger::default();
        ledger.address = "egot1me".into();
        let file = |owner: &str, status: &str, path: &str, size: u64| crate::ledger::StoredFile {
            owner: owner.into(),
            status: status.into(),
            local_path: path.into(),
            encrypted_size: size,
            ..Default::default()
        };
        ledger.stored_files = vec![
            file("egot1other", "Active", "/s/a.blk", 7),
            file("egot1me", "Active", "/s/b.blk", 100),
            file("egot1other", "Expired", "/s/c.blk", 100),
            file("egot1other", "Active", "sender:x", 100),
            file("", "Active", "/s/d.blk", 100),
        ];
        assert_eq!(bytes_held_for_others(&ledger), 7);
    }
}
