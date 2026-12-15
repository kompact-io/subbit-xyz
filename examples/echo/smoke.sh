#!/usr/bin/env bash
# The Echo app's automatic smoke (docs/design/stack.md "Echo"), over existing clients: the
# console CLI opens a channel from the consumer wallet and gives its stamp setup,
# echo-client sends one paid /echo/flat, and claim's /landed shows the Sub. The stack stays
# up. It spends from the same consumer wallet as the browser flow: don't run both at once.
#
#   examples/echo/smoke.sh <floe-http> <index> <echo-proxy> <claim-telemetry>
set -euo pipefail
umask 077

cd "$(dirname "${BASH_SOURCE[0]}")/../.."
floe=$1 index=$2 proxy=$3 claim=$4
run=examples/stack/.state/runs/current
state=$run/devnet
export NO_PROXY=127.0.0.1 no_proxy=127.0.0.1

note() { echo "echo-smoke: $*"; }
die() {
  echo "echo-smoke: $*" >&2
  exit 1
}
http() { curl --noproxy '*' -fsS --max-time 5 "$@"; }
# wait_for <what> <seconds> <cmd...>
wait_for() {
  local what=$1 deadline=$((SECONDS + $2))
  shift 2
  until "$@" 2> /dev/null; do
    ((SECONDS < deadline)) || die "timed out waiting for $what"
    sleep 1
  done
}

# Each run is its own store and scratch: setup material never leaves it.
work=$(mktemp -d "$run/echo-smoke.XXXXXX")
trap 'rm -rf "$work"' EXIT
export SUBBIT_CONSOLE_PATH=$work/console.json
c() { subbit-console --json "$@"; }

c config devnet "$floe" "$index" "$state/profile.json" > /dev/null
c wallet import < "$state/consumer.key" 2> /dev/null
c keyring generate smoke --iou > /dev/null 2>&1
c providers add echo "$proxy" > /dev/null

body='{"smoke":"paid Echo on devnet"}'
status=$(curl --noproxy '*' -sS -o /dev/null -w '%{http_code}' --data-binary "$body" "$proxy/echo/flat")
[ "$status" = 402 ] || die "unpaid /echo/flat returned $status, not 402"
note "unpaid /echo/flat: 402"

opened=$(c queue open --provider echo --iou smoke "20 ₳")
keytag=$(jq -er .keytag <<< "$opened")
tx=$(c submit | jq -er .tx)
note "Open landed: $tx"

# The gate reads channels from the index, so a channel the index serves as final is one the
# gate is about to back, within one of its index polls.
final() {
  c channels | jq -e --arg k "$keytag" \
    'any(.groups[].rows[]; .keytag == $k and (.state | startswith("Opened")) and .finality == "final")' > /dev/null
}
wait_for "the Open to be final in the index" 120 final
sleep 3
note "channel final: $keytag"

# A stamp setup is `subbit-stamp:1:<signing key hex>:<tag hex>`; echo-client takes the two
# halves in its config.
setup=$(c channels stamp-setup "$keytag" | jq -er --arg k "$keytag" '.[$k]')
IFS=: read -r _ _ signing_key tag_hex <<< "$setup"
unset setup
cat > "$work/client.toml" << EOF
base_url = "$proxy"
dialect = "vanilla"
[subbit]
cache = "$work/stamp-cache.cbor"
auto_write = true
[subbit.stamp]
ttl_relative = 3600000
[subbit.stamp.id]
signing_key = "$signing_key"
tag = "$tag_hex"
[subbit.catalog.resources."/echo/flat"]
cost = { Flat = 1000000 }
description = "Echo smoke"
mime_type = "application/json"
max_timeout_seconds = 60
EOF
unset signing_key

# One attempt: a paid request that reached the gate may have been charged.
since=$(http "$claim/landed" | jq '[.[].height] | max // 0')
paid=$(env -u ECHO_CLIENT_CONFIG echo-client --config "$work/client.toml" send --path /echo/flat --data "$body" 2> "$work/client.err") ||
  die "paid /echo/flat failed: $(grep -v -i 'signing_key' "$work/client.err" | tail -3)"
[ "$paid" = "$body" ] || die "paid /echo/flat echoed something else: $paid"
note "paid /echo/flat echoed the body at 1 ₳"

landed() {
  http "$claim/landed?since_height=$((since + 1))" | jq -e 'length > 0' > /dev/null
}
wait_for "claim's Sub to land" 180 landed
sub=$(http "$claim/landed?since_height=$((since + 1))" | jq -r '.[0] | "\(.id) at height \(.height)"')
note "claim's Sub landed: $sub"
note "ok"
