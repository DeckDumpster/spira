use decider::Facts;

use super::*;

const NOW: u64 = 1_800_000_000_000;
const CADENCE_MS: u64 = 30_000;

fn config() -> Config {
    Config {
        no_db: false,
        log: "log-pin".into(),
        cadence_ms: CADENCE_MS,
    }
}

fn turn_with(config: &Config, carried: &Carry, event: &Event) -> Decision<Carry> {
    Decide.decide(&Input {
        event,
        now_ms: NOW,
        facts: Ok(&Facts::default()),
        delivered: &[],
        carried,
        config,
    })
}

fn turn(carried: &Carry, event: &Event) -> Decision<Carry> {
    turn_with(&config(), carried, event)
}

fn answer(name: &str, input: &str, outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: name.into(),
            input: input.into(),
        },
        outcome,
    }
}

fn observed(carried: &Carry, incs: Vec<Inc>) -> Decision<Carry> {
    let body = serde_json::to_string(&Snapshot { incidents: incs }).unwrap();
    turn(carried, &answer(OBSERVE, "", Outcome::Succeeded(body)))
}

fn fix(id: &str, state: &str, landing: Landing) -> Fix {
    Fix {
        id: id.into(),
        state: state.into(),
        landing,
        by: None,
    }
}

fn inc(id: &str, fixes: Vec<Fix>, detector: Detector) -> Inc {
    Inc {
        id: id.into(),
        fixes,
        detector,
        fired: "settle-fired:pin".into(),
        ..Inc::default()
    }
}

fn at(pairs: &[(&str, Phase)]) -> Carry {
    Carry {
        incidents: pairs.iter().map(|(i, p)| (i.to_string(), *p)).collect(),
        ..Carry::default()
    }
}

fn job_of(id: &str) -> Job {
    Job {
        id: id.into(),
        text: "evidence".into(),
        label: "settle-fired:x".into(),
        ..Job::default()
    }
}

fn wrote(name: &str, ok: bool, j: &Job) -> Event {
    let outcome = if ok {
        Outcome::Succeeded(serde_json::to_string(j).unwrap())
    } else {
        Outcome::Failed(format!("{}: refused", j.id))
    };
    answer(name, &serde_json::to_string(j).unwrap(), outcome)
}

fn lost(name: &str, input: &str) -> Event {
    answer(
        name,
        input,
        Outcome::TimedOut {
            lost_at_restart: true,
        },
    )
}

fn requests(d: &Decision<Carry>) -> Vec<&Request> {
    d.effects
        .iter()
        .map(|e| match e {
            Effect::Request(r) => r,
            other => panic!("not a request: {other:?}"),
        })
        .collect()
}

fn names(d: &Decision<Carry>) -> Vec<&str> {
    requests(d).iter().map(|r| r.name.as_str()).collect()
}

fn job(r: &Request) -> Job {
    serde_json::from_str(&r.input).unwrap()
}

fn landed_in_force(id: &str) -> Inc {
    inc(
        id,
        vec![fix("f1", "LANDED", Landing::InForce("abc123".into()))],
        Detector::Quiet,
    )
}

#[test_id(t153k4w)]
#[test]
fn a_wake_asks_the_observe_and_a_blank_store_path_asks_nothing() {
    let c = at(&[("i1", Phase::Waiting)]);
    let d = turn(&c, &Event::Woke);
    assert_eq!(
        (d.carry, d.effects, d.next_wake_ms),
        (
            c.clone(),
            vec![Effect::Probe(Request {
                name: OBSERVE.into(),
                key: OBSERVE.into(),
                input: String::new(),
                deadline_ms: OBSERVE_DEADLINE_MS,
            })],
            None
        )
    );
    let blank = Config {
        no_db: true,
        ..config()
    };
    let d = turn_with(&blank, &c, &Event::Woke);
    assert_eq!((d.carry, d.effects), (c, vec![]));
}

