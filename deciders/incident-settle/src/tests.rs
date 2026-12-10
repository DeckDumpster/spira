use decider::Facts;

use super::*;

const NOW: u64 = 1_800_000_000_000;
const CADENCE_MS: u64 = 30_000;

fn config() -> Config {
    Config {
        no_db: false,
        label: "incident".into(),
        log: "log-pin".into(),
        cadence_ms: CADENCE_MS,
    }
}

fn turn_with(config: &Config, carried: &Carry, event: &Event) -> Decision<Carry> {
    turn_on(config, carried, event, &Facts::default())
}

fn turn_on(config: &Config, carried: &Carry, event: &Event, facts: &Facts) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event,
        now_ms: NOW,
        facts: Ok(facts),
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

/// What the observe was asked and what the program read, for `incs` as `settle_one` sees them.
fn split(incs: &[Inc]) -> (Look, Readings) {
    let look = Look {
        incidents: incs
            .iter()
            .map(|i| LookInc {
                id: i.id.clone(),
                external_ref: i.external_ref.clone(),
                labels: i.labels.clone(),
                created_at: String::new(),
                fixes: i
                    .fixes
                    .iter()
                    .map(|f| LookFix {
                        id: f.id.clone(),
                        target: f.by.clone().unwrap_or(f.id.clone()),
                        repo: Some(String::new()),
                        by: f.by.clone(),
                        state: f.state.clone(),
                    })
                    .collect(),
            })
            .collect(),
    };
    let readings = Readings {
        incidents: incs
            .iter()
            .map(|i| Reading {
                id: i.id.clone(),
                landings: i.fixes.iter().map(|f| f.landing.clone()).collect(),
                detector: i.detector.clone(),
                cleared: i.cleared.clone(),
                clear_err: i.clear_err.clone(),
                fired: i.fired.clone(),
            })
            .collect(),
    };
    (look, readings)
}

fn observe_answer(incs: &[Inc]) -> Event {
    let (look, readings) = split(incs);
    answer(
        OBSERVE,
        &serde_json::to_string(&look).unwrap(),
        Outcome::Succeeded(serde_json::to_string(&readings).unwrap()),
    )
}

