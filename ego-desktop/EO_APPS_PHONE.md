# Contract calls from the iPhone (plan)

Plan written 2026-12-08. Sections 0 and 1 shipped in 0.3.714. The phone work (2 to 4) is in ego-ios `main` (6ccf59b) and was tested on an iPhone on 2026-12-08: notarizing on `example.eo` works.

**Goal.** A `.eo` site opened in the iPhone app's Explorer tab can use `window.ego` the way it does in Ego Browser on Ego Desktop: read its contract, and send a contract call that the user approves on the phone. First target: **Notarize** on DocScan (`example.eo`).

**Already there.**
- Phone (`ego-ios`): v3 transaction signing (`SignedTransaction.signingBytesV3`), `Blake3.swift`, Dilithium through `EgoWalletCore`, `tx.submit` through gateways, and the Explorer tab that loads `.eo` sites over a custom scheme (`EoSites.swift`, `ExplorerView.swift`, not yet run on a device).
- Desktop: the page API in `src-tauri/src/ego_browser_bar.js`, argument encoding in `ego_browser.rs` (`contract_args`), and the approval window (`approve.tsx`).

Work order: 0 and 1 are desktop changes that ship in one release. 2 and 3 are phone work on the Mac. 4 is DocScan polish.

## 0. Security fix first: bind the contract to the signature (desktop, consensus)

A contract call is signed over `ego/tx/v3` bytes, which cover `to`, the fee, `tx_type` and the memo. The memo `call:{entrypoint}:{blake3(call_args)[..16]}` covers the function and its arguments. **Nothing covers `contract_addr`**, yet `contract_exec::run_call` runs the call on `tx.contract_addr`. Anyone who relays a signed call (a gateway, or any peer gossiping it) can swap `contract_addr` for another contract with the same function. The signature and the hash stay valid, so the swapped copy is accepted. Example: a token `transfer(bob, 100)` meant for token A moves token B instead.

The phone sends everything through gateways it doesn't trust, so this has to be closed before phones send calls. It also affects desktop calls today.

Fix:
- For `tx_type == "call"`, require `tx.to == tx.contract_addr`. `to` is signed, so the target becomes signed too. Ego Desktop already builds every call with `to == contract_addr` (`build_contract_tx`), so honest wallets don't change.
- Put the rule in `ledger::check_contract_commitment`, which both mempool admission (`verify_incoming_tx_with_miner`) and contract execution (`contract_exec`) use.
- Contract execution has to give the same result on every node, so enforce it in execution only from an activation height. Mempool admission can refuse them right away; blocks are checked with `verify_confirmed_tx_sig`, which doesn't use this rule, so no block becomes invalid.
- Older blocks keep running as before, so history doesn't have to be clean. Recent calls (checked 2026-12-08) all have `to == contract_addr`. A full scan on a copy of a node's database would show whether the hole was ever used.
- Add a test: a call whose `contract_addr` was changed after signing is refused.

**Status:** shipped in 0.3.714. `check_call_target` runs at mempool admission, and in `contract_exec` from block 296,241 (`CALL_TARGET_SIGNED_FROM_HEIGHT`). Contract execution runs after finality and doesn't feed the committee draw, so the height is not in `drs::RULE_CHANGES`.

## 1. Gateway methods (desktop)

The phone needs three read methods that `rpc.rs` already answers but the gateway doesn't pass through. Add them to `PASSTHROUGH` in `gateway.rs`, with rate-limit costs in `cost()`:

| method | params | result | cost |
|---|---|---|---|
| `contract.query` | `{contractAddr, entrypoint, caller, argsHex}` | `{success, returnHex, error, ruUsed}`, a dry run that changes nothing | 6 (runs WASM) |
| `contract.getState` | `{contractAddr, prefix, key}` | `{value}`, hex or null | 2 |
| `contract.getActivity` | `{contractAddr, limit}` | recent calls: sender, time, function, arguments | 4 |

`tx.submit`, `wallet.getNonce`, `wallet.getBalance` and `wallet.getTransaction` already pass through. Gateways answer the new methods only after they update. On `-32601`, the phone tries another gateway.

**Status:** shipped in 0.3.714. `contract.getState` and `contract.getActivity` are in `PASSTHROUGH`. `contract.query` is answered by the gateway itself (`contract_query` in `gateway.rs`) on a blocking thread, because the node's version uses `block_in_place`. It checks the input first and takes at most 16 KB of arguments.

## 2. EgoKit: the contract call transaction (phone)

Add `SignedTransaction.contractCall(key:contract:entrypoint:argsHex:nonce:fee:)` next to `transfer`, and the fields `contractAddr` (`contract_addr`) and `entrypoint` (`entrypoint`) to the encoding. `callArgs` (`call_args`) is already there.

| field | value |
|---|---|
| `tx_type` | `"call"` |
| `tx_version` | `3` |
| `to` and `contract_addr` | the contract address, both the same (section 0) |
| `amount` | `0` |
| `fee_uegoc` | `600000` (0.6 EGOC, `CALL_FEE_BASE_UEGOC`) |
| `priority_fee_uegoc` | `0` |
| `entrypoint` | 1 to 64 characters, `A-Z a-z 0-9 _` |
| `call_args` | lowercase hex, see below |
| `memo` | `"call:" + entrypoint + ":" + first 16 hex characters of blake3(UTF-8 bytes of the call_args hex text)` |
| signatures | Ed25519 and Dilithium over `signingBytesV3`, like transfers |
| `hash` | `"0x"` + hex of BLAKE2s-256 of the signing bytes, like transfers |

