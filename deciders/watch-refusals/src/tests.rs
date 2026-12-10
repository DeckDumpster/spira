use decider::Asked;

use super::*;

const NOW: i64 = 1_791_576_000;

fn config() -> Config {
    Config {
        window_secs: 50,
        baseline: 2,
        repeat_secs: 100,
        max_files: 2,
    }
}

fn row(actor: &str, n: u64) -> String {
    format!(
        r#"{{"actor":"{actor}","event":"land","from_state":"ready","refusal":"gate red","n":"{n}","first_at":"{}","last_at":"{}","examples":"bd-1@{},bd-2@{}"}}"#,
        NOW - 600,
        NOW - 60,
        NOW - 60,
        NOW - 600
    )
}

fn refusals(rows: &[String]) -> Facts {
    let answer = format!(r#"{{"now":{NOW},"classes":[{}]}}"#, rows.join(","));
    Facts {
        reads: [(REFUSALS.to_string(), answer)].into(),
        ..Facts::default()
    }
}

fn turn(
    carried: &Carry,
    event: &Event,
    facts: Result<&Facts, &str>,
    now_ms: u64,
) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event,
        now_ms,
        facts,
        delivered: &[],
        carried,
        config: &config(),
    })
}

fn woke(carried: &Carry, rows: &[String], now_ms: u64) -> Decision<Carry> {
    turn(carried, &Event::Woke, Ok(&refusals(rows)), now_ms)
}

fn requests(d: &Decision<Carry>) -> Vec<&Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) => Some(r),
            _ => None,
        })
        .collect()
}

fn filings(d: &Decision<Carry>) -> Vec<Filing> {
    requests(d)
        .iter()
        .map(|r| serde_json::from_str(&r.input).unwrap())
        .collect()
}

fn file_answer(input: &str, outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: FILE.into(),
            input: input.into(),
        },
        outcome,
    }
}

fn filed_at(key: &str, secs: u64) -> Carry {
    Carry {
        filed: [(key.to_string(), secs)].into(),
    }
}

const ALICE: &str = "alice|land|ready|gate red";

#[test_id(tzpf84h)]
#[test]
fn a_class_over_the_baseline_is_filed_with_its_key_title_and_body() {
    assert_eq!(
        Decide::default().declares(),
        [Ask::read(
            REFUSALS,
            vec![Arg::text("ops-refusals"), Arg::text("86400")]
        )]
    );
    let d = woke(&Carry::default(), &[row("alice", 3)], 1_000_000);
    let asked = requests(&d);
    assert_eq!(asked.len(), 1, "{:?}", d.effects);
    assert_eq!(asked[0].name, FILE);
    assert_eq!(asked[0].key, "watch.refusals:alice|land|ready|gate red:10");
    assert_eq!(asked[0].deadline_ms, FILE_DEADLINE_MS);
    let f = &filings(&d)[0];
    assert_eq!(f.key, ALICE);
    assert_eq!(f.title, "refused land from ready (gate red) by alice");
    assert!(
        f.body.contains("3 refused `land` events from state ready")
            && f.body.contains("in the last 50s (baseline 2)")
            && f.body.contains("Caller: alice")
            && f.body.contains("- bd-1 at 2026-10-09T19:59:00Z"),
        "{}",
        f.body
    );
}

#[test_id(tx7s27g)]
#[test]
fn a_class_at_the_baseline_is_not_filed_and_one_over_it_is() {
    let carry = filed_at("other", 999);
    let d = woke(&carry, &[row("alice", 2)], 1_000_000);
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!(
        filings(&woke(&carry, &[row("alice", 3)], 1_000_000)).len(),
        1
    );
}

#[test_id(t7jac89)]
#[test]
fn the_worst_classes_are_filed_first_and_no_more_than_the_file_cap() {
    let d = woke(
        &Carry::default(),
        &[row("a", 3), row("b", 9), row("c", 5)],
        1_000_000,
    );
    let keys: Vec<String> = filings(&d).into_iter().map(|f| f.key).collect();
    assert_eq!(keys, ["b|land|ready|gate red", "c|land|ready|gate red"]);
}

