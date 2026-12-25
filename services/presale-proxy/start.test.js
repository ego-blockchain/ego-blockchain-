const test = require('node:test');
const assert = require('node:assert');
const os = require('os');
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const g = require('./game.js');
const signer = require('./game-signer.cjs');
const { createDeviceCheck } = require('./device-check.js');

const DAY = 20_000;
const DAY_MS = 86_400_000;
const U = 1_000_000;
const wallet = (byte) => signer.gameAddress(byte.repeat(32), 'testnet');
const GAME = signer.gameAddress('11'.repeat(32), 'testnet');

function fakeChain(balances) {
  const chain = { confirmed: 0, submitted: [], balances };
  chain.rpc = async (method, params) => {
    if (method === 'wallet.getNonce') {
      return { last_confirmed: chain.confirmed, next: Math.max(chain.confirmed, ...chain.submitted.map(t => t.nonce), 0) + 1, fee_uegoc: 1000, chain_id: 1, tx_version: 3 };
    }
    if (method === 'wallet.getBalance') return { uegoc: chain.balances[params.address] || 0 };
    if (method === 'tx.submit') {
      chain.submitted.push(params.tx);
      return { success: true };
    }
    throw new Error(method);
  };
  chain.land = () => {
    for (const t of chain.submitted.filter(x => x.nonce > chain.confirmed)) chain.balances[t.to] = (chain.balances[t.to] || 0) + t.amount;
    chain.confirmed = Math.max(chain.confirmed, ...chain.submitted.map(t => t.nonce));
  };
  return chain;
}

function setup(balances, devices, env = {}) {
  const chain = fakeChain({ [GAME]: 100_000 * U, ...balances });
  const clock = { t: DAY * DAY_MS + 3600_000 };
  const game = g.createGame({
    dataDir: fs.mkdtempSync(path.join(os.tmpdir(), 'ego-start-')),
    env: { GAME_SEED_TESTNET: '11'.repeat(32), GAME_POT_EGOC_TESTNET: '1000', GAME_POINTS_PER_EGOC_TESTNET: '10', ...env },
    rpc: { testnet: chain.rpc },
    now: () => clock.t,
    autoSend: false,
    devices,
  });
  return { game, chain, clock };
}

function win(game, address, day, i, ip = address) {
  const level = g.levelFor('testnet', day, i);
  const moves = [];
  level.tiles.forEach((m, k) => { for (let c = g.tapsBetween(m, level.answer[k]); c > 0; c--) moves.push(k); });
  const r = game.solve({ net: 'testnet', address, day, level: i, moves }, ip);
  assert.strictEqual(r.code, 200, JSON.stringify(r.body));
  return r.body;
}

const open = { ready: true, claim: async () => 'ok' };

test('a new wallet is paid what it already won, up to its daily limit, and reaches the normal limit at 100 EGOC', async () => {
  const A = wallet('a1');
  const { game, chain, clock } = setup({}, open);
  win(game, A, DAY, 0);
  await game.tick();
  assert.strictEqual(chain.submitted.length, 0, 'an empty wallet waits for its phone check');
  const r = await game.startWallet({ net: 'testnet', address: A, os: 'ios', token: 't' }, 'ip');
  assert.strictEqual(r.body.start, 'ok');
  assert.strictEqual(r.body.me.cap_uegoc, 30 * U);
  assert.ok(r.body.me.earned_uegoc > 0, 'the win before the check is paid too');
  let last;
  for (let i = 1; i < 8; i++) last = win(game, A, DAY, i);
  assert.strictEqual(last.coins, 'cap_reached');
  assert.strictEqual(last.me.earned_uegoc, 30 * U);
  for (let d = 0; d < 4; d++) {
    await game.tick();
    chain.land();
    clock.t += DAY_MS;
    for (let i = 0; i < 8; i++) last = win(game, A, DAY + 1 + d, i);
  }
  await game.tick();
  chain.land();
  assert.ok(chain.balances[A] >= 100 * U, String(chain.balances[A]));
  clock.t += DAY_MS;
  win(game, A, DAY + 5, 0);
  await game.tick();
  assert.strictEqual(game.dayInfo('testnet', A).me.cap_uegoc, 50 * U);
  assert.strictEqual(game.dayInfo('testnet', A).me.start, null);
});