fn observed(carried: &Carry, incs: Vec<Inc>) -> Decision<Carry> {
    turn(carried, &observe_answer(&incs))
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

const LABEL_X: &str = "settle-fired:x";

#[derive(Clone, Copy, Debug)]
enum Kind {
    Close,
    Note,
    Label,
}

/// The input of the store call that asks `kind` of incident `id`.
fn call_input(kind: Kind, id: &str) -> String {
    let effect = match kind {
        Kind::Close => close_call(id, "evidence", false),
        Kind::Note => note_call(id, LABEL_X, "evidence"),
        Kind::Label => label_call(id, LABEL_X),
    };
    match effect {
        Effect::Request(r) => r.input,
        other => panic!("not a request: {other:?}"),
    }
}

fn wrote(kind: Kind, ok: bool, id: &str) -> Event {
    let outcome = if ok {
        Outcome::Succeeded(String::new())
    } else {
        Outcome::Failed(format!("{id}: refused"))
    };
    answer(decider::STORE_CALL, &call_input(kind, id), outcome)
}

fn lost(kind: Kind, id: &str) -> Event {
    answer(
        decider::STORE_CALL,
        &call_input(kind, id),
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

/// Each request's name; a store call is named for what it writes.
fn names(d: &Decision<Carry>) -> Vec<&str> {
    requests(d)
        .iter()
        .map(|r| match Write::of(&Asked {
            name: r.name.clone(),
            input: r.input.clone(),
        }) {
            Some(w) => w.name(),
            None => r.name.as_str(),
        })
        .collect()
}

fn job(r: &Request) -> Job {
    serde_json::from_str(&r.input).unwrap()
}

fn body(r: &Request) -> String {
    decider::store_body(&r.input).unwrap()
}

fn argv(r: &Request) -> Vec<String> {
    decider::store_argv(&r.input).unwrap()
}

fn landed_in_force(id: &str) -> Inc {
    inc(
        id,
        vec![fix("f1", "LANDED", Landing::InForce("abc123".into()))],
        Detector::Quiet,
    )
}

fn facts(incidents: &str, fixes: &str, hops: [&str; 3]) -> Facts {
    let mut f = Facts::default();
    f.reads.insert(INCIDENTS.into(), incidents.into());
    f.reads.insert(FIXES.into(), fixes.into());
    for (hop, rows) in HOPS.iter().zip(hops) {
        f.reads.insert(hop.to_string(), rows.into());
    }
    f.reads.insert(FIX_CONTENT.into(), "[]".into());
    f
}

const INCIDENT_ROWS: &str = r#"[
  {"id":"i1","status":"open","labels":["incident"],"external_ref":"incident:u.service",
   "created_at":"2027-01-15T07:00:00Z",
   "dependencies":[{"issue_id":"i1","depends_on_id":"f1","dep_type":"blocks"},
                   {"issue_id":"i1","depends_on_id":"p1","dep_type":"parent-child"}]}
]"#;

#[test_id(t153k4w)]
#[test]
fn a_wake_hands_the_program_the_open_incidents_and_their_fixes_from_the_declared_facts() {
    let c = at(&[("i1", Phase::Waiting)]);
    let mut given = facts(
        INCIDENT_ROWS,
        r#"[{"bead_id":"f1","state":"SUPERSEDED","reason":"sp-f2"}]"#,
        [r#"[{"bead_id":"sp-f2","state":"LANDED","reason":""}]"#, "[]", "[]"],
    );
    given.reads.insert(
        FIX_CONTENT.into(),
        r#"[{"id":"sp-f2","labels":["repo:other","x"]},{"id":"f1","labels":[]}]"#.into(),
    );
    let d = turn_on(&config(), &c, &Event::Woke, &given);
    assert_eq!((&d.carry, d.next_wake_ms), (&c, None));
    let [Effect::Probe(r)] = &d.effects[..] else {
        panic!("{:?}", d.effects)
    };
    assert_eq!(
        (r.name.as_str(), r.key.as_str(), r.deadline_ms),
        (OBSERVE, OBSERVE, OBSERVE_DEADLINE_MS)
    );
    let look: Look = serde_json::from_str(&r.input).unwrap();
    assert_eq!(
        look,
        Look {
            incidents: vec![LookInc {
                id: "i1".into(),
                external_ref: "incident:u.service".into(),
                labels: vec!["incident".into()],
                created_at: "2027-01-15T07:00:00Z".into(),
                fixes: vec![LookFix {
                    id: "f1".into(),
                    target: "sp-f2".into(),
                    repo: Some("other".into()),
                    by: Some("sp-f2".into()),
                    state: "LANDED".into(),
                }],
            }]
        }
    );
    let blank = Config {
        no_db: true,
        ..config()
    };
    let d = turn_on(&blank, &c, &Event::Woke, &given);
    assert_eq!((d.carry, d.effects), (c, vec![]));
}

#[test_id(trvkebs)]
#[test]
fn a_wake_with_no_open_incident_forgets_the_ones_that_left_and_asks_the_program_nothing() {
    let mut c = at(&[("gone", Phase::Waiting)]);
    c.waiting.insert("gone".into(), "gone\twhy".into());
    let d = turn_on(
        &config(),
        &c,
        &Event::Woke,
        &facts("[]", "[]", ["[]", "[]", "[]"]),
    );
    assert_eq!((d.carry, d.effects), (Carry::default(), vec![]));
}

#[test_id(tq7yiin)]
#[test]
fn a_fix_that_is_missing_unlanded_or_superseded_past_the_hops_reads_as_such() {
    let incident = r#"[{"id":"i1","status":"open","dependencies":[
        {"issue_id":"i1","depends_on_id":"a","dep_type":"blocks"},
        {"issue_id":"i1","depends_on_id":"b","dep_type":"blocks"},
        {"issue_id":"i1","depends_on_id":"c","dep_type":"blocks"},
        {"issue_id":"i1","depends_on_id":"d","dep_type":"blocks"}]}]"#;
    let given = facts(
        incident,
        r#"[{"bead_id":"b","state":"WORKING"},
            {"bead_id":"c","state":"SUPERSEDED","reason":"sp-c1"},
            {"bead_id":"d","state":"SUPERSEDED","reason":"not an id"}]"#,
        [
            r#"[{"bead_id":"sp-c1","state":"SUPERSEDED","reason":"sp-c2"}]"#,
            r#"[{"bead_id":"sp-c2","state":"SUPERSEDED","reason":"sp-c3"}]"#,
            r#"[{"bead_id":"sp-c3","state":"SUPERSEDED","reason":"sp-c4"}]"#,
        ],
    );
    let look = looked(&given).unwrap();
    let states: Vec<(&str, &str, Option<&str>)> = look.incidents[0]
        .fixes
        .iter()
        .map(|f| (f.id.as_str(), f.state.as_str(), f.by.as_deref()))
        .collect();
    assert_eq!(
        states,
        [
            ("a", "unknown: no lifecycle row", None),
            ("b", "WORKING", None),
            ("c", "SUPERSEDED", Some("sp-c3")),
            ("d", "unknown: superseded with no successor recorded", None),
        ]
    );
}

