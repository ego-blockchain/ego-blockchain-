# Ego apps: .eo sites that use Urego contracts

A .eo site can read and call a Urego smart contract. The page code is the same as in the dApp IDE's Preview, so a page that works there works as a .eo site in Ego Browser.

## 1. Link the site to its contract

Put `ego-app.json` in the site's root folder:

```json
{ "contract": "<address of the deployed contract>" }
```

The file is part of the signed site, so nobody can point the site at another contract. The dApp IDE writes it for you (section 3).

## 2. The page API (Ego Browser, .eo pages only)

```js
await ego.app()                       // { site, contract }
ego.contract                          // the contract address, once known ('' before)
await ego.read('entries')             // { value: "3", raw: "0300000000000000" }   free, runs on your own node
await ego.send('sign', 'Hello')       // { txHash, status: "pending" }             asks the visitor first
await ego.activity(100)               // newest calls: [{ from, entrypoint, args_hex, ok, height, timestamp, tx_hash, … }]
await ego.state('entries')            // a raw storage value, or null
await ego.account()                   // the visitor's address (asks permission once)
```

Arguments are text (`'Hello'`), a number (`5`), a list of numbers (`[1, 2]`), or `{ hex: '…' }`. They are encoded exactly as in the IDE: text as UTF-8, numbers as little-endian u64.

To use a different contract, pass it as the last argument: `ego.read('count', null, { contract: '…' })`.

**Every `send` opens a native Ego window** showing the site, contract, function, arguments, the fee (0.6 EGOC) and the paying address. It is never sent silently, and the page never touches the wallet's keys. Before sending, the call is run once on your own node; if it would fail, it isn't sent.

`window.ego.db` (see `EGO_DB.md`) is there too. Use it for data the owner may moderate. Use the contract for rules everyone must trust.

## 3. Publish from the dApp IDE

1. Write and compile the contract, then press **Deploy**.
2. Make the page in the project (files under `frontend/` become the site; `frontend/index.html` is the home page). Test it in **Preview**.
3. Under **Deploy**, in **Publish as .eo site**, pick one of your .eo names and press **Publish**. The IDE uploads the page files plus an `ego-app.json` with the contract's address.
4. Press **Open … in Ego Browser**.

Register the name in Hosting first, or the site opens on your own computer only.

## 4. Example: DocScan Notarize

`docscan-site/contract/notary.urego` is a small contract whose `notarize(fingerprint)` call records a document's SHA-256 fingerprint in the chain's activity log, with the block time and the sender. DocScan finds the earliest `notarize` call with a file's fingerprint to show when it was notarized.

## 5. Limits today

- Contracts can't move EGOC yet. A `send` only pays its fee.
- Stored values are u64 numbers with literal keys. Text lives in the signed call arguments and the activity log (the guestbook pattern).
- `ego.activity` returns at most the newest 1,000 calls.
- The iPhone Explorer doesn't have `window.ego` yet.
