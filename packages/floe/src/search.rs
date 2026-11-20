//! `SearchUtxos` pagination, returning Floe's own `Utxo`s.

use floe_client::Backend;
use floe_dto_http::query::{ChainPoint, SearchUtxosRequest, Utxo};

/// The live (unspent) set at `pay_hash`, optionally narrowed by `stake_hash`.
pub async fn search_live(
    client: &mut impl Backend,
    pay_hash: [u8; 28],
    stake_hash: Option<[u8; 28]>,
) -> floe_client::Result<Vec<Utxo>> {
    Ok(search(client, pay_hash, stake_hash, None).await?.0)
}

/// Live and spent (`spent_by` set) utxos since genesis, plus the ledger tip.
pub async fn search_history(
    client: &mut impl Backend,
    pay_hash: [u8; 28],
    stake_hash: Option<[u8; 28]>,
) -> floe_client::Result<(Vec<Utxo>, ChainPoint)> {
    search(client, pay_hash, stake_hash, Some(0)).await
}

async fn search(
    client: &mut impl Backend,
    pay_hash: [u8; 28],
    stake_hash: Option<[u8; 28]>,
    since_slot: Option<u64>,
) -> floe_client::Result<(Vec<Utxo>, ChainPoint)> {
    let mut items = Vec::new();
    let mut start_token = None;
    let ledger_tip = loop {
        let resp = client
            .search_utxos(SearchUtxosRequest {
                pay_hash: Some(pay_hash),
                stake_hash,
                since_slot,
                start_token,
                ..Default::default()
            })
            .await?;
        items.extend(resp.items);
        start_token = resp.next_token;
        if start_token.is_none() {
            break resp.ledger_tip;
        }
    };
    Ok((items, ledger_tip))
}
