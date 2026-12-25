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

function setup(balances, state) {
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
