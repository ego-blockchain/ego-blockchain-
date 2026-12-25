const test = require('node:test');
const assert = require('node:assert');
const os = require('os');
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const g = require('./game.js');
const signer = require('./game-signer.cjs');

const DAY = 20_000;
const DAY_MS = 86_400_000;
const U = 1_000_000;

function solution(level) {
  const moves = [];
  level.tiles.forEach((m, i) => {
    for (let k = g.tapsBetween(m, level.answer[i]); k > 0; k--) moves.push(i);
  });
  return moves;
}

function wallet(byte) {
  return signer.gameAddress(byte.repeat(32), 'testnet');
}

test('every day has ten levels that are the same for everyone and form one connected network', () => {
  const a = g.levelsFor('testnet', DAY);
  const b = g.levelsFor('testnet', DAY);
  assert.deepStrictEqual(a, b);
  assert.notDeepStrictEqual(g.levelsFor('testnet', DAY + 1)[0].tiles, a[0].tiles);
  assert.notDeepStrictEqual(g.levelsFor('mainnet', DAY)[0].tiles, a[0].tiles);
  assert.strictEqual(a.length, 10);
  for (const level of a) {
    const n = level.w * level.h;
    assert.strictEqual(level.tiles.length, n);
    assert.ok(level.answer.every(m => m > 0), 'no empty tile');
    const ends = level.answer.reduce((s, m) => s + ((m & 1) + ((m >> 1) & 1) + ((m >> 2) & 1) + ((m >> 3) & 1)), 0);
    assert.strictEqual(ends, 2 * (n - 1), 'a tree: one cable fewer than tiles');
    assert.ok(g.solved(level.answer, level.w, level.h, level.hub));
    assert.ok(!g.solved(level.tiles, level.w, level.h, level.hub), 'it starts scrambled');
    assert.ok(level.par > 0);
  }
  assert.ok(!('answer' in g.publicLevel(a[0])), 'the solution is never sent to players');
});

test('a solve is checked by replaying the taps, and stars follow the number of taps', () => {
  const level = g.levelsFor('testnet', DAY)[3];
  const moves = solution(level);
  assert.strictEqual(moves.length, level.par);
  assert.strictEqual(g.replay(level, moves), level.par);
  assert.strictEqual(g.starsFor(level.par, level.par), 3);
  const extra = moves.concat([0, 0, 0, 0]);
  assert.strictEqual(g.replay(level, extra), level.par + 4);
  assert.strictEqual(g.replay(level, moves.slice(1)), null, 'one tap short is not solved');
  assert.strictEqual(g.replay(level, []), null);
  assert.strictEqual(g.replay(level, [level.tiles.length]), null);
  assert.strictEqual(g.replay(level, [-1]), null);
  assert.strictEqual(g.replay(level, [0.5]), null);
  assert.strictEqual(g.replay(level, new Array(level.tiles.length * 4 + 201).fill(0)), null);
  assert.strictEqual(g.starsFor(15, 10), 3);
  assert.strictEqual(g.starsFor(16, 10), 2);
  assert.strictEqual(g.starsFor(20, 10), 2);
  assert.strictEqual(g.starsFor(21, 10), 1);
  assert.strictEqual(g.starsFor(6, 2), 3);
  assert.strictEqual(g.starsFor(7, 2), 2);
  assert.strictEqual(g.starsFor(10, 2), 2);
  assert.strictEqual(g.starsFor(11, 2), 1);
  assert.deepStrictEqual(g.starLimits(99), { three: 149, two: 198 });
  assert.strictEqual(g.pointsFor(level, 3, 0), Math.round(10 * level.tiles.length * 1.5));
  assert.strictEqual(g.pointsFor(level, 1, 20), Math.round(10 * level.tiles.length * 1.2));
});

test('points turn into coins at a fixed rate', () => {
  assert.strictEqual(g.coinsFor(100, 100), 1 * U);
  assert.strictEqual(g.coinsFor(410, 100), 4_100_000);
  assert.strictEqual(g.coinsFor(0, 100), 0);
  assert.strictEqual(g.coinsFor(50, 0), 0);
});

