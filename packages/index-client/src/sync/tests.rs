use std::collections::VecDeque;

use super::*;
use crate::testutil::*;
use subbit_index_dto_http::{SearchChannelsRequest, SearchChannelsResponse};

struct Fake {
    script: VecDeque<Result<SearchChannelsResponse>>,
    seen: Vec<SearchChannelsRequest>,
}

impl Fake {
    fn new(script: Vec<Result<SearchChannelsResponse>>) -> Self {
        Self {
            script: script.into(),
            seen: vec![],
        }
    }
}

impl Backend for Fake {
    async fn search_channels(
        &mut self,
        req: SearchChannelsRequest,
    ) -> Result<SearchChannelsResponse> {
        self.seen.push(req);
        self.script.pop_front().expect("script exhausted")
    }
}

#[test]
fn loops_while_more() {
    let mut f = Follower::new();
    let mut b = Fake::new(vec![
        Ok(resp(
            None,
            vec![channel(1, vec![vec![opened(1)]])],
            1,
            3,
            64,
            true,
        )),
        Ok(resp(
            Some(point(1)),
            vec![channel(2, vec![vec![opened(2)]])],
            2,
            3,
            64,
            true,
        )),
        Ok(resp(Some(point(2)), vec![], 3, 3, 64, false)),
    ]);
    let r = block_on(sync(&mut f, &mut b, Some(10))).unwrap();
    assert_eq!(r.pages, 3);
    assert!(!r.truncated && !r.reset);
    assert_eq!(r.changed, [key(1), key(2)].into());
    assert_eq!(f.view().len(), 2);
    assert!(b.seen[0].points.is_empty());
    assert_eq!(b.seen[1].points[0], point(1));
    assert_eq!(b.seen[2].points[0], point(2));
    assert!(b.seen.iter().all(|r| r.max_items == Some(10)));
}

#[test]
fn gone_resets_and_continues_from_origin() {
    let mut f = Follower::new();
    f.apply(resp(
        None,
        vec![channel(1, vec![vec![opened(1)]])],
        1,
        1,
        64,
        false,
    ));
    let mut b = Fake::new(vec![
        Err(Error::Gone),
        Ok(resp(
            None,
            vec![channel(2, vec![vec![opened(2)]])],
            2,
            2,
            64,
            false,
        )),
    ]);
    let r = block_on(sync(&mut f, &mut b, None)).unwrap();
    assert!(r.reset && r.truncated);
    assert_eq!(r.changed, [key(1), key(2)].into());
    assert_eq!(b.seen[0].points, vec![point(1)]);
    assert!(b.seen[1].points.is_empty());
    assert_eq!(f.view().len(), 1);
    assert!(f.view().contains_key(&key(2)));
}

#[test]
fn second_gone_is_returned() {
    let mut f = Follower::new();
    let mut b = Fake::new(vec![Err(Error::Gone), Err(Error::Gone)]);
    let e = block_on(sync(&mut f, &mut b, None)).unwrap_err();
    assert!(matches!(e, Error::Gone));
}

#[test]
fn other_errors_return_and_keep_applied_pages() {
    let mut f = Follower::new();
    let mut b = Fake::new(vec![
        Ok(resp(
            None,
            vec![channel(1, vec![vec![opened(1)]])],
            1,
            3,
            64,
            true,
        )),
        Err(Error::NotReady),
    ]);
    let e = block_on(sync(&mut f, &mut b, None)).unwrap_err();
    assert!(matches!(e, Error::NotReady));
    assert_eq!(f.view().len(), 1);
    assert_eq!(f.points(), &[point(1)]);
}

#[test]
fn status_classification() {
    assert!(matches!(Error::from_status(410, b""), Error::Gone));
    assert!(matches!(Error::from_status(503, b"x"), Error::NotReady));
    assert!(matches!(
        Error::from_status(500, b"boom"),
        Error::Status { code: 500, ref body } if body == "boom"
    ));
}
