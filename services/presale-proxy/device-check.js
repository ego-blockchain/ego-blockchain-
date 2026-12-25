'use strict';
const crypto = require('crypto');

const HOSTS = ['https://api.devicecheck.apple.com', 'https://api.development.devicecheck.apple.com'];
const MAX_STARTS = 3;
const TOKEN_MAX = 8_192;

function b64url(data) {
  return Buffer.from(data).toString('base64url');
}

function createDeviceCheck(opts = {}) {
  const env = opts.env || process.env;
  const fetcher = opts.fetch || fetch;
  const clock = opts.now || (() => Date.now());
  const keyId = String(env.APPLE_DEVICECHECK_KEY_ID || '').trim();
  const teamId = String(env.APPLE_TEAM_ID || '').trim();
  let key = null;
  try {
    const pem = String(env.APPLE_DEVICECHECK_KEY || '').replace(/\\n/g, '\n').trim();
    if (pem) key = crypto.createPrivateKey(pem);
  } catch (e) {
    console.error('Game: the Apple DeviceCheck key cannot be read');
  }
  const ready = Boolean(key && keyId && teamId);
  let line = Promise.resolve();

  function bearer() {
    const head = b64url(JSON.stringify({ alg: 'ES256', kid: keyId }));
    const body = b64url(JSON.stringify({ iss: teamId, iat: Math.floor(clock() / 1000) }));
    const sig = crypto.sign('sha256', Buffer.from(`${head}.${body}`), { key, dsaEncoding: 'ieee-p1363' });
    return `${head}.${body}.${b64url(sig)}`;
  }

  async function ask(host, path, token, extra) {
    const res = await fetcher(`${host}/v1/${path}`, {
      method: 'POST',
      headers: { authorization: `Bearer ${bearer()}`, 'content-type': 'application/json' },
      body: JSON.stringify({ device_token: token, transaction_id: crypto.randomUUID(), timestamp: clock(), ...extra }),
      signal: AbortSignal.timeout(10_000),
    });
    return { code: res.status, text: await res.text() };
  }

  async function count(token) {
    for (const host of HOSTS) {
      const r = await ask(host, 'query_two_bits', token, {});
      if (r.code === 200) {
        let bits = null;
        try { bits = JSON.parse(r.text); } catch (e) { bits = null; }
        if (bits && typeof bits.bit0 === 'boolean' && typeof bits.bit1 === 'boolean') {
          return { host, used: (bits.bit0 ? 1 : 0) + (bits.bit1 ? 2 : 0) };
        }
        if (/bit state/i.test(r.text)) return { host, used: 0 };
        throw new Error('Apple sent an answer that cannot be read');
      }
      if (r.code !== 400) throw new Error(`Apple answered ${r.code}`);
    }
    return null;
  }

  async function take(token) {
    const now = await count(token);
    if (!now) return 'bad_device';
    if (now.used >= MAX_STARTS) return 'device_used';
    const next = now.used + 1;
    const r = await ask(now.host, 'update_two_bits', token, { bit0: (next & 1) === 1, bit1: (next & 2) === 2 });
    if (r.code !== 200) throw new Error(`Apple answered ${r.code}`);
    return 'ok';
  }

  function claim(token) {
    if (!ready) return Promise.resolve('closed');
    if (typeof token !== 'string' || !token || token.length > TOKEN_MAX) return Promise.resolve('bad_device');
    const turn = line.then(() => take(token));
    line = turn.catch(() => {});
    return turn;
  }

  return { ready, claim };
}

module.exports = { createDeviceCheck, MAX_STARTS };
