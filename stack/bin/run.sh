#!/usr/bin/env bash
# The stack: `stack/bin/run.sh [process-compose args]`, with STACK_NETWORK, STACK_APPS and
# STACK_SCENARIO as stack/bin/prehook.sh reads them. `nix run .#stack` is this with the
# nix-built binaries in STACK_BIN.
#
# Merges stack/compose/<network>.yaml, provider.yaml and each app's (generated from
# nix/stack.nix by the nix-sync hook). The subbit binaries come from $STACK_BIN if set, else
# target/release, else target/debug. Every other tool comes from PATH. See stack/README.md.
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
# The tools not built here (the devnet's amaru, floe and subbit-devnet-seed) are installed
# in stack/.state/bin, after the builds on PATH.
export PATH=$PATH:$root/stack/.state/bin

# shellcheck source=stack/bin/prehook.sh
source "$root/stack/bin/prehook.sh"

# Everything the selected fragments run, checked before anything starts.
need=(process-compose curl jq subbit-index subbit-gate subbit-gate-setup subbit-claim)
crates=(subbit-index subbit-gate subbit-claim)
case $STACK_NETWORK in
  devnet)
    need+=(amaru floe subbit-devnet-seed subbit-console tar zstd od realpath)
    crates+=(subbit-console)
    ;;
esac
IFS=, read -ra apps <<< "$STACK_APPS"
for app in "${apps[@]}"; do
  case $app in
    canary)
      need+=(canary victoria-metrics darkhttpd sha256sum)
      crates+=(subbit-canary)
      ;;
    echo)
      need+=(echo-server echo-proxy echo-client subbit-console darkhttpd mktemp)
      crates+=(subbit-examples-echo-server subbit-examples-echo-proxy subbit-examples-echo-client subbit-console)
      ;;
  esac
done
missing=()
for cmd in "${need[@]}"; do
  command -v "$cmd" > /dev/null || missing+=("$cmd")
done
if [ ${#missing[@]} -gt 0 ]; then
  cat >&2 <<EOF
run.sh: not found: ${missing[*]}
  subbit binaries: cargo build --release${crates[*]/#/ -p }
    (found in target/release or target/debug, or set STACK_BIN=<dir>)
  the rest: see "Without nix" in stack/README.md
EOF
  exit 1
fi
echo "run.sh: subbit binaries from $(dirname "$(command -v subbit-gate)")" >&2

# canary-stats' page loads uPlot from vendor/; nix fetches it at build time
# (nix/canary-stats.nix) and sets STACK_CANARY_STATS, so otherwise fetch the same pinned
# files here once.
if [[ ,$STACK_APPS, == *,canary,* ]] && [ -z "${STACK_CANARY_STATS:-}" ]; then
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
fi

mkdir -p stack/.state/runs/"$STACK_RUN"
ln -sfn "$STACK_RUN" stack/.state/runs/current
files=()
IFS=: read -ra fragments <<< "$STACK_COMPOSE"
for fragment in "${fragments[@]}"; do
  files+=(-f "$fragment")
done
exec process-compose "${files[@]}" "$@"
