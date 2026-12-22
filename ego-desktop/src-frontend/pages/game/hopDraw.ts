import * as H from './blockhop';

export const C = {
  lime: '#b6f36a',
  limeDark: '#73b338',
  mint: '#5eead4',
  teal: '#14b8a6',
  gold: '#f5d76e',
  coral: '#ff7a66',
  ink: '#070b09',
  plum: '#5b2a6e',
};

type RGB = [number, number, number];

const STOPS: { m: number; top: RGB; bottom: RGB }[] = [
  { m: 0, top: [0.05, 0.09, 0.16], bottom: [0.13, 0.10, 0.17] },
  { m: 40, top: [0.08, 0.17, 0.31], bottom: [0.15, 0.25, 0.39] },
  { m: 120, top: [0.14, 0.08, 0.30], bottom: [0.25, 0.12, 0.36] },
  { m: 250, top: [0.01, 0.01, 0.04], bottom: [0.04, 0.03, 0.09] },
];

function css(c: RGB, alpha = 1) {
  return `rgba(${Math.round(c[0] * 255)},${Math.round(c[1] * 255)},${Math.round(c[2] * 255)},${alpha})`;
}

function sky(metres: number, top: boolean): string {
  const m = Math.max(0, metres);
  let i = 0;
  while (i + 1 < STOPS.length && STOPS[i + 1].m <= m) i++;
  const a = top ? STOPS[i].top : STOPS[i].bottom;
  if (i + 1 >= STOPS.length) return css(a);
  const b = top ? STOPS[i + 1].top : STOPS[i + 1].bottom;
  const t = Math.min(1, (m - STOPS[i].m) / (STOPS[i + 1].m - STOPS[i].m));
  return css([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]);
}

interface Building {
  x: number;
  w: number;
  h: number;
  windows: { x: number; y: number; a: number }[];
}

function row(seed: number, low: number, high: number, lit: boolean): Building[] {
  const rng = H.splitmix(seed);
  const out: Building[] = [];
  let x = -10;
  while (x < H.WIDTH + 10) {
    const w = rng.double(24, 50);
    const h = rng.double(low, high);
    const wr = H.splitmix(rng.next());
    const windows: Building['windows'] = [];
    if (lit) {
      for (let wy = 12; wy < h - 8; wy += 13) {
        for (let wx = 6; wx < w - 8; wx += 9) {
          if (wr.double(0, 1) < 0.28) windows.push({ x: x + wx, y: h - wy, a: wr.double(0.25, 0.7) });
        }
      }
    }
    out.push({ x, w, h, windows });
    x += w + rng.double(0, 6);
  }
  return out;
}

const BACK = row(11, 200, 480, false);
const FRONT = row(29, 110, 300, true);

const starTiles = new Map<number, { a: number; x: number; r: number; alpha: number }[]>();
const cloudTiles = new Map<number, { a: number; puffs: { x: number; w: number; h: number }[]; alpha: number }[]>();

function starTile(k: number) {
  let list = starTiles.get(k);
  if (list) return list;
  const tile = 600;
  const start = 90 * H.UNITS_PER_METRE;
  const base = k * tile;
  const rng = H.splitmix(BigInt(k) * 0x9E3779B9n + 7n);
  const count = Math.min(26, 3 + Math.floor(Math.max(0, base - start) / 260));
  list = [];
  for (let i = 0; i < count; i++) {
    const a = base + rng.double(0, tile);
    const x = rng.double(0, H.WIDTH);
    const r = rng.double(0.6, 1.8);
    const alpha = rng.double(0.25, 0.9);
    if (a > start) list.push({ a, x, r, alpha });
  }
  starTiles.set(k, list);
  return list;
}

