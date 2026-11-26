//! `SearchUtxos` pagination, returning Floe's own `Utxo`s.

use floe_client::{Backend, search_utxos};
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

/// Why `search_since` failed.
#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    /// The `since` point is within Floe's retained history but no longer on
    /// chain: retry from an earlier point, no older than `oldest_retained`.
    #[error("since point rolled back")]
    RolledBack { oldest_retained: ChainPoint },
    /// The `since` point predates Floe's retained history: resync from
    /// scratch. `oldest_retained` is Floe's cutoff, absent when Floe could
    /// only say the point is unknown (it had no slot to judge by).
    #[error("since point too old or unknown")]
    TooOld { oldest_retained: Option<ChainPoint> },
    #[error(transparent)]
    Other(floe_client::Error),
}

/// Utxos touched since `since` (live and spent), plus the new ledger tip.
pub async fn search_since(
    client: &mut impl Backend,
    pay_hash: [u8; 28],
    since: ChainPoint,
) -> Result<(Vec<Utxo>, ChainPoint), SearchError> {
    let since_hash: [u8; 32] =
        since.hash.as_slice().try_into().map_err(|_| {
            SearchError::Other(floe_client::Error::msg("since hash must be 32 bytes"))
        })?;
    search_inner(client, pay_hash, None, Some(since.slot), Some(since_hash))
        .await
        .map_err(|e| match e {
            floe_client::Error::Op(search_utxos::Error::RolledBack {
                oldest_retained, ..
            }) => SearchError::RolledBack { oldest_retained },
            floe_client::Error::Op(search_utxos::Error::TooOld {
                oldest_retained, ..
            }) => SearchError::TooOld {
                oldest_retained: Some(oldest_retained),
            },
            floe_client::Error::Op(search_utxos::Error::Unknown { .. }) => SearchError::TooOld {
                oldest_retained: None,
            },
            other => SearchError::Other(without_op(other)),
        })
}

/// A search error as the untyped `floe_client::Error`. Every `Op` is about
/// `since`, so a search without one never gets one; should a server send
/// one anyway it is kept as text, not dropped.
fn without_op(e: floe_client::Error<search_utxos::Error>) -> floe_client::Error {
    match e {
        floe_client::Error::Op(op) => {
            floe_client::Error::msg(format!("unexpected search error: {op}"))
        }
        other => other.map_op(|_| unreachable!("Op matched above")),
    }
}

async fn search(
    client: &mut impl Backend,
    pay_hash: [u8; 28],
    stake_hash: Option<[u8; 28]>,
    since_slot: Option<u64>,
) -> floe_client::Result<(Vec<Utxo>, ChainPoint)> {
    search_inner(client, pay_hash, stake_hash, since_slot, None)
        .await
        .map_err(without_op)
}

/// Rows asked for per `SearchUtxos` page. Floe's default is 100 and its
/// default ceiling (`--max-page-size`) is 1000; a request above the ceiling
/// is clamped, not rejected. Pages are fetched one after another, so on a
/// full history the page count is the cost: ~70k rows took ~150s at 100.
const PAGE_SIZE: i32 = 1000;

async fn search_inner(
    client: &mut impl Backend,
    pay_hash: [u8; 28],
    stake_hash: Option<[u8; 28]>,
    since_slot: Option<u64>,
    since_hash: Option<[u8; 32]>,
) -> floe_client::Result<(Vec<Utxo>, ChainPoint), search_utxos::Error> {
    let mut items = Vec::new();
    let mut start_token = None;
    let ledger_tip = loop {
        let resp = client
            .search_utxos(SearchUtxosRequest {
                pay_hash: Some(pay_hash),
                stake_hash,
                since_slot,
                since_hash,
                start_token,
                max_items: Some(PAGE_SIZE),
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
