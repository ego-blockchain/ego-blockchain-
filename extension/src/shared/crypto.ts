import nacl from 'tweetnacl';
import { blake2s } from 'blakejs';
import { blake3 } from '@noble/hashes/blake3';
import { bech32m } from 'bech32';
import { ml_dsa44 } from '@noble/post-quantum/ml-dsa.js';

import { WORDLIST } from './wordlist';

export function generateSeed(): Uint8Array {
  return crypto.getRandomValues(new Uint8Array(32));
}

// Encodes seed exactly like Ego Desktop's generate_recovery_phrase():
// buf = seed(32) || blake2s256(seed)[0], split into 24 x 11-bit indices.
export async function seedToMnemonic(seed: Uint8Array): Promise<string[]> {
  const checksum = blake2s(seed, undefined, 32)[0];

  const data = new Uint8Array(33);
  data.set(seed);
  data[32] = checksum;

  const words: string[] = [];
  for (let i = 0; i < 24; i++) {
    const bitOffset = i * 11;
    const byteIdx = Math.floor(bitOffset / 8);
    const bitShift = bitOffset % 8;

    const b0 = data[byteIdx] ?? 0;
    const b1 = data[byteIdx + 1] ?? 0;
    const b2 = data[byteIdx + 2] ?? 0;

    const raw = (b0 << 16) | (b1 << 8) | b2;
    const index = ((raw >> (13 - bitShift)) & 0x7ff) % WORDLIST.length;
    words.push(WORDLIST[index]);
  }
  return words;
}

// Decodes an Ego Desktop recovery phrase. The desktop wordlist contains a
// few duplicated words, so every occurrence position is tried as a candidate
// and the blake2s checksum picks the correct combination.
export function mnemonicToSeed(words: string[]): Uint8Array | null {
  if (words.length !== 24) return null;

  const positions = new Map<string, number[]>();
  WORDLIST.forEach((w, i) => {
    const list = positions.get(w);
    if (list) list.push(i); else positions.set(w, [i]);
  });

  const candidates: number[][] = [];
  for (const raw of words) {
    const found = positions.get(raw.toLowerCase().trim());
    if (!found) return null;
    candidates.push(found);
  }

  const totalCombos = candidates.reduce((n, c) => n * c.length, 1);
  if (totalCombos > 256) return null;

  const tryCombo = (indices: number[]): Uint8Array | null => {
    const buf = new Uint8Array(33);
    for (let i = 0; i < 24; i++) {
      const bitOffset = i * 11;
      const byteIdx = Math.floor(bitOffset / 8);
      const bitShift = bitOffset % 8;
      const raw = (indices[i] & 0x7ff) << (13 - bitShift);
      buf[byteIdx] |= (raw >> 16) & 0xff;
      if (byteIdx + 1 < 33) buf[byteIdx + 1] |= (raw >> 8) & 0xff;
      if (byteIdx + 2 < 33) buf[byteIdx + 2] |= raw & 0xff;
    }
    const seed = buf.slice(0, 32);
    if (blake2s(seed, undefined, 32)[0] !== buf[32]) return null;
    return seed;
  };

  const combo = new Array<number>(24);
  const search = (pos: number): Uint8Array | null => {
    if (pos === 24) return tryCombo(combo);
    for (const idx of candidates[pos]) {
      combo[pos] = idx;
      const result = search(pos + 1);
      if (result) return result;
    }
    return null;
  };

  return search(0);
}

export function hexToSeed(hex: string): Uint8Array | null {
  const clean = hex.replace(/\s/g, '').toLowerCase();
  if (!/^[0-9a-f]{64}$/.test(clean)) return null;
  const bytes = new Uint8Array(32);
  for (let i = 0; i < 32; i++) {
    bytes[i] = parseInt(clean.slice(i * 2, i * 2 + 2), 16);
  }
  return bytes;
}

export function seedToHex(seed: Uint8Array): string {
  return Array.from(seed).map(b => b.toString(16).padStart(2, '0')).join('');
}

export function seedToKeypair(seed: Uint8Array): { privateKey: Uint8Array; publicKey: Uint8Array } {

  const keypair = nacl.sign.keyPair.fromSeed(seed);
  return {
    privateKey: keypair.secretKey.slice(0, 32),
    publicKey: keypair.publicKey,
  };
}

