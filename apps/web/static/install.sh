#!/usr/bin/env bash
# Usage: curl -fsSL https://YOUR-PEEP-HOST/install.sh | bash -s -- \
#   --api-url https://YOUR-API-HOST --web-url https://YOUR-PEEP-HOST
# Installs the latest EaeDave/peep app for Linux x86_64 into ~/.local/bin; never reads secrets from stdin.
set -euo pipefail

fail() { printf 'peep: %s\n' "$*" >&2; exit 1; }
api_url='' web_url='' version=''
while (($#)); do
  case $1 in
    --api-url|--web-url)
      (($# >= 2)) || fail "Missing value for $1"
      [[ $2 == https://* && $2 != *[$'\r\n\t ']* ]] || fail 'URLs must use HTTPS and contain no whitespace.'
      if [[ $1 == --api-url ]]; then api_url=$2; else web_url=$2; fi
      shift 2 ;;
    # Passed by the old Omarchy plugin's updater; installing always replaces the app.
    --update) shift ;;
    --version)
      (($# >= 2)) && [[ $2 =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail 'Use --version vX.Y.Z.'
      version=$2
      shift 2 ;;
    --help|-h)
      printf 'Usage: bash install.sh [--api-url https://HOST] [--web-url https://HOST] [--version vX.Y.Z]\nInstalls or replaces ~/.local/bin/peep. Existing config is preserved. Set the access key in the app.\n'
      exit 0 ;;
    *) fail "Unknown option: $1 (use --help)" ;;
  esac
done
[[ $(uname -s) == Linux && $(uname -m) == x86_64 ]] || fail 'This installer is for Linux x86_64 only.'
for cmd in curl jq sha256sum mktemp mkdir mv rm chmod; do
  command -v "$cmd" >/dev/null || fail "Missing dependency: $cmd."
done
# Tests point this at a fake release server; real installs always use GitHub over HTTPS.
releases=${PEEP_RELEASES_API:-https://api.github.com/repos/EaeDave/peep/releases}
downloads=https://github.com/EaeDave/peep/releases/download/
proto='=https'
if [[ -n ${PEEP_RELEASES_API:-} ]]; then downloads=${releases%/}/download/ proto='=http,https'; fi
fetch() { curl --fail --silent --show-error --location --proto "$proto" --proto-redir "$proto" "$@"; }
# The key that signs releases (also in apps/native/src/update.rs).
pubkey=RWTF6U2hBsVrOitUi7wiWUFw8xWBiM+z0B5Gsbspwvq4/6I2p0CpqhLZ

bin_dir=$HOME/.local/bin
data=${XDG_DATA_HOME:-$HOME/.local/share}
config_root=${XDG_CONFIG_HOME:-$HOME/.config}
config=$config_root/peep/config.json
[[ ! -L $config && ! -L $config_root/peep ]] || fail 'Peep config is a symlink; manage it manually before installing.'
umask 022
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
# Resolve the assets via the API: GitHub's latest/download redirect can cache
# the previous release even after a new one is published.
release=latest
[[ -z $version ]] || release=tags/$version
if fetch "$releases/$release" > "$tmp/release.json" 2>/dev/null; then
  tag=$(jq -er '.tag_name' "$tmp/release.json")
elif [[ -z ${PEEP_RELEASES_API:-} ]]; then
  # The API allows 60 anonymous requests an hour per IP (shared behind a NAT): past that, the
  # latest tag comes from the release page's redirect and the assets from their versioned URLs.
  echo 'peep: GitHub API unavailable (rate limit?); resolving the release from its page.' >&2
  rm -f "$tmp/release.json"
  tag=$version
  if [[ -z $tag ]]; then
    tag=$(fetch --output /dev/null --write-out '%{url_effective}' https://github.com/EaeDave/peep/releases/latest)
    tag=${tag##*/}
  fi
else
  fail 'Could not read the release.'
fi
[[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail 'Release has an unexpected tag.'
download() {
  local url
  if [[ ! -f $tmp/release.json ]]; then
    fetch "$downloads$tag/$1" --output "$tmp/$1"
    return
  fi
  url=$(jq -er --arg name "$1" '[.assets[] | select(.name == $name)] | if length == 1 then .[0].browser_download_url else error("Missing or ambiguous asset \($name)") end' "$tmp/release.json")
  [[ $url == "$downloads$tag/$1" ]] || fail "Release returned an unexpected URL for $1."
  fetch "$url" --output "$tmp/$1"
}
for asset in peep-linux-x86_64 peep-linux-x86_64.minisig peep.desktop peep.png SHA256SUMS; do
  download "$asset"
done
(cd "$tmp" && grep -E '  (peep-linux-x86_64|peep\.desktop|peep\.png)$' SHA256SUMS | sha256sum --check --strict --quiet) \
  || fail 'Checksum mismatch; nothing was installed.'
[[ $(grep -cE '  (peep-linux-x86_64|peep\.desktop|peep\.png)$' "$tmp/SHA256SUMS") == 3 ]] || fail 'SHA256SUMS is incomplete; nothing was installed.'
# `minisign -v` and not `command -v`: a version-manager shim with no version set is on the PATH but
# does not run, and would read as a bad signature.
if minisign -v >/dev/null 2>&1; then
  minisign -V -q -P "$pubkey" -m "$tmp/peep-linux-x86_64" -x "$tmp/peep-linux-x86_64.minisig" \
    || fail 'Invalid signature; nothing was installed.'
else
  # SHA256SUMS comes from the same release: it proves integrity, not who built it.
  echo 'peep: minisign not found; signature NOT verified (the app checks it on every update).' >&2
fi

mkdir -p "$bin_dir" "$data/applications" "$data/icons/hicolor/256x256/apps"
chmod 755 "$tmp/peep-linux-x86_64"
# Rename over the old binary: a running Peep keeps its copy and the new one opens next time.
mv -f "$tmp/peep-linux-x86_64" "$bin_dir/.peep.new"
mv -f "$bin_dir/.peep.new" "$bin_dir/peep"
# Exec with the absolute path: ~/.local/bin is often not on the launcher's PATH. %u takes peep:// links.
exec_path=$bin_dir/peep
[[ $exec_path =~ ^[A-Za-z0-9/._+-]+$ ]] || exec_path="\"$exec_path\""
while IFS= read -r line || [[ -n $line ]]; do
  if [[ $line == Exec=* ]]; then line="Exec=$exec_path %u"; fi
  printf '%s\n' "$line"
done < "$tmp/peep.desktop" > "$tmp/peep.desktop.new"
mv -f "$tmp/peep.desktop.new" "$data/applications/peep.desktop"
mv -f "$tmp/peep.png" "$data/icons/hicolor/256x256/apps/peep.png"
# Private-room links (peep://) open the app; it also registers itself on startup.
if command -v xdg-mime >/dev/null; then
  xdg-mime default peep.desktop x-scheme-handler/peep >/dev/null 2>&1 || true
fi

# The old Omarchy bar plugin is replaced by the app; only its own directory goes.
plugin=$config_root/omarchy/plugins/peep
if [[ -L $plugin || -d $plugin ]]; then
  if command -v omarchy >/dev/null; then omarchy plugin disable peep >/dev/null 2>&1 || true; fi
  if [[ -L $plugin ]]; then rm -f -- "$plugin"; else rm -rf -- "$plugin"; fi
  printf 'Removed the old Omarchy bar plugin (%s).\n' "$plugin"
fi

if [[ ! -e $config && -n $api_url ]]; then
  mkdir -p "$config_root/peep"
  # noclobber also preserves a config created while the download was running.
  (umask 077; set -o noclobber; jq -n --arg api "$api_url" --arg web "$web_url" \
    '{apiUrl: $api, webUrl: $web, inviteSecret: ""}' > "$config")
fi

printf 'Peep %s installed to %s. Open it from the app launcher, or run: peep\n' "$tag" "$bin_dir/peep"
[[ :$PATH: == *":$bin_dir:"* ]] || printf 'Note: %s is not in your PATH; run %s directly.\n' "$bin_dir" "$bin_dir/peep"