The blake3 input is the **hex text** of the arguments, not the raw bytes.

Arguments from the page, the same as Ego Desktop (`contract_args` in `ego_browser.rs`):

| page passes | sent as `call_args` | shown in the approval sheet |
|---|---|---|
| nothing, `null` or `""` | empty | nothing |
| a string | its UTF-8 bytes as hex, at most 16 KB | the text in quotes, first 300 characters |
| a number, or a list of up to 64 whole numbers from 0 to 2^64-1 | each one as 8 bytes little-endian, joined | the numbers, comma-separated |
| `{hex: "…"}` | that hex, lowercased, without `0x`, at most 16 KB | the first 64 hex characters |

**Test vector** (a real Notarize call accepted on chain):

```
from        egot1yzskw067qn4f8zwyh4vzxljxtv79mph8nyd3tc5p
to          bb5be9c7f0d1569d602bd759b289b2a9b83b1258
contract    bb5be9c7f0d1569d602bd759b289b2a9b83b1258
entrypoint  notarize
nonce       349
timestamp   1796688904
chain_id    1
amount      0
fee         600000
priority    0
call_args   7368613235363a35623263316563333834333562313133383362353366303031633761646463363736333935653232386131616333343561356639636363616361353933653136207368613235363a65313235663633636136303334626163663832383132313463313632376137643162366165366530636639346130323036366630313433613733383532306165
memo        call:notarize:677933e22ab7737c
hash        0xf194d30910e96596bf2551b938235b9cef37bde8fc1c3c5d0a55a5e3a99d3c9a
```

A test should rebuild the memo from `entrypoint` and `call_args`, and the hash from `signingBytesV3` with these fields.

**Status:** built. `ContractCall.swift` in EgoKit, with 13 tests in `ContractCallTests.swift`, including the test vector above.

## 3. The bridge in the Explorer tab (phone)

**Where `window.ego` exists.** Inject a `WKUserScript` at document start, main frame only, and only on `.eo` pages (the custom scheme). Never on `https://` pages, and never in iframes. Use a `WKScriptMessageHandlerWithReply` so each call gets a promise back. Identify the site from `webView.url` on the Swift side, never from anything inside the message.

**API, the same names as Ego Desktop**, so a site that works in Ego Browser works here:

| call | what the phone does |
|---|---|
| `ego.app()` | reads the site's `/ego-app.json` from its verified file list; returns `{site, contract}` |
| `ego.contract` | the contract from the last `ego.app()` |
| `ego.account()` | the first time per site, asks "Share your address with example.eo?"; afterwards returns `{address}` |
| `ego.read(fn, args, {contract})` | `contract.query` with `caller` = this wallet; returns the result |
| `ego.activity(limit, {contract})` | `contract.getActivity` |
| `ego.state(key, prefix, {contract})` | `contract.getState` |
| `ego.send(fn, args, {contract})` | see below |
| `ego.db` | not in this plan; leave it undefined so pages fall back (DocScan already checks) |

**`ego.send`:**
1. Encode the arguments (section 2). Refuse bad input with the same messages as the desktop.
2. Dry run with `contract.query`. If it would fail, reject with the reason and show no sheet. Ego Desktop does the same.
3. Show the approval sheet in SwiftUI, modelled on the desktop window (`approve.tsx`). It shows:
   - the site name and its security state;
   - the function;
   - the arguments as text, with `sha256:` fingerprints as their own rows;
   - the contract, labelled "this site's own contract" when it matches `ego-app.json`, or with a red warning when it doesn't;
   - the fee (0.6 EGOC) and the balance after it.
4. Ask for Face ID or the passcode, then sign (section 2).
5. Send with `tx.submit` through one gateway. Confirm that a second gateway sees it with `wallet.getTransaction` before calling it sent.
6. Resolve the promise with `{tx_hash}`. If the user cancels, reject with "You declined."

**Limits:**
- Only one sheet at a time. A second `send` while a sheet is open is refused.
- At most 10 requests per minute per site.
- A page that is hidden or closed can't open a sheet.

**Trust:** a gateway can lie in reads (activity, state, query results) and about the nonce. It can't change a signed call once section 0 is live. Treat read results as display data only.

**Status:** built. `EoBridge.swift` and `EoApprovalSheet.swift` in `EgoWallet/Explorer`. Each Explorer tab has its own bridge, and closing a tab or opening the tab grid cancels a request that is waiting for an answer.

## 4. DocScan on the phone

- The certified copy is saved with a blob download. `WKWebView` needs `WKDownloadDelegate` (iOS 14.5 and later) or a share sheet for it.
- Scanning uses a file input, which works in `WKWebView`. Check the camera option on a device.
- Nothing else to change. DocScan shows the Notarize button whenever `window.ego.send` exists, and the "needs Ego Desktop" note only when it doesn't.

**Status:** built. Downloads go through `WKDownloadDelegate` and open the iPhone share sheet.

## 5. Tests

- **Desktop:** a call changed after signing is refused (section 0); the gateway passes the three methods through and charges their cost (section 1).
- **EgoKit on the Mac:** the test vector above; argument encoding for each row of the table; the memo for empty arguments (`call:{fn}:` + blake3 of the empty string).
- **On an iPhone:** open `example.eo` in Explorer and notarize a scan. Check that the sheet shows both fingerprints, Face ID is asked, the transaction shows on egoscan with the Document and Certified copy rows, and the certified copy can be saved.

## Decisions

- **Face ID or passcode for every `send`: yes** (the user, 2026-12-08).
- Calls to a contract other than the site's own: not decided yet. Ego Desktop allows them with a red warning. Suggested: the same on the phone.
