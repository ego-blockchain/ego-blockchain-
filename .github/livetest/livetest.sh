#!/usr/bin/env bash
set -u
WORK=${WORK:?}
BIN="$WORK/bin/ego-desktop"
NODES=${NODES:-4}
SRC=${SRC:-ego-desktop/src-tauri}

port_base() { echo $((48000 + $1 * 40)); }

node_env() {
  local i=$1 base
  base=$(port_base "$i")
  export EGO_DATA_DIR="$WORK/n$i"
  export EGO_HEADLESS=1 EGO_ORACLE_NO_PUSH=1 EGO_SIDEBAND_SPOOL=0 EGO_NO_ORACLE=1 MALLOC_ARENA_MAX=2
  export EGO_P2P_PORT=$((base + 1)) EGO_RPC_PORT=$((base + 2)) EGO_LOCK_PORT=$((base + 3)) EGO_HTTPS_PORT=$((base + 4))
  export EGO_GATEWAY_PORT=$((base + 5)) EGO_EO_WEB_PORT=$((base + 6)) EGO_SIDEBAND_LAN_PORT=$((base + 7))
  export EGO_SITES_HTTP_PORT=$((base + 8)) EGO_SITES_HTTPS_PORT=$((base + 9)) EGO_WEBRTC_TEST_PORT=$((base + 10))
  unset EGO_ORACLE_SUBMIT_TOKEN
  mkdir -p "$EGO_DATA_DIR"
}

start() {
  local i=$1
  (
    node_env "$i"
    nohup "$BIN" --server >> "$WORK/out_$i.log" 2>&1 &
    echo $! > "$WORK/pid_$i"
  )
  echo "$(date -u +%H:%M:%S) started n$i pid $(cat "$WORK/pid_$i")" | tee -a "$WORK/events.txt"
}

stop() {
  local i=$1 pid
  pid=$(cat "$WORK/pid_$i" 2>/dev/null) || return 0
  kill -INT "$pid" 2>/dev/null
  for _ in $(seq 1 30); do kill -0 "$pid" 2>/dev/null || break; sleep 1; done
  kill -9 "$pid" 2>/dev/null
  rm -f "$WORK/pid_$i"
  echo "$(date -u +%H:%M:%S) stopped n$i" | tee -a "$WORK/events.txt"
}

rpc() {
  local params=${3:-}
  [ -n "$params" ] || params='{}'
  curl -s -m 4 -X POST -H 'Content-Type: application/json' \
    -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"$2\",\"params\":$params}" \
    "http://127.0.0.1:$(( $(port_base "$1") + 2 ))/"
}

height() {
  rpc "$1" chain.getFinalizedHeight | grep -oE '"height":[0-9]+' | cut -d: -f2
}

