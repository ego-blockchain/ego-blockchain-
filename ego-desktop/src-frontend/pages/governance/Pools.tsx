import React, { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/tauri';

interface PoolView { name: string; address: string; balance: number; waiting: number; granted: number; grantable_now: number; }
interface Pause { since: number; until: number; }
interface PauseView { feature: string; pause: Pause; on: boolean; }
interface GrantView {
  id: string; pool: string; to: string; amount: number; purpose: string; by: string;
  created_at: number; due_at: number; height: number; status: string;
  settled_height: number; cancelled_by: string; dao_vote: string | null;
}
interface Rekey { new_key: string; due_at: number; height: number; }
interface PoolsStatus {
  active: boolean; me: string; pool_key: string; backup_key: string;
  is_pool_key: boolean; is_backup_key: boolean; rekey: Rekey | null; now: number;
  wait_secs: number; monthly_cap: number; cap_left: number; foundation_released: number;
  max_pause_secs: number; warrant_to: string;
  pools: PoolView[]; pauses: PauseView[]; grants: GrantView[];
}

const EGOC = 1_000_000;
const DAY = 86_400;
const egoc = (u: number) => (u / EGOC).toLocaleString(undefined, { maximumFractionDigits: 6 });
const when = (ts: number) => new Date(ts * 1000).toLocaleString();
const short = (a: string) => (a.length > 22 ? `${a.slice(0, 12)}…${a.slice(-6)}` : a);
const clean = (e: any) => String(e?.message ?? e).replace(/^.*Error:/, '').trim();

const input = 'w-full bg-gray-900 border border-gray-700 rounded-lg px-3 py-2 text-sm text-white';
const btn = 'px-3 py-1.5 rounded-lg text-xs font-semibold transition disabled:opacity-40';

const POOL_TEXT: Record<string, string> = {
  ecosystem: 'Ecosystem: marketing, partners, liquidity, grants',
  foundation: 'Foundation: released daily over 4 years',
  warrant: 'Investor warrant: pays one investor address',
};

const STATUS_TEXT: Record<string, string> = {
  waiting: 'Waiting in public',
  paid: 'Paid',
  cancelled: 'Cancelled',
  unpaid: 'Not paid',
};

function GrantForm({ status, onDone }: { status: PoolsStatus; onDone: () => void }) {
  const [pool, setPool] = useState('ecosystem');
  const [to, setTo] = useState('');
  const [amount, setAmount] = useState('');
  const [purpose, setPurpose] = useState('');
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState('');
  const room = status.pools.find(p => p.name === pool)?.grantable_now ?? 0;

  async function send() {
    setBusy(true); setMsg('');
    try {
      const id = await invoke<string>('pool_grant', { pool, to, amount: Math.round(parseFloat(amount || '0') * EGOC), purpose });
      setMsg(`Grant ${id} sent. It pays after ${status.wait_secs / DAY} days unless it is cancelled.`);
      setTo(''); setAmount(''); setPurpose('');
      onDone();
    } catch (e) { setMsg(clean(e)); }
    finally { setBusy(false); }
  }

  return (
    <div className="space-y-2 text-sm">
      <div className="grid grid-cols-2 gap-2">
        <label className="block space-y-1"><div className="text-xs text-gray-400">From pool</div>
          <select className={input} value={pool} onChange={e => setPool(e.target.value)}>
            {status.pools.map(p => <option key={p.name} value={p.name}>{p.name}</option>)}
          </select>
        </label>
        <label className="block space-y-1"><div className="text-xs text-gray-400">Amount (EGOC), up to {egoc(room)} now</div>
          <input className={input} value={amount} onChange={e => setAmount(e.target.value)} inputMode="decimal" />
        </label>
      </div>
      <label className="block space-y-1"><div className="text-xs text-gray-400">Recipient address or contract</div>
        <input className={input} value={to} onChange={e => setTo(e.target.value)} placeholder="ego1…" />
      </label>
      <label className="block space-y-1"><div className="text-xs text-gray-400">What it is for (public)</div>
        <input className={input} value={purpose} onChange={e => setPurpose(e.target.value)} maxLength={500} />
      </label>
      <button className={`${btn} bg-lime-500 text-black`} disabled={busy || !to || !amount || !purpose.trim()} onClick={send}>
        {busy ? 'Sending…' : 'Send grant'}
      </button>
      {msg && <div className="text-xs text-gray-300">{msg}</div>}
    </div>
  );
}

function PauseControls({ status, onDone }: { status: PoolsStatus; onDone: () => void }) {
  const [days, setDays] = useState('1');
  const [msg, setMsg] = useState('');
  async function act(feature: string, secs: number) {
    setMsg('');
    try { await invoke('pool_pause', { feature, secs }); setMsg('Sent. It takes effect in the next block.'); onDone(); }
    catch (e) { setMsg(clean(e)); }
  }
  return (
    <div className="space-y-2 text-sm">
      <div className="flex items-center gap-2 text-xs text-gray-400">
        Pause for
        <input className={`${input} w-20`} value={days} onChange={e => setDays(e.target.value)} inputMode="decimal" />
        days (at most {status.max_pause_secs / DAY})
      </div>
      {status.pauses.map(p => (
        <div key={p.feature} className="flex items-center justify-between bg-gray-900/60 rounded-lg px-3 py-2">
          <div>
            <div className="text-white capitalize">{p.feature}</div>
            <div className="text-[11px] text-gray-500">{p.on ? `Paused until ${when(p.pause.until)}` : 'Running'}</div>
          </div>
          {p.on
            ? <button className={`${btn} bg-gray-700 text-white`} onClick={() => act(p.feature, 0)}>Lift pause</button>
            : <button className={`${btn} bg-red-500/80 text-white`} onClick={() => act(p.feature, Math.round(parseFloat(days || '0') * DAY))}>Pause</button>}
        </div>
      ))}
      {msg && <div className="text-xs text-gray-300">{msg}</div>}
    </div>
  );
}

function RekeyForm({ status, onDone }: { status: PoolsStatus; onDone: () => void }) {
  const [key, setKey] = useState('');
  const [msg, setMsg] = useState('');
  async function send(newKey: string) {
    setMsg('');
    try { await invoke('pool_rekey', { newKey }); setMsg('Sent.'); setKey(''); onDone(); }
    catch (e) { setMsg(clean(e)); }
  }
  return (
    <div className="space-y-2 text-sm">
      <label className="block space-y-1"><div className="text-xs text-gray-400">New pool key address</div>
        <input className={input} value={key} onChange={e => setKey(e.target.value)} placeholder="ego1…" />
      </label>
      <div className="flex gap-2">
        <button className={`${btn} bg-lime-500 text-black`} disabled={!key} onClick={() => send(key)}>Replace the pool key</button>
        {status.rekey && <button className={`${btn} bg-gray-700 text-white`} onClick={() => send('')}>Stop the waiting change</button>}
      </div>
      {msg && <div className="text-xs text-gray-300">{msg}</div>}
    </div>
  );
}

export default function Pools() {
  const [status, setStatus] = useState<PoolsStatus | null>(null);
  const [error, setError] = useState('');
  const [msg, setMsg] = useState('');

  const load = () => invoke<PoolsStatus>('get_pools').then(s => { setStatus(s); setError(''); }).catch(e => setError(clean(e)));
  useEffect(() => { load(); const t = setInterval(load, 15_000); return () => clearInterval(t); }, []);

  async function cancel(id: string) {
    setMsg('');
    try { await invoke('pool_cancel', { id }); setMsg(`Cancel for ${id} sent.`); load(); }
    catch (e) { setMsg(clean(e)); }
  }

  async function askDao(g: GrantView) {
    setMsg('');
    try {
      await invoke('create_dao_proposal', {
        title: `Cancel grant ${g.id}`,
        description: `${egoc(g.amount)} EGOC from the ${g.pool} pool to ${g.to}: ${g.purpose}`,
        proposalType: 'pool_cancel',
        options: ['Yes', 'No'],
        durationDays: 5,
        target: g.id,
      });
      setMsg('DAO vote opened. The grant waits until the vote ends.');
      load();
    } catch (e) { setMsg(clean(e)); }
  }

  if (error) return <div className="text-sm text-red-400">{error}</div>;
  if (!status) return <div className="text-sm text-gray-500">Loading pools…</div>;
  if (!status.active) {
    return (
      <div className="text-sm text-gray-400 max-w-xl space-y-2">
        <div className="text-white font-semibold">Pools</div>
        <p>The Foundation and Ecosystem pools are run by public rules on mainnet. On testnet they are not used.</p>
      </div>
    );
  }

  const canCancel = status.is_pool_key || status.is_backup_key;

  return (
    <div className="space-y-6 max-w-4xl">
      <div className="space-y-1">
        <div className="text-white font-semibold">Pools</div>
        <p className="text-xs text-gray-400">
          No one owns these coins. One pool key can send grants, but every grant waits {status.wait_secs / DAY} days in public
          and can be cancelled by the pool key, the backup key or a DAO vote. Ecosystem grants are capped at {egoc(status.monthly_cap)} EGOC
          per 30 days. Foundation coins can only be granted once released.
        </p>
        <div className="text-[11px] text-gray-500">Pool key {short(status.pool_key)} · backup key {short(status.backup_key)}</div>
        {status.rekey && (
          <div className="text-[11px] text-amber-300">Pool key changes to {short(status.rekey.new_key)} at {when(status.rekey.due_at)}</div>
        )}
      </div>

      <div className="grid grid-cols-3 gap-3">
        {status.pools.map(p => (
          <div key={p.name} className="bg-gray-900/60 border border-gray-800 rounded-xl p-4 space-y-1">
            <div className="text-xs text-gray-400">{POOL_TEXT[p.name] ?? p.name}</div>
            <div className="text-lg text-white font-semibold">{egoc(p.balance)} EGOC</div>
            <div className="text-[11px] text-gray-500">Waiting {egoc(p.waiting)} · granted {egoc(p.granted)}</div>
            <div className="text-[11px] text-gray-500">Can grant now {egoc(p.grantable_now)}</div>
            {p.name === 'foundation' && <div className="text-[11px] text-gray-500">Released so far {egoc(status.foundation_released)}</div>}
            {p.name === 'ecosystem' && <div className="text-[11px] text-gray-500">Left this 30 days {egoc(status.cap_left)}</div>}
            {p.name === 'warrant' && status.warrant_to && <div className="text-[11px] text-gray-500">Pays only {short(status.warrant_to)}</div>}
            <div className="text-[10px] text-gray-600 break-all">{p.address}</div>
          </div>
        ))}
      </div>

      {status.is_pool_key && (
        <div className="bg-gray-900/40 border border-gray-800 rounded-xl p-4 space-y-3">
          <div className="text-sm text-white font-semibold">New grant</div>
          <GrantForm status={status} onDone={load} />
        </div>
      )}

      {canCancel && (
        <div className="bg-gray-900/40 border border-gray-800 rounded-xl p-4 space-y-3">
          <div className="text-sm text-white font-semibold">Emergency pause</div>
          <PauseControls status={status} onDone={load} />
        </div>
      )}

      {status.is_backup_key && (
        <div className="bg-gray-900/40 border border-gray-800 rounded-xl p-4 space-y-3">
          <div className="text-sm text-white font-semibold">Replace the pool key</div>
          <p className="text-xs text-gray-400">The new key takes over after {status.wait_secs / DAY} days. Only this backup key can start or stop the change.</p>
          <RekeyForm status={status} onDone={load} />
        </div>
      )}

      <div className="space-y-2">
        <div className="text-sm text-white font-semibold">Grants</div>
        {msg && <div className="text-xs text-gray-300">{msg}</div>}
        {status.grants.length === 0 && <div className="text-xs text-gray-500">No grants yet.</div>}
        {status.grants.map(g => (
          <div key={g.id} className="bg-gray-900/60 border border-gray-800 rounded-xl p-3 space-y-1 text-sm">
            <div className="flex items-center justify-between">
              <div className="text-white">{egoc(g.amount)} EGOC <span className="text-gray-500">from {g.pool} to</span> {short(g.to)}</div>
              <div className="text-xs text-gray-400">{STATUS_TEXT[g.status] ?? g.status}</div>
            </div>
            <div className="text-xs text-gray-300">{g.purpose}</div>
            <div className="text-[11px] text-gray-500">
              {g.id} · made {when(g.created_at)}
              {g.status === 'waiting' && ` · pays from ${when(g.due_at)}`}
              {g.dao_vote && ` · held for DAO vote ${g.dao_vote}`}
              {g.cancelled_by && ` · cancelled by ${g.cancelled_by === 'dao' ? 'DAO vote' : short(g.cancelled_by)}`}
            </div>
            {g.status === 'waiting' && (
              <div className="flex gap-2 pt-1">
                {canCancel && <button className={`${btn} bg-red-500/80 text-white`} onClick={() => cancel(g.id)}>Cancel</button>}
                {!g.dao_vote && <button className={`${btn} bg-gray-700 text-white`} onClick={() => askDao(g)}>Ask the DAO to cancel</button>}
              </div>
            )}
          </div>
        ))}
      </div>
    </div>
  );
}
