#!/usr/bin/env bash
set -euo pipefail
umask 077

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
repo=$(cd -- "$here/../.." && pwd -P)
work="$repo/tmp"
amaru_tag=v10.11.20261210
amaru_archive="amaru-${amaru_tag#v}-linux-x86_64.tar.gz"
amaru_sha=578718bbb7677f2c33c61981c61095b4b6d7f05486a4702541c32bc8787c5c61
seed_tag=v0.1.1
seed_asset=amaru-seed-linux-x86_64
seed_sha=5bddaaf288680dbbeb283149665857348162ad573413266ac0795efc18898590

[[ "$(uname -s)/$(uname -m)" == Linux/x86_64 ]] || {
  echo "prepare.sh: this developer stack pins Linux x86-64 artifacts" >&2
  exit 1
}
assets="$work/devnet-artifacts"
mkdir -p -- "$work/bin" "$assets"

download() {
  local url=$1 sha=$2 dest=$3
  # Refetch when the cache is missing or does not match (e.g. a bumped version under the
  # same asset name), so raising a pin just works.
  if [[ ! -f "$dest" ]] || ! printf '%s  %s\n' "$sha" "$dest" | sha256sum -c --quiet 2>/dev/null; then
    rm -f -- "$dest"
    curl -fsSL "$url" -o "$dest.part"
    mv -- "$dest.part" "$dest"
  fi
  printf '%s  %s\n' "$sha" "$dest" | sha256sum -c -
}

download \
  "https://github.com/pragma-org/amaru/releases/download/$amaru_tag/$amaru_archive" \
  "$amaru_sha" "$assets/$amaru_archive"
bin_path="${amaru_archive%.tar.gz}/bin/amaru"
tar --no-same-owner -xf "$assets/$amaru_archive" -C "$assets" -- "$bin_path"
install -m 755 -- "$assets/$bin_path" "$work/bin/amaru"

download \
  "https://github.com/kompact-io/amaru-seed/releases/download/$seed_tag/$seed_asset" \
  "$seed_sha" "$assets/$seed_asset"
install -m 755 -- "$assets/$seed_asset" "$work/bin/amaru-seed"
# GitHub's Ubuntu binary needs nix-ld's interpreter on NixOS. Elsewhere it runs as shipped.
if [[ -n ${NIX_LD:-} ]] && command -v patchelf > /dev/null; then
  patchelf --set-interpreter "$NIX_LD" "$work/bin/amaru-seed"
fi
"$work/bin/amaru-seed" --version > /dev/null
