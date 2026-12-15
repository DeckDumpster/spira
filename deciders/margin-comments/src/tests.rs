use super::*;
use decider::{Asked, Facts};
use serde_json::json;

const SWEEP_MS: u64 = 30_000;

fn turn(event: Event, carry: &Carry, now_ms: u64) -> Decision<Carry> {
    turn_on(Ok(&Facts::default()), event, carry, now_ms)
}

fn turn_on(
    facts: Result<&Facts, &str>,
    event: Event,
    carry: &Carry,
    now_ms: u64,
) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event: &event,
        now_ms,
        facts,
        delivered: &[],
        carried: carry,
        config: &Config { sweep_ms: SWEEP_MS },
    })
}

fn heard(tag: &str, body: &str) -> Event {
    Event::Heard {
        tag: tag.into(),
        body: body.into(),
    }
}

fn changed(list: serde_json::Value) -> Event {
    heard(
        MARGIN_CHANGED,
        &json!({"through": 40, "changes": list}).to_string(),
    )
}

fn answered(name: &str, input: &str, outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: name.into(),
            input: input.into(),
        },
        outcome,
    }
}

fn reader_comment(seq: u64, kind: &str, comment: &str) -> serde_json::Value {
    json!({"seq": seq, "kind": kind, "author": READER, "collection_id": "col",
           "thread_id": "th", "comment_id": comment})
}

fn requests(d: &Decision<Carry>) -> Vec<Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) if r.name != decider::PUBLISH => Some(r.clone()),
            _ => None,
        })
        .collect()
}

fn changes(d: &Decision<Carry>) -> Vec<Change> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Publish(c) => Some(c.clone()),
            _ => None,
        })
        .collect()
}

fn delivery(comment: &str) -> String {
    json(&Deliver {
        collection: "col".into(),
        thread: "th".into(),
        comment: comment.into(),
        seq: 7,
        batch: vec![7],
        through: 40,
    })
}

fn unreachable(since_ms: u64, error: &str) -> String {
    json(&Unreachable {
        since_ms,
        error: error.into(),
    })
}

#[test_id(ttnu41s)]
#[test]
fn the_readers_new_comment_is_delivered_keyed_by_its_comment() {
    let d = turn(
        changed(json!([reader_comment(7, "comment_created", "c1")])),
        &Carry::default(),
        1,
    );
    let asked = requests(&d);
    assert_eq!(asked.len(), 1);
    assert_eq!(
        (asked[0].name.as_str(), asked[0].key.as_str()),
        (DELIVER, "margin-comments:comment:c1")
    );
    let input: Deliver = serde_json::from_str(&asked[0].input).unwrap();
    assert_eq!((input.seq, input.through, input.batch), (7, 40, vec![7]));
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tylnm6w)]
#[test]
fn a_threads_creation_counts_as_its_first_comment() {
    let d = turn(
        changed(json!([reader_comment(1, "thread_created", "c0")])),
        &Carry::default(),
        1,
    );
    assert_eq!(requests(&d).len(), 1);
}

#[test_id(tff15qw)]
#[test]
fn a_comment_by_anyone_but_the_reader_is_not_delivered() {
    let mut c = reader_comment(1, "comment_created", "c1");
    let by_reader = turn(changed(json!([c.clone()])), &Carry::default(), 1);
    assert_eq!(
        requests(&by_reader).len(),
        1,
        "the reader's own comment is delivered"
    );
    c["author"] = json!("claude");
    let d = turn(
        changed(json!([c, {"seq": 2, "kind": "edited"}])),
        &Carry::default(),
        1,
    );
    assert!(d.effects.is_empty(), "{:?}", d.effects);
}

#[test_id(tnrymyo)]
#[test]
fn a_comment_missing_an_id_is_skipped_without_blocking_the_rest() {
    let mut bad = reader_comment(1, "comment_created", "c1");
    bad.as_object_mut().unwrap().remove("thread_id");
    let d = turn(
        changed(json!([bad, reader_comment(2, "comment_created", "c2")])),
        &Carry::default(),
        1,
    );
    let asked = requests(&d);
    assert_eq!(asked.len(), 1);
    let input: Deliver = serde_json::from_str(&asked[0].input).unwrap();
    assert_eq!((input.comment.as_str(), input.batch), ("c2", vec![1, 2]));
}

