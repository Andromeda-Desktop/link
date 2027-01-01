#!/usr/bin/env bash
# Phone notifications across restarts of link-session and of the notification server, on a private bus with
# link_shell_mock.py as the shell; nothing reaches the real session. Proves: a restarted link-session shows none of
# those on show again, still closes one the phone removes and still sends its action to the phone, closes one the phone
# removed meanwhile, quietly shows one posted or changed meanwhile, and shows the ones held at a lock once unlocked; a
# restarted notification server gets only what the user was not shown; a first run shows nothing that was live before.
# Writes results.jsonl, shell.jsonl, hold.jsonl, session.log, and linkd.log to $OUT (default
# ./artifacts/link-notifications).
set -euo pipefail
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
OUT=${OUT:-$(pwd)/artifacts/link-notifications}
BIN=${LINK_BIN:-$ROOT/target/debug}
export ANDROMEDA_LINK_NO_USB=1 # a test linkd runs no adb reverse, so the phone keeps the path the test set up
if [[ -z ${LINK_IN_NS:-} ]]; then
  rm -rf "$OUT"
  mkdir -p "$OUT"
  exec env LINK_IN_NS=1 OUT="$OUT" BIN="$BIN" unshare --user --map-root-user --net bash "$0"
fi

RUNTIME=$(mktemp -d /tmp/link-notifications.XXXX)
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
export XDG_RUNTIME_DIR=$RUNTIME

say() { printf '%s\n' "$*" >&3; }
post() { say "notify {\"id\":\"$1\",\"app\":\"Messages\",\"title\":\"Ann\",\"text\":\"$2\",\"category\":\"msg\",\"actions\":[{\"id\":\"0\",\"label\":\"Read\",\"reply\":false}]}"; }
# The shell's calls, one a line: "notify <id> <text or summary> <quiet|alert>" and "close <id>".
calls() {
  python3 -c '
import json, sys
for line in open(sys.argv[1]):
    call = json.loads(line)
    if call["event"] == "notify":
        print("notify", call["id"], call["body"] if call["app"] == "Messages" else call["summary"],
              "quiet" if call["quiet"] else "alert")
    elif call["event"] == "close":
        print("close", call["id"])' "$OUT/shell.jsonl"
}
shown_id() { calls | grep "^notify [0-9]* $1 " | tail -1 | cut -d' ' -f2; }
called() { calls | grep -qx "$1"; }
notified() { calls | grep -c '^notify' || true; }
live() { link LiveNotifications | grep -q "'$1'"; }

mkfifo "$RUNTIME/shell.in"
exec 4<> "$RUNTIME/shell.in"
# start_shell FIRST_ID
start_shell() {
  local ready; ready=$(grep -cs '"ready"' "$OUT/shell.jsonl" || true)
  python3 "$(dirname "$0")/link_shell_mock.py" "$OUT/shell.jsonl" "$1" < "$RUNTIME/shell.in" 2>> "$OUT/shell.log" &
  SHELL_PID=$!
  wait_for 10 "the stand-in shell did not start" eval "(( \$(grep -cs '\"ready\"' '$OUT/shell.jsonl') == ${ready:-0} + 2 ))"
}
start_session() {
  : > "$OUT/session.log"
  env XDG_STATE_HOME="$RUNTIME/session" XDG_CURRENT_DESKTOP=Andromeda "$BIN/andromeda-link-session" \
    > "$OUT/session.log" 2>&1 &
  SESSION_PID=$!
  wait_for 10 "andromeda-link-session did not start" grep -q running "$OUT/session.log"
}
stop() { kill "$1"; wait "$1" 2>/dev/null || true; }

start_shell 1
run_linkd
PORT=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["port"])' "$RUNTIME/desktop/andromeda-link/devices.json")
CODE=$(link StartPairing | sed -E "s/^\('([0-9]+)', .*/\1/")
in_phone "$BIN/andromeda-link-phone" --state "$RUNTIME/phone" --name phone pair --code "$CODE" --addr "10.79.0.1:$PORT" \
  > /dev/null || fail "pairing"