function fakeChain(balances) {
  const chain = { confirmed: 0, submitted: [], balances, fee: 1000 };
  chain.rpc = async (method, params) => {
    if (method === 'wallet.getNonce') {
      const pending = chain.submitted.filter(t => t.nonce > chain.confirmed).map(t => t.nonce);
      return { last_confirmed: chain.confirmed, next: Math.max(chain.confirmed, ...pending, 0) + 1, fee_uegoc: chain.fee, chain_id: 1, tx_version: 3 };
    }
    if (method === 'wallet.getBalance') return { uegoc: chain.balances[params.address] || 0 };
    if (method === 'tx.submit') {
      chain.submitted.push(params.tx);
      return { success: true, tx_hash: params.tx.hash };
    }
    throw new Error(method);
  };
  return chain;
}

function newGame(dir, chain, clock, extra = {}) {
  return g.createGame({
    dataDir: dir,
    env: { GAME_SEED_TESTNET: '11'.repeat(32), GAME_POT_EGOC_TESTNET: '1000', GAME_CAP_PCT_TESTNET: '100', GAME_MIN_BALANCE_EGOC_TESTNET: '100', GAME_HOLD_HOURS_TESTNET: '0', ...extra },
    rpc: { testnet: chain.rpc },
    now: () => clock.t,
    autoSend: false,
  });
}