function cloudTile(k: number) {
  let list = cloudTiles.get(k);
  if (list) return list;
  const tile = 420;
  const low = 25 * H.UNITS_PER_METRE;
  const high = 170 * H.UNITS_PER_METRE;
  const base = k * tile;
  const rng = H.splitmix(BigInt(k) * 0x517CC1n + 3n);
  list = [];
  for (let n = 0; n < 2; n++) {
    const a = base + rng.double(0, tile);
    const cx = rng.double(-30, H.WIDTH + 30);
    const w = rng.double(90, 170);
    const alpha = rng.double(0.05, 0.12);
    const puffs = [];
    for (let i = 0; i < 4; i++) {
      const pw = w * rng.double(0.45, 0.7);
      const ph = pw * rng.double(0.45, 0.6);
      const px = cx - w / 2 + (i * w) / 4 + rng.double(-6, 6);
      puffs.push({ x: px, w: pw, h: ph });
    }
    if (a > low && a < high) list.push({ a, puffs, alpha });
  }
  cloudTiles.set(k, list);
  return list;
}

function scenery(ctx: CanvasRenderingContext2D, W: number, Hh: number, s: number, cam: number) {
  const u = H.UNITS_PER_METRE;
  const viewH = Hh / s;
  const g = ctx.createLinearGradient(0, 0, 0, Hh);
  g.addColorStop(0, sky((cam + viewH) / u, true));
  g.addColorStop(1, sky(cam / u, false));
  ctx.fillStyle = g;
  ctx.fillRect(0, 0, W, Hh);
  const y = (a: number, f: number) => Hh - (a - cam) * f * s;

  {
    const f = 0.25;
    const first = Math.floor(cam / 600);
    const last = Math.ceil((cam + viewH / f) / 600);
    for (let k = Math.max(0, first); k <= last; k++) {
      for (const st of starTile(k)) {
        const py = y(st.a, f);
        if (py < -4 || py > Hh + 4) continue;
        ctx.fillStyle = `rgba(255,255,255,${st.alpha})`;
        ctx.beginPath();
        ctx.arc(st.x * s, py, st.r * s, 0, Math.PI * 2);
        ctx.fill();
      }
    }
  }

  const moon = { x: H.WIDTH * 0.78 * s, y: y(175 * u, 0.3) };
  if (moon.y > -60 * s && moon.y < Hh + 60 * s) {
    const r = 26 * s;
    const mg = ctx.createRadialGradient(moon.x - r * 0.4, moon.y - r * 0.4, 0, moon.x - r * 0.4, moon.y - r * 0.4, r * 1.6);
    mg.addColorStop(0, '#f2f2f2');
    mg.addColorStop(1, '#9e9e9e');
    ctx.fillStyle = mg;
    ctx.beginPath();
    ctx.arc(moon.x, moon.y, r, 0, Math.PI * 2);
    ctx.fill();
    ctx.fillStyle = 'rgba(128,128,128,0.35)';
    for (const [dx, dy, cr] of [[-0.3, 0.1, 0.22], [0.25, -0.2, 0.15], [0.1, 0.4, 0.12]]) {
      ctx.beginPath();
      ctx.arc(moon.x + dx * r, moon.y + dy * r, cr * r, 0, Math.PI * 2);
      ctx.fill();
    }
  }

  const planet = { x: H.WIDTH * 0.26 * s, y: y(265 * u, 0.3) };
  if (planet.y > -120 * s && planet.y < Hh + 120 * s) {
    const r = 62 * s;
    ctx.save();
    ctx.translate(planet.x, planet.y);
    ctx.rotate(-0.25);
    ctx.strokeStyle = 'rgba(245,215,110,0.45)';
    ctx.lineWidth = 5 * s;
    ctx.beginPath();
    ctx.ellipse(0, 0, r * 1.8, r * 0.38, 0, 0, Math.PI * 2);
    ctx.stroke();
    ctx.restore();
    const pg = ctx.createRadialGradient(planet.x - r * 0.4, planet.y - r * 0.5, 0, planet.x - r * 0.4, planet.y - r * 0.5, r * 1.7);
    pg.addColorStop(0, C.coral);
    pg.addColorStop(0.5, C.plum);
    pg.addColorStop(1, '#1f0f40');
    ctx.fillStyle = pg;
    ctx.beginPath();
    ctx.arc(planet.x, planet.y, r, 0, Math.PI * 2);
    ctx.fill();
  }

  {
    const f = 0.6;
    const first = Math.floor(cam / 420);
    const last = Math.ceil((cam + viewH / f) / 420);
    for (let k = Math.max(0, first); k <= last; k++) {
      for (const cl of cloudTile(k)) {
        const cy = y(cl.a, f);
        if (cy < -60 * s || cy > Hh + 60 * s) continue;
        ctx.fillStyle = `rgba(255,255,255,${cl.alpha})`;
        for (const p of cl.puffs) {
          ctx.beginPath();
          ctx.ellipse(p.x * s + (p.w * s) / 2, cy - p.h * s * 0.6 + (p.h * s) / 2, (p.w * s) / 2, (p.h * s) / 2, 0, 0, Math.PI * 2);
          ctx.fill();
        }
      }
    }
  }

  for (const [list, f, tone] of [[BACK, 0.35, '#141c2b'], [FRONT, 0.55, '#0d121c']] as [Building[], number, string][]) {
    if (y(0, f) <= -10) continue;
    for (const b of list) {
      const top = y(b.h, f);
      if (top >= Hh) continue;
      ctx.fillStyle = tone;
      ctx.fillRect(b.x * s, top, b.w * s, y(0, f) - top + 400 * s);
      for (const w of b.windows) {
        ctx.fillStyle = `rgba(245,215,110,${w.a})`;
        ctx.fillRect(w.x * s, y(w.y, f), 4 * s, 5 * s);
      }
    }
  }
}