#[test_id(t06piql)]
#[test]
fn a_class_filed_inside_the_repeat_window_is_not_filed_again_and_is_after_it() {
    let carry = filed_at(ALICE, 1_000);
    assert!(woke(&carry, &[row("alice", 3)], 1_099_000)
        .effects
        .is_empty());
    assert_eq!(
        filings(&woke(&carry, &[row("alice", 3)], 1_100_000)).len(),
        1
    );
}

#[test_id(td3kx94)]
#[test]
fn the_idempotency_key_changes_with_the_repeat_window_so_a_refile_is_a_new_request() {
    let key_at = |ms| {
        requests(&woke(&Carry::default(), &[row("alice", 3)], ms))[0]
            .key
            .clone()
    };
    assert_eq!(key_at(1_000_000), key_at(1_099_000));
    assert_ne!(key_at(1_000_000), key_at(1_100_000));
}

#[test_id(t4v4tew)]
#[test]
fn filed_keys_older_than_seven_repeat_windows_are_dropped_from_the_carry() {
    let carry = Carry {
        filed: [("old", 1_000), ("edge", 1_001), ("new", 1_700)]
            .into_iter()
            .map(|(k, t)| (k.to_string(), t))
            .collect(),
    };
    let d = woke(&carry, &[], 1_700_000);
    let kept: Vec<&str> = d.carry.filed.keys().map(String::as_str).collect();
    assert_eq!(kept, ["edge", "new"]);
}

#[test_id(t1gz8uc)]
#[test]
fn deciding_alone_never_records_a_class_as_filed() {
    let d = woke(&Carry::default(), &[row("alice", 3)], 1_000_000);
    assert_eq!(requests(&d).len(), 1);
    assert!(d.carry.filed.is_empty());
}

#[test_id(ttwi0zr)]
#[test]
fn a_succeeded_filing_records_its_class_at_the_answer_time_and_wakes_when_its_window_ends() {
    let asked = woke(&Carry::default(), &[row("alice", 3)], 0);
    let input = requests(&asked)[0].input.clone();
    let d = turn(
        &Carry::default(),
        &file_answer(&input, Outcome::Succeeded("filed".into())),
        Ok(&Facts::default()),
        123_456,
    );
    assert_eq!(d.carry, filed_at(ALICE, 123));
    assert_eq!(d.next_wake_ms, Some(223_000));
    assert!(d.effects.is_empty());
}

#[test_id(tcxk69z)]
#[test]
fn a_failed_or_lost_filing_is_not_recorded_or_journaled_blind_so_the_class_is_filed_again_on_the_next_wake(
) {
    let asked = woke(&Carry::default(), &[row("alice", 3)], 0);
    let input = requests(&asked)[0].input.clone();
    for outcome in [
        Outcome::Failed("store down".into()),
        Outcome::TimedOut {
            lost_at_restart: true,
        },
    ] {
        let d = turn(
            &Carry::default(),
            &file_answer(&input, outcome),
            Ok(&Facts::default()),
            5_000,
        );
        assert!(d.effects.is_empty(), "{:?}", d.effects);
        assert_eq!(d.carry, Carry::default());
        assert_eq!(d.next_wake_ms, None);
    }
    assert_eq!(
        filings(&woke(&Carry::default(), &[row("alice", 3)], 6_000)).len(),
        1
    );
}

#[test_id(tiv0oxe)]
#[test]
fn a_succeeded_filing_with_unreadable_input_records_nothing() {
    let answered = |input: &str| {
        turn(
            &Carry::default(),
            &file_answer(input, Outcome::Succeeded("filed".into())),
            Ok(&Facts::default()),
            5_000,
        )
        .carry
    };
    assert_eq!(answered("not json"), Carry::default());
    let input = requests(&woke(&Carry::default(), &[row("alice", 3)], 0))[0]
        .input
        .clone();
    assert_eq!(answered(&input), filed_at(ALICE, 5));
}

#[test_id(tsmdqfj)]
#[test]
fn the_next_wake_is_the_earliest_future_end_of_a_repeat_window() {
    let carry = Carry {
        filed: [("a".to_string(), 10), ("b".to_string(), 40)].into(),
    };
    assert_eq!(woke(&carry, &[], 0).next_wake_ms, Some(110_000));
    assert_eq!(woke(&carry, &[], 110_000).next_wake_ms, Some(140_000));
    assert_eq!(woke(&carry, &[], 140_000).next_wake_ms, None);
    assert_eq!(woke(&Carry::default(), &[], 0).next_wake_ms, None);
}