#[test_id(ta5lyhp)]
#[test]
fn a_published_change_publishes_its_collection_whoever_made_it() {
    let c = json!({"seq": 3, "kind": "published", "author": "anyone", "collection_id": "col"});
    let d = turn(changed(json!([c])), &Carry::default(), 1);
    let asked = requests(&d);
    assert_eq!(
        (asked[0].name.as_str(), asked[0].key.as_str()),
        (PUBLISH, "margin-comments:publish:col")
    );
    assert_eq!(asked[0].deadline_ms, (PUBLISH_CALL_SECS + 20) * 1000);
}

#[test_id(tgfqv7l)]
#[test]
fn a_change_body_that_does_not_parse_asks_for_nothing() {
    let parsed = turn(
        changed(json!([reader_comment(1, "comment_created", "c1")])),
        &Carry::default(),
        1,
    );
    assert!(!parsed.effects.is_empty(), "a change that parses asks");
    let d = turn(heard(MARGIN_CHANGED, "x"), &Carry::default(), 1);
    assert!(d.effects.is_empty());
}

#[test_id(tnux4m5)]
#[test]
fn the_feed_answering_ends_an_unreachable_run_and_clears_its_page() {
    let mut carry = Carry {
        unreachable: Some(5),
        paged: true,
        ..Default::default()
    };
    let held = carry
        .watch
        .kept("unreachable", "all", || "margin feed unreachable".into());
    carry.watch.pass(NAME, vec![held], 0);
    let d = turn(changed(json!([])), &carry, 1);
    assert_eq!((d.carry.unreachable, d.carry.paged), (None, false));
    let cleared = changes(&d);
    assert_eq!(cleared.len(), 1, "{cleared:?}");
    assert_eq!(cleared[0].clear, ["all"]);
    assert_eq!(d.carry.rev, 1);
}

#[test_id(tj7wvmm)]
#[test]
fn an_unreachable_feed_wakes_the_row_three_minutes_after_it_began() {
    let d = turn(
        heard(MARGIN_UNREACHABLE, &unreachable(10_000, "refused")),
        &Carry::default(),
        11_000,
    );
    assert_eq!(d.carry.unreachable, Some(10_000));
    assert_eq!(d.next_wake_ms, Some(190_000));
    assert!(d.effects.is_empty());
}

#[test_id(t7g0em1)]
#[test]
fn an_unreachable_report_while_already_paged_changes_nothing() {
    let carry = Carry {
        unreachable: Some(1),
        paged: true,
        ..Default::default()
    };
    let report = heard(MARGIN_UNREACHABLE, &unreachable(10_000, "x"));
    let unpaged = turn(report.clone(), &Carry::default(), 11_000);
    assert!(
        unpaged.next_wake_ms.is_some(),
        "a run not yet paged is kept"
    );
    let d = turn(report, &carry, 11_000);
    assert!(d.effects.is_empty() && d.carry == carry && d.next_wake_ms.is_none());
}

#[test_id(ttbyobv)]
#[test]
fn the_wake_past_the_grace_pages_the_run_still_standing_and_holds_it() {
    let standing = turn(
        heard(MARGIN_UNREACHABLE, &unreachable(10_000, "refused")),
        &Carry::default(),
        11_000,
    )
    .carry;
    let d = turn(Event::Woke, &standing, 200_000);
    assert!(d.carry.paged);
    let pages = changes(&d);
    assert_eq!(pages.len(), 1, "{pages:?}");
    assert_eq!(
        pages[0].set["all"].text,
        "margin feed unreachable since 1970-01-01T00:00:10Z: refused"
    );
    let before = turn(Event::Woke, &standing, 100_000);
    assert!(!before.carry.paged && changes(&before).is_empty());
    assert_eq!(before.next_wake_ms, Some(190_000));
    let failing = turn(
        answered(DELIVER, &delivery("c1"), Outcome::Failed("x".into())),
        &standing,
        180_000,
    )
    .carry;
    let paging = turn(Event::Woke, &failing, 190_000);
    assert!(paging.carry.paged, "the page falls due first");
    assert!(requests(&paging).is_empty(), "the sweep is not due yet");
    assert_eq!(paging.next_wake_ms, Some(180_000 + SWEEP_MS));
    let both = turn(Event::Woke, &failing, 210_000);
    assert!(both.carry.paged);
    assert_eq!(
        requests(&both).len(),
        1,
        "a page due with the sweep does not delay it"
    );
}

