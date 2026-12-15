#!/usr/bin/env bash
# The Echo app's console: subbit-app's dev build, with a dev-store.json beside it for
# Settings → Data → Load test store (docs/design/stack.md "Echo"). Devnet only: the store
# holds this launch's consumer key in the clear.
#
#   echo-console.sh <port> <floe-http> <index> <echo-proxy>
#
# The app is `$STACK_APP_DEV` (nix: subbit-app-dev), else packages/app/dist, which must be
# an e2e build (`npm run build:e2e`): a production build never looks for a dev store.
set -euo pipefail
umask 077

cd "$(dirname "${BASH_SOURCE[0]}")/../../.."
port=$1 floe=$2 index=$3 proxy=$4
run=examples/stack/.state/runs/current
state=$run/devnet
app=${STACK_APP_DEV:-packages/app/dist}

die() {
  echo "echo-console.sh: $*" >&2
  exit 1
}

grep -qs dev-store.json "$app"/assets/*.js ||
  die "$app is not an e2e build of packages/app: (cd packages/app && npm run wasm && npm run build:e2e)"
[ -e "$state/consumer.key" ] || die "no $state/consumer.key: the console needs the devnet base"

www=$run/echo-console
rm -rf "$www"
mkdir -p "$www"
cp -r "$app"/. "$www"/
chmod -R u+w "$www"

# The store, by the console CLI (one logic engine): devnet config, the consumer key as the
# embedded wallet, an IOU key, and the Echo provider with its terms.
export SUBBIT_CONSOLE_PATH=$www/dev-store.json NO_PROXY=127.0.0.1 no_proxy=127.0.0.1
subbit-console config devnet "$floe" "$index" "$state/profile.json" > /dev/null
subbit-console wallet import < "$state/consumer.key"
subbit-console keyring generate echo --iou > /dev/null 2>&1
subbit-console providers add echo "$proxy" > /dev/null
echo "echo-console.sh: http://127.0.0.1:$port/ (Settings → Data → Load test store)" >&2

exec darkhttpd "$www" --addr 127.0.0.1 --port "$port" --no-listing
