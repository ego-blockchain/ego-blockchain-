export const TICK_RATE = 120;
export const DT = 1.0 / 120.0;
export const WIDTH = 360;
export const BALL_R = 11;
const GRAVITY = 1900;
const BOUNCE = 940;
const MAX_SPEED_X = 470;
export const BAR_H = 6;
export const BLOCK_H = 12;
const GRACE_TICKS = 180;
const MAX_LAG = 620;
const FALL_DEPTH = 320;
export const UNITS_PER_METRE = 30;
export const FADE_TICKS = 54;
export const SHIELD_TICKS = 720;
export const STAR_R = 13;
const DRIFT = 0.9591894571091382;
const FOLLOW = 10.0 / 120.0;
const MAX_RISE = 110;

const MASK = (1n << 64n) - 1n;

export interface Rng {
  next(): bigint;
  double(low: number, high: number): number;
}

export function splitmix(seed: bigint | number | string): Rng {
  let state = BigInt.asUintN(64, BigInt(seed));
  return {
    next() {
      state = (state + 0x9E3779B97F4A7C15n) & MASK;
      let z = state;
      z = ((z ^ (z >> 30n)) * 0xBF58476D1CE4E5B9n) & MASK;
      z = ((z ^ (z >> 27n)) * 0x94D049BB133111EBn) & MASK;
      return z ^ (z >> 31n);
    },
    double(low: number, high: number) {
      const unit = Number(this.next() >> 11n) / 9007199254740992;
      return low + (high - low) * unit;
    },
  };
}

export type Kind = 'plain' | 'moving' | 'crumbling';
export type Death = 'spikes' | 'bar' | 'fell';
export type HopEvent = 'bounce' | 'crumble' | 'star' | 'shieldHit' | 'died';

export interface Block {
  id: number;
  x: number;
  y: number;
  w: number;
  kind: Kind;
  vx: number;
  spikes: [number, number] | null;
  fading: number | null;
}

export interface Bar {
  id: number;
  x0: number;
  x1: number;
  y: number;
  fading: number | null;
}

export interface Star {
  id: number;
  x: number;
  y: number;
}

export interface Game {
  rng: Rng;
  blocks: Block[];
  bars: Bar[];
  stars: Star[];
  nextId: number;
  lastBlock: Block;
  lastStar: number;
  frontier: number;
  x: number;
  y: number;
  vx: number;
  vy: number;
  floor: number;
  ticks: number;
  shieldUntil: number;
  death: Death | null;
  start: number;
  best: number;
  landed: number;
}

function difficulty(height: number) {
  return Math.min(1, Math.max(0, height) / 6000);
}

function riseSpeed(height: number) {
  return Math.min(MAX_RISE, 40 + Math.max(0, height) * 0.01);
}

function metresOf(climbed: number) {
  return climbed <= 0 ? 0 : Math.floor(climbed / UNITS_PER_METRE);
}

export function create(seed: bigint | number | string): Game {
  const first: Block = { id: 0, x: WIDTH / 2, y: 40, w: 150, kind: 'plain', vx: 0, spikes: null, fading: null };
  const y = first.y + BALL_R;
  const g: Game = {
    rng: splitmix(seed),
    blocks: [first],
    bars: [],
    stars: [],
    nextId: 1,
    lastBlock: first,
    lastStar: -Infinity,
    frontier: first.y,
    x: first.x,
    y,
    vx: 0,
    vy: BOUNCE,
    floor: -80,
    ticks: 0,
    shieldUntil: 0,
    death: null,
    start: y,
    best: y,
    landed: y,
  };
  generate(g, g.best + 1500);
  return g;
}

function addBar(g: Game, low: Block, high: Block, gap: number) {
  if (low.kind === 'moving' || high.kind === 'moving') return;
  const pad = BALL_R * 2 + 12;
  let a: [number, number] = [low.x - low.w / 2 - pad, low.x + low.w / 2 + pad];
  let b: [number, number] = [high.x - high.w / 2 - pad, high.x + high.w / 2 + pad];
  if (b[0] < a[0]) [a, b] = [b, a];
  const free: [number, number][] = [];
  let cursor = 0.0;
  for (const span of [a, b]) {
    if (span[0] > cursor) free.push([cursor, span[0]]);
    cursor = Math.max(cursor, span[1]);
  }
  if (cursor < WIDTH) free.push([cursor, WIDTH]);
  let room: [number, number] | null = null;
  for (const f of free) {
    if (room === null || f[1] - f[0] > room[1] - room[0]) room = f;
  }
  if (room === null || !(room[1] - room[0] >= 70)) return;
  const length = Math.min(room[1] - room[0], g.rng.double(70, 150));
  const x0 = g.rng.double(room[0], room[1] - length);
  g.bars.push({ id: g.nextId, x0, x1: x0 + length, y: low.y + gap * g.rng.double(0.4, 0.6), fading: null });
  g.nextId += 1;
}

