use super::*;
use decider::Facts;

const NOW_S: u64 = 10_000;
const NOW_MS: u64 = NOW_S * 1_000;

fn pinned() -> BTreeMap<String, String> {
    [
        (CADENCE_KEY, "600"),
        ("SPIRA_SCOPE_LABEL", "scope-x"),
        ("SPIRA_WARDEN_LABEL", "warden-x"),
        ("SPIRA_RUN", "run-x"),
    ]
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .into()
}

fn config() -> Config {
    let given = pinned();
    let values = Values::of(KEYS.iter().map(|k| (*k, given[*k].as_str())));
    Decide::configure(&values).expect("the keys are declared")
}

fn snap() -> Snapshot {
    Snapshot {
        halted: false,
        open_sweeps: Ok(0),
        last_close: 0,
    }
}

fn skip(s: &Snapshot) -> String {
    match judge(s, &pinned(), NOW_MS) {
        Verdict::Skip(why) => why,
        Verdict::File(_) => "file".into(),
    }
}

fn turn(event: Event, now_ms: u64) -> Decision<()> {
    let facts = Facts::default();
    Decide.decide(&Input {
        event: &event,
        now_ms,
        facts: Ok(&facts),
        delivered: &[],
        carried: &(),
        config: &config(),
    })
}

fn looked(s: &Snapshot) -> Decision<()> {
    turn(
        Event::Answered {
            asked: Asked {
                name: OBSERVE.into(),
                input: String::new(),
            },
            outcome: Outcome::Succeeded(serde_json::to_string(s).unwrap()),
        },
        NOW_MS,
    )
}

#[test_id(txtz59o)]
#[test]
fn a_halted_world_opens_nothing_before_the_count_is_read() {
    let s = Snapshot {
        halted: true,
        open_sweeps: Err("x".into()),
        ..snap()
    };
    assert_eq!(skip(&s), "halted");
    assert!(looked(&s).effects.is_empty());
    let running = Snapshot {
        halted: false,
        open_sweeps: Ok(0),
        ..s
    };
    assert_eq!(looked(&running).effects.len(), 1);
}

#[test_id(tqps4t0)]
#[test]
fn an_unreadable_count_and_an_open_sweep_each_skip_saying_why() {
    let unreadable = Snapshot {
        open_sweeps: Err("down".into()),
        ..snap()
    };
    assert_eq!(skip(&unreadable), "unreadable");
    let open = Snapshot {
        open_sweeps: Ok(1),
        ..snap()
    };
    assert_eq!(skip(&open), "open");
}

#[test_id(t8eb507)]
#[test]
fn a_sweep_closed_inside_the_cooldown_skips_and_one_a_cooldown_ago_does_not() {
    let inside = Snapshot {
        last_close: NOW_S - 500,
        ..snap()
    };
    assert_eq!(skip(&inside), "cooldown");
    let ended = Snapshot {
        last_close: NOW_S - 600,
        ..snap()
    };
    assert_eq!(skip(&ended), "file");
}

#[test_id(t9f6e2a)]
#[test]
fn no_known_close_means_no_cooldown() {
    assert_eq!(skip(&snap()), "file");
    assert_eq!(cooldown_left_s(&snap(), &pinned(), NOW_S), None);
}

#[test_id(tu8yp5z)]
#[test]
fn a_cadence_the_config_lacks_makes_a_zero_cooldown() {
    let s = Snapshot {
        last_close: NOW_S - 1,
        ..snap()
    };
    assert_eq!(cooldown_s(&BTreeMap::new()), 0);
    assert!(matches!(judge(&s, &BTreeMap::new(), NOW_MS), Verdict::File(_)));
}

#[test_id(tot5ca5)]
#[test]
fn one_warden_sweep_is_opened_with_the_labels_the_config_names_and_keyed_on_the_last_close() {
    let s = Snapshot {
        last_close: 77,
        ..snap()
    };
    let d = looked(&s);
    let [Effect::Request(r)] = &d.effects[..] else {
        panic!("expected one request: {:?}", d.effects)
    };
    assert_eq!(
        (r.name.as_str(), r.key.as_str(), r.deadline_ms),
        (FILE, "warden-sweep/77", FILE_DEADLINE_MS)
    );
    let filing: crate::trigger_groom::Filing = serde_json::from_str(&r.input).unwrap();
    assert_eq!(filing.dedup, "scope-x,warden-x");
    let bead = filing.bead;
    assert_eq!((bead.title.as_str(), bead.body.as_str()), (TITLE, DESCRIPTION));
    assert_eq!((bead.kind.as_str(), bead.priority), ("task", 3));
    assert_eq!(bead.labels, ["scope-x", "warden-x", "delivers:note:run-x/warden.log"]);
    assert_eq!((bead.persona, bead.repo), (None, None));
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(t2duffo)]
#[test]
fn a_filing_held_for_the_cooldown_asks_to_be_woken_when_it_ends() {
    let s = Snapshot {
        last_close: NOW_S - 300,
        ..snap()
    };
    let d = looked(&s);
    assert!(d.effects.is_empty());
    assert_eq!(d.next_wake_ms, Some(NOW_MS + 300_000));
    let ended = Snapshot {
        last_close: NOW_S - 1_000,
        ..snap()
    };
    assert_eq!(due(&ended, &pinned(), NOW_MS), None);
    assert_eq!(due(&snap(), &pinned(), NOW_MS), None);
}

#[test_id(t0np2rs)]
#[test]
fn a_wake_probes_with_the_pinned_config_and_asks_again_a_cadence_on() {
    let d = turn(Event::Woke, 4_000);
    let [Effect::Probe(p)] = &d.effects[..] else {
        panic!("expected one probe: {:?}", d.effects)
    };
    assert_eq!((p.name.as_str(), p.deadline_ms), (OBSERVE, OBSERVE_DEADLINE_MS));
    assert_eq!(
        serde_json::from_str::<BTreeMap<String, String>>(&p.input).unwrap(),
        config().pinned
    );
    assert_eq!(d.next_wake_ms, Some(4_000 + 600_000));
}

#[test_id(tb7gpc4)]
#[test]
fn an_unreadable_look_a_failed_one_and_a_heard_event_ask_for_nothing() {
    let answered = |outcome| Event::Answered {
        asked: Asked {
            name: OBSERVE.into(),
            input: String::new(),
        },
        outcome,
    };
    for event in [
        answered(Outcome::Succeeded("not json".into())),
        answered(Outcome::Failed("down".into())),
        Event::Heard {
            tag: "x".into(),
            body: String::new(),
        },
    ] {
        let d = turn(event, NOW_MS);
        assert_eq!((d.effects.len(), d.next_wake_ms), (0, None));
    }
    assert_eq!(looked(&snap()).effects.len(), 1);
}
