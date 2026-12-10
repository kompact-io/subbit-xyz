use cardano_sdk::{NetworkId, ProtocolParameters, PublicNetwork};
#[cfg(feature = "serde")]
use serde::Deserialize;

/// Not a network [`NetworkParameters::for_network`] has a snapshot for.
#[derive(Debug, Clone, thiserror::Error)]
#[error("unknown network {network:?}: {reason}")]
pub struct UnknownNetwork {
    pub network: String,
    pub reason: String,
}

/// Preprod slot 86400, 2022-06-21T00:00:00Z.
const PREPROD_SHELLEY_START: u64 = 1_655_769_600_000;

/// FIXME: cache and pull from file.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct NetworkParameters {
    pub network_id: NetworkId,
    pub protocol_parameters: ProtocolParameters,
    /// How far past the tip a validity bound may reach: the stability window, `3k/f`
    /// slots. A node refuses a tx whose upper bound is beyond it.
    pub forecast_horizon: subbit_core::Duration,
}

/// `3k/f` slots of `slot_length_ms`.
fn stability_window(
    k: u64,
    active_slot_coeff_inverse: u64,
    slot_length_ms: u64,
) -> subbit_core::Duration {
    subbit_core::Duration::from_millis(3 * k * active_slot_coeff_inverse * slot_length_ms)
}

impl NetworkParameters {
    /// Hardcoded per-network snapshot (`cardano_sdk::PublicNetwork`'s `From` impls);
    /// offline by design.
    pub fn for_network(network: &str) -> Result<Self, UnknownNetwork> {
        let network = PublicNetwork::try_from(network).map_err(|e| UnknownNetwork {
            network: network.to_owned(),
            reason: format!("{e:#}"),
        })?;
        Ok(Self::for_public(network))
    }

    pub fn for_public(network: PublicNetwork) -> Self {
        let mut protocol_parameters = ProtocolParameters::from(network);
        if network == PublicNetwork::Preprod {
            // FIXME: drop once the SDK's preprod anchor is fixed. Konduit `7c4fc97` made
            // `start_time` the time *of* `first_shelley_slot` but kept a wrong preprod value
            // (2020-07-28) instead of Byron start + 86400 slots × 20s.
            protocol_parameters = protocol_parameters.with_start_time(PREPROD_SHELLEY_START.into());
        }
        Self {
            network_id: NetworkId::from(network),
            protocol_parameters,
            // Every public network: k = 2160, f = 1/20, 1s slots.
            forecast_horizon: stability_window(2160, 20, 1_000),
        }
    }

    /// Read transaction-builder parameters from the local devnet's seed profile.
    ///
    /// The local devnet always uses Shelley network ID 0. Profile metadata and
    /// ledger fields the SDK doesn't consume are ignored.
    #[cfg(feature = "serde")]
    pub fn from_devnet_file(path: impl AsRef<std::path::Path>) -> serde_json::Result<Self> {
        #[derive(Deserialize)]
        struct Profile {
            global_parameters: GlobalParameters,
            era: Era,
            protocol_parameters: LedgerParameters,
        }
        #[derive(Deserialize)]
        struct GlobalParameters {
            system_start: u64,
            consensus_security_param: u64,
            active_slot_coeff_inverse: u64,
        }
        #[derive(Deserialize)]
        struct Era {
            slot_length_ms: u64,
        }
        #[derive(Deserialize)]
        struct LedgerParameters {
            min_fee_a: u64,
            min_fee_b: u64,
            prices: Prices,
            collateral_percentage: u16,
            cost_models: CostModels,
            min_fee_ref_script_lovelace_per_byte: Ratio,
            ref_script_cost_stride: u64,
            ref_script_cost_multiplier: Ratio,
        }
        #[derive(Deserialize)]
        struct Prices {
            mem_price: Ratio,
            step_price: Ratio,
        }
        #[derive(Deserialize)]
        struct Ratio {
            numerator: u64,
            denominator: std::num::NonZeroU64,
        }
        #[derive(Deserialize)]
        struct CostModels {
            plutus_v3: Vec<i64>,
        }

        let file = std::fs::File::open(path).map_err(serde_json::Error::io)?;
        let profile: Profile = serde_json::from_reader(file)?;
        let ledger = profile.protocol_parameters;
        let prices = ledger.prices;
        let reference_script_fee = ledger.min_fee_ref_script_lovelace_per_byte;
        let reference_script_multiplier = ledger.ref_script_cost_multiplier;
        let parameters = ProtocolParameters::default()
            .with_fee_per_byte(ledger.min_fee_a)
            .with_fee_constant(ledger.min_fee_b)
            .with_collateral_coefficient(f64::from(ledger.collateral_percentage) / 100.0)
            .with_execution_price_mem(
                prices.mem_price.numerator as f64 / prices.mem_price.denominator.get() as f64,
            )
            .with_execution_price_cpu(
                prices.step_price.numerator as f64 / prices.step_price.denominator.get() as f64,
            )
            .with_plutus_v3_cost_model(ledger.cost_models.plutus_v3)
            .with_referenced_scripts_base_fee_per_byte(
                reference_script_fee.numerator / reference_script_fee.denominator,
            )
            .with_referenced_scripts_fee_step_size(ledger.ref_script_cost_stride)
            .with_referenced_scripts_fee_multiplier(num::rational::Ratio::new(
                reference_script_multiplier.numerator,
                reference_script_multiplier.denominator.get(),
            ))
            .with_start_time(profile.global_parameters.system_start.into())
            .with_first_shelley_slot(0.into())
            .with_slot_length_ms(profile.era.slot_length_ms.into());
        Ok(Self {
            network_id: NetworkId::TESTNET,
            protocol_parameters: parameters,
            forecast_horizon: stability_window(
                profile.global_parameters.consensus_security_param,
                profile.global_parameters.active_slot_coeff_inverse,
                profile.era.slot_length_ms,
            ),
        })
    }
}

