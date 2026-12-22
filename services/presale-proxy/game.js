const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const https = require('https');

const UEGOC = 1_000_000;
const DAY_MS = 86_400_000;
const GRACE_MS = 120_000;
const CLOSE_AFTER_MS = 300_000;
const RESEND_MS = 10 * 60_000;
const SIZES = [[4, 4], [5, 5], [5, 5], [5, 6], [6, 6], [6, 7], [6, 8], [7, 8], [7, 8], [7, 9]];
const STAR_FACTOR = [0, 1, 1.2, 1.5];
const BONUS_PER_DAY = 10;
const MAX_BONUS_DAYS = 5;
const KEEP_DAYS = 30;
const SOLVES_PER_MINUTE = 60;
const SOLVES_PER_DAY = 600;
const SENDS_PER_TICK = 25;
const MIN_PAYOUT = 10_000;
const NETS = ['testnet', 'mainnet'];
const CHAIN_ID = { testnet: 1, mainnet: 0 };
const GATEWAY_BUCKET = 100;
const GATEWAY_REFILL = 5;
const GATEWAY_COST = { 'tx.submit': 20 };
const GATEWAY_MAX = 3;
const GATEWAY_LIST_MS = 10 * 60_000;
const GATEWAY_TIMEOUT_MS = 15_000;

const DIRS = [
  { bit: 1, dx: 0, dy: -1, back: 4 },
  { bit: 2, dx: 1, dy: 0, back: 8 },
  { bit: 4, dx: 0, dy: 1, back: 1 },
  { bit: 8, dx: -1, dy: 0, back: 2 },
];

function rotate(m) {
  return ((m << 1) | (m >> 3)) & 15;
}

function degree(m) {
  return (m & 1) + ((m >> 1) & 1) + ((m >> 2) & 1) + ((m >> 3) & 1);
}

function neighbor(i, d, w, h) {
  const x = (i % w) + DIRS[d].dx;
  const y = Math.floor(i / w) + DIRS[d].dy;
  return x >= 0 && x < w && y >= 0 && y < h ? y * w + x : -1;
}

function makeRand(label) {
  let counter = 0;
  let block = Buffer.alloc(0);
  let at = 0;
  return {
    below(n) {
      if (at + 4 > block.length) {
        block = crypto.createHash('sha256').update(`${label}/${counter++}`).digest();
        at = 0;
      }
      const v = block.readUInt32LE(at);
      at += 4;
      return v % n;
    },
  };
}

function lit(tiles, w, h, hub) {
  const on = new Array(tiles.length).fill(false);
  const stack = [hub];
  on[hub] = true;
  while (stack.length) {
    const i = stack.pop();
    for (let d = 0; d < 4; d++) {
      if (!(tiles[i] & DIRS[d].bit)) continue;
      const j = neighbor(i, d, w, h);
      if (j < 0 || on[j] || !(tiles[j] & DIRS[d].back)) continue;
      on[j] = true;
      stack.push(j);
    }
  }
  return on;
}

function solved(tiles, w, h, hub) {
  for (let i = 0; i < tiles.length; i++) {
    for (let d = 0; d < 4; d++) {
      if (!(tiles[i] & DIRS[d].bit)) continue;
      const j = neighbor(i, d, w, h);
      if (j < 0 || !(tiles[j] & DIRS[d].back)) return false;
    }
  }
  return lit(tiles, w, h, hub).every(Boolean);
}

function tapsBetween(from, to) {
  let m = from;
  for (let k = 0; k < 4; k++) {
    if (m === to) return k;
    m = rotate(m);
  }
  return 0;
}