test('a win still waiting to be sent when the phone check passes is paid once, inside the start limits', async () => {
  const A = wallet('a3');
  const { game, chain } = setup({}, open);
  for (let i = 0; i < 8; i++) win(game, A, DAY, i);
  const r = await game.startWallet({ net: 'testnet', address: A, os: 'ios', token: 't' }, 'ip');
  assert.strictEqual(r.body.me.earned_uegoc, 30 * U);
  assert.strictEqual(r.body.me.start.left_uegoc, 70 * U);
  await game.tick();
  chain.land();
  assert.strictEqual(chain.balances[A], 30 * U);
});

test('a new wallet that keeps sending its coins away gets 100 EGOC in total and no more', async () => {
  const A = wallet('a2');
  const { game, chain, clock } = setup({}, open);
  await game.startWallet({ net: 'testnet', address: A, os: 'ios', token: 't' }, 'ip');
  for (let d = 0; d < 7; d++) {
    for (let i = 0; i < 8; i++) win(game, A, DAY + d, i);
    await game.tick();
    chain.land();
    chain.balances[A] = 0;
    clock.t += DAY_MS;
  }
  const paid = chain.submitted.filter((t, i, all) => t.to === A && all.findIndex(x => x.nonce === t.nonce) === i).reduce((s, t) => s + t.amount, 0);
  assert.ok(paid <= 100 * U && paid > 99 * U, String(paid));
});

test('the first players get 30 a day and later ones 15, and earlier players keep theirs', async () => {
  const { game } = setup({}, open, { GAME_START_EARLY_PLAYERS_TESTNET: '2' });
  const caps = [];
  for (const b of ['b1', 'b2', 'b3']) {
    const r = await game.startWallet({ net: 'testnet', address: wallet(b), os: 'ios', token: 't' }, b);
    caps.push(r.body.me.cap_uegoc / U);
  }
  assert.deepStrictEqual(caps, [30, 30, 15]);
  assert.strictEqual(game.dayInfo('testnet', wallet('b1')).me.cap_uegoc, 30 * U);
  assert.deepStrictEqual(game.dayInfo('testnet', '').start, { on: true, cap_uegoc: 15 * U, early_left: 0 });
});

test('a mainnet wallet gets a signed pass once per phone check and the same one again', async () => {
  const A = signer.gameAddress('e1'.repeat(32), 'mainnet');
  let calls = 0;
  let verdict = 'ok';
  const { game } = setup({}, { ready: true, claim: async () => { calls += 1; return verdict; } }, { GAME_PASS_SEED_MAINNET: '07'.repeat(32) });
  const body = { net: 'mainnet', address: A, os: 'ios', token: 't' };
  const r = await game.startWallet(body, 'ip');
  assert.strictEqual(r.body.start, 'ok');
  const pub = crypto.createPublicKey({ key: Buffer.from('302a300506032b6570032100ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c', 'hex'), format: 'der', type: 'spki' });
  assert.ok(crypto.verify(null, Buffer.from(`ego/game-start/v1:mainnet:${A}`), pub, Buffer.from(r.body.pass, 'hex')));
  assert.strictEqual((await game.startWallet(body, 'ip')).body.pass, r.body.pass);
  assert.strictEqual(calls, 1);
  verdict = 'device_used';
  const other = await game.startWallet({ ...body, address: signer.gameAddress('e2'.repeat(32), 'mainnet') }, 'ip');
  assert.deepStrictEqual(other.body, { start: 'device_used' });
  assert.strictEqual((await game.startWallet({ ...body, address: wallet('e3') }, 'ip')).code, 400);
  const closed = setup({}, open);
  assert.strictEqual((await closed.game.startWallet(body, 'ip')).code, 403);
});

