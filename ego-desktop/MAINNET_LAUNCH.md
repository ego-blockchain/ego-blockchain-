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
- `sale_key`: the Buy sale wallet. It starts with 4M EGOC taken out of the Ecosystem pool and pays buyers. It is made on the payment server, not offline (see section 8). Must differ from the pool key and the backup key.
- `arbiters`: at least one address that settles disputed market trades. The DAO can add and remove arbiters later.
- `warrant_to` (optional): the investor address the warrant pool pays. Left empty, the first warrant grant fixes it.

## 3. Seed peers and launch time

- `src-tauri/seed_peers_mainnet.txt`: one multiaddr with `/p2p/<peer id>` per line.
- `src-tauri/src/net.rs`, mainnet `GENESIS_TS`: the launch time in Unix seconds. Foundation release and node pay eras count from it. Launch is 2027-01-01 00:00 UTC = `1798761600`. No node makes block 1 before that second, so founding nodes can be started early and wait.
- Founding nodes need no open port. Nodes find each other through the explorer server: each node registers its relay address at `rpc-mainnet.egoblockchain.com/nodes/register` and gets 50 random live nodes from `/nodes`, then the relay and hole punching connect them. A seed line is the relay form `/dns4/egorelay.egoblockchain.com/tcp/4001/p2p/<relay id>/p2p-circuit/p2p/<peer id>`, so only each founding node's Peer ID is needed (printed as `Local peer ID` when the node starts; it stays the same while the data folder is kept).
- Optional: a founding node that opens port 47593 (TCP and UDP) can also be listed directly as `/dns4/<name>/tcp/47593/p2p/<peer id>`, so new nodes still reach it if the relay server is down.

## 4. Testnet coins

Every testnet balance carries over 1 to 1, staked coins included. The coins come out of the node reward pool, so the total supply stays the same. Holders claim them on mainnet for one year with the same 24 words, from block 100; Ego Desktop claims by itself. After the year, what is left goes to the Ecosystem pool.

1. Announce the snapshot block in advance (planned: December 30), and tell holders to unshield: coins in the shielded pool cannot be matched to an address and do not carry over. Coins locked in open P2P trades are counted for the seller.
2. At that block, on a synced testnet node, with the testnet build: `"Ego Desktop" --testnet-snapshot > testnet_snapshot.json`. It reads the chain without stopping the node, lists what it left out (system pools, faucet, escrow) and any problems.
3. Copy the file to `src-tauri/testnet_snapshot.json` and publish it, so anyone can check their line against the testnet.

## 5. Genesis hash

Run `cargo test --bin ego-desktop --features mainnet the_mainnet_genesis_hash` and copy the expected value it prints into the mainnet `GENESIS_HASH` in `net.rs`. The hash covers the chain id, launch time, keys, arbiters, pool balances, the starting validators and the testnet snapshot, so any change to those files needs a new hash.

## 6. What turns on when

On mainnet every rule testnet switched on over time is on early:

| Block | Rules |
|---|---|
| 1 | two-step votes (Tendermint) with the founding nodes as the committee, skip and extended rounds, tx v3 only, seat rules, legacy check-ins refused, signed call targets, Dilithium on every transaction, EGUSD minted only at the on-chain price, faucet closed |
| 100 | DRS check-ins |
| 450 | fast start (one check-in is enough) |
| 701 | DRS committees |
| 750 | founding nodes retire, state certificates (BLS and Dilithium from the first one) |
| 1,001 | pool split |
| 1,301 | short epochs, wide committees, live seats, proven draw, missed-turn rule, RANDAO v2 hash randomness, threshold BLS beacon (needs 3 ready makers, 2 of 3 sign), node pay v2, machine places, SAFU, staking bonus, storage and plan pay, .eo names, DAO, market |

At 10-second blocks, block 1,301 comes about 3.6 hours after launch.

## The first blocks

The founding nodes are the committee from block 1 until DRS has three ready nodes (at the latest block 1,301). From block 701 any node that joins and signals ready is drawn into the committee two epochs later.

- Restart founding nodes one at a time, and only after the previous one is back at the tip.
- Mainnet nodes fetch blocks from peers below block 750 (testnet nodes wait for the checkpoint instead).

## 7. Mainnet explorer server

A second copy of the explorer service runs next to the testnet one on the same server. It is a display cache, not a node, so it needs little memory. Every file it writes sits next to its `ORACLE_DATA`, so a separate folder keeps it apart from testnet.

1. DNS: an `A` record `rpc-mainnet.egoblockchain.com` to the server's IP (the same as `rpc.egoblockchain.com`).
2. Folder: `sudo mkdir -p /home/ubuntu/ego-mainnet-oracle && sudo chown ubuntu /home/ubuntu/ego-mainnet-oracle`
3. Binary: the `ego-oracle-linux` artifact of the "Build & Deploy Ego Oracle" run on the `mainnet` branch, copied to `/usr/local/bin/ego-oracle-mainnet`. The testnet binary `/usr/local/bin/ego-oracle` is not touched.
4. Service `/etc/systemd/system/ego-oracle-mainnet.service`:

