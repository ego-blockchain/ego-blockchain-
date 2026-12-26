use crate::app::AppState;
use crate::commands::wallet::{payments_proxy_base, proxy_client, proxy_error};
use crate::drs::Ov;
use crate::error::EgoDesktopError;
use crate::game_chain;
use crate::game_wins;
use crate::ledger::{Ledger, LedgerTx};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use tauri::{Manager, State};

static WINS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn net_err(e: impl ToString) -> EgoDesktopError {
    EgoDesktopError::NetworkError(e.to_string())
}

fn my_address() -> String {
    Ledger::load().address
}

fn testnet_server() -> Result<(), EgoDesktopError> {
    if crate::net::NAME == "testnet" {
        Ok(())
    } else {
        Err(net_err("The Ego network can't be reached right now"))
    }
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
    if on_chain().await {
        return blocking(chain_day).await;
    }
    let address = tokio::task::spawn_blocking(my_address).await.unwrap_or_default();
    let lite = if full.unwrap_or(false) { "0" } else { "1" };
    testnet_server()?;
    let resp = proxy_client()
        .get(format!("{}/game/day", payments_proxy_base()))
        .query(&[("net", crate::net::NAME), ("address", address.as_str()), ("lite", lite)])
        .send()
        .await
        .map_err(net_err)?;
    read(resp).await
}

#[tauri::command]
pub async fn game_solve(day: u64, level: u32, moves: Vec<u32>, state: State<'_, AppState>) -> Result<serde_json::Value, EgoDesktopError> {
    let address = tokio::task::spawn_blocking(my_address).await.unwrap_or_default();
    if address.is_empty() {
        return Err(EgoDesktopError::WalletError("Open a wallet first".into()));
    }
    if on_chain().await {
        if moves.iter().any(|m| *m > 255) {
            return Err(wallet_err("Those moves are not on this board"));
        }
        let bytes: Vec<u8> = moves.iter().map(|m| *m as u8).collect();
        let answer = {
            let _guard = WINS.lock().await;
            let moves = STANDARD.encode(bytes);
            blocking(move || save_win(&address, day, level, moves)).await??
        };
        let sent = send_wins(&state, false).await.unwrap_or(false);
        let status = if sent { "sent" } else { "saved" };
        let mut answer = answer;
        if answer["payout"].is_object() {
            answer["payout"]["status"] = serde_json::json!(status);
        }
        return Ok(answer);
    }
    testnet_server()?;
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
    if on_chain().await {
        return blocking(|| {
            let ov = Ov::new(crate::chain_db::global_db());
            game_chain::top_info(&ov, game_chain::day_of(chrono::Utc::now().timestamp()))
        })
        .await;
    }
    testnet_server()?;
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
    if on_chain().await {
        let seed = blocking(|| {
            let ov = Ov::new(crate::chain_db::global_db());
            game_chain::seed_block(&ov, crate::chain_db::local_chain_height())
        })
        .await?
        .ok_or_else(|| wallet_err("This node has no recent block to start a climb from yet"))?;
        return Ok(serde_json::json!({
            "run": format!("chain:{}", seed.height),
            "seed": game_chain::hop_seed(crate::net::NAME, &address, &seed.hash).to_string(),
            "tick_rate": game_chain::hop::TICK_RATE,
            "points_per_metre": 1,
            "paying": true,
        }));
    }
    testnet_server()?;
    let resp = proxy_client()
        .post(format!("{}/game/hop/start", payments_proxy_base()))
        .json(&serde_json::json!({ "net": crate::net::NAME, "address": address }))
        .send()
        .await
        .map_err(net_err)?;
    read(resp).await
}

