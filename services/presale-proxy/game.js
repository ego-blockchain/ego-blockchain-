const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const https = require('https');
const hop = require('./blockhop.js');

const UEGOC = 1_000_000;
const DAY_MS = 86_400_000;
const GRACE_MS = 120_000;
const RESEND_MS = 2 * 60_000;
const BALANCE_TTL_MS = 60_000;
const ANSWER_WAIT_MS = 2_500;
const HOLD_CHECK_MS = 30 * 60_000;
const HOLD_RECHECK_MS = 5 * 60_000;
const HOLD_IDLE_DAYS = 7;
const HOLD_CHECKS_PER_TICK = 20;
const SIZES = [[4, 4], [5, 5], [5, 5], [5, 6], [6, 6], [6, 7], [6, 8], [7, 8], [7, 8], [7, 9]];
const MORE_SIZES = [[6, 8], [7, 8], [6, 7], [7, 9], [7, 8], [6, 8], [7, 9]];
const MAX_LEVELS = 5000;
const LEVELS_AHEAD = 5;
const LEVEL_RULES = 'nodelink/v2';
const STAR_FACTOR = [0, 1, 1.2, 1.5];
const BONUS_PER_DAY = 10;
const MAX_BONUS_DAYS = 5;
const KEEP_DAYS = 30;
const SOLVES_PER_MINUTE = 60;
const SOLVES_PER_DAY = 600;
const SENDS_PER_TICK = 25;
const MIN_PAYOUT = 100_000;
const NETS = ['testnet', 'mainnet'];
// Block Hop: a run is replayed from its seed and the finger's targets before it pays.
const HOP_POINTS_PER_METRE = 1;
const HOP_MAX_TICKS = 120 * 60 * 60 * 4;
const HOP_SLACK_TICKS = 120 * 10;
const HOP_RUN_TTL_MS = 2 * 60 * 60_000;
const HOP_OPEN_RUNS = 5;
const HOP_MAX_PAIRS = 2_000_000;
const HOP_TOP = 50;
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

function sizeAt(i) {
  return i < SIZES.length ? SIZES[i] : MORE_SIZES[(i - SIZES.length) % MORE_SIZES.length];
}

function levelFor(net, day, i) {
  const [w, h] = sizeAt(i);
  return { id: i, ...makeLevel(`ego/nodelink/v2/${net}/${day}/${i}`, w, h) };
}

