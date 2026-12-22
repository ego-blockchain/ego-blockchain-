const test = require('node:test');
const assert = require('node:assert');
const os = require('os');
const fs = require('fs');
const path = require('path');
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

test('the pot is split by points with a cap per wallet', () => {
  assert.strictEqual(g.share(1000 * U, 300, 1000, 1000 * U), 300 * U);
  assert.strictEqual(g.share(1000 * U, 900, 1000, 50 * U), 50 * U);
  assert.strictEqual(g.share(1000 * U, 0, 1000, 50 * U), 0);
  assert.strictEqual(g.share(1000 * U, 5, 0, 50 * U), 0);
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
    env: { GAME_SEED_TESTNET: '11'.repeat(32), GAME_POT_EGOC_TESTNET: '1000', GAME_CAP_PCT_TESTNET: '100', GAME_MIN_BALANCE_EGOC_TESTNET: '100', ...extra },
    rpc: { testnet: chain.rpc },
    now: () => clock.t,
  });
}

test('points from the day become coins after midnight, once, from the game wallet', async () => {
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
  const worse = game.solve({ net: 'testnet', address: A, day: DAY, level: 0, moves: solution(levels[0]).concat([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]) }, 'ip1');
  assert.strictEqual(worse.body.improved, false, 'only the best try counts');
  assert.strictEqual(worse.body.me.points, a0);
  game.solve({ net: 'testnet', address: A, day: DAY, level: 1, moves: solution(levels[1]) }, 'ip1');
  game.solve({ net: 'testnet', address: B, day: DAY, level: 0, moves: solution(levels[0]) }, 'ip2');
  game.solve({ net: 'testnet', address: C, day: DAY, level: 0, moves: solution(levels[0]) }, 'ip3');

  assert.strictEqual(game.solve({ net: 'testnet', address: 'egot1nope', day: DAY, level: 0, moves: [0] }, 'ip1').code, 400);
  assert.strictEqual(game.solve({ net: 'testnet', address: A, day: DAY - 1, level: 0, moves: [0] }, 'ip1').code, 409);
  assert.strictEqual(game.solve({ net: 'testnet', address: A, day: DAY, level: 2, moves: [0, 1] }, 'ip1').code, 400);
  assert.strictEqual(game.solve({ net: 'mainnet', address: A, day: DAY, level: 0, moves: [0] }, 'ip1').code, 403, 'mainnet is off without its seed');

  const info = game.dayInfo('testnet', A);
  assert.strictEqual(info.open, true);
  assert.strictEqual(info.players, 3);
  assert.strictEqual(info.levels.length, 10);
  assert.ok(info.levels.every(l => !('answer' in l)));
  assert.ok(info.me.est_uegoc > 0);

  await game.tick();
  assert.strictEqual(chain.submitted.length, 0, 'nothing is paid before the day ends');

  clock.t = (DAY + 1) * DAY_MS + 6 * 60_000;
  await game.tick();
  const plan = game.nets.testnet.state.days[DAY].plan;
  assert.deepStrictEqual(plan.low, [C], 'a wallet under 100 EGOC collects points but is not paid');
  assert.strictEqual(plan.payouts.length, 2);
  const total = plan.total_points;
  const pa = plan.payouts.find(p => p.address === A);
  const pb = plan.payouts.find(p => p.address === B);
  assert.strictEqual(pa.uegoc, Math.floor(1000 * U * pa.points / total));
  assert.strictEqual(pb.uegoc, Math.floor(1000 * U * pb.points / total));
  assert.deepStrictEqual(plan.payouts.map(p => p.nonce).sort(), [1, 2]);

  await game.tick();
  assert.strictEqual(chain.submitted.length, 2);
  const tx = chain.submitted.find(t => t.to === A);
  assert.strictEqual(tx.from, gameWallet);
  assert.strictEqual(tx.amount, pa.uegoc);
  assert.strictEqual(tx.chain_id, 1);
  assert.strictEqual(tx.tx_version, 3);
  assert.match(tx.memo, /^Node Link day 20000: \d+ points$/);

  await game.tick();
  assert.strictEqual(chain.submitted.length, 2, 'not sent twice while waiting for a block');

  clock.t += 11 * 60_000;
  await game.tick();
  assert.strictEqual(chain.submitted.length, 4, 'resent after 10 minutes without a block');
  assert.strictEqual(chain.submitted[2].hash, chain.submitted[0].hash, 'the same transaction, so it can only land once');

  chain.confirmed = 2;
  await game.tick();
  assert.ok(game.nets.testnet.state.days[DAY].closed);
  assert.strictEqual(chain.submitted.length, 4);

  const again = newGame(dir, chain, clock);
  const hist = again.dayInfo('testnet', A).me.history;
  assert.strictEqual(hist[0].day, DAY);
  assert.strictEqual(hist[0].status, 'paid');
  assert.strictEqual(hist[0].uegoc, pa.uegoc);
  assert.ok(hist[0].hash);
  assert.strictEqual(again.dayInfo('testnet', C).me.history[0].status, 'low_balance');
  await again.tick();
  assert.strictEqual(chain.submitted.length, 4, 'a restart pays nothing twice');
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

test('a short game wallet pays everyone the same smaller part instead of stopping', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ego-game-'));
  const A = wallet('e5');
  const B = wallet('f6');
  const gameWallet = signer.gameAddress('11'.repeat(32), 'testnet');
  const chain = fakeChain({ [A]: 200 * U, [B]: 200 * U, [gameWallet]: 100 * U });
  const clock = { t: DAY * DAY_MS + 3600_000 };
  const game = newGame(dir, chain, clock);
  const level = g.levelsFor('testnet', DAY)[0];
  game.solve({ net: 'testnet', address: A, day: DAY, level: 0, moves: solution(level) }, 'ip');
  game.solve({ net: 'testnet', address: B, day: DAY, level: 0, moves: solution(level) }, 'ip');
  clock.t = (DAY + 1) * DAY_MS + 6 * 60_000;
  await game.tick();
  const plan = game.nets.testnet.state.days[DAY].plan;
  assert.strictEqual(plan.reason, 'scaled');
  const paid = plan.payouts.reduce((s, p) => s + p.uegoc + plan.fee_uegoc, 0);
  assert.ok(paid <= 100 * U);
  assert.strictEqual(plan.payouts[0].uegoc, plan.payouts[1].uegoc);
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