function addressFromDigest(digest: Uint8Array, hrp: string): string {
  const ADDRESS_VERSION = 0b001;
  const EOA = 0;
  const payload = new Uint8Array(21);
  payload[0] = (ADDRESS_VERSION << 5) | EOA;
  payload.set(digest.slice(0, 20), 1);
  return bech32m.encode(hrp, bech32m.toWords(payload));
}

function concatBytes(...parts: Uint8Array[]): Uint8Array {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) {
    out.set(p, at);
    at += p.length;
  }
  return out;
}

export function publicKeyToAddress(pubkey: Uint8Array): string {
  const input = concatBytes(new TextEncoder().encode('ego/addr/v1'), u32le(1), pubkey);
  return addressFromDigest(blake2s(input, undefined, 32), 'egot');
}

export function hybridAddress(edPubkey: Uint8Array, dilithiumPubkey: Uint8Array): string {
  const input = concatBytes(new TextEncoder().encode('ego/addr/hybrid/v1'), u32le(0), edPubkey, blake3(dilithiumPubkey));
  return addressFromDigest(blake2s(input, undefined, 32), 'ego');
}

export function addressForSeed(seed: Uint8Array, network: 'testnet' | 'mainnet'): string {
  const { publicKey } = seedToKeypair(seed);
  if (network === 'testnet') return publicKeyToAddress(publicKey);
  const dil = dilithiumKeys(seed);
  dil.secretKey.fill(0);
  return hybridAddress(publicKey, dil.publicKey);
}

function u32le(n: number): Uint8Array {
  const b = new Uint8Array(4);
  new DataView(b.buffer).setUint32(0, n, true);
  return b;
}

function u64le(n: bigint): Uint8Array {
  const b = new Uint8Array(8);
  new DataView(b.buffer).setBigUint64(0, n, true);
  return b;
}

function toHex(b: Uint8Array): string {
  return Array.from(b).map(x => x.toString(16).padStart(2, '0')).join('');
}

// Byte-identical mirror of Ego Desktop's ledger::tx_signing_bytes_v2:
// "ego/tx/v2:" chain_id ':' from ':' to ':' amount_u64le ':' nonce_u64le ':'
// timestamp_i64le ':' memo_len_u32le memo
export function txSigningBytesV2(
  from: string,
  to: string,
  amountUegoc: bigint,
  nonce: bigint,
  timestamp: bigint,
  chainId: number,
  memo: string,
): Uint8Array {
  const enc = new TextEncoder();
  const memoBytes = enc.encode(memo).slice(0, 256);
  const colon = new Uint8Array([0x3a]);
  const memoLen = new Uint8Array(4);
  new DataView(memoLen.buffer).setUint32(0, memoBytes.length, true);

  const parts = [
    enc.encode('ego/tx/v2:'),
    new Uint8Array([chainId]), colon,
    enc.encode(from), colon,
    enc.encode(to), colon,
    u64le(amountUegoc), colon,
    u64le(nonce), colon,
    u64le(BigInt.asUintN(64, timestamp)), colon,
    memoLen, memoBytes,
  ];
  const total = parts.reduce((s, a) => s + a.length, 0);
  const out = new Uint8Array(total);
  let off = 0;
  for (const a of parts) { out.set(a, off); off += a.length; }
  return out;
}

// Byte-identical mirror of Ego Desktop's ledger::tx_signing_bytes_v3, which
// also signs the fee, the priority fee and the transaction type:
// "ego/tx/v3:" chain_id ':' from ':' to ':' amount_u64le ':' nonce_u64le ':'
// timestamp_i64le ':' fee_u64le ':' priority_fee_u64le ':' type_len_u32le type ':'
// memo_len_u32le memo
export function txSigningBytesV3(
  from: string,
  to: string,
  amountUegoc: bigint,
  nonce: bigint,
  timestamp: bigint,
  chainId: number,
  feeUegoc: bigint,
  priorityFeeUegoc: bigint,
  txType: string,
  memo: string,
): Uint8Array {
  const enc = new TextEncoder();
  const memoBytes = enc.encode(memo);
  if (memoBytes.length > MAX_MEMO_BYTES) {
    throw new Error(`Memo is longer than ${MAX_MEMO_BYTES} bytes`);
  }
  const typeBytes = enc.encode(txType);
  const colon = new Uint8Array([0x3a]);
  const parts = [
    enc.encode('ego/tx/v3:'),
    new Uint8Array([chainId]), colon,
    enc.encode(from), colon,
    enc.encode(to), colon,
    u64le(amountUegoc), colon,
    u64le(nonce), colon,
    u64le(BigInt.asUintN(64, timestamp)), colon,
    u64le(feeUegoc), colon,
    u64le(priorityFeeUegoc), colon,
    u32le(typeBytes.length), typeBytes, colon,
    u32le(memoBytes.length), memoBytes,
  ];
  const total = parts.reduce((s, a) => s + a.length, 0);
  const out = new Uint8Array(total);
  let off = 0;
  for (const a of parts) { out.set(a, off); off += a.length; }
  return out;
}

