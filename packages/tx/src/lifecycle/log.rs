//! [`Event`] as a JSON log value: hashes as hex, inputs as `<tx>#<ix>`. Log as
//! `event = %event.log()`; `subbit_telemetry::init_tracing` inlines it as JSON.

use std::collections::BTreeSet;

use cardano_sdk::Input;
use serde_json::{Value, json};

use super::{Event, Scrap};

pub fn input(input: &Input) -> String {
    format!("{}#{}", input.transaction_id(), input.output_index())
}

pub fn inputs(inputs: &BTreeSet<Input>) -> Value {
    inputs.iter().map(input).collect()
}

impl Scrap {
    pub fn log(&self) -> Value {
        match self {
            Scrap::ChannelMoved => json!("channel_moved"),
            Scrap::FuelGone => json!("fuel_gone"),
            Scrap::Fresher => json!("fresher"),
            Scrap::InputsSpent(spent) => json!({ "inputs_spent": inputs(spent) }),
        }
    }
}

impl Event {
    /// `{"kind": .., "id": .., ..}`.
    pub fn log(&self) -> Value {
        let (kind, id, rest) = match self {
            Event::Built { id, size } => ("built", id, json!({ "size": size })),
            Event::Scrapped { id, why } => ("scrapped", id, json!({ "why": why.log() })),
            Event::Accepted { id } => ("accepted", id, json!({})),
            Event::Busy { id, message } => ("busy", id, json!({ "message": message })),
            Event::NotYetValid { id, wait } => (
                "not_yet_valid",
                id,
                json!({ "wait_ms": wait.as_millis() as u64 }),
            ),
            Event::MissingInput { id, message } => {
                ("missing_input", id, json!({ "message": message }))
            }
            Event::Oversize { id, limit } => ("oversize", id, json!({ "limit": limit })),
            Event::Refused {
                id,
                message,
                dropped,
            } => (
                "refused",
                id,
                json!({
                    "message": message,
                    "dropped_wants": dropped.wants().len(),
                    "dropped_opens": dropped.opens().len(),
                }),
            ),
            Event::StillThere { id } => ("still_there", id, json!({})),
            Event::Rebroadcast { id } => ("rebroadcast", id, json!({})),
            Event::Orphaned { id, message } => ("orphaned", id, json!({ "message": message })),
            Event::Abandoned { id } => ("abandoned", id, json!({})),
            Event::InBlock {
                id,
                depth,
                height,
                footprint,
            } => (
                "in_block",
                id,
                json!({
                    "height": height,
                    "depth": depth,
                    "size": footprint.size,
                    "steps": footprint.steps,
                    "mem": footprint.mem,
                    "fee": footprint.fee,
                }),
            ),
            Event::RolledBack { id } => ("rolled_back", id, json!({})),
            Event::Final { id } => ("final", id, json!({})),
            Event::Dead {
                id,
                inputs: spent,
                forgotten,
            } => (
                "dead",
                id,
                json!({
                    "inputs": inputs(spent),
                    "forgotten_channels": forgotten.channels,
                    "dropped_wants": forgotten.dropped.len(),
                }),
            ),
        };
        let mut out = json!({ "kind": kind, "id": id.to_string() });
        if let (Value::Object(out), Value::Object(rest)) = (&mut out, rest) {
            out.extend(rest);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cardano_sdk::Hash;

    #[test]
    fn hashes_and_inputs_read_as_plain_text() {
        let id = Hash::<32>::from([0xab; 32]);
        let hex = "ab".repeat(32);
        assert_eq!(
            Event::Accepted { id }.log(),
            json!({ "kind": "accepted", "id": hex })
        );
        let text = Event::Scrapped {
            id,
            why: Scrap::InputsSpent(BTreeSet::from([Input::new(id, 1)])),
        }
        .log();
        assert_eq!(
            text,
            json!({
                "kind": "scrapped",
                "id": hex,
                "why": { "inputs_spent": [format!("{hex}#1")] },
            })
        );
    }
}