test('every won level pays its coins right away, once, from the game wallet', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ego-game-'));
  const A = wallet('a1');
  const B = wallet('b2');
  const C = wallet('c3');
  const gameWallet = signer.gameAddress('11'.repeat(32), 'testnet');
  const chain = fakeChain({ [A]: 500 * U, [B]: 100 * U, [C]: 99 * U, [gameWallet]: 10_000 * U });
  const clock = { t: DAY * DAY_MS + 10 * 3600_000 };
  const game = newGame(dir, chain, clock);
  const levels = g.levelsFor('testnet', DAY);

  const r1 = game.solve({ net: 'testnet', address: A, day: DAY, level: 0, moves: solution(levels[0]) }, 'ip1');
  assert.strictEqual(r1.code, 200, JSON.stringify(r1.body));
  assert.strictEqual(r1.body.stars, 3);
  const a0 = r1.body.points;
  assert.deepStrictEqual(r1.body.payout, { uegoc: g.coinsFor(a0, 100), status: 'queued' });
  const worse = game.solve({ net: 'testnet', address: A, day: DAY, level: 0, moves: solution(levels[0]).concat(new Array(40).fill(0)) }, 'ip1');
  assert.strictEqual(worse.body.improved, false, 'only the best try counts');
  assert.strictEqual(worse.body.payout, null, 'a worse try pays nothing more');
  assert.strictEqual(worse.body.me.points, a0);
  const r2 = game.solve({ net: 'testnet', address: A, day: DAY, level: 1, moves: solution(levels[1]) }, 'ip1');
  const a1 = r2.body.points;
  assert.strictEqual(r2.body.payout.uegoc, g.coinsFor(a0 + a1, 100) - g.coinsFor(a0, 100));
  game.solve({ net: 'testnet', address: B, day: DAY, level: 0, moves: solution(levels[0]) }, 'ip2');
  game.solve({ net: 'testnet', address: C, day: DAY, level: 0, moves: solution(levels[0]) }, 'ip3');

  assert.strictEqual(game.solve({ net: 'testnet', address: 'egot1nope', day: DAY, level: 0, moves: [0] }, 'ip1').code, 400);
  assert.strictEqual(game.solve({ net: 'testnet', address: A, day: DAY - 1, level: 0, moves: [0] }, 'ip1').code, 409);
  assert.strictEqual(game.solve({ net: 'testnet', address: A, day: DAY, level: 2, moves: [0, 1] }, 'ip1').code, 400);
  assert.strictEqual(game.solve({ net: 'testnet', address: A, day: DAY, level: 0, moves: [0] }, 'ip1').code, 400);
  assert.strictEqual(game.solve({ net: 'mainnet', address: A, day: DAY, level: 0, moves: [0] }, 'ip1').code, 403, 'mainnet is off without its seed');

  const info = game.dayInfo('testnet', A);
  assert.strictEqual(info.open, true);
  assert.strictEqual(info.mode, 'instant');
  assert.strictEqual(info.points_per_egoc, 100);
  assert.strictEqual(info.players, 3);
  assert.strictEqual(info.levels.length, 10);
  assert.ok(info.levels.every(l => !('answer' in l)));
  assert.strictEqual(info.me.earned_uegoc, g.coinsFor(a0 + a1, 100));
  assert.strictEqual(info.me.rank, 1);
  assert.strictEqual(game.dayInfo('testnet', B).me.rank, 2);
  assert.strictEqual(game.dayInfo('testnet', wallet('99')).me.rank, null);
  const board = game.top('testnet');
  assert.strictEqual(board.top[0].address, A);
  assert.strictEqual(board.top[0].points, a0 + a1);
  assert.strictEqual(board.top[0].uegoc, g.coinsFor(a0 + a1, 100));
  assert.strictEqual(board.top.length, 3);
  assert.strictEqual(info.left_uegoc, 1000 * U - g.coinsFor(a0 + a1, 100) - 2 * g.coinsFor(a0, 100));

  await game.tick();
  assert.strictEqual(chain.submitted.length, 3, 'A twice and B once; C holds under 100 EGOC');
  assert.deepStrictEqual(chain.submitted.map(t => t.nonce), [1, 2, 3]);
  const tx = chain.submitted[0];
  assert.strictEqual(tx.from, gameWallet);
  assert.strictEqual(tx.to, A);
  assert.strictEqual(tx.amount, g.coinsFor(a0, 100));
  assert.strictEqual(tx.chain_id, 1);
  assert.strictEqual(tx.tx_version, 3);
  assert.match(tx.memo, /^Node Link level 1: \d+ points$/);
  const c = game.dayInfo('testnet', C).me;
  assert.strictEqual(c.history[0].status, 'low_balance');
  assert.strictEqual(c.earned_uegoc, 0, 'a refused payout goes back to the pot');

  await game.tick();
  assert.strictEqual(chain.submitted.length, 3, 'not sent twice while waiting for a block');

  clock.t += 3 * 60_000;
  await game.tick();
  assert.strictEqual(chain.submitted.length, 6, 'resent after 2 minutes without a block');
  assert.strictEqual(chain.submitted[3].hash, chain.submitted[0].hash, 'the same transaction, so it can only land once');

  chain.confirmed = 3;
  await game.tick();
  assert.strictEqual(chain.submitted.length, 6);
  const hist = game.dayInfo('testnet', A).me.history;
  assert.deepStrictEqual(hist.map(h => h.status), ['paid', 'paid']);
  assert.deepStrictEqual(hist.map(h => h.level), [1, 0]);
  assert.ok(hist[0].hash);

  const again = newGame(dir, chain, clock);
  await again.tick();
  assert.strictEqual(chain.submitted.length, 6, 'a restart pays nothing twice');
  assert.strictEqual(again.dayInfo('testnet', A).me.history.length, 2);

  chain.balances[C] = 150 * U;
  clock.t += 2 * 60_000;
  const back = again.solve({ net: 'testnet', address: C, day: DAY, level: 0, moves: solution(levels[0]) }, 'ip3');
  assert.strictEqual(back.body.improved, false);
  assert.strictEqual(back.body.payout.uegoc, g.coinsFor(a0, 100), 'coins held back for a low balance are paid on the next win');
  await again.tick();
  assert.strictEqual(chain.submitted.length, 7);
  assert.strictEqual(chain.submitted[6].nonce, 4);
  assert.strictEqual(chain.submitted[6].to, C);
  game.stop();
  again.stop();
});

