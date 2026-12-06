#!/usr/bin/env bash
# The canary stack without nix: `stack/bin/run.sh [process-compose args]`.
#
# Runs stack/process-compose.yaml (generated from nix/canary-stack.nix by the nix-sync
# hook) after the same prelude as `nix run .#canary-stack`. The subbit binaries come from
# the repo's cargo builds: $STACK_BIN if set, else target/release, else target/debug. Every
# other tool comes from PATH. See "Without nix" in stack/README.md.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)

# The builds go first on PATH, absolute, so every process finds them.
if [ -n "${STACK_BIN:-}" ]; then
  STACK_BIN=$(realpath "$STACK_BIN")
else
  for dir in "$root/target/release" "$root/target/debug"; do
    if [ -x "$dir/subbit-gate" ]; then
      STACK_BIN=$dir
      break
    fi
  done
fi
if [ -n "${STACK_BIN:-}" ]; then
  export PATH=$STACK_BIN:$PATH
fi

# Everything the stack runs, checked before anything starts.
missing=()
for cmd in subbit-index subbit-gate subbit-gate-setup subbit-claim canary process-compose victoria-metrics darkhttpd jq curl sha256sum; do
  command -v "$cmd" > /dev/null || missing+=("$cmd")
done
if [ ${#missing[@]} -gt 0 ]; then
  cat >&2 <<EOF
run.sh: not found: ${missing[*]}
  subbit binaries: cargo build --release -p subbit-index -p subbit-gate -p subbit-claim -p subbit-canary
    (found in target/release or target/debug, or set STACK_BIN=<dir>)
  the rest: see "Without nix" in stack/README.md
EOF
  exit 1
fi
echo "run.sh: subbit binaries from $(dirname "$(command -v subbit-gate)")" >&2

# shellcheck source=stack/bin/prehook.sh
source "$root/stack/bin/prehook.sh"

# canary-stats' page loads uPlot from vendor/; nix fetches it at build time
# (nix/canary-stats.nix), so fetch the same pinned files here once.
vendor=stack/canary-stats/vendor
uplot() {
  if [ ! -e "$vendor/$1" ]; then
    mkdir -p "$vendor"
    curl -sfL "https://cdn.jsdelivr.net/npm/uplot@1.6.32/dist/$1" -o "$vendor/$1.part"
    echo "$2  $vendor/$1.part" | sha256sum -c --quiet
    mv "$vendor/$1.part" "$vendor/$1"
  fi
}
uplot uPlot.iife.min.js 19c8d4c6ad88929a79f4ae49d6f7161566dfd0ba3d15cc495e974f787eb78f1f
uplot uPlot.min.css df630c6a8d6f8eeaff264b50f73ce5b114f646ffd9a0bb74f049b0a00135fa04

exec process-compose -f stack/process-compose.yaml "$@"
