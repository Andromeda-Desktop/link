#!/usr/bin/env bash
# The desktop stays awake while a phone presents or mirrors here, against a mock org.freedesktop.ScreenSaver on a
# private bus; nothing reaches the real session. Proves: with the input grant, the phone's `presenting on` makes
# KeepAwake true and link-session calls Inhibit; `presenting off` makes it false and link-session calls UnInhibit with
# the same cookie; an OpenMirror stream holds the inhibit until the viewer closes it; a ScreenSaver that restarts while
# the phone presents is inhibited again, and gets its own cookie back. On a desktop other than Andromeda,
# the phone's `ring on` makes link-session play the ring through pw-play and report ringing; `ring off` stops the
# player and reports it stopped. Writes results.jsonl,
# screensaver.log, shell.jsonl, session.log, hold.jsonl, and linkd.log to $OUT (default ./artifacts/link-awake).
set -euo pipefail
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
OUT=${OUT:-$(pwd)/artifacts/link-awake}
BIN=${LINK_BIN:-$ROOT/target/debug}
if [[ -z ${LINK_IN_NS:-} ]]; then
  rm -rf "$OUT"
  mkdir -p "$OUT"
  exec env LINK_IN_NS=1 OUT="$OUT" BIN="$BIN" unshare --user --map-root-user --net bash "$0"
fi

RUNTIME=$(mktemp -d /tmp/link-awake.XXXX)
trap 'kill $(jobs -p) 2>/dev/null || true; wait 2>/dev/null; rm -rf "$RUNTIME"' EXIT
source "$(dirname "$0")/link_lib.sh"

ip link set lo up
ip link add d0 type veth peer name p0
unshare --net sleep infinity &
PHONE_NS=$!
for _ in $(seq 50); do [[ $(readlink /proc/$PHONE_NS/ns/net) != "$(readlink /proc/self/ns/net)" ]] && break; sleep 0.02; done
ip link set p0 netns "$PHONE_NS"
ip addr add 10.79.0.1/24 dev d0
ip link set d0 up
in_phone() { nsenter -t "$PHONE_NS" -n -- "$@"; }
in_phone ip link set lo up
in_phone ip addr add 10.79.0.2/24 dev p0
in_phone ip link set p0 up

private_bus system
unset WAYLAND_DISPLAY DISPLAY

SAVER=(-d org.freedesktop.ScreenSaver -o /org/freedesktop/ScreenSaver)
python3 -m dbusmock -l "$OUT/screensaver.log" org.freedesktop.ScreenSaver /org/freedesktop/ScreenSaver \
  org.freedesktop.ScreenSaver 2>> "$OUT/dbus.log" &
SAVER_PID=$!
wait_for 10 "the mock ScreenSaver never started" gdbus introspect --session "${SAVER[@]}" > /dev/null 2>&1
add_method() { gdbus call --session "${SAVER[@]}" -m org.freedesktop.DBus.Mock.AddMethod org.freedesktop.ScreenSaver "$@" > /dev/null; }
add_method Inhibit ss u 'ret = dbus.UInt32(4242)'
add_method UnInhibit u '' ''
add_method GetActive '' b 'ret = False'

connected() { prop Devices | grep -q "'phone', true"; }
awake() { prop KeepAwake | grep -q "$1"; }
calls() { grep -c "$1" "$OUT/screensaver.log" || true; }
say() { printf '%s\n' "$*" >&3; }

run_linkd
# A pw-play that logs its sound and plays for 30 s, standing in for the audio server.
mkdir -p "$RUNTIME/bin"
printf '#!/bin/sh\necho "play $1" >> %s/player.log\nexec sleep 30\n' "$RUNTIME" > "$RUNTIME/bin/pw-play"
chmod +x "$RUNTIME/bin/pw-play"
PATH=$RUNTIME/bin:$PATH XDG_CURRENT_DESKTOP=GNOME "$BIN/andromeda-link-session" > "$OUT/session.log" 2>&1 &
wait_for 10 "andromeda-link-session did not start" grep -q running "$OUT/session.log"
PORT=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["port"])' "$RUNTIME/desktop/andromeda-link/devices.json")
CODE=$(link StartPairing | sed -E "s/^\('([0-9]+)', .*/\1/")
in_phone "$BIN/andromeda-link-phone" --state "$RUNTIME/phone" --name phone pair --code "$CODE" --addr "10.79.0.1:$PORT" \
  > /dev/null || fail "pairing"
ID=$(prop Devices | grep -o "'[0-9a-f]\{32\}', 'phone'" | cut -d"'" -f2)
link SetGrant "$ID" input true > /dev/null
# The phone's Screen switch for this desktop, which the app's user turns on.
python3 - "$(find "$RUNTIME/phone" -name devices.json)" <<'PY'
import json, sys
store = json.load(open(sys.argv[1]))
for peer in store["peers"]:
    peer.setdefault("grants", {})["screen"] = True
json.dump(store, open(sys.argv[1], "w"))
PY

