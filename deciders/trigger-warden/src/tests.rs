use super::*;
use crate::trigger_groom::{LIVE, OPEN};
use decider::{Arg, Facts};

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

fn settled_at(now_ms: u64) -> Carry {
    Carry {
        closed_after: window_of(&pinned(), now_ms / 1_000),
    }
}

fn turn(event: Event, now_ms: u64) -> Decision<Carry> {
    let facts = Facts::default();
    Decide.decide(&Input {
        event: &event,
        now_ms,
        facts: Ok(&facts),
        delivered: &[],
        carried: &settled_at(now_ms),
        config: &config(),
    })
}

/// `epoch` seconds as the store prints a close: a UTC stamp with a fraction and a zone.
fn closed_at(epoch: u64) -> String {
    let (days, rest) = ((epoch / 86_400) as i64, epoch % 86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.123Z", rest / 3_600, rest % 3_600 / 60, rest % 60)
}

/// The store rows a snapshot stands for: its open sweeps, each with a READY row, and one closed
/// sweep when it knows a close; an unreadable count is a list that is no list.
fn facts_of(s: &Snapshot) -> Facts {
    let Ok(open) = s.open_sweeps else {
        return Facts {
            reads: [(OPEN.to_string(), "not a list".to_string()), (LIVE.to_string(), "not a list".to_string())].into(),
            ..Facts::default()
        };
    };
    let beads: Vec<serde_json::Value> = (0..open).map(|i| serde_json::json!({"id": format!("t-{i}")})).collect();
    let mut live: Vec<serde_json::Value> = (0..open)
        .map(|i| serde_json::json!({"bead_id": format!("t-{i}"), "state": "READY", "holds": []}))
        .collect();
    let mut closed: Vec<serde_json::Value> = vec![];
    if s.last_close > 0 {
        closed.push(serde_json::json!({"id": "closed-1", "closed_at": closed_at(s.last_close)}));
        live.push(serde_json::json!({"bead_id": "closed-1", "state": "LANDED", "holds": []}));
    }
    Facts {
        reads: [
            (OPEN.to_string(), serde_json::Value::Array(beads).to_string()),
            (CLOSED.to_string(), serde_json::Value::Array(closed).to_string()),
            (LIVE.to_string(), serde_json::Value::Array(live).to_string()),
        ]
        .into(),
        ..Facts::default()
    }
}

fn looked(s: &Snapshot) -> Decision<Carry> {
    let facts = facts_of(s);
    Decide.decide(&Input {
        event: &Event::Answered {
            asked: Asked {
                name: OBSERVE.into(),
                input: String::new(),
            },
            outcome: Outcome::Succeeded(serde_json::to_string(&Reading { halted: s.halted }).unwrap()),
        },
        now_ms: NOW_MS,
        facts: Ok(&facts),
        delivered: &[],
        carried: &settled_at(NOW_MS),
        config: &config(),
    })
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

#[test_id(tv8m5dg)]
#[test]
fn the_last_close_is_the_newest_closed_at_among_the_sweeps_and_zero_when_none_closed_or_none_reads() {
    let facts = |open: &str| Facts {
        reads: [(OPEN.to_string(), open.to_string())].into(),
        ..Facts::default()
    };
    let rows = r#"[{"id":"a","closed_at":"1970-01-01T00:00:10Z"},{"id":"b","closed_at":"1970-01-01T00:01:00Z"},{"id":"c"}]"#;
    assert_eq!(last_close(Ok(&facts(rows))), 60);
    assert_eq!(last_close(Ok(&facts("[]"))), 0);
    assert_eq!(last_close(Ok(&facts("not rows"))), 0);
    assert_eq!(last_close(Err("no facts")), 0);
}

fn refused_as_runtime(argv: &[Arg]) -> bool {
    let words: Vec<String> = argv
        .iter()
        .map(|a| match a {
            Arg::Text(t) => t.clone(),
            Arg::Carried { initially, .. } => initially.clone(),
            Arg::Ids(_) => String::new(),
        })
        .collect();
    spira_store::lc_call::reads_whole_history(&words)
}

#[test_id(tus6du1)]
#[test]
fn a_close_inside_the_cooldown_holds_the_filing_and_every_declared_read_is_one_the_store_answers() {
    let d = looked(&Snapshot {
        last_close: NOW_S - 100,
        ..snap()
    });
    assert!(d.effects.is_empty(), "held: {:?}", d.effects);
    assert_eq!(d.next_wake_ms, Some(NOW_MS + 500_000));

    let asks = declared(&pinned());
    let reads: Vec<&Ask> = asks.iter().filter(|a| matches!(a, Ask::Read { fact, .. } if fact == CLOSED)).collect();
    assert_eq!(reads.len(), 1, "the close is fetched by its own read");
    for ask in &asks {
        let Ask::Read { fact, argv } = ask else { continue };
        assert!(!refused_as_runtime(argv), "{fact} is refused as a whole-history read");
    }
}

#[test_id(tggurkm)]
#[test]
fn a_wake_with_no_window_in_the_carry_sets_it_and_probes_on_the_wake_after() {
    let facts = Facts::default();
    let at = |carried: &Carry, now_ms: u64| {
        Decide.decide(&Input {
            event: &Event::Woke,
            now_ms,
            facts: Ok(&facts),
            delivered: &[],
            carried,
            config: &config(),
        })
    };
    let first = at(&Carry::default(), NOW_MS);
    assert!(first.effects.is_empty());
    assert_eq!(first.carry, settled_at(NOW_MS));
    assert_eq!(first.next_wake_ms, Some(NOW_MS + SETTLE_MS));
    assert_eq!(at(&first.carry, NOW_MS + SETTLE_MS).effects.len(), 1);
}

#[test_id(tj4dc6z)]
#[test]
fn the_closed_read_takes_its_window_from_the_carry_and_that_window_opens_before_the_cooldown_does() {
    let carry = settled_at(NOW_MS);
    let asks = declared(&pinned());
    let Some(Ask::Read { argv, .. }) = asks.iter().find(|a| matches!(a, Ask::Read { fact, .. } if fact == CLOSED)) else {
        panic!("no closed read declared")
    };
    let Some(Arg::Carried { pointer, .. }) = argv.iter().find(|a| matches!(a, Arg::Carried { .. })) else {
        panic!("the closed read takes no carried window")
    };
    let value = serde_json::to_value(&carry).unwrap();
    assert_eq!(value.pointer(pointer).and_then(|v| v.as_str()), Some(carry.closed_after.as_str()));
    let opens = reconciler_pure::clock::epoch_of_iso(&carry.closed_after).unwrap();
    assert!(opens <= NOW_S - cooldown_s(&pinned()), "a close at the cooldown's start is read");
}
