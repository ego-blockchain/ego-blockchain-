# Mainnet launch: finishing the genesis

The mainnet build (`npm run tauri-build-mainnet`, or a `mainnet-v*` tag in CI) refuses to start until the genesis is finished. It prints every missing item as a `[Genesis]` line.

## 1. Founding nodes

On each computer that will make the first blocks (at least 3):

1. Install the mainnet build.
2. Run it once in draft mode to create the wallet: `EGO_GENESIS_DRAFT=1 "Ego Desktop Mainnet" --server`. A draft run keeps its chain in `chain_rocksdb_draft`, never in the real chain folder. Stop it with Ctrl+C.
3. Write down the 24 words: `--recovery-phrase`.
4. Print the node's line for the starting list: `--genesis-entry`.

Put every line into `src-tauri/genesis_validators_mainnet.json` as a JSON list.

## 2. Pool key, backup key, arbiter

Make these wallets offline. Only their `ego1…` addresses go into `src-tauri/genesis_mainnet.json`:

- `pool_key`: makes grants (7-day public wait, Ecosystem capped at 2% per 30 days, Foundation only what has been released) and short pauses.
- `backup_key`: can cancel grants, pause, and replace the pool key after 7 days. Must differ from the pool key.
- `arbiters`: at least one address that settles disputed market trades. The DAO can add and remove arbiters later.
- `warrant_to` (optional): the investor address the warrant pool pays. Left empty, the first warrant grant fixes it.

## 3. Seed peers and launch time

- `src-tauri/seed_peers_mainnet.txt`: one multiaddr with `/p2p/<peer id>` per line.
- `src-tauri/src/net.rs`, mainnet `GENESIS_TS`: the launch time in Unix seconds. Foundation release and node pay eras count from it.

## 4. Testnet coins

Every testnet balance carries over 1 to 1, staked coins included. The coins come out of the node reward pool, so the total supply stays the same. Holders claim them on mainnet for one year with the same 24 words, from block 100; Ego Desktop claims by itself. After the year, what is left goes to the Ecosystem pool.

1. Announce the snapshot block in advance, and tell holders to unshield: coins in the shielded pool cannot be matched to an address and do not carry over.
2. At that block, on a synced testnet node, with the testnet build: `"Ego Desktop" --testnet-snapshot > testnet_snapshot.json`. It reads the chain without stopping the node, lists what it left out (system pools, faucet, escrow) and any problems.
3. Copy the file to `src-tauri/testnet_snapshot.json` and publish it, so anyone can check their line against the testnet.

## 5. Genesis hash

Run `cargo test --bin ego-desktop --features mainnet the_mainnet_genesis_hash` and copy the expected value it prints into the mainnet `GENESIS_HASH` in `net.rs`. The hash covers the chain id, launch time, keys, arbiters, pool balances, the starting validators and the testnet snapshot, so any change to those files needs a new hash.

## 6. What turns on when

On mainnet every rule testnet switched on over time is on early:

| Block | Rules |
|---|---|
| 1 | tx v3 only, seat rules, legacy check-ins refused, signed call targets, Dilithium key pinning, EGUSD minted only at the on-chain price, faucet closed |
| 100 | DRS check-ins |
| 450 | fast start (one check-in is enough) |
| 701 | DRS committees |
| 750 | founding nodes retire, state certificates (BLS and Dilithium from the first one) |
| 1,001 | pool split |
| 1,201 | two-step votes (Tendermint), skip and extended rounds |
| 1,301 | short epochs, wide committees, live seats, proven draw, missed-turn rule, RANDAO v2 hash randomness, node pay v2, machine places, SAFU, staking bonus, storage and plan pay, .eo names, DAO, market |

At 10-second blocks, block 1,301 comes about 3.6 hours after launch.

## The first 1,200 blocks

Until block 1,201 the chain runs on the older one-step BFT engine, which a local four-node run showed can finalize two different blocks at one height after nodes restart together (block 472 in the test).

- Restart founding nodes one at a time, and only after the previous one is back at the tip.
- A node whose log shows `reject #N — prev_hash ... != tip` finalized the losing block. Stop it, rename its `chain_rocksdb` folder, and start it again: mainnet history replays from block 1, so it catches up by itself.
- Mainnet nodes fetch blocks from peers below block 750 (testnet nodes wait for the checkpoint instead).
