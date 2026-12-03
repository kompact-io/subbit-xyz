#!/usr/bin/env bash
# Write the secrets a base's configs point at, then say what to do with them.
#
#   stack/bin/secrets.sh <dir>
#   stack/bin/secrets.sh --provider-hash <dir>
#
# Writes each missing key in stack/<dir>/secrets/ as 32 random bytes, hex; keys already
# there are kept. Sets terms.provider in stack/<dir>/gate.toml to the provider key's hash,
# then prints the wallets' addresses, on the network named in stack/<dir>/claim.toml.
# `--provider-hash` only prints that hash. Needs git, openssl, jq and subbit-console
# (`$SUBBIT_CONSOLE` to use another path).
set -euo pipefail

usage() {
  echo "usage: stack/bin/secrets.sh [--provider-hash] <dir>   e.g. stack/bin/secrets.sh preprod" >&2
  exit 2
}
only_hash=
if [ "${1:-}" = --provider-hash ]; then
  only_hash=1
  shift
fi
[ $# -eq 1 ] || usage
name=$1

cd "$(git rev-parse --show-toplevel)"

# subbit-console: $SUBBIT_CONSOLE, else the repo's cargo build, else PATH.
console_bin=${SUBBIT_CONSOLE:-}
if [ -z "$console_bin" ]; then
  for c in target/release/subbit-console target/debug/subbit-console; do
    if [ -x "$c" ]; then
      console_bin=$PWD/$c
      break
    fi
  done
fi
console_bin=${console_bin:-subbit-console}
if ! command -v "$console_bin" > /dev/null; then
  echo "no subbit-console: build it (cargo build --release -p subbit-console), or set SUBBIT_CONSOLE" >&2
  exit 1
fi
base=stack/$name
dir=$base/secrets

# Throwaway subbit-console stores: one per key, as a store holds one wallet.
store=$(mktemp -d)
trap 'rm -rf "$store"' EXIT
console() {
  SUBBIT_CONSOLE_PATH="$store/$1.json" "$console_bin" "${@:2}"
}
provider_hash() {
  console provider keyring add provider --provider --consumer < "$dir/provider.key" > /dev/null
  console provider --json --full consumers list | jq -er '.[] | select(.label == "provider") | .vkh'
}

if [ -n "$only_hash" ]; then
  provider_hash
  exit
fi

mkdir -p "$dir"
chmod 700 "$dir"
(
  umask 077
  for k in gate-mac provider claim-wallet canary-seed canary-wallet; do
    if [ -e "$dir/$k.key" ]; then
      echo "kept   $dir/$k.key"
    else
      openssl rand -hex 32 > "$dir/$k.key"
      echo "wrote  $dir/$k.key"
    fi
  done
)

vkh=$(provider_hash)
gate=$base/gate.toml
if [ -e "$gate" ] && grep -qE '^(provider = |# provider: set by)' "$gate"; then
  awk -v line="provider = \"$vkh\"" \
    '/^(provider = |# provider: set by)/ && !done { print line; done = 1; next } { print }' \
    "$gate" > "$gate.tmp"
  mv "$gate.tmp" "$gate"
  echo "set    terms.provider in $gate"
else
  echo "set terms.provider in $gate to $vkh" >&2
fi

# Addresses are per network: the one the base's claim.toml names.
network=$(sed -n 's/^network = "\(.*\)"/\1/p' "$base/claim.toml" 2> /dev/null | tr '[:upper:]' '[:lower:]')
network=${network:-$name}
address() {
  console "$1" config floe https://unused "$network" > /dev/null
  console "$1" wallet import < "$dir/$1.key" > /dev/null 2>&1
  console "$1" --json wallet address | jq -er .address
}

cat <<EOF

canary wallet ($network), fund it: it pays for every Open and fuels claim:
  $(address canary-wallet)
claim wallet ($network), funded by canary-init on every launch:
  $(address claim-wallet)
EOF
