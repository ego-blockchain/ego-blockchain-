# .eo sites on the iPhone (phone work)

Ego Desktop can now publish a website under a `.eo` name, such as `myshop.eo`, and open other people's `.eo` sites straight from the computers that keep them. No web host, no domain registrar and no Ego server is involved. On a computer, the browser gets the site from Ego Desktop at `http://myshop.eo.localhost:47401`.

An iPhone can't run that local server, because iOS pauses apps in the background. Safari alone therefore can't open `.eo` sites. The phone shows them inside the Ego app, in a built-in browser that gets the files through the gateways it already uses.

Desktop side: `ego-desktop/src-tauri/src/phone_eo.rs` (gateway methods), `eo_web.rs` (fetching from peers), `eo_names.rs` (names on chain). Nothing here has been tested on a real phone yet.

`.eo` names are switched off until a desktop release sets `NAMES_FROM_HEIGHT`. Until then, `eo.name` answers `"switched_on": false` and the phone should show "coming soon". Build and test against the vectors in section 6 meanwhile.

## 1. Gateway methods

These are ordinary JSON-RPC calls on the existing gateway `/rpc` endpoint, the same way as `market.params`. Use a 30-second timeout for them, because a gateway may first have to fetch the site from other computers.

| method | params | result |
|---|---|---|
| `eo.name` | `{name}` | `{name, owner, expires_at, since_height, switched_on, synced}`. `owner` is null when nobody holds the name now. |
| `eo.site` | `{name}` | `{owner, manifest}` |
| `eo.file` | `{name, cid, offset}` | `{cid, size, offset, data_b64, done}`. At most 256 KB per call; ask again with `offset + chunk length` until `done`. |

`name` is the label without `.eo`, lowercase: 3 to 63 letters, digits or hyphens, not starting or ending with a hyphen. The gateway also accepts `myshop.eo`.

Errors: `-32602` for bad input, `-32004` when no computer holding the site answered in time. Treat `-32004` as "try another gateway or try again shortly".

The manifest:

```json
{
  "owner": "egot1…",
  "name": "myshop",
  "domain": "myshop.eo",
  "files": [{"path": "/index.html", "cid": "egocid1…", "mime": "text/html", "size": 14}],
  "updated_at": 1800000000,
  "pubkey": "<32-byte Ed25519 key, hex>",
  "signature": "<64-byte Ed25519 signature, hex>",
  "dil_pubkey": "<1,312-byte ML-DSA-44 key, hex>",
  "dil_signature": "<2,420-byte ML-DSA-44 signature, hex>"
}
```

`dil_pubkey` and `dil_signature` are left out when the owner's node did not sign with Dilithium (versions before 0.3.712).

If the site uses its own domain, `domain` can be that domain instead of `name.eo`. Ignore `domain`; the site is identified by `name` and `owner`.

## 2. What the phone must check

A gateway can lie. It can't fake a signature or a file, but it could claim the wrong owner. So:

1. **Owner.** Ask `eo.name` from two different gateways. Use the site only if both give the same non-null `owner`. If only one gateway is reachable, show the site with a small "checked by one computer" note.
2. **Manifest.** Reject it unless all of these hold:
   - `manifest.name == name` and `manifest.owner == owner` from step 1;
   - `EgoAddress.from(publicKey: hex(pubkey)) == owner`;
   - the Ed25519 signature verifies (CryptoKit `Curve25519.Signing.PublicKey(rawRepresentation:)`) over the signing bytes below;
   - if the owner's Dilithium key is pinned on chain (`pq:{owner}` holds blake3 of the key), `blake3(dil_pubkey)` equals the pin and `dil_signature` verifies as ML-DSA-44 over the same signing bytes. Desktop nodes from 0.3.712 refuse a wrong one at once, and from January 1, 2027 (unix 1798761600) also a pinned owner's site without one, so a broken Ed25519 key can't replace the site. Until the phone can read the pin, check `dil_signature` against `dil_pubkey` whenever both are present;
   - every `path` starts with `/` and has no `..` segment, every `cid` is `egocid1` plus 64 hex characters, at most 5,000 files and at most 50 MB per file.
