use minicbor::{Decode, Encode};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use subbit_core::{Duration, Hash28};

use crate::{Asset, Catalog, OutputRef};

/// `GET {base_url}{WELL_KNOWN_PATH}` serves JSON `Terms`.
pub const WELL_KNOWN_PATH: &str = "/.well-known/subbit";

/// Provider terms of service.
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Terms {
    #[n(0)]
    pub network: crate::Network,
    /// Validator script hash; the consumer must vet it before engaging.
    #[n(1)]
    pub script: Hash28,
    /// Required asset, as appears in `datum.constants.asset`.
    #[n(2)]
    pub asset: Asset,
    /// Required provider key, as appears in `datum.constants.provider`.
    #[n(3)]
    pub provider: Hash28,
    /// Close period, as appears in `datum.constants.close_period`.
    #[n(4)]
    pub close_period: Duration,
    /// Blocks before the provider treats a UTxO as settled.
    #[n(5)]
    pub confirmation_depth: u32,
    /// Minimum first IOU when opening; still spendable by the consumer. Prevents dust
    /// accounts.
    #[n(6)]
    pub min_iou_amount: u64,
    /// Per script/asset. The consumer consents to it before autonomous engagement.
    #[n(7)]
    pub catalog: Catalog,
    /// Tx-building helper.
    #[n(8)]
    pub reference_script: Option<OutputRef>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terms_roundtrips() {
        let terms = Terms {
            network: crate::Network::Preprod,
            script: Hash28::from([1u8; 28]),
            asset: Asset::Lovelace,
            provider: Hash28::from([2u8; 28]),
            close_period: Duration::from_secs(900),
            confirmation_depth: 3,
            min_iou_amount: 500,
            catalog: Catalog {
                resources: std::collections::BTreeMap::from([(
                    "/{*rest}".to_string(),
                    crate::ResourceInfo {
                        cost: crate::Cost::Flat(1_000),
                        description: "Access to a metered resource".to_string(),
                        mime_type: "application/octet-stream".to_string(),
                        max_timeout_seconds: 60,
                        service_name: None,
                        tags: None,
                        icon_url: None,
                    },
                )]),
            },
            reference_script: Some(OutputRef {
                tx_hash: subbit_core::Hash32::from([3u8; 32]),
                index: 0,
            }),
        };
        let bytes = minicbor::to_vec(&terms).expect("encode failed");
        let decoded: Terms = minicbor::decode(&bytes).expect("decode failed");
        assert_eq!(terms, decoded);
    }
}
