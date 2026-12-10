use minicbor::{Decode, Encode};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum Network {
    #[n(0)]
    Mainnet,
    #[n(1)]
    Preprod,
    #[n(2)]
    Preview,
    /// Local private devnet using Cardano network magic 42. Not a public network.
    #[n(3)]
    #[cfg_attr(feature = "serde", serde(rename = "devnet"))]
    Devnet,
}

impl Network {
    /// CIP-34 `cip34:{NetworkId}-{NetworkMagic}`. x402's Cardano `exact` spec accepts it
    /// only as an input alias for `to_caip2`.
    pub fn to_cip34(&self) -> String {
        match self {
            Network::Mainnet => "cip34:1-764824073",
            Network::Preprod => "cip34:0-1",
            Network::Preview => "cip34:0-2",
            Network::Devnet => "cip34:0-42",
        }
        .to_string()
    }

    /// CAIP-2 id. `cardano` has no CASA namespace; these readable ids are the canonical
    /// form x402's Cardano `exact` spec advertises.
    pub fn to_caip2(&self) -> String {
        match self {
            Network::Mainnet => "cardano:mainnet",
            Network::Preprod => "cardano:preprod",
            Network::Preview => "cardano:preview",
            Network::Devnet => "cardano:devnet-42",
        }
        .to_string()
    }
}

/// Not a recognised CAIP-2 or CIP-34 identifier for a [`Network`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unrecognised network identifier {0:?}")]
pub struct UnknownNetwork(pub String);

impl Network {
    const ALL: [Network; 4] = [
        Network::Mainnet,
        Network::Preprod,
        Network::Preview,
        Network::Devnet,
    ];
}

/// Accepts either the CAIP-2 (`to_caip2`) or CIP-34 (`to_cip34`) form.
impl std::str::FromStr for Network {
    type Err = UnknownNetwork;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Network::ALL
            .into_iter()
            .find(|n| s == n.to_caip2() || s == n.to_cip34())
            .ok_or_else(|| UnknownNetwork(s.to_string()))
    }
}

impl std::fmt::Display for Network {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Network::Mainnet => "mainnet",
            Network::Preprod => "preprod",
            Network::Preview => "preview",
            Network::Devnet => "devnet",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_both_forms_for_every_network() {
        for n in Network::ALL {
            assert_eq!(n.to_caip2().parse::<Network>(), Ok(n));
            assert_eq!(n.to_cip34().parse::<Network>(), Ok(n));
        }
    }

    #[test]
    fn rejects_garbage() {
        for s in ["", "cip34:0-3", "cardano:foo", "preprod"] {
            assert!(s.parse::<Network>().is_err(), "{s}");
        }
    }
}