export const MAX_MEMO_BYTES = 256;

function txSigningBytes(
  version: number,
  from: string,
  to: string,
  amountUegoc: number,
  nonce: number,
  timestamp: number,
  chainId: number,
  feeUegoc: number,
  txType: string,
  memo: string,
): Uint8Array {
  if (version === 3) {
    return txSigningBytesV3(
      from, to, BigInt(amountUegoc), BigInt(nonce), BigInt(timestamp), chainId,
      BigInt(feeUegoc), BigInt(0), txType, memo,
    );
  }
  return txSigningBytesV2(from, to, BigInt(amountUegoc), BigInt(nonce), BigInt(timestamp), chainId, memo);
}

const ML_DSA_WALLET_TAG = new TextEncoder().encode('ego/ml-dsa-44/wallet/v1');

export function dilithiumKeys(seed: Uint8Array): { publicKey: Uint8Array; secretKey: Uint8Array } {
  const input = new Uint8Array(ML_DSA_WALLET_TAG.length + seed.length);
  input.set(ML_DSA_WALLET_TAG);
  input.set(seed, ML_DSA_WALLET_TAG.length);
  return ml_dsa44.keygen(blake2s(input, undefined, 32));
}

function dilithiumFields(seed: Uint8Array, signBytes: Uint8Array): { dilithium_pubkey: string; dilithium_signature: string } {
  const { publicKey, secretKey } = dilithiumKeys(seed);
  const sig = ml_dsa44.sign(signBytes, secretKey, { extraEntropy: false });
  secretKey.fill(0);
  return { dilithium_pubkey: toHex(publicKey), dilithium_signature: toHex(sig) };
}

export interface SignedEgoTx {
  hash: string;
  from: string;
  to: string;
  amount: number;
  memo: string | null;
  timestamp: number;
  signature: string;
  status: string;
  nonce: number;
  public_key_ed25519: string;
  fee_uegoc: number;
  tx_type: string;
  tx_version: number;
  chain_id: number;
  dilithium_pubkey?: string;
  dilithium_signature?: string;
}

// Builds a fully-formed, chain-valid transfer exactly like Ego Desktop's
// send_transaction: v2 signing bytes, Ed25519 signature, and the tx hash
// bound to blake2s(sign_bytes) — the node verifies all three.
export function buildSignedEgoTx(
  seed: Uint8Array,
  from: string,
  to: string,
  amountUegoc: number,
  nonce: number,
  feeUegoc: number,
  memo: string,
  txType = 'transfer',
  txVersion = 2,
  chainId = 1,
): SignedEgoTx {
  const timestamp = Math.floor(Date.now() / 1000);
  const signBytes = txSigningBytes(
    txVersion, from, to, amountUegoc, nonce, timestamp, chainId, feeUegoc, txType, memo,
  );
  const keypair = nacl.sign.keyPair.fromSeed(seed);
  const sig = nacl.sign.detached(signBytes, keypair.secretKey);
  const hash = '0x' + toHex(blake2s(signBytes, undefined, 32));

  return {
    hash,
    from,
    to,
    amount: amountUegoc,
    memo: memo || null,
    timestamp,
    signature: toHex(sig),
    status: 'Pending',
    nonce,
    public_key_ed25519: toHex(keypair.publicKey),
    fee_uegoc: feeUegoc,
    tx_type: txType,
    tx_version: txVersion,
    chain_id: chainId,
    ...dilithiumFields(seed, signBytes),
  };
}

// The memo a contract transaction has to carry.
//
// txSigningBytesV2 covers the memo but not entrypoint or call_args, so those two
// travel outside the signature. Committing to them in the memo is what stops a
// relaying node repointing the call at a different function or rewriting its
// arguments. Must match ledger::contract_commit_memo on the node exactly.
export function contractCommitMemo(entrypoint: string, argsHex: string): string {
  const digest = toHex(blake3(new TextEncoder().encode(argsHex)));
  return `call:${entrypoint}:${digest.slice(0, 16)}`;
}

