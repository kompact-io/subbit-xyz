//! Diagnostic: prints each consumer's current channel `amount` (on-chain escrowed
//! balance) and `Stage`, straight from Floe. Used to check whether a chain step
//! that timed out client-side (e.g. an `Add`) actually landed on-chain anyway.
//! Testing aid only -- not part of the canary binary.
//!
//! `cargo run -p subbit-canary --example channel_amounts -- <n_consumers>`

use anyhow::Context;
use floe_client::grpc::Client;
use subbit_console::SigningKeyHex;

fn derive_seed(base: &[u8; 32], label: &str) -> [u8; 32] {
    *blake3::hash(&[base.as_slice(), label.as_bytes()].concat()).as_bytes()
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let n: usize = args
        .next()
        .unwrap_or_else(|| "4".to_string())
        .parse()
        .context("expected a consumer count")?;

    let l2_seed_hex = std::env::var("L2_SEED_HEX").context("L2_SEED_HEX must be set")?;
    let l2_seed: [u8; 32] = hex::decode(l2_seed_hex.trim())?
        .try_into()
        .map_err(|_| anyhow::anyhow!("L2_SEED_HEX must decode to 32 bytes"))?;

    let endpoint = std::env::var("FLOE_ENDPOINT")
        .unwrap_or_else(|_| "https://grpc.floe.kompact.io".to_string());
    let mut client = Client::connect(&endpoint).await?;

    let utxos = subbit_claim::floe::search_all(&mut client).await?;
    println!("{} channel utxo(s) at the validator address", utxos.len());

    for i in 0..n {
        let seed = derive_seed(&l2_seed, &format!("consumer-{i}"));
        let hash28 = SigningKeyHex::from(seed).consumer_hash();
        let found = utxos.iter().find_map(|u| {
            let ch = subbit_claim::floe::channel_from_utxo(u).ok()?;
            (*ch.constants().consumer() == hash28).then_some(ch)
        });
        match found {
            Some(ch) => println!(
                "[{i}] amount={} stage={:?}",
                ch.variables().amount(),
                ch.variables().stage()
            ),
            None => println!("[{i}] not found (already tidied away, or not yet opened)"),
        }
    }
    Ok(())
}