mkfifo "$RUNTIME/phone.in"
exec 3<> "$RUNTIME/phone.in"
in_phone "$BIN/andromeda-link-phone" --state "$RUNTIME/phone" --name phone hold < "$RUNTIME/phone.in" \
  > "$OUT/hold.jsonl" 2> "$OUT/hold.log" &
wait_for 10 "the phone never connected" connected

post before "Before the first run"
wait_for 5 "the daemon never had the first post" live before
start_session
sleep 1 # real time: a re-show would follow the start at once
[[ $(notified) == 0 ]] || fail "the first run showed what was live before it: $(calls)"
record '{"step":"first-run","notify":0}'

post one "Coming at 6?"
post two "Build failed"
post three "Call me"
wait_for 5 "the three posts did not show" eval '[[ $(notified) == 3 ]]'
ONE=$(shown_id "Coming at 6?") TWO=$(shown_id "Build failed") THREE=$(shown_id "Call me")
stop "$SESSION_PID"
say "unnotify one"
post two "Build fixed"
post four "Dinner?"
wait_for 5 "the daemon never had the changes" eval 'live four && live "Build fixed" && ! live one'
start_session
wait_for 5 "one, removed meanwhile, did not close" called "close $ONE"
wait_for 5 "two, changed meanwhile, was not replaced quietly" called "notify $TWO Build fixed quiet"
wait_for 5 "four, posted meanwhile, did not show quietly" eval 'calls | grep -q "^notify [0-9]* Dinner? quiet$"'
sleep 1 # real time: a re-show would follow the start at once
[[ $(notified) == 5 ]] || fail "the restart showed something again: $(calls)"
printf 'invoke %s phone:0\n' "$THREE" >&4
wait_for 5 "an action from before the restart never reached the phone: $(tail -3 "$OUT/hold.jsonl")" \
  grep -q 'notification-action.*three\|three.*notification-action' "$OUT/hold.jsonl"
say "unnotify three"
wait_for 5 "three, shown before the restart, did not close" called "close $THREE"
record '{"step":"session-restart","shown_again":0,"quiet":2,"closed":2,"action":1}'

printf 'lock on\n' >&4
sleep 0.5 # real time: the lock state has no reply to wait for
post five "Lunch?"
wait_for 5 "no count while locked" eval 'calls | grep -q "^notify [0-9]* 1 phone notification quiet$"'
COUNT=$(shown_id "1 phone notification")
stop "$SESSION_PID"
start_session
wait_for 5 "the count was not taken over" eval '(( $(calls | grep -cx "notify $COUNT 1 phone notification quiet") == 2 ))'
calls | grep -q "Lunch?" && fail "a post showed in full while locked: $(calls)"
printf 'lock off\n' >&4
wait_for 5 "the held post did not show at unlock" eval 'calls | grep -q "^notify [0-9]* Lunch? quiet$"'
wait_for 5 "the count did not close at unlock" called "close $COUNT"
record '{"step":"held-across-restart","shown_at_unlock":1}'

BEFORE=$(notified)
stop "$SHELL_PID"
post six "Are you there?"
wait_for 5 "the daemon never had the sixth post" live six
wait_for 5 "link-session did not try to show it" grep -q "Notify:" "$OUT/session.log"
start_shell 1000
wait_for 5 "a post from while the server was away never showed" called "notify 1000 Are you there? quiet"
sleep 1 # real time: a re-show would follow at once
[[ $(notified) == $((BEFORE + 1)) ]] || fail "the restarted server was given more than that: $(calls)"
say "unnotify six"
wait_for 5 "six did not close" called "close 1000"
record '{"step":"server-restart","shown":1}'
cat "$OUT/results.jsonl"
echo "PASS; artifacts: $OUT"
