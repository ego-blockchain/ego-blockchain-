# Ego DB: databases for .eo sites

A .eo site can keep data (comments, reviews, settings, saved items) on Ego storage. There is no server: the data lives on the site owner's computer and on the hosts of the owner's plans, and it uses the space the owner pays for.

## 1. The rules file

Put `ego-db.json` in the site's root folder and publish the site. The file is part of the signed site, so nobody can change the rules.

```json
{
  "collections": {
    "reviews": { "write": "anyone", "max_bytes": 1000 },
    "scans":   { "write": "anyone", "private": true, "max_bytes": 16000 },
    "news":    { "write": "owner" }
  }
}
```

| Field | Meaning |
|---|---|
| `write: "anyone"` | Any Ego wallet can add records. Each wallet can change or delete only its own records. |
| `write: "owner"` | Only the site owner's wallet can write. |
| `private: true` | Values are encrypted with the writer's wallet. Only that wallet can read them, on any device. Hosts store ciphertext. |
| `max_bytes` | Largest value in bytes, 1 to 65,536. Default 4,096. |

Collection names: lowercase letters, digits, `-` and `_`, up to 40 characters, not starting with `_`. At most 32 collections.

## 2. The page API (Ego Browser)

On .eo pages Ego Browser adds `window.ego.db`. Every call returns a Promise.

```js
await ego.db.add('reviews', { stars: 5, text: 'Great' })     // new record, random key
await ego.db.put('settings', 'theme', { dark: true })         // record with your own key
await ego.db.get('settings', 'theme')                          // your record, or null
await ego.db.get('reviews', key, authorAddress)                // someone else's record
await ego.db.list('reviews', { limit: 100 })                   // newest first
await ego.db.list('reviews', { author: 'egot1…' })             // one author's records
await ego.db.delete('reviews', key)                            // your own record
await ego.db.hide('reviews', authorAddress, key)               // owner only: moderation
await ego.db.unhide('reviews', authorAddress, key)
await ego.db.me()                                              // { address }
```

`list` returns `[{ key, author, value, ts, mine }]`. Values are any JSON.

**Permission.** The first `add`, `put`, `delete`, `hide` or `me` on a site opens a native Ego window: "myshop.eo wants to save data in Ego storage under your Ego address. Allow?". Until the visitor says yes, the site can read public collections but `mine` is always false, so it can't tell who the visitor is. Reading a private collection also needs that permission.

Check for the API before using it: `if (window.ego) { … }`. Other browsers don't have it.

## 3. What is guaranteed

- Every record is signed by its author's wallet with Ed25519 and Dilithium (ML-DSA-44). Hosts and readers check it, so nobody can write in someone else's name or change a record.
- The owner can hide a record but can't edit it.
- The newest write per (author, key) wins. Deletes are kept as signed tombstones so they spread to every host.
- Writes reach the other hosts at once, and the hosts sync with each other every 10 minutes.

## 4. Who keeps it, and how much

| Owner has | Kept on | Room | Records per collection | Writes per minute (site / visitor) |
|---|---|---|---|---|
| No plan | the owner's computer only | 100 MB | 20,000 | 600 / 30 |
| Hosting or storage plan under 200 GB | + 3 hosts per plan | the plan's free space | 250,000 | 3,000 / 60 |
| Plans from 200 GB | + 3 hosts per plan | the plans' free space | 2,000,000 | 12,000 / 120 |
| Plans from 1 TB | + 3 hosts per plan | the plans' free space | 10,000,000 | 30,000 / 120 |

- **Hosting plan**: its 3 hosts keep the database, and its room is the plan size minus the site's files.
- **Storage plan**: its 3 hosts keep the database too, and its room is the plan size minus the files already stored with it. A storage subscription works as database space even without a hosting plan.
- Both plans add up. The tier comes from the total size of the owner's plans.
- Writes need a computer that keeps the site to be online: the owner's computer or a plan host.
- `list` returns at most 500 records. It is for site data, not money; balances and payments belong on the chain.
- Hosts see who wrote what and when, even for private records (only the values are encrypted).
- Hosts store records in their own RocksDB (`sitedb/store` in the data folder), apart from the chain database, so a chain resync never removes site data.

## 5. Wire format (for other clients)

Record (JSON):

```
{ site, owner, col, author, key, value, ts, deleted, pubkey, sig, dil_pubkey, dil_sig }
```

- `site` is the name without `.eo`; `owner` is the chain owner of the name when written; `ts` is Unix milliseconds.
- Signing bytes: UTF-8 of `ego/site-db/v1\n{site}\n{owner}\n{col}\n{author}\n{key}\n{ts}\n{deleted}\n` followed by `value`.
- `author` must be the address of `pubkey` (Ed25519, hex). `dil_pubkey` must match the author's Dilithium key pinned on chain, when there is one.
- Private values are `enc1:` + base64(nonce(12) || AES-256-GCM ciphertext). Key: `blake3::derive_key("ego site-db private v1", seed || site || 0x00 || col)`.
- Hidden marks are records in the reserved collection `_hidden`, written by the owner, with key `{col}/{author}/{key}` (a deleted mark un-hides).

P2P messages: `SiteDbWrite { record, requester_addr, requester_endpoint }` → `SiteDbAck { site, col, author, key, ts, ok, error }`; `SiteDbQuery { site, cols, since, limit, requester_addr, requester_endpoint }` → `SiteDbData { site, records }`.

Code: `src-tauri/src/site_db.rs`; the page API lives in `src-tauri/src/ego_browser_bar.js`.
