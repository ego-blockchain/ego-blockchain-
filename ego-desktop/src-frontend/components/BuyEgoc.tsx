import React, { useCallback, useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/tauri';
import { open } from '@tauri-apps/api/shell';

interface BuyConfig {
  sale_wallet: string;
  price_usd: number;
  tier_label: string;
  tier_left_egoc: number | null;
  launch_usd: number;
  available_egoc: number;
  min_usd: number;
  max_usd: number;
  card: boolean;
  crypto: boolean;
}

export interface BuyRecord {
  payment_id: string;
  method: string;
  address: string;
  usd: number;
  egoc_micro: number;
  created: number;
  status: string;
  claim_tx: string;
  deposit_address: string;
  deposit_extra_id: string;
  pay_coin: string;
  pay_amount: number;
}

const COINS = ['BTC', 'ETH', 'USDT', 'USDC', 'SOL', 'BNB', 'TRX', 'XRP', 'LTC', 'DOGE'];

const STATUS: Record<string, { text: string; tone: string }> = {
  pending:  { text: 'Waiting for payment', tone: 'text-yellow-300' },
  paid:     { text: 'Paid, sending your coins', tone: 'text-lime-300' },
  claiming: { text: 'Coins on the way', tone: 'text-lime-300' },
  received: { text: 'In your wallet', tone: 'text-emerald-400' },
  expired:  { text: 'Not paid', tone: 'text-gray-500' },
  failed:   { text: 'Payment failed', tone: 'text-red-400' },
  refunded: { text: 'Refunded', tone: 'text-gray-400' },
};

const egoc = (micro: number) => (micro / 1_000_000).toLocaleString('en-US', { maximumFractionDigits: 2 });
const errText = (e: unknown) => String(e).replace(/^Error: /, '').replace(/^[A-Za-z ]+error: /, '');

export default function BuyEgoc({ onClose }: { onClose: () => void }) {
  const [cfg, setCfg] = useState<BuyConfig | null>(null);
  const [cfgErr, setCfgErr] = useState('');
  const [method, setMethod] = useState<'card' | 'crypto'>('card');
  const [usd, setUsd] = useState('100');
  const [coin, setCoin] = useState('BTC');
  const [coinAmount, setCoinAmount] = useState('');
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState('');
  const [records, setRecords] = useState<BuyRecord[]>([]);
  const [watching, setWatching] = useState<BuyRecord | null>(null);

  const loadList = useCallback(() => {
    invoke<BuyRecord[]>('buy_list').then(setRecords).catch(() => {});
  }, []);

  useEffect(() => {
    invoke<BuyConfig>('buy_config').then(c => { setCfg(c); setCfgErr(''); }).catch(e => setCfgErr(errText(e)));
    loadList();
  }, [loadList]);

  useEffect(() => {
    if (!watching || watching.status === 'received') return;
    const t = setInterval(() => {
      invoke<BuyRecord>('buy_check', { paymentId: watching.payment_id })
        .then(r => { setWatching(r); loadList(); })
        .catch(() => {});
    }, 5000);
    return () => clearInterval(t);
  }, [watching, loadList]);

  const usdNum = Number(usd);
  const estimate = cfg && usdNum > 0 ? usdNum / cfg.price_usd : 0;
  const usdOk = cfg ? usdNum >= cfg.min_usd && usdNum <= cfg.max_usd : false;

  async function payCard() {
    setBusy(true);
    setErr('');
    try {
      const rec = await invoke<BuyRecord>('buy_card', { usd: usdNum });
      setWatching(rec);
      loadList();
      await open(rec.deposit_address);
    } catch (e) {
      setErr(errText(e));
    } finally {
      setBusy(false);
    }
  }

  async function payCrypto() {
    setBusy(true);
    setErr('');
    try {
      const rec = await invoke<BuyRecord>('buy_crypto', { coin: coin.toLowerCase(), amount: Number(coinAmount) });
      setWatching(rec);
      loadList();
    } catch (e) {
      setErr(errText(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 p-4" onClick={onClose}>
      <div className="w-full max-w-md rounded-2xl border border-white/10 bg-[#0d120e] p-6 text-white shadow-2xl max-h-[90vh] overflow-y-auto" onClick={e => e.stopPropagation()}>
        <div className="mb-4 flex items-center justify-between">
          <h2 className="text-lg font-bold">Buy EGOC</h2>
          <button onClick={onClose} className="text-gray-400 hover:text-white text-xl leading-none">×</button>
        </div>

        {cfgErr && <p className="rounded-lg bg-red-500/10 border border-red-500/30 p-3 text-sm text-red-300">{cfgErr}</p>}

        {cfg && !watching && (
          <>
            <div className="mb-4 rounded-xl bg-white/5 p-3 text-sm">
              <div className="flex justify-between"><span className="text-gray-400">Price now</span><span className="font-semibold">${cfg.price_usd} per EGOC</span></div>
              <div className="flex justify-between"><span className="text-gray-400">Round</span><span>{cfg.tier_label}{cfg.tier_left_egoc !== null ? `, ${cfg.tier_left_egoc.toLocaleString('en-US')} EGOC left` : ''}</span></div>
              <div className="flex justify-between"><span className="text-gray-400">For sale right now</span><span>{cfg.available_egoc.toLocaleString('en-US')} EGOC</span></div>
            </div>

            <div className="mb-4 grid grid-cols-2 gap-2">
              <button onClick={() => setMethod('card')} className={`rounded-lg py-2 text-sm font-semibold ${method === 'card' ? 'bg-lime-400 text-black' : 'bg-white/5 text-gray-300'}`}>Card</button>
              <button onClick={() => setMethod('crypto')} disabled={!cfg.crypto} className={`rounded-lg py-2 text-sm font-semibold ${method === 'crypto' ? 'bg-lime-400 text-black' : 'bg-white/5 text-gray-300'} disabled:opacity-40`}>Crypto</button>
            </div>

            {method === 'card' ? (
              <>
                <label className="mb-1 block text-xs text-gray-400">Amount in US dollars</label>
                <input value={usd} onChange={e => setUsd(e.target.value.replace(/[^0-9.]/g, ''))} className="mb-2 w-full rounded-lg bg-white/5 px-3 py-2 text-lg outline-none focus:ring-1 focus:ring-lime-400" />
                <p className="mb-4 text-sm text-gray-300">You get about <span className="font-semibold text-lime-300">{estimate.toLocaleString('en-US', { maximumFractionDigits: 0 })} EGOC</span></p>
                <button onClick={payCard} disabled={busy || !usdOk} className="w-full rounded-xl bg-lime-400 py-3 font-bold text-black disabled:opacity-40">
                  {busy ? 'Opening checkout…' : 'Pay with card'}
                </button>
                <p className="mt-2 text-xs text-gray-500">Min ${cfg.min_usd}, max ${cfg.max_usd.toLocaleString('en-US')}. The checkout opens in your browser.</p>
              </>
            ) : (
              <>
                <div className="mb-2 grid grid-cols-3 gap-2">
                  <select value={coin} onChange={e => setCoin(e.target.value)} className="rounded-lg bg-white/5 px-2 py-2">
                    {COINS.map(c => <option key={c} value={c} className="bg-black">{c}</option>)}
                  </select>
                  <input value={coinAmount} onChange={e => setCoinAmount(e.target.value.replace(/[^0-9.]/g, ''))} placeholder={`Amount of ${coin}`} className="col-span-2 rounded-lg bg-white/5 px-3 py-2 outline-none focus:ring-1 focus:ring-lime-400" />
                </div>
                <button onClick={payCrypto} disabled={busy || !(Number(coinAmount) > 0)} className="mt-2 w-full rounded-xl bg-lime-400 py-3 font-bold text-black disabled:opacity-40">
                  {busy ? 'Getting an address…' : 'Get deposit address'}
                </button>
                <p className="mt-2 text-xs text-gray-500">Your coins are swapped to dollars, then your EGOC are sent at today's price.</p>
              </>
            )}
            {err && <p className="mt-3 text-sm text-red-300">{err}</p>}
          </>
        )}

        {watching && (
          <div className="rounded-xl bg-white/5 p-4 text-sm">
            <p className="mb-2 text-base font-semibold">{egoc(watching.egoc_micro)} EGOC</p>
            {watching.method === 'crypto' && watching.status === 'pending' && (
              <div className="mb-3">
                <p className="text-gray-400">Send exactly {watching.pay_amount} {watching.pay_coin} to:</p>
                <p className="mt-1 break-all rounded bg-black/40 p-2 font-mono text-xs">{watching.deposit_address}</p>
                {watching.deposit_extra_id && <p className="mt-1 text-xs text-yellow-300">Memo / tag: {watching.deposit_extra_id}</p>}
              </div>
            )}
            {watching.method === 'card' && watching.status === 'pending' && (
              <button onClick={() => open(watching.deposit_address)} className="mb-3 text-lime-300 underline">Open the checkout again</button>
            )}
            <p className={STATUS[watching.status]?.tone ?? 'text-gray-300'}>{STATUS[watching.status]?.text ?? watching.status}</p>
            <p className="mt-2 text-xs text-gray-500">You can close this window. Ego Desktop keeps checking and sends the coins to your wallet as soon as the payment is confirmed.</p>
            <button onClick={() => setWatching(null)} className="mt-3 text-xs text-gray-400 underline">Buy more</button>
          </div>
        )}

        {records.length > 0 && (
          <div className="mt-5">
            <p className="mb-2 text-xs uppercase tracking-wide text-gray-500">Your purchases</p>
            <div className="space-y-1">
              {records.slice(0, 8).map(r => (
                <button key={r.payment_id} onClick={() => setWatching(r)} className="flex w-full justify-between rounded-lg bg-white/5 px-3 py-2 text-left text-sm hover:bg-white/10">
                  <span>{egoc(r.egoc_micro)} EGOC</span>
                  <span className={STATUS[r.status]?.tone ?? 'text-gray-400'}>{STATUS[r.status]?.text ?? r.status}</span>
                </button>
              ))}
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
