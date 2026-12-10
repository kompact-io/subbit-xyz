#!/usr/bin/env bash
# `subbit-gate-setup check` of the providers' configs as they load them: the first layer in
# $STACK_LAYERS (the base) under the rest.
set -euo pipefail

IFS=: read -ra layers <<< "$STACK_LAYERS"
overlays=()
for layer in "${layers[@]:1}"; do
  overlays+=(--overlay "$layer")
done
exec subbit-gate-setup check "${layers[0]}" "${overlays[@]}"
