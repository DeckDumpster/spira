//! The Margin feed pages only when the reader stays unreachable (sp-sxmmoo), on the rig's virtual time.

use runtime::event::*;
use runtime::taskrig::TaskRig;
use spira_runtime::sources::margin_changed::Unreachable;
use spira_runtime::watchers::margin_comments::*;
use spira_runtime::watchers::WATCH_PUBLISH;

const MIN: u64 = 60_000;

fn rig() -> TaskRig {
    let mut r = TaskRig::new(
        1,
        MarginComments {
            sweep_ms: 3_600_000,
        }
        .registration(),
    )
    .unwrap()
    .double(WATCH_PUBLISH, |l| Ok(l.into()))
    .double(DELIVER, |_| Ok("{}".into()));
    reopened(&mut r);
    r
}

fn reopened(r: &mut TaskRig) {
    let (_, stream, kind) = MarginComments::boot();
    r.tick(stream, kind).unwrap();
}

fn down(r: &mut TaskRig, error: &str) {
    let body = serde_json::to_string(&Unreachable {
        since_ms: r.now(),
        error: error.into(),
    })
    .unwrap();
    r.deliver(MARGIN_STREAM, EventKind::new(MARGIN_UNREACHABLE, &body))
        .unwrap();
}

fn up(r: &mut TaskRig, body: &str) {
    r.deliver(MARGIN_STREAM, EventKind::new(MARGIN_CHANGED, body))
        .unwrap();
}

fn lines(r: &TaskRig) -> Vec<String> {
    crate::said(r)
}

/// How many times the page has been cleared.
fn cleared(r: &TaskRig) -> usize {
    r.requested()
        .iter()
        .filter(|q| q.name == WATCH_PUBLISH && !spira_runtime::watch_topics::carries(&q.input))
        .map(|q| {
            serde_json::from_str::<spira_runtime::watch_topics::Change>(&q.input)
                .unwrap()
                .clear
                .len()
        })
        .sum()
}

const EMPTY: &str = r#"{"through":9,"changes":[]}"#;

#[test_id(t8qry4o)]
#[test]
fn a_sixty_second_outage_writes_no_line() {
    let mut r = rig();
    down(&mut r, "timed out");
    r.advance(MIN).unwrap();
    up(&mut r, EMPTY);
    r.advance(10 * MIN).unwrap();
    assert_eq!(lines(&r), Vec::<String>::new());
}

#[test_id(tuco19u)]
#[test]
fn a_four_minute_outage_holds_one_page_until_it_ends_and_a_second_outage_pages_again() {
    let mut r = rig();
    for outage in 1..=2 {
        down(&mut r, "Unexpected EOF");
        r.advance(4 * MIN).unwrap();
        down(&mut r, "Unexpected EOF");
        up(&mut r, EMPTY);
        assert_eq!(cleared(&r), outage);
    }
    let l = lines(&r);
    assert_eq!(l.len(), 2, "{l:?}");
    assert!(
        l.iter()
            .all(|l| l.contains("margin feed unreachable since") && l.contains("Unexpected EOF")),
        "{l:?}"
    );
}

#[test_id(tva8o2l)]
#[test]
fn a_comment_in_the_recovering_answer_requests_one_delivery() {
    let mut r = rig();
    down(&mut r, "x");
    r.advance(4 * MIN).unwrap();
    let c = r#"{"through":9,"changes":[{"seq":3,"kind":"comment_created","collection_id":"c","thread_id":"t","comment_id":"c-1","author":"reader"}]}"#;
    up(&mut r, c);
    assert_eq!(
        r.requested().iter().filter(|q| q.name == DELIVER).count(),
        1
    );
}

#[test_id(tvwaco2)]
#[test]
fn after_a_restart_mid_outage_a_paged_run_is_not_paged_twice_and_its_recovery_clears_it() {
    let mut r = rig();
    down(&mut r, "x");
    r.advance(4 * MIN).unwrap();
    assert_eq!(lines(&r).len(), 1);
    r.reopen(
        MarginComments {
            sweep_ms: 3_600_000,
        }
        .registration(),
    )
    .unwrap();
    reopened(&mut r);
    down(&mut r, "x");
    r.advance(10 * MIN).unwrap();
    assert_eq!(lines(&r).len(), 1, "{:?}", lines(&r));
    up(&mut r, EMPTY);
    assert_eq!((lines(&r).len(), cleared(&r)), (1, 1));
}
