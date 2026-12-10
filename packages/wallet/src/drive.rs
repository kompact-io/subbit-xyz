//! The io loop around a [`Lifecycle`]; every decision is the `Lifecycle`'s.
//! See docs/design/submit-lifecycle.md.

use std::time::Duration;

use cardano_sdk::{Hash, Transaction, transaction::state::ReadyForSigning};
use floe_client::Backend;
use subbit_tx::Bounds;
use subbit_tx::lifecycle::{Event, Lifecycle, Rejected};
use subbit_tx::queue::BuildError;

use crate::mule::Clock;
use crate::wallet::{Classify, Wallet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Until {
    /// Nothing unresolved and nothing staged buildable; leftovers wait for a new view or work.
    Idle,
    Deadline(Duration),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Note {
    Event(Event),
    ObserveFailed(String),
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Cannot work whatever lands (no change address, reference script, fuel...).
    /// What it picked is staged again.
    #[error("building: {0}")]
    Build(#[from] BuildError),
    #[error("wallet: {0}")]
    Wallet(String),
}

/// `sign` adds witnesses only local keys can give (the wallet's own is added after).
/// An error leaves the lifecycle consistent: what it sent is followed by the next call.
#[allow(clippy::too_many_arguments)]
pub async fn drive<W: Wallet, B: Backend>(
    lifecycle: &mut Lifecycle,
    wallet: &mut W,
    backend: &mut B,
    clock: &Clock,
    until: Until,
    bounds: impl Fn() -> Bounds,
    mut sign: impl FnMut(&mut Transaction<ReadyForSigning>),
    mut note: impl FnMut(Note, &Lifecycle),
) -> Result<(), Error> {
    loop {
        let at = clock.now();
        let fuel = wallet
            .utxos(None)
            .await
            .map_err(|e| Error::Wallet(e.to_string()))?
            .unwrap_or_default();
        let events = lifecycle.set_fuel(fuel);
        emit(&mut note, events, lifecycle);

        let (due, events) = lifecycle.next_due(&bounds, at)?;
        emit(&mut note, events, lifecycle);
        if let Some(id) = due {
            if let Some(tx) = lifecycle.next_unsigned() {
                sign(tx);
                match wallet.sign_tx(tx).await {
                    Ok((vkey, signature)) => {
                        tx.add_witness(vkey, signature);
                        lifecycle.signed();
                    }
                    Err(e) => {
                        lifecycle.unsign();
                        return Err(Error::Wallet(e.to_string()));
                    }
                }
            }
            let answer = submit(wallet, lifecycle, id).await;
            let events = lifecycle.answered(id, answer, at);
            emit(&mut note, events, lifecycle);
        }
        for id in lifecycle.due_rechecks(at) {
            let answer = submit(wallet, lifecycle, id).await;
            let events = lifecycle.answered(id, answer, at);
            emit(&mut note, events, lifecycle);
        }
        if lifecycle.observe_due(at) {
            match floe_client::sight(
                backend,
                lifecycle.watch().iter().map(subbit_floe::to_txo_ref),
            )
            .await
            {
                Ok(sighting) => {
                    let events = lifecycle.observed(&sighting, at);
                    emit(&mut note, events, lifecycle);
                }
                Err(e) => {
                    lifecycle.observe_failed(at);
                    note(Note::ObserveFailed(e.to_string()), lifecycle);
                }
            }
        }

        let now = clock.now();
        let wake = lifecycle.next_wakeup();
        let deadline = match until {
            Until::Idle => {
                // This pass may have staged work again (an oversize, a death, a scrap).
                if lifecycle.is_settled() && !lifecycle.wants_build() {
                    return Ok(());
                }
                None
            }
            Until::Deadline(deadline) => {
                if now >= deadline {
                    return Ok(());
                }
                Some(deadline)
            }
        };
        let wake = match (wake, deadline) {
            (Some(w), Some(d)) => w.min(d),
            (Some(w), None) => w,
            (None, Some(d)) => d,
            (None, None) => now + Duration::from_secs(1),
        };
        clock
            .sleep(wake.saturating_sub(now).max(Duration::from_millis(10)))
            .await;
    }
}

async fn submit<W: Wallet>(
    wallet: &mut W,
    lifecycle: &Lifecycle,
    id: Hash<32>,
) -> Result<(), Rejected> {
    let tx = lifecycle.tx(&id).expect("due, so known").clone();
    wallet.submit(&tx).await.map(|_| ()).map_err(|e| Rejected {
        rejection: e.rejection(),
        message: e.to_string(),
    })
}

fn emit(note: &mut impl FnMut(Note, &Lifecycle), events: Vec<Event>, lifecycle: &Lifecycle) {
    for event in events {
        note(Note::Event(event), lifecycle);
    }
}