```
[Unit]
Description=Ego mainnet explorer
After=network.target

[Service]
User=ubuntu
ExecStart=/usr/local/bin/ego-oracle-mainnet
Environment=PORT=8548
Environment=HOST=127.0.0.1
Environment=ORACLE_NETWORK=mainnet
Environment=ORACLE_DATA=/home/ubuntu/ego-mainnet-oracle/chain.json
Environment=ORACLE_SUBMIT_TOKEN=
Environment=ORACLE_GENESIS_HASH=<mainnet GENESIS_HASH from net.rs>
Environment=ORACLE_GENESIS_TS=1798761600
Restart=always
WorkingDirectory=/home/ubuntu/ego-mainnet-oracle

[Install]
WantedBy=multi-user.target
```

5. nginx, a new file `/etc/nginx/sites-available/rpc-mainnet` linked into `sites-enabled`:

```
server {
    server_name rpc-mainnet.egoblockchain.com;
    location / {
        proxy_pass http://127.0.0.1:8548;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $remote_addr;
        proxy_set_header X-Forwarded-Proto $scheme;
    }
    listen 80;
}
```

6. `sudo nginx -t && sudo systemctl reload nginx`, then `sudo certbot --nginx -d rpc-mainnet.egoblockchain.com`.
7. After the final genesis hash is known: fill `ORACLE_GENESIS_HASH`, then `sudo systemctl daemon-reload && sudo systemctl enable --now ego-oracle-mainnet`.
8. Check: `curl -s https://rpc-mainnet.egoblockchain.com/health`.

The mainnet copy listens on 127.0.0.1:8548 only, so just nginx talks to it. It does not start the DNS server on port 53; the testnet copy keeps answering for egoblockchain.com names.

## 8. Buy

On mainnet the presale becomes Buy: the buyer pays by card or crypto in Ego Desktop and gets the coins in a few blocks.

How it works: the payment server checks the payment (Stripe paid, or the ChangeNow swap finished into the treasury), then signs a voucher with the sale key: buyer address, amount, voucher id. The buyer's app sends the voucher on chain as a fee-free `sale_claim`. Every node checks the two signatures (Ed25519 and ML-DSA-44) against the genesis `sale_key` and pays the buyer from the sale wallet. Each voucher pays once. When the sale wallet is short, the voucher waits until a grant refills it. Prices follow the tiers: $0.008 up to 40M EGOC, $0.012 up to 40M, then $0.02.

The sale key sits on the payment server, so at most what the sale wallet holds is at risk if the server is broken into. Keep the float small and refill it with pool grants.

1. Copy the files: `sudo cp services/presale-proxy/{index.js,buy.js,sale-signer.cjs,sale-key.js} /opt/ego-payments/`
2. Make the sale key on the server: `sudo SALE_ENV_FILE=/etc/ego-payments.env node /opt/ego-payments/sale-key.js new`. It writes `SALE_SEED_HEX` into the env file (never over an existing key) and prints only the `ego1…` address. Put that address into `genesis_mainnet.json` as `sale_key`.
3. Backup, by yourself in your own SSH session: `sudo node /opt/ego-payments/sale-key.js words` prints the 24 words. Write them on paper. Do not send them to anyone. If the server is lost: `sudo node /opt/ego-payments/sale-key.js restore < words.txt` on the new server, then delete words.txt.
4. Add to `/etc/ego-payments.env`:

```
SALE_STOCK_EGOC=4000000
BUY_TREASURY_USDT_TRC20=<treasury Tron address that receives USDT>
BUY_DATA=/home/ubuntu/ego-payments/buy.json
```

5. `sudo mkdir -p /home/ubuntu/ego-payments && sudo chown ubuntu /home/ubuntu/ego-payments`, then `sudo systemctl restart ego-payments`.
6. Check: `curl -s https://pay.egoblockchain.com/buy/config` shows the sale wallet, the price and what is left. Ego Desktop refuses to sell when this sale wallet differs from the chain's.
7. When `SALE_STOCK_EGOC` runs low, a pool grant to the sale wallet refills it; raise `SALE_STOCK_EGOC` by the same amount and restart.

## 9. Games: new wallets without coins

The games run on the chain from block 1. A wallet's 100 EGOC count after 24 hours. A new wallet on a checked iPhone starts without coins: the payment server checks the iPhone with Apple and signs a pass, and the chain pays the first 100 EGOC in daily steps.

1. The pass key is `GAME_PASS_SEED_MAINNET` in `/etc/ego-payments.env`. Its public half is `START_KEY_MAINNET` in `game_chain.rs`. They must match, and the public half cannot change after launch without a new release.
2. Back it up by yourself in your own SSH session: `sudo grep GAME_PASS_SEED_MAINNET /etc/ego-payments.env`. Write it on paper. Do not send it to anyone.
3. Add the Apple key to the same file: `APPLE_DEVICECHECK_KEY_ID`, `APPLE_TEAM_ID` and `APPLE_DEVICECHECK_KEY`, then `sudo systemctl restart ego-payments`. Until then new wallets cannot start without coins; everything else works.
4. If the pass key leaks, at most 500 new wallets a day can start, 105 EGOC each.
