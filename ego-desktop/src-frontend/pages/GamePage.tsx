import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/tauri';
import { useWallet } from '../App';
import Board from './game/Board';
import Earnings from './game/Earnings';
import { sound } from './game/sound';
import { LEVEL_RULES, levelsFor } from './game/levels';
import { isMainnet } from '../lib/network';
import {
  DayInfo, Level, Me, Payout, SolveResult, Top,
  turned, litFrom, isSolved, starsFor, starLimits, pointsFor, degree, egoc, shortAddr, earnedOf,
} from './game/nodelink';

const INTRO_KEY = 'nodelink-intro-v2';
const PENDING_KEY = 'nodelink-pending';

interface Progress {
  turns: number[];
  moves: number[];
}

interface Pending {
  net: string;
  day: number;
  level: number;
  moves: number[];
  address?: string;
}

interface Result {
  level: number;
  stars: number;
  points: number;
  improved: boolean;
  practice: boolean;
  me: Me | null;
  coins?: number | null;
  saved?: boolean;
  note?: string | null;
  error?: string;
}

const STYLES = `
.nl-root { --lime:#b6f36a; --mint:#5eead4; --ink:#070b09; }
.nl-panel { background: linear-gradient(180deg, #0d1411 0%, #080c0a 100%); border: 1px solid #1c2a23; border-radius: 20px; }
.nl-glass { background: rgba(14,22,18,.72); border: 1px solid #1f2e27; border-radius: 16px; }
.nl-board-wrap { position: relative; border-radius: 18px; padding: 8px; background:
  radial-gradient(ellipse at 50% 40%, rgba(182,243,106,.08), transparent 60%),
  radial-gradient(circle at 1px 1px, rgba(255,255,255,.05) 1px, transparent 1.5px) 0 0/22px 22px,
  #070b09; border: 1px solid #1d2b24; box-shadow: 0 30px 80px -30px rgba(0,0,0,.8), inset 0 0 60px rgba(0,0,0,.6); }
.nl-board-wrap.nl-done { box-shadow: 0 0 0 1px rgba(182,243,106,.45), 0 0 60px -10px rgba(182,243,106,.45), inset 0 0 60px rgba(0,0,0,.6); }
.nl-cell { cursor: default; }
.nl-cell.nl-live { cursor: pointer; }
.nl-tile { fill: #0e1512; stroke: #1a2621; stroke-width: 1.5; transition: fill .25s, stroke .25s; }
.nl-tile-on { fill: #111d16; stroke: #26401f; }
.nl-cell.nl-live:hover .nl-tile { fill: #16211c; stroke: #3b5a33; }
.nl-cell.nl-live:active .nl-tile { fill: #1b2a22; }
.nl-flow { animation: nl-flow 0.9s linear infinite; }
@keyframes nl-flow { to { stroke-dashoffset: -36; } }
.nl-pulse { transform-box: fill-box; transform-origin: center; animation: nl-pulse 2.2s ease-out infinite; }
@keyframes nl-pulse { 0% { transform: scale(.82); opacity: .7; } 100% { transform: scale(1.25); opacity: 0; } }
.nl-blink { animation: nl-blink 1.4s steps(2, start) infinite; }
@keyframes nl-blink { to { opacity: .15; } }
.nl-scan { animation: nl-scan 2.4s ease-in-out infinite; }
@keyframes nl-scan { 0%,100% { transform: translateY(0); opacity: .0; } 50% { transform: translateY(17px); opacity: .35; } }
.nl-wave { animation: nl-wave .7s ease-out both; }
@keyframes nl-wave { 0% { filter: brightness(1); } 35% { filter: brightness(2.4) saturate(1.4); } 100% { filter: brightness(1); } }
.nl-pop { animation: nl-pop .45s cubic-bezier(.3,1.6,.5,1) both; }
@keyframes nl-pop { 0% { transform: scale(.2) rotate(-25deg); opacity: 0; } 100% { transform: scale(1) rotate(0); opacity: 1; } }
.nl-rise { animation: nl-rise .5s ease-out both; }
@keyframes nl-rise { 0% { transform: translateY(14px); opacity: 0; } 100% { transform: translateY(0); opacity: 1; } }
.nl-fade { animation: nl-fade .25s ease-out both; }
@keyframes nl-fade { from { opacity: 0; } to { opacity: 1; } }
.nl-flame { display:inline-block; animation: nl-flame 1.1s ease-in-out infinite alternate; transform-origin: 50% 90%; }
@keyframes nl-flame { from { transform: scale(1) rotate(-4deg); } to { transform: scale(1.12) rotate(4deg); } }
.nl-node { transition: transform .2s, box-shadow .2s; }
.nl-node:hover:not(:disabled) { transform: translateY(-2px); }
.nl-btn { background: linear-gradient(180deg,#c7f784,#9ad94f); color:#0a1206; font-weight:700; border-radius: 14px; box-shadow: 0 8px 24px -8px rgba(182,243,106,.6); transition: transform .15s, filter .15s; }
.nl-btn:hover { filter: brightness(1.06); transform: translateY(-1px); }
.nl-btn:active { transform: translateY(1px); }
.nl-ghost { border:1px solid #2a3b33; color:#cfe9d8; border-radius: 14px; transition: background .15s; }
.nl-ghost:hover { background: #132019; }
.nl-coin { background: linear-gradient(180deg, rgba(182,243,106,.22), rgba(94,234,212,.12)); border: 1px solid rgba(182,243,106,.55); box-shadow: 0 0 28px -6px rgba(182,243,106,.6); }
.nl-bar { height: 6px; border-radius: 999px; background: #17231d; overflow: hidden; }
.nl-bar > div { height: 100%; border-radius: 999px; background: linear-gradient(90deg,#5eead4,#b6f36a); transition: width .4s ease; }
.nl-confetti { position:absolute; width:8px; height:12px; border-radius:2px; animation: nl-confetti 1.6s ease-out forwards; }
@keyframes nl-confetti { 0% { transform: translate(0,0) rotate(0); opacity:1; } 100% { transform: translate(var(--dx), var(--dy)) rotate(var(--r)); opacity:0; } }
`;

function progressKey(net: string, day: number, level: number) {
  return `nodelink2:${net}:${day}:${level}`;
}

function practiceKey(net: string, day: number) {
  return `nodelink-practice2:${net}:${day}`;
}