#[test_id(tbawtpf)]
#[test]
fn an_unreadable_answer_is_journaled_blind_with_its_reason_and_asked_again_a_cadence_later() {
    let carry = filed_at(ALICE, 1);
    for d in [
        turn(&carry, &Event::Woke, Err("tally still filling"), 7_000),
        turn(
            &carry,
            &Event::Woke,
            Ok(&Facts {
                reads: [(REFUSALS.to_string(), "{\"now\":1}".to_string())].into(),
                ..Facts::default()
            }),
            7_000,
        ),
    ] {
        let Some(Effect::Emit { stream, tag, body }) = d.effects.first() else {
            panic!("{:?}", d.effects)
        };
        assert_eq!((stream.as_str(), tag.as_str()), (STREAM, BLIND));
        assert!(!body.is_empty());
        assert_eq!(d.effects.len(), 1);
        assert_eq!(d.carry, carry);
        assert_eq!(d.next_wake_ms, Some(7_000 + CADENCE_MS));
    }
    let d = turn(&carry, &Event::Woke, Err("tally still filling"), 7_000);
    assert!(
        matches!(&d.effects[0], Effect::Emit { body, .. } if body.contains("tally still filling")),
        "{:?}",
        d.effects
    );
}

#[test_id(twchwnb)]
#[test]
fn a_planted_class_over_the_pinned_baseline_is_filed_naming_caller_examples_and_times() {
    let d = Decide::default().decide(&Input {
        event: &Event::Woke,
        now_ms: 1_000_000,
        facts: Ok(&refusals(&[row("dwarf:sp-x", 9), row("quiet", 5)])),
        delivered: &[],
        carried: &Carry::default(),
        config: &Config::pinned(),
    });
    let filed = filings(&d);
    assert_eq!(filed.len(), 1, "{filed:?}");
    assert!(
        filed[0].title.ends_with("by dwarf:sp-x"),
        "{}",
        filed[0].title
    );
    assert!(
        filed[0].body.contains("in the last 86400s (baseline 5)")
            && filed[0].body.contains("Caller: dwarf:sp-x")
            && filed[0].body.contains("- bd-1 at 2026-10-09T"),
        "{}",
        filed[0].body
    );
}

#[test_id(tfq3l6x)]
#[test]
fn an_answer_that_is_not_the_expected_shape_is_journaled_blind() {
    let answered = |answer: &str| {
        let facts = Facts {
            reads: [(REFUSALS.to_string(), answer.to_string())].into(),
            ..Facts::default()
        };
        turn(&Carry::default(), &Event::Woke, Ok(&facts), 0).effects
    };
    for bad in [
        "",
        r#"{"classes":[]}"#,
        r#"{"now":1}"#,
        r#"{"now":1,"classes":[{"actor":"a"}]}"#,
        r#"{"now":1,"classes":[{"n":-1}]}"#,
    ] {
        let effects = answered(bad);
        assert!(
            matches!(&effects[..], [Effect::Emit { tag, .. }] if tag == BLIND),
            "{bad}: {effects:?}"
        );
    }
    assert!(answered(r#"{"now":1,"classes":[]}"#).is_empty());
}

#[test_id(t8eg9ca)]
#[test]
fn a_filings_times_are_written_as_utc_iso() {
    let answer = format!(
        r#"{{"now":{NOW},"classes":[{{"actor":"a","event":"land","from_state":"ready","refusal":"r","n":3,"first_at":0,"last_at":{NOW},"examples":""}}]}}"#
    );
    let facts = Facts {
        reads: [(REFUSALS.to_string(), answer)].into(),
        ..Facts::default()
    };
    let d = turn(&Carry::default(), &Event::Woke, Ok(&facts), 0);
    let body = &filings(&d)[0].body;
    assert!(
        body.contains("First: 1970-01-01T00:00:00Z\nLast: 2026-10-09T20:00:00Z"),
        "{body}"
    );
}
