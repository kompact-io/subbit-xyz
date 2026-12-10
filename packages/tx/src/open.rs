use cardano_sdk::{Credential, Output, cbor::ToCbor};

use crate::Channel;

/// A channel created in this batch, with its output's optional stake credential.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Open {
    channel: Channel,
    delegation: Option<Credential>,
}

impl Open {
    pub fn new(channel: Channel, delegation: Option<Credential>) -> Self {
        Self {
            channel,
            delegation,
        }
    }

    pub fn channel(&self) -> &Channel {
        &self.channel
    }

    pub fn delegation(&self) -> Option<&Credential> {
        self.delegation.as_ref()
    }

    /// As `Channel::size_estimate`, but counting `delegation` (base address).
    pub fn size_estimate(&self) -> usize {
        let address = crate::validator::address(
            cardano_sdk::NetworkId::from(cardano_sdk::PublicNetwork::Preprod),
            self.delegation(),
        );
        let output = Output::new(address.into(), self.channel.buffered_value())
            .with_datum(crate::to_plutus_data(self.channel.datum()));
        output.to_cbor().len()
    }
}
