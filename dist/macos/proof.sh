#!/usr/bin/env bash
# On a clean Mac: installs Andromeda Link from the release zip into /Applications, starts the window, which loads
# andromeda-linkd and link-session as launchd agents, and decodes the pairing QR code the window shows with no phone
# paired, with its own catalog loaded. Writes pairing.png and the logs to OUT_DIR. Needs zbarimg.
#   dist/macos/proof.sh ZIP OUT_DIR
set -euo pipefail
zip=$(realpath "${1:?zip}")
mkdir -p "${2:?output dir}"
out=$(realpath "$2")
app="/Applications/Andromeda Link.app"
rm -rf "$app"
ditto -x -k "$zip" /Applications
codesign --verify --deep --strict "$app"
echo "installed: $(du -sh "$app" | cut -f1)"

logs="$HOME/Library/Logs/Andromeda Link"
# 60 s deadline per wait, at 0.5 s steps.
wait_for() {
  local what=$1 i
  shift
  for i in $(seq 120); do "$@" > /dev/null 2>&1 && return 0; sleep 0.5; done
  echo "proof.sh: $what" >&2
  screencapture -x "$out/failure.png" || true
  sample "$(pgrep -f 'andromeda-link-app --daemon' | head -n 1)" 2 -file "$out/linkd-sample.txt" > /dev/null 2>&1 || true
  cp "$logs"/*.log "$out/" 2> /dev/null || true
  tail -n 30 "$out"/*.log >&2 || true
  exit 1
}
# Home shows no code; another page starts pairing once linkd answers.
"$app/Contents/MacOS/andromeda-link-app" --action=page -- waiting > "$out/window.log" 2>&1 &
window=$!
wait_for "the window loaded no linkd agent" launchctl print "gui/$(id -u)/org.andromeda.linkd"
wait_for "andromeda-linkd made no socket" test -S "$HOME/Library/Application Support/Andromeda Link/link.sock"
# A clean Mac's first-run permission prompts cover the window, so the capture is the window alone.
window_id=$(mktemp -d)/window-id
swiftc -O -o "$window_id" "$(dirname "$0")/window-id.swift"
qr() {
  local id
  id=$("$window_id" "$window") && screencapture -x -o -l "$id" "$out/pairing.png" \
    && zbarimg -q --raw "$out/pairing.png" > "$out/uri.txt"
}
wait_for "the window showed no pairing QR code" qr
echo "pairing QR: $(cut -d'&' -f1 "$out/uri.txt")"
cp "$logs"/*.log "$out/" 2> /dev/null || true
if grep "no English catalog" "$out/window.log" >&2; then exit 1; fi
