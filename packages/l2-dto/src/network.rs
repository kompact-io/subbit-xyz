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
