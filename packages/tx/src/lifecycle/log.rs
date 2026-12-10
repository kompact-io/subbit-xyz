//! [`Event::emit`]: each lifecycle event as one `tx_<kind>` tracing event with flat fields
//! (`tx_id`, `height`, `wait_ms`, `inputs` as `<tx>#<ix>`, ...). The one place lifecycle
//! events are logged; callers add only their own facts (metrics, service-specific events).

use std::collections::BTreeSet;

use cardano_sdk::Input;
use serde_json::Value;
use tracing::{debug, info, warn};

use super::{Event, Scrap};

pub fn input(input: &Input) -> String {
    format!("{}#{}", input.transaction_id(), input.output_index())
}

/// A JSON array of [`input`]s: `subbit_telemetry` inlines it.
pub fn inputs(inputs: &BTreeSet<Input>) -> Value {
    inputs.iter().map(input).collect()
}

impl Scrap {
    pub fn name(&self) -> &'static str {
        match self {
            Scrap::ChannelMoved => "channel_moved",
            Scrap::FuelGone => "fuel_gone",
            Scrap::Fresher => "fresher",
            Scrap::InputsSpent(_) => "inputs_spent",
        }
    }
}

impl Event {
    /// INFO: accepted, scrapped, rebroadcast, final. WARN: refused, oversize, orphaned,
    /// abandoned, rolled back, dead. DEBUG: whatever repeats per retry, poll or block.
    pub fn emit(&self) {
        match self {
            Event::Built { id, size } => debug!(tx_id = %id, size, "tx_built"),
            Event::Scrapped { id, why } => match why {
                Scrap::InputsSpent(spent) => info!(
                    tx_id = %id, why = why.name(), inputs = %inputs(spent), "tx_scrapped"
                ),
                _ => info!(tx_id = %id, why = why.name(), "tx_scrapped"),
            },
            Event::Accepted { id } => info!(tx_id = %id, "tx_accepted"),
            Event::Busy { id, message } => debug!(tx_id = %id, error = %message, "tx_busy"),
            Event::NotYetValid { id, wait } => {
                debug!(tx_id = %id, wait_ms = wait.as_millis() as u64, "tx_not_yet_valid")
            }
            Event::MissingInput { id, message } => {
                debug!(tx_id = %id, error = %message, "tx_missing_input")
            }
            Event::Oversize { id, limit } => warn!(tx_id = %id, limit, "tx_oversize"),
            Event::Refused {
                id,
                message,
                dropped,
            } => warn!(
                tx_id = %id,
                error = %message,
                dropped_wants = dropped.wants().len(),
                dropped_opens = dropped.opens().len(),
                "tx_refused"
            ),
            Event::StillThere { id } => debug!(tx_id = %id, "tx_still_there"),
            Event::Rebroadcast { id } => info!(tx_id = %id, "tx_rebroadcast"),
            Event::Orphaned { id, message } => {
                warn!(tx_id = %id, error = %message, "tx_orphaned")
            }
            Event::Abandoned { id } => warn!(tx_id = %id, "tx_abandoned"),
            Event::InBlock {
                id,
                depth,
                height,
                footprint,
            } => debug!(
                tx_id = %id,
                height,
                depth,
                size = footprint.size,
                steps = footprint.steps,
                mem = footprint.mem,
                fee_lovelace = footprint.fee,
                "tx_in_block"
            ),
            Event::RolledBack { id } => warn!(tx_id = %id, "tx_rolled_back"),
            Event::Final { id, .. } => info!(tx_id = %id, "tx_final"),
            Event::Dead {
                id,
                inputs: spent,
                forgotten,
            } => warn!(
                tx_id = %id,
                inputs = %inputs(spent),
                forgotten_channels = forgotten.channels,
                dropped_wants = forgotten.dropped.len(),
                "tx_dead"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cardano_sdk::Hash;
    use serde_json::json;

    #[test]
    fn inputs_read_as_tx_hash_ix() {
        let id = Hash::<32>::from([0xab; 32]);
        let hex = "ab".repeat(32);
        assert_eq!(
            inputs(&BTreeSet::from([Input::new(id, 1)])),
            json!([format!("{hex}#1")])
        );
    }
}
