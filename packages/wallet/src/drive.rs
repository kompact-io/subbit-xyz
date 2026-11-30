//! The one loop around a [`Lifecycle`]: hand it the wallet's utxos, submit what it says is
//! due (next in line, signed once; rechecks of what is in the mempool), show it what Floe
//! sees, and sleep until it next wants something. Every decision is the `Lifecycle`'s; this
//! only does the io. See `docs/design/submit-lifecycle.md`.

use std::time::Duration;

use cardano_sdk::{Hash, Transaction, transaction::state::ReadyForSigning};
use floe_client::Backend;
use subbit_tx::Bounds;
use subbit_tx::lifecycle::{Event, Lifecycle, Rejected};
use subbit_tx::queue::BuildError;

use crate::mule::Clock;
use crate::wallet::{Classify, Wallet};

/// When [`drive`] returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Until {
    /// Nothing sent is unresolved and nothing staged can be built: everything that could go
    /// out is final, dead or refused. What is left staged waits for a new view or new work.
    Idle,
    /// The clock reads this (a long-lived caller drives between its own ticks).
    Deadline(Duration),
}

/// What happened, for the caller to log or count.
#[derive(Debug, Clone, PartialEq)]
pub enum Note {
    Event(Event),
    /// Floe could not be asked; asked again later.
    ObserveFailed(String),
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A build that cannot work whatever lands (no change address, no reference script, no
    /// fuel at all...). What it picked is staged again.
    #[error("building: {0}")]
    Build(#[from] BuildError),
    #[error("wallet: {0}")]
    Wallet(String),
}

/// Drives `lifecycle` until `until`. `bounds` gives the validity window for a new build;
/// `sign` adds the witnesses only local keys can give (the wallet's own is added after).
/// An error leaves the lifecycle consistent: whatever it had sent is still followed by the
/// next call.
#[allow(clippy::too_many_arguments)]
pub async fn drive<W: Wallet, B: Backend>(
    lifecycle: &mut Lifecycle,
    wallet: &mut W,
    backend: &mut B,
    clock: &Clock,
    until: Until,
    bounds: impl Fn() -> Bounds,
    mut sign: impl FnMut(&mut Transaction<ReadyForSigning>),
    mut note: impl FnMut(Note),
) -> Result<(), Error> {
    loop {
        let at = clock.now();
        let fuel = wallet
            .utxos(None)
            .await
            .map_err(|e| Error::Wallet(e.to_string()))?
            .unwrap_or_default();
        emit(&mut note, lifecycle.set_fuel(fuel));

        let (due, events) = lifecycle.next_due(&bounds, at)?;
        emit(&mut note, events);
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
            emit(&mut note, lifecycle.answered(id, answer, at));
        }
        for id in lifecycle.due_rechecks(at) {
            let answer = submit(wallet, lifecycle, id).await;
            emit(&mut note, lifecycle.answered(id, answer, at));
        }
        if lifecycle.observe_due(at) {
            match subbit_floe::sight(backend, &lifecycle.watch()).await {
                Ok(sighting) => emit(&mut note, lifecycle.observed(&sighting, at)),
                Err(e) => {
                    lifecycle.observe_failed(at);
                    note(Note::ObserveFailed(e.to_string()));
                }
            }
        }

        let now = clock.now();
        let wake = lifecycle.next_wakeup();
        let deadline = match until {
            Until::Idle => {
                // Settled, and the last build found nothing with nothing changed since (this
                // pass may have staged work again: an oversize, a death, a scrap).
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

fn emit(note: &mut impl FnMut(Note), events: Vec<Event>) {
    for event in events {
        note(Note::Event(event));
    }
}