#[test_id(t1doir6)]
#[test]
fn an_incident_whose_fix_landed_in_force_with_a_quiet_detector_is_closed_with_the_landing_as_evidence(
) {
    let d = observed(&Carry::default(), vec![landed_in_force("i1")]);
    assert_eq!(d.carry.incidents["i1"], Phase::Closing);
    assert_eq!(names(&d), [CLOSE]);
    let r = requests(&d)[0];
    assert_eq!(
        (r.key.as_str(), r.deadline_ms),
        ("i1:close", CLOSE_DEADLINE_MS)
    );
    let j = job(r);
    assert!(j.text.contains("fix landed: f1 at abc123"), "{}", j.text);
    assert!(
        j.text.contains("detector quiet at 2027-01-15T08:00:00Z"),
        "{}",
        j.text
    );
    assert!(!j.cleared);
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tb1u9yv)]
#[test]
fn a_fix_with_no_detector_closes_on_the_landing_ref_alone() {
    let i = inc(
        "i1",
        vec![fix("f1", "LANDED", Landing::OnBase("beef".into()))],
        Detector::NoProbe,
    );
    let d = observed(&Carry::default(), vec![i]);
    assert_eq!(d.carry.incidents["i1"], Phase::Closing);
    assert!(job(requests(&d)[0]).text.contains("fix landed: f1 at beef"));
}

#[test_id(tsld3kb)]
#[test]
fn a_superseded_fix_closes_through_its_landed_successor() {
    let i = inc(
        "i1",
        vec![Fix {
            by: Some("f2".into()),
            ..fix("f1", "LANDED", Landing::InForce("cafe".into()))
        }],
        Detector::Quiet,
    );
    let d = observed(&Carry::default(), vec![i]);
    let text = job(requests(&d)[0]).text;
    assert!(
        text.contains("fix f1 superseded by f2, landed at cafe"),
        "{text}"
    );
}

#[test_id(t6prfsl)]
#[test]
fn a_landed_fix_the_release_does_not_carry_waits_says_so_once_and_looks_again_a_cadence_later() {
    let i = inc(
        "i1",
        vec![fix("f1", "LANDED", Landing::OnBase("beef".into()))],
        Detector::Quiet,
    );
    let d = observed(&Carry::default(), vec![i.clone()]);
    assert_eq!(d.carry.incidents["i1"], Phase::Waiting);
    assert_eq!(names(&d), [LOG]);
    let r = requests(&d)[0];
    assert_eq!(r.deadline_ms, LOG_DEADLINE_MS);
    assert!(job(r).text.starts_with("settle: waiting i1:"));
    assert!(d.carry.waiting["i1"].starts_with("i1\t"));
    assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS));
    let again = observed(&d.carry, vec![i]);
    assert!(again.effects.is_empty());
    assert_eq!(again.carry, d.carry);
}

#[test_id(t6va2gk)]
#[test]
fn an_unlanded_fix_waits_and_is_not_looked_at_again_before_a_cause() {
    let i = inc(
        "i1",
        vec![fix("f1", "WORKING", Landing::default())],
        Detector::Firing("d".into()),
    );
    let d = observed(&Carry::default(), vec![i]);
    assert_eq!(d.carry.incidents["i1"], Phase::Waiting);
    assert_eq!(
        job(requests(&d)[0]).text,
        "settle: waiting i1: fix f1 not landed"
    );
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(t7f6z4l)]
#[test]
fn a_firing_or_unreadable_detector_after_every_fix_landed_is_looked_at_again_a_cadence_later() {
    let firing = inc(
        "i2",
        vec![fix("f", "LANDED", Landing::InForce("x".into()))],
        Detector::Firing("d".into()),
    );
    let unreadable = inc(
        "i3",
        vec![fix("f", "DROPPED", Landing::default())],
        Detector::Err("e".into()),
    );
    for i in [firing, unreadable] {
        assert_eq!(
            observed(&Carry::default(), vec![i]).next_wake_ms,
            Some(NOW + CADENCE_MS)
        );
    }
    let no_fix = inc("i5", vec![], Detector::Firing("d".into()));
    let d = observed(&Carry::default(), vec![no_fix]);
    assert_eq!((d.next_wake_ms, names(&d)), (None, vec![LOG]));
}

