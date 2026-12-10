# shellcheck shell=bash
# Sourced by stack/bin/run.sh before process-compose starts. Every path is relative to the
# repo root, so this cds there.
#
# STACK_NETWORK (default preprod) is the base: stack/<network>/ and
# stack/compose/<network>.yaml. STACK_APPS (default canary) is a comma-separated list of
# apps, each a stack/compose/<app>.yaml. With canary, STACK_SCENARIO (default smoke) is a dir
# under stack/scenarios/, or a path to one anywhere (it has a `/`; taken from where you are).
#
# Exports STACK_LAYERS, the config layers every service loads in order
# (stack/bin/layered.sh): the base, each app's (canary: the scenario; others:
# stack/apps/<app>/), then the run's. And STACK_COMPOSE, the fragments run.sh merges.
#
# Each launch is a run, STACK_RUN: run.sh makes stack/.state/runs/<UTC>-<network>-<apps>/
# for its logs and points runs/current at it.

cd "$(git rev-parse --show-toplevel 2>/dev/null || pwd)" || exit 1

export STACK_NETWORK=${STACK_NETWORK:-preprod}
export STACK_APPS=${STACK_APPS:-canary}
if [ ! -d "stack/$STACK_NETWORK" ] || [ ! -e "stack/compose/$STACK_NETWORK.yaml" ]; then
  echo "no stack/$STACK_NETWORK or stack/compose/$STACK_NETWORK.yaml: STACK_NETWORK names a base" >&2
  exit 1
fi

layers=stack/$STACK_NETWORK
STACK_COMPOSE=stack/compose/$STACK_NETWORK.yaml:stack/compose/provider.yaml
run=$(date -u +%Y%m%dT%H%M%SZ)-$STACK_NETWORK-${STACK_APPS//,/+}
IFS=, read -ra apps <<< "$STACK_APPS"
for app in "${apps[@]}"; do
  if [ ! -e "stack/compose/$app.yaml" ]; then
    echo "no stack/compose/$app.yaml: STACK_APPS names apps" >&2
    exit 1
  fi
  STACK_COMPOSE+=:stack/compose/$app.yaml
  case $app in
    canary)
      STACK_SCENARIO=${STACK_SCENARIO:-smoke}
      case $STACK_SCENARIO in
        */*) scenario=$(realpath "$STACK_SCENARIO") ;;
        *) scenario=stack/scenarios/$STACK_SCENARIO ;;
      esac
      # Canary has nothing to do without it; a missing service file is only an empty
      # layer, so this also catches a mistyped scenario.
      if [ ! -e "$scenario/canary.toml" ]; then
        echo "no $scenario/canary.toml: STACK_SCENARIO names a scenario dir" >&2
        exit 1
      fi
      layers+=:$scenario
      run+=-$(basename "$scenario")
      ;;
    *) layers+=:stack/apps/$app ;;
  esac
done
export STACK_LAYERS=$layers:stack/.state/runs/current
export STACK_COMPOSE
export STACK_RUN=$run
# The services' logs are read in the TUI and the run's log files: rendered and coloured,
# not raw JSON (subbit-telemetry's `init_tracing`). `LOG_FORMAT=json` or `NO_COLOR=1` at
# launch opts out.
export LOG_FORMAT=${LOG_FORMAT:-text}
export FORCE_COLOR=${FORCE_COLOR:-1}