#[test_id(tgu15au)]
#[test]
fn a_wake_whose_facts_were_not_read_changes_nothing() {
    let c = at(&[("i1", Phase::Waiting)]);
    let d = turn(&c, &Event::Woke);
    assert_eq!((&d.carry, d.effects.len(), d.next_wake_ms), (&c, 0, None));
}

#[test_id(tuxwv0x)]
#[test]
fn the_declared_reads_chain_the_incidents_to_their_fixes_and_each_hop_to_the_next() {
    let asks = Decide::labelled("pin-label");
    let reads: Vec<(&str, &[decider::Arg])> = asks
        .declares()
        .iter()
        .map(|a| match a {
            Ask::Read { fact, argv } => (fact.as_str(), argv.as_slice()),
            other => panic!("{other:?}"),
        })
        .collect();
    let facts: Vec<&str> = reads.iter().map(|(f, _)| *f).collect();
    assert_eq!(facts, [INCIDENTS, FIXES, "hop1", "hop2", "hop3", FIX_CONTENT]);
    assert!(reads[0].1.contains(&decider::Arg::text("pin-label")));
    assert_eq!(
        reads[1].1.last(),
        Some(&decider::Arg::Ids(vec![(INCIDENTS.into(), Pick::Blocks)]))
    );
    assert_eq!(
        reads[2].1.last(),
        Some(&decider::Arg::Ids(vec![(FIXES.into(), Pick::Successors)]))
    );
    assert_eq!(
        reads[4].1.last(),
        Some(&decider::Arg::Ids(vec![("hop2".into(), Pick::Successors)]))
    );
    assert_eq!(
        reads[5].1.last(),
        Some(&decider::Arg::Ids(
            [FIXES, "hop1", "hop2", "hop3"].map(|f| (f.to_string(), Pick::Rows)).to_vec()
        ))
    );
    assert_eq!(Decide::for_config(&config()).unwrap().declares()[0], Decide::labelled("incident").declares()[0]);
}

#[test_id(t1doir6)]
#[test]
fn an_incident_whose_fix_landed_in_force_with_a_quiet_detector_is_closed_with_the_landing_as_evidence(
) {
    let d = observed(&Carry::default(), vec![landed_in_force("i1")]);
    assert_eq!(d.carry.incidents["i1"], Phase::Closing);
    assert_eq!(names(&d), ["close"]);
    let r = requests(&d)[0];
    assert_eq!(
        (r.key.as_str(), r.deadline_ms),
        ("i1:close", CLOSE_DEADLINE_MS)
    );
    let text = body(r);
    assert!(text.contains("fix landed: f1 at abc123"), "{text}");
    assert!(
        text.contains("detector quiet at 2027-01-15T08:00:00Z"),
        "{text}"
    );
    assert_eq!(
        argv(r),
        ["close", "i1", "--reason-file", "-", "--actor", "incident"]
    );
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
    assert!(body(requests(&d)[0]).contains("fix landed: f1 at beef"));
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
    let text = body(requests(&d)[0]);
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
    assert_eq!(names(&d), ["note"]);
    let r = requests(&d)[0];
    assert_eq!(
        (r.key.as_str(), r.deadline_ms),
        ("i1:note:settle-fired:pin", NOTE_DEADLINE_MS)
    );
    assert_eq!(argv(r), ["content", "note", "i1", "--stdin"]);
    assert!(body(r).starts_with("fix landed but the alarm persists: f1 (still)"));
    let v: serde_json::Value = serde_json::from_str(&r.input).unwrap();
    assert_eq!(v["label"], "settle-fired:pin");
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
    assert_eq!(names(&observed(&Carry::default(), vec![i])), ["note"]);
}