test('playing on days in a row adds 10% a day, up to 50%', () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ego-game-'));
  const A = wallet('d4');
  const chain = fakeChain({});
  const clock = { t: (DAY - 2) * DAY_MS + 3600_000 };
  const game = newGame(dir, chain, clock);
  for (let d = DAY - 2; d <= DAY; d++) {
    clock.t = d * DAY_MS + 3600_000;
    const level = g.levelsFor('testnet', d)[0];
    const r = game.solve({ net: 'testnet', address: A, day: d, level: 0, moves: solution(level) }, 'ip');
    assert.strictEqual(r.body.me.bonus_pct, (d - (DAY - 2)) * 10);
    assert.strictEqual(r.body.points, g.pointsFor(level, 3, (d - (DAY - 2)) * 10));
  }
  game.stop();
});

test('coins stop at the wallet cap and when the day pot is spent, and wait if the game wallet is short', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ego-game-'));
  const A = wallet('e5');
  const B = wallet('f6');
  const gameWallet = signer.gameAddress('11'.repeat(32), 'testnet');
  const chain = fakeChain({ [A]: 200 * U, [B]: 200 * U, [gameWallet]: 1000 * U });
  const clock = { t: DAY * DAY_MS + 3600_000 };
  const game = newGame(dir, chain, clock, { GAME_POT_EGOC_TESTNET: '30', GAME_CAP_PCT_TESTNET: '50', GAME_POINTS_PER_EGOC_TESTNET: '10' });
  const levels = g.levelsFor('testnet', DAY);
  const a0 = game.solve({ net: 'testnet', address: A, day: DAY, level: 0, moves: solution(levels[0]) }, 'ip');
  assert.strictEqual(a0.body.payout.uegoc, 15 * U, 'capped at half the 30 EGOC pot');
  const a1 = game.solve({ net: 'testnet', address: A, day: DAY, level: 1, moves: solution(levels[1]) }, 'ip');
  assert.strictEqual(a1.body.payout, null);
  assert.strictEqual(a1.body.coins, 'cap_reached');
  const b0 = game.solve({ net: 'testnet', address: B, day: DAY, level: 0, moves: solution(levels[0]) }, 'ip');
  assert.strictEqual(b0.body.payout.uegoc, 15 * U);
  const c = wallet('a7');
  chain.balances[c] = 500 * U;
  const c0 = game.solve({ net: 'testnet', address: c, day: DAY, level: 0, moves: solution(levels[0]) }, 'ip');
  assert.strictEqual(c0.body.payout, null);
  assert.strictEqual(c0.body.coins, 'pot_empty');
  assert.strictEqual(game.dayInfo('testnet', c).left_uegoc, 0);

  chain.balances[gameWallet] = 20 * U;
  await game.tick();
  assert.strictEqual(chain.submitted.length, 1, 'only what the game wallet holds goes out');
  const st = game.dayInfo('testnet', B);
  assert.strictEqual(st.me.history[0].status, 'unfunded');
  assert.strictEqual(st.me.earned_uegoc, 0);
  assert.strictEqual(st.left_uegoc, 15 * U, 'an unfunded payout goes back to the pot');
  game.stop();
});

test('the routes answer over HTTP shapes', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ego-game-'));
  const chain = fakeChain({});
  const clock = { t: DAY * DAY_MS + 3600_000 };
  const game = newGame(dir, chain, clock);
  const res = { code: 0, body: '', writeHead(c) { this.code = c; }, end(b) { this.body = b; } };
  const req = { method: 'GET', url: `/game/day?net=testnet&address=${wallet('a1')}`, headers: {}, socket: {} };
  assert.strictEqual(await game.handle(req, res, '/game/day', null), true);
  const body = JSON.parse(res.body);
  assert.strictEqual(res.code, 200);
  assert.strictEqual(body.day, DAY);
  assert.strictEqual(body.me.address, wallet('a1'));
  assert.strictEqual(await game.handle({ method: 'GET', url: '/buy/config', headers: {}, socket: {} }, res, '/buy/config', null), false);
  game.stop();
});

