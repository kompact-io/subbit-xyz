//! Wire shapes (`subbit_l2_dto::Terms.catalog`, x402's `SubbitExtra`).

use std::collections::BTreeMap;

use minicbor::{Decode, Encode};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

/// Consumers consent to a cost model up front and keep their own accounting
/// to disengage a misbehaving provider. What is refunded, and when: "Failures"
/// in docs/design/gate.md.
#[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum Cost {
    /// Fixed: the quote stands.
    #[n(0)]
    Flat(#[n(0)] u64),
    /// Priced by the request's and the response's lengths.
    #[n(1)]
    Bytes(#[n(0)] Bytes),
    /// A budget: the provider prices the request, for any reason, at most this.
    #[n(2)]
    Custom(#[n(0)] u64),
}

/// `base`, plus each priced direction: `ingress` the request body, `egress`
/// the response body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Bytes {
    #[n(0)]
    pub base: u64,
    #[n(1)]
    pub ingress: Option<PerKib>,
    #[n(2)]
    pub egress: Option<PerKib>,
}

/// `per_kib` per ceil-rounded KiB, bytes capped at `max_bytes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct PerKib {
    #[n(0)]
    pub per_kib: u64,
    #[n(1)]
    pub max_bytes: u64,
}

impl PerKib {
    pub fn cost(&self, bytes: u64) -> u64 {
        self.per_kib * bytes.min(self.max_bytes).div_ceil(1024)
    }
}

impl Bytes {
    /// An unpriced direction's length is ignored.
    pub fn cost(&self, ingress: u64, egress: u64) -> u64 {
        let priced = |rule: Option<PerKib>, bytes| rule.map_or(0, |r| r.cost(bytes));
        self.base + priced(self.ingress, ingress) + priced(self.egress, egress)
    }
}

impl Cost {
    /// The most a request could be charged; billed in full upfront.
    pub fn quote(&self) -> u64 {
        match self {
            Cost::Flat(amount) => *amount,
            Cost::Bytes(rule) => rule.cost(u64::MAX, u64::MAX),
            Cost::Custom(budget) => *budget,
        }
    }

    /// The price depends on what is served, so the provider reports it.
    pub fn reconciles(&self) -> bool {
        match self {
            Cost::Flat(_) => false,
            Cost::Bytes(rule) => rule.ingress.is_some() || rule.egress.is_some(),
            Cost::Custom(_) => true,
        }
    }
}

/// matchit path pattern -> `ResourceInfo`. No default field: blanket coverage
/// is a catch-all entry (`"/{*rest}"`), which specific routes outrank. A
/// catch-all never matches bare `/`; pricing `/` needs a literal `"/"` entry too.
/// Keyed by pattern so layered configs merge route by route.
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Catalog {
    #[n(0)]
    pub resources: BTreeMap<String, ResourceInfo>,
}