#[tauri::command]
pub async fn game_hop_finish(run: String, packed: String, state: State<'_, AppState>) -> Result<serde_json::Value, EgoDesktopError> {
    let address = tokio::task::spawn_blocking(my_address).await.unwrap_or_default();
    if address.is_empty() {
        return Err(EgoDesktopError::WalletError("Open a wallet first".into()));
    }
    if let Some(from) = run.strip_prefix("chain:").and_then(|h| h.parse::<u64>().ok()) {
        let day = game_chain::day_of(chrono::Utc::now().timestamp());
        let body = serde_json::json!({ "game": game_chain::HOP, "day": day, "from": from, "packed": packed });
        let (tx, pv) = send_claim(&state, body).await?;
        return blocking(move || {
            let ov = Ov::new(crate::chain_db::global_db());
            let seed = game_chain::seed_block(&ov, from).map(|s| game_chain::hop_seed(crate::net::NAME, &tx.from, &s.hash));
            let runs = game_chain::hop::unpack(&packed, game_chain::HOP_MAX_TICKS as usize).unwrap_or_default();
            let g = seed.map(|s| game_chain::hop::replay(s, &runs, game_chain::HOP_MAX_TICKS));
            let died = g.as_ref().and_then(|g| g.death).map(|d| match d {
                game_chain::hop::Death::Spikes => "spikes",
                game_chain::hop::Death::Bar => "bar",
                game_chain::hop::Death::Fell => "fell",
            });
            let board = game_chain::hop_top_info(&ov, &tx.from, day);
            let mut ov = ov;
            lay_saved_over(&mut ov, &tx.from);
            serde_json::json!({
                "metres": pv.checked.metres,
                "points": pv.checked.points,
                "ticks": g.as_ref().map(|g| g.ticks),
                "died": died,
                "paying": true,
                "payout": granted(&pv),
                "coins": pv.coins,
                "tx_hash": tx.hash,
                "rank": board["me"],
                "me": game_chain::me_info(&ov, &tx.from, day, chrono::Utc::now().timestamp()),
            })
        })
        .await;
    }
    testnet_server()?;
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
    if on_chain().await {
        return blocking(move || {
            let ov = Ov::new(crate::chain_db::global_db());
            game_chain::hop_top_info(&ov, &address, game_chain::day_of(chrono::Utc::now().timestamp()))
        })
        .await;
    }
    testnet_server()?;
    let resp = proxy_client()
        .get(format!("{}/game/hop/top", payments_proxy_base()))
        .query(&[("net", crate::net::NAME), ("address", address.as_str())])
        .send()
        .await
        .map_err(net_err)?;
    read(resp).await
}

