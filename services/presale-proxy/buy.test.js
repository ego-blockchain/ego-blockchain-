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
  await buy.handle(req('POST', { usd: 100, address: to }), res, '/buy/card', parseBody);
  assert.strictEqual(res.code, 400, 'the first checkout holds 12,500 of the 20,000 for sale');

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