function spikes(ctx: CanvasRenderingContext2D, x0: number, x1: number, y: number, up: boolean, s: number) {
  const w = 8 * s;
  const h = 9 * s * (up ? -1 : 1);
  const count = Math.max(1, Math.round((x1 - x0) / w));
  const each = (x1 - x0) / count;
  ctx.beginPath();
  for (let i = 0; i < count; i++) {
    const a = x0 + i * each;
    ctx.moveTo(a, y);
    ctx.lineTo(a + each / 2, y + h);
    ctx.lineTo(a + each, y);
    ctx.closePath();
  }
  ctx.fill();
}

function starPath(ctx: CanvasRenderingContext2D, cx: number, cy: number, r: number, turn: number) {
  ctx.beginPath();
  for (let i = 0; i < 10; i++) {
    const angle = (i * Math.PI) / 5 - Math.PI / 2 + turn;
    const d = i % 2 === 0 ? r : r * 0.45;
    const px = cx + Math.cos(angle) * d;
    const py = cy + Math.sin(angle) * d;
    if (i === 0) ctx.moveTo(px, py);
    else ctx.lineTo(px, py);
  }
  ctx.closePath();
}

function roundRect(ctx: CanvasRenderingContext2D, x: number, y: number, w: number, h: number, r: number) {
  const rr = Math.max(0, Math.min(r, w / 2, h / 2));
  ctx.beginPath();
  ctx.moveTo(x + rr, y);
  ctx.arcTo(x + w, y, x + w, y + h, rr);
  ctx.arcTo(x + w, y + h, x, y + h, rr);
  ctx.arcTo(x, y + h, x, y, rr);
  ctx.arcTo(x, y, x + w, y, rr);
  ctx.closePath();
}

