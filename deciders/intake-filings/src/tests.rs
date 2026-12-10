use super::*;
use decider::{Facts, LiveItem};

const NOW: u64 = 1_000_000;
const CADENCE_MS: u64 = 60_000;

fn config() -> Config {
    let values = Values::of(KEYS.iter().map(|k| {
        let v = match *k {
            CADENCE_KEY => "60",
            "SPIRA_FILINGS_HOSTS" => "h=ssh-h:home-h",
            _ => "pinned",
        };
        (*k, v)
    }));
    Decide::configure(&values).unwrap()
}

fn host() -> Host {
    Host {
        name: "h".into(),
        ssh: "ssh-h".into(),
        home: "home-h".into(),
    }
}

fn filing(class: &str) -> Filing {
    Filing {
        class: class.into(),
        action: "open".into(),
        repo: "r".into(),
        title: "t".into(),
        body: "b".into(),
    }
}

fn outboxed(name: &str, class: &str) -> Outboxed {
    Outboxed {
        name: name.into(),
        filing: Ok(filing(class)),
    }
}

fn snap(files: Vec<Outboxed>) -> Snapshot {
    Snapshot {
        hosts: vec![host()],
        outbox: [("h".to_string(), Ok(files))].into(),
    }
}

fn live(ids: &[&str]) -> Facts {
    Facts {
        live: ids
            .iter()
            .map(|id| LiveItem {
                id: id.to_string(),
                builder_claims: 0,
                session_ends: vec![],
            })
            .collect(),
        ..Facts::default()
    }
}

fn turn_with(
    config: &Config,
    carried: &Carry,
    event: &Event,
    facts: Result<&Facts, &str>,
) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event,
        now_ms: NOW,
        facts,
        delivered: &[],
        carried,
        config,
    })
}

fn turn(carried: &Carry, event: &Event) -> Decision<Carry> {
    turn_with(&config(), carried, event, Ok(&live(&[])))
}

fn observed(s: &Snapshot) -> Event {
    Event::Answered {
        asked: Asked {
            name: OBSERVE.into(),
            input: String::new(),
        },
        outcome: Outcome::Succeeded(serde_json::to_string(s).unwrap()),
    }
}

fn requests(d: &Decision<Carry>) -> Vec<(&str, &str)> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) => Some((r.name.as_str(), r.key.as_str())),
            _ => None,
        })
        .collect()
}

fn request_input<T: serde::de::DeserializeOwned>(d: &Decision<Carry>, n: usize) -> T {
    let Effect::Request(r) = &d.effects[n] else {
        panic!("not a request: {:?}", d.effects[n])
    };
    serde_json::from_str(&r.input).unwrap()
}

fn with_bead() -> Carry {
    Carry {
        beads: [("h/c".to_string(), "bd-1".to_string())].into(),
        ..Carry::default()
    }
}

fn apply_end(name: &str, key: &str, outcome: Outcome) -> Event {
    let input = Apply {
        host: host(),
        name: key.into(),
        key: "h/c".into(),
        filing: filing("c"),
        bead: None,
        body: String::new(),
    };
    Event::Answered {
        asked: Asked {
            name: name.into(),
            input: serde_json::to_string(&input).unwrap(),
        },
        outcome,
    }
}

fn ack_end(outcome: Outcome) -> Event {
    let input = Ack {
        host: host(),
        name: "f1".into(),
    };
    Event::Answered {
        asked: Asked {
            name: ACK.into(),
            input: serde_json::to_string(&input).unwrap(),
        },
        outcome,
    }
}

#[test_id(t17ldhg)]
#[test]
fn a_wake_probes_the_outbox_with_the_config_and_the_applied_filings_and_wakes_a_cadence_on() {
    let carry = Carry {
        applied: ["h/f1".to_string()].into(),
        ..Carry::default()
    };
    let d = turn(&carry, &Event::Woke);
    let [Effect::Probe(p)] = &d.effects[..] else {
        panic!("expected one probe: {:?}", d.effects)
    };
    assert_eq!((p.name.as_str(), p.deadline_ms), (OBSERVE, DEADLINE_MS));
    let asked: serde_json::Value = serde_json::from_str(&p.input).unwrap();
    assert_eq!(asked["skip"], serde_json::json!(["h/f1"]));
    assert_eq!(asked["config"]["SPIRA_FILINGS_HOSTS"], "h=ssh-h:home-h");
    assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS));
    assert_eq!(d.carry, carry);
}

