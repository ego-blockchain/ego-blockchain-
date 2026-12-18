'use strict';

const fs = require('fs');
const crypto = require('crypto');
const signer = require('./sale-signer.cjs');

const ENV_FILE = process.env.SALE_ENV_FILE || '/etc/ego-payments.env';

function readSeed(text) {
  const line = text.split(/\r?\n/).find(l => /^\s*SALE_SEED_HEX\s*=/.test(l));
  return line ? line.split('=').slice(1).join('=').trim().toLowerCase() : '';
}

function writeSeed(seedHex) {
  const text = fs.existsSync(ENV_FILE) ? fs.readFileSync(ENV_FILE, 'utf8') : '';
  if (readSeed(text)) throw new Error(`${ENV_FILE} already holds a sale key; it is never replaced`);
  const kept = text.split(/\r?\n/).filter(l => !/^\s*SALE_SEED_HEX\s*=/.test(l));
  while (kept.length && kept[kept.length - 1] === '') kept.pop();
  kept.push(`SALE_SEED_HEX=${seedHex}`, '');
  const st = fs.existsSync(ENV_FILE) ? fs.statSync(ENV_FILE) : null;
  const tmp = `${ENV_FILE}.tmp-${process.pid}`;
  fs.writeFileSync(tmp, kept.join('\n'), { mode: 0o600 });
  if (st) {
    fs.chmodSync(tmp, st.mode & 0o777);
    try { fs.chownSync(tmp, st.uid, st.gid); } catch (_) {}
  }
  fs.renameSync(tmp, ENV_FILE);
}

function currentSeed() {
  const seed = fs.existsSync(ENV_FILE) ? readSeed(fs.readFileSync(ENV_FILE, 'utf8')) : '';
  if (!seed) throw new Error(`${ENV_FILE} holds no sale key yet`);
  return seed;
}

async function readStdin() {
  const chunks = [];
  for await (const c of process.stdin) chunks.push(c);
  return Buffer.concat(chunks).toString('utf8');
}

async function main() {
  const cmd = process.argv[2];
  if (cmd === 'new') {
    const seed = crypto.randomBytes(32).toString('hex');
    writeSeed(seed);
    console.log(signer.saleAddress(seed));
  } else if (cmd === 'address') {
    console.log(signer.saleAddress(currentSeed()));
  } else if (cmd === 'words') {
    console.log(await signer.phraseFor(currentSeed()));
  } else if (cmd === 'restore') {
    const seed = signer.seedFromPhrase(await readStdin());
    writeSeed(seed);
    console.log(signer.saleAddress(seed));
  } else {
    console.log('usage: node sale-key.js new | address | words | restore < words.txt');
    process.exitCode = 2;
  }
}

if (require.main === module) {
  main().catch(e => { console.error(e.message); process.exitCode = 1; });
}

module.exports = { readSeed };