function generate(g: Game, top: number) {
  while (g.frontier < top) {
    const below = g.lastBlock;
    const height = g.frontier - g.start;
    const d = difficulty(height);
    const gap = g.rng.double(72 + 34 * d, 112 + 48 * d);
    const y = g.frontier + gap;
    const w = Math.max(52, g.rng.double(66 - 14 * d, 108 - 26 * d));
    const x = g.rng.double(w / 2 + 4, WIDTH - w / 2 - 4);
    let kind: Kind = 'plain';
    const roll = g.rng.double(0, 1);
    if (height > 300 && roll < 0.08 + 0.27 * d) {
      kind = 'moving';
    } else if (height > 1200 && roll < 0.20 + 0.32 * d) {
      kind = 'crumbling';
    }
    let spikes: [number, number] | null = null;
    if (height > 500 && w >= 70 && kind !== 'crumbling') {
      if (g.rng.double(0, 1) < 0.12 + 0.26 * d) {
        const length = w * g.rng.double(0.3, 0.48);
        spikes = g.rng.double(0, 1) < 0.5 ? [0, length] : [w - length, w];
      }
    }
    const sign = g.rng.double(0, 1) < 0.5 ? -1 : 1;
    const speed = (40 + 90 * d) * sign;
    const block: Block = { id: g.nextId, x, y, w, kind, vx: kind === 'moving' ? speed : 0, spikes, fading: null };
    g.nextId += 1;
    if (below && height > 900) {
      if (g.rng.double(0, 1) < 0.10 + 0.22 * d) addBar(g, below, block, gap);
    }
    g.blocks.push(block);
    g.lastBlock = block;
    g.frontier = y;
    if (height > 400 && height - g.lastStar > 700) {
      if (g.rng.double(0, 1) < 0.09) {
        g.stars.push({ id: g.nextId, x, y: y + 75 });
        g.nextId += 1;
        g.lastStar = height;
      }
    }
  }
}

function hits(g: Game, bar: Bar) {
  const r = BALL_R;
  const nx = Math.max(bar.x0, Math.min(bar.x1, g.x));
  const ny = Math.max(bar.y - BAR_H / 2, Math.min(bar.y + BAR_H / 2, g.y));
  const dx = g.x - nx;
  const dy = g.y - ny;
  return dx * dx + dy * dy < r * r * 0.8;
}

