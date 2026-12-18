import nacl from '../../../extension/node_modules/tweetnacl/nacl-fast.js';
import { ml_dsa44 } from '../../../extension/node_modules/@noble/post-quantum/ml-dsa.js';
import { addressForSeed, dilithiumKeys, seedToMnemonic, mnemonicToSeed, publicKeyToAddress } from '../../../extension/src/shared/crypto';
import { WORDLIST } from '../../../extension/src/shared/wordlist';

const hex = (b: Uint8Array): string => Array.from(b, x => x.toString(16).padStart(2, '0')).join('');

function seedOf(seedHex: string): Uint8Array {
  if (!/^[0-9a-f]{64}$/.test(seedHex)) throw new Error('the sale seed must be 64 lowercase hex characters');
  return Uint8Array.from(seedHex.match(/../g)!.map(h => parseInt(h, 16)));
}

export function saleAddress(seedHex: string): string {
  return addressForSeed(seedOf(seedHex), 'mainnet');
}

export function isWord(word: string): boolean {
  return WORDLIST.includes(word);
}

export function testnetAddress(seedHex: string): string {
  return addressForSeed(seedOf(seedHex), 'testnet');
}

export function testnetOldAddress(seedHex: string): string {
  const dil = dilithiumKeys(seedOf(seedHex));
  dil.secretKey.fill(0);
  return publicKeyToAddress(dil.publicKey);
}

export async function phraseFor(seedHex: string): Promise<string> {
  const seed = seedOf(seedHex);
  const words = await seedToMnemonic(seed);
  seed.fill(0);
  return words.join(' ');
}

export function seedFromPhrase(phrase: string): string {
  const seed = mnemonicToSeed(phrase.trim().split(/\s+/));
  if (!seed) throw new Error('these are not 24 valid recovery words');
  const out = hex(seed);
  seed.fill(0);
  return out;
}

export function voucherMessage(sale: string, id: string, to: string, amount: bigint): Uint8Array {
  return new TextEncoder().encode(`ego/sale-voucher/v1\n0\n${sale}\n${id}\n${to}\n${amount.toString()}`);
}

export function signVoucher(seedHex: string, id: string, to: string, amount: bigint) {
  const seed = seedOf(seedHex);
  const sale = addressForSeed(seed, 'mainnet');
  const msg = voucherMessage(sale, id, to, amount);
  const ed = nacl.sign.keyPair.fromSeed(seed);
  const edSig = nacl.sign.detached(msg, ed.secretKey);
  const dil = dilithiumKeys(seed);
  const dilSig = ml_dsa44.sign(msg, dil.secretKey, { extraEntropy: false });
  dil.secretKey.fill(0);
  ed.secretKey.fill(0);
  seed.fill(0);
  return {
    id,
    to,
    amount: Number(amount),
    ed25519_pubkey: hex(ed.publicKey),
    dilithium_pubkey: hex(dil.publicKey),
    ed25519_signature: hex(edSig),
    dilithium_signature: hex(dilSig),
  };
}