#[test_id(t25xzhn)]
#[test]
fn an_incident_the_detector_cleared_is_closed_as_cleared() {
    let mut i = inc("i1", vec![], Detector::Quiet);
    i.cleared = Some("the alarm ended".into());
    let d = observed(&Carry::default(), vec![i]);
    let r = requests(&d)[0];
    assert_eq!(
        argv(r),
        ["close", "i1", "--reason-file", "-", "--actor", "incident", "--cleared"]
    );
    assert_eq!(body(r), "the alarm ended");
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
    assert_eq!(names(&d), ["close"]);
    assert_eq!(argv(requests(&d)[0])[1], "i3");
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
        Outcome::Succeeded("{}".into()),
    ] {
        let (look, _) = split(&[landed_in_force("i1")]);
        let d = turn(&c, &answer(OBSERVE, &serde_json::to_string(&look).unwrap(), o));
        assert_eq!((&d.carry, d.effects.len(), d.next_wake_ms), (&c, 0, None));
    }
    assert_eq!(names(&observed(&c, vec![landed_in_force("i1")])), ["close"]);
}

#[test_id(t5uqyvk)]
#[test]
fn a_close_that_succeeded_closes_the_incident_and_logs_the_evidence() {
    let d = turn(
        &at(&[("i1", Phase::Closing)]),
        &wrote(Kind::Close, true, "i1"),
    );
    assert_eq!(d.carry.incidents["i1"], Phase::Closed);
    assert_eq!(names(&d), [LOG]);
    assert_eq!(job(requests(&d)[0]).text, "settle: closed i1: evidence");
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tvyd16o)]
#[test]
fn a_failed_close_or_note_or_label_reopens_the_incident_and_is_looked_at_again_a_cadence_later() {
    for (kind, phase) in [
        (Kind::Close, Phase::Closing),
        (Kind::Note, Phase::Persists),
        (Kind::Label, Phase::Persists),
    ] {
        let d = turn(&at(&[("i1", phase)]), &wrote(kind, false, "i1"));
        assert_eq!(d.carry.incidents["i1"], Phase::Open, "{kind:?}");
        assert!(d.effects.is_empty());
        assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS), "{kind:?}");
    }
}

#[test_id(t076b6n)]
#[test]
fn a_note_that_succeeded_asks_for_the_label() {
    let d = turn(
        &at(&[("i1", Phase::Persists)]),
        &wrote(Kind::Note, true, "i1"),
    );
    assert_eq!(d.carry.incidents["i1"], Phase::Persists);
    assert_eq!(names(&d), ["label"]);
    let r = requests(&d)[0];
    assert_eq!(
        (r.key.as_str(), r.deadline_ms),
        ("i1:label:settle-fired:x", LABEL_DEADLINE_MS)
    );
    assert_eq!(argv(r), ["content", "label", "add", "i1", "settle-fired:x"]);
}

#[test_id(t1wocom)]
#[test]
fn a_label_that_succeeded_moves_the_incident_to_waiting_and_logs_the_persist() {
    let d = turn(
        &at(&[("i1", Phase::Persists)]),
        &wrote(Kind::Label, true, "i1"),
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
    for (phase, kind) in [(Phase::Open, Kind::Close), (Phase::Closing, Kind::Note)] {
        let c = at(&[("i1", phase)]);
        let d = turn(&c, &wrote(kind, false, "i1"));
        assert_eq!((d.carry, d.effects, d.next_wake_ms), (c, vec![], None));
    }
    let closing = turn(
        &at(&[("i1", Phase::Closing)]),
        &wrote(Kind::Close, false, "i1"),
    );
    assert_eq!(closing.carry.incidents["i1"], Phase::Open);
}

#[test_id(tcdl4t9)]
#[test]
fn a_log_answer_is_ignored_and_a_foreign_one_changes_nothing() {
    let c = at(&[("i1", Phase::Persists)]);
    for name in [LOG, "zzz"] {
        let d = turn(&c, &answer(name, "{}", Outcome::Succeeded(String::new())));
        assert_eq!((&d.carry, d.effects.len()), (&c, 0), "{name}");
    }
    let unknown = turn(
        &c,
        &answer(
            decider::STORE_CALL,
            r#"{"argv":["list"]}"#,
            Outcome::Succeeded(String::new()),
        ),
    );
    assert_eq!((&unknown.carry, unknown.effects.len()), (&c, 0));
    assert_eq!(names(&turn(&c, &wrote(Kind::Note, true, "i1"))), ["label"]);
}

#[test_id(txbai6r)]
#[test]
fn a_lost_close_or_note_reopens_the_incident_and_a_lost_label_is_asked_again() {
    for kind in [Kind::Close, Kind::Note] {
        let d = turn(&at(&[("i1", Phase::Closing)]), &lost(kind, "i1"));
        assert_eq!(d.carry.incidents["i1"], Phase::Open);
        assert!(d.effects.is_empty());
        assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS));
    }
    let c = at(&[("i1", Phase::Persists)]);
    let d = turn(&c, &lost(Kind::Label, "i1"));
    assert_eq!(d.carry, c);
    assert_eq!(names(&d), ["label"]);
    assert_eq!(
        argv(requests(&d)[0]),
        ["content", "label", "add", "i1", "settle-fired:x"]
    );
    let log = turn(&c, &lost_named(LOG));
    assert_eq!((log.effects.len(), log.next_wake_ms), (0, None));
}