function reachedLevel(d: DayInfo, won = -1): number {
  const key = `nodelink2-reached:${d.net}:${d.me?.address || d.address || ''}`;
  const saved = localStorage.getItem(key);
  let best = Math.max(Number(saved) || 0, won + 1, d.me?.reached || 0);
  if (saved === null) {
    for (let day = d.day - 30; day <= d.day; day++) {
      try {
        for (const id of Object.keys(JSON.parse(localStorage.getItem(practiceKey(d.net, day)) || '{}'))) best = Math.max(best, Number(id) + 1 || 0);
      } catch { }
    }
  }
  for (const id of Object.keys(d.me?.levels || {})) best = Math.max(best, Number(id) + 1 || 0);
  for (const p of d.me?.history || []) if (p.game !== 'hop' && Number.isInteger(p.level)) best = Math.max(best, Number(p.level) + 1);
  best = Math.min(best, 4999);
  localStorage.setItem(key, String(best));
  return best;
}

function startingDay(address: string): DayInfo {
  const net = isMainnet() ? 'mainnet' : 'testnet';
  const day = Math.floor(Date.now() / 86_400_000);
  const d: DayInfo = {
    net, address, day, open: true, opens_at: 0, ends_at: (day + 1) * 86_400, game_wallet: '', pot_uegoc: 0,
    cap_uegoc: 50_000_000, points_per_egoc: 100, min_balance_uegoc: 100_000_000, players: 0, total_points: 0,
    level_rules: LEVEL_RULES, levels: [], me: null,
  };
  return { ...d, levels: levelsFor(net, day, reachedLevel(d) + 5) };
}

function loadProgress(net: string, day: number, level: Level): Progress {
  try {
    const p = JSON.parse(localStorage.getItem(progressKey(net, day, level.id)) || 'null');
    if (p && Array.isArray(p.turns) && p.turns.length === level.tiles.length && Array.isArray(p.moves)) return p;
  } catch { }
  return { turns: new Array(level.tiles.length).fill(0), moves: [] };
}

function saveProgress(net: string, day: number, level: number, p: Progress) {
  localStorage.setItem(progressKey(net, day, level), JSON.stringify(p));
}

function pendingList(): Pending[] {
  try {
    return JSON.parse(localStorage.getItem(PENDING_KEY) || '[]');
  } catch {
    return [];
  }
}

function setPending(list: Pending[]) {
  localStorage.setItem(PENDING_KEY, JSON.stringify(list.slice(-200)));
}

function sameWin(a: Pending, b: Pending): boolean {
  return a.net === b.net && a.day === b.day && a.level === b.level && a.address === b.address;
}

function addPending(p: Pending) {
  setPending(pendingList().filter(x => !sameWin(x, p)).concat(p));
}

function dropPending(p: Pending) {
  setPending(pendingList().filter(x => !(sameWin(x, p) && x.moves.join() === p.moves.join())));
}

const OFFLINE = /network|timed out|connect|error sending/i;
const BUSY = /too fast|decoding|EOF|expected value/i;
const REFUSED = /day is over|do not connect|no such level|not a wallet address|enough solves|not open on this network|not on this board/i;

function clock(secs: number): string {
  const s = Math.max(0, Math.floor(secs));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  return `${String(h).padStart(2, '0')}:${String(m).padStart(2, '0')}:${String(s % 60).padStart(2, '0')}`;
}

function dayLabel(day: number): string {
  return new Date(day * 86_400_000).toLocaleDateString(undefined, { month: 'short', day: 'numeric', timeZone: 'UTC' });
}

function Stars({ n, size = 14, animate = false }: { n: number; size?: number; animate?: boolean }) {
  return (
    <span className="inline-flex gap-0.5">
      {[0, 1, 2].map(i => (
        <svg key={i} width={size} height={size} viewBox="0 0 24 24" className={animate && i < n ? 'nl-pop' : undefined} style={animate ? { animationDelay: `${250 + i * 220}ms` } : undefined}>
          <path d="M12 2.5l2.9 6.1 6.6.8-4.9 4.6 1.3 6.6L12 17.3l-5.9 3.3 1.3-6.6L2.5 9.4l6.6-.8z" fill={i < n ? '#f5d76e' : '#24312b'} stroke={i < n ? '#f9e7a6' : '#2f3e37'} strokeWidth={1} />
        </svg>
      ))}
    </span>
  );
}

function Confetti() {
  const bits = useMemo(() => Array.from({ length: 36 }, (_, i) => ({
    left: 50 + (Math.random() - 0.5) * 20,
    dx: `${(Math.random() - 0.5) * 520}px`,
    dy: `${-120 - Math.random() * 260}px`,
    r: `${(Math.random() - 0.5) * 900}deg`,
    color: ['#b6f36a', '#5eead4', '#f5d76e', '#e6fffb'][i % 4],
    delay: Math.random() * 120,
  })), []);
  return (
    <div className="pointer-events-none absolute inset-0 overflow-hidden">
      {bits.map((b, i) => (
        <span key={i} className="nl-confetti" style={{ left: `${b.left}%`, top: '55%', background: b.color, animationDelay: `${b.delay}ms`, ['--dx' as any]: b.dx, ['--dy' as any]: b.dy, ['--r' as any]: b.r }} />
      ))}
    </div>
  );
}

function CountUp({ to }: { to: number }) {
  const [v, setV] = useState(0);
  useEffect(() => {
    const start = performance.now();
    let raf = 0;
    const step = (t: number) => {
      const k = Math.min(1, Math.max(0, (t - start) / 900));
      setV(Math.round(to * (1 - Math.pow(1 - k, 3))));
      if (k < 1) raf = requestAnimationFrame(step);
    };
    raf = requestAnimationFrame(step);
    return () => cancelAnimationFrame(raf);
  }, [to]);
  return <>{v.toLocaleString('en-US')}</>;
}