#[test_id(tizsucu)]
#[test]
fn a_log_line_is_written_to_the_configured_log() {
    let i = inc(
        "i1",
        vec![fix("f1", "WORKING", Landing::default())],
        Detector::Quiet,
    );
    let d = observed(&Carry::default(), vec![i]);
    assert_eq!(job(requests(&d)[0]).log, "log-pin");
}

#[test_id(tp2yq60)]
#[test]
fn an_incident_with_no_fix_is_skipped_and_logged() {
    let d = observed(&Carry::default(), vec![inc("i1", vec![], Detector::Quiet)]);
    assert_eq!(d.carry.incidents["i1"], Phase::Skipped);
    assert_eq!(
        job(requests(&d)[0]).text,
        "settle: skipped i1: no fix dependency"
    );
}

#[test_id(tg4q4s0)]
#[test]
fn a_detector_that_still_fires_after_the_landing_notes_it_under_the_fired_label() {
    let i = inc(
        "i1",
        vec![fix("f1", "LANDED", Landing::InForce("abc".into()))],
        Detector::Firing("still".into()),
    );
    let d = observed(&Carry::default(), vec![i]);
    assert_eq!(d.carry.incidents["i1"], Phase::Persists);
    assert_eq!(names(&d), [NOTE]);
    let r = requests(&d)[0];
    assert_eq!(
        (r.key.as_str(), r.deadline_ms),
        ("i1:note:settle-fired:pin", NOTE_DEADLINE_MS)
    );
    let j = job(r);
    assert_eq!(j.label, "settle-fired:pin");
    assert!(j
        .text
        .starts_with("fix landed but the alarm persists: f1 (still)"));
}

#[test_id(tgc7qle)]
#[test]
fn an_incident_already_labelled_for_its_fix_set_waits_with_ops() {
    let mut i = inc(
        "i1",
        vec![fix("f1", "LANDED", Landing::InForce("abc".into()))],
        Detector::Firing("still".into()),
    );
    i.labels = vec!["settle-fired:pin".into()];
    let d = observed(&Carry::default(), vec![i]);
    assert_eq!(d.carry.incidents["i1"], Phase::Waiting);
    assert!(job(requests(&d)[0]).text.contains("already with Ops"));
}

#[test_id(tl7wpbw)]
#[test]
fn a_second_persist_while_the_first_is_recorded_is_refused_and_changes_nothing() {
    let i = inc(
        "i1",
        vec![fix("f1", "LANDED", Landing::InForce("abc".into()))],
        Detector::Firing("still".into()),
    );
    let c = at(&[("i1", Phase::Persists)]);
    let d = observed(&c, vec![i.clone()]);
    assert_eq!((d.carry, d.effects, d.next_wake_ms), (c, vec![], None));
    assert_eq!(names(&observed(&Carry::default(), vec![i])), [NOTE]);
}

#[test_id(t25xzhn)]
#[test]
fn an_incident_the_detector_cleared_is_closed_as_cleared() {
    let mut i = inc("i1", vec![], Detector::Quiet);
    i.cleared = Some("the alarm ended".into());
    let d = observed(&Carry::default(), vec![i]);
    let j = job(requests(&d)[0]);
    assert!(j.cleared);
    assert_eq!(j.text, "the alarm ended");
}

#[test_id(tsoxe2f)]
#[test]
fn an_incident_already_closing_or_closed_is_not_settled_again() {
    let c = at(&[("i1", Phase::Closing), ("i2", Phase::Closed)]);
    let d = observed(
        &c,
        vec![
            landed_in_force("i1"),
            landed_in_force("i2"),
            landed_in_force("i3"),
        ],
    );
    assert_eq!(names(&d), [CLOSE]);
    assert_eq!(job(requests(&d)[0]).id, "i3");
    assert_eq!(d.carry.incidents["i1"], Phase::Closing);
    assert_eq!(d.carry.incidents["i2"], Phase::Closed);
}