function levelsFor(net, day, count = SIZES.length) {
  return Array.from({ length: count }, (_, i) => levelFor(net, day, i));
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

function coinsFor(points, pointsPerEgoc) {
  if (points <= 0 || pointsPerEgoc <= 0) return 0;
  return Math.floor((points * UEGOC) / pointsPerEgoc);
}

function emptyState() {
  return { days: {}, players: {}, payouts: [], last_nonce: 0, runs: {}, hop_best: {} };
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
      pointsPerEgoc: Number(env[`GAME_POINTS_PER_EGOC_${up}`] || 100),
      minBalanceUegoc: Math.round(Number(env[`GAME_MIN_BALANCE_EGOC_${up}`] || 100) * UEGOC),
      holdMs: Math.round(Number(env[`GAME_HOLD_HOURS_${up}`] || 24) * 3_600_000),
      startEarlyUegoc: Math.round(Number(env[`GAME_START_EARLY_EGOC_${up}`] || 30) * UEGOC),
      startLaterUegoc: Math.round(Number(env[`GAME_START_LATER_EGOC_${up}`] || 15) * UEGOC),
      startEarlyPlayers: Number(env[`GAME_START_EARLY_PLAYERS_${up}`] || 100),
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
  const devices = opts.devices || require('./device-check.js').createDeviceCheck({ env });
  const autoSend = opts.autoSend !== false;
  const random = opts.random || Math.random;
  const passSeed = String(env.GAME_PASS_SEED_MAINNET || '').trim();
  const passKey = /^[0-9a-f]{64}$/.test(passSeed)
    ? crypto.createPrivateKey({ key: Buffer.concat([Buffer.from('302e020100300506032b657004220420', 'hex'), Buffer.from(passSeed, 'hex')]), format: 'der', type: 'pkcs8' })
    : null;
  const balances = new Map();
  const asking = new Map();
  const answerWaitMs = opts.answerWaitMs || ANSWER_WAIT_MS;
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
    if (on) console.log(`Game ${net}: wallet ${nets[net].address}, ${c.potUegoc / UEGOC} EGOC a day, ${c.pointsPerEgoc} points = 1 EGOC, paid per level`);
  }
  const recent = new Map();
  const claiming = new Set();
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

  function levelAt(net, day, i) {
    if (!Number.isInteger(i) || i < 0 || i >= MAX_LEVELS) return null;
    const n = nets[net];
    if (!n.levels.has(day)) {
      n.levels.set(day, new Map());
      for (const d of n.levels.keys()) if (d < day - 1) n.levels.delete(d);
    }
    const cache = n.levels.get(day);
    if (!cache.has(i)) cache.set(i, levelFor(net, day, i));
    return cache.get(i);
  }

  function levels(net, day, count) {
    return Array.from({ length: Math.min(count, MAX_LEVELS) }, (_, i) => levelAt(net, day, i));
  }

  function shown(scores) {
    const ids = Object.keys(scores || {}).map(Number).filter(Number.isInteger);
    return Math.max(SIZES.length, (ids.length ? Math.max(...ids) + 1 : 0) + LEVELS_AHEAD);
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

  function starters(n) {
    n.state.starters = n.state.starters || {};
    return n.state.starters;
  }

  function starting(n, address) {
    const s = starters(n)[address];
    return s && !s.grown && s.left >= MIN_PAYOUT ? s : null;
  }

  function capFor(n, address) {
    const s = starting(n, address);
    return s ? Math.min(s.cap, cap(n)) : cap(n);
  }

  function holds(n) {
    if (!n.state.holds) {
      const now = clock();
      n.state.holds = {};
      for (const p of n.state.payouts) {
        if (p.status !== 'paid' && p.status !== 'sent') continue;
        n.state.holds[p.address] = { since: now - n.holdMs, next: now + HOLD_CHECK_MS * (1 + 2 * random()), low: 0, settled: true };
      }
    }
    return n.state.holds;
  }

  function held(n, address, now) {
    if (n.holdMs <= 0) return true;
    const h = holds(n)[address];
    return Boolean(h && now - h.since >= n.holdMs);
  }

  function observe(n, address, uegoc, now) {
    if (n.holdMs <= 0) return;
    const all = holds(n);
    const h = all[address];
    if (uegoc < n.minBalanceUegoc) {
      if (!h) return;
      h.low += 1;
      h.next = now + HOLD_RECHECK_MS;
      if (h.low > 1) delete all[address];
      return;
    }
    const s = starters(n)[address];
    const x = h || (all[address] = { since: s && !s.grown && s.left < MIN_PAYOUT ? now - n.holdMs : now, settled: false });
    x.low = 0;
    x.next = now + HOLD_CHECK_MS * (1 + 2 * random());
    const due = x.since + n.holdMs;
    if (now < due) x.next = Math.min(x.next, due);
  }

  async function checkHolds(net) {
    const n = nets[net];
    if (n.holdMs <= 0) return;
    const now = clock();
    const today = dayOf(now);
    const all = holds(n);
    const due = [];
    for (const [address, h] of Object.entries(all)) {
      const last = Math.max(0, ...((n.state.players[address] || {}).played || []));
      if (last < today - HOLD_IDLE_DAYS) delete all[address];
      else if (now >= h.next) due.push(address);
    }
    for (const address of due.sort((a, b) => all[a].next - all[b].next).slice(0, HOLD_CHECKS_PER_TICK)) {
      balances.delete(`${net}:${address}`);
      await balanceOf(net, address);
      const h = all[address];
      if (!h || h.low || h.settled || !held(n, address, now)) continue;
      h.settled = true;
      for (const day of [today - 1, today]) {
        if (!n.state.days[day]) continue;
        const points = pointsOf((n.state.days[day].scores || {})[address]);
        if (points > 0) grant(net, address, day, null, points, now, 'start');
      }
    }
    touch(net);
  }

  function startCap(n) {
    return Object.keys(starters(n)).length < n.startEarlyPlayers ? n.startEarlyUegoc : n.startLaterUegoc;
  }

  async function passWallet(body, ip) {
    const n = nets.mainnet;
    const now = clock();
    if (!passKey || !devices.ready) return { code: 403, body: { error: 'Coins for new wallets are not open yet' } };
    const address = String(body.address || '').trim();
    if (!signer.validAddress(address, 'mainnet')) return { code: 400, body: { error: 'That is not a wallet address on this network' } };
    if (body.os !== 'ios') return { code: 400, body: { error: 'This phone cannot be checked yet' } };
    n.state.passes = n.state.passes || {};
    const signed = () => ({ code: 200, body: { start: 'ok', pass: crypto.sign(null, Buffer.from(`ego/game-start/v1:mainnet:${address}`), passKey).toString('hex') } });
    if (n.state.passes[address]) return signed();
    if (limited(ip, now)) return { code: 429, body: { error: 'Too fast, wait a minute' } };
    const key = `mainnet:${address}`;
    if (claiming.has(key)) return { code: 409, body: { error: 'This wallet is being checked, wait a moment' } };
    claiming.add(key);
    try {
      const verdict = await devices.claim(body.token);
      if (verdict !== 'ok') return { code: 200, body: { start: verdict } };
      n.state.passes[address] = clock();
      touch('mainnet');
      flush();
      return signed();
    } catch (e) {
      console.error(`Game mainnet: phone check failed: ${e.message || e}`);
      return { code: 503, body: { error: 'The phone check did not answer. Try again in a minute.' } };
    } finally {
      claiming.delete(key);
    }
  }

  async function startWallet(body, ip) {
    if (body.net === 'mainnet') return passWallet(body, ip);
    const net = 'testnet';
    const n = nets[net];
    const now = clock();
    if (!n.on || now < n.opensAt || !devices.ready) return { code: 403, body: { error: 'Coins for new wallets are not open yet' } };
    const address = String(body.address || '').trim();
    if (!signer.validAddress(address, net)) return { code: 400, body: { error: 'That is not a wallet address on this network' } };
    if (body.os !== 'ios') return { code: 400, body: { error: 'This phone cannot be checked yet' } };
    const answer = (start) => ({ code: 200, body: { start, me: me(net, address, dayOf(clock())) } });
    if (starters(n)[address]) return answer('ok');
    if (limited(ip, now)) return { code: 429, body: { error: 'Too fast, wait a minute' } };
    if (claiming.has(`${net}:${address}`)) return { code: 409, body: { error: 'This wallet is being checked, wait a moment' } };
    claiming.add(`${net}:${address}`);
    try {
      const verdict = await devices.claim(body.token);
      if (verdict === 'ok') {
        starters(n)[address] = { cap: startCap(n), left: n.minBalanceUegoc, at: clock(), os: 'ios' };
        for (const p of n.state.payouts) {
          if (p.address === address && p.status === 'queued') refund(n, p, 'moved');
        }
        n.state.payouts = n.state.payouts.filter(p => p.status !== 'moved');
        const day = dayOf(clock());
        const waiting = pointsOf((dayState(n, day).scores || {})[address]);
        if (waiting > 0) grant(net, address, day, null, waiting, clock(), 'start');
        touch(net);
        flush();
      }
      return answer(verdict);
    } catch (e) {
      console.error(`Game ${net}: phone check failed: ${e.message || e}`);
      return { code: 503, body: { error: 'The phone check did not answer. Try again in a minute.' } };
    } finally {
      claiming.delete(`${net}:${address}`);
    }
  }

  function dayState(n, day) {
    const dd = n.state.days[day] || {};
    dd.scores = dd.scores || {};
    dd.solves = dd.solves || {};
    dd.owed = dd.owed || {};
    dd.spent = dd.spent || 0;
    n.state.days[day] = dd;
    return dd;
  }

  function pointsOf(scores) {
    return Object.values(scores || {}).reduce((s, x) => s + x.points, 0);
  }

  function history(n, address) {
    return n.state.payouts
      .filter(p => p.address === address)
      .slice(-30)
      .reverse()
      .map(p => ({
        day: p.day,
        level: p.level,
        game: p.game || 'nodelink',
        points: p.points,
        uegoc: p.uegoc,
        status: p.status,
        hash: p.status === 'paid' || p.status === 'sent' ? p.hash : null,
      }));
  }

  function ranking(dd) {
    return Object.entries(dd.scores || {})
      .map(([address, lv]) => ({ address, points: pointsOf(lv), uegoc: (dd.owed || {})[address] || 0 }))
      .sort((a, b) => b.points - a.points || b.uegoc - a.uegoc || (a.address < b.address ? -1 : 1));
  }

  function me(net, address, day) {
    const n = nets[net];
    const dd = n.state.days[day] || {};
    const scores = (dd.scores || {})[address] || {};
    const earned = (dd.owed || {})[address] || 0;
    const place = ranking(dd).findIndex(r => r.address === address);
    return {
      address,
      rank: place >= 0 ? place + 1 : null,
      points: pointsOf(scores),
      streak: streak(n, address, day),
      bonus_pct: bonusPct(n, address, day),
      est_uegoc: earned,
      earned_uegoc: earned,
      cap_uegoc: capFor(n, address),
      cap_left_uegoc: Math.max(0, capFor(n, address) - earned),
      start: starting(n, address) ? { cap_uegoc: starting(n, address).cap, left_uegoc: starting(n, address).left } : null,
      started: Boolean(starters(n)[address]),
      hold_until: n.holdMs > 0 && holds(n)[address] && !held(n, address, clock()) ? Math.ceil((holds(n)[address].since + n.holdMs) / 1000) : null,
      levels: scores,
      reached: (n.state.players[address] || {}).reached || 0,
      history: history(n, address),
    };
  }

  function dayInfo(net, address, lite = false) {
    const n = nets[net];
    const now = clock();
    const day = dayOf(now);
    const dd = n.state.days[day] || {};
    const scores = dd.scores || {};
    return {
      net,
      mode: 'instant',
      open: n.on && now >= n.opensAt,
      opens_at: Math.floor(n.opensAt / 1000),
      day,
      ends_at: Math.floor(((day + 1) * DAY_MS) / 1000),
      game_wallet: n.address,
      pot_uegoc: n.potUegoc,
      left_uegoc: Math.max(0, n.potUegoc - (dd.spent || 0)),
      cap_uegoc: cap(n),
      points_per_egoc: n.pointsPerEgoc,
      min_balance_uegoc: n.minBalanceUegoc,
      hold_hours: n.holdMs / 3_600_000,
      start: { on: devices.ready, cap_uegoc: startCap(n), early_left: Math.max(0, n.startEarlyPlayers - Object.keys(starters(n)).length) },
      players: Object.keys(scores).length,
      total_points: Object.values(scores).reduce((s, lv) => s + pointsOf(lv), 0),
      unlimited: true,
      level_rules: LEVEL_RULES,
      level_count: shown(address ? scores[address] : null),
      ...(lite ? {} : { levels: levels(net, day, shown(address ? scores[address] : null)).map(publicLevel) }),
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

  function grant(net, address, day, level, points, now, game = 'nodelink') {
    const n = nets[net];
    const dd = dayState(n, day);
    const owed = dd.owed[address] || 0;
    const most = capFor(n, address);
    const s = starting(n, address);
    if (!s && n.holdMs > 0 && holds(n)[address] && !held(n, address, now)) return { payout: null, coins: 'holding' };
    const target = Math.min(most, coinsFor(pointsOf(dd.scores[address]), n.pointsPerEgoc));
    if (target <= owed) return { payout: null, coins: owed >= most ? 'cap_reached' : null };
    const left = Math.max(0, n.potUegoc - dd.spent);
    let due = Math.min(target - owed, left, s ? s.left : Infinity);
    if (s && s.left - due < MIN_PAYOUT && s.left <= left) due = s.left;
    if (due < MIN_PAYOUT) return { payout: null, coins: left < MIN_PAYOUT ? 'pot_empty' : 'too_small' };
    const p = { id: crypto.randomBytes(8).toString('hex'), address, day, level, game, points, uegoc: due, status: 'queued', tries: 0, created: now };
    if (s) {
      p.starter = true;
      s.left -= due;
    }
    n.state.payouts.push(p);
    dd.owed[address] = owed + due;
    dd.spent += due;
    kick(net);
    return { payout: p, coins: null };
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
    const level = levelAt(net, day, Number(body.level));
    if (!level) return { code: 400, body: { error: 'No such level' } };
    const taps = replay(level, body.moves);
    if (taps === null) return { code: 400, body: { error: 'Those moves do not connect every node' } };
    const dd = dayState(n, day);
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
    pl.reached = Math.max(pl.reached || 0, level.id + 1);
    n.state.players[address] = pl;
    const paid = grant(net, address, day, level.id, points, now);
    touch(net);
    return {
      code: 200,
      win: paid.payout,
      body: {
        solved: true,
        taps,
        par: level.par,
        stars,
        points,
        improved,
        payout: paid.payout ? { uegoc: paid.payout.uegoc, status: paid.payout.status } : null,
        coins: paid.coins,
        me: me(net, address, day),
      },
    };
  }

  function played(n, address, day) {
    const pl = n.state.players[address] || { played: [] };
    if (!pl.played.includes(day)) pl.played = pl.played.concat(day).filter(d => d > day - KEEP_DAYS);
    n.state.players[address] = pl;
  }

  // Block Hop: a run starts with a seed from the server, so nobody picks an easy climb.
  function hopStart(body, ip) {
    const net = NETS.includes(body.net) ? body.net : 'testnet';
    const n = nets[net];
    const now = clock();
    // Runs count for the top list as soon as the game wallet is set up; coins wait for the opening.
    if (!n.on) return { code: 403, body: { error: 'Block Hop is not open on this network yet' } };
    const address = String(body.address || '').trim();
    if (!signer.validAddress(address, net)) return { code: 400, body: { error: 'That is not a wallet address on this network' } };
    if (limited(ip, now)) return { code: 429, body: { error: 'Too fast, wait a minute' } };
    n.state.runs = n.state.runs || {};
    pruneRuns(n, now);
    const mine = Object.entries(n.state.runs).filter(([, r]) => r.address === address).sort((a, b) => a[1].at - b[1].at);
    for (const [id] of mine.slice(0, Math.max(0, mine.length - HOP_OPEN_RUNS + 1))) delete n.state.runs[id];
    const id = crypto.randomBytes(12).toString('hex');
    const seed = BigInt('0x' + crypto.randomBytes(8).toString('hex')).toString();
    n.state.runs[id] = { address, seed, at: now };
    touch(net);
    return { code: 200, body: { run: id, seed, tick_rate: hop.TICK_RATE, points_per_metre: HOP_POINTS_PER_METRE, paying: now >= n.opensAt } };
  }

  function validInputs(inputs) {
    if (!Array.isArray(inputs) || inputs.length > HOP_MAX_PAIRS) return null;
    let ticks = 0;
    for (const pair of inputs) {
      if (!Array.isArray(pair) || pair.length !== 2) return null;
      const [t, c] = pair;
      if (!Number.isInteger(t) || t < -1 || t > hop.WIDTH) return null;
      if (!Number.isInteger(c) || c < 1) return null;
      ticks += c;
      if (ticks > HOP_MAX_TICKS) return null;
    }
    return ticks;
  }

  // Replays the run and pays for its height, once.
  function hopFinish(body, ip) {
    const net = NETS.includes(body.net) ? body.net : 'testnet';
    const n = nets[net];
    const now = clock();
    if (!n.on) return { code: 403, body: { error: 'Block Hop is not open on this network yet' } };
    const address = String(body.address || '').trim();
    if (!signer.validAddress(address, net)) return { code: 400, body: { error: 'That is not a wallet address on this network' } };
    if (limited(ip, now)) return { code: 429, body: { error: 'Too fast, wait a minute' } };
    const run = (n.state.runs || {})[String(body.run || '')];
    if (!run || run.address !== address) return { code: 404, body: { error: 'That run is unknown or already counted' } };
    const inputs = body.packed !== undefined ? hop.unpack(body.packed, HOP_MAX_PAIRS) : body.inputs;
    const ticks = validInputs(inputs);
    if (ticks === null) return { code: 400, body: { error: 'Those moves are not a Block Hop run' } };
    const elapsed = Math.floor(((now - run.at) / 1000) * hop.TICK_RATE);
    if (ticks > elapsed + HOP_SLACK_TICKS) return { code: 400, body: { error: 'That run is longer than the time since it started' } };
    delete n.state.runs[String(body.run)];
    const g = hop.replay(BigInt(run.seed), inputs, HOP_MAX_TICKS);
    const metres = hop.metres(g);
    const points = metres * HOP_POINTS_PER_METRE;
    const day = dayOf(now);
    const dd = dayState(n, day);
    dd.solves[address] = (dd.solves[address] || 0) + 1;
    if (dd.solves[address] > SOLVES_PER_DAY) {
      touch(net);
      return { code: 429, body: { error: 'That is enough games for today' } };
    }
    let paid = { payout: null, coins: null };
    const paying = now >= n.opensAt;
    if (metres > 0) {
      dd.hop = dd.hop || {};
      const today = dd.hop[address] || { best: 0, runs: 0 };
      dd.hop[address] = { best: Math.max(today.best, metres), runs: today.runs + 1 };
      n.state.hop_best = n.state.hop_best || {};
      const ever = n.state.hop_best[address];
      if (!ever || metres > ever.metres) n.state.hop_best[address] = { metres, day };
    }
    if (points > 0 && paying) {
      dd.scores[address] = dd.scores[address] || {};
      const before = dd.scores[address].hop || { points: 0, stars: 0, taps: 0, runs: 0, best: 0 };
      dd.scores[address].hop = { points: before.points + points, stars: 0, taps: 0, runs: before.runs + 1, best: Math.max(before.best, metres) };
      played(n, address, day);
      paid = grant(net, address, day, null, points, now, 'hop');
    }
    touch(net);
    const board = hopTop(net, address);
    return {
      code: 200,
      win: paid.payout,
      body: {
        metres,
        points: paying ? points : 0,
        ticks: g.ticks,
        died: g.death,
        paying,
        payout: paid.payout ? { uegoc: paid.payout.uegoc, status: paid.payout.status } : null,
        coins: paid.coins,
        rank: board.me,
        me: me(net, address, day),
      },
    };
  }

  // Block Hop's top list: the highest run of each player, today and ever.
  function hopTop(net, address) {
    const n = nets[net];
    const day = dayOf(clock());
    const order = (a, b) => b.metres - a.metres || (a.address < b.address ? -1 : 1);
    const today = Object.entries((n.state.days[day] || {}).hop || {})
      .map(([addr, h]) => ({ address: addr, metres: h.best, runs: h.runs }))
      .sort(order);
    const ever = Object.entries(n.state.hop_best || {})
      .map(([addr, h]) => ({ address: addr, metres: h.metres, day: h.day }))
      .sort(order);
    const place = (list) => {
      const i = address ? list.findIndex(r => r.address === address) : -1;
      return i < 0 ? null : { rank: i + 1, metres: list[i].metres };
    };
    return {
      day,
      players_today: today.length,
      players_ever: ever.length,
      today: today.slice(0, HOP_TOP),
      ever: ever.slice(0, HOP_TOP),
      me: { today: place(today), ever: place(ever) },
    };
  }

  function top(net) {
    const n = nets[net];
    const today = dayOf(clock());
    const list = ranking(n.state.days[today] || {}).slice(0, 20);
    const y = n.state.days[today - 1] || {};
    const yesterday = Object.entries(y.owed || {}).filter(([, u]) => u > 0)
      .map(([address, uegoc]) => ({ address, points: pointsOf((y.scores || {})[address]), uegoc }))
      .sort((a, b) => b.uegoc - a.uegoc).slice(0, 10);
    return { day: today, top: list, yesterday };
  }

  function memo(p) {
    if (p.game === 'start') return `Games: ${p.points} points`;
    if (p.game === 'hop') return `Block Hop: ${p.points} m`;
    return `Node Link level ${p.level + 1}: ${p.points} points`;
  }

  function refund(n, p, why) {
    const dd = n.state.days[p.day];
    if (dd && dd.owed) {
      dd.owed[p.address] = Math.max(0, (dd.owed[p.address] || 0) - p.uegoc);
      dd.spent = Math.max(0, (dd.spent || 0) - p.uegoc);
    }
    if (p.starter && starters(n)[p.address]) starters(n)[p.address].left += p.uegoc;
    p.status = why;
  }

  async function balanceOf(net, address) {
    const key = `${net}:${address}`;
    const hit = balances.get(key);
    const now = clock();
    if (hit && now - hit.at < BALANCE_TTL_MS) return hit.uegoc;
    if (asking.has(key)) return asking.get(key);
    const ask = (async () => {
      const uegoc = Number((await nets[net].rpc('wallet.getBalance', { address })).uegoc) || 0;
      balances.set(key, { uegoc, at: now });
      observe(nets[net], address, uegoc, now);
      if (balances.size > 50_000) balances.clear();
      return uegoc;
    })();
    asking.set(key, ask);
    try {
      return await ask;
    } finally {
      asking.delete(key);
    }
  }

  function judge(n, p, uegoc) {
    const rich = uegoc >= n.minBalanceUegoc;
    const counts = rich && held(n, p.address, clock());
    if (counts && starters(n)[p.address]) starters(n)[p.address].grown = true;
    if (counts || p.starter) return true;
    refund(n, p, rich ? 'holding' : 'low_balance');
    if (rich) n.state.payouts = n.state.payouts.filter(x => x === p || x.status !== 'holding' || x.address !== p.address || x.day !== p.day);
    return false;
  }

  async function answered(net, r) {
    const p = r.win;
    if (!p) return r;
    const n = nets[net];
    let timer;
    try {
      const late = new Promise(resolve => { timer = setTimeout(() => resolve(null), answerWaitMs); });
      const uegoc = await Promise.race([balanceOf(net, p.address), late]);
      if (uegoc !== null && p.status === 'queued') judge(n, p, uegoc);
    } catch (e) {
      console.error(`Game ${net}: balance not known before the answer: ${e.message || e}`);
    } finally {
      clearTimeout(timer);
    }
    touch(net);
    const coins = { holding: 'holding', low_balance: 'low_balance', unfunded: 'pot_empty' }[p.status];
    if (coins) return { code: r.code, body: { ...r.body, payout: null, coins, me: me(net, p.address, p.day) } };
    return { code: r.code, body: { ...r.body, payout: { uegoc: p.uegoc, status: p.status }, me: me(net, p.address, p.day) } };
  }

  async function submit(n, p) {
    try {
      await n.rpc('tx.submit', { tx: p.tx });
      delete p.error;
    } catch (e) {
      p.error = String(e.message || e);
    }
  }

  async function settle(net) {
    const n = nets[net];
    if (!n.state.payouts.some(p => p.status === 'queued' || p.status === 'sent')) return;
    const info = await n.rpc('wallet.getNonce', { address: n.address });
    if (Number(info.chain_id) !== CHAIN_ID[net]) throw new Error(`the ${net} RPC answers for chain ${info.chain_id}`);
    const confirmed = Number(info.last_confirmed) || 0;
    const fee = Number(info.fee_uegoc) || 0;
    const version = Number(info.tx_version) || 3;
    const now = clock();
    for (const p of n.state.payouts) {
      if (p.status === 'sent' && p.nonce <= confirmed) {
        p.status = 'paid';
        delete p.tx;
      }
    }
    for (const p of n.state.payouts) {
      if (p.status !== 'sent' || now - p.sent_at < RESEND_MS) continue;
      if (p.tries >= 3) {
        p.tx = signer.signTransfer(n.seedHex, net, p.address, p.uegoc, p.nonce, fee, memo(p), version);
        p.hash = p.tx.hash;
        p.tries = 0;
      }
      p.tries += 1;
      p.sent_at = now;
      await submit(n, p);
    }
    const queued = n.state.payouts.filter(p => p.status === 'queued').slice(0, SENDS_PER_TICK);
    if (queued.length) {
      const wallet = Number((await n.rpc('wallet.getBalance', { address: n.address })).uegoc) || 0;
      let room = wallet - n.state.payouts.filter(p => p.status === 'sent').reduce((s, p) => s + p.uegoc + fee, 0);
      let next = Math.max(Number(info.next) || 1, (n.state.last_nonce || 0) + 1);
      for (const p of queued) {
        const uegoc = await balanceOf(net, p.address);
        if (p.status !== 'queued' || !judge(n, p, uegoc)) continue;
        if (p.uegoc + fee > room) {
          refund(n, p, 'unfunded');
          continue;
        }
        p.nonce = next++;
        n.state.last_nonce = p.nonce;
        p.tx = signer.signTransfer(n.seedHex, net, p.address, p.uegoc, p.nonce, fee, memo(p), version);
        p.hash = p.tx.hash;
        p.status = 'sent';
        p.sent_at = clock();
        p.tries = 1;
        room -= p.uegoc + fee;
        saveState(n.file, n.state);
        await submit(n, p);
      }
    }
    saveState(n.file, n.state);
  }

  async function pump(net) {
    const n = nets[net];
    if (!n.on) return;
    if (n.busy) {
      n.again = true;
      return;
    }
    n.busy = true;
    try {
      do {
        n.again = false;
        await settle(net);
      } while (n.again);
    } catch (e) {
      console.error(`Game ${net}: ${e.message || e}`);
    } finally {
      n.busy = false;
    }
  }

  function kick(net) {
    if (autoSend) setImmediate(() => { pump(net); });
  }

  function pruneRuns(n, now) {
    for (const [id, r] of Object.entries(n.state.runs || {})) {
      if (now - r.at > HOP_RUN_TTL_MS) delete n.state.runs[id];
    }
  }

  function prune(n, today) {
    pruneRuns(n, clock());
    for (const d of Object.keys(n.state.days)) {
      if (Number(d) < today - KEEP_DAYS) delete n.state.days[d];
    }
    n.state.payouts = n.state.payouts.filter(p => p.status === 'queued' || p.status === 'sent' || p.day >= today - KEEP_DAYS);
  }

  async function tick() {
    flush();
    const today = dayOf(clock());
    for (const net of NETS) {
      const n = nets[net];
      if (!n.on) continue;
      prune(n, today);
      try {
        await checkHolds(net);
      } catch (e) {
        console.error(`Game ${net}: balance check failed: ${e.message || e}`);
      }
      await pump(net);
    }
  }

  function netOf(body) {
    return NETS.includes(body.net) ? body.net : 'testnet';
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
      return send(res, 200, dayInfo(net, signer.validAddress(address, net) ? address : '', q.get('lite') === '1'));
    }
    if (req.method === 'GET' && url === '/game/top') return send(res, 200, top(net));
    if (req.method === 'POST' && url === '/game/solve') {
      const body = await parseBody(req);
      const r = await answered(netOf(body), solve(body, ip));
      return send(res, r.code, r.body);
    }
    if (req.method === 'POST' && url === '/game/start') {
      const r = await startWallet(await parseBody(req), ip);
      return send(res, r.code, r.body);
    }
    if (req.method === 'GET' && url === '/game/hop/top') {
      const address = String(q.get('address') || '').trim();
      return send(res, 200, hopTop(net, signer.validAddress(address, net) ? address : ''));
    }
    if (req.method === 'POST' && url === '/game/hop/start') {
      const r = hopStart(await parseBody(req), ip);
      return send(res, r.code, r.body);
    }
    if (req.method === 'POST' && url === '/game/hop/finish') {
      const body = await parseBody(req);
      const r = await answered(netOf(body), hopFinish(body, ip));
      return send(res, r.code, r.body);
    }
    return send(res, 404, { error: 'Not found' });
  }

  let timer = null;
  function start(everyMs = 15_000) {
    if (!timer) timer = setInterval(() => { tick(); }, everyMs);
    return timer;
  }

  function stop() {
    if (timer) clearInterval(timer);
    timer = null;
    flush();
  }

  return { handle, tick, start, stop, flush, dayInfo, solve, startWallet, hopStart, hopFinish, answered, hopTop, top, nets };
}

module.exports = { createGame, gatewayRpc, starLimits, makeLevel, publicLevel, levelsFor, levelFor, sizeAt, MAX_LEVELS, LEVELS_AHEAD, replay, solved, lit, rotate, starsFor, pointsFor, coinsFor, dayOf, tapsBetween, SIZES };