function Intro({ onClose, info }: { onClose: () => void; info: DayInfo }) {
  const rate = info.points_per_egoc ?? 100;
  const steps = [
    { t: 'Tap a tile to turn it', d: 'Every tap turns a tile a quarter to the right.' },
    { t: 'Light up every computer', d: 'Connect all computers to the glowing core. No loose cables.' },
    { t: 'Fewer taps, more stars', d: 'Stars and bigger boards give more points. Every win pays EGOC to your wallet in seconds.' },
  ];
  const coins = info.levels.map(l => (pointsFor(l, 3, 0) * 1_000_000) / rate);
  const low = coins.length ? Math.min(...coins) : 0;
  const high = coins.length ? Math.max(...coins) : 0;
  return (
    <div className="nl-fade fixed inset-0 z-50 flex items-center justify-center bg-black/70 backdrop-blur-sm p-6">
      <div className="nl-panel max-w-md w-full p-7 nl-rise">
        <div className="text-xs tracking-[.25em] text-lime-300/80 font-semibold">HOW TO PLAY</div>
        <h2 className="text-2xl font-bold text-white mt-1">Node Link</h2>
        <div className="mt-5 space-y-4">
          {steps.map((s, i) => (
            <div key={i} className="flex gap-3 nl-rise" style={{ animationDelay: `${120 + i * 110}ms` }}>
              <div className="h-8 w-8 shrink-0 rounded-xl flex items-center justify-center font-bold text-[#0a1206]" style={{ background: 'linear-gradient(180deg,#c7f784,#9ad94f)' }}>{i + 1}</div>
              <div>
                <div className="text-white font-semibold">{s.t}</div>
                <div className="text-sm text-[#9fb8ab]">{s.d}</div>
              </div>
            </div>
          ))}
        </div>
        <div className="mt-5 nl-rise" style={{ animationDelay: '460ms' }}>
          <Earnings
            off={info.open ? null : `Coins are not open on ${info.net} yet. You can play the levels for practice.`}
            items={[
              { big: `${egoc(low, 1)}–${egoc(high, 1)}`, small: 'EGOC per level with 3 stars' },
              { big: `${egoc(info.cap_uegoc, 0)} EGOC`, small: 'most a wallet can win a day, both games' },
              { big: '+50%', small: 'after 5 days in a row (+10% a day)' },
            ]}
            foot={`${rate} points = 1 EGOC, sent seconds after each win. Levels never run out. Your wallet needs at least ${egoc(info.min_balance_uegoc, 0)} EGOC. ${info.pot_uegoc ? `${egoc(info.pot_uegoc, 0)} EGOC a day for all players, first come first served.` : `Paid from the game pool, up to ${egoc(info.ceiling_uegoc ?? 0, 0)} EGOC a day for all players.`}`}
          />
        </div>
        <button className="nl-btn w-full mt-6 py-3" onClick={onClose}>Let's play</button>
      </div>
    </div>
  );
}

function ResultCard({ r, level, last, onNext, onRetry, onClose, sending }: {
  r: Result; level: Level; last: boolean; onNext: () => void; onRetry: () => void; onClose: () => void; sending: boolean;
}) {
  useEffect(() => {
    for (let i = 0; i < r.stars; i++) setTimeout(() => sound.star(i), 250 + i * 220);
  }, [r.stars]);
  const earned = earnedOf(r.me);
  return (
    <div className="nl-fade absolute inset-0 z-20 flex items-center justify-center rounded-[24px] bg-black/55 backdrop-blur-[3px] p-3">
      <Confetti />
      <div className="nl-panel relative w-[min(100%,380px)] max-h-full overflow-hidden px-6 py-5 text-center nl-rise">
        <div className="text-xs tracking-[.25em] text-lime-300/80 font-semibold">LEVEL {level.id + 1} CONNECTED</div>
        <div className="mt-2 flex justify-center"><Stars n={r.stars} size={38} animate /></div>
        {sending ? (
          <div className="mt-5 text-[#9fb8ab]">Saving your points…</div>
        ) : r.error ? (
          <div className="mt-5 text-amber-300 text-sm">{r.error}</div>
        ) : (
          <>
            <div className="mt-3 text-5xl font-black text-white tabular-nums">+<CountUp to={r.points} /></div>
            <div className="text-[#9fb8ab] text-sm mt-1">
              {r.practice ? 'practice points' : r.improved ? 'points · new best' : 'points · your best on this level is higher'}
            </div>
            {!!r.coins && (
              <div className="nl-coin nl-pop mt-4 mx-auto inline-flex items-center gap-2 rounded-full px-4 py-2" style={{ animationDelay: '700ms' }}>
                <span className="h-6 w-6 rounded-full flex items-center justify-center text-xs font-black text-[#0a1206]" style={{ background: 'linear-gradient(180deg,#f9e7a6,#f5d76e)' }}>E</span>
                <span className="font-bold text-lime-200 tabular-nums">+{egoc(r.coins)} EGOC {r.saved ? 'won' : 'to your wallet'}</span>
              </div>
            )}
            {!!r.coins && r.saved && <div className="mt-3 text-xs text-[#9fb8ab]">Sent together with your next wins, or a minute after your last one.</div>}
            {r.note && <div className="mt-3 text-xs text-amber-200/90">{r.note}</div>}
            {r.me && (
              <div className="mt-4 grid grid-cols-2 gap-2 text-left">
                <div className="nl-glass p-3">
                  <div className="text-[11px] text-[#7d968a]">Won today</div>
                  <div className="text-lime-300 font-bold tabular-nums">{egoc(earned)} EGOC</div>
                </div>
                <div className="nl-glass p-3">
                  <div className="text-[11px] text-[#7d968a]">Your rank</div>
                  <div className="text-white font-bold tabular-nums">{r.me.rank ? `#${r.me.rank}` : '-'} <span className="text-xs font-normal text-[#7d968a]">{r.me.points.toLocaleString('en-US')} pts</span></div>
                </div>
              </div>
            )}
          </>
        )}
        <div className="mt-5 flex gap-2">
          {r.stars < 3 && <button className="nl-ghost flex-1 py-3 text-sm" onClick={onRetry}>Try for ★★★</button>}
          {last ? (
            <button className="nl-btn flex-1 py-3" onClick={onClose}>Done for today</button>
          ) : (
            <button className="nl-btn flex-1 py-3" onClick={onNext}>Next level →</button>
          )}
        </div>
      </div>
    </div>
  );
}

function Stat({ label, children, onClick, hint }: { label: string; children: React.ReactNode; onClick?: () => void; hint?: string }) {
  const body = (
    <>
      <div className="text-[9px] tracking-[.16em] font-semibold text-[#7d968a] leading-tight flex items-center gap-1">
        {label}
        {onClick && <span className="text-lime-300/80">▾</span>}
      </div>
      <div className="text-sm font-bold text-white tabular-nums leading-tight mt-0.5 whitespace-nowrap">{children}</div>
    </>
  );
  if (!onClick) return <div className="nl-glass px-3 py-1.5 min-w-[80px]">{body}</div>;
  return (
    <button
      onClick={onClick}
      title={hint}
      className="nl-glass px-3 py-1.5 min-w-[80px] text-left transition hover:border-lime-300/50 hover:bg-[#132019] focus:outline-none focus:ring-1 focus:ring-lime-300/50"
    >
      {body}
    </button>
  );
}