#[cfg(test)]
mod public_tests {
    use super::NetworkParameters;
    use cardano_sdk::PosixMilliseconds;

    /// Each public network's first Shelley slot at its genesis time. Preprod's Byron
    /// era ran 20s slots: a 1s grid from the wrong anchor is what put a Close ~690 days out.
    #[test]
    fn public_networks_anchor_shelley_at_genesis_time() {
        for (network, slot, posix_ms) in [
            ("mainnet", 4_492_800, 1_596_059_091_000),
            ("preprod", 86_400, 1_655_769_600_000),
            ("preview", 0, 1_666_656_000_000),
        ] {
            let params = NetworkParameters::for_network(network)
                .unwrap()
                .protocol_parameters;
            let at = params.posix_to_slot(PosixMilliseconds::new(posix_ms));
            assert_eq!(u64::from(at), slot, "{network}");
        }
    }

    /// Preprod's tip during the run that found this, 2026-12-09T15:59:05Z.
    #[test]
    fn public_horizon_is_36_hours() {
        let horizon = NetworkParameters::for_network("preprod")
            .unwrap()
            .forecast_horizon;
        assert_eq!(horizon, subbit_core::Duration::from_secs(129_600));
    }

    #[test]
    fn preprod_slot_matches_a_live_tip() {
        let params = NetworkParameters::for_network("preprod")
            .unwrap()
            .protocol_parameters;
        let at = params.posix_to_slot(PosixMilliseconds::new(1_796_831_945_000));
        assert_eq!(u64::from(at), 141_148_745);
    }
}

#[cfg(all(test, feature = "serde"))]
mod tests {
    use super::NetworkParameters;

    #[test]
    fn devnet_loader_uses_clock_and_cost_model_without_gating_on_protocol_version() {
        let path =
            std::env::temp_dir().join(format!("subbit-devnet-profile-{}.json", std::process::id()));
        std::fs::write(
            &path,
            r#"{
                "global_parameters": {
                    "system_start": 1796752227043,
                    "consensus_security_param": 10,
                    "active_slot_coeff_inverse": 2
                },
                "era": {"slot_length_ms": 100},
                "protocol_parameters": {
                    "protocol_version": "12.0",
                    "min_fee_a": 0,
                    "min_fee_b": 155381,
                    "prices": {
                        "mem_price": {"numerator": 577, "denominator": 10000},
                        "step_price": {"numerator": 721, "denominator": 10000000}
                    },
                    "collateral_percentage": 150,
                    "cost_models": {"plutus_v3": [1, 2, 3]},
                    "min_fee_ref_script_lovelace_per_byte": {"numerator": 15, "denominator": 1},
                    "ref_script_cost_stride": 25600,
                    "ref_script_cost_multiplier": {"numerator": 12, "denominator": 10}
                }
            }"#,
        )
        .unwrap();
        let result = NetworkParameters::from_devnet_file(&path);
        let _ = std::fs::remove_file(path);
        let loaded = result.unwrap();
        assert_eq!(
            loaded
                .protocol_parameters
                .posix_to_slot(cardano_sdk::PosixMilliseconds::new(1796752227143)),
            1.into()
        );
        assert_eq!(loaded.network_id, cardano_sdk::NetworkId::TESTNET);
        assert_eq!(
            loaded.protocol_parameters.plutus_v3_cost_model(),
            &[1, 2, 3]
        );
        // 3k/f = 60 slots of 100 ms.
        assert_eq!(
            loaded.forecast_horizon,
            subbit_core::Duration::from_millis(6_000)
        );
    }
}