#[test_id(tr21c6c)]
#[test]
fn a_new_filing_is_filed_as_a_bead_keyed_by_host_and_file_and_carried_in_flight() {
    let d = turn(&Carry::default(), &observed(&snap(vec![outboxed("f1", "c")])));
    assert_eq!(requests(&d), [(FILE, "h/f1")]);
    let Effect::Request(r) = &d.effects[0] else { unreachable!() };
    assert_eq!(r.deadline_ms, APPLY_DEADLINE_MS);
    let apply: Apply = request_input(&d, 0);
    assert_eq!((apply.key.as_str(), apply.bead), ("h/c", None));
    assert!(apply.body.ends_with("Collected from h: f1\n"));
    assert_eq!(d.carry.inflight["h/f1"], "h/c");
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(t854wbb)]
#[test]
fn a_filing_of_a_class_whose_carried_bead_is_open_is_appended_to_it() {
    let d = turn_with(
        &config(),
        &with_bead(),
        &observed(&snap(vec![outboxed("f1", "c")])),
        Ok(&live(&["bd-1"])),
    );
    assert_eq!(requests(&d), [(APPEND, "h/f1")]);
    let apply: Apply = request_input(&d, 0);
    assert_eq!(apply.bead.as_deref(), Some("bd-1"));
    assert_eq!(apply.body, "## Filing f1 from h\n\nb\n");
    assert_eq!(d.carry.inflight["h/f1"], "");
}

#[test_id(t9l9wqy)]
#[test]
fn a_class_whose_carried_bead_has_left_the_live_list_is_filed_anew() {
    let d = turn(&with_bead(), &observed(&snap(vec![outboxed("f1", "c")])));
    assert_eq!(requests(&d), [(FILE, "h/f1")]);
}

#[test_id(t00vb0o)]
#[test]
fn a_filing_whose_apply_has_not_answered_is_not_filed_twice_and_a_second_of_its_class_waits() {
    let carry = Carry {
        inflight: [("h/f1".to_string(), "h/c".to_string())].into(),
        ..Carry::default()
    };
    let d = turn(&carry, &observed(&snap(vec![outboxed("f1", "c")])));
    assert!(d.effects.is_empty());
    let d = turn(
        &Carry::default(),
        &observed(&snap(vec![outboxed("f1", "c"), outboxed("f2", "c"), outboxed("f3", "d")])),
    );
    assert_eq!(requests(&d), [(FILE, "h/f1"), (FILE, "h/f3")]);
    assert!(!d.carry.inflight.contains_key("h/f2"));
}

#[test_id(tv29hty)]
#[test]
fn a_filing_applied_is_acked_once_and_again_only_after_the_ack_failed() {
    let carry = Carry {
        applied: ["h/f1".to_string(), "h/gone".to_string()].into(),
        alarmed: ["h/gone".to_string()].into(),
        ..Carry::default()
    };
    let seen = observed(&snap(vec![outboxed("f1", "c")]));
    let d = turn(&carry, &seen);
    assert_eq!(requests(&d), [(ACK, "h/f1")]);
    assert_eq!(request_input::<Ack>(&d, 0).name, "f1");
    assert_eq!(d.carry.applied, ["h/f1".to_string()].into());
    assert!(d.carry.alarmed.is_empty());

    let again = turn(&d.carry, &seen);
    assert!(requests(&again).is_empty());

    let failed = turn(&d.carry, &ack_end(Outcome::Failed("ssh".into())));
    assert_eq!(failed.next_wake_ms, Some(NOW + CADENCE_MS));
    assert_eq!(requests(&turn(&failed.carry, &seen)), [(ACK, "h/f1")]);
}