function TopTen({ info, top, onClose }: { info: DayInfo; top: Top | null; onClose: () => void }) {
  const me = info.me;
  const list = (top?.top || []).slice(0, 10);
  const inList = !!me && list.some(p => p.address === me.address);
  return (
    <div className="nl-fade fixed inset-0 z-40 flex items-center justify-center bg-black/70 backdrop-blur-sm p-6" onClick={onClose}>
      <div className="nl-panel relative w-full max-w-sm p-5 nl-rise" onClick={e => e.stopPropagation()}>
        <button className="absolute top-3 right-3 h-7 w-7 rounded-full bg-[#132019] border border-[#2a3b33] text-[#cfe9d8] text-xs" onClick={onClose}>✕</button>
        <div className="text-[11px] tracking-[.2em] text-lime-300/80 font-semibold">TOP 10 TODAY</div>
        <div className="text-xs text-[#7d968a] mt-0.5">{info.players} players · {dayLabel(info.day)} · new day at 00:00 UTC</div>
        <div className="mt-4 space-y-1.5">
          {list.map((p, i) => {
            const mine = !!me && p.address === me.address;
            return (
              <div key={p.address} className="flex items-center gap-3 rounded-xl px-3 py-2" style={{ background: mine ? 'rgba(182,243,106,.12)' : i < 3 ? 'rgba(245,215,110,.05)' : 'rgba(255,255,255,.02)', border: mine ? '1px solid rgba(182,243,106,.4)' : '1px solid #1c2a23' }}>
                <div className="w-7 text-center text-lg shrink-0">{['🥇', '🥈', '🥉'][i] || <span className="text-sm font-bold text-[#5f786c]">{i + 1}</span>}</div>
                <div className="flex-1 min-w-0">
                  <div className="flex items-center gap-1.5">
                    <span className="font-mono text-sm text-[#e6f4ec] truncate" title={p.address}>{shortAddr(p.address)}</span>
                    {mine && <span className="text-[10px] font-bold text-lime-300">YOU</span>}
                  </div>
                  {!!p.uegoc && <div className="text-[11px] text-lime-300/90 tabular-nums">won {egoc(p.uegoc)} EGOC</div>}
                </div>
                <div className="text-right shrink-0">
                  <div className="text-base font-black tabular-nums text-white leading-tight">{p.points.toLocaleString('en-US')}</div>
                  <div className="text-[10px] text-[#5f786c]">points</div>
                </div>
              </div>
            );
          })}
          {!list.length && <div className="text-sm text-[#5f786c] py-6 text-center">No one has played today yet. Be the first.</div>}
          {me?.rank && !inList && (
            <>
              <div className="text-center text-[#3b4d44] leading-none">⋮</div>
              <div className="flex items-center gap-3 rounded-xl px-3 py-2" style={{ background: 'rgba(182,243,106,.12)', border: '1px solid rgba(182,243,106,.4)' }}>
                <div className="w-7 text-center text-sm font-bold text-[#9fb8ab] shrink-0">#{me.rank}</div>
                <div className="flex-1 min-w-0 flex items-center gap-1.5">
                  <span className="font-mono text-sm text-[#e6f4ec] truncate">{shortAddr(me.address)}</span>
                  <span className="text-[10px] font-bold text-lime-300">YOU</span>
                </div>
                <div className="text-base font-black tabular-nums text-white">{me.points.toLocaleString('en-US')}</div>
              </div>
            </>
          )}
        </div>
      </div>
    </div>
  );
}

function payoutLabel(h: Payout, info: DayInfo) {
  switch (h.status) {
    case 'paid':
      return <span className="text-lime-300 font-semibold">+{egoc(h.uegoc)} EGOC</span>;
    case 'sent':
    case 'todo':
    case 'queued':
      return <span className="text-[#5eead4]">Sending {egoc(h.uegoc)}…</span>;
    case 'low_balance':
      return <span className="text-amber-300 text-xs">Under {egoc(info.min_balance_uegoc, 0)} EGOC</span>;
    case 'holding':
      return <span className="text-amber-300 text-xs">Waits for the 24 hours</span>;
    case 'unfunded':
      return <span className="text-amber-300 text-xs">Game wallet empty</span>;
    default:
      return <span className="text-[#5f786c] text-xs">Share too small</span>;
  }
}

