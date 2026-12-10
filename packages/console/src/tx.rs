//! Acting on the chain: `submit` drains the queue into transactions; `plain`
//! is everything that is not a channel step (ref-script upload/teardown,
//! payment, sweep). Observing the chain is `channels`.

mod history;
pub(crate) use history::steps_of;
pub use history::{HISTORY_CAP, Outcome, TxRecord, TxStep};

mod submit;
pub use submit::{SubmitProgress, submit, sync_and_submit};

mod view;
pub(crate) use view::Rows;
pub use view::{ChannelTxs, QueueSection, TxRow, TxStepRow, TxView};

pub(crate) mod plain;
pub use plain::{
    send_payment, send_payments, sweep, teardown_reference_script, upload_reference_script,
};
