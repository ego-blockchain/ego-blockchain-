import React, { useEffect, useRef, useState } from 'react';
import ReactDOM from 'react-dom/client';
import { invoke } from '@tauri-apps/api/tauri';
import './index.css';

type Info = {
  kind: 'send' | 'consent';
  site: string;
  address: string;
  contract?: string;
  own?: boolean;
  function?: string;
  args?: string;
  fee?: number;
  balance?: number;
};

const egoc = (u: number) => (u / 1_000_000).toLocaleString(undefined, { maximumFractionDigits: 6 });
const short = (s: string, head = 10, tail = 6) => (s.length > head + tail + 1 ? `${s.slice(0, head)}…${s.slice(-tail)}` : s);

function SiteTile({ site }: { site: string }) {
  const letter = (site.replace(/\.eo$/, '')[0] || 'e').toUpperCase();
  return (
    <div className="flex h-12 w-12 shrink-0 items-center justify-center rounded-2xl bg-gradient-to-br from-emerald-300 to-teal-600 text-xl font-bold text-gray-950 shadow-lg shadow-emerald-500/20">
      {letter}
    </div>
  );
}

function Row({ label, title, children }: { label: string; title?: string; children: React.ReactNode }) {
  return (
    <div className="flex items-center justify-between gap-4 py-2.5 text-sm" title={title}>
      <span className="shrink-0 text-gray-400">{label}</span>
      <span className="flex min-w-0 items-center justify-end gap-2 text-gray-100">{children}</span>
    </div>
  );
}

function Point({ good, children }: { good?: boolean; children: React.ReactNode }) {
  return (
    <li className="flex items-start gap-2.5">
      {good ? (
        <svg
          viewBox="0 0 20 20"
          className="mt-0.5 h-4 w-4 shrink-0 text-emerald-400"
          fill="none"
          stroke="currentColor"
          strokeWidth="2.2"
          strokeLinecap="round"
          strokeLinejoin="round"
        >
          <path d="M4.5 10.5l3.5 3.5 7.5-8" />
        </svg>
      ) : (
        <svg viewBox="0 0 20 20" className="mt-0.5 h-4 w-4 shrink-0 text-gray-500" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round">
          <circle cx="10" cy="10" r="7" />
          <path d="M10 9v4.5M10 6.5v.01" />
        </svg>
      )}
      <span className="text-gray-300">{children}</span>
    </li>
  );
}

function Label({ children }: { children: React.ReactNode }) {
  return <div className="text-[11px] font-semibold uppercase tracking-wider text-gray-500">{children}</div>;
}

function SendBody({ info }: { info: Info }) {
  const fee = info.fee ?? 0;
  const balance = info.balance ?? 0;
  return (
    <>
      <div className="rounded-2xl border border-white/10 bg-white/[.03] p-4">
        <Label>Function</Label>
        <div className="mt-1 break-all font-mono text-lg text-emerald-300">{info.function}()</div>
        <div className="mt-3">
          <Label>Arguments</Label>
        </div>
        <div className="mt-1 max-h-24 select-text overflow-auto break-all rounded-lg bg-black/30 px-3 py-2 font-mono text-xs leading-relaxed text-gray-200">
          {info.args || 'none'}
        </div>
      </div>

      <div className="mt-3 divide-y divide-white/5 rounded-2xl border border-white/10 px-4">
        <Row label="Contract" title={info.contract}>
          <span className="truncate font-mono">{short(info.contract ?? '')}</span>
          {info.own ? (
            <span className="shrink-0 rounded-full bg-emerald-500/15 px-2 py-0.5 text-[11px] font-medium text-emerald-300">this site's</span>
          ) : (
            <span className="shrink-0 rounded-full bg-amber-500/15 px-2 py-0.5 text-[11px] font-medium text-amber-300">other</span>
          )}
        </Row>
        <Row label="Fee">
          <span className="font-semibold">{egoc(fee)} EGOC</span>
        </Row>
        <Row label="From" title={info.address}>
          <span className="truncate font-mono">{short(info.address, 9, 6)}</span>
        </Row>
        <Row label="Balance">
          <span className={balance < fee ? 'text-red-300' : ''}>{egoc(balance)} EGOC</span>
        </Row>
      </div>

      {!info.own && (
        <div className="mt-3 rounded-xl border border-amber-500/30 bg-amber-500/10 px-3 py-2.5 text-xs leading-relaxed text-amber-200">
          This isn't the contract {info.site} names as its own. Only approve if you trust the site.
        </div>
      )}
      {balance < fee && (
        <div className="mt-3 rounded-xl border border-red-500/30 bg-red-500/10 px-3 py-2.5 text-xs leading-relaxed text-red-200">
          Your balance may be too low for the fee.
        </div>
      )}
      <p className="mt-4 text-xs leading-relaxed text-gray-500">Every Ego node runs this call and the result is public. A sent transaction can't be undone.</p>
    </>
  );
}