#[test_id(tm43u37)]
#[test]
fn an_incident_that_left_the_store_is_forgotten() {
    let mut c = at(&[("gone", Phase::Waiting), ("kept", Phase::Closing)]);
    c.waiting.insert("gone".into(), "gone\twhy".into());
    let d = observed(&c, vec![landed_in_force("kept")]);
    assert_eq!(d.carry, at(&[("kept", Phase::Closing)]));
}

#[test_id(t81kllv)]
#[test]
fn a_failed_or_unreadable_observe_changes_nothing() {
    let c = at(&[("i1", Phase::Waiting)]);
    for o in [
        Outcome::Failed("units down".into()),
        Outcome::TimedOut {
            lost_at_restart: false,
        },
        Outcome::Succeeded("not json".into()),
    ] {
        let d = turn(&c, &answer(OBSERVE, "", o));
        assert_eq!((&d.carry, d.effects.len(), d.next_wake_ms), (&c, 0, None));
    }
    assert_eq!(names(&observed(&c, vec![landed_in_force("i1")])), [CLOSE]);
}

#[test_id(t5uqyvk)]
#[test]
fn a_close_that_succeeded_closes_the_incident_and_logs_the_evidence() {
    let d = turn(
        &at(&[("i1", Phase::Closing)]),
        &wrote(CLOSE, true, &job_of("i1")),
    );
    assert_eq!(d.carry.incidents["i1"], Phase::Closed);
    assert_eq!(names(&d), [LOG]);
    assert_eq!(job(requests(&d)[0]).text, "settle: closed i1: evidence");
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tvyd16o)]
#[test]
fn a_failed_close_or_note_or_label_reopens_the_incident_and_is_looked_at_again_a_cadence_later() {
    for (name, phase) in [
        (CLOSE, Phase::Closing),
        (NOTE, Phase::Persists),
        (LABEL, Phase::Persists),
    ] {
        let d = turn(&at(&[("i1", phase)]), &wrote(name, false, &job_of("i1")));
        assert_eq!(d.carry.incidents["i1"], Phase::Open, "{name}");
        assert!(d.effects.is_empty());
        assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS), "{name}");
    }
}

#[test_id(t076b6n)]
#[test]
fn a_note_that_succeeded_asks_for_the_label() {
    let d = turn(
        &at(&[("i1", Phase::Persists)]),
        &wrote(NOTE, true, &job_of("i1")),
    );
    assert_eq!(d.carry.incidents["i1"], Phase::Persists);
    assert_eq!(names(&d), [LABEL]);
    let r = requests(&d)[0];
    assert_eq!(
        (r.key.as_str(), r.deadline_ms),
        ("i1:label:settle-fired:x", LABEL_DEADLINE_MS)
    );
    assert_eq!(job(r).label, "settle-fired:x");
}

#[test_id(t1wocom)]
#[test]
fn a_label_that_succeeded_moves_the_incident_to_waiting_and_logs_the_persist() {
    let d = turn(
        &at(&[("i1", Phase::Persists)]),
        &wrote(LABEL, true, &job_of("i1")),
    );
    assert_eq!(d.carry.incidents["i1"], Phase::Waiting);
    assert!(d.carry.waiting["i1"].contains("already with Ops"));
    assert_eq!(
        job(requests(&d)[0]).text,
        "settle: persists i1 (settle-fired:x)"
    );
}

#[test_id(ti3mxbr)]
#[test]
fn an_answer_in_the_wrong_state_is_refused_and_changes_nothing() {
    for (phase, name) in [(Phase::Open, CLOSE), (Phase::Closing, NOTE)] {
        let c = at(&[("i1", phase)]);
        let d = turn(&c, &wrote(name, false, &job_of("i1")));
        assert_eq!((d.carry, d.effects, d.next_wake_ms), (c, vec![], None));
    }
    let closing = turn(
        &at(&[("i1", Phase::Closing)]),
        &wrote(CLOSE, false, &job_of("i1")),
    );
    assert_eq!(closing.carry.incidents["i1"], Phase::Open);
}

