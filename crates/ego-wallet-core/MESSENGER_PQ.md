# Messenger: post-quantum keys and signed contacts (phone work)

The desktop side is built and unit-tested (2026-12-03): `ego-desktop/src-tauri/src/pq_msg.rs`, `commands/messenger.rs`, `p2p.rs`. All crypto lives in `crates/ego-wallet-core/src/messenger.rs`, so the phone calls the same code through one FFI function. This file lists what the iPhone app needs so the two stay compatible.

Nothing here has been tested between two real devices yet.

## 1. New library call

```c
char *ego_wallet_messenger(const char *kind, const uint8_t *seed, size_t seed_len, const char *request);
```

`request` is JSON. The answer is JSON, or `{"error": "..."}`. Free it with `ego_wallet_string_free`. The seed is the 32-byte wallet seed; kinds that need no seed accept an empty one.

| kind | request | answer |
|---|---|---|
| `kem_public` | `{}` | `{mlkem}`: this wallet's ML-KEM-768 public key, hex, 1184 bytes, derived from the seed |
| `kem_digest` | `{key}` | `{digest}` |
| `base` | `{key}` | `{base}`: tag of a conversation key, used in `pq_rekey` |
| `tag` | `{root, label}` | `{tag}`; labels `"rekey"` and `"ack"` |
| `make_rekey` | `{me, peer, shared_key, peer_ed25519, peer_mlkem}` | `{base, kem_ct, eph, confirm, root, ack}`; deterministic for the same inputs |
| `accept_rekey` | `{me, from, old_key, kem_ct, eph, confirm}` | `{root, ack}` or error if it does not confirm |
| `seal` | `{to_ed25519, to_mlkem?, plaintext}` | `{eph_pub, nonce, ct}`; v2 when `to_mlkem` is given |
| `open` | `{eph_pub, nonce, ct}` | `{plaintext}`; opens v1 and v2 |
| `pq_sign` | `{kind, from, to, fields: [..]}` | `{ed_sig, dil_pk, dil_sig}` |
| `pq_verify` | `{ed25519, kind, from, to, fields, ed_sig, dil_pk, dil_sig, pin?}` | `{ok}` |
| `contact_sign` | `{kind, from, to, name, ed25519, kyber, shared_key, endpoint, extra}` | `{ed, dil_pk, dil_sig}` |
| `contact_verify` | the same fields plus `{ed, dil_pk, dil_sig, pin?}` | `{ok}` |

All keys are hex. `ed25519` and `peer_ed25519` take the 32-byte key in hex; convert base64 card keys first. `pin` is the 32-byte blake3 of the Dilithium key pinned on chain (`pq:{addr}`); leave it out if unknown.

It ships in the GitHub release `wallet-core-0.6.0` as `EgoWalletCore-0.8.0.xcframework.zip`. Point `EgoKit/Package.swift` at that URL and use the checksum given in the release notes.

## 2. Signed contact requests and answers

`contact_request` and `contact_response` gain one optional field:

```json
"sig": {"to": "<recipient address>", "ed": "<hex>", "dil_pk": "<hex>", "dil_sig": "<hex>"}
```

Call `contact_sign` with:
- **Request:** `kind "request"`, `from` = from_addr, `to` = recipient, `name` = from_name, `ed25519` = from_ed25519 exactly as sent, `kyber` = from_kyber (the phone sends `""`), `shared_key` = from_shared_key, `endpoint` = from_endpoint, `extra` = bundle_token or `""`.
- **Answer:** `kind "response"`, the same fields from the answer, with `extra` = `"approved"` or `"declined"`.

Fields go in exactly as they appear on the wire.

**Receiving.** Reject the message if any of these fail:
- `sig.to` is this wallet;
- `contact_verify` returns ok;
- from_addr is the Ego address of from_ed25519, or, for old wallets, the address of the Dilithium key in `dil_pk`;
- if the sender has a pinned Dilithium key, `dil_pk` matches it.

A message without `sig` comes from an older app. The desktop still accepts it, flags the contact `unverified`, and warns before approval. Do the same.

## 3. Post-quantum conversation switch

Three new inner message types travel in sealed DMs like any other. "Lower" and "upper" mean the two addresses compared as bytes.

```json
{"type":"pq_key","from","to","mlkem","dm2":bool,"ed_sig","dil_pk","dil_sig"}
{"type":"pq_rekey","from","to","base","kem_ct","eph","confirm","mlkem","dm2":bool,"ed_sig","dil_pk","dil_sig"}
{"type":"pq_rekey_ack","from","to","confirm"}
```

