#!/usr/bin/env bash
# Test only: pairs the debug app on an emulator with a private andromeda-linkd, then answers and declines a call.
set -euo pipefail
export ANDROMEDA_LINK_NO_USB=1
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
OUT=$PWD/artifacts/answer-check; PACKAGE=org.andromeda.link
rm -rf "$OUT"; mkdir -p "$OUT"; RUNTIME=$(mktemp -d)
source "$ROOT/tests/e2e/link_lib.sh"
adb() { "$ADB" -s emulator-5554 "$@"; }
trap 'adb logcat -d > "$OUT/logcat.txt" 2>&1 || true; kill $(jobs -p) 2>/dev/null || true' EXIT
heard() { grep -F "org.andromeda.Link1.$1 " "$OUT/signals.txt" | grep -qF -- "$2"; }
tap() { # TEXT: taps the node with this text
  local at
  adb exec-out uiautomator dump /dev/tty > "$OUT/ui.xml" 2> /dev/null || return 1
  at=$(python3 -c '
import re, sys
m = re.search(r"text=\"%s\"[^>]*bounds=\"\[(\d+),(\d+)\]\[(\d+),(\d+)\]\"" % re.escape(sys.argv[1]), open(sys.argv[2]).read())
if not m: sys.exit(1)
a, b, c, d = map(int, m.groups()); print((a + c) // 2, (b + d) // 2)' "$1" "$OUT/ui.xml") || return 1
  adb shell input tap $at
}
answerable() { prop DeviceInfo | grep -q "'call_answer': <$1>"; }

private_bus system
run_linkd
gdbus monitor --session -d org.andromeda.Link1 -o /org/andromeda/Link1 > "$OUT/signals.txt" 2>&1 &
adb install "$APK" > /dev/null || fail "install"
URI=$(link StartPairing | sed -E "s/^\('[0-9]+', '([^']+)'\)$/\1/")
adb shell am start -W -a android.intent.action.VIEW -d "'$URI'" "$PACKAGE" > /dev/null
texts() { grep -oE '(text|content-desc)="[^"]+"' "$OUT/ui.xml" | tr '\n' ' '; }
# The debug build calls itself old, so the app offers its update over the pairing question.
for i in $(seq 25); do connected && break; tap "Not now" || tap Pair || tap Allow || echo "try $i: $(texts)"; sleep 1; done
connected || fail "not connected: $(devices) $(texts)"
ID=$(devices | grep -o "'[0-9a-f]\{32\}'" | head -1 | tr -d "'")
record '{"step":"paired"}'

for permission in READ_PHONE_STATE READ_CALL_LOG READ_CONTACTS; do adb shell pm grant "$PACKAGE" "android.permission.$permission"; done
adb emu gsm call 5551234 > /dev/null
wait_for 30 "no ringing Call" heard Call "'$ID', 'ringing'"
answerable false || fail "offered without the Phone permission"
link CallAction "$ID" answer > /dev/null 2>&1 && fail "answered without the Phone permission"
adb emu gsm cancel 5551234 > /dev/null
wait_for 20 "the caller did not hang up" heard Call "'$ID', 'idle'"
record '{"step":"no permission, no answer"}'

adb shell pm grant "$PACKAGE" android.permission.ANSWER_PHONE_CALLS
adb emu gsm call 5551234 > /dev/null
wait_for 30 "the ringing call cannot be answered here" answerable true
link CallAction "$ID" answer > /dev/null || fail "CallAction answer"
wait_for 20 "the call was not answered" heard Call "'$ID', 'active'"
call_state() { adb shell dumpsys telephony.registry | grep -q "mCallState=$1"; } # 0 none, 2 in a call
call_state 2 || fail "Android has no running call"
wait_for 10 "an answered call still offers answer" answerable false
sleep 3 # real time: an answered call must stay up
call_state 2 || fail "the answered call did not stay"
link CallAction "$ID" decline > /dev/null || fail "CallAction decline"
wait_for 20 "the answered call did not end" eval '! call_state 2'
record '{"step":"answered, stayed up, ended"}'
echo "ok answer_check"