#[test_id(tml6s3h)]
#[test]
fn an_ack_that_succeeded_changes_nothing_and_wakes_nothing() {
    let carry = Carry {
        applied: ["h/f1".to_string()].into(),
        acking: ["h/f1".to_string()].into(),
        ..Carry::default()
    };
    let failed = turn(&carry, &ack_end(Outcome::Failed("ssh".into())));
    assert_eq!(failed.next_wake_ms, Some(NOW + CADENCE_MS));
    let d = turn(&carry, &ack_end(Outcome::Succeeded("h/f1".into())));
    assert_eq!((d.carry, d.next_wake_ms), (carry, None));
}

#[test_id(t781tzb)]
#[test]
fn a_filing_that_does_not_parse_alarms_once_and_is_not_applied() {
    let bad = Outboxed {
        name: "f1".into(),
        filing: Err("no class".into()),
    };
    let d = turn(&Carry::default(), &observed(&snap(vec![bad.clone()])));
    assert!(requests(&d).is_empty());
    assert!(d.carry.alarmed.contains("h/f1"));
    let [Effect::Publish(change)] = &d.effects[..] else {
        panic!("expected the alarm published: {:?}", d.effects)
    };
    assert!(format!("{change:?}").contains("cannot parse the filing: no class"));
    assert!(turn(&d.carry, &observed(&snap(vec![bad]))).effects.is_empty());
}

#[test_id(tvmdmzd)]
#[test]
fn a_bead_whose_openness_cannot_be_told_holds_the_filing_and_alarms_once() {
    let s = observed(&snap(vec![outboxed("f1", "c")]));
    let d = turn_with(&config(), &with_bead(), &s, Err("store down"));
    assert!(requests(&d).is_empty());
    assert!(d.carry.alarmed.contains("h/f1"));
    assert!(format!("{:?}", d.effects).contains("cannot tell whether its bead is open: store down"));
    let again = turn_with(&config(), &d.carry, &s, Err("store down"));
    assert!(again.effects.is_empty());
}

#[test_id(tdptkr1)]
#[test]
fn a_host_whose_outbox_could_not_be_read_or_was_not_listed_leaves_the_carry_alone() {
    let carry = Carry {
        applied: ["h/f1".to_string()].into(),
        ..Carry::default()
    };
    let readable = turn(&carry, &observed(&snap(vec![outboxed("f1", "c")])));
    assert_eq!(requests(&readable), [(ACK, "h/f1")]);
    let mut s = snap(vec![]);
    s.outbox.insert("h".into(), Err("ssh".into()));
    let d = turn(&carry, &observed(&s));
    assert_eq!((d.carry.clone(), d.effects.len()), (carry.clone(), 0));
    s.outbox.clear();
    let d = turn(&carry, &observed(&s));
    assert_eq!((d.carry, d.effects.len()), (carry, 0));
}

#[test_id(tbchwi8)]
#[test]
fn an_apply_that_succeeded_is_applied_and_a_filed_bead_is_recorded_under_its_key() {
    let carry = Carry {
        inflight: [("h/f1".to_string(), "h/c".to_string())].into(),
        ..Carry::default()
    };
    let body = serde_json::to_string(&Filed {
        key: "h/c".into(),
        id: "bd-5".into(),
    })
    .unwrap();
    let d = turn(&carry, &apply_end(FILE, "f1", Outcome::Succeeded(body)));
    assert!(d.carry.inflight.is_empty());
    assert!(d.carry.applied.contains("h/f1"));
    assert_eq!(d.carry.beads["h/c"], "bd-5");
    assert_eq!((d.effects.len(), d.next_wake_ms), (0, None));
}

#[test_id(t9g3q4o)]
#[test]
fn an_apply_that_failed_or_timed_out_alarms_names_why_and_is_asked_for_again_a_cadence_on() {
    let carry = Carry {
        inflight: [("h/f1".to_string(), String::new())].into(),
        ..Carry::default()
    };
    let d = turn(&carry, &apply_end(APPEND, "f1", Outcome::Failed("ssh refused".into())));
    assert!(d.carry.inflight.is_empty() && d.carry.applied.is_empty());
    assert!(d.carry.alarmed.contains("h/f1"));
    assert!(d.carry.watch.held.iter().any(|s| s.line.contains("the append failed: ssh refused")));
    assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS));

    let timed = turn(&carry, &apply_end(APPEND, "f1", Outcome::TimedOut { lost_at_restart: false }));
    assert!(timed.carry.watch.held.iter().any(|s| s.line.contains("the append failed: timed out")));
}