#[test_id(tkcfkuv)]
#[test]
fn a_failed_act_is_kept_with_its_attempts_wakes_a_sweep_later_and_a_success_forgets_it() {
    let input = delivery("c1");
    let c = turn(
        answered(DELIVER, &input, Outcome::Failed("x".into())),
        &Carry::default(),
        1,
    );
    let key = "margin-comments:comment:c1";
    assert_eq!(c.carry.failed[key].attempts, 1);
    assert_eq!(c.carry.failed[key].spec.deadline_ms, 60_000);
    assert_eq!(c.next_wake_ms, Some(1 + SWEEP_MS));
    let c = turn(
        answered(
            DELIVER,
            &input,
            Outcome::TimedOut {
                lost_at_restart: false,
            },
        ),
        &c.carry,
        2,
    );
    assert_eq!(c.carry.failed[key].attempts, 2);
    let c = turn(
        answered(DELIVER, &input, Outcome::Succeeded(String::new())),
        &c.carry,
        3,
    );
    assert!(c.carry.failed.is_empty());
}

#[test_id(t54nxmv)]
#[test]
fn an_outcome_of_some_other_request_is_not_this_tasks_to_keep() {
    let own = turn(
        answered(DELIVER, &delivery("c1"), Outcome::Failed("x".into())),
        &Carry::default(),
        1,
    );
    assert!(
        !own.carry.failed.is_empty(),
        "a failed act of its own is kept"
    );
    let d = turn(
        answered("other", "{}", Outcome::Failed("x".into())),
        &Carry::default(),
        1,
    );
    assert!(d.carry.failed.is_empty() && d.next_wake_ms.is_none());
}

#[test_id(tdw9ipa)]
#[test]
fn a_sweep_asks_failed_acts_again_drops_one_past_the_attempt_limit_and_wakes_a_sweep_later() {
    let failed = turn(
        answered(DELIVER, &delivery("again"), Outcome::Failed("x".into())),
        &Carry::default(),
        1,
    )
    .carry;
    let mut carry = turn(
        answered(DELIVER, &delivery("dead"), Outcome::Failed("x".into())),
        &failed,
        1,
    )
    .carry;
    carry
        .failed
        .get_mut("margin-comments:comment:dead")
        .unwrap()
        .attempts = MAX_ATTEMPTS;
    let due = carry.sweep_at.expect("a failure arms the sweep");
    assert_eq!(due, 1 + SWEEP_MS);
    let early = turn(Event::Woke, &carry, due - 1);
    assert!(early.effects.is_empty(), "the sweep keeps its own time");
    assert_eq!(early.next_wake_ms, Some(due));
    let d = turn(Event::Woke, &carry, due);
    let asked: Vec<String> = requests(&d).into_iter().map(|r| r.key).collect();
    assert_eq!(asked, ["margin-comments:comment:again"]);
    assert_eq!(
        d.carry.failed.keys().collect::<Vec<_>>(),
        ["margin-comments:comment:again"]
    );
    let said = changes(&d);
    assert_eq!(said.len(), 1, "{said:?}");
    let event = said[0].event.as_ref().expect("a report");
    assert!(format!("{event:?}").contains("dead failed 20 times"));
    assert_eq!(d.next_wake_ms, Some(due + SWEEP_MS));
}

#[test_id(t2979tl)]
#[test]
fn a_sweep_says_again_what_the_row_holds() {
    let mut carry = Carry {
        unreachable: Some(5),
        paged: true,
        ..Default::default()
    };
    let held = carry
        .watch
        .kept("unreachable", "all", || "margin feed unreachable".into());
    carry.watch.pass(NAME, vec![held], 0);
    let d = turn(Event::Woke, &carry, 50);
    let again: Vec<&Effect> = d
        .effects
        .iter()
        .filter(|e| matches!(e, Effect::Request(r) if r.name == decider::PUBLISH))
        .collect();
    assert_eq!(again.len(), 1, "{:?}", d.effects);
    assert!(changes(&d).is_empty(), "the held page stands unchanged");
}

#[test_id(tu62fy7)]
#[test]
fn a_publish_lost_at_a_restart_is_said_again_unless_the_row_moved_past_it() {
    let mut carry = Carry::default();
    let held = carry.watch.kept("unreachable", "all", || "down".into());
    let change = carry.watch.pass(NAME, vec![held], 0).unwrap();
    let lost = answered(
        decider::PUBLISH,
        &json(&change),
        Outcome::TimedOut {
            lost_at_restart: true,
        },
    );
    let d = turn(lost.clone(), &carry, 9);
    assert_eq!(changes(&d).len(), 1);
    assert_eq!(d.carry, carry);
    let moved = turn(lost, &Carry::default(), 9);
    assert!(moved.effects.is_empty());
}