fn wallet_err(e: impl ToString) -> EgoDesktopError {
    EgoDesktopError::WalletError(e.to_string())
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, EgoDesktopError> {
    tokio::task::spawn_blocking(f).await.map_err(wallet_err)
}

async fn on_chain() -> bool {
    tokio::task::spawn_blocking(|| {
        game_chain::active_at(&Ov::new(crate::chain_db::global_db()), crate::chain_db::local_chain_height().saturating_add(1))
    })
    .await
    .unwrap_or(false)
}

fn chain_day() -> serde_json::Value {
    let mut ov = Ov::new(crate::chain_db::global_db());
    let address = my_address();
    lay_saved_over(&mut ov, &address);
    game_chain::day_info(
        &ov,
        crate::net::NAME,
        &address,
        crate::chain_db::local_chain_height(),
        chrono::Utc::now().timestamp(),
        crate::chain_db::balance_of(game_chain::payer()),
    )
}

fn granted(pv: &game_chain::Preview) -> serde_json::Value {
    if pv.paid > 0 {
        serde_json::json!({ "uegoc": pv.paid, "status": "sent" })
    } else {
        serde_json::Value::Null
    }
}

async fn send_claim(state: &State<'_, AppState>, body: serde_json::Value) -> Result<(LedgerTx, game_chain::Preview), EgoDesktopError> {
    let call_args = serde_json::to_string(&body).map_err(wallet_err)?;
    let _guard = crate::ledger::TX_MUTEX.lock().await;
    let mut ledger = Ledger::load();
    if ledger.address.is_empty() {
        return Err(wallet_err("Open a wallet first"));
    }
    let kp = state.get_keypair().ok_or_else(|| wallet_err("Open a wallet first"))?;
    let mut tx = LedgerTx {
        from: ledger.address.clone(),
        to: game_chain::GAME_ADDR.to_string(),
        amount: 0,
        memo: Some(game_chain::claim_memo(&call_args)),
        timestamp: chrono::Utc::now().timestamp(),
        status: "Pending".into(),
        nonce: crate::ledger::next_nonce_for(&ledger.address, ledger.nonce),
        fee_uegoc: crate::tokenomics::fee_for_tx_with_staking("transfer", ledger.staked_amount > 0),
        chain_id: crate::net::CHAIN_ID,
        tx_type: game_chain::TX_GAME_CLAIM.to_string(),
        call_args,
        ..LedgerTx::default()
    };
    crate::ledger::seal_tx(&mut tx, &kp, true);
    crate::ledger::verify_incoming_tx(&tx).map_err(wallet_err)?;
    let probe = tx.clone();
    let pv = blocking(move || {
        let mut ov = Ov::new(crate::chain_db::global_db());
        let bal = |a: &str| crate::chain_db::balance_of(a);
        if game_chain::well_formed(&probe).map_or(false, |c| c.game == game_chain::HOP) {
            lay_saved_over(&mut ov, &probe.from);
        }
        game_chain::preview(
            &mut ov,
            crate::net::NAME,
            &probe,
            crate::chain_db::local_chain_height().saturating_add(1),
            chrono::Utc::now().timestamp(),
            &bal,
            &bal,
        )
    })
    .await?
    .map_err(wallet_err)?;
    let pushed = tx.clone();
    blocking(move || crate::mempool::get_mempool().push(pushed)).await?.map_err(wallet_err)?;
    ledger.nonce = tx.nonce;
    let _ = ledger.save();
    crate::commands::tx_pending::add(&tx);
    let gossip = tx.clone();
    tauri::async_runtime::spawn(async move {
        crate::p2p::broadcast_pending_tx(gossip).await;
    });
    Ok((tx, pv))
}

fn saved_wins(address: &str, now: i64) -> Vec<game_wins::Saved> {
    let mut wins = game_wins::load(address);
    game_wins::prune(&Ov::new(crate::chain_db::global_db()), address, &mut wins, now);
    wins
}

fn lay_saved_over(ov: &mut Ov, address: &str) {
    if address.is_empty() {
        return;
    }
    let now = chrono::Utc::now().timestamp();
    let wins = saved_wins(address, now);
    let next = crate::chain_db::local_chain_height().saturating_add(1);
    game_wins::lay_over(ov, crate::net::NAME, address, &wins, next, now, &|a: &str| crate::chain_db::balance_of(a));
}

fn save_win(address: &str, day: u64, level: u32, moves: String) -> Result<serde_json::Value, EgoDesktopError> {
    let now = chrono::Utc::now().timestamp();
    let mut wins = saved_wins(address, now);
    let mut ov = Ov::new(crate::chain_db::global_db());
    let next = crate::chain_db::local_chain_height().saturating_add(1);
    let bal = |a: &str| crate::chain_db::balance_of(a);
    game_wins::lay_over(&mut ov, crate::net::NAME, address, &wins, next, now, &bal);
    let claim = game_chain::Claim { game: game_chain::NODELINK.into(), day, level, moves: moves.clone(), ..Default::default() };
    let pv = game_chain::preview(&mut ov, crate::net::NAME, &game_wins::draft(address, &claim), next, now, &bal, &bal).map_err(wallet_err)?;
    game_wins::add(&mut wins, game_wins::Saved { day, level, moves, points: pv.checked.points, at: now, sent_at: 0 });
    game_wins::save(address, &wins).map_err(wallet_err)?;
    Ok(serde_json::json!({
        "solved": true,
        "taps": pv.checked.taps,
        "par": game_chain::nodelink::level(crate::net::NAME, day, level).par,
        "stars": pv.checked.stars,
        "points": pv.checked.points,
        "improved": pv.improved,
        "payout": granted(&pv),
        "coins": pv.coins,
        "me": game_chain::me_info(&ov, address, day, now),
    }))
}

pub async fn send_wins(state: &State<'_, AppState>, all: bool) -> Result<bool, EgoDesktopError> {
    let _guard = WINS.lock().await;
    let now = chrono::Utc::now().timestamp();
    let ready = blocking(move || {
        let address = my_address();
        if address.is_empty() {
            return None;
        }
        let wins = saved_wins(&address, now);
        let running = game_chain::hold_since(&Ov::new(crate::chain_db::global_db()), &address) > 0
            || crate::chain_db::balance_of(&address) < game_chain::MIN_BALANCE_UEGOC;
        if !all && !game_wins::due(&wins, running, now) {
            return None;
        }
        game_wins::next_claim(&wins, now).map(|c| (address, c))
    })
    .await?;
    let Some((address, claim)) = ready else { return Ok(false) };
    let body = serde_json::to_value(&claim).map_err(wallet_err)?;
    let (tx, _) = send_claim(state, body).await?;
    blocking(move || {
        if tx.from != address {
            return Ok(());
        }
        let mut wins = game_wins::load(&address);
        game_wins::mark_sent(&mut wins, &claim, now);
        game_wins::save(&address, &wins)
    })
    .await?
    .map_err(wallet_err)?;
    Ok(true)
}

#[tauri::command]
pub async fn game_send_wins(state: State<'_, AppState>) -> Result<bool, EgoDesktopError> {
    if !on_chain().await {
        return Ok(false);
    }
    send_wins(&state, true).await
}

pub async fn run_wins_loop(app: tauri::AppHandle) {
    let mut said = String::new();
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(15)).await;
        if !on_chain().await {
            continue;
        }
        match send_wins(&app.state::<AppState>(), false).await {
            Ok(_) => said.clear(),
            Err(e) if e.to_string() != said => {
                said = e.to_string();
                eprintln!("[Game] saved wins could not be sent yet: {said}");
            }
            Err(_) => {}
        }
    }
}

#[tauri::command]
pub async fn game_chain_view() -> Result<serde_json::Value, EgoDesktopError> {
    blocking(|| game_chain::view_now(&my_address())).await
}