function makeLevel(label, w, h) {
  const rand = makeRand(label);
  const n = w * h;
  const hub = Math.floor(h / 2) * w + Math.floor(w / 2);
  const answer = new Array(n).fill(0);
  const inTree = new Array(n).fill(false);
  inTree[hub] = true;
  let frontier = [];
  const grow = c => {
    for (let d = 0; d < 4; d++) {
      const t = neighbor(c, d, w, h);
      if (t >= 0 && !inTree[t]) frontier.push([c, d]);
    }
  };
  grow(hub);
  for (let count = 1; count < n; count++) {
    frontier = frontier.filter(([c, d]) => !inTree[neighbor(c, d, w, h)]);
    const low = frontier.filter(([c]) => degree(answer[c]) < 3);
    const pool = low.length ? low : frontier;
    const [c, d] = pool[rand.below(pool.length)];
    const t = neighbor(c, d, w, h);
    answer[c] |= DIRS[d].bit;
    answer[t] |= DIRS[d].back;
    inTree[t] = true;
    grow(t);
  }
  let tiles;
  do {
    tiles = answer.map(m => {
      let x = m;
      for (let k = rand.below(4); k > 0; k--) x = rotate(x);
      return x;
    });
  } while (solved(tiles, w, h, hub));
  const par = tiles.reduce((s, m, i) => s + tapsBetween(m, answer[i]), 0);
  return { w, h, hub, tiles, par, answer };
}

function publicLevel({ answer, ...rest }) {
  return rest;
}

function levelsFor(net, day) {
  return SIZES.map(([w, h], i) => ({ id: i, ...makeLevel(`ego/nodelink/v2/${net}/${day}/${i}`, w, h) }));
}

function replay(level, moves) {
  const n = level.tiles.length;
  if (!Array.isArray(moves) || moves.length === 0 || moves.length > n * 4 + 200) return null;
  const tiles = level.tiles.slice();
  for (const i of moves) {
    if (!Number.isInteger(i) || i < 0 || i >= n) return null;
    tiles[i] = rotate(tiles[i]);
  }
  return solved(tiles, level.w, level.h, level.hub) ? moves.length : null;
}

function starLimits(par) {
  return { three: par + Math.max(4, Math.ceil(par / 2)), two: par + Math.max(8, par) };
}

function starsFor(taps, par) {
  const s = starLimits(par);
  if (taps <= s.three) return 3;
  if (taps <= s.two) return 2;
  return 1;
}

function pointsFor(level, stars, bonusPct) {
  return Math.round(10 * level.tiles.length * STAR_FACTOR[stars] * (100 + bonusPct) / 100);
}

function dayOf(ms) {
  return Math.floor(ms / DAY_MS);
}

function share(pot, points, total, cap) {
  if (total <= 0 || points <= 0) return 0;
  return Math.min(cap, Math.floor(Number((BigInt(pot) * BigInt(points)) / BigInt(total))));
}

function emptyState() {
  return { days: {}, players: {}, last_nonce: 0 };
}

function loadState(file) {
  try {
    return { ...emptyState(), ...JSON.parse(fs.readFileSync(file, 'utf8')) };
  } catch {
    return emptyState();
  }
}

function saveState(file, state) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  const tmp = `${file}.tmp`;
  fs.writeFileSync(tmp, JSON.stringify(state));
  fs.renameSync(tmp, file);
}

function jsonRpc(url) {
  return async (method, params) => {
    const res = await fetch(url, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ jsonrpc: '2.0', id: 1, method, params }),
    });
    const j = await res.json();
    if (j.error) throw new Error(j.error.message || `${method} failed`);
    return j.result;
  };
}