#[derive(Debug, Clone, PartialEq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct ResourceInfo {
    #[n(0)]
    pub cost: Cost,
    #[n(1)]
    pub description: String,
    #[n(2)]
    pub mime_type: String,
    #[n(3)]
    pub max_timeout_seconds: u64,
    #[n(4)]
    pub service_name: Option<String>,
    #[n(5)]
    pub tags: Option<Vec<String>>,
    #[n(6)]
    pub icon_url: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(cost: &Cost) -> Cost {
        let bytes = minicbor::to_vec(cost).expect("encode failed");
        minicbor::decode(&bytes).expect("decode failed")
    }

    #[test]
    fn by_request_roundtrips() {
        let cost = Cost::Flat(7);
        assert_eq!(cost, roundtrip(&cost));
    }

    const INGRESS: PerKib = PerKib {
        per_kib: 3,
        max_bytes: 4_096,
    };
    const EGRESS: PerKib = PerKib {
        per_kib: 2,
        max_bytes: 10_240,
    };

    fn bytes(ingress: Option<PerKib>, egress: Option<PerKib>) -> Bytes {
        Bytes {
            base: 5,
            ingress,
            egress,
        }
    }

    #[test]
    fn bytes_roundtrips() {
        for rule in [
            bytes(None, None),
            bytes(Some(INGRESS), None),
            bytes(None, Some(EGRESS)),
            bytes(Some(INGRESS), Some(EGRESS)),
        ] {
            let cost = Cost::Bytes(rule);
            assert_eq!(cost, roundtrip(&cost));
        }
    }

    #[test]
    fn custom_roundtrips() {
        let cost = Cost::Custom(1_000);
        assert_eq!(cost, roundtrip(&cost));
    }

    #[test]
    fn by_request_quote_is_the_flat_amount() {
        assert_eq!(Cost::Flat(10).quote(), 10);
    }

    #[test]
    fn bytes_quote_is_base_plus_each_priced_cap() {
        // ingress cap 3 * 4 = 12, egress cap 2 * 10 = 20.
        assert_eq!(Cost::Bytes(bytes(None, None)).quote(), 5);
        assert_eq!(Cost::Bytes(bytes(Some(INGRESS), None)).quote(), 5 + 12);
        assert_eq!(Cost::Bytes(bytes(None, Some(EGRESS))).quote(), 5 + 20);
        assert_eq!(
            Cost::Bytes(bytes(Some(INGRESS), Some(EGRESS))).quote(),
            5 + 12 + 20
        );
    }

    #[test]
    fn bytes_cost_prices_both_lengths_ceil_rounded_and_capped() {
        let rule = bytes(Some(INGRESS), Some(EGRESS));
        assert_eq!(rule.cost(0, 0), 5);
        assert_eq!(rule.cost(1, 2_048), 5 + 3 + 2 * 2);
        assert_eq!(rule.cost(1_000_000, 1_000_000), 5 + 12 + 20);
    }

    #[test]
    fn bytes_cost_ignores_an_unpriced_direction() {
        assert_eq!(bytes(Some(INGRESS), None).cost(1_024, 1_000_000), 5 + 3);
        assert_eq!(bytes(None, Some(EGRESS)).cost(1_000_000, 1_024), 5 + 2);
    }

    #[test]
    fn custom_quote_is_the_budget() {
        assert_eq!(Cost::Custom(42).quote(), 42);
    }

    #[test]
    fn only_a_price_that_depends_on_what_is_served_reconciles() {
        assert!(!Cost::Flat(10).reconciles());
        assert!(!Cost::Bytes(bytes(None, None)).reconciles());
        assert!(Cost::Bytes(bytes(Some(INGRESS), None)).reconciles());
        assert!(Cost::Bytes(bytes(None, Some(EGRESS))).reconciles());
        assert!(Cost::Custom(42).reconciles());
    }

    fn resource_info() -> ResourceInfo {
        ResourceInfo {
            cost: Cost::Flat(10),
            description: "Access to a metered resource".to_string(),
            mime_type: "application/octet-stream".to_string(),
            max_timeout_seconds: 60,
            service_name: None,
            tags: None,
            icon_url: None,
        }
    }

    #[test]
    fn catalog_roundtrips_with_no_resources() {
        let catalog = Catalog {
            resources: BTreeMap::new(),
        };
        let bytes = minicbor::to_vec(&catalog).expect("encode failed");
        let decoded: Catalog = minicbor::decode(&bytes).expect("decode failed");
        assert_eq!(catalog, decoded);
    }

    #[test]
    fn catalog_roundtrips_with_a_resource() {
        let catalog = Catalog {
            resources: BTreeMap::from([("/special".to_string(), resource_info())]),
        };
        let bytes = minicbor::to_vec(&catalog).expect("encode failed");
        let decoded: Catalog = minicbor::decode(&bytes).expect("decode failed");
        assert_eq!(catalog, decoded);
    }
}
