#!/usr/bin/env bash
# Tops claim's own wallet up to the fuel it keeps (`subbit-claim fuel`) from canary's
# wallet, so claim always has collateral. Run by the stack, from the repo root, with both
# claim's and canary's env.
set -euo pipefail

need=$(examples/stack/bin/layered.sh claim subbit-claim fuel)
examples/stack/bin/layered.sh canary canary fund \
  --address "$(jq -er .address <<< "$need")" \
  --utxos "$(jq -er .utxos <<< "$need")" \
  --lovelace "$(jq -er .lovelace <<< "$need")"