function ConsentBody({ info }: { info: Info }) {
  return (
    <>
      <div className="rounded-2xl border border-white/10 bg-white/[.03] p-4">
        <Label>Your Ego address</Label>
        <div className="mt-1 select-text break-all font-mono text-sm leading-relaxed text-gray-100">{info.address}</div>
      </div>
      <div className="mt-4">
        <Label>{info.site} will be able to</Label>
      </div>
      <ul className="mt-2.5 space-y-2.5 text-sm">
        <Point good>Save data in Ego storage under your address</Point>
        <Point good>Add, change or delete its own records</Point>
        <Point>Other visitors can see records that aren't private</Point>
        <Point>Contract transactions still ask you every time</Point>
      </ul>
    </>
  );
}

function Page({ children }: { children: React.ReactNode }) {
  return <div className="fixed inset-0 overflow-hidden bg-[#0b1120] text-gray-100 antialiased">{children}</div>;
}

function Approve() {
  const [info, setInfo] = useState<Info | null>(null);
  const [error, setError] = useState('');
  const [armed, setArmed] = useState(false);
  const [busy, setBusy] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  const answered = useRef(false);

  const answer = (ok: boolean) => {
    if (answered.current) return;
    answered.current = true;
    setBusy(true);
    invoke('ego_browser_answer', { ok }).catch(() => undefined);
  };

  useEffect(() => {
    invoke<Info>('ego_browser_prompt')
      .then(setInfo)
      .catch((e) => setError(String(e)));
  }, []);

  useEffect(() => {
    if (!info && !error) return;
    const frame = requestAnimationFrame(() => {
      const height = Math.ceil(box.current?.getBoundingClientRect().height ?? 0);
      invoke('ego_browser_prompt_ready', { height }).catch(() => undefined);
    });
    return () => cancelAnimationFrame(frame);
  }, [info, error]);

  useEffect(() => {
    let timer = window.setTimeout(() => setArmed(true), 700);
    const rearm = () => {
      setArmed(false);
      window.clearTimeout(timer);
      timer = window.setTimeout(() => setArmed(true), 500);
    };
    const key = (e: KeyboardEvent) => {
      if (e.key === 'Escape') answer(false);
    };
    window.addEventListener('focus', rearm);
    window.addEventListener('keydown', key);
    return () => {
      window.clearTimeout(timer);
      window.removeEventListener('focus', rearm);
      window.removeEventListener('keydown', key);
    };
  }, []);

  if (error) {
    return (
      <Page>
        <div ref={box} className="p-6">
          <p className="text-sm text-gray-300">{error}</p>
          <button
            onClick={() => answer(false)}
            className="mt-5 w-full rounded-xl border border-white/10 bg-white/5 py-3 text-sm font-semibold text-gray-200 hover:bg-white/10"
          >
            Close
          </button>
        </div>
      </Page>
    );
  }
  if (!info) return null;

  const send = info.kind === 'send';
  return (
    <Page>
      <div ref={box} className="select-none p-6">
        <div className="flex items-center gap-3">
          <SiteTile site={info.site} />
          <div className="min-w-0">
            <div className="truncate text-base font-semibold text-white">{info.site}</div>
            <div className="text-sm text-gray-400">{send ? 'wants to send a contract transaction' : 'wants to use your Ego address'}</div>
          </div>
        </div>

        <div className="mt-5">{send ? <SendBody info={info} /> : <ConsentBody info={info} />}</div>

        <div className="mt-5 grid grid-cols-2 gap-3">
          <button
            onClick={() => answer(false)}
            disabled={busy}
            className="rounded-xl border border-white/10 bg-white/5 py-3 text-sm font-semibold text-gray-200 transition-colors hover:bg-white/10 disabled:opacity-50"
          >
            {send ? 'Reject' : "Don't allow"}
          </button>
          <button
            onClick={() => answer(true)}
            disabled={!armed || busy}
            className="rounded-xl bg-emerald-500 py-3 text-sm font-semibold text-gray-950 shadow-lg shadow-emerald-500/20 transition-colors hover:bg-emerald-400 disabled:cursor-not-allowed disabled:opacity-50"
          >
            {busy ? 'One moment…' : send ? `Approve · ${egoc(info.fee ?? 0)} EGOC` : 'Allow'}
          </button>
        </div>
      </div>
    </Page>
  );
}

ReactDOM.createRoot(document.getElementById('root') as HTMLElement).render(
  <React.StrictMode>
    <Approve />
  </React.StrictMode>,
);
