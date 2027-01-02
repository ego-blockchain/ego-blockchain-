import React, { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/tauri';
import { useWallet } from '../App';
import { sound } from './game/sound';
import { savedHopBest, saveHopBest } from './game/saves';
import { isMainnet } from '../lib/network';
import { DayInfo, Me, egoc, earnedOf, shortAddr } from './game/nodelink';
import * as H from './game/blockhop';
import { drawHop } from './game/hopDraw';
import Earnings from './game/Earnings';

type Phase = 'ready' | 'starting' | 'playing' | 'paused' | 'over';

interface HopRun {
  run: string;
  seed: string;
  paying?: boolean;
}

interface HopPlace {
  rank: number;
  metres: number;
}

interface HopRanks {
  today: HopPlace | null;
  ever: HopPlace | null;
}

interface HopRanked {
  address: string;
  metres: number;
  runs?: number;
  day?: number;
}

interface HopTop {
  day: number;
  players_today?: number;
  players_ever?: number;
  today: HopRanked[];
  ever: HopRanked[];
  me?: HopRanks | null;
}

interface HopResult {
  metres: number;
  points: number;
  paying?: boolean;
  payout?: { uegoc: number; status: string } | null;
  coins?: string | null;
  rank?: HopRanks | null;
  me?: Me;
}

type Coins =
  | { kind: 'practice' }
  | { kind: 'sending' }
  | { kind: 'counted'; uegoc: number | null; note: string | null }
  | { kind: 'failed'; why: string };

const NET = () => (isMainnet() ? 'mainnet' : 'testnet');
const RATIO = 0.58;

const STYLES = `
.bh-root { --lime:#b6f36a; --mint:#5eead4; --ink:#070b09; }
.bh-panel { background: linear-gradient(180deg, #0d1411 0%, #080c0a 100%); border: 1px solid #1c2a23; border-radius: 18px; }
.bh-glass { background: rgba(14,22,18,.72); border: 1px solid #1f2e27; border-radius: 14px; }
.bh-card { background: #070b09; position: relative; overflow: hidden; isolation: isolate; transform: translateZ(0); border: 1px solid #1f2e27; border-radius: 22px; box-shadow: 0 30px 80px -20px rgba(0,0,0,.8); }
.bh-scroll::-webkit-scrollbar { width: 6px; }
.bh-scroll::-webkit-scrollbar-track { background: transparent; }
.bh-scroll::-webkit-scrollbar-thumb { background: #2a3b33; border-radius: 3px; }
.bh-btn { background: linear-gradient(180deg,#c7f784,#9ad94f); color:#0a1206; font-weight:800; border-radius: 14px; box-shadow: 0 8px 24px -8px rgba(182,243,106,.6); transition: transform .15s, filter .15s; }
.bh-btn:hover { filter: brightness(1.06); transform: translateY(-1px); }
.bh-btn:active { transform: translateY(1px); }
.bh-ghost { border:1px solid #2a3b33; color:#cfe9d8; border-radius: 12px; transition: background .15s; }
.bh-ghost:hover { background: #132019; }
.bh-fade { animation: bh-fade .25s ease-out both; }
@keyframes bh-fade { from { opacity: 0; } to { opacity: 1; } }
.bh-rise { animation: bh-rise .35s cubic-bezier(.3,1.4,.5,1) both; }
@keyframes bh-rise { 0% { transform: translateY(12px) scale(.96); opacity: 0; } 100% { transform: none; opacity: 1; } }
.bh-zone { animation: bh-zone 2.2s ease-out both; }
@keyframes bh-zone { 0% { opacity: 0; transform: scale(.9); } 12% { opacity: 1; transform: scale(1); } 80% { opacity: 1; } 100% { opacity: 0; } }
.bh-blink { animation: bh-blink .35s steps(2, start) infinite; }
@keyframes bh-blink { to { opacity: .45; } }
`;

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

function message(e: any): string {
  return String(e?.message || e || 'Something went wrong');
}

function chainHeight(run: string): number | null {
  const m = /^chain:(\d+)/.exec(run);
  return m ? Number(m[1]) : null;
}

function follows(run: string, last: string | null): boolean {
  if (!last) return true;
  const from = chainHeight(run);
  const before = chainHeight(last);
  return from !== null && before !== null ? from > before : run !== last;
}

function fallTitle(g: H.Game): string {
  const missed = g.y < g.landed - H.BALL_R - 60;
  if (g.y < g.floor - H.BALL_R) return missed ? 'Missed a block and fell into the red line' : 'The red line caught up with you';
  return 'Missed a block and fell';
}

function Stat({ label, children, onClick }: { label: string; children: React.ReactNode; onClick?: () => void }) {
  const body = (
    <>
      <div className="text-[9px] tracking-[.16em] font-semibold text-[#7d968a] leading-tight flex items-center gap-1">
        {label}
        {onClick && <span className="text-lime-300/80">▾</span>}
      </div>
      <div className="text-sm font-bold text-white tabular-nums leading-tight mt-0.5 whitespace-nowrap">{children}</div>
    </>
  );
  if (!onClick) return <div className="bh-glass px-3 py-1.5 min-w-[80px]">{body}</div>;
  return (
    <button onClick={onClick} className="bh-glass px-3 py-1.5 min-w-[80px] text-left transition hover:border-lime-300/50 hover:bg-[#132019]">
      {body}
    </button>
  );
}

function TopList({ top, address, ever, setEver, limit }: { top: HopTop | null; address: string; ever: boolean; setEver: (v: boolean) => void; limit: number }) {
  const list = (ever ? top?.ever : top?.today) || [];
  const mine = ever ? top?.me?.ever : top?.me?.today;
  const shown = list.slice(0, limit);
  const inList = shown.some(r => r.address === address);
  const players = ever ? top?.players_ever : top?.players_today;
  return (
    <div className="flex flex-col min-h-0 flex-1">
      <div className="shrink-0 flex items-center gap-1 rounded-xl bg-[#0b120f] border border-[#1c2a23] p-1">
        {[false, true].map(v => (
          <button
            key={String(v)}
            onClick={() => setEver(v)}
            className={`flex-1 rounded-lg py-1 text-xs font-bold transition ${ever === v ? 'bg-[#1a2a20] text-lime-300' : 'text-[#7d968a] hover:text-white'}`}
          >
            {v ? 'All time' : 'Today'}
          </button>
        ))}
      </div>
      <div className="mt-2 flex-1 min-h-0 overflow-y-auto space-y-1 pr-1">
        {shown.map((r, i) => {
          const me = r.address === address;
          return (
            <div key={r.address} className="flex items-center gap-2.5 rounded-xl px-2.5 py-1.5" style={{ background: me ? 'rgba(182,243,106,.1)' : 'rgba(255,255,255,.02)', border: me ? '1px solid rgba(182,243,106,.4)' : '1px solid #17231d' }}>
              <div className="w-6 text-center text-sm shrink-0">{['🥇', '🥈', '🥉'][i] || <span className="text-xs font-bold text-[#5f786c]">{i + 1}</span>}</div>
              <div className="flex-1 min-w-0 flex items-center gap-1.5">
                <span className="font-mono text-xs text-[#e6f4ec] truncate" title={r.address}>{shortAddr(r.address)}</span>
                {me && <span className="text-[10px] font-bold text-lime-300">YOU</span>}
              </div>
              {!ever && r.runs != null && <span className="text-[10px] text-[#5f786c] shrink-0">{r.runs === 1 ? '1 run' : `${r.runs} runs`}</span>}
              <div className="text-sm font-black tabular-nums shrink-0" style={{ color: me ? '#b6f36a' : '#f5d76e' }}>{r.metres} m</div>
            </div>
          );
        })}
        {!shown.length && (
          <div className="text-sm text-[#5f786c] py-4 text-center">{ever ? 'No runs yet. Be the first.' : 'Nobody has climbed today yet. Be the first.'}</div>
        )}
      </div>
      {mine && !inList && (
        <div className="shrink-0 mt-2 flex items-center justify-between rounded-xl px-3 py-1.5" style={{ background: 'linear-gradient(180deg,#c7f784,#9ad94f)' }}>
          <span className="text-xs font-black text-[#0a1206]">You</span>
          <span className="text-xs font-black text-[#0a1206] tabular-nums">#{mine.rank} · {mine.metres} m</span>
        </div>
      )}
      {players != null && players > shown.length && <div className="shrink-0 mt-1 text-[11px] text-[#5f786c]">{players} players</div>}
    </div>
  );
}

const BlockHopPage: React.FC = () => {
  const { wallet, reload } = useWallet();
  const address = wallet?.address || '';
  const [phase, setPhaseState] = useState<Phase>('ready');
  const [hud, setHud] = useState({ metres: 0, shield: 0 });
  const [coins, setCoins] = useState<Coins | null>(null);
  const [practiceNote, setPracticeNote] = useState<string | null>(null);
  const [ranks, setRanks] = useState<HopRanks | null>(null);
  const [earning, setEarning] = useState(false);
  const [best, setBest] = useState(() => savedHopBest(NET(), address));
  useEffect(() => setBest(savedHopBest(NET(), address)), [address]);
  const [newBest, setNewBest] = useState(false);
  const [death, setDeath] = useState<H.Death | null>(null);
  const [zone, setZone] = useState<{ name: string; from: number; key: number } | null>(null);
  const [day, setDay] = useState<DayInfo | null>(null);
  const [top, setTop] = useState<HopTop | null>(null);
  const [ever, setEver] = useState(false);
  const [topOpen, setTopOpen] = useState(false);
  const [guideOpen, setGuideOpen] = useState(false);
  const [muted, setMuted] = useState(sound.muted());
  const [boxRef, box] = useBox();

  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const gRef = useRef<H.Game>(H.create(1));
  const camRef = useRef(0);
  const inputsRef = useRef(new H.Inputs());
  const runRef = useRef<HopRun | null>(null);
  const spareRef = useRef<{ run: HopRun; address: string; at: number } | null>(null);
  const fetchingRef = useRef(false);
  const lastRunRef = useRef<{ run: string; address: string } | null>(null);
  const attemptRef = useRef(0);
  const [waiting, setWaiting] = useState(false);
  const mouseRef = useRef<number | null>(null);
  const keysRef = useRef({ left: false, right: false });
  const heldRef = useRef<number | null>(null);
  const phaseRef = useRef<Phase>('ready');
  const lastRef = useRef(0);
  const pendingRef = useRef(0);
  const zoneRef = useRef(0);
  const timers = useRef<number[]>([]);

  const setPhase = (p: Phase) => {
    phaseRef.current = p;
    setPhaseState(p);
  };

  const cssW = box.w > 0 && box.h > 0 ? Math.max(200, Math.min(box.w, Math.round(box.h * RATIO))) : 0;
  const cssH = cssW > 0 ? Math.round(Math.min(box.h, cssW / RATIO)) : 0;

  const viewH = useCallback(() => {
    const c = canvasRef.current;
    if (!c || !c.clientWidth) return 640;
    return c.clientHeight / (c.clientWidth / H.WIDTH);
  }, []);

  const target = useCallback((): number | null => {
    const k = keysRef.current;
    if (k.left !== k.right) {
      const g = gRef.current;
      return Math.max(0, Math.min(H.WIDTH, Math.round(g.x + (k.right ? 120 : -120))));
    }
    return mouseRef.current;
  }, []);

  const drawNow = useCallback(() => {
    const c = canvasRef.current;
    if (!c) return;
    const ctx = c.getContext('2d');
    if (!ctx) return;
    const dpr = window.devicePixelRatio || 1;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    drawHop(ctx, c.clientWidth, c.clientHeight, gRef.current, camRef.current);
  }, []);

  const loadDay = useCallback(async () => {
    try {
      setDay(await invoke<DayInfo>('game_day'));
    } catch { }
  }, []);

  const loadTop = useCallback(async () => {
    try {
      setTop(await invoke<HopTop>('game_hop_top'));
    } catch { }
  }, []);

  const sendRun = useCallback(async (run: HopRun, packed: string, quiet: boolean) => {
    const mine = attemptRef.current;
    if (!quiet) setCoins({ kind: 'sending' });
    try {
      const r = await invoke<HopResult>('game_hop_finish', { run: run.run, packed });
      if (quiet) return;
      const uegoc = r.payout?.uegoc || null;
      if (uegoc) {
        for (const s of [6, 15, 30]) timers.current.push(window.setTimeout(() => { reload(); loadDay(); }, s * 1000));
      }
      loadTop();
      loadDay();
      if (attemptRef.current !== mine) return;
      setRanks(r.rank || null);
      let note: string | null = null;
      if (r.paying === false) note = 'Coins start when the game opens. This run counts for the top list.';
      if (r.coins === 'cap_reached') note = "You reached today's coin limit.";
      if (r.coins === 'pot_empty') note = "Today's coins are all given out. New coins at 00:00 UTC.";
      if (r.coins === 'pool_empty') note = 'The game pool has no coins left.';
      if (r.coins === 'day_limit') note = "Today's limit for all players is reached. New coins at 00:00 UTC.";
      if (r.coins === 'low_balance') note = 'Hold 100 EGOC in this wallet to get coins.';
      if (r.coins === 'holding') note = 'Your coins are sent once this wallet has held 100 EGOC for 24 hours.';
      if (r.coins === 'too_small') note = 'Climb higher to earn coins: 10 m or more.';
      setCoins({ kind: 'counted', uegoc, note });
      if (uegoc) sound.solved();
    } catch (e) {
      if (!quiet && attemptRef.current === mine) setCoins({ kind: 'failed', why: message(e) });
    }
  }, [loadDay, loadTop, reload]);

  const finishRun = useCallback(() => {
    const run = runRef.current;
    runRef.current = null;
    if (!run) {
      setCoins({ kind: 'practice' });
      return;
    }
    sendRun(run, inputsRef.current.packed(), false);
  }, [sendRun]);

  const over = useCallback(() => {
    const g = gRef.current;
    const m = H.metres(g);
    setDeath(g.death);
    sound.crash();
    const record = m > best;
    setNewBest(record && m > 0);
    if (record) {
      setBest(m);
      saveHopBest(NET(), address, m);
    }
    setPhase('over');
    finishRun();
  }, [best, finishRun]);

  const overRef = useRef(over);
  overRef.current = over;

  useEffect(() => {
    let raf = 0;
    const frame = (now: number) => {
      raf = requestAnimationFrame(frame);
      if (phaseRef.current !== 'playing') {
        lastRef.current = 0;
        return;
      }
      const last = lastRef.current;
      lastRef.current = now;
      if (!last) {
        drawNow();
        return;
      }
      pendingRef.current += Math.min(0.25, (now - last) / 1000);
      const g = gRef.current;
      let died = false;
      let bounced = false;
      while (pendingRef.current >= H.DT && !died) {
        pendingRef.current -= H.DT;
        if (g.ticks % 2 === 0) heldRef.current = target();
        inputsRef.current.add(heldRef.current);
        for (const e of H.tick(g, heldRef.current)) {
          if (e === 'died') died = true;
          else if (e === 'bounce') bounced = true;
          else if (e === 'crumble') sound.crumble();
          else if (e === 'star') sound.shield();
          else if (e === 'shieldHit') sound.crumble();
        }
      }
      if (bounced && !died) sound.bounce();
      camRef.current = Math.max(camRef.current, g.y - viewH() * 0.42);
      drawNow();
      const m = H.metres(g);
      const shield = Math.ceil(H.shieldLeft(g) * 4) / 4;
      setHud(h => (h.metres === m && h.shield === shield ? h : { metres: m, shield }));
      const z = H.zoneAt(m);
      if (z.from > zoneRef.current) {
        zoneRef.current = z.from;
        sound.zone();
        setZone({ ...z, key: now });
      }
      if (died) overRef.current();
    };
    raf = requestAnimationFrame(frame);
    return () => cancelAnimationFrame(raf);
  }, [drawNow, target, viewH]);

  useEffect(() => {
    const c = canvasRef.current;
    if (!c || !cssW || !cssH) return;
    const dpr = window.devicePixelRatio || 1;
    c.width = Math.round(cssW * dpr);
    c.height = Math.round(cssH * dpr);
    camRef.current = Math.max(camRef.current, gRef.current.y - viewH() * 0.42);
    drawNow();
  }, [cssW, cssH, drawNow, viewH]);

  useEffect(() => {
    loadDay();
    loadTop();
    const t = setInterval(() => { loadTop(); loadDay(); }, 60_000);
    return () => {
      clearInterval(t);
      attemptRef.current += 1;
      timers.current.forEach(x => clearTimeout(x));
      const run = runRef.current;
      if (run && gRef.current.ticks > 0) {
        runRef.current = null;
        sendRun(run, inputsRef.current.packed(), true);
      }
    };
  }, []);

  const fetchSpare = useCallback(async () => {
    if (fetchingRef.current || !address) return;
    fetchingRef.current = true;
    try {
      const run = await invoke<HopRun>('game_hop_start');
      if (!run.run.startsWith('chain:')) spareRef.current = { run, address, at: Date.now() };
    } catch {
    } finally {
      fetchingRef.current = false;
    }
  }, [address]);

  useEffect(() => {
    fetchSpare();
  }, [fetchSpare]);

  const play = useCallback(async () => {
    if (phaseRef.current === 'starting') return;
    if (phaseRef.current === 'paused' && runRef.current) finishRun();
    setPhase('starting');
    const mine = ++attemptRef.current;
    setWaiting(false);
    setCoins(null);
    setRanks(null);
    setPracticeNote(null);
    setNewBest(false);
    setDeath(null);
    let seed: bigint = BigInt(Math.floor(Math.random() * 2 ** 53)) + 1n;
    let run: HopRun | null = null;
    const spare = spareRef.current;
    spareRef.current = null;
    if (address) {
      try {
        const last = lastRunRef.current?.address === address ? lastRunRef.current.run : null;
        const fresh = spare && spare.address === address && Date.now() - spare.at < 3_600_000 && follows(spare.run.run, last);
        let r: HopRun | null = fresh ? spare.run : null;
        for (let i = 0; !r && i < 15; i++) {
          if (i > 0) {
            setWaiting(true);
            await new Promise(done => setTimeout(done, 1000));
            if (attemptRef.current !== mine) return;
          }
          const next = await invoke<HopRun>('game_hop_start');
          if (attemptRef.current !== mine) return;
          if (follows(next.run, last)) r = next;
        }
        if (r) {
          seed = BigInt(r.seed);
          run = r;
          lastRunRef.current = { run: r.run, address };
        } else {
          setPracticeNote('the network has no new block yet. Try again in a moment.');
        }
      } catch (e) {
        if (attemptRef.current !== mine) return;
        const why = message(e);
        setPracticeNote(/not found/i.test(why) ? "the game server doesn't run Block Hop yet." : why);
      }
    } else {
      setPracticeNote('open a wallet to earn coins.');
    }
    setWaiting(false);
    runRef.current = run;
    setEarning(!!run);
    gRef.current = H.create(seed);
    inputsRef.current = new H.Inputs();
    camRef.current = 0;
    heldRef.current = null;
    pendingRef.current = 0;
    lastRef.current = 0;
    zoneRef.current = 0;
    setZone(null);
    setHud({ metres: 0, shield: 0 });
    camRef.current = Math.max(0, gRef.current.y - viewH() * 0.42);
    setPhase('playing');
    if (!run?.run.startsWith('chain:')) fetchSpare();
  }, [address, fetchSpare, finishRun, viewH]);

  const pause = useCallback(() => {
    if (phaseRef.current === 'starting') {
      attemptRef.current += 1;
      setWaiting(false);
      setPhase('ready');
      return;
    }
    if (phaseRef.current !== 'playing') return;
    keysRef.current = { left: false, right: false };
    setPhase('paused');
    drawNow();
  }, [drawNow]);

  const resume = useCallback(() => {
    if (phaseRef.current !== 'paused') return;
    lastRef.current = 0;
    setPhase('playing');
  }, []);

  useEffect(() => {
    const down = (e: KeyboardEvent) => {
      if (e.target instanceof HTMLInputElement || e.target instanceof HTMLTextAreaElement) return;
      const k = e.key.toLowerCase();
      if (k === 'arrowleft' || k === 'a') { keysRef.current.left = true; e.preventDefault(); }
      else if (k === 'arrowright' || k === 'd') { keysRef.current.right = true; e.preventDefault(); }
      else if (k === 'escape' || k === 'p') {
        if (topOpen) setTopOpen(false);
        else if (guideOpen) setGuideOpen(false);
        else if (phaseRef.current === 'playing' || phaseRef.current === 'starting') pause();
        else if (phaseRef.current === 'paused') resume();
      } else if (k === ' ' || k === 'enter') {
        e.preventDefault();
        if (phaseRef.current === 'playing') pause();
        else if (phaseRef.current === 'paused') resume();
        else if (phaseRef.current === 'ready' || phaseRef.current === 'over') play();
      }
    };
    const up = (e: KeyboardEvent) => {
      const k = e.key.toLowerCase();
      if (k === 'arrowleft' || k === 'a') keysRef.current.left = false;
      if (k === 'arrowright' || k === 'd') keysRef.current.right = false;
    };
    const blur = () => pause();
    const vis = () => { if (document.hidden) pause(); };
    window.addEventListener('keydown', down);
    window.addEventListener('keyup', up);
    window.addEventListener('blur', blur);
    document.addEventListener('visibilitychange', vis);
    return () => {
      window.removeEventListener('keydown', down);
      window.removeEventListener('keyup', up);
      window.removeEventListener('blur', blur);
      document.removeEventListener('visibilitychange', vis);
    };
  }, [pause, resume, play, topOpen, guideOpen]);

  const onMove = (e: React.MouseEvent) => {
    const c = canvasRef.current;
    if (!c) return;
    const rect = c.getBoundingClientRect();
    const x = ((e.clientX - rect.left) / rect.width) * H.WIDTH;
    mouseRef.current = Math.max(0, Math.min(H.WIDTH, Math.round(x)));
  };

  const me = day?.me || null;
  const earned = earnedOf(me);
  const capU = day?.cap_uegoc || 0;
  const leftU = day?.left_uegoc ?? day?.pot_uegoc ?? 0;
  const potU = day?.pot_uegoc || 0;
  const todayPlace = top?.me?.today || null;
  const everPlace = top?.me?.ever || null;
  const deathTitle = death === 'spikes' ? 'Smashed on spikes' : death === 'bar' ? 'Smashed on a bar' : fallTitle(gRef.current);

  const rule = (icon: string, text: string) => (
    <div className="flex gap-2.5 text-left">
      <span className="w-5 shrink-0 text-center">{icon}</span>
      <span className="text-[13px] leading-snug text-[#9fb8ab]">{text}</span>
    </div>
  );

  const guideBody = (
    <>
      <div className="text-2xl font-black text-white">Block Hop</div>
      <div className="flex flex-col gap-2 w-full">
        {rule('🖱️', 'Move the mouse left and right to steer, or hold ← → (A / D). The ball bounces on every block it lands on.')}
        {rule('🟥', 'The red line rises and takes the blocks below it. Keep climbing.')}
        {rule('⚠️', 'Spikes and spiked bars smash the ball.')}
        {rule('🟨', 'Gold blocks give one bounce, then break.')}
        {rule('⭐', "Catch a star: for 6 seconds spikes and bars can't hurt the ball, and bars it hits break.")}
        {rule('🏆', "Your best run goes on the top list, today and of all time. There's no top: climb as far as you can.")}
      </div>
      <Earnings
        off={day && !day.open ? `Coins are not open on ${day.net} yet. Runs still count for the top list.` : null}
        items={[
          { big: '1 EGOC', small: 'for every 100 m you climb' },
          { big: `${egoc(capU || 50_000_000, 0)} EGOC`, small: 'most a wallet can win a day, both games' },
          { big: '10 m', small: 'smallest run that pays (0.1 EGOC)' },
        ]}
        foot={`1 m = 1 point, ${day?.points_per_egoc ?? 100} points = 1 EGOC, sent when the run ends. A 300 m climb pays 3 EGOC. Your wallet needs at least ${egoc(day?.min_balance_uegoc ?? 100_000_000, 0)} EGOC. ${isMainnet() && !potU ? `Paid from the game pool${day?.ceiling_uegoc ? `, up to ${egoc(day.ceiling_uegoc, 0)} EGOC a day for all players` : ''}.` : `Same ${egoc(potU || 1_000_000_000, 0)} EGOC daily pot as Node Link.`}`}
      />
    </>
  );

  const card = (children: React.ReactNode, footer?: React.ReactNode) => (
    <div className="bh-fade absolute inset-0 z-20 flex items-center justify-center p-4" style={{ background: 'rgba(0,0,0,.6)' }}>
      <div className="bh-card w-full max-w-[330px] max-h-full flex flex-col">
        <div className="bh-scroll min-h-0 flex-1 overflow-y-auto p-5 flex flex-col items-center gap-3 text-center">{children}</div>
        {footer && <div className="shrink-0 px-5 pb-4 pt-3 border-t border-[#1f2e27] flex flex-col items-center gap-2 text-center">{footer}</div>}
      </div>
    </div>
  );

  return (
    <div className="bh-root h-full flex flex-col overflow-hidden px-4 py-3 text-[#e6f4ec]" style={{ background: 'radial-gradient(ellipse at 85% 0%, rgba(182,243,106,.07), transparent 45%), radial-gradient(ellipse at 10% 100%, rgba(255,122,102,.06), transparent 45%), #050806' }}>
      <style>{STYLES}</style>
      <div className="max-w-[1320px] w-full mx-auto flex-1 min-h-0 flex flex-col">
        <div className="shrink-0 flex flex-wrap items-center justify-between gap-2">
          <div className="leading-tight">
            <div className="text-[10px] tracking-[.3em] text-lime-300/80 font-semibold">ENDLESS CLIMB · {(day?.net || NET()).toUpperCase()}</div>
            <h1 className="text-xl font-black text-white">Block <span style={{ color: '#b6f36a' }}>Hop</span></h1>
          </div>
          <div className="flex flex-wrap items-stretch gap-2">
            <Stat label="BEST">👑 {best} m</Stat>
            <Stat label="TODAY">{todayPlace ? `${todayPlace.metres} m` : '-'}</Stat>
            <Stat label="RANK" onClick={() => { loadTop(); setTopOpen(true); }}>
              {todayPlace ? `#${todayPlace.rank}` : '-'} <span className="text-[11px] text-[#7d968a]">of {top?.players_today ?? 0}</span>
            </Stat>
            <Stat label="WON TODAY"><span className="text-lime-300">+{egoc(earned)}</span> <span className="text-[11px] text-[#7d968a]">EGOC</span></Stat>
            <button className="bh-ghost px-3 text-sm font-bold" title="How to play and what you can earn" onClick={() => { pause(); setGuideOpen(true); }}>?</button>
            <button className="bh-ghost px-3" title={muted ? 'Sound off' : 'Sound on'} onClick={() => { sound.setMuted(!muted); setMuted(!muted); }}>{muted ? '🔇' : '🔊'}</button>
          </div>
        </div>

        <div className="mt-2 flex-1 min-h-0 grid gap-3 grid-cols-1 lg:grid-cols-[minmax(0,1fr)_290px]">
          <div
            ref={boxRef}
            className="relative min-h-0 flex items-center justify-center"
            onMouseMove={onMove}
            onMouseLeave={() => { mouseRef.current = null; }}
            style={{ cursor: phase === 'playing' ? 'none' : 'default' }}
          >
            <div className="relative overflow-hidden rounded-[20px] border border-[#1f2e27] shadow-2xl" style={{ width: cssW || undefined, height: cssH || undefined }}>
              <canvas ref={canvasRef} style={{ width: cssW, height: cssH, display: 'block' }} />

              <div className="pointer-events-none absolute inset-x-0 top-0 flex items-start justify-between px-4 pt-3">
                <div className="text-3xl font-black text-white tabular-nums drop-shadow">{hud.metres} m</div>
                <div className="flex items-center gap-2">
                  {phase === 'playing' && !earning && <span className="text-[11px] font-black text-[#7d968a] border border-[#2a3b33] rounded-full px-2 py-0.5">Practice</span>}
                  <span className="text-xs font-bold text-[#f5d76e]">👑 {best} m</span>
                </div>
              </div>
              {phase === 'playing' && (
                <button className="absolute top-12 right-3 z-10 h-9 w-9 rounded-full bg-[#0d1411]/80 border border-[#2a3b33] text-[#cfe9d8] text-sm" style={{ cursor: 'pointer' }} title="Pause (Esc)" onClick={pause}>❚❚</button>
              )}
              {hud.shield > 0 && phase === 'playing' && (
                <div className={`pointer-events-none absolute left-4 top-14 rounded-full px-3 py-1 text-sm font-black text-[#070b09] ${hud.shield < 1.5 ? 'bh-blink' : ''}`} style={{ background: '#f5d76e' }}>
                  ★ Shield {Math.ceil(hud.shield)}s
                </div>
              )}
              {zone && phase === 'playing' && (
                <div key={zone.key} className="bh-zone pointer-events-none absolute inset-x-0 top-20 text-center">
                  <div className="text-2xl font-black text-white drop-shadow">{zone.name}</div>
                  <div className="text-xs font-bold text-[#9fb8ab]">{zone.from} m</div>
                </div>
              )}

              {phase === 'ready' && card(
                guideBody,
                <>
                  <button className="bh-btn w-full py-2.5" onClick={play}>Play</button>
                  <div className="text-[11px] text-[#5f786c]">Space to start · Esc to pause</div>
                </>
              )}
              {phase === 'starting' && card(<div className="py-4 text-[#9fb8ab]">{waiting ? 'Waiting for the next block…' : 'Starting…'}</div>)}
              {phase === 'paused' && card(
                <>
                  <div className="text-2xl font-black text-white">Paused</div>
                  <div className="text-[#9fb8ab]">{hud.metres} m so far</div>
                  <button className="bh-btn w-full py-2.5" onClick={resume}>Keep going</button>
                  <button className="text-sm font-bold text-[#9fb8ab] hover:text-white" onClick={play}>Start over</button>
                </>
              )}
              {phase === 'over' && card(
                <>
                  <div className="text-xl font-black text-center" style={{ color: '#ff7a66' }}>{deathTitle}</div>
                  <div className="text-5xl font-black text-white tabular-nums">{hud.metres} m</div>
                  {newBest ? <div className="text-sm font-black text-[#f5d76e]">👑 New best</div> : <div className="text-sm text-[#9fb8ab]">Best {best} m</div>}
                  {coins?.kind === 'sending' && <div className="text-sm text-[#9fb8ab]">Checking the run…</div>}
                  {coins?.kind === 'counted' && coins.uegoc && (
                    <div className="rounded-full px-4 py-2 font-black text-lime-200" style={{ background: 'linear-gradient(180deg, rgba(182,243,106,.22), rgba(94,234,212,.12))', border: '1px solid rgba(182,243,106,.55)' }}>
                      +{egoc(coins.uegoc)} EGOC to your wallet
                    </div>
                  )}
                  {coins?.kind === 'counted' && !coins.uegoc && <div className="text-xs text-[#9fb8ab]">{coins.note || 'This run earned no coins.'}</div>}
                  {coins?.kind === 'counted' && coins.uegoc && coins.note && <div className="text-xs text-[#9fb8ab]">{coins.note}</div>}
                  {coins?.kind === 'failed' && <div className="text-xs text-amber-300">The run wasn't counted: {coins.why}</div>}
                  {coins?.kind === 'practice' && <div className="text-xs text-[#5f786c]">{practiceNote ? `Practice run, no coins: ${practiceNote}` : 'Practice run, no coins.'}</div>}
                  {ranks?.today && (
                    <button className="text-sm font-bold text-[#f5d76e] hover:brightness-110" onClick={() => { loadTop(); setTopOpen(true); }}>
                      🏆 #{ranks.today.rank} today{ranks.ever ? ` · #${ranks.ever.rank} of all time` : ''}
                    </button>
                  )}
                  <button className="bh-btn w-full py-2.5" onClick={play}>Play again</button>
                </>
              )}
            </div>
          </div>

          <div className="hidden lg:flex min-h-0 flex-col gap-3">
            <div className="bh-panel p-4 shrink-0">
              <div className="text-[11px] tracking-[.2em] text-[#7d968a] font-semibold">COINS TODAY</div>
              <div className="mt-1 flex items-baseline gap-2">
                <span className="text-2xl font-black text-white tabular-nums">{egoc(earned)}</span>
                <span className="text-sm font-bold text-lime-300">of {egoc(capU, 0)} EGOC</span>
              </div>
              <div className="mt-2 h-1.5 rounded-full bg-[#17231d] overflow-hidden">
                <div className="h-full rounded-full" style={{ width: `${capU ? Math.min(100, (earned / capU) * 100) : 0}%`, background: 'linear-gradient(90deg,#5eead4,#b6f36a)' }} />
              </div>
              <div className="text-[11px] text-[#7d968a] mt-2 leading-snug">
                1 m = 1 point, 100 points = 1 EGOC after every run · shared with Node Link · {potU ? `${egoc(leftU)} of ${egoc(potU, 0)} EGOC left in today's pot` : `paid from the game pool${day?.ceiling_uegoc ? `, up to ${egoc(day.ceiling_uegoc, 0)} EGOC a day for all players` : ''}`}
              </div>
            </div>
            <div className="bh-panel p-4 flex-1 min-h-0 flex flex-col">
              <div className="shrink-0 flex items-center justify-between mb-2">
                <div className="text-[11px] tracking-[.2em] text-[#7d968a] font-semibold">TOP CLIMBERS</div>
                {everPlace && <div className="text-[11px] text-[#9fb8ab]">you #{everPlace.rank} all time</div>}
              </div>
              <TopList top={top} address={address} ever={ever} setEver={setEver} limit={50} />
            </div>
          </div>
        </div>
      </div>

      {guideOpen && (
        <div className="bh-fade fixed inset-0 z-40 flex items-center justify-center bg-black/70 backdrop-blur-sm p-6" onClick={() => setGuideOpen(false)}>
          <div className="bh-card w-full max-w-[380px] max-h-[90vh] flex flex-col" onClick={e => e.stopPropagation()}>
            <button className="absolute z-10 top-3 right-3 h-7 w-7 rounded-full bg-[#132019] border border-[#2a3b33] text-[#cfe9d8] text-xs" onClick={() => setGuideOpen(false)}>✕</button>
            <div className="bh-scroll min-h-0 flex-1 overflow-y-auto p-5 flex flex-col items-center gap-3 text-center">{guideBody}</div>
            <div className="shrink-0 px-5 pb-4 pt-3 border-t border-[#1f2e27]">
              <button className="bh-btn w-full py-2.5" onClick={() => setGuideOpen(false)}>Got it</button>
            </div>
          </div>
        </div>
      )}

      {topOpen && (
        <div className="bh-fade fixed inset-0 z-40 flex items-center justify-center bg-black/70 backdrop-blur-sm p-6" onClick={() => setTopOpen(false)}>
          <div className="bh-panel relative w-full max-w-sm h-[min(560px,80vh)] p-5 flex flex-col bh-rise" onClick={e => e.stopPropagation()}>
            <button className="absolute top-3 right-3 h-7 w-7 rounded-full bg-[#132019] border border-[#2a3b33] text-[#cfe9d8] text-xs" onClick={() => setTopOpen(false)}>✕</button>
            <div className="text-[11px] tracking-[.2em] text-lime-300/80 font-semibold">TOP 10 CLIMBERS</div>
            <div className="text-xs text-[#7d968a] mt-0.5 mb-3">Best run of each player · new day at 00:00 UTC</div>
            <TopList top={top} address={address} ever={ever} setEver={setEver} limit={10} />
          </div>
        </div>
      )}
    </div>
  );
};

const BlockHopPageForWallet: React.FC = () => {
  const address = useWallet().wallet?.address || '';
  const last = useRef(address);
  if (address) last.current = address;
  return <BlockHopPage key={last.current} />;
};

export default BlockHopPageForWallet;