3. **Files.** After joining the chunks, check `"egocid1" + hex(Blake2s.hash(data)) == cid` and `data.count == size`. Throw the file away otherwise.

**Signing bytes.** UTF-8 of this text, with every line ending in `\n`:

```
ego/site-manifest/v1
{owner}
{name}
{domain}
{updated_at}
{path}\t{cid}\t{mime}\t{size}      (one line per file, in the order given)
```

## 3. The in-app browser

- Built (2026-12-06, not yet run on a device): the **Explorer** tab between Storage and Chat, in `ego-ios/EgoWallet/Explorer/ExplorerView.swift`, with the checks in `EgoKit/Sources/EgoKit/EoSites.swift`. Typing `myshop.eo` opens a site; other words search the web.
- Use `WKWebView` with a `WKURLSchemeHandler` for a custom scheme, for example `eo://myshop/`. The site's name is the URL host, so absolute links like `/style.css` and `/about` keep working.
- **Path to file, like the desktop:**
  - strip the query;
  - percent-decode;
  - a path ending in `/` gets `index.html`;
  - an exact match wins;
  - otherwise, if the last segment has no `.`, try `{path}/index.html`, then `/index.html` (single-page apps);
  - anything else is a 404.
- Answer with the file's `mime`, or a type guessed from the extension when it is empty. Set `X-Content-Type-Options: nosniff`.
- Each name is its own origin (`eo://name`), so sites can't read each other's storage.
- `https://` pages open inside Explorer too, like Ego Desktop's browser; `http://` is upgraded to https, and other schemes (mail, phone) open outside the app.
- Never give a site access to the wallet. No JavaScript bridge in this browser.

## 4. Cache

Keep a verified manifest for 10 minutes before asking `eo.site` again, and keep files by `cid` (they never change). 200 MB and 14 days are sensible limits on a phone. Files shared by two sites are stored once.

## 5. What the phone does not do

- It does not publish sites or register names in this version. Registering a name is a self-transfer (`to` = `from`, amount 0) with memo `eoname:reg:{name}:{years}` and a fee of at least 5 EGOC per year; it can come later with the normal transaction code.
- It does not serve sites to others.

## 6. Test vectors

Pinned in `phone_eo.rs` `fixed_vectors_for_the_phone`. Seed `[5; 32]` gives the Ed25519 key below.

| Input | Expected |
|---|---|
| CID of the 14 bytes `<h1>hello</h1>` | `egocid14b64d9ef9cb1a5a7dd619bc4400576dfda77d4db8ba4370a3b4d1e0175b0974d` |
| Owner address of the Ed25519 public key `6e7a1cdd29b0b78fd13af4c5598feff4ef2a97166e3ca6f2e4fbfccd80505bf1` | `egot1yruwq2gw9jq7gzn6dedlpf5ce4tw4tekxyn2mqgg` |
| Signature of the manifest `{owner, name "myshop", domain "myshop.eo", one file "/index.html" with that CID, mime "text/html", size 14, updated_at 1800000000}` | `d642c1c723afbb38da5e9ae6c7d90a0cf344b16b2aecf2348bd122fa8f82391a980b78180874cad2b4fb3e450518c67d8f9d0fabd67d3ca2874290e9dc2da00e` |

The signing bytes for that manifest, with `\n` and `\t` as real newline and tab:

```
ego/site-manifest/v1\negot1yruwq2gw9jq7gzn6dedlpf5ce4tw4tekxyn2mqgg\nmyshop\nmyshop.eo\n1800000000\n/index.html\tegocid14b64d9ef9cb1a5a7dd619bc4400576dfda77d4db8ba4370a3b4d1e0175b0974d\ttext/html\t14\n
```