#[test_id(tcdl4t9)]
#[test]
fn a_log_answer_is_ignored_and_a_foreign_one_changes_nothing() {
    let c = at(&[("i1", Phase::Persists)]);
    for name in [LOG, "zzz"] {
        let d = turn(&c, &wrote(name, true, &job_of("i1")));
        assert_eq!((&d.carry, d.effects.len()), (&c, 0), "{name}");
    }
    assert_eq!(names(&turn(&c, &wrote(NOTE, true, &job_of("i1")))), [LABEL]);
}

#[test_id(txbai6r)]
#[test]
fn a_lost_close_or_note_reopens_the_incident_and_a_lost_label_is_asked_again() {
    let input = serde_json::to_string(&job_of("i1")).unwrap();
    for name in [CLOSE, NOTE] {
        let d = turn(&at(&[("i1", Phase::Closing)]), &lost(name, &input));
        assert_eq!(d.carry.incidents["i1"], Phase::Open);
        assert!(d.effects.is_empty());
        assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS));
    }
    let c = at(&[("i1", Phase::Persists)]);
    let d = turn(&c, &lost(LABEL, &input));
    assert_eq!(d.carry, c);
    assert_eq!(names(&d), [LABEL]);
    assert_eq!(job(requests(&d)[0]).label, "settle-fired:x");
    let log = turn(&c, &lost(LOG, &input));
    assert_eq!((log.effects.len(), log.next_wake_ms), (0, None));
}

#[test_id(t8fsxeg)]
#[test]
fn a_lost_write_whose_input_does_not_decode_changes_nothing() {
    let c = at(&[("i1", Phase::Closing)]);
    let d = turn(&c, &lost(CLOSE, "nope"));
    assert_eq!((&d.carry, d.next_wake_ms), (&c, None));
    let decoded = turn(
        &c,
        &lost(CLOSE, &serde_json::to_string(&job_of("i1")).unwrap()),
    );
    assert_eq!(decoded.carry.incidents["i1"], Phase::Open);
}

#[test_id(tugb63n)]
#[test]
fn a_heard_event_changes_nothing() {
    let c = at(&[("i1", Phase::Closing)]);
    let d = turn(
        &c,
        &Event::Heard {
            tag: "x".into(),
            body: String::new(),
        },
    );
    assert_eq!((&d.carry, d.effects.len()), (&c, 0));
    assert_eq!(turn(&c, &Event::Woke).effects.len(), 1);
}

#[test_id(t780eas)]
#[test]
fn a_decider_built_from_its_keys_logs_where_they_say_looks_again_a_cadence_later_and_settles_nothing_without_a_store(
) {
    let values = |db: &str, secs: &str| {
        Values::of([
            (CADENCE_KEY, secs),
            ("SPIRA_DB", db),
            ("SPIRA_INCIDENT_LABEL", "incident"),
            ("SPIRA_HOME_REPO", "spira"),
            ("SPIRA_INCIDENT_LOG", "log-pin"),
            ("SPIRA_RELEASE", "release-pin"),
        ])
    };
    let built = Decide::configure(&values("db-pin", "30")).unwrap();
    assert_eq!(Decide::min_gap_ms(&built), CADENCE_MS);
    assert!(Decide::configure(&values("db", "0"))
        .unwrap_err()
        .contains(CADENCE_KEY));
    let uncarried = inc(
        "i1",
        vec![fix("f1", "LANDED", Landing::OnBase("beef".into()))],
        Detector::Quiet,
    );
    let body = serde_json::to_string(&Snapshot {
        incidents: vec![uncarried],
    })
    .unwrap();
    let d = turn_with(
        &built,
        &Carry::default(),
        &answer(OBSERVE, "", Outcome::Succeeded(body)),
    );
    assert_eq!(job(requests(&d)[0]).log, "log-pin");
    assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS));
    assert_eq!(
        turn_with(&built, &Carry::default(), &Event::Woke)
            .effects
            .len(),
        1
    );
    let blank = Decide::configure(&values("  ", "30")).unwrap();
    assert!(turn_with(&blank, &Carry::default(), &Event::Woke)
        .effects
        .is_empty());
}
