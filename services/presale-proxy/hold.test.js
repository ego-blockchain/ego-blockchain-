const test = require('node:test');
const assert = require('node:assert');
const os = require('os');
const fs = require('fs');
const path = require('path');
const g = require('./game.js');
const signer = require('./game-signer.cjs');

const DAY = 20_000;
const HOUR = 3_600_000;
const U = 1_000_000;
const wallet = (byte) => signer.gameAddress(byte.repeat(32), 'testnet');
const GAME = signer.gameAddress('11'.repeat(32), 'testnet');

function setup(balances, state, extra = {}) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ego-hold-'));
  if (state) fs.writeFileSync(path.join(dir, 'testnet.json'), JSON.stringify(state));
  const chain = { balances: { [GAME]: 100_000 * U, ...balances }, confirmed: 0, sent: new Map() };
  const rpc = async (method, params) => {
    if (method === 'wallet.getNonce') return { last_confirmed: chain.confirmed, next: chain.sent.size + 1, fee_uegoc: 1000, chain_id: 1, tx_version: 3 };
    if (method === 'wallet.getBalance') return { uegoc: chain.balances[params.address] || 0 };
    chain.sent.set(params.tx.nonce, params.tx);
    chain.confirmed = params.tx.nonce;
    return {};
  };
  chain.paid = (address) => [...chain.sent.values()].filter(t => t.to === address).reduce((s, t) => s + t.amount, 0);
  const clock = { t: DAY * 24 * HOUR + 10 * HOUR };
  const game = g.createGame({
    dataDir: dir,
    env: { GAME_SEED_TESTNET: '11'.repeat(32), GAME_POT_EGOC_TESTNET: '1000' },
    rpc: { testnet: rpc },
    now: () => clock.t,
    random: () => 0.5,
    autoSend: false,
    devices: { ready: false },
    ...extra,
  });
  const pass = async (hours) => {
    for (let m = 0; m < hours * 12; m++) {
      clock.t += 5 * 60_000;
      await game.tick();
    }
  };
  return { game, chain, clock, pass, dir };
}

function win(game, address, day, i) {
  const level = g.levelFor('testnet', day, i);
  const moves = [];
  level.tiles.forEach((m, k) => { for (let c = g.tapsBetween(m, level.answer[k]); c > 0; c--) moves.push(k); });
  const r = game.solve({ net: 'testnet', address, day, level: i, moves }, address);
  assert.strictEqual(r.code, 200, JSON.stringify(r.body));
  return r.body.me;
}

test('wins wait until the wallet has held 100 EGOC for 24 hours and are then sent without another win', async () => {
  const A = wallet('a1');
  const { game, chain, pass, clock } = setup({ [A]: 100 * U });
  win(game, A, DAY, 0);
  await game.tick();
  const first = win(game, A, DAY, 1).points;
  await game.tick();
  let me = game.dayInfo('testnet', A).me;
  assert.strictEqual(me.hold_until, (clock.t + 24 * HOUR) / 1000);
  assert.strictEqual(me.history.filter(h => h.status === 'holding').length, 1);
  assert.strictEqual(me.earned_uegoc, 0);
  await pass(15);
  const second = win(game, A, DAY + 1, 0).points;
  await pass(8.9);
  assert.strictEqual(chain.paid(A), 0);
  await pass(0.2);
  assert.strictEqual(chain.paid(A), g.coinsFor(first, 100) + g.coinsFor(second, 100), 'both days are paid');
  me = game.dayInfo('testnet', A).me;
  assert.strictEqual(me.hold_until, null);
  const before = chain.paid(A);
  win(game, A, DAY + 1, 1);
  await game.tick();
  assert.ok(chain.paid(A) > before, 'later wins are paid at once');
  await pass(3);
  assert.strictEqual(chain.sent.size, 3, 'nothing is paid twice');
});

test('the same 100 EGOC moved between two wallets pays neither', async () => {
  const A = wallet('b1');
  const B = wallet('b2');
  const { game, chain, pass } = setup({ [A]: 100 * U });
  for (let round = 0; round < 12; round++) {
    const day = DAY + Math.floor((10 + round * 4) / 24);
    const [on, off] = round % 2 ? [B, A] : [A, B];
    chain.balances[on] = 100 * U;
    chain.balances[off] = 0;
    win(game, on, day, round);
    await pass(4);
  }
  assert.strictEqual(chain.paid(A), 0);
  assert.strictEqual(chain.paid(B), 0);
});

