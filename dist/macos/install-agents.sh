#!/bin/bash
# Loads the Link service and link-session as launchd agents of the current user, from the installed app. An agent whose
# installed plist already equals this app's keeps running, or starts if it stopped; the plists carry the app's version,
# so an update restarts both.
set -euo pipefail
APP=${1:-/Applications/Andromeda Link.app}
AGENTS=$HOME/Library/LaunchAgents
LOGS=$HOME/Library/Logs/Andromeda\ Link
mkdir -p "$AGENTS" "$LOGS"
for label in org.andromeda.linkd org.andromeda.link-session; do
  # The agents name the app's executable; point them at wherever the app was put.
  plist=$(sed -e "s|/Applications/Andromeda Link.app|$APP|" -e "s|@LOGS@|$LOGS|" \
    "$APP/Contents/Resources/LaunchAgents/$label.plist")
  if [ -f "$AGENTS/$label.plist" ] && [ "$plist" = "$(cat "$AGENTS/$label.plist")" ] \
    && launchctl print "gui/$(id -u)/$label" > /dev/null 2>&1; then
    # A service that stopped cleanly (a quit, a kill) starts again with the window; a running one is left alone.
    launchctl kickstart "gui/$(id -u)/$label"
    continue
  fi
  launchctl bootout "gui/$(id -u)/$label" 2> /dev/null || true
  # bootout returns while launchd still ends the old process; a bootstrap before it is gone fails with error 5.
  for _ in $(seq 100); do
    launchctl print "gui/$(id -u)/$label" > /dev/null 2>&1 || break
    sleep 0.1
  done
  printf '%s\n' "$plist" > "$AGENTS/$label.plist"
  for try in 1 2 3 4 5; do
    launchctl bootstrap "gui/$(id -u)" "$AGENTS/$label.plist" && break
    [ "$try" = 5 ] && exit 1
    sleep 1
  done
done