test('gateway reads trust the most careful answer and submits go to every gateway', async () => {
  const pin = 'a'.repeat(64);
  const answers = {
    'https://g1/rpc': { 'wallet.getNonce': { chain_id: 1, last_confirmed: 7, next: 9, fee_uegoc: 1000, tx_version: 3 }, 'wallet.getBalance': { uegoc: 500 } },
    'https://g2/rpc': { 'wallet.getNonce': { chain_id: 1, last_confirmed: 5, next: 8, fee_uegoc: 2000, tx_version: 3 }, 'wallet.getBalance': { uegoc: 300 } },
    'https://g3/rpc': { 'wallet.getNonce': { chain_id: 0, last_confirmed: 1, next: 99, fee_uegoc: 0, tx_version: 3 }, 'wallet.getBalance': { uegoc: 9 } },
  };
  const submitted = [];
  const post = async (endpoint, p, body) => {
    assert.strictEqual(p, pin);
    if (body.method === 'tx.submit') {
      submitted.push(endpoint);
      return endpoint === 'https://g2/rpc' ? { error: { message: 'busy' } } : { result: { hash: 'h' } };
    }
    return { result: answers[endpoint][body.method] };
  };
  const list = async () => [
    { endpoint: 'https://g1/rpc', cert_sha256: pin },
    { endpoint: 'https://g2/rpc', cert_sha256: pin },
    { endpoint: 'http://plain/rpc', cert_sha256: pin },
    { endpoint: 'https://g3/rpc', cert_sha256: pin },
    { endpoint: 'https://nopin/rpc' },
  ];
  const rpc = g.gatewayRpc('', 1, { post, list, wait: async () => {} });
  const n = await rpc('wallet.getNonce', { address: 'x' });
  assert.deepStrictEqual(n, { chain_id: 1, last_confirmed: 5, next: 9, fee_uegoc: 2000, tx_version: 3 });
  assert.deepStrictEqual(await rpc('wallet.getBalance', { address: 'x' }), { uegoc: 9 });
  assert.deepStrictEqual(await rpc('tx.submit', { tx: {} }), { hash: 'h' });
  assert.deepStrictEqual(submitted.sort(), ['https://g1/rpc', 'https://g2/rpc', 'https://g3/rpc']);
  const dead = g.gatewayRpc('', 1, { post: async () => { throw new Error('down'); }, list, wait: async () => {} });
  await assert.rejects(dead('wallet.getNonce', {}), /down/);
  const empty = g.gatewayRpc('', 1, { post, list: async () => [], wait: async () => {} });
  await assert.rejects(empty('wallet.getNonce', {}), /no gateway/);
});

test('apps build the levels themselves: lite day has the count and rules, and the shared vector holds', () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ego-game-'));
  const A = wallet('a8');
  const gameWallet = signer.gameAddress('11'.repeat(32), 'testnet');
  const chain = fakeChain({ [A]: 500 * U, [gameWallet]: 10_000 * U });
  const clock = { t: DAY * DAY_MS + 10 * 3600_000 };
  const game = newGame(dir, chain, clock);

  const full = game.dayInfo('testnet', A);
  const lite = game.dayInfo('testnet', A, true);
  assert.strictEqual(lite.levels, undefined);
  assert.strictEqual(lite.level_rules, 'nodelink/v2');
  assert.strictEqual(lite.level_count, full.levels.length);
  assert.strictEqual(full.level_count, full.levels.length);

  const digest = (net, day, n) => {
    let s = '';
    for (let i = 0; i < n; i++) {
      const l = g.levelFor(net, day, i);
      s += [l.w, l.h, l.hub, l.par, l.tiles.join(',')].join(',') + '\n';
    }
    return crypto.createHash('sha256').update(s).digest('hex');
  };
  assert.strictEqual(digest('testnet', 20810, 30), 'dc90839e1e4a3bb64de6eda97e3e418a6aba69837a634ac79cf95e7b577c91fe');
  assert.strictEqual(digest('mainnet', 20820, 30), '24226bd60ff040f87405b8f56a847c5f96aa23a4b3ef6ef51c6a5d2bfdc4ce03');
  assert.deepStrictEqual(g.publicLevel(g.levelFor('testnet', 20810, 0)), { id: 0, w: 4, h: 4, hub: 10, tiles: [1, 2, 9, 4, 6, 5, 7, 10, 12, 5, 7, 14, 4, 4, 5, 9], par: 26 });
});

