#!/usr/bin/env bash
# Cuts a client release: bumps the app version, commits, tags vX.Y.Z and pushes.
# The tag triggers .github/workflows/release.yml (Linux and Windows builds of apps/native).
# Usage: scripts/release.sh <X.Y.Z | patch | minor | major>
set -euo pipefail
cd "$(dirname "$0")/.."

manifest=apps/native/Cargo.toml
current=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$manifest" | head -n1)
IFS=. read -r MA MI PA <<<"$current"
case ${1:-} in
  patch) next="$MA.$MI.$((PA + 1))" ;;
  minor) next="$MA.$((MI + 1)).0" ;;
  major) next="$((MA + 1)).0.0" ;;
  [0-9]*.[0-9]*.[0-9]*) next=$1 ;;
  *) echo "usage: $0 <X.Y.Z|patch|minor|major>   (current: $current)" >&2; exit 1 ;;
esac
# The in-app updater only offers plain X.Y.Z tags; the Windows setup needs numeric parts too.
[[ $next =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "invalid version: $next" >&2; exit 1; }

[[ $(git branch --show-current) == main ]] || { echo "release from main only" >&2; exit 1; }
[[ -z $(git status --porcelain) ]] || { echo "working tree not clean" >&2; exit 1; }
git fetch -q origin main
[[ $(git rev-parse HEAD) == $(git rev-parse origin/main) ]] || { echo "main is not in sync with origin" >&2; exit 1; }
git rev-parse -q --verify "refs/tags/v$next" >/dev/null && { echo "tag v$next exists" >&2; exit 1; }

sed -i "0,/^version = \".*\"/s//version = \"$next\"/" "$manifest"
# keep Cargo.lock's own entry in sync without touching dependencies
sed -i "/^name = \"peep-native\"$/{n;s/^version = \".*\"/version = \"$next\"/}" apps/native/Cargo.lock

git add "$manifest" apps/native/Cargo.lock
git commit -qm "release: v$next"
git tag -a "v$next" -m "Peep v$next"
git push -q origin main "v$next"
echo "v$next pushed → https://github.com/$(gh repo view --json nameWithOwner -q .nameWithOwner)/actions"
