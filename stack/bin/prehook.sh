# shellcheck shell=bash
# Sourced before process-compose starts, by `nix run .#canary-stack` and by stack/bin/run.sh.
#
# STACK_NETWORK (default preprod) is the base: a dir under stack/. STACK_SCENARIO (default
# smoke) is a dir under stack/scenarios/, or a path to one anywhere (it has a `/`; taken
# from where you are). Each launch is a run: its logs go to
# stack/.state/runs/<UTC>-<network>-<scenario>/, which runs/current points at. Every path is
# relative to the repo root, so this cds there.

STACK_SCENARIO=${STACK_SCENARIO:-smoke}
case $STACK_SCENARIO in
  */*) STACK_SCENARIO_DIR=$(realpath "$STACK_SCENARIO") ;;
  *) STACK_SCENARIO_DIR=stack/scenarios/$STACK_SCENARIO ;;
esac
export STACK_SCENARIO_DIR
cd "$(git rev-parse --show-toplevel 2>/dev/null || pwd)" || exit 1
export STACK_NETWORK=${STACK_NETWORK:-preprod}
if [ ! -d "stack/$STACK_NETWORK" ]; then
  echo "no stack/$STACK_NETWORK: STACK_NETWORK names a dir under stack/" >&2
  exit 1
fi
# Canary has nothing to do without it; a missing service file is only an empty layer, so
# this also catches a mistyped scenario.
if [ ! -e "$STACK_SCENARIO_DIR/canary.toml" ]; then
  echo "no $STACK_SCENARIO_DIR/canary.toml: STACK_SCENARIO names a scenario dir" >&2
  exit 1
fi
run=$(date -u +%Y%m%dT%H%M%SZ)-$STACK_NETWORK-$(basename "$STACK_SCENARIO_DIR")
mkdir -p stack/.state/runs/"$run"
ln -sfn "$run" stack/.state/runs/current
# The services' logs are read in the TUI and the run's log files: rendered and coloured,
# not raw JSON (subbit-telemetry's `init_tracing`). `LOG_FORMAT=json` or `NO_COLOR=1` at
# launch opts out.
export LOG_FORMAT=${LOG_FORMAT:-text}
export FORCE_COLOR=${FORCE_COLOR:-1}