#[test_id(tfd66wy)]
#[test]
fn a_sweep_that_moves_only_its_own_time_hands_the_carry_on_unjournaled() {
    let quiet = Carry {
        rev: 3,
        ..Carry::default()
    };
    let d = turn(Event::Woke, &quiet, 1_000);
    assert_eq!((d.carry.sweep_at, d.next_wake_ms), (None, None), "nothing waits, nothing is armed");
    let spec = Spec {
        name: DELIVER.into(),
        input: delivery("c0"),
        deadline_ms: 1,
        key: "k".into(),
    };
    let waiting = Carry {
        failed: [("k".to_string(), Failed { spec, attempts: 1 })].into(),
        ..quiet
    };
    let d = turn(Event::Woke, &waiting, 1_000);
    assert_eq!(d.carry.rev, 3, "no new revision for the sweep's time alone");
    assert!(d.effects.contains(&Effect::CarryUnjournaled), "{:?}", d.effects);
    assert_eq!(d.next_wake_ms, Some(1_000 + SWEEP_MS));
    let failed = turn(
        answered(DELIVER, &delivery("c1"), Outcome::Failed("x".into())),
        &d.carry,
        2_000,
    );
    assert_eq!(failed.carry.rev, 4);
    assert!(!failed.effects.contains(&Effect::CarryUnjournaled));
}

/// One duty request waiting for his reply on thread `th`.
fn waiting() -> Facts {
    let mut facts = Facts::default();
    facts.reads.insert(
        DUTY_REQUESTS.into(),
        json!({"requests": [{"request": "du-00000001.r1", "duty_id": "du-00000001",
                             "collection": "col", "thread": "th"}]})
        .to_string(),
    );
    facts
}

fn grant_argv(d: &Decision<Carry>) -> Vec<Vec<String>> {
    requests(d)
        .iter()
        .filter(|r| r.name == STORE_CALL)
        .map(|r| decider::store_argv(&r.input).expect("an argv"))
        .collect()
}

#[test_id(tfq9abv)]
#[test]
fn his_reply_on_a_duty_request_thread_asks_for_its_grant_and_nobody_elses_does() {
    let facts = waiting();
    let his = changed(json!([reader_comment(7, "comment_created", "c1")]));
    let d = turn_on(Ok(&facts), his.clone(), &Carry::default(), 1);
    assert_eq!(
        grant_argv(&d),
        [["grant-duty", "du-00000001.r1", "--comment", "c1"]]
    );
    assert_eq!(requests(&d).len(), 2, "it is still delivered");
    let mut other = reader_comment(7, "comment_created", "c1");
    other["author"] = json!("concierge");
    let d = turn_on(Ok(&facts), changed(json!([other])), &Carry::default(), 1);
    assert!(grant_argv(&d).is_empty());
    let mut elsewhere = reader_comment(7, "comment_created", "c1");
    elsewhere["thread_id"] = json!("another");
    let d = turn_on(Ok(&facts), changed(json!([elsewhere])), &Carry::default(), 1);
    assert!(grant_argv(&d).is_empty());
}

#[test_id(t7nxxfa)]
#[test]
fn a_reply_heard_while_the_requests_cannot_be_read_is_asked_about_at_the_next_sweep() {
    let his = changed(json!([reader_comment(7, "comment_created", "c1")]));
    let held = turn_on(Err("store down"), his, &Carry::default(), 1);
    assert!(grant_argv(&held).is_empty());
    assert_eq!(held.next_wake_ms, Some(1 + SWEEP_MS));
    let still = turn_on(Err("store down"), Event::Woke, &held.carry, 1 + SWEEP_MS);
    assert_eq!(still.carry.unjudged, held.carry.unjudged);
    assert_eq!(still.next_wake_ms, Some(1 + 2 * SWEEP_MS));
    let facts = waiting();
    let d = turn_on(Ok(&facts), Event::Woke, &still.carry, 1 + 2 * SWEEP_MS);
    assert_eq!(
        grant_argv(&d),
        [["grant-duty", "du-00000001.r1", "--comment", "c1"]]
    );
    assert!(d.carry.unjudged.is_empty() && d.next_wake_ms.is_none());
}

#[test_id(ttojvpl)]
#[test]
fn a_grant_call_that_failed_is_asked_again() {
    let facts = waiting();
    let his = changed(json!([reader_comment(7, "comment_created", "c1")]));
    let asked = turn_on(Ok(&facts), his, &Carry::default(), 1);
    let grant = requests(&asked)
        .into_iter()
        .find(|r| r.name == STORE_CALL)
        .expect("a grant call");
    let failed = turn(
        answered(STORE_CALL, &grant.input, Outcome::Failed("x".into())),
        &asked.carry,
        2,
    );
    let swept = turn(Event::Woke, &failed.carry, 2 + SWEEP_MS);
    assert_eq!(requests(&swept), [grant]);
}
