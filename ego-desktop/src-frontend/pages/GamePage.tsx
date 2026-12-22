import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/tauri';
import { useWallet } from '../App';
import Board from './game/Board';
import { sound } from './game/sound';
import {
  DayInfo, Level, Me, SolveResult, Top,
  turned, litFrom, isSolved, starsFor, starLimits, pointsFor, degree, egoc, shortAddr,
} from './game/nodelink';

const INTRO_KEY = 'nodelink-intro-v1';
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
}

interface Result {
  level: number;
  stars: number;
  points: number;
  improved: boolean;
  practice: boolean;
  me: Me | null;
  error?: string;
}

const STYLES = `
.nl-root { --lime:#b6f36a; --mint:#5eead4; --ink:#070b09; }
.nl-panel { background: linear-gradient(180deg, #0d1411 0%, #080c0a 100%); border: 1px solid #1c2a23; border-radius: 20px; }
.nl-glass { background: rgba(14,22,18,.72); border: 1px solid #1f2e27; border-radius: 16px; }
.nl-board-wrap { position: relative; border-radius: 24px; padding: 14px; background:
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
  localStorage.setItem(PENDING_KEY, JSON.stringify(list.slice(-30)));
}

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

function Intro({ onClose, pot }: { onClose: () => void; pot: string }) {
  const steps = [
    { t: 'Tap a tile to turn it', d: 'Every tap turns a tile a quarter to the right.' },
    { t: 'Light up every computer', d: 'Connect all computers to the glowing core. No loose cables.' },
    { t: 'Fewer taps, more stars', d: 'Stars and bigger boards give more points. Play every day for up to +50%.' },
    { t: 'Points become EGOC', d: `At 00:00 UTC, ${pot} EGOC are split between players by their points and sent to their wallets.` },
  ];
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
        <button className="nl-btn w-full mt-7 py-3" onClick={onClose}>Let's play</button>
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
  return (
    <div className="nl-fade absolute inset-0 z-20 flex items-center justify-center rounded-[24px] bg-black/55 backdrop-blur-[3px]">
      <Confetti />
      <div className="nl-panel relative w-[min(92%,380px)] p-6 text-center nl-rise">
        <div className="text-xs tracking-[.25em] text-lime-300/80 font-semibold">LEVEL {level.id + 1} CONNECTED</div>
        <div className="mt-3 flex justify-center"><Stars n={r.stars} size={42} animate /></div>
        {sending ? (
          <div className="mt-5 text-[#9fb8ab]">Saving your points…</div>
        ) : r.error ? (
          <div className="mt-5 text-amber-300 text-sm">{r.error}</div>
        ) : (
          <>
            <div className="mt-4 text-5xl font-black text-white tabular-nums">+<CountUp to={r.points} /></div>
            <div className="text-[#9fb8ab] text-sm mt-1">
              {r.practice ? 'practice points' : r.improved ? 'points · new best' : 'points · your best on this level is higher'}
            </div>
            {r.me && (
              <div className="mt-4 grid grid-cols-2 gap-2 text-left">
                <div className="nl-glass p-3">
                  <div className="text-[11px] text-[#7d968a]">Today</div>
                  <div className="text-white font-bold tabular-nums">{r.me.points.toLocaleString('en-US')} pts</div>
                </div>
                <div className="nl-glass p-3">
                  <div className="text-[11px] text-[#7d968a]">Your share now</div>
                  <div className="text-lime-300 font-bold tabular-nums">≈ {egoc(r.me.est_uegoc)} EGOC</div>
                </div>
              </div>
            )}
          </>
        )}
        <div className="mt-6 flex gap-2">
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

const GamePage: React.FC = () => {
  const { wallet } = useWallet();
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
  const [practiceDone, setPracticeDone] = useState<Record<number, number>>({});
  const onlineRef = useRef(0);
  const reloading = useRef(false);

  const load = useCallback(async () => {
    try {
      const d = await invoke<DayInfo>('game_day');
      setInfo(d);
      setError('');
      return d;
    } catch (e: any) {
      setError(String(e?.message || e || 'The game server cannot be reached'));
      return null;
    }
  }, []);

  const loadTop = useCallback(async () => {
    try {
      setTop(await invoke<Top>('game_top'));
    } catch { }
  }, []);

  const flushPending = useCallback(async () => {
    const list = pendingList();
    if (!list.length) return;
    const left: Pending[] = [];
    for (const p of list) {
      try {
        await invoke<SolveResult>('game_solve', { day: p.day, level: p.level, moves: p.moves });
      } catch (e: any) {
        const msg = String(e?.message || e);
        if (/network|timed out|connect|error sending/i.test(msg)) left.push(p);
      }
    }
    setPending(left);
  }, []);

  useEffect(() => {
    (async () => {
      await flushPending();
      const d = await load();
      if (d) {
        const solvedIds = Object.keys(d.me?.levels || {}).map(Number);
        const first = d.levels.findIndex(l => !solvedIds.includes(l.id));
        setIdx(first < 0 ? d.levels.length - 1 : first);
        try {
          setPracticeDone(JSON.parse(localStorage.getItem(practiceKey(d.net, d.day)) || '{}'));
        } catch { }
      }
      loadTop();
    })();
    const t = setInterval(() => setNow(Date.now() / 1000), 1000);
    const tt = setInterval(() => { loadTop(); flushPending(); }, 60_000);
    return () => { clearInterval(t); clearInterval(tt); };
  }, [load, loadTop, flushPending]);

  useEffect(() => {
    if (info && now >= info.ends_at + 2 && !reloading.current) {
      reloading.current = true;
      setResult(null);
      load().then(d => {
        if (d && d.day !== info.day) setIdx(0);
        setTimeout(() => { reloading.current = false; }, 30_000);
      });
    }
  }, [now, info, load]);

  const level = info?.levels[idx];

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
  const unlocked = (i: number) => i === 0 || doneStars(i - 1) > 0;
  const lowBalance = info && wallet ? wallet.balance_uegoc < info.min_balance_uegoc : false;

  async function finish(l: Level, moves: number[]) {
    if (!info) return;
    const stars = starsFor(moves.length, l.par);
    const next = { ...practiceDone, [l.id]: Math.max(practiceDone[l.id] || 0, stars) };
    setPracticeDone(next);
    localStorage.setItem(practiceKey(info.net, info.day), JSON.stringify(next));
    if (!info.open) {
      const pts = pointsFor(l, stars, 0);
      setResult({ level: l.id, stars, points: pts, improved: true, practice: true, me: null });
      return;
    }
    setResult({ level: l.id, stars, points: 0, improved: false, practice: false, me: null });
    setSending(true);
    try {
      const r = await invoke<SolveResult>('game_solve', { day: info.day, level: l.id, moves });
      setInfo(prev => (prev ? { ...prev, me: r.me } : prev));
      setResult({ level: l.id, stars: r.stars, points: r.points, improved: r.improved, practice: false, me: r.me });
      loadTop();
    } catch (e: any) {
      const msg = String(e?.message || e);
      if (/network|timed out|connect|error sending/i.test(msg)) {
        setPending(pendingList().concat({ net: info.net, day: info.day, level: l.id, moves }));
        setResult({ level: l.id, stars, points: 0, improved: false, practice: false, me: null, error: 'No connection. Your solve is saved and is sent when the connection is back.' });
      } else {
        setResult({ level: l.id, stars, points: 0, improved: false, practice: false, me: null, error: msg });
      }
    } finally {
      setSending(false);
    }
  }

  function tap(i: number) {
    if (!info || !level || !prog || solved || result) return;
    const next: Progress = { turns: prog.turns.slice(), moves: prog.moves.concat(i) };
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
      setTimeout(() => finish(l, next.moves), 750);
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
    const fresh = { turns: new Array(level.tiles.length).fill(0), moves: [] };
    setProg(fresh);
    setWave(0);
    saveProgress(info.net, info.day, level.id, fresh);
    onlineRef.current = litFrom(level.tiles, level.w, level.h, level.hub).filter((d, i) => d >= 0 && degree(level.tiles[i]) === 1).length;
  }

  function go(i: number) {
    if (!info || i < 0 || i >= info.levels.length || !unlocked(i)) return;
    setResult(null);
    setIdx(i);
  }

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'z') { e.preventDefault(); undo(); }
      if (e.key.toLowerCase() === 'r' && !e.ctrlKey && !e.metaKey && !(e.target instanceof HTMLInputElement)) restart();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  });

  if (!info) {
    return (
      <div className="nl-root min-h-full p-8 flex items-center justify-center">
        <style>{STYLES}</style>
        <div className="nl-panel p-8 max-w-md text-center">
          <div className="text-2xl font-bold text-white">Node Link</div>
          {error ? (
            <>
              <div className="mt-3 text-[#9fb8ab] text-sm">The game server cannot be reached right now.</div>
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
  const pot = egoc(info.pot_uegoc, 0);
  const tapsNow = prog?.moves.length || 0;
  const best = level ? scores[String(level.id)] : undefined;
  const starsNow = level ? starsFor(Math.max(tapsNow, 1), level.par) : 0;
  const myShare = me && info.total_points > 0 ? me.points / info.total_points : 0;
  const dayPoints = me?.points || 0;

  return (
    <div className="nl-root min-h-full p-6 text-[#e6f4ec]" style={{ background: 'radial-gradient(ellipse at 20% 0%, rgba(94,234,212,.06), transparent 50%), radial-gradient(ellipse at 90% 10%, rgba(182,243,106,.07), transparent 45%), #050806' }}>
      <style>{STYLES}</style>
      {intro && <Intro pot={pot} onClose={() => { localStorage.setItem(INTRO_KEY, '1'); setIntro(false); }} />}

      <div className="max-w-[1180px] mx-auto">
        <div className="flex flex-wrap items-end justify-between gap-4">
          <div>
            <div className="text-xs tracking-[.3em] text-lime-300/80 font-semibold">DAILY PUZZLE · {info.net.toUpperCase()}</div>
            <h1 className="text-3xl font-black text-white mt-1">Node <span style={{ color: '#b6f36a' }}>Link</span></h1>
          </div>
          <div className="flex flex-wrap gap-2">
            <div className="nl-glass px-4 py-2.5">
              <div className="text-[11px] text-[#7d968a]">Today</div>
              <div className="text-lg font-bold text-white tabular-nums">{dayPoints.toLocaleString('en-US')} <span className="text-xs text-[#7d968a]">pts</span></div>
            </div>
            <div className="nl-glass px-4 py-2.5">
              <div className="text-[11px] text-[#7d968a]">Your share</div>
              <div className="text-lg font-bold text-lime-300 tabular-nums">≈ {egoc(me?.est_uegoc || 0)} <span className="text-xs text-[#7d968a]">EGOC</span></div>
            </div>
            <div className="nl-glass px-4 py-2.5">
              <div className="text-[11px] text-[#7d968a]">Streak</div>
              <div className="text-lg font-bold text-white"><span className="nl-flame">🔥</span> {me?.streak || 0}d <span className="text-xs text-amber-300">+{me?.bonus_pct || 0}%</span></div>
            </div>
            <div className="nl-glass px-4 py-2.5">
              <div className="text-[11px] text-[#7d968a]">New levels in</div>
              <div className="text-lg font-bold text-white tabular-nums">{clock(info.ends_at - now)}</div>
            </div>
            <button className="nl-ghost px-3" title={muted ? 'Sound off' : 'Sound on'} onClick={() => { sound.setMuted(!muted); setMuted(!muted); }}>{muted ? '🔇' : '🔊'}</button>
          </div>
        </div>

        {!info.open && (
          <div className="mt-4 nl-glass px-4 py-3 text-sm text-amber-200">
            Points and coins are not open on {info.net} yet. You can play the levels for practice.
          </div>
        )}
        {info.open && lowBalance && (
          <div className="mt-4 nl-glass px-4 py-3 text-sm text-amber-200">
            Hold at least {egoc(info.min_balance_uegoc, 0)} EGOC in this wallet at midnight UTC to get your coins. You collect points either way.
          </div>
        )}

        <div className="mt-5 nl-panel px-5 py-4">
          <div className="flex items-center gap-1 overflow-x-auto">
            {info.levels.map((l, i) => {
              const s = doneStars(i);
              const open = unlocked(i);
              const current = i === idx;
              return (
                <React.Fragment key={l.id}>
                  {i > 0 && <div className="h-[3px] min-w-[14px] flex-1 rounded-full" style={{ background: doneStars(i - 1) ? 'linear-gradient(90deg,#5eead4,#b6f36a)' : '#1b2822' }} />}
                  <button
                    disabled={!open}
                    onClick={() => go(i)}
                    className="nl-node flex flex-col items-center gap-1 shrink-0 disabled:opacity-40"
                  >
                    <div
                      className="h-11 w-11 rounded-2xl flex items-center justify-center font-black text-sm"
                      style={{
                        background: s ? 'linear-gradient(180deg,#c7f784,#9ad94f)' : current ? '#13201a' : '#0d1411',
                        color: s ? '#0a1206' : '#cfe9d8',
                        border: current ? '2px solid #b6f36a' : '1px solid #22322a',
                        boxShadow: current ? '0 0 24px -4px rgba(182,243,106,.6)' : undefined,
                      }}
                    >
                      {open ? i + 1 : '🔒'}
                    </div>
                    <Stars n={s} size={10} />
                    <div className="text-[10px] text-[#5f786c]">{l.w}×{l.h}</div>
                  </button>
                </React.Fragment>
              );
            })}
          </div>
        </div>

        <div className="mt-5 grid gap-5 lg:grid-cols-[minmax(0,1fr)_340px]">
          <div>
            {level && prog && (
              <>
                <div className="flex items-center justify-between mb-3">
                  <div>
                    <div className="text-white font-bold text-lg">Level {level.id + 1}</div>
                    <div className="text-xs text-[#7d968a]">
                      Computers online {online}/{leaves.length}
                      {best && <> · best <Stars n={best.stars} size={10} /> {best.points} pts</>}
                    </div>
                  </div>
                  <div className="flex items-center gap-3">
                    <div className="text-right">
                      <div className="text-xs text-[#7d968a]">Taps · 3★ up to {starLimits(level.par).three}</div>
                      <div className="font-bold tabular-nums text-white">{tapsNow} <span className="ml-1"><Stars n={tapsNow === 0 ? 3 : starsNow} size={11} /></span></div>
                    </div>
                    <button className="nl-ghost px-3 py-2 text-sm" onClick={undo} title="Undo (Ctrl+Z)">↶</button>
                    <button className="nl-ghost px-3 py-2 text-sm" onClick={restart} title="Restart (R)">⟲</button>
                  </div>
                </div>
                <div className="nl-bar mb-3"><div style={{ width: `${leaves.length ? (online / leaves.length) * 100 : 0}%` }} /></div>
                <div className={`nl-board-wrap ${solved ? 'nl-done' : ''}`} style={{ maxWidth: Math.min(720, level.w * 90 + 28, Math.round((600 * level.w) / level.h) + 28), margin: '0 auto' }}>
                  <Board level={level} turns={prog.turns} dist={dist} solved={solved} wave={wave} onTap={tap} />
                  {result && result.level === level.id && (
                    <ResultCard
                      r={result}
                      level={level}
                      sending={sending}
                      last={idx === info.levels.length - 1}
                      onNext={() => go(idx + 1)}
                      onRetry={() => { setResult(null); restart(); }}
                      onClose={() => setResult(null)}
                    />
                  )}
                </div>
                {solved && !result ? (
                  <div className="mt-4 flex justify-center gap-2">
                    <button className="nl-ghost px-5 py-2.5 text-sm" onClick={restart}>Play again for more stars</button>
                    {idx < info.levels.length - 1 && <button className="nl-btn px-5 py-2.5 text-sm" onClick={() => go(idx + 1)}>Next level →</button>}
                  </div>
                ) : (
                  <div className="mt-3 text-center text-xs text-[#5f786c]">
                    Tap tiles to turn them. Connect every computer to the core. Ctrl+Z undoes, R restarts.
                  </div>
                )}
              </>
            )}
          </div>

          <div className="space-y-4">
            <div className="nl-panel p-5">
              <div className="text-xs tracking-[.2em] text-[#7d968a] font-semibold">TODAY'S POT</div>
              <div className="mt-1 text-3xl font-black text-white">{pot} <span className="text-base text-lime-300">EGOC</span></div>
              <div className="text-xs text-[#7d968a] mt-1">Split by points at 00:00 UTC · max {egoc(info.cap_uegoc, 0)} EGOC per wallet</div>
              <div className="mt-4 grid grid-cols-2 gap-2">
                <div className="nl-glass p-3">
                  <div className="text-[11px] text-[#7d968a]">Players</div>
                  <div className="font-bold text-white">{info.players}</div>
                </div>
                <div className="nl-glass p-3">
                  <div className="text-[11px] text-[#7d968a]">All points</div>
                  <div className="font-bold text-white tabular-nums">{info.total_points.toLocaleString('en-US')}</div>
                </div>
              </div>
              <div className="mt-3 text-xs text-[#7d968a]">Your part of today's points</div>
              <div className="nl-bar mt-1"><div style={{ width: `${Math.min(100, myShare * 100)}%` }} /></div>
            </div>

            <div className="nl-panel p-5">
              <div className="flex items-center justify-between">
                <div className="text-xs tracking-[.2em] text-[#7d968a] font-semibold">TOP PLAYERS TODAY</div>
                <div className="text-[11px] text-[#5f786c]">{dayLabel(info.day)}</div>
              </div>
              <div className="mt-3 space-y-1.5">
                {(top?.top || []).slice(0, 10).map((p, i) => {
                  const mine = me && p.address === me.address;
                  return (
                    <div key={p.address} className="flex items-center gap-3 rounded-xl px-2.5 py-1.5" style={{ background: mine ? 'rgba(182,243,106,.1)' : 'transparent', border: mine ? '1px solid rgba(182,243,106,.35)' : '1px solid transparent' }}>
                      <div className="w-5 text-center text-sm">{['🥇', '🥈', '🥉'][i] || <span className="text-[#5f786c]">{i + 1}</span>}</div>
                      <div className="flex-1 font-mono text-xs text-[#cfe9d8] truncate">{mine ? 'You' : shortAddr(p.address)}</div>
                      <div className="text-sm font-bold tabular-nums text-white">{p.points.toLocaleString('en-US')}</div>
                    </div>
                  );
                })}
                {!top?.top?.length && <div className="text-sm text-[#5f786c]">No one has played today yet. Be the first.</div>}
              </div>
            </div>

            <div className="nl-panel p-5">
              <div className="text-xs tracking-[.2em] text-[#7d968a] font-semibold">YOUR POINTS → EGOC</div>
              <div className="mt-3 space-y-1.5">
                {(me?.history || []).map(h => (
                  <div key={h.day} className="flex items-center justify-between text-sm">
                    <div className="text-[#9fb8ab]">{dayLabel(h.day)}</div>
                    <div className="text-[#7d968a] tabular-nums">{h.points.toLocaleString('en-US')} pts</div>
                    <div className="tabular-nums font-semibold">
                      {h.status === 'paid' && <span className="text-lime-300">+{egoc(h.uegoc)} EGOC</span>}
                      {(h.status === 'sent' || h.status === 'todo') && <span className="text-[#5eead4]">Sending {egoc(h.uegoc)}…</span>}
                      {h.status === 'low_balance' && <span className="text-amber-300 text-xs">Wallet under {egoc(info.min_balance_uegoc, 0)} EGOC</span>}
                      {h.status === 'too_small' && <span className="text-[#5f786c] text-xs">Share too small</span>}
                      {h.status === 'unfunded' && <span className="text-amber-300 text-xs">Pot was empty</span>}
                    </div>
                  </div>
                ))}
                {!me?.history?.length && <div className="text-sm text-[#5f786c]">Your coins show up here the day after you play.</div>}
              </div>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
};

export default GamePage;