test('levels never run out: every won level opens more, and later levels stay big', () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ego-game-'));
  const A = wallet('a7');
  const gameWallet = signer.gameAddress('11'.repeat(32), 'testnet');
  const chain = fakeChain({ [A]: 500 * U, [gameWallet]: 10_000 * U });
  const clock = { t: DAY * DAY_MS + 10 * 3600_000 };
  const game = newGame(dir, chain, clock);

  assert.strictEqual(game.dayInfo('testnet', A).levels.length, 10);
  assert.strictEqual(game.dayInfo('testnet', A).unlimited, true);
  assert.strictEqual(game.dayInfo('testnet', null).levels.length, 10);

  for (let i = 0; i < 14; i++) {
    const level = g.levelFor('testnet', DAY, i);
    const r = game.solve({ net: 'testnet', address: A, day: DAY, level: i, moves: solution(level) }, 'ip');
    assert.strictEqual(r.code, 200, `level ${i + 1}: ${JSON.stringify(r.body)}`);
    const info = game.dayInfo('testnet', A);
    assert.strictEqual(info.levels.length, Math.max(10, i + 1 + g.LEVELS_AHEAD), 'the next levels are always there');
    assert.deepStrictEqual(info.levels[i + 1], g.publicLevel(g.levelFor('testnet', DAY, i + 1)));
  }

  for (let i = 10; i < 40; i++) {
    const level = g.levelFor('testnet', DAY, i);
    const [w, h] = g.sizeAt(i);
    assert.ok(w >= 6 && w <= 7 && h >= 7 && h <= 9, `level ${i + 1} is ${w}x${h}`);
    assert.strictEqual(level.tiles.length, w * h);
    assert.ok(g.solved(level.answer, w, h, level.hub));
    assert.ok(!g.solved(level.tiles, w, h, level.hub));
  }
  assert.notDeepStrictEqual(g.levelFor('testnet', DAY, 20).tiles, g.levelFor('testnet', DAY, 27).tiles, 'repeated sizes still make new boards');

  assert.strictEqual(game.solve({ net: 'testnet', address: A, day: DAY, level: g.MAX_LEVELS, moves: [0] }, 'ip').code, 400);
  assert.strictEqual(game.solve({ net: 'testnet', address: A, day: DAY, level: -1, moves: [0] }, 'ip').code, 400);
  assert.strictEqual(game.solve({ net: 'testnet', address: A, day: DAY, level: 1.5, moves: [0] }, 'ip').code, 400);
  const info = game.dayInfo('testnet', A);
  assert.ok(info.me.earned_uegoc <= info.cap_uegoc, 'coins still stop at the daily cap');
  game.stop();
});

