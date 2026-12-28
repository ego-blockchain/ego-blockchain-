#!/bin/bash
set -u
APP="Ego Desktop"
BASE="https://raw.githubusercontent.com/ego-blockchain/ego-blockchain-/founders"
FOUNDER="ego1yqpvhuwdttnyq7mp0uxkum7g7vw7msxvfct8eksv"
DATA="$HOME/Library/Application Support/EgoMainnet"
DIR="$HOME/Library/EgoLaunch"
AGENTS="$HOME/Library/LaunchAgents"
stop() { echo "NOT SET UP: $1"; exit 1; }

[ "$(id -u)" != 0 ] || stop "Run this without sudo."
[ -f "$DATA/p2p_identity.bin" ] || stop "The founder wallet folder is not on this Mac account."
grep -rqsF --include='*.json' "$FOUNDER" "$DATA" || stop "The founder wallet $FOUNDER was not found."
[ -w /Applications ] || stop "This Mac account cannot install apps."
if [ -d "/Applications/$APP.app" ] && [ "$(/usr/libexec/PlistBuddy -c 'Print CFBundleIdentifier' "/Applications/$APP.app/Contents/Info.plist" 2>/dev/null)" = com.ego.desktop ]; then
  stop "The old testnet app \"Ego Desktop\" is still in Applications. Install Ego Desktop Testnet 0.3.725 from egoblockchain.com/download, start it, move the old app to the Trash, then paste this command again."
fi

while IFS= read -r seed; do
  first=$(head -c 20 "$seed" | tr -d '\0')
  [ "$first" = "ego-keyring-seed-v2:" ] || continue
  acct=$(tail -c +21 "$seed")
  echo "macOS may ask to read the wallet key now. Type this Mac's password and click Allow."
  umask 077
  security find-generic-password -s ego-desktop -a "wallet-seed-$acct" -w | tr -d '\n' | openssl base64 -d -A > "$seed.new"
  [ "$(wc -c < "$seed.new" | tr -d ' ')" = 32 ] || { rm -f "$seed.new"; stop "The wallet key could not be read. Nothing was changed."; }
  cp -p "$seed" "$seed.keychain" && chmod 600 "$seed.new" && mv "$seed.new" "$seed" || stop "The wallet key file could not be saved."
done < <(find "$DATA" -maxdepth 2 -name wallet.seed)

