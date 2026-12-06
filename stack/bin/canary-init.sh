#!/usr/bin/env bash
# Tops claim's own wallet up to the fuel it keeps (`subbit-claim fuel`) from canary's
# wallet, so claim always has collateral. Run by the stack, from the repo root, with both
# claim's and canary's env.
set -euo pipefail

configs() {
  echo --config "stack/$STACK_NETWORK/$1.toml" --config "$STACK_SCENARIO_DIR/$1.toml"
}
# shellcheck disable=SC2046 # word splitting of `configs` is the point
need=$(subbit-claim $(configs claim) fuel)
# shellcheck disable=SC2046
canary $(configs canary) fund \
  --address "$(jq -er .address <<< "$need")" \
  --utxos "$(jq -er .utxos <<< "$need")" \
  --lovelace "$(jq -er .lovelace <<< "$need")"