test('a used phone, an unknown phone system or a closed check gives no start', async () => {
  const A = wallet('c1');
  let calls = 0;
  const { game } = setup({}, { ready: true, claim: async () => { calls += 1; return 'device_used'; } });
  const r = await game.startWallet({ net: 'testnet', address: A, os: 'ios', token: 't' }, 'ip');
  assert.strictEqual(r.body.start, 'device_used');
  assert.strictEqual(r.body.me.start, null);
  assert.strictEqual((await game.startWallet({ net: 'testnet', address: A, os: 'android', token: 't' }, 'ip')).code, 400);
  assert.strictEqual((await game.startWallet({ net: 'testnet', address: 'x', os: 'ios', token: 't' }, 'ip')).code, 400);
  assert.strictEqual(calls, 1);
  const closed = setup({}, { ready: false, claim: async () => 'closed' });
  assert.strictEqual((await closed.game.startWallet({ net: 'testnet', address: A, os: 'ios', token: 't' }, 'ip')).code, 403);
  const down = setup({}, { ready: true, claim: async () => { throw new Error('no answer'); } });
  assert.strictEqual((await down.game.startWallet({ net: 'testnet', address: A, os: 'ios', token: 't' }, 'ip')).code, 503);
});

test('asking again does not use up the phone a second time', async () => {
  const A = wallet('c2');
  let calls = 0;
  const { game } = setup({}, { ready: true, claim: async () => { calls += 1; return 'ok'; } });
  const body = { net: 'testnet', address: A, os: 'ios', token: 't' };
  const both = await Promise.all([game.startWallet(body, 'ip'), game.startWallet(body, 'ip')]);
  assert.deepStrictEqual(both.map(r => r.code), [200, 409]);
  await game.startWallet(body, 'ip');
  assert.strictEqual(calls, 1);
});

function apple(phones, devOnly = []) {
  const { privateKey, publicKey } = crypto.generateKeyPairSync('ec', { namedCurve: 'P-256' });
  const fetcher = async (url, opts) => {
    const [head, body, sig] = opts.headers.authorization.slice(7).split('.');
    assert.ok(crypto.verify('sha256', Buffer.from(`${head}.${body}`), { key: publicKey, dsaEncoding: 'ieee-p1363' }, Buffer.from(sig, 'base64url')));
    assert.deepStrictEqual(JSON.parse(Buffer.from(head, 'base64url')), { alg: 'ES256', kid: 'KEY1' });
    assert.strictEqual(JSON.parse(Buffer.from(body, 'base64url')).iss, 'TEAM1');
    const q = JSON.parse(opts.body);
    const say = (status, text) => ({ status, text: async () => text });
    if (!(q.device_token in phones)) return say(400, 'Bad Device Token');
    if (devOnly.includes(q.device_token) !== url.includes('api.development')) return say(400, 'Bad Device Token');
    if (url.endsWith('update_two_bits')) {
      phones[q.device_token] = { bit0: q.bit0, bit1: q.bit1 };
      return say(200, '');
    }
    return phones[q.device_token] ? say(200, JSON.stringify({ ...phones[q.device_token], last_update_time: '2026-12' })) : say(200, 'Failed to find bit state');
  };
  return createDeviceCheck({
    env: { APPLE_DEVICECHECK_KEY_ID: 'KEY1', APPLE_TEAM_ID: 'TEAM1', APPLE_DEVICECHECK_KEY: privateKey.export({ type: 'pkcs8', format: 'pem' }).replace(/\n/g, '\\n') },
    fetch: fetcher,
  });
}

test('one iPhone starts three wallets and then no more, also when asked at the same moment', async () => {
  const check = apple({ one: null, two: null, dev: null }, ['dev']);
  assert.ok(check.ready);
  assert.deepStrictEqual(await Promise.all([1, 2, 3, 4].map(() => check.claim('one'))), ['ok', 'ok', 'ok', 'device_used']);
  assert.strictEqual(await check.claim('one'), 'device_used');
  assert.strictEqual(await check.claim('two'), 'ok');
  assert.strictEqual(await check.claim('dev'), 'ok', 'a phone running a build from Xcode');
  assert.strictEqual(await check.claim('fake'), 'bad_device');
  assert.strictEqual(await check.claim(''), 'bad_device');
  assert.strictEqual(createDeviceCheck({ env: {} }).ready, false);
  assert.strictEqual(createDeviceCheck({ env: { APPLE_DEVICECHECK_KEY_ID: 'a', APPLE_TEAM_ID: 'b', APPLE_DEVICECHECK_KEY: 'junk' } }).ready, false);
});