fn lost_named(name: &str) -> Event {
    answer(
        name,
        "{}",
        Outcome::TimedOut {
            lost_at_restart: true,
        },
    )
}

#[test_id(t8fsxeg)]
#[test]
fn a_lost_write_whose_input_names_no_known_call_changes_nothing() {
    let c = at(&[("i1", Phase::Closing)]);
    let d = turn(&c, &answer(decider::STORE_CALL, "nope", Outcome::TimedOut { lost_at_restart: true }));
    assert_eq!((&d.carry, d.next_wake_ms), (&c, None));
    let decoded = turn(&c, &lost(Kind::Close, "i1"));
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
}

#[test_id(t780eas)]
#[test]
fn a_decider_built_from_its_keys_logs_where_they_say_looks_again_a_cadence_later_and_settles_nothing_without_a_store(
) {
    let values = |db: &str, secs: &str| {
        Values::of([
            (CADENCE_KEY, secs),
            ("SPIRA_DB", db),
            ("SPIRA_INCIDENT_LABEL", "label-pin"),
            ("SPIRA_INCIDENT_LOG", "log-pin"),
        ])
    };
    let built = Decide::configure(&values("db-pin", "30")).unwrap();
    assert_eq!(Decide::min_gap_ms(&built), CADENCE_MS);
    assert_eq!(built.label, "label-pin");
    assert!(Decide::configure(&values("db", "0"))
        .unwrap_err()
        .contains(CADENCE_KEY));
    let uncarried = inc(
        "i1",
        vec![fix("f1", "LANDED", Landing::OnBase("beef".into()))],
        Detector::Quiet,
    );
    let d = turn_with(&built, &Carry::default(), &observe_answer(&[uncarried]));
    assert_eq!(job(requests(&d)[0]).log, "log-pin");
    assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS));
    let blank = Decide::configure(&values("  ", "30")).unwrap();
    let d = turn_on(
        &blank,
        &Carry::default(),
        &Event::Woke,
        &facts(INCIDENT_ROWS, "[]", ["[]", "[]", "[]"]),
    );
    assert!(d.effects.is_empty());
}

#[test_id(tggjf7o)]
#[test]
fn the_readings_and_the_look_make_the_snapshot_a_fix_the_program_stopped_at_ends_the_incidents_fixes() {
    let look = Look {
        incidents: vec![LookInc {
            id: "i1".into(),
            external_ref: "incident:u.service".into(),
            labels: vec!["incident".into()],
            created_at: String::new(),
            fixes: ["a", "b"]
                .map(|id| LookFix {
                    id: id.into(),
                    target: id.into(),
                    repo: None,
                    by: None,
                    state: "WORKING".into(),
                })
                .to_vec(),
        }],
    };
    let readings = Readings {
        incidents: vec![Reading {
            id: "i1".into(),
            landings: vec![Landing::NotInRelease],
            clear_err: Some("units: bus down".into()),
            fired: "settle-fired:pin".into(),
            ..Reading::default()
        }],
    };
    let snap = snapshot(&look, &readings);
    let i = &snap.incidents[0];
    assert_eq!(i.fixes.iter().map(|f| f.id.as_str()).collect::<Vec<_>>(), ["a"]);
    assert_eq!(
        (i.external_ref.as_str(), i.fired.as_str(), i.clear_err.as_deref()),
        ("incident:u.service", "settle-fired:pin", Some("units: bus down"))
    );
}
