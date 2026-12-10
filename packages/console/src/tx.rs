//! Acting on the chain: `submit` drains the queue into transactions; `plain`
//! is everything that is not a channel step (ref-script upload/teardown,
//! payment, sweep). Observing the chain is `channels`.

mod submit;
pub use submit::{submit, sync_and_submit};

pub(crate) mod plain;
pub use plain::{
    send_payment, send_payments, sweep, teardown_reference_script, upload_reference_script,
};