test('one wrong low answer does not restart the 24 hours', async () => {
  const A = wallet('c1');
  const { game, chain, pass } = setup({ [A]: 200 * U });
  win(game, A, DAY, 0);
  await pass(5);
  const real = chain.balances[A];
  const until = game.dayInfo('testnet', A).me.hold_until;
  let glitched = false;
  chain.balances = new Proxy(chain.balances, { get: (o, k) => { if (k === A && !glitched) { glitched = true; return 0; } return o[k]; } });
  await pass(3);
  assert.ok(glitched);
  assert.strictEqual(real, 200 * U);
  assert.strictEqual(game.dayInfo('testnet', A).me.hold_until, until);
});

test('players who were already paid before this rule keep getting paid at once', async () => {
  const A = wallet('d1');
  const old = { days: {}, players: { [A]: { played: [DAY - 1] } }, payouts: [{ id: 'x', address: A, day: DAY - 1, level: 0, points: 100, uegoc: U, status: 'paid', nonce: 0 }] };
  const { game, chain } = setup({ [A]: 150 * U }, old);
  win(game, A, DAY, 0);
  await game.tick();
  assert.ok(chain.paid(A) > 0);
});

async function post(game, address, day, i) {
  const level = g.levelFor('testnet', day, i);
  const moves = [];
  level.tiles.forEach((m, k) => { for (let c = g.tapsBetween(m, level.answer[k]); c > 0; c--) moves.push(k); });
  let out = null;
  const res = { writeHead: (code) => { out = { code }; }, end: (text) => { out.body = JSON.parse(text); } };
  await game.handle({ method: 'POST', url: '/game/solve', headers: { 'x-real-ip': address } }, res, '/game/solve', async () => ({ net: 'testnet', address, day, level: i, moves }));
  assert.strictEqual(out.code, 200, JSON.stringify(out.body));
  return out.body;
}

test('the answer names coins only when they are really sent', async () => {
  const poor = wallet('e1');
  const fresh = wallet('e2');
  const old = wallet('e3');
  const state = { days: {}, players: { [old]: { played: [DAY - 1] } }, payouts: [{ id: 'x', address: old, day: DAY - 1, level: 0, points: 100, uegoc: U, status: 'paid', nonce: 0 }] };
  const { game, chain, clock } = setup({ [poor]: 99 * U, [fresh]: 100 * U, [old]: 100 * U }, state);
  const a = await post(game, poor, DAY, 0);
  assert.strictEqual(a.payout, null);
  assert.strictEqual(a.coins, 'low_balance');
  assert.strictEqual(a.me.earned_uegoc, 0);
  assert.ok(a.points > 0 && a.me.points === a.points, 'the points stay');
  const b = await post(game, fresh, DAY, 0);
  assert.strictEqual(b.payout, null);
  assert.strictEqual(b.coins, 'holding');
  assert.strictEqual(b.me.hold_until, (clock.t + 24 * HOUR) / 1000);
  const c = await post(game, old, DAY, 0);
  assert.strictEqual(c.payout.uegoc, g.coinsFor(c.points, 100));
  assert.strictEqual(c.coins, null);
  await game.tick();
  assert.strictEqual(chain.paid(poor) + chain.paid(fresh), 0);
  assert.strictEqual(chain.paid(old), c.payout.uegoc);
});

test('a slow or failing balance check does not hold the answer or lose the win', async () => {
  const A = wallet('f1');
  const state = { days: {}, players: { [A]: { played: [DAY - 1] } }, payouts: [{ id: 'x', address: A, day: DAY - 1, level: 0, points: 100, uegoc: U, status: 'paid', nonce: 0 }] };
  const { game, chain } = setup({ [A]: 100 * U }, state, { answerWaitMs: 30 });
  let mode = 'fail';
  const real = game.nets.testnet.rpc;
  let release;
  game.nets.testnet.rpc = (method, params) => {
    if (method !== 'wallet.getBalance' || params.address !== A || mode === 'ok') return real(method, params);
    if (mode === 'fail') return Promise.reject(new Error('down'));
    return new Promise(resolve => { release = () => resolve(real(method, params)); });
  };
  const a = await post(game, A, DAY, 0);
  assert.strictEqual(a.payout.status, 'queued');
  mode = 'slow';
  const b = await post(game, A, DAY, 1);
  assert.strictEqual(b.payout.status, 'queued');
  mode = 'ok';
  release();
  await game.tick();
  assert.strictEqual(chain.paid(A), a.payout.uegoc + b.payout.uegoc);
});

test('the answer and the payout share one balance check', async () => {
  const A = wallet('f2');
  const { game } = setup({ [A]: 100 * U });
  let asked = 0;
  const real = game.nets.testnet.rpc;
  game.nets.testnet.rpc = async (method, params) => {
    if (method === 'wallet.getBalance' && params.address === A) asked += 1;
    await new Promise(r => setImmediate(r));
    return real(method, params);
  };
  await Promise.all([post(game, A, DAY, 0), post(game, A, DAY, 1)]);
  assert.strictEqual(asked, 1);
});
