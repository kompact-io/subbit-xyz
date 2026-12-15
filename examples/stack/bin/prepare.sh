#!/usr/bin/env bash
# Explicit setup for the checkout launcher. See examples/stack/README.md.
set -euo pipefail
umask 077

cd "$(dirname "${BASH_SOURCE[0]}")/../../.."
case "${1:-}" in
  canary)
    filter=.canary
    dest=examples/canary/stats/vendor
    mode=644
    ;;
  devnet)
    platform="$(uname -m)-$(uname -s | tr '[:upper:]' '[:lower:]')"
    filter=".devnet[\"$platform\"]"
    dest=examples/stack/.state/bin
    mode=755
    ;;
  *)
    echo "usage: bash examples/stack/bin/prepare.sh {canary|devnet}" >&2
    exit 2
    ;;
esac

if ! pins=$(jq -ce "$filter" examples/stack/assets.json); then
  echo "prepare.sh: no pinned assets for ${platform:-$1}; install the tools on PATH instead" >&2
  exit 1
fi

mkdir -p "$dest"
work=$(mktemp -d "$dest/.prepare.XXXXXXXX")
trap 'rm -f -- "$work/download" "$work/file"; rmdir -- "$work"' EXIT
while IFS=$'\t' read -r name url sha member; do
  if [[ -z "$member" && -f "$dest/$name" ]] &&
    printf '%s  %s\n' "$sha" "$dest/$name" | sha256sum -c --status; then
    continue
  fi
  echo "prepare.sh: fetching $name" >&2
  curl -fsSL "$url" -o "$work/download"
  printf '%s  %s\n' "$sha" "$work/download" | sha256sum -c -
  if [[ -n "$member" ]]; then
    tar -xOzf "$work/download" -- "$member" > "$work/file"
  else
    mv "$work/download" "$work/file"
  fi
  if [[ "$mode" == 755 && -n "${NIX_LD:-}" ]] && command -v patchelf > /dev/null &&
    patchelf --print-interpreter "$work/file" > /dev/null 2>&1; then
    patchelf --set-interpreter "$NIX_LD" "$work/file"
  fi
  chmod "$mode" "$work/file"
  mv "$work/file" "$dest/$name"
done < <(jq -r 'to_entries[] | [.key, .value.url, .value.sha256, (.value.member // "")] | @tsv' <<< "$pins")
