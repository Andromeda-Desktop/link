#!/usr/bin/env bash
# A phone's apps on the desktop, over D-Bus alone: andromeda-linkd on a bus of its own inside user, network, and mount
# namespaces, and the headless phone with --apps, a folder that stands in for Android's package manager.
#
# Proves:
# 1. With the phone's apps switch off (as after pairing) /Apps refuses with not-allowed, though browsing is on, and the
#    phone's top folder does not name it.
# 2. AskSharing takes "apps", and refuses any feature but it and "browse".
# 3. With the switch on and browsing off, /Apps/.index.json names every app, its version, size, and the chips its code
#    is for; /Apps lists the apps and an app's folder its files, and everything else refuses.
# 4. An app's file reads back through StreamUrl with its SHA-256, its icon through Thumbnail, and nothing can be written.
# Every message is checked against api/messages.cddl. Writes results.jsonl, transcript.jsonl, linkd.log, hold.log to
# $OUT (default ./artifacts/link-apps).
set -euo pipefail
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
OUT=${OUT:-$(pwd)/artifacts/link-apps}
BIN=${LINK_BIN:-$ROOT/target/debug}
if [[ -z ${LINK_IN_NS:-} ]]; then
  rm -rf "$OUT"
  mkdir -p "$OUT"
  exec env LINK_IN_NS=1 OUT="$OUT" BIN="$BIN" unshare --user --map-root-user --net --mount bash "$0"
fi

RUNTIME=$(mktemp -d /tmp/link-apps.XXXX)
trap 'kill $(jobs -p) 2>/dev/null || true; wait 2>/dev/null; rm -rf "$RUNTIME"' EXIT
source "$(dirname "$0")/link_lib.sh"

ip link set lo up
private_bus system
connected() { devices | grep -q "'phone', true"; }
run_linkd
PORT=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["port"])' "$RUNTIME/desktop/andromeda-link/devices.json")

APPS=$RUNTIME/apps
python3 - "$APPS" <<'PY'
import os, sys, zipfile
def app(package, label, files):
    os.makedirs(os.path.join(sys.argv[1], package))
    for name, entries in files.items():
        with zipfile.ZipFile(os.path.join(sys.argv[1], package, name), "w") as apk:
            for entry in entries:
                apk.writestr(entry, os.urandom(200000))
    open(os.path.join(sys.argv[1], package, "label"), "w").write(label)
    open(os.path.join(sys.argv[1], package, "icon.png"), "wb").write(b"\x89PNG" + package.encode())
app("org.example.notes", "Notes", {"base.apk": ["classes.dex"]})
app("org.example.chat", "कुरा", {"base.apk": ["classes.dex"], "split_config.arm64_v8a.apk": ["lib/arm64-v8a/libchat.so"]})
PY
mkdir -p "$RUNTIME/storage"

CODE=$(link StartPairing | sed -E "s/^\('([0-9]+)', .*/\1/")
"$BIN/andromeda-link-phone" --state "$RUNTIME/phone" --name phone pair --code "$CODE" --addr "127.0.0.1:$PORT" > /dev/null \
  || fail "pairing"
hold() {
  RUST_LOG=info "$BIN/andromeda-link-phone" --state "$RUNTIME/phone" --name phone --transcript "$OUT/transcript.jsonl" \
    --browse-root "Storage=$RUNTIME/storage" --apps "$APPS" hold >> "$OUT/hold.jsonl" 2>> "$OUT/hold.log" &
  HOLD=$!
  wait_for 20 "the phone never connected" connected
  sleep 1
}
grants() {
  kill "$HOLD"; wait "$HOLD" 2>/dev/null || true
  python3 - "$RUNTIME/phone/devices.json" "$1" <<'PY'
import json, sys
store = json.load(open(sys.argv[1]))
store["peers"][0].setdefault("grants", {}).update(json.loads(sys.argv[2]))
json.dump(store, open(sys.argv[1], "w"))
PY
  hold
}
refused() {
  local reason=$1 output; shift
  output=$(link "$@" 2>&1) && fail "$* was answered: $output"
  [[ $output == *"$reason"* ]] || fail "$* did not refuse with $reason: $output"
}
hold
PHONE=$(devices | sed -E "s/.*\('([^']+)', 'phone', true\).*/\1/")

grants '{"browse": true, "apps": false}'
[[ $(link ListFiles "$PHONE" /) == *"'Storage'"* ]] || fail "browsing does not list Storage"
[[ $(link ListFiles "$PHONE" /) != *"'Apps'"* ]] || fail "the top folder names Apps while the switch is off"
refused not-allowed ListFiles "$PHONE" /Apps
refused not-allowed ReadFile "$PHONE" /Apps/.index.json 0 1000
record '{"step":"off-after-pairing","refusal":"not-allowed"}'

link AskSharing "$PHONE" apps > /dev/null || fail "the phone was not asked for its apps"
refused Rejected AskSharing "$PHONE" screen
record '{"step":"ask","features":["apps"]}'

grants '{"browse": false, "apps": true}'
refused not-allowed ListFiles "$PHONE" /Storage
[[ $(link ListFiles "$PHONE" /Apps) == *"'org.example.chat', true"*"'org.example.notes', true"* ]] || fail "/Apps: $(link ListFiles "$PHONE" /Apps)"
[[ $(link ListFiles "$PHONE" /Apps/org.example.chat) == *"'base.apk', false"*"'split_config.arm64_v8a.apk', false"* ]] || fail "an app's files"
fetch() { curl -sf "$(link StreamUrl "$PHONE" "$1" | sed -E "s/^\('(.*)',\)$/\1/")"; }
fetch /Apps/.index.json > "$OUT/index.json" || fail "the index was not served"
python3 - "$OUT/index.json" "$APPS" <<'PY' || fail "the index: $(cat "$OUT/index.json")"
import json, os, sys
index = json.load(open(sys.argv[1]))
apps = {app["package"]: app for app in index["apps"]}
assert index["format"] == 1 and set(apps) == {"org.example.notes", "org.example.chat"}
assert apps["org.example.notes"]["code"] == {} and apps["org.example.chat"]["code"] == {"arm64-v8a": ["libchat.so"]}
assert apps["org.example.chat"]["name"] == "कुरा"
folder = os.path.join(sys.argv[2], "org.example.chat")
assert apps["org.example.chat"]["bytes"] == sum(os.path.getsize(os.path.join(folder, f)) for f in os.listdir(folder) if f.endswith(".apk"))
PY
record '{"step":"index","apps":2}'

[[ $(fetch /Apps/org.example.chat/base.apk | sha256sum) == $(sha256sum < "$APPS/org.example.chat/base.apk") ]] || fail "an app's file reads back different"
[[ $(link Thumbnail "$PHONE" /Apps/org.example.notes 64) == *"0x89, 0x50, 0x4e, 0x47"* ]] || fail "no icon"
refused not-allowed WriteFile "$PHONE" /new.txt 0 "[byte 0x41]"
refused denied WriteFile "$PHONE" /Apps/org.example.chat/new.apk 0 "[byte 0x41]"
refused denied DeleteFile "$PHONE" /Apps/org.example.chat/base.apk
record '{"step":"files","sha256_match":true,"read_only":true}'

kill "$HOLD"
"$BIN/andromeda-link-phone" check-transcript "$ROOT/api/messages.cddl" "$OUT/transcript.jsonl" > "$OUT/schema.txt" 2>&1 \
  || fail "a message does not match the schema: $(tail -3 "$OUT/schema.txt")"
cat "$OUT/results.jsonl"
echo "PASS; artifacts: $OUT"