mkdir -p "$DIR" "$AGENTS"
cat > "$DIR/pub.pem" <<'PEM'
-----BEGIN PUBLIC KEY-----
MIIBojANBgkqhkiG9w0BAQEFAAOCAY8AMIIBigKCAYEA0ztQbXggleBRaOreivOV
DHrwpHo/XVEvwHLCy/z2bQHUrh5CH6UkOkeO22pvucli4mnlJpRBdPvL08YdYUuD
3CFkqRVl0K7kv4ezFabw90uuMHOo+s/XsL7LXG1vcgvlj7KBPn8dRDmJw3gy1C3Z
tPzrTSv8137pJ0UAaebN5RUoqz46tKxVo43JEi/anXB+uFkveEBuM6HFfY2MnNNB
zyA4P8e1j3u1MH71gTn4brVGJLMqfvYhqEe/QdfWr7ZTw66ILwAYOkSMBAFyGXpt
QnWW5T8yfSJObqj8QgHVM3EFWYtqjDZQU3t/ZJ5ffK+1/udW1l2j7cusP3B1wcmn
8qRNCjWVT6TzunhvkNQCFtyj7/fYuQGTn1yGDKKVSquBbmwD/VQV9++wMLBu/ikG
fonRHR1Jd9U2R0KzzQ0R5iCtwcNxUWVF66piB2whkUWBQwW7zEAgo+31BqenVZ+3
nUho7Bxob6vLoge9qpRhSyU0nV6FDDDI9lza679T85VRAgMBAAE=
-----END PUBLIC KEY-----
PEM
cat > "$DIR/install.sh" <<S
#!/bin/bash
APP="$APP"
BASE="$BASE"
S
cat >> "$DIR/install.sh" <<'S'
cd "$HOME/Library/EgoLaunch" || exit 1
log() { echo "$(date '+%Y-%m-%dT%H:%M:%S') $1" >> log.txt; }
[ "$(sysctl -n hw.optional.arm64 2>/dev/null)" = 1 ] && KIND=mac-arm64 || KIND=mac-x64
NODE="$HOME/Library/LaunchAgents/com.ego.launch.node.plist"
install_app() {
  local want=$1 url=$2 mnt="$PWD/mnt"
  curl -fsSL --retry 3 -o ego.dmg "$url" || { log "download failed"; return 1; }
  [ "$(shasum -a 256 ego.dmg | cut -d' ' -f1)" = "$want" ] || { log "the installer does not match the signed list"; return 1; }
  hdiutil detach "$mnt" -force >/dev/null 2>&1
  mkdir -p "$mnt"
  hdiutil attach -nobrowse -readonly -mountpoint "$mnt" ego.dmg >/dev/null || { log "the installer did not open"; return 1; }
  rm -rf "/Applications/.$APP.new"
  ditto "$mnt/$APP.app" "/Applications/.$APP.new"; local ok=$?
  hdiutil detach "$mnt" -force >/dev/null 2>&1
  [ $ok = 0 ] || { log "copying the app failed"; return 1; }
  xattr -cr "/Applications/.$APP.new"
  launchctl unload "$NODE" 2>/dev/null
  pkill -f "^/Applications/Ego Desktop Mainnet.app/Contents/MacOS/"
  pkill -f "^/Applications/$APP.app/Contents/MacOS/"
  sleep 5
  rm -rf "/Applications/$APP.app"
  mv "/Applications/.$APP.new" "/Applications/$APP.app" || { log "the app could not be put in place"; return 1; }
}
log "waiting for the final release"
while true; do
  t=$(date +%s)
  if curl -fsSL -o launch.txt "$BASE/launch.txt?$t" 2>/dev/null && curl -fsSL -o launch.sig "$BASE/launch.sig?$t" 2>/dev/null; then
    if openssl dgst -sha256 -verify pub.pem -signature launch.sig launch.txt >/dev/null 2>&1; then
      serial=$(awk '$1=="serial"{print $2}' launch.txt)
      have=$(cat done.txt 2>/dev/null || echo 0)
      read -r want url <<< "$(awk -v k=$KIND '$1==k{print $2, $3}' launch.txt)"
      if [ -n "$url" ] && [ "$serial" -gt "$have" ]; then
        log "release $serial found, downloading"
        install_app "$want" "$url" && echo "$serial" > done.txt && log "release $serial installed"
      fi
      if [ -f done.txt ] && ! launchctl list com.ego.launch.node >/dev/null 2>&1; then
        launchctl load "$NODE" && log "node started"
      fi
    else
      log "the release list has a wrong signature, ignored"
    fi
  fi
  sleep 300
done
S
cat > "$DIR/node.sh" <<S
#!/bin/bash
for v in \$(env | grep '^EGO_' | cut -d= -f1); do unset "\$v"; done
exec /usr/bin/caffeinate -is "/Applications/$APP.app/Contents/MacOS/$APP" --server
S
chmod 700 "$DIR/install.sh" "$DIR/node.sh"

plist() {
  cat > "$2" <<P
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>$1</string>
<key>ProgramArguments</key><array>$3</array>
<key>RunAtLoad</key><true/><key>KeepAlive</key><true/><key>ThrottleInterval</key><integer>10</integer>
<key>StandardErrorPath</key><string>$DIR/$1.log</string>
</dict></plist>
P
}
OLD="$AGENTS/com.ego.desktop.mainnet.plist"
if [ -f "$OLD" ]; then launchctl unload "$OLD" 2>/dev/null; mv "$OLD" "$DIR/old-autostart.plist"; fi
launchctl unload "$AGENTS/com.ego.launch.install.plist" 2>/dev/null
plist com.ego.launch.node "$AGENTS/com.ego.launch.node.plist" "<string>/bin/bash</string><string>$DIR/node.sh</string>"
plist com.ego.launch.install "$AGENTS/com.ego.launch.install.plist" "<string>/usr/bin/caffeinate</string><string>-is</string><string>/bin/bash</string><string>$DIR/install.sh</string>"
launchctl load "$AGENTS/com.ego.launch.install.plist"
sleep 5
launchctl list com.ego.launch.install 2>/dev/null | grep -q '"PID"' || stop "The background task did not start."
echo "READY. This Mac will install Ego Desktop by itself when the final release is out. Keep it plugged in, online, logged in, with the lid open."
