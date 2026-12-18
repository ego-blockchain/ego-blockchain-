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

function ask(question) {
  const rl = readline.createInterface({ input: process.stdin, output: process.stdout });
  return new Promise(resolve => rl.question(question, a => { rl.close(); resolve(a); }));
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
    const seed = signer.seedFromPhrase(await ask('Type the 24 words, then press Enter: '));
    console.log(`Mainnet address: ${signer.saleAddress(seed)}`);
    console.log(`Testnet address: ${signer.testnetAddress(seed)}`);
  } else {
    console.log('usage: node wallet-tool.js new | address');
    process.exitCode = 2;
  }
}

main().catch(e => { console.error(e.message); process.exitCode = 1; });
