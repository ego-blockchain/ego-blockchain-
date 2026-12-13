use crate::app::AppState;
use crate::error::EgoDesktopError;
use crate::ledger::{Ledger, LedgerTx};
use serde::Serialize;
use tauri::State;

pub const PIN_MEMO: &str = "Post-quantum key pin";

#[derive(Debug, Serialize)]
pub struct PqProtection {
    pub pinned: bool,
    pub pending: bool,
    pub active: bool,
    pub required_from: Option<u64>,
    pub fee_uegoc: u64,
    pub can_pay: bool,
}

fn pinned(addr: &str) -> bool {
    crate::pq_chain::pinned(&crate::drs::Ov::new(crate::chain_db::global_db()), addr).is_some()
}

fn pending(addr: &str) -> bool {
    crate::mempool::get_mempool()
        .peek_all()
        .into_iter()
        .any(|t| t.from == addr && !t.dilithium_signature.is_empty())
}

fn fee(ledger: &Ledger) -> u64 {
    crate::tokenomics::fee_for_tx_with_staking("transfer", ledger.staked_amount > 0)
}

#[tauri::command]
pub async fn pq_protection_status() -> Result<PqProtection, EgoDesktopError> {
    tokio::task::spawn_blocking(|| {
        let ledger = Ledger::load();
        let from = ledger.address.clone();
        let fee = fee(&ledger);
        let next = crate::chain_db::latest_block_info().0.saturating_add(1);
        PqProtection {
            pinned: !from.is_empty() && pinned(&from),
            pending: !from.is_empty() && pending(&from),
            active: crate::pq_chain::pin_active(next),
            required_from: crate::pq_chain::REQUIRE_PINNED_FROM,
            fee_uegoc: fee,
            can_pay: crate::chain_db::balance_of(&from) >= fee,
        }
    })
    .await
    .map_err(|e| EgoDesktopError::WalletError(e.to_string()))
}

#[tauri::command]
pub async fn protect_wallet_pq(state: State<'_, AppState>) -> Result<String, EgoDesktopError> {
    let _guard = crate::ledger::TX_MUTEX.lock().await;
    let mut ledger = Ledger::load();
    let from = ledger.address.clone();
    if from.is_empty() {
        return Err(EgoDesktopError::WalletError("Wallet not initialized".into()));
    }
    let Some(kp) = state.get_keypair() else {
        return Err(EgoDesktopError::WalletError("Wallet not initialized".into()));
    };
    let next = crate::chain_db::latest_block_info().0.saturating_add(1);
    if !crate::pq_chain::pin_active(next) {
        return Err(EgoDesktopError::InvalidInput("Pinning is not switched on for this network yet.".into()));
    }
    if pinned(&from) {
        return Err(EgoDesktopError::InvalidInput("This wallet's Dilithium key is already pinned on chain.".into()));
    }
    if pending(&from) {
        return Err(EgoDesktopError::InvalidInput("A transaction that pins this wallet is already waiting for a block.".into()));
    }
    let fee = fee(&ledger);
    let pending_out: u64 = crate::mempool::get_mempool()
        .peek_all()
        .into_iter()
        .filter(|t| t.from == from)
        .map(|t| t.amount.saturating_add(t.fee_uegoc))
        .sum();
    if crate::chain_db::balance_of(&from).saturating_sub(pending_out) < fee {
        return Err(EgoDesktopError::InvalidInput(format!(
            "Pinning costs the normal fee of {fee} uEGOC, and this wallet can't cover it yet."
        )));
    }
    let nonce = crate::ledger::next_nonce_for(&from, ledger.nonce);
    const CHAIN_ID: u8 = crate::net::CHAIN_ID;
    let summary = crate::ledger::tx_human_summary(&from, &from, 0, PIN_MEMO, CHAIN_ID, nonce, fee);
    let mut tx = LedgerTx {
        from: from.clone(),
        to: from.clone(),
        amount: 0,
        memo: Some(PIN_MEMO.into()),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn pin_tx(kp: &ego_core::KeyPair, with_dilithium: bool) -> LedgerTx {
        let from = ego_core::EgoAddress::from_public_key_bytes(kp.ed25519_public_key().as_bytes(), 1, ego_core::AddressType::EOA)
            .to_bech32("egot")
            .unwrap();
        let mut tx = LedgerTx {
            from: from.clone(),
            to: from,
            amount: 0,
            memo: Some(PIN_MEMO.into()),
            nonce: 1,
            fee_uegoc: 1_000,
            chain_id: 1,
            ..LedgerTx::default()
        };
        crate::ledger::seal_tx(&mut tx, kp, with_dilithium);
        tx
    }

    #[test]
    fn the_protect_transaction_pins_the_wallets_own_key() {
        let kp = ego_core::KeyPair::from_bytes(&[31u8; 32]).unwrap();
        let tx = pin_tx(&kp, true);
        let want = *blake3::hash(&kp.dilithium_public_key().key_data).as_bytes();
        assert_eq!(crate::pq_chain::check(None, &tx, 10), Ok(Some(want)));
        assert_eq!(crate::pq_chain::check(Some(want), &tx, 10), Ok(None));
        assert!(crate::ledger::verify_confirmed_tx_sig(&tx).is_ok());
    }

    #[test]
    fn after_the_switch_a_pinned_wallet_cannot_send_without_dilithium() {
        let kp = ego_core::KeyPair::from_bytes(&[32u8; 32]).unwrap();
        let pin = Some(*blake3::hash(&kp.dilithium_public_key().key_data).as_bytes());
        let plain = pin_tx(&kp, false);
        assert!(crate::pq_chain::check(pin, &plain, crate::pq_chain::REQUIRE_PINNED_FROM.unwrap() - 1).is_ok());
        assert!(crate::pq_chain::check(pin, &plain, crate::pq_chain::REQUIRE_PINNED_FROM.unwrap()).is_err());
    }
}
