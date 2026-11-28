#!/usr/bin/env bash
# Whether main's commit SHA is due for an automatic release: it prints the next tag when due, else nothing (the reason
# on stderr); an error fails it. It is due when it is main's head, every CI workflow its push started has passed, and
# shipped files changed since the last tag v*. The next tag raises the patch number. auto-release.yml asks on each push
# to main and each CI run that ends on main, so the last CI run to pass starts the release; a push that starts no CI
# releases at once.
#   tools/release-ready.sh SHA
set -euo pipefail
sha=$1
cd "$(dirname "$0")/.."
no() {
  echo "release-ready: $*" >&2
  exit 0
}
head=$(git ls-remote origin refs/heads/main | cut -f1)
[[ $head == "$sha" ]] || no "$sha is not main's head $head"
last=$(git describe --tags --abbrev=0 --match 'v[0-9]*' "$sha")
! git diff --quiet "$last" "$sha" -- . ':!*.md' ':!docs' ':!.github' ':!tools/release-ready.sh' \
  || no "nothing shipped changed since $last"
runs=$(gh run list --commit "$sha" --event push --limit 100 --json workflowName,status,conclusion \
  --jq '[.[] | select(.workflowName == "window" or .workflowName == "windows")]')
pending=$(jq -r '[.[] | select(.status != "completed") | .workflowName] | join(" ")' <<< "$runs")
[[ -z $pending ]] || no "waiting for $pending"
failed=$(jq -r '[.[] | select(.conclusion != "success") | "\(.workflowName) \(.conclusion)"] | join(", ")' <<< "$runs")
[[ -z $failed ]] || no "$failed"
IFS=. read -r major minor patch <<< "${last#v}"
echo "v$major.$minor.$((patch + 1))"
