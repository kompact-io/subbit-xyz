#!/usr/bin/env bash
# pin <group> <cmd...>: run cmd under `taskset -c $STACK_CPUS_<GROUP>` when that is set,
# else as is. Groups: providers (index, gate, claim), canary, observe (VictoriaMetrics,
# canary-stats).
set -euo pipefail

var=STACK_CPUS_${1^^}
shift
if [ -n "${!var:-}" ]; then
  exec taskset -c "${!var}" "$@"
fi
exec "$@"
