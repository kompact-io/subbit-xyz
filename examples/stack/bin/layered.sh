#!/usr/bin/env bash
# layered <service> <cmd> [args...]: cmd with `--config <layer>/<service>.toml` for every
# layer in $STACK_LAYERS (examples/stack/bin/run.sh), in order, then args. A layer without the
# file is an empty layer.
set -euo pipefail

service=$1
cmd=$2
shift 2
configs=()
IFS=: read -ra layers <<< "$STACK_LAYERS"
for layer in "${layers[@]}"; do
  configs+=(--config "$layer/$service.toml")
done
exec "$cmd" "${configs[@]}" "$@"
