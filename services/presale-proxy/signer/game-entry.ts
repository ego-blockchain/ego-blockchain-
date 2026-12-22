import { bech32m } from '../../../extension/node_modules/bech32/dist/index.js';
import { addressForSeed, buildSignedEgoTx } from '../../../extension/src/shared/crypto';

type Net = 'testnet' | 'mainnet';

function seedOf(seedHex: string): Uint8Array {
  if (!/^[0-9a-f]{64}$/.test(seedHex)) throw new Error('the game seed must be 64 lowercase hex characters');
  return Uint8Array.from(seedHex.match(/../g)!.map(h => parseInt(h, 16)));
}

export function gameAddress(seedHex: string, net: Net): string {
  const seed = seedOf(seedHex);
  const a = addressForSeed(seed, net);
  seed.fill(0);
  return a;
}

export function validAddress(address: string, net: Net): boolean {
  try {
    const d = bech32m.decode(address, 90);
    if (d.prefix !== (net === 'mainnet' ? 'ego' : 'egot')) return false;
    const bytes = bech32m.fromWords(d.words);
    return bytes.length === 21 && bytes[0] >> 5 === 1;
  } catch {
    return false;
  }
}

export function signTransfer(
  seedHex: string,
  net: Net,
  to: string,
  amountUegoc: number,
  nonce: number,
  feeUegoc: number,
  memo: string,
  txVersion: number,
) {
  const seed = seedOf(seedHex);
  const from = addressForSeed(seed, net);
  const tx = buildSignedEgoTx(seed, from, to, amountUegoc, nonce, feeUegoc, memo, 'transfer', txVersion, net === 'mainnet' ? 0 : 1);
  seed.fill(0);
  return tx;
}