**Signatures.** Use `pq_sign` / `pq_verify` with:
- `kind "key"`, fields `[mlkem, dm2 ? "1" : "0"]`;
- `kind "rekey"`, fields `[base, kem_ct, eph, confirm, mlkem, dm2 ? "1" : "0"]`.

Verify against the contact's stored ed25519 key.

**Flow:**
1. The upper side sends `pq_key` once a day, for up to 30 days, to every approved contact that is not post-quantum yet.
2. The lower side, on a valid `pq_key`:
   - stores `mlkem` and `dm2`;
   - calls `make_rekey` with the current conversation key;
   - sends `pq_rekey` every 10 minutes for up to 7 days;
   - remembers `root` as pending.
3. The upper side, on a valid `pq_rekey`:
   - stores the sender's `mlkem` and `dm2`;
   - finds the old key: the current key if `base` matches it, otherwise the previous key if `base` matches that one and it is still inside its 14 days;
   - calls `accept_rekey`;
   - switches to `root` and answers `pq_rekey_ack` with `confirm` set to the answer's `ack`.
4. The lower side switches when it sees one of these:
   - an ack equal to `tag(root, "ack")`;
   - a chat message from the contact that decrypts with the pending root.
5. **Switching:**
   - the new root replaces the conversation key;
   - the ratchet restarts at seq 1;
   - the old key stays usable for decryption for 14 days.
   - Re-sending both `pq_key` messages is harmless.

**Same wallet on two devices.** `make_rekey` is deterministic, so a desktop and a phone of the same wallet send identical switches and reach the same root.

**Phone plus desktop.** When the wallet also has a desktop, the desktop already runs the switch. The phone gets the new key through the account record: `SyncContact` now carries `prev_key_hex`, `prev_until` and `pq`. The phone must try `prev_key_hex` while `now <= prev_until`.

**Phone only.** A wallet with no desktop has to run steps 1 to 5 itself.

## 4. Hybrid envelope (v2)

- `eph_pub` stays 64 hex characters.
- In v2, `ct` starts with the 1088-byte ML-KEM ciphertext (2176 hex characters), followed by the AES-GCM ciphertext. Older gateways store it unchanged.
- `open` tries v1 first, then v2.

**When senders use v2.** Only towards a contact whose `pq_key` or `pq_rekey` said `dm2: true`. The desktop sets `dm2` to true only if:
- the wallet has no phone record, or
- the phone record's content has `"dm2": true`.

**Steps for the phone:**
1. Open mailbox items with `open` when the Swift v1 open fails.
2. Set `"dm2": true` in the phone account-record content once that works.
3. Seal with `to_mlkem` when replying to contacts that advertised `dm2`.

## 5. Test vectors

These are pinned in `messenger.rs` `fixed_vectors_for_other_apps`.

| Input | Expected |
|---|---|
| `kem_digest(kem_public(seed [7;32]))` | `0df625a033c1483fa365e6954b2685f4` |
| blake3 of contact bytes for `{request, egot1a, egot1b, Ana, e, "", "00", "", tok}` | `7d1c7d418da2eaa71239121ebda4dc7d6df90cda7696ca5815708448e37eeb67` |
| `make_rekey` with lower seed [1;32], upper seed [2;32], me egot1aaa, peer egot1zzz, old key [9;32] | root `0d3e54154aa5dd2515b4f26a8f475c0ee54f159f926b5527fe76c1232ac26fca`, confirm `cf39362b10810819f0cbddbe159a3026`, ack `2a8a558494c472904eef4f9ba22f4b4f` |
| `base([9;32])` | `c7e80d764c9ea9af1f749fbd9968ea0c` |

## 6. Transactions carry Dilithium (done)

The desktop's `pq_chain::REQUIRE_PINNED_FROM` will refuse transactions from a pinned wallet that carry no Dilithium signature.

The phone already meets this: since ego-ios `0b0954a` (2026-11-02), `Transaction.swift` signs every transaction with `Dilithium.sign` over the same signing bytes and fills `dilithium_pubkey` and `dilithium_signature`. The extension has done the same since 1.4.0. Nothing to do here, except to keep it that way for any new transaction type.

The desktop's Wallet page now has a "Protect this wallet" button. It sends a zero-amount transaction to the wallet itself, signed with Dilithium and paying the normal fee, which pins the key. The phone can offer the same.
