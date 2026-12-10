// Copyright 2026 PRAGMA
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! Private seed adapted from Amaru's `amaru-node/src/tests/world/minting.rs`.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::Write,
    iter,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    str::FromStr,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use amaru_kernel::{
    Address, Anchor, BlockBodyBuilder, CertificatePointer, Constitution,
    ConstitutionalCommitteeStatus, Credential, Epoch, EraBound, EraHistory, EraName, EraParams,
    EraSummary, GlobalParameters, Hash, Hasher, Header, IsHeader, KesPeriod, MaxString128,
    MemoizedDatum, MemoizedTransactionOutput, Network, Nonce, PREPROD_DEFAULT_PROTOCOL_PARAMETERS,
    PoolParams, Pots, ProposalsRoots, RewardAccount, ShelleyAddress, Slot, TransactionInput,
    TransactionPointer, UnitRationalNumber, Value, VrfCert, cbor, protocol_version,
};
use amaru_ledger::{
    epoch_transition::GovernanceActivity,
    state::volatile::Resettable,
    store::{Columns, Store, TransactionalContext, columns::accounts},
};
use amaru_ouroboros::{
    BaseReadChainStore, ForgingCredentials, HeaderDraft, Nonces, WriteChainStore,
    credentials::{InProcessCredentials, generate_payment_key_pair},
    kes_message,
};
use amaru_stores::rocksdb::{RocksDB, RocksDbConfig, consensus::RocksDBStore};
use anyhow::{Context, ensure};
use serde_json::json;

// Every wallet the stack needs, funded at genesis: (name, outputs, lovelace per output).
// Claim gets several outputs, for fuel and collateral; the reference-script upload spends
// one. Generous: max supply is 45 billion ADA.
const WALLETS: [(&str, u16, u64); 3] = [
    ("claim", 8, 1_000_000_000_000),
    ("consumer", 1, 1_000_000_000_000),
    ("canary", 1, 1_000_000_000_000_000),
];
const POOL_STAKE: u64 = 100_000_000_000;
const MAGIC: u32 = 42;
const SLOT_LENGTH_MS: u64 = 1_000;

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let root = PathBuf::from(
        args.next()
            .context("usage: subbit-devnet-seed RUN_DIRECTORY")?,
    );
    ensure!(
        args.next().is_none(),
        "usage: subbit-devnet-seed RUN_DIRECTORY"
    );
    seed(&root)
}