draft() {
  for i in $(seq 1 "$NODES"); do
    (
      node_env "$i"
      export EGO_GENESIS_DRAFT=1
      nohup "$BIN" --server > "$WORK/draft_$i.log" 2>&1 &
      echo $! > "$WORK/pid_$i"
    )
  done
  for _ in $(seq 1 90); do
    sleep 2
    ok=0
    for i in $(seq 1 "$NODES"); do
      grep -q "Local peer ID" "$WORK/draft_$i.log" "$WORK/n$i/ego.log" 2>/dev/null && grep -q "^Wallet: " "$WORK/draft_$i.log" && ok=$((ok + 1))
    done
    [ "$ok" -eq "$NODES" ] && break
  done
  sleep 5
  for i in $(seq 1 "$NODES"); do stop "$i"; done
  : > "$WORK/entries.txt"
  : > "$WORK/peers.txt"
  for i in $(seq 1 "$NODES"); do
    (node_env "$i"; "$BIN" --genesis-entry) >> "$WORK/entries.txt" || { echo "no genesis entry for n$i"; cat "$WORK/draft_$i.log"; exit 1; }
    pid=$(grep -h -oE "Local peer ID: [A-Za-z0-9]+" "$WORK/draft_$i.log" "$WORK/n$i/ego.log" 2>/dev/null | head -1 | awk '{print $4}')
    [ -n "$pid" ] || { echo "no peer id for n$i"; exit 1; }
    echo "/ip4/127.0.0.1/tcp/$(( $(port_base "$i") + 1 ))/p2p/$pid" >> "$WORK/peers.txt"
    addr=$(node_env "$i"; "$BIN" --address)
    echo "$addr" > "$WORK/addr_$i"
    (node_env "$i"; "$BIN" --claim-address) | head -1 > "$WORK/twin_$i"
    [ -s "$WORK/twin_$i" ] || { echo "no testnet address for n$i"; exit 1; }
  done
  python3 - "$WORK" "$NODES" "$SRC" <<'PY'
import json, sys
work, n, src = sys.argv[1], int(sys.argv[2]), sys.argv[3]
seats = [json.loads(l) for l in open(f"{work}/entries.txt") if l.strip()]
addr = [open(f"{work}/addr_{i}").read().strip() for i in range(1, n + 1)]
keys = {"pool_key": addr[0], "backup_key": addr[-1], "sale_key": addr[2], "warrant_to": "", "arbiters": [addr[1 % n]]}
json.dump(seats, open(f"{src}/genesis_validators_mainnet.json", "w"), indent=2)
json.dump(keys, open(f"{src}/genesis_mainnet.json", "w"), indent=2)
open(f"{src}/seed_peers_mainnet.txt", "w").write(open(f"{work}/peers.txt").read())
twins = sorted({open(f"{work}/twin_{i}").read().strip(): 1_000_000_000 * i for i in (1, 2)}.items())
json.dump({"height": 5, "block_hash": "ab" * 32, "balances": [list(t) for t in twins]}, open(f"{src}/testnet_snapshot.json", "w"), indent=2)
PY
  cat "$SRC/testnet_snapshot.json"
  ts=$(date +%s)
  hash=$("$BIN" --genesis-hash "$ts" "$SRC/genesis_mainnet.json" "$SRC/genesis_validators_mainnet.json" "$SRC/testnet_snapshot.json")
  [ ${#hash} -eq 64 ] || { echo "bad genesis hash: $hash"; exit 1; }
  sed -i -E "s/^(    pub const GENESIS_HASH: &str = \")[0-9a-f]{64}(\";)/\1$hash\2/; s/^(    pub const GENESIS_TS: i64 = )1_79[0-9_]+;/\1$ts;/" "$SRC/src/net.rs"
  grep -n "GENESIS_HASH\|GENESIS_TS" "$SRC/src/net.rs"
  grep -q "$hash" "$SRC/src/net.rs" && grep -q "GENESIS_TS: i64 = $ts;" "$SRC/src/net.rs" || { echo "net.rs was not patched"; exit 1; }
  echo "$ts $hash" > "$WORK/genesis.txt"
  cat "$SRC/genesis_mainnet.json" "$SRC/seed_peers_mainnet.txt"
  for i in $(seq 1 "$NODES"); do rm -rf "$WORK/n$i/chain_rocksdb_draft" "$WORK/n$i/peers.json" "$WORK/n$i/dht_cache.json"; mv "$WORK/n$i/ego.log" "$WORK/n$i/ego-draft.log" 2>/dev/null; done
}

status_line() {
  local out=""
  for i in $(seq 1 "$NODES"); do out="$out n$i=$(height "$i")"; done
  echo "$out"
}

event_once() {
  grep -qx "$1" "$WORK/done_events" 2>/dev/null && return 1
  echo "$1" >> "$WORK/done_events"
  return 0
}

wait_level() {
  local who=$1 limit=$2
  for t in $(seq 1 $((limit / 10))); do
    sleep 10
    local hs lo hi
    hs=$(for i in $(seq 1 "$NODES"); do height "$i"; done | grep -E '^[0-9]+$' | sort -n)
    lo=$(echo "$hs" | head -1); hi=$(echo "$hs" | tail -1)
    if [ "$(echo "$hs" | grep -c .)" -eq "$NODES" ] && [ $((hi - lo)) -le 3 ]; then
      echo "$(date -u +%H:%M:%S) n$who level at $lo after $((t * 10))s" | tee -a "$WORK/events.txt"
      return 0
    fi
  done
  echo "$(date -u +%H:%M:%S) n$who NOT level after ${limit}s:$(status_line)" | tee -a "$WORK/events.txt"
  return 1
}

join_late() {
  local who=$((NODES + 1)) joined="" top mine
  rm -rf "$WORK/n$who"
  start "$who"
  for t in $(seq 1 60); do
    sleep 10
    top=$(height 1); mine=$(height "$who")
    [ -n "$joined" ] || { cat "$WORK/out_$who.log" "$WORK/n$who/ego.log" 2>/dev/null | grep -q "this node now holds the state certified" && joined=$((t * 10)); }
    if [ -n "$joined" ] && [ -n "$top" ] && [ -n "$mine" ] && [ $((top - mine)) -le 3 ]; then break; fi
  done
  sleep 240
  top=$(height 1); mine=$(height "$who")
  cat "$WORK/out_$who.log" "$WORK/n$who/ego.log" 2>/dev/null | grep "StateCert" | cut -c1-240 | tail -12 | tee -a "$WORK/events.txt"
  echo "$(date -u +%H:%M:%S) late node: checkpoint installed after ${joined:-never}s, now at ${mine:-none}, network at ${top:-none}" | tee -a "$WORK/events.txt"
  stop "$who"
  [ -n "$joined" ] && [ -n "$top" ] && [ -n "$mine" ] && [ $((top - mine)) -le 3 ]
}

chain_root() {
  cat "$WORK/out_$1.log" "$WORK/n$1/ego.log" 2>/dev/null | grep -oE "chain state at block [0-9]+ fingerprinted: [0-9]+ chunks, root [0-9a-f]+" | head -1
}

replay_agrees() {
  local who=$((NODES + 2)) want got=""
  rm -rf "$WORK/n$who"
  want=$(chain_root 1)
  export EGO_ARCHIVE=1
  start "$who"
  unset EGO_ARCHIVE
  for t in $(seq 1 60); do
    sleep 10
    got=$(chain_root "$who")
    [ -n "$got" ] && break
  done
  echo "$(date -u +%H:%M:%S) replayed: ${got:-nothing} | network: ${want:-nothing}" | tee -a "$WORK/events.txt"
  stop "$who"
  [ -n "$want" ] && [ "$got" = "$want" ]
}

marks="100 450 701 740 750 760 800 951 1001 1201 1301 1321 1381 1421 1461 1621 1700 1781 1941 2000"

watch() {
  local goal=$1 deadline=$2 down=0 lastlo=0 still=0
  touch "$WORK/milestones.txt"
  while true; do
    local hs lo hi n now
    hs=$(for i in $(seq 1 "$NODES"); do [ -f "$WORK/pid_$i" ] && height "$i"; done | grep -E '^[0-9]+$' | sort -n)
    n=$(echo "$hs" | grep -c .)
    lo=$(echo "$hs" | head -1); hi=$(echo "$hs" | tail -1)
    now=$(date +%s)
    running=$(ls "$WORK"/pid_* 2>/dev/null | wc -l)
    for m in $marks; do
      if [ -n "$lo" ] && [ "$lo" -ge "$m" ] && ! grep -q "^$m " "$WORK/milestones.txt"; then
        echo "$m $(date -u +%H:%M:%S)$(status_line)" | tee -a "$WORK/milestones.txt"
      fi
    done
    for i in $(seq 1 "$NODES"); do
      if grep -q "panicked" "$WORK/out_$i.log" 2>/dev/null; then echo "PANIC n$i: $(grep -h panicked "$WORK/out_$i.log" | tail -1)"; return 1; fi
    done
    if [ "$n" -lt "$running" ]; then down=$((down + 1)); else down=0; fi
    [ "$down" -ge 9 ] && { echo "NODE DOWN: only $n of $running answer:$(status_line)"; return 1; }
    if [ -n "$lo" ] && [ "$lo" = "$lastlo" ]; then still=$((still + 20)); else still=0; lastlo=$lo; fi
    [ "$still" -ge 240 ] && { echo "STALL ${still}s at $lo:$(status_line)"; return 1; }
    if [ -n "$lo" ] && [ $((hi - lo)) -gt 30 ]; then echo "SPLIT low=$lo high=$hi:$(status_line)"; return 1; fi
    if [ -n "$lo" ] && [ "$lo" -ge 400 ] && event_once restart_below_750; then
      stop 4; sleep 90; start 4; wait_level 4 900 || return 1
    fi
    if [ -n "$lo" ] && [ "$lo" -ge 1400 ] && event_once late_join; then
      join_late || { echo "LATE NODE DID NOT JOIN"; return 1; }
      replay_agrees || { echo "REPLAYED STATE DIFFERS"; return 1; }
    fi
    if [ -n "$lo" ] && [ "$lo" -ge 1700 ] && event_once stop_during_beacon; then
      stop 3; sleep 180; start 3; wait_level 3 900 || return 1
    fi
    [ -n "$lo" ] && [ "$lo" -ge "$goal" ] && { echo "REACHED $lo"; return 0; }
    [ "$now" -ge "$deadline" ] && { echo "TIME UP at $lo"; return 2; }
    sleep 20
  done
}

report() {
  {
    echo "## Mainnet live run"
    echo
    echo "Genesis: $(cat "$WORK/genesis.txt" 2>/dev/null)"
    echo
    echo '```'
    cat "$WORK/milestones.txt" 2>/dev/null
    echo
    cat "$WORK/events.txt" 2>/dev/null
    echo '```'
    for i in $(seq 1 "$NODES"); do
      echo "### n$i"
      echo '```'
      echo "beacon: $(rpc "$i" chain.getBeacon '{"terms":4}')"
      echo "balance: $(rpc "$i" wallet.getBalance "{\"address\":\"$(cat "$WORK/addr_$i" 2>/dev/null)\"}")"
      for p in "ConsensusV2/LIVE\] finalized" "\[Consensus\] finalized" "\[Beacon\]" "\[Claims\]" "panicked" "fork" "ERROR" "refused" "rejected" "Dilithium" "hybrid" "certificate"; do
        echo "$p: $(cat "$WORK/out_$i.log" "$WORK/n$i/ego.log" 2>/dev/null | grep -c -- "$p")"
      done
      cat "$WORK/out_$i.log" "$WORK/n$i/ego.log" 2>/dev/null | grep -E "\[Beacon\]" | tail -8
      cat "$WORK/out_$i.log" "$WORK/n$i/ego.log" 2>/dev/null | grep -E "StateCert" | tail -5
      echo '```'
    done
  } > "$WORK/report.md"
  cat "$WORK/report.md" >> "${GITHUB_STEP_SUMMARY:-/dev/stdout}"
  cat "$WORK/report.md"
}

cmd=$1; shift
case "$cmd" in
  draft) draft ;;
  start) for i in $(seq 1 "$NODES"); do start "$i"; done ;;
  stop) for i in $(seq 1 "$NODES"); do stop "$i"; done ;;
  watch) watch "$@" ;;
  report) report ;;
  status) status_line ;;
  *) echo "unknown command $cmd"; exit 1 ;;
esac
