import React, { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/tauri';

const DISMISS_KEY = 'ego.pqProtect.dismissedAt';
const REMIND_AFTER_MS = 7 * 24 * 3600 * 1000;

interface Status {
  pinned: boolean;
  pending: boolean;
  active: boolean;
  required_from: number | null;
  fee_uegoc: number;
  can_pay: boolean;
}

function snoozed(): boolean {
  try {
    const at = Number(localStorage.getItem(DISMISS_KEY) || 0);
    return Date.now() - at < REMIND_AFTER_MS;
  } catch {
    return false;
  }
}

export default function PqProtectBanner() {
  const [status, setStatus] = useState<Status | null>(null);
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState('');
  const [hidden, setHidden] = useState(snoozed());

  function load() {
    invoke<Status>('pq_protection_status').then(setStatus).catch(() => {});
  }

  useEffect(() => {
    load();
    const t = setInterval(load, 60_000);
    return () => clearInterval(t);
  }, []);

  if (!status || !status.active || status.pinned || hidden) return null;

  const fee = (status.fee_uegoc / 1_000_000).toLocaleString(undefined, { maximumFractionDigits: 6 });

  async function protect() {
    setBusy(true);
    setMsg('');
    try {
      await invoke<string>('protect_wallet_pq');
      setMsg('Sent. Your Dilithium key is pinned once the next block includes it.');
      load();
    } catch (e) {
      setMsg(String(e).replace(/^.*Error:/, '').trim());
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="bg-green-500/10 border border-green-500/30 rounded-2xl p-4 space-y-2">
      <div className="font-semibold text-sm">Protect this wallet against quantum computers</div>
      <p className="text-xs text-gray-300 leading-relaxed">
        Your address comes from an Ed25519 key, which a large quantum computer could one day break. One transaction to
        yourself pins your Dilithium (post-quantum) key on chain now, so that once the network requires it, only a
        Dilithium signature can move your coins. It costs the normal fee of {fee} EGOC and moves nothing else.
        {status.required_from != null && ` From block ${status.required_from.toLocaleString()}, pinned wallets must always sign with Dilithium.`}
      </p>
      {status.pending ? (
        <div className="text-xs text-gray-200">A transaction that pins this wallet is waiting for a block.</div>
      ) : (
        <div className="flex gap-2">
          <button
            onClick={protect}
            disabled={busy || !status.can_pay}
            className="px-3 py-1.5 rounded-lg text-xs font-semibold bg-green-600 hover:bg-green-500 disabled:opacity-50"
          >
            {busy ? 'Sending…' : status.can_pay ? 'Protect wallet' : 'Needs a balance for the fee'}
          </button>
          <button
            onClick={() => {
              try { localStorage.setItem(DISMISS_KEY, String(Date.now())); } catch { }
              setHidden(true);
            }}
            className="px-3 py-1.5 rounded-lg text-xs font-semibold bg-gray-700 hover:bg-gray-600"
          >
            Not now
          </button>
        </div>
      )}
      {msg && <div className="text-xs text-gray-200">{msg}</div>}
    </div>
  );
}
