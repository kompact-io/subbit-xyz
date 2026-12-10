#!/usr/bin/env bash
set -euo pipefail
umask 077

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
repo=$(cd -- "$here/../.." && pwd -P)
work="$repo/tmp"
src="$work/amaru-devnet"
tag=v10.11.20261204
rev=d1f97710891548c39023978d2e296403cf446f1e
archive="amaru-${tag#v}-linux-x86_64.tar.gz"
sha=f5e8a4fcd760b8633d66072bf36fdf66094eea35b8c30f3509da1dd40d132847

[[ "$(uname -s)/$(uname -m)" == Linux/x86_64 ]] || {
  echo "prepare.sh: this developer stack pins Linux x86-64 artifacts" >&2
  exit 1
}
assets="$work/devnet-artifacts"
mkdir -p -- "$work/build-tmp" "$work/bin" "$assets"
if [[ ! -f "$assets/$archive" ]]; then
  curl -fsSL "https://github.com/pragma-org/amaru/releases/download/$tag/$archive" -o "$assets/$archive.part"
  mv -- "$assets/$archive.part" "$assets/$archive"
fi
printf '%s  %s\n' "$sha" "$assets/$archive" | sha256sum -c -
bin_path="${archive%.tar.gz}/bin/amaru"
tar --no-same-owner -xf "$assets/$archive" -C "$assets" -- "$bin_path"
install -m 755 -- "$assets/$bin_path" "$work/bin/amaru"

if [[ ! -e "$src" ]]; then
  git clone --depth 1 --branch "$tag" https://github.com/pragma-org/amaru.git "$src"
fi
if [[ $(git -C "$src" rev-parse HEAD) != "$rev" ]] ||
   [[ -n $(git -C "$src" status --porcelain --untracked-files=no) ]]; then
  echo "prepare.sh: expected an unmodified Amaru $tag checkout in $src" >&2
  exit 1
fi
# Build the separate seed tool against Amaru's pinned workspace and lockfile.
example="$src/crates/amaru/examples/subbit-devnet-seed.rs"
mkdir -p -- "$(dirname -- "$example")"
cp -- "$here/seed.rs" "$example"
export TMPDIR="$work/build-tmp"
export CARGO_TARGET_DIR="$src/target"
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0
cd -- "$src"
cargo build --locked --jobs "${CARGO_BUILD_JOBS:-4}" -p amaru --example subbit-devnet-seed
install -m 755 -- "$CARGO_TARGET_DIR/debug/examples/subbit-devnet-seed" "$work/bin/subbit-devnet-seed"
