const test = require('node:test');
const assert = require('node:assert');
const os = require('os');
const fs = require('fs');
const path = require('path');
const { quote, priceLadder } = require('./buy.js');

const U = 1_000_000n;
const TIERS = [
  { label: 'Seed', price: 0.008, cap: 40_000_000 },
  { label: 'Private', price: 0.012, cap: 40_000_000 },
];
const ladder = priceLadder(TIERS, 0.02);
const usd = d => BigInt(Math.round(d * 100)) * 10_000n;

test('a buy is priced by the tier it falls in, across tier edges and after the last tier', () => {
  assert.strictEqual(quote(ladder, 0n, usd(100)), 12_500n * U);
  assert.strictEqual(quote(ladder, 40_000_000n * U - 1_000n * U, usd(100)), 1_000n * U + 7_666_666_666n);
  assert.strictEqual(quote(ladder, 60_000_000n * U, usd(120)), 10_000n * U);
  assert.strictEqual(quote(ladder, 80_000_000n * U, usd(20)), 1_000n * U);
  assert.strictEqual(quote(ladder, 79_999_000n * U, usd(32)), 1_000n * U + 1_000n * U);
});

function fakeRes() {
  const r = { code: 0, body: '', headers: {} };
  r.setHeader = (k, v) => { r.headers[k] = v; };
  r.writeHead = c => { r.code = c; };
  r.end = b => { r.body = b; };
  r.json = () => JSON.parse(r.body);
  return r;
}

test('a card payment gives one voucher from the sale wallet, only after it is paid, within the stock', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ego-buy-'));
  process.env.SALE_SEED_HEX = '29'.repeat(32);
  process.env.SALE_STOCK_EGOC = '20000';
  process.env.BUY_DATA = path.join(dir, 'buy.json');
  process.env.BUY_OPENS_AT = '0';
  let paid = false;
  let n = 0;
  const stripeRequest = async (method, p) => {
    if (method === 'POST') return { id: `cs_test_${++n}`, url: 'https://checkout.stripe.com/x' };
    return { payment_status: paid ? 'paid' : 'unpaid', status: 'open', amount_total: 10000 };
  };
  const buy = require('./buy.js')({ stripeRequest, changenowRequest: null, cnNetwork: s => s, tiers: TIERS, launchUsd: 0.02, maxUsd: 50000 });
  const req = (method, body) => ({ method, headers: {}, socket: { remoteAddress: '1.2.3.4' }, body });
  const parseBody = async r => r.body;
  const to = 'ego1yrvppacwt50e3qt5gk8zn0sv8a8da6nywcranz6y';

  let res = fakeRes();
  await buy.handle(req('GET'), res, '/buy/config', parseBody);
  assert.strictEqual(res.json().sale_wallet, 'ego1yqdd8k2e8u9vvul84wg9ngnwedf2vlsft5qzhp06');
  assert.strictEqual(res.json().available_egoc, 20000);

  res = fakeRes();
  await buy.handle(req('POST', { usd: 100, address: 'egot1notmainnet' }), res, '/buy/card', parseBody);
  assert.strictEqual(res.code, 400);

  res = fakeRes();
  await buy.handle(req('POST', { usd: 100, address: to }), res, '/buy/card', parseBody);
  assert.strictEqual(res.code, 200);
  const id = res.json().payment_id;
  assert.strictEqual(res.json().egoc_micro, (12_500n * U).toString());

  res = fakeRes();
  await buy.handle(req('GET'), res, '/buy/config', parseBody);
  assert.strictEqual(res.json().available_egoc, 15000, 'an unpaid checkout holds at most a quarter of the stock');

  res = fakeRes();
  await buy.handle(req('GET'), res, `/buy/status/${id}`, parseBody);
  assert.strictEqual(res.json().status, 'pending');
  assert.strictEqual(res.json().voucher, null);

  paid = true;
  res = fakeRes();
  await buy.handle(req('GET'), res, `/buy/status/${id}`, parseBody);
  const v = res.json().voucher;
  assert.strictEqual(res.json().status, 'paid');
  assert.strictEqual(v.to, to);
  assert.strictEqual(v.amount, 12_500_000_000);
  assert.match(v.id, /^[0-9a-f]{64}$/);

  res = fakeRes();
  await buy.handle(req('GET'), res, `/buy/status/${id}`, parseBody);
  assert.deepStrictEqual(res.json().voucher, v, 'asking again returns the same voucher');

  const saved = JSON.parse(fs.readFileSync(process.env.BUY_DATA, 'utf8'));
  assert.strictEqual(saved.sold, (12_500n * U).toString());
  res = fakeRes();
  await buy.handle(req('GET'), res, '/buy/config', parseBody);
  assert.strictEqual(res.json().available_egoc, 7500);
});