export function tick(g: Game, target: number | null): HopEvent[] {
  const events: HopEvent[] = [];
  if (g.death !== null) return events;
  const r = BALL_R;
  const dt = DT;

  for (const b of g.blocks) {
    if (b.kind !== 'moving') continue;
    b.x = b.x + b.vx * dt;
    if (b.x - b.w / 2 < 0) {
      b.x = b.w / 2;
      b.vx = Math.abs(b.vx);
    }
    if (b.x + b.w / 2 > WIDTH) {
      b.x = WIDTH - b.w / 2;
      b.vx = -Math.abs(b.vx);
    }
  }

  if (target !== null) {
    const t = Math.max(0, Math.min(WIDTH, target));
    const wanted = Math.max(-MAX_SPEED_X, Math.min(MAX_SPEED_X, (t - g.x) * 6));
    g.vx = g.vx + (wanted - g.vx) * FOLLOW;
  } else {
    g.vx = g.vx * DRIFT;
  }
  g.x = g.x + g.vx * dt;
  if (g.x < r) { g.x = r; g.vx = 0; }
  if (g.x > WIDTH - r) { g.x = WIDTH - r; g.vx = 0; }

  const before = g.y - r;
  g.vy = g.vy - GRAVITY * dt;
  g.y = g.y + g.vy * dt;
  const after = g.y - r;
  const shielded = () => g.ticks < g.shieldUntil;

  if (g.vy < 0) {
    const i = g.blocks.findIndex(b => b.fading === null && before >= b.y && after <= b.y && Math.abs(g.x - b.x) <= b.w / 2 + r * 0.5);
    if (i >= 0) {
      const b = g.blocks[i];
      let smashed = false;
      let guarded = false;
      if (b.spikes) {
        const at = g.x - (b.x - b.w / 2);
        if (at >= b.spikes[0] - r * 0.4 && at <= b.spikes[1] + r * 0.4) {
          if (!shielded()) smashed = true;
          else guarded = true;
        }
      }
      if (smashed) {
        g.death = 'spikes';
        g.ticks += 1;
        events.push('died');
        return events;
      }
      g.y = b.y + r;
      g.vy = BOUNCE;
      g.landed = Math.max(g.landed, g.y);
      if (b.kind === 'crumbling') {
        b.fading = g.ticks;
        events.push('crumble');
      } else {
        events.push('bounce');
      }
      if (guarded) events.push('shieldHit');
      for (const o of g.blocks) if (o.y < b.y - 1 && o.fading === null) o.fading = g.ticks;
      for (const o of g.bars) if (o.y < b.y && o.fading === null) o.fading = g.ticks;
    }
  }

  for (const bar of g.bars) {
    if (bar.fading !== null || !hits(g, bar)) continue;
    if (shielded()) {
      bar.fading = g.ticks;
      events.push('shieldHit');
    } else {
      g.death = 'bar';
      g.ticks += 1;
      events.push('died');
      return events;
    }
  }

  const reach = (r + STAR_R) * (r + STAR_R);
  const s = g.stars.findIndex(st => {
    const dx = st.x - g.x;
    const dy = st.y - g.y;
    return dx * dx + dy * dy < reach;
  });
  if (s >= 0) {
    g.stars.splice(s, 1);
    g.shieldUntil = Math.max(g.shieldUntil, g.ticks) + SHIELD_TICKS;
    events.push('star');
  }

  g.best = Math.max(g.best, g.y);
  if (g.ticks >= GRACE_TICKS) g.floor = g.floor + riseSpeed(g.best - g.start) * dt;
  g.floor = Math.max(g.floor, g.best - MAX_LAG);

  const gone = g.ticks - FADE_TICKS;
  const keep = (o: { y: number; fading: number | null }) => !(o.y < g.floor - 20 || (o.fading !== null && o.fading < gone));
  g.blocks = g.blocks.filter(keep);
  g.bars = g.bars.filter(keep);
  g.stars = g.stars.filter(st => !(st.y < g.floor - 20));

  if (g.y < g.floor - r || g.y < g.landed - FALL_DEPTH) {
    g.death = 'fell';
    g.ticks += 1;
    events.push('died');
    return events;
  }
  generate(g, g.best + 1500);
  g.ticks += 1;
  return events;
}

export function metres(g: Game): number {
  return metresOf(g.landed - g.start);
}

export function shieldLeft(g: Game): number {
  return Math.max(0, g.shieldUntil - g.ticks) / TICK_RATE;
}

export class Inputs {
  runs: [number, number][] = [];
  ticks = 0;

  add(target: number | null) {
    const t = target === null ? -1 : target;
    this.ticks += 1;
    const last = this.runs[this.runs.length - 1];
    if (last && last[0] === t) last[1] += 1;
    else this.runs.push([t, 1]);
  }

  packed(): string {
    const out: number[] = [];
    for (const [target, count] of this.runs) {
      const t = target + 1;
      out.push(t & 0xff, (t >> 8) & 0xff);
      let c = count;
      while (c >= 0x80) {
        out.push((c & 0x7f) | 0x80);
        c = Math.floor(c / 128);
      }
      out.push(c);
    }
    let text = '';
    for (let i = 0; i < out.length; i += 0x8000) text += String.fromCharCode(...out.slice(i, i + 0x8000));
    return btoa(text);
  }
}

export function replay(seed: bigint | number | string, runs: [number, number][], maxTicks = Infinity): Game {
  const g = create(seed);
  for (const [target, count] of runs) {
    for (let k = 0; k < count; k++) {
      if (g.death !== null || g.ticks >= maxTicks) return g;
      tick(g, target < 0 ? null : target);
    }
  }
  return g;
}

export const ZONES = [
  { name: 'City', from: 0 },
  { name: 'Clouds', from: 40 },
  { name: 'Open sky', from: 120 },
  { name: 'Space', from: 250 },
];

export function zoneAt(m: number) {
  let z = ZONES[0];
  for (const x of ZONES) if (m >= x.from) z = x;
  return z;
}
