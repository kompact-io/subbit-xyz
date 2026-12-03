#!/usr/bin/env bash
# Write a network's base configs.
#
#   stack/bin/base.sh <dir> [--network <preprod|preview|mainnet>] [--floe <url>]
#                           [--ref-script-host <addr>] [--change-address <addr>] [--force]
#
# Writes stack/<dir>/{index,gate,claim,canary}.toml: what the network and the provider's
# keys fix, with every secret as a file reference into stack/<dir>/secrets/, which
# secrets.sh writes next. terms.provider, the provider key's hash, is left for secrets.sh
# (or filled in now if secrets/provider.key exists). --network defaults to <dir>; --floe is
# required except on preprod; claim's reference-script host and change address default to
# claim's own wallet. Existing files are kept unless --force. Needs git and jq.
set -euo pipefail

usage() {
  cat >&2 <<'EOF'
usage: stack/bin/base.sh <dir> [--network <preprod|preview|mainnet>] [--floe <url>]
                               [--ref-script-host <addr>] [--change-address <addr>] [--force]
EOF
  exit 2
}
[ $# -ge 1 ] || usage
name=$1
shift
network=$name
floe=
ref_script_host=
change_address=
force=
while [ $# -gt 0 ]; do
  case $1 in
    --network) network=${2:?}; shift 2 ;;
    --floe) floe=${2:?}; shift 2 ;;
    --ref-script-host) ref_script_host=${2:?}; shift 2 ;;
    --change-address) change_address=${2:?}; shift 2 ;;
    --force) force=1; shift ;;
    *) usage ;;
  esac
done

case $network in
  preprod) Network=Preprod; default_floe=https://grpc.floe.kompact.io ;;
  preview) Network=Preview; default_floe= ;;
  mainnet) Network=Mainnet; default_floe= ;;
  *) echo "--network must be preprod, preview or mainnet, not $network" >&2; exit 2 ;;
esac
floe=${floe:-$default_floe}
if [ -z "$floe" ]; then
  echo "no Floe endpoint known for $network: pass --floe <url>" >&2
  exit 2
fi

bin=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
cd "$(git rev-parse --show-toplevel)"
dir=stack/$name

validator=$(jq -er '.validators[] | select(.title == "subbit.subbit.spend") | .hash' packages/tx/plutus.json)
if [ -e "$dir/secrets/provider.key" ]; then
  provider_line="provider = \"$("$bin/secrets.sh" --provider-hash "$name")\""
else
  provider_line="# provider: set by stack/bin/secrets.sh, the hash of secrets/provider.key"
fi

claim_addresses=
[ -z "$ref_script_host" ] || claim_addresses+="ref_script_host = \"$ref_script_host\""$'\n'
[ -z "$change_address" ] || claim_addresses+="change_address = \"$change_address\""$'\n'
if [ -z "$claim_addresses" ]; then
  claim_addresses="# ref_script_host, change_address: unset, so claim's own wallet."$'\n'
fi

mkdir -p "$dir"
write() {
  if [ -e "$dir/$1" ] && [ -z "$force" ]; then
    echo "kept   $dir/$1 (--force to overwrite)"
    cat > /dev/null
  else
    cat > "$dir/$1"
    echo "wrote  $dir/$1"
  fi
}

write index.toml <<EOF
# subbit-index, $name base: what the network fixes. A scenario
# (\`stack/scenarios/<name>/index.toml\`) adds polling; the stack's env adds the listeners.

[cardano]
scheme = "grpc"
endpoint = "$floe"
# subbit_tx::VALIDATOR: the \`subbit.subbit.spend\` hash in packages/tx/plutus.json.
validator_hash = "$validator"
# subbit_tx::MIN_ADA_BUFFER.
min_ada_buffer = 2_000_000
EOF

write gate.toml <<EOF
# subbit-gate, $name base: what the network and the provider's keys fix. A scenario
# (\`stack/scenarios/<name>/gate.toml\`) adds the rest of the terms, the catalog and tuning;
# the stack's env adds the listeners, the index URL and the db path.

mac_key_file = "secrets/gate-mac.key"

[terms]
network = "$Network"
# subbit_tx::VALIDATOR: the \`subbit.subbit.spend\` hash in packages/tx/plutus.json.
script = "$validator"
asset = "Lovelace"
# Hash of \`secrets/provider.key\` (claim's \`keyring.keys.provider\`).
$provider_line
EOF

write claim.toml <<EOF
# subbit-claim, $name base: what the network and the provider's keys fix. A scenario
# (\`stack/scenarios/<name>/claim.toml\`) adds polling and claim thresholds; the stack's env
# adds the gate URL and the telemetry listener.

network = "$Network"
# Claim's own wallet: fees and collateral. canary-init keeps it fuelled.
wallet_key_file = "secrets/claim-wallet.key"
# Where the validator's reference script is, and where claimed funds go.
${claim_addresses}
[floe]
endpoint = "$floe"

[keyring.keys]
# The provider key: signs Sub/Settle. Its hash is \`terms.provider\` in gate.toml.
provider_file = "secrets/provider.key"
EOF

write canary.toml <<EOF
# canary, $name base: who canary is. A scenario (\`stack/scenarios/<name>/canary.toml\`)
# says what it does; the stack's env adds the gate URL, the index URL and the metrics
# listener.

# Floe does not say which network it serves; the gate's terms must name the same one.
network = "$Network"
# Floe gRPC, for canary's own L1 work.
floe_endpoint = "$floe"

# Every consumer key (and so every keytag) is derived from this seed. A new one loses track
# of channels opened under the old one: tidy first.
l2_seed_hex_file = "secrets/canary-seed.key"
# The funded wallet that pays for every \`Open\` and tops claim up.
wallet_skey_file = "secrets/canary-wallet.key"
EOF

echo
echo "next: stack/bin/secrets.sh $name"