export function drawHop(ctx: CanvasRenderingContext2D, W: number, Hh: number, g: H.Game, cam: number, target: number | null) {
  const s = W / H.WIDTH;
  const px = (x: number) => x * s;
  const py = (y: number) => Hh - (y - cam) * s;
  const time = g.ticks / H.TICK_RATE;

  scenery(ctx, W, Hh, s, cam);

  const step = H.UNITS_PER_METRE * 10;
  const base = 40 + H.BALL_R;
  let mark = Math.floor((cam - base) / step) * step + base;
  ctx.font = `bold ${Math.max(9, 10 * s)}px ui-rounded, system-ui, sans-serif`;
  ctx.textBaseline = 'alphabetic';
  while (py(mark) > -20) {
    if (mark > base) {
      const y = py(mark);
      ctx.strokeStyle = 'rgba(255,255,255,0.08)';
      ctx.lineWidth = 1;
      ctx.setLineDash([4, 6]);
      ctx.beginPath();
      ctx.moveTo(0, y);
      ctx.lineTo(W, y);
      ctx.stroke();
      ctx.setLineDash([]);
      ctx.fillStyle = 'rgba(255,255,255,0.35)';
      ctx.fillText(`${Math.round((mark - base) / H.UNITS_PER_METRE)} m`, 8, y - 5);
    }
    mark += step;
  }

  const fy = py(g.floor);
  if (fy < Hh) {
    const zg = ctx.createLinearGradient(0, fy, 0, Hh);
    zg.addColorStop(0, 'rgba(255,122,102,0.45)');
    zg.addColorStop(1, 'rgba(255,122,102,0.12)');
    ctx.fillStyle = zg;
    ctx.fillRect(0, fy, W, Hh - fy);
    ctx.strokeStyle = C.coral;
    ctx.lineWidth = 2.5;
    ctx.beginPath();
    ctx.moveTo(0, fy);
    ctx.lineTo(W, fy);
    ctx.stroke();
  }

  for (const bar of g.bars) {
    const y = py(bar.y);
    if (y < -20 || y > Hh + 20) continue;
    ctx.save();
    if (bar.fading !== null) ctx.globalAlpha = Math.max(0, 1 - (g.ticks - bar.fading) / H.FADE_TICKS);
    const h = H.BAR_H * s;
    ctx.fillStyle = C.coral;
    roundRect(ctx, px(bar.x0), y - h / 2, px(bar.x1) - px(bar.x0), h, h / 2);
    ctx.fill();
    spikes(ctx, px(bar.x0), px(bar.x1), y - h / 2, true, s);
    spikes(ctx, px(bar.x0), px(bar.x1), y + h / 2, false, s);
    ctx.restore();
  }

  for (const star of g.stars) {
    const cx = px(star.x);
    const cy = py(star.y);
    if (cy < -30 || cy > Hh + 30) continue;
    const pulse = 1 + 0.12 * Math.sin(time * 5 + star.id);
    const r = H.STAR_R * s * pulse;
    const glow = ctx.createRadialGradient(cx, cy, 0, cx, cy, r * 2);
    glow.addColorStop(0, 'rgba(245,215,110,0.45)');
    glow.addColorStop(1, 'rgba(245,215,110,0)');
    ctx.fillStyle = glow;
    ctx.beginPath();
    ctx.arc(cx, cy, r * 2, 0, Math.PI * 2);
    ctx.fill();
    ctx.fillStyle = C.gold;
    starPath(ctx, cx, cy, r, time * 0.8);
    ctx.fill();
    ctx.fillStyle = 'rgba(255,255,255,0.7)';
    starPath(ctx, cx, cy, r * 0.45, time * 0.8);
    ctx.fill();
  }

  for (const b of g.blocks) {
    let top = py(b.y);
    if (top < -30 || top > Hh + 10) continue;
    ctx.save();
    let inset = 0;
    if (b.fading !== null) {
      const t = Math.min(1, (g.ticks - b.fading) / H.FADE_TICKS);
      ctx.globalAlpha = Math.max(0, 1 - t);
      inset = t * b.w * 0.2 * s;
      top += t * t * 18 * s;
    }
    const left = px(b.x - b.w / 2) + inset;
    const width = px(b.w) - inset * 2;
    const height = H.BLOCK_H * s;
    roundRect(ctx, left, top, width, height, 4 * s);
    if (b.kind === 'plain') {
      const bg = ctx.createLinearGradient(0, top, 0, top + height);
      bg.addColorStop(0, C.lime);
      bg.addColorStop(1, C.limeDark);
      ctx.fillStyle = bg;
      ctx.fill();
    } else if (b.kind === 'moving') {
      const bg = ctx.createLinearGradient(0, top, 0, top + height);
      bg.addColorStop(0, C.mint);
      bg.addColorStop(1, C.teal);
      ctx.fillStyle = bg;
      ctx.fill();
    } else {
      ctx.fillStyle = 'rgba(245,215,110,0.85)';
      ctx.fill();
      ctx.strokeStyle = 'rgba(7,11,9,0.6)';
      ctx.lineWidth = 1.2;
      ctx.setLineDash([3, 3]);
      ctx.stroke();
      ctx.setLineDash([]);
    }
    if (b.spikes) {
      ctx.fillStyle = C.coral;
      spikes(ctx, px(b.x - b.w / 2 + b.spikes[0]), px(b.x - b.w / 2 + b.spikes[1]), top, true, s);
    }
    ctx.restore();
  }

  const cx = px(g.x);
  const cy = py(g.y);
  const r = H.BALL_R * s;

  if (target !== null && g.death === null) {
    const tx = px(Math.max(0, Math.min(H.WIDTH, target)));
    ctx.strokeStyle = 'rgba(182,243,106,0.25)';
    ctx.lineWidth = 1;
    ctx.setLineDash([2, 5]);
    ctx.beginPath();
    ctx.moveTo(tx, cy - r * 2.2);
    ctx.lineTo(tx, cy + r * 2.2);
    ctx.stroke();
    ctx.setLineDash([]);
  }

  const left = H.shieldLeft(g);
  if (left > 0) {
    const on = left > 1.5 || Math.floor(left * 8) % 2 === 0;
    const ring = r * 1.75;
    const sg = ctx.createRadialGradient(cx, cy, r, cx, cy, ring * 1.4);
    sg.addColorStop(0, `rgba(245,215,110,${on ? 0.4 : 0.15})`);
    sg.addColorStop(1, 'rgba(245,215,110,0)');
    ctx.fillStyle = sg;
    ctx.beginPath();
    ctx.arc(cx, cy, ring * 1.4, 0, Math.PI * 2);
    ctx.fill();
    ctx.strokeStyle = `rgba(245,215,110,${on ? 1 : 0.35})`;
    ctx.lineWidth = 3 * s;
    ctx.lineCap = 'round';
    ctx.beginPath();
    ctx.arc(cx, cy, ring, -Math.PI / 2, -Math.PI / 2 + Math.PI * 2 * ((left * H.TICK_RATE) / H.SHIELD_TICKS));
    ctx.stroke();
    ctx.lineCap = 'butt';
  }
  const halo = ctx.createRadialGradient(cx, cy, r * 0.6, cx, cy, r * 1.9);
  halo.addColorStop(0, 'rgba(182,243,106,0.35)');
  halo.addColorStop(1, 'rgba(182,243,106,0)');
  ctx.fillStyle = halo;
  ctx.beginPath();
  ctx.arc(cx, cy, r * 1.9, 0, Math.PI * 2);
  ctx.fill();
  const ball = ctx.createRadialGradient(cx - r * 0.35, cy - r * 0.35, 0, cx - r * 0.35, cy - r * 0.35, r * 1.4);
  ball.addColorStop(0, '#ffffff');
  ball.addColorStop(0.5, C.lime);
  ball.addColorStop(1, '#5c9e29');
  ctx.fillStyle = ball;
  ctx.beginPath();
  ctx.arc(cx, cy, r, 0, Math.PI * 2);
  ctx.fill();
}
