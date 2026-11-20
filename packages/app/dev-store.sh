#!/usr/bin/env bash
# Writes packages/app/dev-store.json (gitignored): a store with a couple of keys and a
# provider already in it, for the page's "Load test store" button. DEV ONLY --
# the file holds signing keys in the clear and is served as-is.
#   usage: dev-store.sh [floe-url] [network]
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
out=packages/app/dev-store.json
rm -f "$out"
export SUBBIT_CONSOLE_PATH="$out"
c() { cargo run -q -p subbit-console -- "$@"; }

c config floe "${1:-https://floe.kompact.io}" "${2:-preprod}" >/dev/null
c keyring generate alice --consumer --iou >/dev/null 2>&1
c keyring generate bob --consumer --iou >/dev/null 2>&1
c wallet generate >/dev/null 2>&1
c assets add usd 2 --hash 01010101010101010101010101010101010101010101010101010101 --name 5553444d
c providers manual demo https://provider.example 02020202020202020202020202020202020202020202020202020202 >/dev/null
echo "wrote $out" >&2
