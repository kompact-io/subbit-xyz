use crate::{Applied, Backend, Error, Follower, Result};
use std::collections::BTreeSet;
use subbit_index_dto_http::ConstantsExt;

/// What one [`sync`] call did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    /// Union of every `Applied::changed` (and keys dropped by a reset).
    pub changed: BTreeSet<ConstantsExt>,
    /// Any response truncated the view, or a reset happened.
    pub truncated: bool,
    /// A `410 Gone` was met and the follower restarted from origin.
    pub reset: bool,
    /// Number of responses applied.
    pub pages: usize,
}

impl SyncReport {
    fn absorb(&mut self, a: Applied) {
        self.truncated |= a.truncated;
        self.changed.extend(a.changed);
        self.pages += 1;
    }
}

/// Request/apply repeatedly while the response says `more`.
///
/// On `Error::Gone` the follower is reset and the sync continues from
/// origin, once per call; a second `Gone` is returned. Any other error
/// is returned as is (the follower keeps what was applied so far). Never
/// sleeps: the caller schedules ticks and any back-off.
pub async fn sync(
    follower: &mut Follower,
    backend: &mut impl Backend,
    max_items: Option<u32>,
) -> Result<SyncReport> {
    sync_pages(follower, backend, max_items, |_, _| {}).await
}

/// [`sync`], calling `on_page` after each response is applied (and after a
/// reset, with every dropped key in `changed`), so a caller can pass the
/// view on page by page instead of waiting for the whole sync.
pub async fn sync_pages(
    follower: &mut Follower,
    backend: &mut impl Backend,
    max_items: Option<u32>,
    mut on_page: impl FnMut(&Follower, &Applied),
) -> Result<SyncReport> {
    let mut report = SyncReport::default();
    let mut reset_done = false;
    loop {
        match backend.search_channels(follower.request(max_items)).await {
            Ok(resp) => {
                let more = resp.more;
                let applied = follower.apply(resp);
                on_page(follower, &applied);
                report.absorb(applied);
                if !more {
                    return Ok(report);
                }
            }
            Err(Error::Gone) if !reset_done => {
                reset_done = true;
                report.reset = true;
                report.truncated = true;
                let applied = Applied {
                    changed: follower.reset(),
                    truncated: true,
                };
                on_page(follower, &applied);
                report.changed.extend(applied.changed);
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests;
