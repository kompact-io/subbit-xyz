use cardano_sdk::{Network, NetworkId, ProtocolParameters};

/// FIXME: cache and pull from file.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct NetworkParameters {
    pub network_id: NetworkId,
    pub protocol_parameters: ProtocolParameters,
}

impl NetworkParameters {
    /// Hardcoded per-network snapshot (`cardano_sdk::Network`'s `From` impls);
    /// offline by design.
    pub fn for_network(network: &str) -> anyhow::Result<Self> {
        let network = Network::try_from(network)?;
        Ok(Self {
            network_id: NetworkId::from(network),
            protocol_parameters: ProtocolParameters::from(network),
        })
    }
}
