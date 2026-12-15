#!/usr/bin/env bash
# The stack: `examples/stack/bin/run.sh [process-compose args]`. See examples/stack/README.md for
# STACK_NETWORK, STACK_APPS and STACK_SCENARIO. Nix supplies binaries via STACK_BIN.
#
# Merges examples/stack/compose/<network>.yaml, provider.yaml and each selected example's
# stack.yaml. The subbit binaries come from $STACK_BIN if set, else
# target/release, else target/debug. Every other tool comes from PATH. See examples/stack/README.md.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)

die() {
  echo "run.sh: $*" >&2
  exit 1
}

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
# The tools not built here (the devnet's amaru, floe and amaru-seed) are installed
# in examples/stack/.state/bin, after the builds on PATH.
export PATH=$PATH:$root/examples/stack/.state/bin

cd "$root"

network=${STACK_NETWORK:-preprod}
app_list=${STACK_APPS:-canary}
base=examples/stack/$network
fragment=examples/stack/compose/$network.yaml
[[ -d "$base" && -f "$fragment" ]] ||
  die "no $base or $fragment: STACK_NETWORK names a base"
files=(-f "$fragment" -f examples/stack/compose/provider.yaml)
layers=$base
runs=examples/stack/.state/runs
run=$(date -u +%Y%m%dT%H%M%SZ)-$network-${app_list//,/+}

# Check the selected fragments' prerequisites before creating a run.
need=(process-compose curl jq subbit-index subbit-gate subbit-gate-setup subbit-claim)
if [[ "$network" == devnet ]]; then
  need+=(amaru floe amaru-seed subbit-console od realpath)
fi

IFS=, read -ra apps <<< "$app_list"
for app in "${apps[@]}"; do
  fragment=examples/$app/stack.yaml
  [[ -f "$fragment" ]] || die "no $fragment: STACK_APPS names apps"
  files+=(-f "$fragment")
  case $app in
    canary)
      scenario=${STACK_SCENARIO:-smoke}
      case $scenario in
        */*) scenario=$(realpath "$scenario") ;;
        *) scenario=examples/canary/scenarios/$scenario ;;
      esac
      [[ -f "$scenario/canary.toml" ]] ||
        die "no $scenario/canary.toml: STACK_SCENARIO names a scenario dir"
      layers+=:$scenario
      run+=-$(basename "$scenario")
      need+=(canary victoria-metrics darkhttpd)
      ;;
    echo)
      need+=(echo-server echo-proxy echo-client subbit-console darkhttpd mktemp)
      layers+=:examples/echo/config
      ;;
    ddd)
      [[ "$network" == devnet ]] || die "ddd requires STACK_NETWORK=devnet"
      need+=(ddd-server node darkhttpd mktemp)
      [[ -n "${STACK_DDD_APP:-}" && -f "$STACK_DDD_APP/index.html" ]] ||
        die "set STACK_DDD_APP to the built DDD app directory or run with the stack-ddd Nix package"
      [[ -n "${STACK_DDD_WASM:-}" && -f "$STACK_DDD_WASM/ddd.js" && -f "$STACK_DDD_WASM/ddd_bg.wasm" ]] ||
        die "set STACK_DDD_WASM to the DDD client's wasm-bindgen web output or run with the stack-ddd Nix package"
      export STACK_STAMP_PKG=${STACK_STAMP_PKG:-examples/echo/www/pkg}
      [[ -f "$STACK_STAMP_PKG/subbit_stamp.js" && -f "$STACK_STAMP_PKG/subbit_stamp_bg.wasm" ]] ||
        die "missing stamp WASM in $STACK_STAMP_PKG; see 'DDD' in examples/stack/README.md"
      layers+=:examples/ddd/stack
      ;;
    *) layers+=:examples/$app/config ;;
  esac
done
missing=()
for cmd in "${need[@]}"; do
  command -v "$cmd" > /dev/null || missing+=("$cmd")
done
[[ ${#missing[@]} -eq 0 ]] || die "not found: ${missing[*]}. See 'Without nix' in examples/stack/README.md."
echo "run.sh: subbit binaries from $(dirname "$(command -v subbit-gate)")" >&2

if [[ ,$app_list, == *,canary,* ]]; then
  vendor=${STACK_CANARY_STATS:-examples/canary/stats}/vendor
  [[ -f "$vendor/uPlot.iife.min.js" && -f "$vendor/uPlot.min.css" ]] ||
    die "missing dashboard assets in $vendor: run bash examples/stack/bin/prepare.sh canary or set STACK_CANARY_STATS"
fi

export STACK_LAYERS=$layers:$runs/current
# Logs are read in the TUI and per-process files. LOG_FORMAT=json or NO_COLOR=1 opts out.
export LOG_FORMAT=${LOG_FORMAT:-text}
export FORCE_COLOR=${FORCE_COLOR:-1}
mkdir -p "$runs/$run"
ln -sfn "$run" "$runs/current"
exec process-compose "${files[@]}" "$@"