fn seed(root: &Path) -> anyhow::Result<()> {
    let pool = root.join("pool");
    let chain_dir = root.join("amaru-chain");
    let ledger_dir = root.join("amaru-ledger");
    let wallet_dir = root.join("wallets");
    for path in [
        &chain_dir,
        &ledger_dir,
        &wallet_dir,
        &root.join("era-history.json"),
        &root.join("profile.json"),
    ] {
        ensure!(!path.exists(), "refusing to overwrite {}", path.display());
    }
    let mut globals = GlobalParameters {
        system_start: 0,
        consensus_security_param: 10,
        epoch_length_scale_factor: 10,
        active_slot_coeff_inverse: 2,
        max_lovelace_supply: 45_000_000_000_000_000,
        slots_per_kes_period: 129_600,
        max_kes_evolution: 60,
    };
    let start_slot = 4 * globals.epoch_length();
    let era = EraHistory::new(
        &[EraSummary {
            start: EraBound {
                time: Duration::ZERO,
                slot: Slot::from(0),
                epoch: Epoch::from(0),
            },
            end: None,
            params: EraParams::new(
                globals.epoch_length(),
                Duration::from_millis(SLOT_LENGTH_MS),
                EraName::Conway,
            )
            .context("invalid devnet era parameters")?,
        }],
        globals.stability_window(),
    );
    let mut protocol = PREPROD_DEFAULT_PROTOCOL_PARAMETERS.clone();
    protocol.protocol_version = match std::env::var("SUBBIT_DEVNET_PROTOCOL_VERSION") {
        Ok(version) if version == "12" => protocol_version::PROTOCOL_VERSION_12,
        Ok(version) if version == "11" => protocol_version::DEFAULT,
        Ok(version) => anyhow::bail!(
            "unsupported SUBBIT_DEVNET_PROTOCOL_VERSION {version:?} (expected 11 or 12)"
        ),
        Err(std::env::VarError::NotPresent) => protocol_version::DEFAULT,
        Err(error) => return Err(error.into()),
    };
    let credentials = InProcessCredentials::from_files(
        pool.join("kes.skey"),
        pool.join("vrf.skey"),
        pool.join("opcert.cert"),
        u64::from(globals.max_kes_evolution),
        protocol.protocol_version,
    )?;

    let chain = RocksDBStore::create(RocksDbConfig::new(chain_dir))?;
    let issuer = credentials.issuer_fields();
    let mut previous = None;
    let nonce = Nonce::from([9u8; 32]);
    // Trust only these two synthetic anchor blocks. Subsequent blocks are forged normally.
    for (height, slot) in [start_slot - 2, start_slot - 1].into_iter().enumerate() {
        let slot = Slot::from(slot);
        let (body, _) = BlockBodyBuilder::default().finalize()?;
        let commitment = body.commitment();
        let draft = HeaderDraft {
            block_number: height as u64,
            slot,
            prev_hash: previous,
            vrf_result: VrfCert {
                output: amaru_kernel::Bytes::default(),
                proof: amaru_kernel::cardano::fixed_bytes::FixedBytes::<80>::zeroes(),
            },
            block_body_size: commitment.size,
            block_body_hash: commitment.hash,
            protocol_version: protocol.protocol_version,
        };
        let body_fields = draft.body(&issuer);
        let header = Header::new(
            body_fields.clone(),
            credentials.sign(KesPeriod::from(0), &kes_message(&body_fields))?,
        );
        let hash = header.hash();
        chain.store_block(&hash, &body.try_into_block(&header, &era)?)?;
        if height == 0 {
            chain.store_header(&header)?;
            chain.set_anchor_point(&header.point())?;
        } else {
            let epoch = era.slot_to_epoch(slot, slot)?;
            chain.store_validated_header(
                &header,
                &Nonces {
                    active: nonce,
                    evolving: nonce,
                    candidate: nonce,
                    tail: hash,
                    epoch,
                },
            )?;
        }
        chain.set_block_valid(&hash, true)?;
        chain.roll_forward_chain(&header.point())?;
        previous = Some(hash);
    }
    let anchor = chain.get_best_chain_tip();
    ensure!(
        anchor.slot_or_default() == Slot::from(start_slot - 1),
        "seed chain tip was not stored"
    );
    drop(chain);

    fs::create_dir(&wallet_dir)?;
    let mut outputs = Vec::new();
    let mut wallets = BTreeMap::new();
    let mut tvar = cbor::Encoder::new(Vec::new());
    let output_count: u16 = WALLETS.iter().map(|(_, n, _)| n).sum();
    tvar.array(1)?.map(u64::from(output_count))?;
    let funding_id = Hasher::<256>::hash(anchor.hash().as_ref());
    let mut next_index = 0u16;
    for (name, count, lovelace) in WALLETS {
        let (signing, verification) =
            generate_payment_key_pair().context("generate wallet payment key")?;
        let credential = Credential::KeyHash(Hasher::<224>::hash(verification.as_slice()));
        let address = ShelleyAddress::new(Network::Testnet, credential, None);
        let first = next_index;
        for _ in 0..count {
            let input = TransactionInput {
                transaction_id: funding_id,
                index: next_index,
            };
            next_index += 1;
            let mut key = [0; 34];
            key[..32].copy_from_slice(input.transaction_id.as_ref());
            key[32..].copy_from_slice(&input.index.to_be_bytes());
            tvar.bytes(&key)?
                .bytes(&mempack_coin_output(&address.to_vec(), lovelace))?;
            outputs.push((
                input,
                MemoizedTransactionOutput::new(
                    Address::Shelley(address.clone()),
                    Value::Coin(lovelace),
                    MemoizedDatum::None,
                    None,
                ),
            ));
        }
        let key_file = format!("{name}.skey");
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(wallet_dir.join(&key_file))?
            .write_all(signing.as_bytes())?;
        wallets.insert(
            name,
            json!({
                "address": address.to_bech32(),
                "transaction_id": funding_id.to_string(),
                "index": first,
                "outputs": count,
                "lovelace": lovelace,
                "signing_key_file": format!("wallets/{key_file}"),
            }),
        );
    }

    let genesis_funds: u64 = WALLETS
        .iter()
        .map(|(_, n, lovelace)| u64::from(*n) * lovelace)
        .sum();
    let ledger = RocksDB::empty(&RocksDbConfig::new(ledger_dir))?;
    let transaction = ledger.create_transaction();
    transaction.set_protocol_parameters(&protocol)?;
    transaction.set_constitution(&Constitution {
        anchor: Anchor {
            url: MaxString128::from_str("https://example.invalid/devnet")
                .map_err(anyhow::Error::msg)?,
            content_hash: Hash::new([0; 32]),
        },
        guardrail_script: None,
    })?;
    transaction.set_governance_activity(GovernanceActivity {
        consecutive_dormant_epochs: 0,
    })?;
    transaction.set_proposals_roots(&ProposalsRoots::default())?;
    transaction.update_constitutional_committee(
        &ConstitutionalCommitteeStatus::NoConfidence,
        &BTreeMap::new(),
        &BTreeSet::new(),
    )?;
    let deposit = protocol.stake_pool_deposit;
    transaction.with_pots(|mut row| {
        *row.borrow_mut() = Pots {
            treasury: 0,
            reserves: globals.max_lovelace_supply - POOL_STAKE - deposit - genesis_funds,
            fees: 0,
            donations: 0,
        };
    })?;
    transaction.commit()?;

    let pointer = CertificatePointer {
        transaction: TransactionPointer {
            slot: Slot::from(0),
            transaction_index: 0,
        },
        certificate_index: 0,
    };
    let id = credentials.pool_id();
    let reward = Credential::KeyHash(Hasher::<224>::hash(&fs::read(pool.join("stake.vkey"))?));
    let params = PoolParams {
        id,
        vrf: Hasher::<256>::hash(issuer.vrf_verification_key.as_slice()),
        pledge: 0,
        cost: 0,
        margin: UnitRationalNumber::zero(),
        reward_account: RewardAccount::new(Network::Testnet, reward),
        owners: Default::default(),
        relays: Vec::new(),
        metadata: None,
    };
    let account = accounts::Value::Create {
        pool: Resettable::Set((id, pointer)),
        drep: Resettable::Unchanged,
        deposit: 0,
        rewards: POOL_STAKE,
    };
    let transaction = ledger.create_transaction();
    transaction.save(
        &era,
        &protocol,
        Default::default(),
        None,
        &anchor,
        Some(&id),
        Columns {
            utxo: outputs.into_iter(),
            pools: iter::once((params, pointer, deposit)),
            accounts: iter::once((reward, account)),
            dreps: iter::empty(),
            cc_members: iter::empty(),
            proposals: iter::empty(),
            votes: iter::empty(),
        },
        Columns::empty(),
        iter::empty(),
    )?;
    transaction.commit()?;
    // At epoch 4, epoch 2 is the stake distribution used for leadership.
    for epoch in 0..3 {
        ledger.next_snapshot(Epoch::from(epoch))?;
    }
    drop(ledger);

    globals.system_start = SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_secs()
        .checked_mul(1_000)
        .and_then(|now| now.checked_sub(start_slot * SLOT_LENGTH_MS))
        .context("system clock cannot anchor the devnet seed")?;
    // These genesis outputs are not present in the two synthetic blocks.
    fs::create_dir_all(root.join("floe-seed/tables"))?;
    fs::write(root.join("floe-seed/tables/tvar"), tvar.into_writer())?;
    serde_json::to_writer_pretty(File::create(root.join("era-history.json"))?, &era)?;
    serde_json::to_writer_pretty(
        File::create(root.join("profile.json"))?,
        &json!({
            "devnet_profile_version": 1,
            "network": format!("testnet_{MAGIC}"),
            "global_parameters": globals,
            "era": {
                "name": "Conway",
                "slot_length_ms": SLOT_LENGTH_MS,
                "epoch_length": globals.epoch_length(),
            },
            // Export the exact object installed above, not a network preset. Keep the
            // complete ledger view (including ordered cost models and execution limits)
            // even though cardano-sdk currently consumes only a subset of these fields.
            "protocol_parameters": {
                "protocol_version": protocol.protocol_version.to_string(),
                "max_block_body_size": protocol.max_block_body_size,
                "max_transaction_size": protocol.max_transaction_size,
                "max_block_header_size": protocol.max_block_header_size,
                "max_tx_ex_units": protocol.max_tx_ex_units,
                "max_block_ex_units": protocol.max_block_ex_units,
                "max_value_size": protocol.max_value_size,
                "max_collateral_inputs": protocol.max_collateral_inputs,
                "min_fee_a": protocol.min_fee_a,
                "min_fee_b": protocol.min_fee_b,
                "stake_credential_deposit": protocol.stake_credential_deposit,
                "stake_pool_deposit": protocol.stake_pool_deposit,
                "monetary_expansion_rate": protocol.monetary_expansion_rate,
                "treasury_expansion_rate": protocol.treasury_expansion_rate,
                "min_pool_cost": protocol.min_pool_cost,
                "lovelace_per_utxo_byte": protocol.lovelace_per_utxo_byte,
                "prices": protocol.prices,
                "collateral_percentage": protocol.collateral_percentage,
                "cost_models": protocol.cost_models,
                "min_fee_ref_script_lovelace_per_byte": protocol.min_fee_ref_script_lovelace_per_byte,
                "max_ref_script_size_per_tx": protocol.max_ref_script_size_per_tx,
                "max_ref_script_size_per_block": protocol.max_ref_script_size_per_block,
                "ref_script_cost_stride": protocol.ref_script_cost_stride,
                "ref_script_cost_multiplier": protocol.ref_script_cost_multiplier,
                "stake_pool_max_retirement_epoch": protocol.stake_pool_max_retirement_epoch,
                "optimal_stake_pools_count": protocol.optimal_stake_pools_count,
                "pledge_influence": protocol.pledge_influence,
                "pool_voting_thresholds": protocol.pool_voting_thresholds,
                "drep_voting_thresholds": protocol.drep_voting_thresholds,
                "min_committee_size": protocol.min_committee_size,
                "max_committee_term_length": protocol.max_committee_term_length,
                "gov_action_lifetime": protocol.gov_action_lifetime,
                "gov_action_deposit": protocol.gov_action_deposit,
                "drep_deposit": protocol.drep_deposit,
                "drep_expiry": protocol.drep_expiry,
            },
            "anchor": { "slot": u64::from(anchor.slot_or_default()), "hash": anchor.hash().to_string() },
            "wallets": wallets,
        }),
    )?;
    Ok(())
}

// Floe's Amaru snapshot reader uses this MemPack format for an ADA-only output.
fn mempack_coin_output(address: &[u8], lovelace: u64) -> Vec<u8> {
    fn put_varuint(out: &mut Vec<u8>, n: u64) {
        let mut shift = (63 - n.max(1).leading_zeros()) / 7 * 7;
        while shift > 0 {
            out.push(((n >> shift) as u8 & 0x7f) | 0x80);
            shift -= 7;
        }
        out.push(n as u8 & 0x7f);
    }
    let mut out = vec![0]; // uncompressed address, no datum or reference script
    put_varuint(&mut out, address.len() as u64);
    out.extend_from_slice(address);
    out.push(0); // coin only
    put_varuint(&mut out, lovelace);
    out
}