test('Block Hop: a run is replayed from its server seed and pays a point a metre from the same pot, once', async () => {
  const hop = require('./blockhop.js');
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ego-game-'));
  const A = wallet('a1');
  const gameWallet = signer.gameAddress('11'.repeat(32), 'testnet');
  const chain = fakeChain({ [A]: 500 * U, [gameWallet]: 10_000 * U });
  const clock = { t: DAY * DAY_MS + 10 * 3600_000 };
  const game = newGame(dir, chain, clock);

  function botInputs(seed) {
    const h = hop.create(BigInt(seed));
    const runs = [];
    while (h.death === null && h.ticks < 120 * 90) {
      let next = null;
      for (const b of h.blocks) {
        if (b.fading === null && b.y > h.landed - hop.BALL_R + 1 && b.spikes === null && (next === null || b.y < next.y)) next = b;
      }
      const t = next ? Math.round(next.x) : -1;
      if (runs.length && runs[runs.length - 1][0] === t) runs[runs.length - 1][1] += 1;
      else runs.push([t, 1]);
      hop.tick(h, t < 0 ? null : t);
    }
    return { runs, metres: hop.metres(h), ticks: h.ticks };
  }

  const s = game.hopStart({ net: 'testnet', address: A }, 'ip1');
  assert.strictEqual(s.code, 200, JSON.stringify(s.body));
  assert.match(s.body.seed, /^\d+$/);
  const played = botInputs(s.body.seed);
  assert.ok(played.metres > 10, 'the bot climbs');

  const early = game.hopFinish({ net: 'testnet', address: A, run: s.body.run, inputs: [[180, 120 * 30]] }, 'ip1');
  assert.strictEqual(early.code, 400, 'a run longer than the time since it started is refused');

  clock.t += Math.ceil(played.ticks / 120) * 1000;
  const f = game.hopFinish({ net: 'testnet', address: A, run: s.body.run, inputs: played.runs }, 'ip1');
  assert.strictEqual(f.code, 200, JSON.stringify(f.body));
  assert.strictEqual(f.body.metres, played.metres);
  assert.strictEqual(f.body.points, played.metres);
  assert.deepStrictEqual(f.body.payout, { uegoc: g.coinsFor(played.metres, 100), status: 'queued' });
  assert.strictEqual(f.body.me.levels.hop.points, played.metres);
  assert.strictEqual(f.body.me.levels.hop.runs, 1);
  assert.strictEqual(f.body.me.history[0].game, 'hop');
  assert.strictEqual(f.body.me.history[0].level, null);

  assert.strictEqual(game.hopFinish({ net: 'testnet', address: A, run: s.body.run, inputs: played.runs }, 'ip1').code, 404, 'a run counts once');

  const s2 = game.hopStart({ net: 'testnet', address: A }, 'ip1');
  clock.t += 60_000;
  assert.strictEqual(game.hopFinish({ net: 'testnet', address: A, run: s2.body.run, inputs: [[400, 10]] }, 'ip1').code, 400);
  assert.strictEqual(game.hopFinish({ net: 'testnet', address: A, run: s2.body.run, inputs: [[10, 0]] }, 'ip1').code, 400);
  assert.strictEqual(game.hopFinish({ net: 'testnet', address: wallet('b2'), run: s2.body.run, inputs: [[10, 5]] }, 'ip1').code, 404, 'only its own wallet can finish a run');
  const nothing = game.hopFinish({ net: 'testnet', address: A, run: s2.body.run, inputs: [[0, 600]] }, 'ip1');
  assert.strictEqual(nothing.code, 200);
  assert.strictEqual(nothing.body.payout, null, 'standing still earns nothing');

  assert.strictEqual(game.hopStart({ net: 'mainnet', address: A }, 'ip1').code, 403, 'mainnet is off without its seed');
  assert.strictEqual(game.hopStart({ net: 'testnet', address: 'egot1nope' }, 'ip1').code, 400);

  const first = game.hopStart({ net: 'testnet', address: A }, 'ip3');
  for (let i = 0; i < 5; i++) game.hopStart({ net: 'testnet', address: A }, 'ip3');
  assert.strictEqual(game.hopFinish({ net: 'testnet', address: A, run: first.body.run, inputs: [[0, 10]] }, 'ip3').code, 404, 'only the newest runs stay open');

  game.stop();
});

