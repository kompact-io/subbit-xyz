//! Logic about observed on-chain channels. `reconcile`, `finality` and
//! `status` each work on one observed txo; `lineage` is the full-history view
//! grouped by Constants/line; `brief` labels a Constants' keys/provider.

pub mod brief;
pub mod finality;
pub mod lineage;
pub mod list;
pub mod meta;
pub mod reconcile;
pub mod status;
pub mod timeline;

pub use brief::{Brief, ProviderMatch};
pub use finality::is_final;
pub use lineage::{ChannelRow, ConstantsLines, LineRow, LineView, LineageView};
pub use list::{ChannelList, ChannelQuery};
pub use reconcile::{Divergence, Match, reconcile};
pub use status::{Status, statuses};
pub use timeline::{ChannelDetail, Entry as TimelineEntry, Step, StepView, Timeline};
