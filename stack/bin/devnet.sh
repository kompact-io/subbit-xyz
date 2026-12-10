#!/usr/bin/env bash
# The local devnet, for the stack's `devnet` fragment (nix/stack.nix). A fresh chain every
# launch, in the run's dir: Amaru's forging window makes an old chain unusable.
#
#   devnet.sh seed                                  chain, ledger, Floe seed, run layer
#   devnet.sh amaru <peer> <submit>                 the one forging node
#   devnet.sh amaru-ready <peer> <submit>           forging past the seed tip, submit API up
#   devnet.sh floe <peer> <submit> <grpc> <http> <metrics>
#   devnet.sh floe-ready <metrics>                  following the volatile tip
#   devnet.sh ref <floe-http>                       publish the validator reference script;
#                                                   the gate advertises it (run layer)
#
# amaru, floe and subbit-devnet-seed come from PATH (stack/bin/run.sh puts stack/.state/bin
# on it). Genesis funds the `claim`, `consumer` and `canary` wallets, fresh keys each
# launch; `seed` writes claim's and canary's into the run layer, with the `profile.json`.
set -euo pipefail
umask 077

cd "$(dirname "${BASH_SOURCE[0]}")/../.."
run=stack/.state/runs/current
state=$run/devnet
network=testnet_42

die() {
  echo "devnet.sh: $*" >&2
  exit 1
}

tip() { amaru peer probe "$1" --network "$network" --tip --timeout 2s --json; }

cmd=${1:-}
shift || true
case $cmd in
  seed)
    [ ! -e "$state" ] || die "$state exists: each launch seeds a new chain"
    mkdir -p "$state/pool"
    pool=$state/pool
    amaru pool create --network "$network" --cold-signing-key "$pool/cold.skey" \
      --cold-verification-key "$pool/cold.vkey" --counter "$pool/opcert.counter" \
      --stake-signing-key "$pool/stake.skey" --stake-verification-key "$pool/stake.vkey" > /dev/null
    amaru pool kes create --signing-key "$pool/kes.skey" --verification-key "$pool/kes.vkey" > /dev/null
    amaru pool vrf create --signing-key "$pool/vrf.skey" --verification-key "$pool/vrf.vkey" > /dev/null
    amaru pool cert create --cert "$pool/opcert.cert" --cold-signing-key "$pool/cold.skey" \
      --counter "$pool/opcert.counter" --kes-period 0 --kes-verification-key "$pool/kes.vkey" > /dev/null
    subbit-devnet-seed "$state"
    for f in amaru-chain/CURRENT amaru-ledger/live/CURRENT profile.json era-history.json \
      floe-seed/tables/tvar wallets/{claim,consumer,canary}.skey; do
      [ -e "$state/$f" ] || die "subbit-devnet-seed wrote no $f"
    done
    # Floe takes its seed as `<slot>.<hash>.tar.zst`, the anchor it starts from.
    anchor=$(jq -er '.anchor | "\(.slot).\(.hash)"' "$state/profile.json")
    tar --zstd -cf "$state/$anchor.tar.zst" -C "$state" floe-seed/tables/tvar
    # Keys are hex in a file; the seed's are raw.
    for wallet in claim consumer canary; do
      od -An -v -tx1 "$state/wallets/$wallet.skey" | tr -d ' \n' > "$state/$wallet.key"
      echo >> "$state/$wallet.key"
    done
    # The run layer (stack/bin/prehook.sh): each service's wallet and this chain's profile.
    profile=$(realpath "$state/profile.json")
    cat > "$run/canary.toml" << EOF
# Written by stack/bin/devnet.sh seed: this launch's chain.
devnet_profile = "$profile"
wallet_skey_file = "devnet/canary.key"
EOF
    cat > "$run/claim.toml" << EOF
# Written by stack/bin/devnet.sh seed: this launch's chain.
devnet_profile = "$profile"
wallet_key_file = "devnet/claim.key"
EOF
    ;;
  ref)
    # The validator's reference script, from claim's wallet (claim's default host).
    floe=$1
    export SUBBIT_CONSOLE_PATH=$state/ref-console.json NO_PROXY=127.0.0.1 no_proxy=127.0.0.1
    subbit-console config devnet "$floe" "" "$state/profile.json" > /dev/null
    subbit-console wallet import < "$state/claim.key"
    tx=$(subbit-console --json reference upload | jq -er .tx)
    # The gate's terms advertise it (the run layer), so consumers build against it too. The
    # script is the upload's only output, #0.
    cat > "$run/gate.toml" << EOF
# Written by stack/bin/devnet.sh ref: this launch's reference script.
[terms.reference_script]
tx_hash = "$tx"
index = 0
EOF
    echo "devnet.sh: reference script at $tx#0"
    ;;
  amaru)
    peer=$1 submit=$2
    params=$(jq -er --arg network "$network" '
      select(.network == $network) | .global_parameters
      | [.consensus_security_param, .active_slot_coeff_inverse, .epoch_length_scale_factor,
         .system_start, .max_lovelace_supply, .slots_per_kes_period, .max_kes_evolution]
      | map(numbers) | select(length == 7) | @tsv
    ' "$state/profile.json") || die "bad profile: $state/profile.json"
    IFS=$'\t' read -r k f_inv scale system_start max_supply kes_period max_kes <<< "$params"
    unset AMARU_PEERS_SNAPSHOT AMARU_LOG_OTLP
    pool=$state/pool
    exec amaru node run --network "$network" --era-history "$state/era-history.json" \
      --db-chain "$state/amaru-chain" --db-ledger "$state/amaru-ledger" --tui=false \
      --consensus-security-param "$k" --active-slot-coeff-inverse "$f_inv" \
      --epoch-length-scale-factor "$scale" --system-start "$system_start" \
      --max-lovelace-supply "$max_supply" --slots-per-kes-period "$kes_period" \
      --max-kes-evolution "$max_kes" \
      --peer --peers-max-upstream 0 --peers-sharing=false \
      --peers-listen-on "$peer" --submit-api-listen-on "$submit" \
      --operator-cert "$pool/opcert.cert" --operator-kes "$pool/kes.skey" \
      --operator-vrf "$pool/vrf.skey"
    ;;
  amaru-ready)
    peer=$1 submit=$2
    anchor_slot=$(jq -er '.anchor.slot | numbers' "$state/profile.json")
    tip "$peer" | jq -e --argjson anchor_slot "$anchor_slot" '.tip.slot > $anchor_slot' > /dev/null
    # GET only checks the listener: the submit route takes POST.
    status=$(curl --noproxy '*' -sS --max-time 2 -o /dev/null -w '%{http_code}' "http://$submit/api/submit/tx")
    [ "$status" = 405 ]
    ;;
  floe)
    peer=$1 submit=$2 grpc=$3 http=$4 metrics=$5
    anchor=$(jq -er '.anchor | "\(.slot).\(.hash)"' "$state/profile.json")
    export NO_PROXY=127.0.0.1 no_proxy=127.0.0.1
    exec floe run --magic 42 --db "$state/floe.sqlite" --seed "$state/$anchor.tar.zst" \
      --peer "$peer" --amaru-submit-api "$submit" \
      --grpc "$grpc" --http "$http" --http-json --http-cbor --metrics "$metrics"
    ;;
  floe-ready)
    metrics=$1
    curl -fsS --noproxy '*' -H 'Accept: application/json' "http://$metrics/health" |
      jq -e '.run.phase == "volatile" and (.run.peer_tip_block_no - .run.block_no) <= 2' > /dev/null
    ;;
  *) die "usage: see the header" ;;
esac
