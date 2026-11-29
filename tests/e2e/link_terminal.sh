#!/usr/bin/env bash
# The phone's terminal through linkd and a real andromeda-ptyd, in a user and network namespace. Proves: without the
# terminal grant linkd drops every term-up and opens no stream; with it the phone starts a tab, sees its output in a
# frame and its exit; a frame a viewer may not send (TakeSize) is dropped while the rest pass; a grant taken back
# during a tab ends it with term-closed "revoked"; with ptyd gone the phone gets term-closed "unavailable". Needs
# andromeda-ptyd (PTYD, default the desktop checkout's debug build). Writes results.jsonl, term-*.jsonl, ptyd.log and
# linkd.log to $OUT (default ./artifacts/link-terminal).
set -euo pipefail
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
OUT=${OUT:-$(pwd)/artifacts/link-terminal}
BIN=${LINK_BIN:-$ROOT/target/debug}
PTYD=${PTYD:-$ROOT/../apps/terminal/target/debug/andromeda-ptyd}
export ANDROMEDA_LINK_NO_USB=1
if [[ -z ${LINK_IN_NS:-} ]]; then
  [[ -x $PTYD ]] || { echo "FAIL: no andromeda-ptyd at $PTYD (set PTYD)" >&2; exit 1; }
  rm -rf "$OUT"
  mkdir -p "$OUT"
  exec env LINK_IN_NS=1 OUT="$OUT" BIN="$BIN" PTYD="$PTYD" unshare --user --map-root-user --net bash "$0"
fi

RUNTIME=$(mktemp -d /tmp/link-terminal.XXXX)
trap 'kill $(jobs -p) 2>/dev/null || true; wait 2>/dev/null; rm -rf "$RUNTIME"' EXIT
source "$(dirname "$0")/link_lib.sh"

ip link set lo up
ip link add d0 type veth peer name p0
unshare --net sleep infinity &
PHONE_NS=$!
for _ in $(seq 50); do [[ $(readlink /proc/$PHONE_NS/ns/net) != "$(readlink /proc/self/ns/net)" ]] && break; sleep 0.02; done
ip link set p0 netns "$PHONE_NS"
ip addr add 10.77.0.1/24 dev d0
ip link set d0 up
in_phone() { nsenter -t "$PHONE_NS" -n -- "$@"; }
in_phone ip link set lo up
in_phone ip addr add 10.77.0.2/24 dev p0
in_phone ip link set p0 up

private_bus
unset WAYLAND_DISPLAY DISPLAY

"$PTYD" --socket "$RUNTIME/ptyd.sock" > "$OUT/ptyd.log" 2>&1 &
PTYD_PID=$!
wait_for 5 "andromeda-ptyd did not listen" test -S "$RUNTIME/ptyd.sock"
run_linkd ANDROMEDA_PTYD_SOCKET="$RUNTIME/ptyd.sock"
PORT=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["port"])' "$RUNTIME/desktop/andromeda-link/devices.json")
CODE=$(link StartPairing | sed -E "s/^\('([0-9]+)', .*/\1/")
phone() { in_phone "$BIN/andromeda-link-phone" --state "$RUNTIME/phone" --name phone "$@"; }
phone pair --code "$CODE" --addr "10.77.0.1:$PORT" > /dev/null || fail "pairing"
ID=$(prop Devices | grep -o "'[0-9a-f]\{32\}', 'phone'" | cut -d"'" -f2)
# The output is computed, so the typed command line alone never matches.
TAB=(sh -c 'echo term-e2e-$((6 * 7))')

# Off after pairing: linkd drops the frames and opens no stream.
if phone term --seconds 3 -- "${TAB[@]}" > "$OUT/term-off.jsonl" 2> "$OUT/term-off.log"; then
  fail "a term ran without the grant: $(cat "$OUT/term-off.jsonl")"
fi
grep -q "no term-stream" "$OUT/term-off.log" || fail "without the grant: $(cat "$OUT/term-off.log")"
grep -q "dropped a term-up its grant does not allow" "$OUT/linkd.log" || fail "linkd did not drop the term-up"
record '{"step":"no-grant","stream":false}'

link SetGrant "$ID" terminal true > /dev/null
phone term --seconds 10 -- "${TAB[@]}" > "$OUT/term-on.jsonl" 2> "$OUT/term-on.log" || fail "term: $(cat "$OUT/term-on.log")"
grep -q '"kind":"spawned-view"' "$OUT/term-on.jsonl" || fail "no spawned-view: $(cat "$OUT/term-on.jsonl")"
grep '"kind":"screen"' "$OUT/term-on.jsonl" | grep -q 'term-e2e-42' || fail "no output screen: $(cat "$OUT/term-on.jsonl")"
grep -q '"kind":"exited".*"status":0' "$OUT/term-on.jsonl" || fail "no exit: $(cat "$OUT/term-on.jsonl")"
record '{"step":"grant","output":true,"exited":0}'

phone term --refused --seconds 10 -- "${TAB[@]}" > "$OUT/term-refused.jsonl" 2> "$OUT/term-refused.log" \
  || fail "term --refused: $(cat "$OUT/term-refused.log")"
grep -q "dropped a term-up frame a viewer may not send" "$OUT/linkd.log" || fail "linkd passed TakeSize on"
grep '"kind":"screen"' "$OUT/term-refused.jsonl" | grep -q 'term-e2e-42' || fail "the frames after TakeSize did not pass"
record '{"step":"viewer-only","take_size":"dropped"}'

phone term --seconds 20 -- sh -c 'echo term-e2e-long; sleep 30' > "$OUT/term-revoked.jsonl" 2> "$OUT/term-revoked.log" &
REVOKED_PID=$!
wait_for 10 "the long tab did not start" grep -q 'term-e2e-long' "$OUT/term-revoked.jsonl"
link SetGrant "$ID" terminal false > /dev/null
wait "$REVOKED_PID" || fail "term during revoke: $(cat "$OUT/term-revoked.log")"
grep -q '"kind":"term-closed","reason":"revoked"' "$OUT/term-revoked.jsonl" \
  || fail "no term-closed revoked: $(cat "$OUT/term-revoked.jsonl")"
record '{"step":"revoke","closed":"revoked"}'
link SetGrant "$ID" terminal true > /dev/null

kill "$PTYD_PID"
wait "$PTYD_PID" 2>/dev/null || true
phone term --seconds 10 -- "${TAB[@]}" > "$OUT/term-gone.jsonl" 2> "$OUT/term-gone.log" || fail "term without ptyd: $(cat "$OUT/term-gone.log")"
grep -q '"kind":"term-closed","reason":"unavailable"' "$OUT/term-gone.jsonl" || fail "no term-closed: $(cat "$OUT/term-gone.jsonl")"
record '{"step":"ptyd-gone","closed":"unavailable"}'
echo "PASS link_terminal"