#[test_id(tf7dyj4)]
#[test]
fn a_task_that_only_observes_does_not_keep_the_filing_in_flight() {
    let seen = observed(&snap(vec![outboxed("f1", "c")]));
    let d = turn_with(&config(), &Carry::default(), &seen, Ok(&live(&[])));
    assert_eq!(requests(&d), [(FILE, "h/f1")]);
    assert_eq!(d.carry.inflight.len(), 1);
    let asked = d.effects.iter().find_map(|e| match e {
        Effect::Request(r) => Some(Asked { name: r.name.clone(), input: r.input.clone() }),
        _ => None,
    });
    let shadowed = Event::Answered { asked: asked.unwrap(), outcome: Outcome::Shadowed };
    let after = turn_with(&config(), &d.carry, &shadowed, Ok(&live(&[])));
    assert!(after.carry.inflight.is_empty() && after.carry.applied.is_empty());
    assert!(after.effects.is_empty());
}

#[test_id(tczg1sy)]
#[test]
fn an_answer_that_is_no_snapshot_or_a_failed_observe_asks_for_nothing() {
    let junk = Event::Answered {
        asked: Asked { name: OBSERVE.into(), input: String::new() },
        outcome: Outcome::Succeeded("nope".into()),
    };
    let failed = Event::Answered {
        asked: Asked { name: OBSERVE.into(), input: String::new() },
        outcome: Outcome::Failed("ssh".into()),
    };
    let filed = turn(&Carry::default(), &observed(&snap(vec![outboxed("f1", "c")])));
    assert_eq!(requests(&filed), [(FILE, "h/f1")]);
    for ev in [junk, failed] {
        let d = turn(&Carry::default(), &ev);
        assert_eq!((d.effects.len(), d.next_wake_ms, d.carry), (0, None, Carry::default()));
    }
}

#[test_id(tzj0pyg)]
#[test]
fn the_cadence_is_a_positive_number_of_seconds_and_every_pinned_key_must_be_declared() {
    assert_eq!(config().cadence_ms, CADENCE_MS);
    assert_eq!(Decide::min_gap_ms(&config()), CADENCE_MS);
    assert!(Decide::configure(&Values::of([(CADENCE_KEY, "0")])).is_err());
    let missing = Values::of(KEYS.iter().filter(|k| **k != "SPIRA_FILINGS_HOSTS").map(|k| (*k, "1")));
    assert!(Decide::configure(&missing).is_err());
}

#[test_id(ti8r24f)]
#[test]
fn a_carry_journaled_before_acknowledgements_were_kept_resumes_with_none_asked() {
    let old = r#"{"beads":{"h/c":"bd-1"},"applied":["h/f1"],"inflight":{},"alarmed":[],"watch":{"held":[],"published":{}}}"#;
    let carry: Carry = serde_json::from_str(old).unwrap();
    assert_eq!(carry.beads["h/c"], "bd-1");
    assert!(carry.acking.is_empty());
    let d = turn(&carry, &observed(&snap(vec![outboxed("f1", "c")])));
    assert_eq!(requests(&d), [(ACK, "h/f1")]);
}

#[test_id(tm4n6xd)]
#[test]
fn every_carry_field_survives_the_declared_rows() {
    let mut carry = Carry {
        beads: [("h/c".to_string(), "sp-1".to_string())].into(),
        applied: ["h/a".to_string()].into(),
        inflight: [("h/i".to_string(), "file".to_string())].into(),
        acking: ["h/k".to_string()].into(),
        alarmed: ["h/l".to_string()].into(),
        watch: Default::default(),
    };
    carry.watch.seeded = true;
    let body = serde_json::to_string(&carry).unwrap();
    let rows = task_kernel::decide::split::<Decide>(&body);
    let back: Carry = serde_json::from_str(&task_kernel::decide::join::<Decide>(&rows)).unwrap();
    assert_eq!(back, carry);
}