test('Block Hop top list: best run of each player today and ever, packed runs, and ranking before coins open', async () => {
  const hop = require('./blockhop.js');
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ego-game-'));
  const A = wallet('a1');
  const B = wallet('b2');
  const gameWallet = signer.gameAddress('11'.repeat(32), 'testnet');
  const chain = fakeChain({ [A]: 500 * U, [B]: 500 * U, [gameWallet]: 10_000 * U });
  const clock = { t: DAY * DAY_MS + 10 * 3600_000 };
  const opens = Math.floor((clock.t + 2 * DAY_MS) / 1000);
  const game = newGame(dir, chain, clock, { GAME_OPENS_AT_TESTNET: String(opens) });

  // Plays like the phone: the bot, packed as bytes, stopping after `limit` ticks.
  function packedRun(seed, limit) {
    const h = hop.create(BigInt(seed));
    const runs = [];
    while (h.death === null && h.ticks < limit) {
      let next = null;
      for (const b of h.blocks) {
        if (b.fading === null && b.y > h.landed - hop.BALL_R + 1 && b.spikes === null && (next === null || b.y < next.y)) next = b;
      }
      const t = next ? Math.round(next.x) : -1;
      if (runs.length && runs[runs.length - 1][0] === t) runs[runs.length - 1][1] += 1;
      else runs.push([t, 1]);
      hop.tick(h, t < 0 ? null : t);
    }
    const bytes = [];
    for (const [t, c0] of runs) {
      bytes.push((t + 1) & 0xff, (t + 1) >> 8);
      let c = c0;
      while (c >= 0x80) { bytes.push((c & 0x7f) | 0x80); c = Math.floor(c / 128); }
      bytes.push(c);
    }
    return { packed: Buffer.from(bytes).toString('base64'), metres: hop.metres(h), ticks: h.ticks };
  }

  async function play(address, limit, ip, fits = () => true) {
    let s;
    let r;
    for (let i = 0; i < 50 && !(r && fits(r.metres)); i++) {
      s = game.hopStart({ net: 'testnet', address }, `${ip}-${i}`);
      assert.strictEqual(s.code, 200, JSON.stringify(s.body));
      assert.strictEqual(s.body.paying, false, 'coins are not open yet');
      r = packedRun(s.body.seed, limit);
    }
    clock.t += Math.ceil(r.ticks / 120) * 1000 + 1000;
    const f = game.hopFinish({ net: 'testnet', address, run: s.body.run, packed: r.packed }, ip);
    assert.strictEqual(f.code, 200, JSON.stringify(f.body));
    assert.strictEqual(f.body.metres, r.metres);
    return f.body;
  }

  const a1 = await play(A, 120 * 5, 'ipa', m => m > 0);
  assert.ok(a1.metres > 0);
  assert.strictEqual(a1.payout, null, 'no coins before the opening');
  assert.strictEqual(a1.points, 0);
  assert.deepStrictEqual(a1.rank.today, { rank: 1, metres: a1.metres });
  const b1 = await play(B, 120 * 90, 'ipb', m => m > a1.metres);
  assert.ok(b1.metres > a1.metres, 'the longer run climbs higher');
  assert.deepStrictEqual(b1.rank.today, { rank: 1, metres: b1.metres });
  const a2 = await play(A, 120 * 2, 'ipa', m => m <= a1.metres);
  assert.ok(a2.metres <= a1.metres);

  const top = game.hopTop('testnet', A);
  assert.deepStrictEqual(top.today.map(r => [r.address, r.metres]), [[B, b1.metres], [A, a1.metres]], 'each player once, by their best run');
  assert.strictEqual(top.today.find(r => r.address === A).runs, 2);
  assert.deepStrictEqual(top.me.today, { rank: 2, metres: a1.metres });
  assert.deepStrictEqual(top.me.ever, { rank: 2, metres: a1.metres });

  clock.t += DAY_MS;
  const next = game.hopTop('testnet', A);
  assert.deepStrictEqual(next.today, [], 'a new day starts a new list');
  assert.deepStrictEqual(next.ever.map(r => r.address), [B, A], 'the best runs ever stay');

  const res = { code: 0, body: '', writeHead(c) { this.code = c; }, end(b) { this.body = b; } };
  assert.strictEqual(await game.handle({ method: 'GET', url: `/game/hop/top?net=testnet&address=${B}`, headers: {}, socket: {} }, res, '/game/hop/top', null), true);
  assert.deepStrictEqual(JSON.parse(res.body).me.ever, { rank: 1, metres: b1.metres });

  const s = game.hopStart({ net: 'testnet', address: A }, 'ipa');
  clock.t += 5000;
  assert.strictEqual(game.hopFinish({ net: 'testnet', address: A, run: s.body.run, packed: 'AAE' }, 'ipa').code, 400, 'cut-off bytes are refused');
  game.stop();
});
