const fs = require('fs');
const path = require('path');
const crypto = require('crypto');

const UEGOC = 1_000_000n;
const MICRO_USD = 1_000_000n;
const ADDRESS_RE = /^ego1[02-9ac-hj-np-z]{38,60}$/;
const CARD_HOLD_MS = 2 * 3600 * 1000;
const CRYPTO_HOLD_MS = 24 * 3600 * 1000;
const CHECKOUTS_PER_HOUR = 20;
const UNPAID_SHARE = 4n;
const CARD_MAX_USD = 2000;

function microUsd(price) {
  return BigInt(Math.round(price * 1_000_000));
}

function priceLadder(tiers, launchUsd) {
  return tiers
    .map(t => ({ label: t.label, price: microUsd(t.price), cap: BigInt(t.cap) * UEGOC }))
    .concat([{ label: 'Launch', price: microUsd(launchUsd), cap: null }]);
}

function quote(ladder, position, usdMicro) {
  let egoc = 0n;
  let left = usdMicro;
  let start = 0n;
  for (const tier of ladder) {
    const end = tier.cap === null ? null : start + tier.cap;
    if (end !== null && position >= end) {
      start = end;
      continue;
    }
    const room = end === null ? null : end - (position > start ? position : start);
    const roomCost = room === null ? null : (room * tier.price) / UEGOC;
    if (roomCost === null || left <= roomCost) {
      egoc += (left * UEGOC) / tier.price;
      left = 0n;
      break;
    }
    egoc += room;
    left -= roomCost;
    position = end;
    start = end;
  }
  return egoc;
}

function currentTier(ladder, position) {
  let start = 0n;
  for (const tier of ladder) {
    if (tier.cap === null || position < start + tier.cap) {
      return { label: tier.label, price: tier.price, left: tier.cap === null ? null : start + tier.cap - position };
    }
    start += tier.cap;
  }
  return null;
}

function voucherId(paymentId) {
  return crypto.createHash('sha256').update('ego/sale/v1/' + paymentId).digest('hex');
}

function loadState(file) {
  try {
    const s = JSON.parse(fs.readFileSync(file, 'utf8'));
    return { sold: BigInt(s.sold || '0'), payments: s.payments || {} };
  } catch (e) {
    if (e.code === 'ENOENT') return { sold: 0n, payments: {} };
    console.error(`Buy: ${file} cannot be read (${e.message}). Buy stays off until it is repaired.`);
    return null;
  }
}

function saveState(file, state) {
  const tmp = file + '.tmp';
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(tmp, JSON.stringify({ sold: state.sold.toString(), payments: state.payments }));
  fs.renameSync(tmp, file);
}

