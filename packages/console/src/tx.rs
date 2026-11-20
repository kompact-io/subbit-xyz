//! Acting on the chain: `submit` (and its `sync_and_submit` wrapper)
//! drain the queue into transactions; `plain` is everything that is not a
//! channel step -- reference-script upload/teardown, a plain payment, a
//! sweep. Observing the chain (live snapshot and full lineage) is the
//! `channels` module's job instead.
//!
//! The queue itself is `subbit_tx::queue::Queue`, used directly through
//! `Ctx`'s `queue_*` methods; there is no console-level wrapper.

mod submit;
pub use submit::{submit, sync_and_submit};

mod plain;
pub use plain::{
    send_payment, send_payments, sweep, teardown_reference_script, upload_reference_script,
};
