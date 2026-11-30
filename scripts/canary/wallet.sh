#!/usr/bin/env bash
# usage: wallet.sh <toml> <main|claim>  -- prints address/total only (no secrets)
T=$1; W=$2
get() { sed -nE "s/^$1[[:space:]]*=[[:space:]]*\"([^\"]*)\".*/\1/p" "$T" | head -1; }
export L2_SEED_HEX="$(get l2_seed_hex)" WALLET_SKEY="$(get wallet_skey)"
cd "$(dirname "$0")/../.."
cargo run -q --release -p subbit-canary --example wallet_utxos -- "$W" 2>&1 | grep -E '^(main|claim) wallet:|^utxos:' | sed -E 's/(wallet: ).*/\1<addr>/'
