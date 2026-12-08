#!/bin/sh
# Test the installed restore entry point against a fake iw and a private legacy ledger.
# No root, Wi-Fi, or host state is needed.
set -eu
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
bin=$dir/bin
state=$dir/ledger
mkdir "$bin"
# Only the test copy gets a temporary search path and ledger; production never accepts these from callers.
sed -e "s|^PATH=.*|PATH=$bin:/usr/bin:/bin|" -e "s|^state=.*|state=$state|" \
  "$here/../andromeda-link-wifi-power-save" > "$dir/recover"
cat > "$bin/id" <<'MOCK'
#!/bin/sh
printf '%s\n' "${MOCK_UID:-0}"
MOCK
cat > "$bin/stat" <<'MOCK'
#!/bin/sh
echo 0
MOCK
cat > "$bin/iw" <<'MOCK'
#!/bin/sh
set -eu
[ "$1" = dev ] && [ "$4" = power_save ]
case $3 in
get)
  printf 'Power save: %s\n' "$(cat "$TEST_DIR/$2")"
  ;;
set)
  printf '%s %s\n' "$2" "$5" >> "$TEST_DIR/calls"
  [ "$5" = on ]
  [ "$2" != "${REFUSED:-}" ] || exit 1
  [ "$2" != "${IGNORED:-}" ] || exit 0
  echo on > "$TEST_DIR/$2"
  ;;
*) exit 2 ;;
esac
MOCK
chmod +x "$bin/id" "$bin/stat" "$bin/iw"
export TEST_DIR=$dir

if sh "$dir/recover" off 2> "$dir/error"; then
  echo 'off must never succeed' >&2
  exit 1
fi
[ ! -e "$dir/calls" ]
sh "$dir/recover" restore # first install: no ledger
[ ! -e "$dir/calls" ]

for iface in wlan0 wlan1 wlan2 wlan3; do echo off > "$dir/$iface"; done
echo on > "$dir/wlan3"
printf 'wlan0\nwlan1\nwlan2\nwlan3' > "$state" # also accept the last line without its newline
if MOCK_UID=1000 sh "$dir/recover" restore 2> "$dir/error"; then
  echo 'unprivileged recovery must fail' >&2
  exit 1
fi
[ ! -e "$dir/calls" ]
if REFUSED=wlan1 IGNORED=wlan2 sh "$dir/recover" restore 2> "$dir/error"; then
  echo 'partial failure must produce a failing status' >&2
  exit 1
fi
printf 'wlan1\nwlan2\n' > "$dir/expected"
cmp "$dir/expected" "$state"
printf 'wlan0 on\nwlan1 on\nwlan2 on\n' > "$dir/expected"
cmp "$dir/expected" "$dir/calls"
grep -q 'Could not restore Wi-Fi power save for wlan1' "$dir/error"

sh "$dir/recover" restore
[ ! -e "$state" ]
[ "$(cat "$dir/wlan1")" = on ] && [ "$(cat "$dir/wlan2")" = on ]
before=$(wc -l < "$dir/calls")
sh "$dir/recover" restore
[ "$(wc -l < "$dir/calls")" -eq "$before" ] # successful recovery is idempotent

echo wlan0 > "$dir/foreign"
ln -s "$dir/foreign" "$state"
if sh "$dir/recover" restore 2> "$dir/error"; then
  echo 'symlink state must not be trusted' >&2
  exit 1
fi
[ -L "$state" ]
[ "$(wc -l < "$dir/calls")" -eq "$before" ]
echo 'legacy Wi-Fi power-save recovery: passed'