function SidePanel({ info, top }: { info: DayInfo; top: Top | null }) {
  const me = info.me;
  const pot = info.pot_uegoc;
  const left = info.left_uegoc ?? pot;
  const earned = earnedOf(me);
  const rate = info.points_per_egoc ?? 100;
  const list = top?.top || [];
  const inList = !!me && list.some(p => p.address === me.address);
  return (
    <>
      <div className="nl-panel p-4 shrink-0">
        {pot ? (
          <>
            <div className="text-[11px] tracking-[.2em] text-[#7d968a] font-semibold">COINS LEFT TODAY</div>
            <div className="mt-1 flex items-baseline gap-2">
              <span className="text-2xl font-black text-white tabular-nums">{egoc(left)}</span>
              <span className="text-sm font-bold text-lime-300">of {egoc(pot, 0)} EGOC</span>
            </div>
            <div className="nl-bar mt-2"><div style={{ width: `${Math.min(100, (left / pot) * 100)}%` }} /></div>
            <div className="text-[11px] text-[#7d968a] mt-2 leading-snug">
              {rate} points = 1 EGOC, sent after every win · max {egoc(info.cap_uegoc, 0)} EGOC per wallet a day · new coins at 00:00 UTC
            </div>
          </>
        ) : (
          <>
            <div className="text-[11px] tracking-[.2em] text-[#7d968a] font-semibold">PAID TODAY</div>
            <div className="mt-1 flex items-baseline gap-2">
              <span className="text-2xl font-black text-white tabular-nums">{egoc(info.paid_uegoc ?? 0)}</span>
              <span className="text-sm font-bold text-lime-300">{info.ceiling_uegoc ? `of ${egoc(info.ceiling_uegoc, 0)} EGOC for all players` : 'EGOC to all players'}</span>
            </div>
            <div className="text-[11px] text-[#7d968a] mt-2 leading-snug">
              {rate} points = 1 EGOC, {info.mode === 'chain' ? 'sent a few wins at a time' : 'sent after every win'} · max {egoc(info.cap_uegoc, 0)} EGOC per wallet a day · paid from the game pool set aside from the Ecosystem
            </div>
          </>
        )}
        {me && (
          <>
            <div className="text-[11px] text-[#9fb8ab] mt-2">You earned {egoc(earned)} of {egoc(info.cap_uegoc, 0)} EGOC today</div>
            <div className="nl-bar mt-1"><div style={{ width: `${info.cap_uegoc ? Math.min(100, (earned / info.cap_uegoc) * 100) : 0}%` }} /></div>
          </>
        )}
      </div>

      <div className="nl-panel p-4 flex-1 min-h-[140px] flex flex-col">
        <div className="flex items-center justify-between shrink-0">
          <div className="text-[11px] tracking-[.2em] text-[#7d968a] font-semibold">HIGH SCORES TODAY</div>
          <div className="text-[11px] text-[#5f786c]">{info.players} players · {dayLabel(info.day)}</div>
        </div>
        <div className="mt-2 flex-1 min-h-0 overflow-y-auto space-y-1 pr-1">
          {list.map((p, i) => {
            const mine = !!me && p.address === me.address;
            return (
              <div key={p.address} className="flex items-center gap-2.5 rounded-xl px-2 py-1.5" style={{ background: mine ? 'rgba(182,243,106,.1)' : 'transparent', border: mine ? '1px solid rgba(182,243,106,.35)' : '1px solid transparent' }}>
                <div className="w-6 text-center text-sm shrink-0">{['🥇', '🥈', '🥉'][i] || <span className="text-xs text-[#5f786c]">{i + 1}</span>}</div>
                <div className="flex-1 min-w-0 flex items-center gap-1.5">
                  <span className="font-mono text-xs text-[#cfe9d8] truncate" title={p.address}>{shortAddr(p.address)}</span>
                  {mine && <span className="text-[10px] font-bold text-lime-300">YOU</span>}
                </div>
                <div className="text-right shrink-0">
                  <div className="text-sm font-bold tabular-nums text-white leading-tight">{p.points.toLocaleString('en-US')}</div>
                  {!!p.uegoc && <div className="text-[10px] tabular-nums text-lime-300/90 leading-tight">+{egoc(p.uegoc)} EGOC</div>}
                </div>
              </div>
            );
          })}
          {!list.length && <div className="text-sm text-[#5f786c]">No one has played today yet. Be the first.</div>}
        </div>
        {me?.rank && !inList && (
          <div className="mt-2 shrink-0 flex items-center gap-2.5 rounded-xl px-2 py-1.5" style={{ background: 'rgba(182,243,106,.1)', border: '1px solid rgba(182,243,106,.35)' }}>
            <div className="w-6 text-center text-xs font-bold text-[#7d968a]">#{me.rank}</div>
            <div className="flex-1 min-w-0 font-mono text-xs text-lime-300 truncate">You · {shortAddr(me.address)}</div>
            <div className="text-sm font-bold tabular-nums text-white">{me.points.toLocaleString('en-US')}</div>
          </div>
        )}
      </div>

      <div className="nl-panel p-4 flex-1 min-h-[120px] flex flex-col">
        <div className="text-[11px] tracking-[.2em] text-[#7d968a] font-semibold shrink-0">YOUR COINS</div>
        <div className="mt-2 flex-1 min-h-0 overflow-y-auto space-y-1.5 pr-1">
          {(me?.history || []).map((h, i) => (
            <div key={`${h.day}-${h.level ?? 'd'}-${i}`} className="flex items-center justify-between gap-2 text-sm">
              <div className="text-[#9fb8ab] whitespace-nowrap">
                {h.game === 'hop' ? 'Block Hop' : h.level != null ? `Level ${h.level + 1}` : dayLabel(h.day)}
                {h.level != null && h.day !== info.day && <span className="text-[10px] text-[#5f786c]"> · {dayLabel(h.day)}</span>}
              </div>
              <div className="text-[#7d968a] tabular-nums text-xs">{h.points.toLocaleString('en-US')} pts</div>
              <div className="tabular-nums text-right">{payoutLabel(h, info)}</div>
            </div>
          ))}
          {!me?.history?.length && <div className="text-sm text-[#5f786c]">{info.mode === 'chain' ? 'Win levels and their coins are sent together to your wallet.' : 'Win a level and its coins reach your wallet in seconds.'}</div>}
        </div>
      </div>
    </>
  );
}

function useBox() {
  const [el, setEl] = useState<HTMLDivElement | null>(null);
  const [size, setSize] = useState({ w: 0, h: 0 });
  useEffect(() => {
    if (!el) return;
    const ro = new ResizeObserver(([e]) => setSize({ w: e.contentRect.width, h: e.contentRect.height }));
    ro.observe(el);
    return () => ro.disconnect();
  }, [el]);
  return [setEl, size] as const;
}