function pinnedPost(endpoint, pin, body, timeoutMs) {
  return new Promise((resolve, reject) => {
    const u = new URL(endpoint);
    const data = Buffer.from(JSON.stringify(body));
    const req = https.request({
      hostname: u.hostname,
      port: u.port || 443,
      path: u.pathname + u.search,
      method: 'POST',
      agent: false,
      rejectUnauthorized: false,
      headers: { 'Content-Type': 'application/json', 'Content-Length': data.length },
      timeout: timeoutMs,
    }, res => {
      const cert = res.socket.getPeerCertificate();
      const fp = String((cert && cert.fingerprint256) || '').replace(/:/g, '').toLowerCase();
      if (fp !== pin) {
        req.destroy();
        reject(new Error('gateway certificate does not match its announcement'));
        return;
      }
      const chunks = [];
      let size = 0;
      res.on('data', c => {
        size += c.length;
        if (size > 1 << 20) req.destroy(new Error('gateway reply too large'));
        else chunks.push(c);
      });
      res.on('end', () => {
        try {
          resolve(JSON.parse(Buffer.concat(chunks).toString('utf8')));
        } catch (_) {
          reject(new Error(`gateway answered HTTP ${res.statusCode} without JSON`));
        }
      });
      res.on('error', reject);
    });
    req.on('timeout', () => req.destroy(new Error('gateway timed out')));
    req.on('error', reject);
    req.end(data);
  });
}

function limiter(size, refill, wait) {
  const buckets = new Map();
  return async function take(key, cost) {
    for (;;) {
      const now = Date.now();
      const b = buckets.get(key) || { tokens: size, at: now };
      b.tokens = Math.min(size, b.tokens + ((now - b.at) / 1000) * refill);
      b.at = now;
      buckets.set(key, b);
      if (b.tokens >= cost) {
        b.tokens -= cost;
        return;
      }
      await wait(Math.ceil(((cost - b.tokens) / refill) * 1000));
    }
  };
}

