#!/usr/bin/env bash
# Build and run the local Echo stack without Nix.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

for cmd in cargo wasm-pack process-compose node npm; do
  if ! command -v "$cmd" > /dev/null; then
    echo "echo-stack: $cmd not found; see examples/echo/README.md" >&2
    exit 1
  fi
done

source examples/echo/stack-env.sh

export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-target}
bash examples/echo/www/build.sh
npm --prefix packages/app ci
npm --prefix packages/app run wasm
npm --prefix packages/app run build
cargo build --locked -p subbit-index -p subbit-gate -p subbit-claim \
  -p subbit-examples-echo-server -p subbit-examples-echo-proxy -p subbit-examples-echo-client
export PATH="$(cd "$CARGO_TARGET_DIR/debug" && pwd):$PATH"

process-compose --no-server --ordered-shutdown --disable-dotenv \
  -f examples/echo/process-compose.yaml up "$@"