const GamePage: React.FC = () => {
  const { reload, wallet } = useWallet();
  const [info, setInfo] = useState<DayInfo | null>(null);
  const [error, setError] = useState('');
  const [top, setTop] = useState<Top | null>(null);
  const [idx, setIdx] = useState(0);
  const [prog, setProg] = useState<Progress | null>(null);
  const [result, setResult] = useState<Result | null>(null);
  const [sending, setSending] = useState(false);
  const [wave, setWave] = useState(0);
  const [now, setNow] = useState(Date.now() / 1000);
  const [intro, setIntro] = useState(() => localStorage.getItem(INTRO_KEY) !== '1');
  const [muted, setMuted] = useState(sound.muted());
  const [side, setSide] = useState(false);
  const [rankOpen, setRankOpen] = useState(false);
  const [practiceDone, setPracticeDone] = useState<Record<number, number>>({});
  const [boxRef, box] = useBox();
  const onlineRef = useRef(0);
  const attempt = useRef(0);
  const [reached, setReached] = useState(0);
  const reloading = useRef(false);
  const touched = useRef(false);
  const inFlight = useRef<Pending | null>(null);
  const timers = useRef<number[]>([]);
  const chips = useRef<Record<number, HTMLButtonElement | null>>({});

  const load = useCallback(async () => {
    try {
      const got = await invoke<DayInfo>('game_day');
      const d = Array.isArray(got.levels)
        ? got
        : got.level_rules === LEVEL_RULES
          ? { ...got, levels: levelsFor(got.net, got.day, Math.max(got.level_count ?? 10, reachedLevel(got) + 5)) }
          : await invoke<DayInfo>('game_day', { full: true });
      setReached(reachedLevel(d));
      setInfo(d);
      setError('');
      return d;
    } catch (e: any) {
      setError(String(e?.message || e || 'The game cannot be reached'));
      return null;
    }
  }, []);

  const loadTop = useCallback(async () => {
    try {
      setTop(await invoke<Top>('game_top'));
    } catch { }
  }, []);

  const flushPending = useCallback(async () => {
    const who = wallet?.address || '';
    for (const p of pendingList()) {
      if (inFlight.current && sameWin(p, inFlight.current)) continue;
      if (who && p.address && p.address !== who) continue;
      try {
        await invoke<SolveResult>('game_solve', { day: p.day, level: p.level, moves: p.moves });
      } catch (e: any) {
        const msg = String(e?.message || e);
        if (!REFUSED.test(msg)) return;
      }
      dropPending(p);
    }
  }, [wallet?.address]);

  useEffect(() => {
    const show = (d: DayInfo) => {
      if (!touched.current) setIdx(Math.max(0, Math.min(reachedLevel(d), d.levels.length - 1)));
      try {
        setPracticeDone(JSON.parse(localStorage.getItem(practiceKey(d.net, d.day)) || '{}'));
      } catch { }
    };
    (async () => {
      const first = startingDay(wallet?.address || '');
      setReached(reachedLevel(first));
      setInfo(first);
      show(first);
      await flushPending();
      const d = await load();
      if (d) show(d);
      loadTop();
    })();
    const t = setInterval(() => setNow(Date.now() / 1000), 1000);
    const tt = setInterval(() => { load(); loadTop(); flushPending(); }, 60_000);
    return () => {
      invoke('game_send_wins').catch(() => {});
      clearInterval(t);
      clearInterval(tt);
      timers.current.forEach(x => clearTimeout(x));
    };
  }, [load, loadTop, flushPending]);

  useEffect(() => {
    if (info && now >= info.ends_at + 2 && !reloading.current) {
      reloading.current = true;
      leaveResult();
      load().then(d => {
        if (d && d.day !== info.day) setIdx(Math.max(0, Math.min(reachedLevel(d), d.levels.length - 1)));
        setTimeout(() => { reloading.current = false; }, 30_000);
      });
    }
  }, [now, info, load]);

  const level = info?.levels[idx];

  useEffect(() => {
    chips.current[idx]?.scrollIntoView({ block: 'nearest', inline: 'center', behavior: 'smooth' });
  }, [idx, info?.levels.length]);

  useEffect(() => {
    if (!info || !level) return;
    const p = loadProgress(info.net, info.day, level);
    setProg(p);
    setWave(0);
    const masks = level.tiles.map((m, i) => turned(m, p.turns[i]));
    onlineRef.current = litFrom(masks, level.w, level.h, level.hub).filter((d, i) => d >= 0 && degree(level.tiles[i]) === 1).length;
  }, [info?.day, info?.net, idx]);

  const masks = useMemo(() => (level && prog ? level.tiles.map((m, i) => turned(m, prog.turns[i])) : []), [level, prog]);
  const dist = useMemo(() => (level && prog ? litFrom(masks, level.w, level.h, level.hub) : []), [masks, level, prog]);
  const solved = useMemo(() => (level && prog ? isSolved(masks, level.w, level.h, level.hub) : false), [masks, level, prog]);
  const leaves = useMemo(() => (level ? level.tiles.map((m, i) => (degree(m) === 1 && i !== level.hub ? i : -1)).filter(i => i >= 0) : []), [level]);
  const online = leaves.filter(i => dist[i] >= 0).length;

  const scores = info?.me?.levels || {};
  const doneStars = (i: number) => Math.max(scores[String(i)]?.stars || 0, practiceDone[i] || 0);
  const unlocked = (i: number) => i <= reached || doneStars(i - 1) > 0;
  const firstChip = Math.max(0, Math.min(idx, reached - 20));

  function leaveResult() {
    attempt.current += 1;
    setSending(false);
    setResult(null);
  }

  function later(fn: () => void, ms: number) {
    timers.current.push(window.setTimeout(fn, ms));
  }

  async function finish(l: Level, moves: number[], mine: number) {
    if (!info) return;
    const flying = inFlight.current;
    const show = (r: Result) => { if (attempt.current === mine) setResult(r); };
    const stars = starsFor(moves.length, l.par);
    const next = { ...practiceDone, [l.id]: Math.max(practiceDone[l.id] || 0, stars) };
    setPracticeDone(next);
    localStorage.setItem(practiceKey(info.net, info.day), JSON.stringify(next));
    const far = reachedLevel(info, l.id);
    setReached(far);
    setInfo(prev => (prev && prev.level_rules === LEVEL_RULES && prev.levels.length < far + 5
      ? { ...prev, levels: levelsFor(prev.net, prev.day, far + 5) }
      : prev));
    if (!info.open) {
      const pts = pointsFor(l, stars, 0);
      show({ level: l.id, stars, points: pts, improved: true, practice: true, me: null });
      return;
    }
    show({ level: l.id, stars, points: 0, improved: false, practice: false, me: null });
    if (attempt.current === mine) setSending(true);
    const win: Pending = { net: info.net, day: info.day, level: l.id, moves, address: info.me?.address || wallet?.address };
    addPending(win);
    try {
      const r = await invoke<SolveResult>('game_solve', { day: info.day, level: l.id, moves });
      dropPending(win);
      setInfo(prev => (prev ? { ...prev, me: r.me } : prev));
      const coins = r.payout?.uegoc || null;
      const note = r.coins === 'holding'
        ? 'Your coins are sent once this wallet has held 100 EGOC for 24 hours.'
        : r.coins === 'cap_reached'
        ? "You reached today's coin limit. Points still count for the top list."
        : r.coins === 'pot_empty'
          ? "Today's coins are all given out. New coins at 00:00 UTC."
          : r.coins === 'pool_empty'
            ? 'The game pool has no coins left.'
            : r.coins === 'day_limit'
              ? "Today's limit for all players is reached. New coins at 00:00 UTC."
              : r.coins === 'low_balance'
              ? 'Hold 100 EGOC in this wallet to get coins. Points still count.'
              : null;
      show({ level: l.id, stars: r.stars, points: r.points, improved: r.improved, practice: false, me: r.me, coins, note, saved: r.payout?.status === 'saved' });
      if (coins && attempt.current === mine) sound.online(5);
      loadTop();
      load();
      if (coins) {
        for (const s of [6, 15, 30]) later(() => { load(); loadTop(); reload(); }, s * 1000);
      }
    } catch (e: any) {
      const msg = String(e?.message || e);
      if (REFUSED.test(msg)) {
        dropPending(win);
        show({ level: l.id, stars, points: 0, improved: false, practice: false, me: null, error: msg.replace(/^Network error: /, '') });
      } else if (BUSY.test(msg)) {
        show({ level: l.id, stars, points: 0, improved: false, practice: false, me: null, error: 'The game server is busy. Your solve is saved and is sent again soon.' });
      } else if (OFFLINE.test(msg)) {
        show({ level: l.id, stars, points: 0, improved: false, practice: false, me: null, error: 'No connection. Your solve is saved and is sent when the connection is back.' });
      } else {
        show({ level: l.id, stars, points: 0, improved: false, practice: false, me: null, error: msg });
      }
    } finally {
      if (inFlight.current === flying) inFlight.current = null;
      if (attempt.current === mine) setSending(false);
    }
  }

  function tap(i: number) {
    if (!info || !level || !prog || solved || result) return;
    const next: Progress = { turns: prog.turns.slice(), moves: prog.moves.concat(i) };
    touched.current = true;
    next.turns[i] += 1;
    setProg(next);
    saveProgress(info.net, info.day, level.id, next);
    sound.tap();
    const m = level.tiles.map((x, k) => turned(x, next.turns[k]));
    const d = litFrom(m, level.w, level.h, level.hub);
    const nowOnline = leaves.filter(k => d[k] >= 0).length;
    if (nowOnline > onlineRef.current) sound.online(nowOnline);
    onlineRef.current = nowOnline;
    if (isSolved(m, level.w, level.h, level.hub)) {
      sound.solved();
      setWave(w => w + 1);
      const l = level;
      const mine = attempt.current;
      if (info.open) {
        const win: Pending = { net: info.net, day: info.day, level: l.id, moves: next.moves, address: info.me?.address || wallet?.address };
        inFlight.current = win;
        addPending(win);
      }
      setTimeout(() => finish(l, next.moves, mine), 750);
    }
  }

  function undo() {
    if (!info || !level || !prog || solved || result || !prog.moves.length) return;
    const last = prog.moves[prog.moves.length - 1];
    const next: Progress = { turns: prog.turns.slice(), moves: prog.moves.slice(0, -1) };
    next.turns[last] -= 1;
    setProg(next);
    saveProgress(info.net, info.day, level.id, next);
  }

  function restart() {
    if (!info || !level) return;
    leaveResult();
    const fresh = { turns: new Array(level.tiles.length).fill(0), moves: [] };
    setProg(fresh);
    setWave(0);
    saveProgress(info.net, info.day, level.id, fresh);
    onlineRef.current = litFrom(level.tiles, level.w, level.h, level.hub).filter((d, i) => d >= 0 && degree(level.tiles[i]) === 1).length;
  }

  function go(i: number) {
    if (!info || i < 0 || i >= info.levels.length || !unlocked(i)) return;
    leaveResult();
    touched.current = true;
    setIdx(i);
  }

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'z') { e.preventDefault(); undo(); }
      if (e.key.toLowerCase() === 'r' && !e.ctrlKey && !e.metaKey && !(e.target instanceof HTMLInputElement)) restart();
      if (e.key === 'Escape') { setSide(false); setRankOpen(false); }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  });

  if (!info) {
    return (
      <div className="nl-root h-full p-8 flex items-center justify-center" style={{ background: '#050806' }}>
        <style>{STYLES}</style>
        <div className="nl-panel p-8 max-w-md text-center">
          <div className="text-2xl font-bold text-white">Node Link</div>
          {error ? (
            <>
              <div className="mt-3 text-[#9fb8ab] text-sm">The game cannot be reached right now.</div>
              <div className="mt-1 text-[#5f786c] text-xs break-all">{error}</div>
              <button className="nl-btn mt-6 px-6 py-2.5" onClick={() => load()}>Try again</button>
            </>
          ) : (
            <div className="mt-3 text-[#9fb8ab] text-sm">Loading today's levels…</div>
          )}
        </div>
      </div>
    );
  }

  const me = info.me;
  const earned = earnedOf(me);
  const rate = info.points_per_egoc ?? 100;
  const tapsNow = prog?.moves.length || 0;
  const best = level ? scores[String(level.id)] : undefined;
  const starsNow = level ? starsFor(Math.max(tapsNow, 1), level.par) : 0;
  const waiting = info.open && me?.history?.[0]?.status === 'low_balance';

  const pad = 18;
  const aspect = level ? (level.w * 100 + 12) / (level.h * 100 + 12) : 1;
  const fit = level && box.w > 0 && box.h > 0
    ? Math.max(140, Math.min(box.w - pad, (box.h - pad) * aspect, level.w * 130))
    : 0;

  return (
    <div className="nl-root h-full flex flex-col overflow-hidden px-4 py-3 text-[#e6f4ec]" style={{ background: 'radial-gradient(ellipse at 20% 0%, rgba(94,234,212,.06), transparent 50%), radial-gradient(ellipse at 90% 10%, rgba(182,243,106,.07), transparent 45%), #050806' }}>
      <style>{STYLES}</style>
      {intro && <Intro info={info} onClose={() => { localStorage.setItem(INTRO_KEY, '1'); setIntro(false); }} />}

      <div className="max-w-[1320px] w-full mx-auto flex-1 min-h-0 flex flex-col">
        <div className="shrink-0 flex flex-wrap items-center justify-between gap-2">
          <div className="leading-tight">
            <div className="text-[10px] tracking-[.3em] text-lime-300/80 font-semibold">DAILY PUZZLE · {info.net.toUpperCase()}</div>
            <div className="flex items-baseline gap-3">
              <h1 className="text-xl font-black text-white">Node <span style={{ color: '#b6f36a' }}>Link</span></h1>
              <span className="text-xs text-[#7d968a]">New in <span className="tabular-nums text-[#cfe9d8]">{clock(info.ends_at - now)}</span></span>
            </div>
          </div>
          <div className="flex flex-wrap items-stretch gap-2">
            <Stat label="WON TODAY"><span className="text-lime-300">+{egoc(earned)}</span> <span className="text-[11px] text-[#7d968a]">EGOC</span></Stat>
            <Stat label="RANK" hint="Who is in the top 10" onClick={() => { loadTop(); setRankOpen(true); }}>{me?.rank ? `#${me.rank}` : '-'} <span className="text-[11px] text-[#7d968a]">of {info.players}</span></Stat>
            <Stat label="POINTS">{(me?.points || 0).toLocaleString('en-US')}</Stat>
            <Stat label="STREAK"><span className="nl-flame">🔥</span> {me?.streak || 0}d <span className="text-[11px] text-amber-300">+{me?.bonus_pct || 0}%</span></Stat>
            <button className="nl-ghost px-3 lg:hidden" title="Coins and high scores" onClick={() => setSide(true)}>🏆</button>
            <button className="nl-ghost px-3 text-sm font-bold" title="How to play and what you can earn" onClick={() => setIntro(true)}>?</button>
            <button className="nl-ghost px-3" title={muted ? 'Sound off' : 'Sound on'} onClick={() => { sound.setMuted(!muted); setMuted(!muted); }}>{muted ? '🔇' : '🔊'}</button>
          </div>
        </div>

        <div className="shrink-0 mt-2 nl-panel px-3 py-1.5">
          <div className="flex items-center gap-1 overflow-x-auto">
            {info.levels.map((l, i) => {
              if (i < firstChip) return null;
              const s = doneStars(i);
              const open = unlocked(i);
              const current = i === idx;
              return (
                <React.Fragment key={l.id}>
                  {i > firstChip && <div className="h-[3px] min-w-[10px] flex-1 rounded-full" style={{ background: i <= reached || doneStars(i - 1) ? 'linear-gradient(90deg,#5eead4,#b6f36a)' : '#1b2822' }} />}
                  <button
                    ref={el => { chips.current[i] = el; }}
                    disabled={!open}
                    onClick={() => go(i)}
                    title={`Level ${i + 1} · ${l.w}×${l.h}`}
                    className="nl-node flex flex-col items-center gap-0.5 shrink-0 disabled:opacity-40"
                  >
                    <div
                      className="h-8 w-8 rounded-xl flex items-center justify-center font-black text-xs"
                      style={{
                        background: s || i < reached ? 'linear-gradient(180deg,#c7f784,#9ad94f)' : current ? '#13201a' : '#0d1411',
                        color: s || i < reached ? '#0a1206' : '#cfe9d8',
                        border: current ? '2px solid #b6f36a' : '1px solid #22322a',
                        boxShadow: current ? '0 0 20px -4px rgba(182,243,106,.6)' : undefined,
                      }}
                    >
                      {open ? i + 1 : '🔒'}
                    </div>
                    <Stars n={s} size={8} />
                  </button>
                </React.Fragment>
              );
            })}
          </div>
        </div>

        <div className="mt-2 flex-1 min-h-0 grid gap-3 grid-cols-1 lg:grid-cols-[minmax(0,1fr)_280px]">
          <div className="min-h-0 flex flex-col">
            {level && prog && (
              <>
                <div className="shrink-0 flex items-center gap-3 mb-1.5">
                  <div className="shrink-0 leading-tight">
                    <div className="text-white font-bold text-sm">Level {level.id + 1} <span className="text-xs font-normal text-[#5f786c]">{level.w}×{level.h}</span></div>
                    <div className="text-[11px] text-[#7d968a]">
                      Online {online}/{leaves.length}
                      {best && <> · best <Stars n={best.stars} size={9} /> {best.points} pts</>}
                    </div>
                  </div>
                  <div className="nl-bar flex-1 min-w-[40px]"><div style={{ width: `${leaves.length ? (online / leaves.length) * 100 : 0}%` }} /></div>
                  <div className="shrink-0 flex items-center gap-2">
                    <div className="text-right leading-tight">
                      <div className="text-[11px] text-[#7d968a]">Taps · 3★ up to {starLimits(level.par).three}</div>
                      <div className="font-bold tabular-nums text-white leading-tight">{tapsNow} <span className="ml-1"><Stars n={tapsNow === 0 ? 3 : starsNow} size={11} /></span></div>
                    </div>
                    <button className="nl-ghost px-3 py-1.5 text-sm" onClick={undo} title="Undo (Ctrl+Z)">↶</button>
                    <button className="nl-ghost px-3 py-1.5 text-sm" onClick={restart} title="Restart (R)">⟲</button>
                  </div>
                </div>
                <div ref={boxRef} className="relative flex-1 min-h-0 flex items-center justify-center">
                  {fit > 0 && (
                    <div className={`nl-board-wrap ${solved ? 'nl-done' : ''}`} style={{ width: fit + pad }}>
                      <Board level={level} turns={prog.turns} dist={dist} solved={solved} wave={wave} onTap={tap} />
                    </div>
                  )}
                  {result && result.level === level.id && (
                    <ResultCard
                      r={result}
                      level={level}
                      sending={sending}
                      last={idx === info.levels.length - 1}
                      onNext={() => go(idx + 1)}
                      onRetry={restart}
                      onClose={leaveResult}
                    />
                  )}
                </div>
                <div className="shrink-0 h-9 mt-1 flex items-center justify-center">
                  {solved && !result ? (
                    <div className="flex justify-center gap-2">
                      <button className="nl-ghost px-4 py-1.5 text-sm" onClick={restart}>Play again for more stars</button>
                      {idx < info.levels.length - 1 && <button className="nl-btn px-4 py-1.5 text-sm" onClick={() => go(idx + 1)}>Next level →</button>}
                    </div>
                  ) : !info.open ? (
                    <div className="text-center text-xs text-amber-200">Practice: points and coins are not open on {info.net} yet.</div>
                  ) : me?.hold_until ? (
                    <div className="text-center text-xs text-amber-200">
                      Your wallet has to hold {egoc(info.min_balance_uegoc, 0)} EGOC for 24 hours. Keep winning: your coins are sent {info.mode === 'chain' ? 'with your first win after ' : ''}{new Date(me.hold_until * 1000).toLocaleString('en-GB', { weekday: 'short', hour: '2-digit', minute: '2-digit' })}.
                    </div>
                  ) : waiting ? (
                    <div className="text-center text-xs text-amber-200">
                      Coins need {egoc(info.min_balance_uegoc, 0)} EGOC in your wallet. They are paid on your next win once you have it.
                    </div>
                  ) : (
                    <div className="text-center text-xs text-[#5f786c]">
                      Tap tiles to turn them. Connect every computer to the core. Every win pays EGOC. Ctrl+Z undoes, R restarts.
                    </div>
                  )}
                </div>
              </>
            )}
          </div>

          <div className="hidden lg:flex min-h-0 flex-col gap-3">
            <SidePanel info={info} top={top} />
          </div>
        </div>
      </div>

      {rankOpen && <TopTen info={info} top={top} onClose={() => setRankOpen(false)} />}

      {side && (
        <div className="nl-fade fixed inset-0 z-40 flex items-center justify-center bg-black/70 backdrop-blur-sm p-6" onClick={() => setSide(false)}>
          <div className="relative w-full max-w-sm h-[min(640px,85vh)] flex flex-col gap-3 nl-rise" onClick={e => e.stopPropagation()}>
            <button className="absolute -top-3 -right-3 z-10 h-8 w-8 rounded-full bg-[#132019] border border-[#2a3b33] text-[#cfe9d8]" onClick={() => setSide(false)}>✕</button>
            <SidePanel info={info} top={top} />
          </div>
        </div>
      )}
    </div>
  );
};

const GamePageForWallet: React.FC = () => {
  const address = useWallet().wallet?.address || '';
  const last = useRef(address);
  if (address) last.current = address;
  return <GamePage key={last.current} />;
};

export default GamePageForWallet;