// A contract call, signed the same way a transfer is. Amount is always zero:
// value moves through the contract, not alongside the call.
export function buildSignedContractCallTx(
  seed: Uint8Array,
  from: string,
  contractAddr: string,
  entrypoint: string,
  argsHex: string,
  nonce: number,
  feeUegoc: number,
  txVersion = 2,
  chainId = 1,
): SignedEgoTx & { contract_addr: string; entrypoint: string; call_args: string } {
  const timestamp = Math.floor(Date.now() / 1000);
  const memo = contractCommitMemo(entrypoint, argsHex);
  const signBytes = txSigningBytes(
    txVersion, from, contractAddr, 0, nonce, timestamp, chainId, feeUegoc, 'call', memo,
  );
  const keypair = nacl.sign.keyPair.fromSeed(seed);
  const sig = nacl.sign.detached(signBytes, keypair.secretKey);

  return {
    hash: '0x' + toHex(blake2s(signBytes, undefined, 32)),
    from,
    to: contractAddr,
    amount: 0,
    memo,
    timestamp,
    signature: toHex(sig),
    status: 'Pending',
    nonce,
    public_key_ed25519: toHex(keypair.publicKey),
    fee_uegoc: feeUegoc,
    tx_type: 'call',
    tx_version: txVersion,
    chain_id: chainId,
    ...dilithiumFields(seed, signBytes),
    contract_addr: contractAddr,
    entrypoint,
    call_args: argsHex,
  };
}

export const SIGNED_MESSAGE_PREFIX = '\x19Ego Signed Message:\n';

export function signedMessageBytes(message: Uint8Array): Uint8Array {
  const head = new TextEncoder().encode(`${SIGNED_MESSAGE_PREFIX}${message.length}\n`);
  const out = new Uint8Array(head.length + message.length);
  out.set(head);
  out.set(message, head.length);
  return out;
}

export function signMessage(message: Uint8Array, privateKey: Uint8Array): string {
  const keypair = nacl.sign.keyPair.fromSeed(privateKey);
  const sig = nacl.sign.detached(signedMessageBytes(message), keypair.secretKey);
  return Array.from(sig).map(b => b.toString(16).padStart(2, '0')).join('');
}

export async function encryptSeed(seed: Uint8Array, password: string): Promise<string> {
  const enc = new TextEncoder();
  const keyMaterial = await crypto.subtle.importKey(
    'raw',
    enc.encode(password),
    'PBKDF2',
    false,
    ['deriveKey'],
  );
  const salt = crypto.getRandomValues(new Uint8Array(16));
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const key = await crypto.subtle.deriveKey(
    { name: 'PBKDF2', salt, iterations: 200_000, hash: 'SHA-256' },
    keyMaterial,
    { name: 'AES-GCM', length: 256 },
    false,
    ['encrypt'],
  );
  const ciphertext = await crypto.subtle.encrypt({ name: 'AES-GCM', iv }, key, seed as BufferSource);

  const packed = new Uint8Array(16 + 12 + ciphertext.byteLength);
  packed.set(salt, 0);
  packed.set(iv, 16);
  packed.set(new Uint8Array(ciphertext), 28);

  return btoa(String.fromCharCode(...packed));
}

export async function decryptSeed(encrypted: string, password: string): Promise<Uint8Array | null> {
  try {
    const packed = Uint8Array.from(atob(encrypted), c => c.charCodeAt(0));
    const salt = packed.slice(0, 16);
    const iv = packed.slice(16, 28);
    const ciphertext = packed.slice(28);

    const enc = new TextEncoder();
    const keyMaterial = await crypto.subtle.importKey(
      'raw',
      enc.encode(password),
      'PBKDF2',
      false,
      ['deriveKey'],
    );
    const key = await crypto.subtle.deriveKey(
      { name: 'PBKDF2', salt, iterations: 200_000, hash: 'SHA-256' },
      keyMaterial,
      { name: 'AES-GCM', length: 256 },
      false,
      ['decrypt'],
    );
    const plaintext = await crypto.subtle.decrypt({ name: 'AES-GCM', iv }, key, ciphertext);
    return new Uint8Array(plaintext);
  } catch {
    return null;
  }
}