test('no order is taken before the mainnet starts', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ego-buy-'));
  process.env.SALE_SEED_HEX = '29'.repeat(32);
  process.env.BUY_DATA = path.join(dir, 'buy.json');
  process.env.BUY_OPENS_AT = String(Math.floor(Date.now() / 1000) + 3600);
  let calls = 0;
  const stripeRequest = async () => { calls++; return { id: 'cs_x', url: 'https://checkout.stripe.com/x' }; };
  const buy = require('./buy.js')({ stripeRequest, changenowRequest: null, cnNetwork: s => s, tiers: TIERS, launchUsd: 0.02, maxUsd: 50000 });
  const req = (method, body) => ({ method, headers: {}, socket: { remoteAddress: '1.2.3.5' }, body });
  const parseBody = async r => r.body;

  let res = fakeRes();
  await buy.handle(req('GET'), res, '/buy/config', parseBody);
  assert.strictEqual(res.json().open, false);

  res = fakeRes();
  await buy.handle(req('POST', { usd: 100, address: 'ego1yrvppacwt50e3qt5gk8zn0sv8a8da6nywcranz6y' }), res, '/buy/card', parseBody);
  assert.strictEqual(res.code, 403);
  assert.strictEqual(calls, 0);
  delete process.env.BUY_OPENS_AT;
});

function shop(name, env, stripe) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), name));
  process.env.SALE_SEED_HEX = '29'.repeat(32);
  process.env.SALE_STOCK_EGOC = '4000000';
  process.env.BUY_DATA = path.join(dir, 'buy.json');
  process.env.BUY_OPENS_AT = '0';
  if (env.raw !== undefined) fs.writeFileSync(process.env.BUY_DATA, env.raw);
  if (env.cardMax) process.env.BUY_CARD_MAX_USD = env.cardMax;
  const buy = require('./buy.js')({ stripeRequest: stripe, changenowRequest: null, cnNetwork: s => s, tiers: TIERS, launchUsd: 0.02, maxUsd: 50000 });
  delete process.env.BUY_CARD_MAX_USD;
  delete process.env.BUY_OPENS_AT;
  return async (method, url, body, ip) => {
    const res = fakeRes();
    await buy.handle({ method, headers: { 'x-real-ip': ip || '9.9.9.9' }, socket: {}, body }, res, url, async r => r.body);
    return res;
  };
}
const TO = 'ego1yrvppacwt50e3qt5gk8zn0sv8a8da6nywcranz6y';

test('unpaid orders cannot take the sale away from people who pay', async () => {
  let n = 0;
  const call = shop('ego-buy-hold-', { cardMax: '50000' }, async () => ({ id: `cs_hold_${++n}`, url: 'https://checkout.stripe.com/x' }));
  for (let i = 0; i < 40; i++) await call('POST', '/buy/card', { usd: 20000, address: TO }, `10.0.0.${i}`);
  assert.strictEqual((await call('GET', '/buy/config')).json().available_egoc, 3_000_000);
  assert.strictEqual((await call('POST', '/buy/card', { usd: 1000, address: TO }, '8.8.8.8')).code, 200);
});

test('a new order from the same place replaces its older unpaid one', async () => {
  let n = 0;
  const call = shop('ego-buy-same-', {}, async () => ({ id: `cs_same_${++n}`, url: 'https://checkout.stripe.com/x' }));
  await call('POST', '/buy/card', { usd: 800, address: TO });
  await call('POST', '/buy/card', { usd: 80, address: TO });
  assert.strictEqual((await call('GET', '/buy/config')).json().available_egoc, 3_990_000);
});

test('cards are checked with the bank and have their own limit', async () => {
  const sent = [];
  const call = shop('ego-buy-card-', {}, async (m, p, f) => { sent.push(f); return { id: 'cs_card_1', url: 'https://checkout.stripe.com/x' }; });
  assert.strictEqual((await call('POST', '/buy/card', { usd: 2001, address: TO })).code, 400);
  assert.strictEqual((await call('POST', '/buy/card', { usd: 2000, address: TO })).code, 200);
  assert.strictEqual(sent.length, 1);
  assert.strictEqual(sent[0]['payment_method_options[card][request_three_d_secure]'], 'any');
  assert.ok(Number(sent[0].expires_at) > Date.now() / 1000 + 1800);
});

test('a damaged sales record turns Buy off instead of starting from zero', async () => {
  const call = shop('ego-buy-broken-', { raw: '{"sold":"12' }, async () => ({ id: 'x', url: 'x' }));
  assert.strictEqual((await call('GET', '/buy/config')).code, 503);
  assert.strictEqual((await call('POST', '/buy/card', { usd: 100, address: TO })).code, 503);
  assert.strictEqual(fs.readFileSync(process.env.BUY_DATA, 'utf8'), '{"sold":"12');
});
