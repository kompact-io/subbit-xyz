#!/usr/bin/env bash
# At the end of a run, VictoriaMetrics' data into the run's dir, so it can be reloaded on
# its own (`-storageDataPath=<run>/vm`). Run by the stack, from the repo root; STACK_VM is
# VictoriaMetrics' URL.
set -euo pipefail

dest=examples/stack/.state/runs/current/vm
mkdir "$dest"
snapshot=$(curl -sf "$STACK_VM/snapshot/create" | jq -er .snapshot)
cp -rL "examples/stack/.state/vm/snapshots/$snapshot/." "$dest"
curl -sf "$STACK_VM/snapshot/delete?snapshot=$snapshot" > /dev/null
readlink -f "$dest"