function gatewayRpc(listUrl, chainId, opts = {}) {
  const post = opts.post || pinnedPost;
  const list = opts.list || (async () => {
    const res = await fetch(listUrl, { signal: AbortSignal.timeout(GATEWAY_TIMEOUT_MS) });
    if (!res.ok) throw new Error(`gateway list answered HTTP ${res.status}`);
    return (await res.json()).gateways || [];
  });
  const take = limiter(GATEWAY_BUCKET, GATEWAY_REFILL, opts.wait || (ms => new Promise(r => setTimeout(r, ms))));
  let known = [];
  let listedAt = 0;

  async function gateways() {
    if (!known.length || Date.now() - listedAt > GATEWAY_LIST_MS) {
      try {
        const fresh = (await list()).filter(g => g && /^https:\/\//.test(g.endpoint || '') && /^[0-9a-f]{64}$/.test(g.cert_sha256 || ''));
        if (fresh.length) {
          known = fresh.slice(0, GATEWAY_MAX);
          listedAt = Date.now();
        }
      } catch (e) {
        if (!known.length) throw e;
      }
    }
    if (!known.length) throw new Error('no gateway is listed');
    return known;
  }

  async function call(g, method, params) {
    await take(g.endpoint, GATEWAY_COST[method] || 1);
    const j = await post(g.endpoint, g.cert_sha256, { jsonrpc: '2.0', id: 1, method, params }, GATEWAY_TIMEOUT_MS);
    if (j && j.error) throw new Error(j.error.message || `${method} failed`);
    if (!j || j.result === undefined) throw new Error(`${method} gave no result`);
    return j.result;
  }

  return async (method, params) => {
    const all = await Promise.allSettled((await gateways()).map(g => call(g, method, params)));
    let ok = all.filter(r => r.status === 'fulfilled').map(r => r.value);
    if (method === 'wallet.getNonce') ok = ok.filter(r => Number(r.chain_id) === chainId);
    if (!ok.length) {
      const bad = all.find(r => r.status === 'rejected');
      throw new Error(bad ? String(bad.reason.message || bad.reason) : `no gateway answered ${method} for chain ${chainId}`);
    }
    if (method === 'wallet.getNonce') {
      return {
        chain_id: chainId,
        last_confirmed: Math.min(...ok.map(r => Number(r.last_confirmed) || 0)),
        next: Math.max(...ok.map(r => Number(r.next) || 1)),
        fee_uegoc: Math.max(...ok.map(r => Number(r.fee_uegoc) || 0)),
        tx_version: Math.max(...ok.map(r => Number(r.tx_version) || 0)) || undefined,
      };
    }
    if (method === 'wallet.getBalance') return { uegoc: Math.min(...ok.map(r => Number(r.uegoc) || 0)) };
    return ok[0];
  };
}

function settings(env) {
  const out = {};
  for (const net of NETS) {
    const up = net.toUpperCase();
    out[net] = {
      seedHex: String(env[`GAME_SEED_${up}`] || '').trim().toLowerCase(),
      potUegoc: Math.round(Number(env[`GAME_POT_EGOC_${up}`] || (net === 'testnet' ? 1000 : 0)) * UEGOC),
      capPct: Number(env[`GAME_CAP_PCT_${up}`] || 5),
      minBalanceUegoc: Math.round(Number(env[`GAME_MIN_BALANCE_EGOC_${up}`] || 100) * UEGOC),
      rpcUrl: String(env[`GAME_RPC_${up}`] || ''),
      gatewaysUrl: String(env[`GAME_GATEWAYS_${up}`] || (net === 'testnet' ? 'https://rpc.egoblockchain.com/gateways' : 'https://rpc-mainnet.egoblockchain.com/gateways')),
      opensAt: Number(env[`GAME_OPENS_AT_${up}`] || 0) * 1000,
    };
  }
  return out;
}

function createGame(opts = {}) {
  const env = opts.env || process.env;
  const dir = opts.dataDir || env.GAME_DATA || '/home/ubuntu/ego-payments/game';
  const signer = opts.signer || require('./game-signer.cjs');
  const clock = opts.now || (() => Date.now());
  const cfg = settings(env);
  const nets = {};
  for (const net of NETS) {
    const c = cfg[net];
    const file = path.join(dir, `${net}.json`);
    const on = /^[0-9a-f]{64}$/.test(c.seedHex) && c.potUegoc > 0;
    nets[net] = {
      ...c,
      on,
      file,
      state: loadState(file),
      address: on ? signer.gameAddress(c.seedHex, net) : '',
      rpc: (opts.rpc && opts.rpc[net]) || (c.rpcUrl ? jsonRpc(c.rpcUrl) : gatewayRpc(c.gatewaysUrl, CHAIN_ID[net])),
      levels: new Map(),
      busy: false,
    };
    if (on) console.log(`Game ${net}: wallet ${nets[net].address}, pot ${c.potUegoc / UEGOC} EGOC a day`);
  }
  const recent = new Map();
  let dirty = new Set();
  let flushTimer = null;

  function flush() {
    if (flushTimer) clearTimeout(flushTimer);
    flushTimer = null;
    for (const net of dirty) saveState(nets[net].file, nets[net].state);
    dirty = new Set();
  }

  function touch(net) {
    dirty.add(net);
    if (!flushTimer) flushTimer = setTimeout(flush, 1000);
  }

  function levels(net, day) {
    const n = nets[net];
    if (!n.levels.has(day)) {
      n.levels.set(day, levelsFor(net, day));
      for (const d of n.levels.keys()) if (d < day - 1) n.levels.delete(d);
    }
    return n.levels.get(day);
  }

  function streak(n, address, day) {
    const played = new Set((n.state.players[address] || {}).played || []);
    let s = 0;
    while (played.has(day - 1 - s)) s++;
    return s;
  }

  function bonusPct(n, address, day) {
    return Math.min(streak(n, address, day), MAX_BONUS_DAYS) * BONUS_PER_DAY;
  }

  function dayTotals(n, day) {
    const scores = (n.state.days[day] || {}).scores || {};
    const totals = {};
    let sum = 0;
    for (const [addr, lv] of Object.entries(scores)) {
      const p = Object.values(lv).reduce((s, x) => s + x.points, 0);
      totals[addr] = p;
      sum += p;
    }
    return { totals, sum };
  }

  function cap(n) {
    return Math.floor(n.potUegoc * n.capPct / 100);
  }

  function history(n, address) {
    const out = [];
    for (const [d, day] of Object.entries(n.state.days)) {
      if (!day.plan) continue;
      const p = day.plan.payouts.find(x => x.address === address);
      const mine = ((day.scores || {})[address]) ? Object.values(day.scores[address]).reduce((s, x) => s + x.points, 0) : 0;
      if (!p && !mine) continue;
      const why = (day.plan.low || []).includes(address) ? 'low_balance' : day.plan.reason === 'unfunded' ? 'unfunded' : 'too_small';
      out.push({
        day: Number(d),
        points: mine,
        uegoc: p ? p.uegoc : 0,
        status: p ? p.status : why,
        hash: p && p.status === 'paid' ? p.hash : null,
      });
    }
    return out.sort((a, b) => b.day - a.day).slice(0, 14);
  }

  function me(net, address, day) {
    const n = nets[net];
    const scores = (((n.state.days[day] || {}).scores || {})[address]) || {};
    const { totals, sum } = dayTotals(n, day);
    const points = totals[address] || 0;
    return {
      address,
      points,
      streak: streak(n, address, day),
      bonus_pct: bonusPct(n, address, day),
      est_uegoc: share(n.potUegoc, points, sum, cap(n)),
      levels: scores,
      history: history(n, address),
    };
  }

  function dayInfo(net, address) {
    const n = nets[net];
    const now = clock();
    const day = dayOf(now);
    const { totals, sum } = dayTotals(n, day);
    return {
      net,
      open: n.on && now >= n.opensAt,
      opens_at: Math.floor(n.opensAt / 1000),
      day,
      ends_at: Math.floor(((day + 1) * DAY_MS) / 1000),
      game_wallet: n.address,
      pot_uegoc: n.potUegoc,
      cap_uegoc: cap(n),
      min_balance_uegoc: n.minBalanceUegoc,
      players: Object.keys(totals).length,
      total_points: sum,
      levels: levels(net, day).map(publicLevel),
      me: address ? me(net, address, day) : null,
    };
  }

  function limited(ip, now) {
    const list = (recent.get(ip) || []).filter(t => now - t < 60_000);
    if (list.length >= SOLVES_PER_MINUTE) return true;
    list.push(now);
    recent.set(ip, list);
    if (recent.size > 10_000) recent.clear();
    return false;
  }

  function solve(body, ip) {
    const net = NETS.includes(body.net) ? body.net : 'testnet';
    const n = nets[net];
    const now = clock();
    if (!n.on || now < n.opensAt) return { code: 403, body: { error: 'Node Link is not open on this network yet' } };
    const address = String(body.address || '').trim();
    if (!signer.validAddress(address, net)) return { code: 400, body: { error: 'That is not a wallet address on this network' } };
    const day = Number(body.day);
    if (day !== dayOf(now) && !(day === dayOf(now) - 1 && now - dayOf(now) * DAY_MS < GRACE_MS)) {
      return { code: 409, body: { error: 'That day is over. Today has new levels.' } };
    }
    if (limited(ip, now)) return { code: 429, body: { error: 'Too fast, wait a minute' } };
    const level = levels(net, day)[Number(body.level)];
    if (!level) return { code: 400, body: { error: 'No such level' } };
    const taps = replay(level, body.moves);
    if (taps === null) return { code: 400, body: { error: 'Those moves do not connect every node' } };
    const days = n.state.days;
    days[day] = days[day] || { scores: {}, solves: {} };
    const dd = days[day];
    dd.solves = dd.solves || {};
    dd.solves[address] = (dd.solves[address] || 0) + 1;
    if (dd.solves[address] > SOLVES_PER_DAY) return { code: 429, body: { error: 'That is enough solves for today' } };
    const stars = starsFor(taps, level.par);
    const points = pointsFor(level, stars, bonusPct(n, address, day));
    dd.scores[address] = dd.scores[address] || {};
    const best = dd.scores[address][level.id];
    const improved = !best || points > best.points;
    if (improved) dd.scores[address][level.id] = { points, stars, taps };
    const pl = n.state.players[address] || { played: [] };
    if (!pl.played.includes(day)) pl.played = pl.played.concat(day).filter(d => d > day - KEEP_DAYS);
    n.state.players[address] = pl;
    touch(net);
    return { code: 200, body: { solved: true, taps, par: level.par, stars, points, improved, me: me(net, address, day) } };
  }

  function top(net) {
    const n = nets[net];
    const today = dayOf(clock());
    const { totals } = dayTotals(n, today);
    const list = Object.entries(totals).sort((a, b) => b[1] - a[1]).slice(0, 20).map(([address, points]) => ({ address, points }));
    const y = n.state.days[today - 1];
    const yesterday = y && y.plan ? y.plan.payouts.slice().sort((a, b) => b.uegoc - a.uegoc).slice(0, 10).map(p => ({ address: p.address, points: p.points, uegoc: p.uegoc })) : [];
    return { day: today, top: list, yesterday };
  }

  async function plan(net, day) {
    const n = nets[net];
    const dd = n.state.days[day];
    const { totals } = dayTotals(n, day);
    const info = await n.rpc('wallet.getNonce', { address: n.address });
    if (Number(info.chain_id) !== CHAIN_ID[net]) throw new Error(`the ${net} RPC answers for chain ${info.chain_id}`);
    const eligible = [];
    const low = [];
    for (const [address, points] of Object.entries(totals).sort((a, b) => (a[0] < b[0] ? -1 : 1))) {
      if (points <= 0) continue;
      const bal = await n.rpc('wallet.getBalance', { address });
      if (Number(bal.uegoc) >= n.minBalanceUegoc) eligible.push([address, points]);
      else low.push(address);
    }
    const sum = eligible.reduce((s, [, p]) => s + p, 0);
    let shares = eligible.map(([address, points]) => ({ address, points, uegoc: share(n.potUegoc, points, sum, cap(n)) }));
    const fee = Number(info.fee_uegoc) || 0;
    const wallet = Number((await n.rpc('wallet.getBalance', { address: n.address })).uegoc) || 0;
    const need = shares.reduce((s, x) => s + x.uegoc + fee, 0);
    let reason = null;
    if (need > wallet) {
      const room = wallet - fee * shares.length;
      const total = shares.reduce((s, x) => s + x.uegoc, 0);
      shares = shares.map(x => ({ ...x, uegoc: room > 0 && total > 0 ? Math.floor(x.uegoc * room / total) : 0 }));
      reason = room > 0 ? 'scaled' : 'unfunded';
    }
    shares = shares.filter(x => x.uegoc >= MIN_PAYOUT);
    const base = Math.max(Number(info.next) || 1, (n.state.last_nonce || 0) + 1);
    const payouts = shares.map((x, i) => ({ ...x, nonce: base + i, status: 'todo', tries: 0 }));
    if (payouts.length) n.state.last_nonce = base + payouts.length - 1;
    dd.plan = {
      pot_uegoc: n.potUegoc,
      total_points: sum,
      fee_uegoc: fee,
      tx_version: Number(info.tx_version) || 3,
      created: clock(),
      reason: reason || (eligible.length ? null : 'nobody eligible'),
      low,
      payouts,
    };
    if (!payouts.length) dd.closed = true;
    saveState(n.file, n.state);
    console.log(`Game ${net} day ${day}: ${payouts.length} payouts, ${payouts.reduce((s, p) => s + p.uegoc, 0) / UEGOC} EGOC${reason ? ` (${reason})` : ''}`);
  }

  async function settle(net, day) {
    const n = nets[net];
    const dd = n.state.days[day];
    const now = clock();
    const info = await n.rpc('wallet.getNonce', { address: n.address });
    const confirmed = Number(info.last_confirmed) || 0;
    let sent = 0;
    for (const p of dd.plan.payouts.slice().sort((a, b) => a.nonce - b.nonce)) {
      if (p.status === 'paid') continue;
      if (p.nonce <= confirmed && p.status === 'sent') {
        p.status = 'paid';
        continue;
      }
      if (sent >= SENDS_PER_TICK) break;
      if (p.status === 'sent' && now - p.sent_at < RESEND_MS) continue;
      if (!p.tx || p.tries >= 3) {
        const fee = Math.max(Number(info.fee_uegoc) || 0, dd.plan.fee_uegoc);
        const version = Number(info.tx_version) || dd.plan.tx_version;
        p.tx = signer.signTransfer(n.seedHex, net, p.address, p.uegoc, p.nonce, fee, `Node Link day ${day}: ${p.points} points`, version);
        p.tries = 0;
      }
      p.tries += 1;
      p.sent_at = now;
      p.status = 'sent';
      p.hash = p.tx.hash;
      sent += 1;
      try {
        await n.rpc('tx.submit', { tx: p.tx });
      } catch (e) {
        p.error = String(e.message || e);
      }
    }
    if (dd.plan.payouts.every(p => p.status === 'paid')) {
      dd.closed = true;
      for (const p of dd.plan.payouts) delete p.tx;
    }
    saveState(n.file, n.state);
  }

  function prune(n, today) {
    for (const d of Object.keys(n.state.days)) {
      const day = n.state.days[d];
      if (Number(d) < today - KEEP_DAYS && day.closed) delete n.state.days[d];
    }
  }

  async function tick() {
    flush();
    const now = clock();
    const today = dayOf(now);
    for (const net of NETS) {
      const n = nets[net];
      if (!n.on || n.busy) continue;
      n.busy = true;
      try {
        prune(n, today);
        const open = Object.keys(n.state.days).map(Number).sort((a, b) => a - b)
          .filter(d => d < today && !n.state.days[d].closed && now >= (d + 1) * DAY_MS + CLOSE_AFTER_MS);
        const d = open[0];
        if (d !== undefined) {
          if (!n.state.days[d].plan) await plan(net, d);
          else await settle(net, d);
        }
      } catch (e) {
        console.error(`Game ${net}: ${e.message || e}`);
      } finally {
        n.busy = false;
      }
    }
  }

  function send(res, code, body) {
    res.writeHead(code);
    res.end(JSON.stringify(body));
    return true;
  }

  async function handle(req, res, url, parseBody) {
    if (!url.startsWith('/game/')) return false;
    const q = new URLSearchParams(req.url.split('?')[1] || '');
    const net = NETS.includes(q.get('net')) ? q.get('net') : 'testnet';
    const ip = String(req.headers['x-real-ip'] || req.socket.remoteAddress || '');
    if (req.method === 'GET' && url === '/game/day') {
      const address = String(q.get('address') || '').trim();
      return send(res, 200, dayInfo(net, signer.validAddress(address, net) ? address : ''));
    }
    if (req.method === 'GET' && url === '/game/top') return send(res, 200, top(net));
    if (req.method === 'POST' && url === '/game/solve') {
      const r = solve(await parseBody(req), ip);
      return send(res, r.code, r.body);
    }
    return send(res, 404, { error: 'Not found' });
  }

  let timer = null;
  function start(everyMs = 30_000) {
    if (!timer) timer = setInterval(() => { tick(); }, everyMs);
    return timer;
  }

  function stop() {
    if (timer) clearInterval(timer);
    timer = null;
    flush();
  }

  return { handle, tick, start, stop, flush, dayInfo, solve, top, nets };
}

module.exports = { createGame, gatewayRpc, starLimits, makeLevel, publicLevel, levelsFor, replay, solved, lit, rotate, starsFor, pointsFor, share, dayOf, tapsBetween, SIZES };