# Two seconds of 64x64 H.264 with access unit delimiters, as the phone's capture would send.
ffmpeg -loglevel error -f lavfi -i testsrc=size=64x64:rate=30 -t 2 -c:v libx264 -x264-params aud=1 -bsf:v h264_mp4toannexb \
  -f h264 "$RUNTIME/screen.h264"
mkfifo "$RUNTIME/phone.in"
exec 3<> "$RUNTIME/phone.in"
in_phone "$BIN/andromeda-link-phone" --state "$RUNTIME/phone" --name phone --mirror-file "$RUNTIME/screen.h264" \
  --mirror-size 64x64 hold < "$RUNTIME/phone.in" > "$OUT/hold.jsonl" 2> "$OUT/hold.log" &
wait_for 10 "the phone never connected" connected
awake false || fail "KeepAwake is on before anything runs: $(prop KeepAwake)"

say "presenting on"
wait_for 5 "KeepAwake never went on: $(prop KeepAwake); $(tail -2 "$OUT/hold.jsonl")" awake true
wait_for 5 "link-session never called Inhibit: $(tail -3 "$OUT/session.log")" eval '(( $(calls "Inhibit \"Andromeda Link\"") == 1 ))'
record '{"step":"presenting-on","keep_awake":true,"inhibit":1}'
say "presenting off"
wait_for 5 "KeepAwake never went off: $(prop KeepAwake)" awake false
wait_for 5 "link-session never called UnInhibit: $(tail -3 "$OUT/session.log")" eval '(( $(calls "UnInhibit 4242") == 1 ))'
record '{"step":"presenting-off","keep_awake":false,"uninhibit":1}'

# A viewer holds the mirror's socket open until told to close it.
python3 - "$RUNTIME/close" > "$RUNTIME/viewer.out" 2>&1 <<'PY' &
import os, sys, time
import dbus
link = dbus.Interface(dbus.SessionBus().get_object("org.andromeda.Link1", "/org/andromeda/Link1"), "org.andromeda.Link1")
device = [d for d, name, _ in link.get_dbus_method("Get", "org.freedesktop.DBus.Properties")("org.andromeda.Link1", "Devices") if name == "phone"][0]
fd, width, height = link.OpenMirror(device, timeout=60)
stream = os.fdopen(fd.take(), "rb", buffering=0)
print("streaming", len(stream.read(4096)), width, height, flush=True)
while not os.path.exists(sys.argv[1]):
    time.sleep(0.1)
stream.close()
print("closed", flush=True)
PY
wait_for 30 "the mirror never streamed: $(cat "$RUNTIME/viewer.out")" grep -q streaming "$RUNTIME/viewer.out"
wait_for 5 "KeepAwake never went on for the mirror: $(prop KeepAwake)" awake true
wait_for 5 "no Inhibit for the mirror" eval '(( $(calls "Inhibit \"Andromeda Link\"") == 2 ))'
record '{"step":"mirror-open","keep_awake":true,"inhibit":2}'
touch "$RUNTIME/close"
wait_for 10 "KeepAwake stayed on after the viewer closed: $(prop KeepAwake)" awake false
wait_for 5 "no UnInhibit after the mirror" eval '(( $(calls "UnInhibit 4242") == 2 ))'
record '{"step":"mirror-closed","keep_awake":false,"uninhibit":2}'

say "presenting on"
wait_for 5 "no Inhibit before the ScreenSaver restarts" eval '(( $(calls "Inhibit \"Andromeda Link\"") == 3 ))'
kill "$SAVER_PID"
python3 "$(dirname "$0")/link_shell_mock.py" "$OUT/shell.jsonl" 77 < /dev/null 2>> "$OUT/dbus.log" &
wait_for 10 "the restarted ScreenSaver was never inhibited: $(tail -3 "$OUT/session.log")" \
  grep -qs '"inhibit", "id": 77' "$OUT/shell.jsonl"
say "presenting off"
wait_for 5 "the restarted ScreenSaver never got its cookie back: $(cat "$OUT/shell.jsonl")" \
  grep -q '"uninhibit", "id": 77' "$OUT/shell.jsonl"
(( $(grep -c '"inhibit"' "$OUT/shell.jsonl") == 1 )) || fail "inhibited more than once: $(cat "$OUT/shell.jsonl")"
record '{"step":"screensaver-restart","inhibit":1,"uninhibit":1}'

rings() { grep -c "\"event\":\"desktop-ringing\".*\"on\":$1" "$OUT/hold.jsonl" || true; }
say "ring on"
wait_for 5 "link-session never played the ring: $(tail -3 "$OUT/session.log")" grep -q "play .*phone-incoming-call.oga" "$RUNTIME/player.log"
wait_for 5 "the phone never heard the desktop ringing" eval '(( $(rings true) == 1 ))'
say "ring off"
wait_for 5 "the phone never heard the ring stop" eval '(( $(rings false) == 1 ))'
wait_for 5 "the player still runs after ring off" eval '! pgrep -f "sleep 30" -P "$(pgrep -f andromeda-link-session | head -1)" > /dev/null'
record '{"step":"ring","played":true,"reported_on":1,"reported_off":1}'
cat "$OUT/results.jsonl"
echo "PASS; artifacts: $OUT"
