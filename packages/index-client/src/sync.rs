use crate::{Applied, Backend, Error, Follower, Result};
use std::collections::BTreeSet;
use subbit_index_dto_http::ConstantsExt;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    /// Includes keys dropped by a reset.
    pub changed: BTreeSet<ConstantsExt>,
    pub truncated: bool,
    /// A `410 Gone` restarted the follower from origin.
    pub reset: bool,
    pub pages: usize,
}

impl SyncReport {
    fn absorb(&mut self, a: Applied) {
        self.truncated |= a.truncated;
        self.changed.extend(a.changed);
        self.pages += 1;
    }
}

/// Pages while `more`. On `Gone` the follower resets and continues from
/// origin, once per call; a second `Gone`, or any other error, is returned
/// (keeping what was applied). Never sleeps.
pub async fn sync(
    follower: &mut Follower,
    backend: &mut impl Backend,
    max_items: Option<u32>,
) -> Result<SyncReport> {
    sync_pages(follower, backend, max_items, |_, _| {}).await
}

/// [`sync`], calling `on_page` after each page (and after a reset, with
/// every dropped key in `changed`).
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
