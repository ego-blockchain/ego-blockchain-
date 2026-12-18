'use strict';

const crypto = require('crypto');
const readline = require('readline');
const signer = require('./sale-signer.cjs');

function rows(phrase) {
  const words = phrase.split(' ');
  const out = [];
  for (let r = 0; r < 4; r++) {
    out.push(words.slice(r * 6, r * 6 + 6).map((w, i) => `${String(r * 6 + i + 1).padStart(2)}. ${w.padEnd(10)}`).join(' ').trimEnd());
  }
  return out.join('\n');
}

function cleanWords(text) {
  return text
    .toLowerCase()
    .replace(/[,;"']/g, ' ')
    .split(/\s+/)
    .map(t => t.replace(/^\d+[.):-]*/, ''))
    .filter(Boolean);
}

function withExtraPassword(seedHex, extra) {
  if (!extra) return seedHex;
  const salt = Buffer.concat([Buffer.from('ego/wallet-passphrase/v1:'), Buffer.from(seedHex, 'hex')]);
  return crypto.pbkdf2Sync(Buffer.from(extra.normalize('NFKD')), salt, 210000, 32, 'sha512').toString('hex');
}

let reader = null;
const lines = [];
const waiting = [];

function ask(question) {
  if (!reader) {
    reader = readline.createInterface({ input: process.stdin });
    reader.on('line', l => (waiting.length ? waiting.shift()(l) : lines.push(l)));
    reader.on('close', () => { while (waiting.length) waiting.shift()(''); });
  }
  process.stdout.write(question);
  return new Promise(resolve => (lines.length ? resolve(lines.shift()) : waiting.push(resolve)));
}

async function main() {
  const cmd = process.argv[2];
  if (cmd === 'new') {
    const seed = crypto.randomBytes(32).toString('hex');
    console.log(`Mainnet address: ${signer.saleAddress(seed)}`);
    console.log('');
    console.log('Recovery words. Write them on paper, then close this window:');
    console.log(rows(await signer.phraseFor(seed)));
  } else if (cmd === 'address') {
    const words = cleanWords(await ask('Type the 24 words, then press Enter: '));
    if (words.length !== 24) throw new Error(`Found ${words.length} words, not 24. Type all 24 on one line with spaces between them.`);
    const unknown = words.map((w, i) => [i + 1, w]).filter(([, w]) => !signer.isWord(w));
    if (unknown.length) throw new Error(unknown.map(([n, w]) => `Word ${n} "${w}" is not a recovery word, check its spelling.`).join('\n'));
    let entropy;
    try { entropy = signer.seedFromPhrase(words.join(' ')); } catch (_) {
      throw new Error('All 24 are real words, but one of them is wrong or two are swapped. Check them against your paper in order.');
    }
    const extra = await ask('Extra password for these words (press Enter if you never set one): ');
    const seed = withExtraPassword(entropy, extra);
    console.log(`Mainnet address: ${signer.saleAddress(seed)}`);
    console.log(`Testnet address: ${signer.testnetAddress(seed)}`);
    console.log(`Testnet address, old form: ${signer.testnetOldAddress(seed)}`);
  } else {
    console.log('usage: node wallet-tool.js new | address');
    process.exitCode = 2;
  }
}

main()
  .catch(e => { console.error(e.message); process.exitCode = 1; })
  .finally(() => { if (reader) reader.close(); });