module.exports = function buyRoutes(opts) {
  const { stripeRequest, changenowRequest, cnNetwork, tiers, launchUsd, maxUsd } = opts;
  const successUrl = process.env.BUY_SUCCESS_URL || 'https://pay.egoblockchain.com/buy/done';
  const cancelUrl = process.env.BUY_CANCEL_URL || 'https://pay.egoblockchain.com/buy/cancelled';
  const seedHex = (process.env.SALE_SEED_HEX || '').trim().toLowerCase();
  const stock = BigInt(process.env.SALE_STOCK_EGOC || '4000000') * UEGOC;
  const treasury = (process.env.BUY_TREASURY_USDT_TRC20 || '').trim();
  const dataFile = process.env.BUY_DATA || '/home/ubuntu/ego-payments/buy.json';
  const opensAt = Number(process.env.BUY_OPENS_AT || '1798761600') * 1000;
  const ladder = priceLadder(tiers, launchUsd);
  const signer = seedHex ? require('./sale-signer.cjs') : null;
  const saleAddress = signer ? signer.saleAddress(seedHex) : '';
  const loaded = loadState(dataFile);
  const state = loaded || { sold: 0n, payments: {} };
  const cardMaxUsd = Math.min(maxUsd, Number(process.env.BUY_CARD_MAX_USD) || CARD_MAX_USD);
  const recent = new Map();
  const lastOrder = new Map();

  if (!signer) console.warn('WARNING: SALE_SEED_HEX not set — /buy/* is off.');
  else console.log(`Buy: sale wallet ${saleAddress}, stock ${stock / UEGOC} EGOC, sold ${state.sold / UEGOC} EGOC`);

  function reserved(now) {
    let r = 0n;
    for (const p of Object.values(state.payments)) {
      if (p.status === 'pending' && now < p.hold_until) r += BigInt(p.egoc_micro);
    }
    const most = (stock - state.sold) / UNPAID_SHARE;
    return r > most ? (most > 0n ? most : 0n) : r;
  }

  function hold(ip, payment, now) {
    const before = state.payments[lastOrder.get(ip)];
    if (before && before.status === 'pending' && before.hold_until > now) before.hold_until = now;
    lastOrder.set(ip, payment.id);
    state.payments[payment.id] = payment;
    saveState(dataFile, state);
  }

  function available(now) {
    const a = stock - state.sold - reserved(now);
    return a > 0n ? a : 0n;
  }

  function limited(ip, now) {
    const list = (recent.get(ip) || []).filter(t => now - t < 3600 * 1000);
    if (list.length >= CHECKOUTS_PER_HOUR) return true;
    list.push(now);
    recent.set(ip, list);
    return false;
  }

  function issue(p) {
    if (p.voucher) return p.voucher;
    const amount = BigInt(p.egoc_micro);
    p.voucher = signer.signVoucher(seedHex, voucherId(p.id), p.address, amount);
    p.status = 'paid';
    p.paid_at = Date.now();
    state.sold += amount;
    saveState(dataFile, state);
    console.log(`Buy: voucher ${p.voucher.id} for ${amount} uEGOC to ${p.address} (${p.method} ${p.id})`);
    return p.voucher;
  }

  function send(res, code, body) {
    res.writeHead(code);
    res.end(JSON.stringify(body));
  }

  function config(now) {
    const position = state.sold + reserved(now);
    const tier = currentTier(ladder, position);
    return {
      sale_wallet: saleAddress,
      price_usd: tier ? Number(tier.price) / 1e6 : launchUsd,
      tier_label: tier ? tier.label : 'Launch',
      tier_left_egoc: tier && tier.left !== null ? Number(tier.left / UEGOC) : null,
      launch_usd: launchUsd,
      tiers,
      available_egoc: Number(available(now) / UEGOC),
      min_usd: 10,
      max_usd: maxUsd,
      card_max_usd: cardMaxUsd,
      open: now >= opensAt,
      opens_at: Math.floor(opensAt / 1000),
      card: true,
      crypto: Boolean(treasury && changenowRequest),
    };
  }

  function prepare(body, now) {
    const address = String(body.address || '').trim();
    if (!ADDRESS_RE.test(address)) return { error: 'That is not a mainnet wallet address (ego1…)' };
    const usd = Number(body.usd);
    if (!Number.isFinite(usd) || usd < 10) return { error: 'The minimum is $10' };
    if (usd > maxUsd) return { error: `The maximum is $${maxUsd}` };
    const usdMicro = BigInt(Math.round(usd * 100)) * 10_000n;
    const egoc = quote(ladder, state.sold + reserved(now), usdMicro);
    if (egoc <= 0n) return { error: 'Nothing to buy for that amount' };
    if (egoc > available(now)) {
      return { error: `Only ${Number(available(now) / UEGOC).toLocaleString('en-US')} EGOC are for sale right now. Try a smaller amount or come back after the next refill.` };
    }
    return { address, usd, usdMicro, egoc };
  }

  async function handle(req, res, url, parseBody) {
    if (!url.startsWith('/buy/')) return false;
    const now = Date.now();
    if (!signer || !loaded) {
      send(res, 503, { error: 'Buy is not open yet' });
      return true;
    }

    if (req.method === 'POST' && now < opensAt) {
      send(res, 403, { error: `Buy opens with the mainnet on ${new Date(opensAt).toUTCString()}` });
      return true;
    }

    if (req.method === 'GET' && url === '/buy/config') {
      send(res, 200, config(now));
      return true;
    }

    if (req.method === 'GET' && url === '/buy/cancelled') {
      res.setHeader('Content-Type', 'text/html; charset=utf-8');
      res.writeHead(200);
      res.end('<!DOCTYPE html><html><head><meta charset="utf-8"><title>Payment cancelled</title></head><body style="font-family:system-ui;background:#0b0f0c;color:#e8f5e9;display:flex;min-height:100vh;align-items:center;justify-content:center;margin:0"><div style="text-align:center;max-width:420px;padding:24px"><h1>Payment cancelled</h1><p>Nothing was charged. You can close this tab and try again in Ego Desktop.</p></div></body></html>');
      return true;
    }

    if (req.method === 'GET' && url === '/buy/done') {
      res.setHeader('Content-Type', 'text/html; charset=utf-8');
      res.writeHead(200);
      res.end('<!DOCTYPE html><html><head><meta charset="utf-8"><title>Payment received</title></head><body style="font-family:system-ui;background:#0b0f0c;color:#e8f5e9;display:flex;min-height:100vh;align-items:center;justify-content:center;margin:0"><div style="text-align:center;max-width:420px;padding:24px"><h1 style="color:#b6f36a">Payment received</h1><p>Go back to Ego Desktop. Your EGOC arrive in your wallet within a minute or two.</p><p style="opacity:.6">You can close this tab.</p></div></body></html>');
      return true;
    }

    const ip = String(req.headers['x-real-ip'] || req.socket.remoteAddress || '');

    if (req.method === 'POST' && url === '/buy/card') {
      if (limited(ip, now)) return send(res, 429, { error: 'Too many checkouts, try again in an hour' }), true;
      const q = prepare(await parseBody(req), now);
      if (q.error) return send(res, 400, { error: q.error }), true;
      if (q.usd > cardMaxUsd) return send(res, 400, { error: `The maximum by card is $${cardMaxUsd}. Pay with crypto for more.` }), true;
      const egocWhole = Number(q.egoc / UEGOC);
      const session = await stripeRequest('POST', '/v1/checkout/sessions', {
        'mode': 'payment',
        'line_items[0][price_data][currency]': 'usd',
        'line_items[0][price_data][product_data][name]': `${egocWhole.toLocaleString('en-US')} EGOC`,
        'line_items[0][price_data][unit_amount]': String(Math.round(q.usd * 100)),
        'line_items[0][quantity]': '1',
        'payment_method_types[0]': 'card',
        'payment_method_options[card][request_three_d_secure]': 'any',
        'expires_at': String(Math.floor((now + CARD_HOLD_MS) / 1000)),
        'success_url': successUrl,
        'cancel_url': cancelUrl,
        'metadata[egoc_micro]': q.egoc.toString(),
        'metadata[address]': q.address,
        'metadata[round]': 'ego-buy',
      });
      if (session.error) return send(res, 400, { error: session.error.message }), true;
      hold(ip, {
        id: session.id,
        method: 'card',
        address: q.address,
        usd: q.usd,
        egoc_micro: q.egoc.toString(),
        status: 'pending',
        created: now,
        hold_until: now + CARD_HOLD_MS,
      }, now);
      send(res, 200, { payment_id: session.id, checkout_url: session.url, egoc_micro: q.egoc.toString(), usd: q.usd });
      return true;
    }

    if (req.method === 'POST' && url === '/buy/crypto') {
      if (!treasury || !changenowRequest) return send(res, 503, { error: 'Paying with crypto is not open yet' }), true;
      if (limited(ip, now)) return send(res, 429, { error: 'Too many checkouts, try again in an hour' }), true;
      const body = await parseBody(req);
      const coin = String(body.coin || '').toLowerCase();
      const amount = Number(body.amount);
      if (!/^[a-z0-9]{2,10}$/.test(coin) || !Number.isFinite(amount) || amount <= 0) {
        return send(res, 400, { error: 'Choose a coin and an amount' }), true;
      }
      const common = `fromCurrency=${coin}&toCurrency=usdt&fromNetwork=${cnNetwork(coin)}&toNetwork=trx&flow=standard`;
      const est = await changenowRequest('GET', `/v2/exchange/estimated-amount?${common}&fromAmount=${amount}&type=direct`);
      if (est.error || !(est.toAmount > 0)) return send(res, 400, { error: est.message || 'That coin or amount cannot be swapped right now' }), true;
      const q = prepare({ address: body.address, usd: Math.floor(est.toAmount * 100) / 100 }, now);
      if (q.error) return send(res, 400, { error: q.error }), true;
      const created = await changenowRequest('POST', '/v2/exchange', {
        fromCurrency: coin,
        toCurrency: 'usdt',
        fromNetwork: cnNetwork(coin),
        toNetwork: 'trx',
        fromAmount: String(amount),
        toAddress: treasury,
        flow: 'standard',
        type: 'direct',
      });
      if (created.error || !created.id) return send(res, 400, { error: created.message || 'The swap could not be created' }), true;
      const id = 'cn_' + created.id;
      hold(ip, {
        id,
        method: 'crypto',
        cn_id: created.id,
        coin,
        pay_amount: amount,
        address: q.address,
        usd: q.usd,
        expected_usdt_micro: q.usdMicro.toString(),
        egoc_micro: q.egoc.toString(),
        status: 'pending',
        created: now,
        hold_until: now + CRYPTO_HOLD_MS,
      }, now);
      send(res, 200, {
        payment_id: id,
        deposit_address: created.payinAddress || '',
        deposit_extra_id: created.payinExtraId || null,
        pay_amount: amount,
        coin,
        egoc_micro: q.egoc.toString(),
        usd: q.usd,
      });
      return true;
    }

    const m = url.match(/^\/buy\/status\/([A-Za-z0-9_]{6,200})$/);
    if (req.method === 'GET' && m) {
      const p = state.payments[m[1]];
      if (!p) return send(res, 404, { error: 'Unknown payment' }), true;
      if (!p.voucher && p.status === 'pending') {
        if (p.method === 'card') {
          const s = await stripeRequest('GET', `/v1/checkout/sessions/${encodeURIComponent(p.id)}`, null);
          if (!s.error && s.payment_status === 'paid' && s.amount_total === Math.round(p.usd * 100)) issue(p);
          else if (!s.error && s.status === 'expired') { p.status = 'expired'; saveState(dataFile, state); }
        } else if (p.method === 'crypto') {
          const s = await changenowRequest('GET', `/v2/exchange/by-id?id=${encodeURIComponent(p.cn_id)}`);
          if (!s.error && s.status === 'finished' && s.payoutAddress === treasury && Number(s.amountTo) > 0) {
            const got = BigInt(Math.floor(Number(s.amountTo) * 1e6));
            const want = BigInt(p.expected_usdt_micro);
            if (got < want) p.egoc_micro = ((BigInt(p.egoc_micro) * got) / want).toString();
            issue(p);
          } else if (!s.error && ['failed', 'refunded', 'expired'].includes(s.status)) {
            p.status = s.status;
            saveState(dataFile, state);
          }
        }
      }
      send(res, 200, { payment_id: p.id, status: p.status, egoc_micro: p.egoc_micro, address: p.address, voucher: p.voucher || null });
      return true;
    }

    send(res, 404, { error: 'Not found' });
    return true;
  }

  return { handle, quote: (position, usdMicro) => quote(ladder, position, usdMicro), currentTier: position => currentTier(ladder, position) };
};

module.exports.quote = quote;
module.exports.priceLadder = priceLadder;
module.exports.voucherId = voucherId;
