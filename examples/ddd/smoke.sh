#!/usr/bin/env bash
# The DDD app's automatic smoke: the console CLI opens a channel from the consumer
# wallet, the stamp pays for one blob PUT, and claim's /landed shows the Sub. The stack stays
# up. It spends from the same consumer wallet as the browser flow: don't run both at once.
#
#   examples/ddd/smoke.sh <floe-http> <index> <ddd-proxy> <claim-telemetry>
set -euo pipefail
umask 077

cd "$(dirname "${BASH_SOURCE[0]}")/../.."
floe=$1 index=$2 proxy=$3 claim=$4
run=examples/stack/.state/runs/current
state=$run/devnet
export NO_PROXY=127.0.0.1 no_proxy=127.0.0.1

note() { echo "ddd-smoke: $*"; }
die() {
  echo "ddd-smoke: $*" >&2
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
work=$(mktemp -d "$run/ddd-smoke.XXXXXX")
trap 'rm -rf "$work"' EXIT
export SUBBIT_CONSOLE_PATH=$work/console.json
c() { subbit-console --json "$@"; }

c config devnet "$floe" "$index" "$state/profile.json" > /dev/null
c wallet import < "$state/consumer.key" 2> /dev/null
c keyring generate smoke --iou > /dev/null 2>&1
c providers add ddd "$proxy" > /dev/null

status=$(curl --noproxy '*' -sS --max-time 5 -o /dev/null -w '%{http_code}' \
  -X PUT "$proxy/ddd/v1/b/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA")
[ "$status" = 402 ] || die "unpaid blob PUT returned $status, not 402"
note "unpaid blob PUT: 402"

opened=$(c queue open --provider ddd --iou smoke "20 ₳")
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

# One attempt: a paid request that reached the gate may have been charged.
since=$(http "$claim/landed" | jq '[.[].height] | max // 0')
c channels stamp-setup "$keytag" | jq -er --arg k "$keytag" '.[$k]' |
  node examples/ddd/stack/smoke.mjs "$proxy"

landed() {
  http "$claim/landed?since_height=$((since + 1))" | jq -e 'length > 0' > /dev/null
}
wait_for "claim's Sub to land" 180 landed
sub=$(http "$claim/landed?since_height=$((since + 1))" | jq -r '.[0] | "\(.id) at height \(.height)"')
note "claim's Sub landed: $sub"
note "ok"
