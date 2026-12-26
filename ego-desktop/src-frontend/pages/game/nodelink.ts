export interface Level {
  id: number;
  w: number;
  h: number;
  hub: number;
  tiles: number[];
  par: number;
}

export interface LevelScore {
  points: number;
  stars: number;
  taps: number;
}

export interface Payout {
  day: number;
  level?: number | null;
  game?: string;
  points: number;
  uegoc: number;
  status: string;
  hash: string | null;
}

export interface Me {
  address: string;
  rank?: number | null;
  points: number;
  streak: number;
  bonus_pct: number;
  est_uegoc: number;
  earned_uegoc?: number;
  cap_left_uegoc?: number;
  hold_until?: number | null;
  levels: Record<string, LevelScore>;
  reached?: number;
  history: Payout[];
}

export interface DayInfo {
  net: string;
  mode?: string;
  open: boolean;
  opens_at: number;
  day: number;
  ends_at: number;
  game_wallet: string;
  pot_uegoc: number;
  left_uegoc?: number;
  paid_uegoc?: number;
  ceiling_uegoc?: number;
  players_ever?: number;
  cap_uegoc: number;
  points_per_egoc?: number;
  min_balance_uegoc: number;
  players: number;
  total_points: number;
  level_rules?: string;
  level_count?: number;
  levels: Level[];
  me: Me | null;
  address?: string;
}

export interface Granted {
  uegoc: number;
  status: string;
}

export interface SolveResult {
  solved: boolean;
  taps: number;
  par: number;
  stars: number;
  points: number;
  improved: boolean;
  payout?: Granted | null;
  coins?: string | null;
  me: Me;
}

export interface Ranked {
  address: string;
  points: number;
  uegoc?: number;
}

export interface Top {
  day: number;
  top: Ranked[];
  yesterday: Ranked[];
}

const DIRS = [
  { bit: 1, dx: 0, dy: -1, back: 4 },
  { bit: 2, dx: 1, dy: 0, back: 8 },
  { bit: 4, dx: 0, dy: 1, back: 1 },
  { bit: 8, dx: -1, dy: 0, back: 2 },
];

export function rotate(m: number): number {
  return ((m << 1) | (m >> 3)) & 15;
}

export function turned(m: number, turns: number): number {
  let x = m;
  for (let k = ((turns % 4) + 4) % 4; k > 0; k--) x = rotate(x);
  return x;
}

export function degree(m: number): number {
  return (m & 1) + ((m >> 1) & 1) + ((m >> 2) & 1) + ((m >> 3) & 1);
}

function neighbor(i: number, d: number, w: number, h: number): number {
  const x = (i % w) + DIRS[d].dx;
  const y = Math.floor(i / w) + DIRS[d].dy;
  return x >= 0 && x < w && y >= 0 && y < h ? y * w + x : -1;
}

export function litFrom(tiles: number[], w: number, h: number, hub: number): number[] {
  const dist = new Array(tiles.length).fill(-1);
  dist[hub] = 0;
  const queue = [hub];
  for (let q = 0; q < queue.length; q++) {
    const i = queue[q];
    for (let d = 0; d < 4; d++) {
      if (!(tiles[i] & DIRS[d].bit)) continue;
      const j = neighbor(i, d, w, h);
      if (j < 0 || dist[j] >= 0 || !(tiles[j] & DIRS[d].back)) continue;
      dist[j] = dist[i] + 1;
      queue.push(j);
    }
  }
  return dist;
}

export function isSolved(tiles: number[], w: number, h: number, hub: number): boolean {
  for (let i = 0; i < tiles.length; i++) {
    for (let d = 0; d < 4; d++) {
      if (!(tiles[i] & DIRS[d].bit)) continue;
      const j = neighbor(i, d, w, h);
      if (j < 0 || !(tiles[j] & DIRS[d].back)) return false;
    }
  }
  return litFrom(tiles, w, h, hub).every(x => x >= 0);
}

export function starLimits(par: number): { three: number; two: number } {
  return { three: par + Math.max(4, Math.ceil(par / 2)), two: par + Math.max(8, par) };
}

export function starsFor(taps: number, par: number): number {
  const s = starLimits(par);
  if (taps <= s.three) return 3;
  if (taps <= s.two) return 2;
  return 1;
}

export function pointsFor(level: Level, stars: number, bonusPct: number): number {
  return Math.round(10 * level.tiles.length * [0, 1, 1.2, 1.5][stars] * (100 + bonusPct) / 100);
}

export function egoc(uegoc: number, digits = 2): string {
  return (uegoc / 1_000_000).toLocaleString('en-US', { maximumFractionDigits: digits });
}

export function shortAddr(a: string): string {
  return a.length > 14 ? `${a.slice(0, 6)}...${a.slice(-5)}` : a;
}

export function earnedOf(me: Me | null | undefined): number {
  return me ? (me.earned_uegoc ?? me.est_uegoc ?? 0) : 0;
}
