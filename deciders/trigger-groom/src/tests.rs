use super::*;
use decider::Facts;

const NOW_S: i64 = 10_000;
const NOW_MS: u64 = NOW_S as u64 * 1_000;

fn pinned() -> BTreeMap<String, String> {
    [
        (CADENCE_KEY, "3600"),
        (THRESHOLD_KEY, "5"),
        ("SPIRA_SCOPE_LABEL", "scope-x"),
        ("SPIRA_GROOMER_LABEL", "groom-x"),
        ("SPIRA_RUN", "run-x"),
    ]
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .into()
}

fn config() -> Config {
    let given = pinned();
    let values = Values::of(KEYS.iter().map(|k| (*k, given.get(*k).map_or("v", |v| v.as_str()))));
    Decide::configure(&values).expect("the keys are declared")
}

fn snap() -> Snapshot {
    Snapshot {
        halted: false,
        open_triggers: Ok(0),
        lane_admitted: true,
        lastpass: 0,
        live_owing: Ok(3),
        landings_since_lastpass: 2,
        home_repo: "home-x".into(),
    }
}

fn skip(s: &Snapshot) -> String {
    match judge(s, &pinned(), NOW_S) {
        Verdict::Skip(why) => why,
        Verdict::File(_) => "file".into(),
    }
}

fn turn_on(event: Event, delivered: &[String], carried: &Carry, now_ms: u64, facts: &Facts) -> Decision<Carry> {
    Decide.decide(&Input {
        event: &event,
        now_ms,
        facts: Ok(facts),
        delivered,
        carried,
        config: &config(),
    })
}

fn turn(event: Event, delivered: &[String], carried: &Carry, now_ms: u64) -> Decision<Carry> {
    turn_on(event, delivered, carried, now_ms, &Facts::default())
}

fn reading(s: &Snapshot) -> Reading {
    Reading {
        halted: s.halted,
        lane_admitted: s.lane_admitted,
        landings_since_lastpass: s.landings_since_lastpass,
        home_repo: s.home_repo.clone(),
    }
}

/// The store rows a snapshot's counts stand for: the trigger beads (`open_triggers` of them, each
/// with a READY row) and other READY rows up to `live_owing`; an unreadable count is a list that is no list.
fn facts_of(s: &Snapshot) -> Facts {
    let open = match &s.open_triggers {
        Ok(n) => serde_json::Value::Array((0..*n).map(|i| serde_json::json!({"id": format!("t-{i}")})).collect()),
        Err(_) => serde_json::Value::String("not a list".into()),
    };
    let live = match &s.live_owing {
        Ok(owing) => {
            let triggers = s.open_triggers.as_ref().copied().unwrap_or(0);
            let ids = (0..triggers).map(|i| format!("t-{i}")).chain((triggers..*owing).map(|i| format!("w-{i}")));
            serde_json::Value::Array(ids.map(|id| serde_json::json!({"bead_id": id, "state": "READY", "holds": []})).collect())
        }
        Err(_) => serde_json::Value::String("not a list".into()),
    };
    let text = |v: serde_json::Value| match v {
        serde_json::Value::String(s) => s,
        v => v.to_string(),
    };
    Facts {
        reads: [(OPEN.to_string(), text(open)), (LIVE.to_string(), text(live))].into(),
        ..Facts::default()
    }
}

/// The turn the look's answer calls: the reading outside the store, and the store rows `s` stands for.
fn looked(s: &Snapshot, _carried: &Carry) -> Decision<Carry> {
    turn_on(
        Event::Answered {
            asked: Asked {
                name: OBSERVE.into(),
                input: String::new(),
            },
            outcome: Outcome::Succeeded(serde_json::to_string(&reading(s)).unwrap()),
        },
        &[],
        &Carry { lastpass: s.lastpass },
        NOW_MS,
        &facts_of(s),
    )
}

fn finished(topic: &str, at: u64) -> String {
    let payload = serde_json::json!({"state": "finished", "at": at, "session": "s"}).to_string();
    format!(
        "topic:{}",
        serde_json::json!({"topic": topic, "payload": payload})
    )
}

#[test_id(trfrh9k)]
#[test]
fn a_halted_world_opens_nothing_before_anything_else_is_read() {
    let s = Snapshot {
        halted: true,
        open_triggers: Err("x".into()),
        ..snap()
    };
    assert_eq!(skip(&s), "halted");
    let d = looked(&s, &Carry::default());
    assert!(d.effects.is_empty());
    let running = Snapshot {
        halted: false,
        open_triggers: Ok(0),
        ..s
    };
    assert_eq!(looked(&running, &Carry::default()).effects.len(), 1);
}

#[test_id(tznhopt)]
#[test]
fn an_unreadable_or_open_trigger_count_skips() {
    let unreadable = Snapshot {
        open_triggers: Err("down".into()),
        ..snap()
    };
    assert_eq!(skip(&unreadable), "unreadable");
    let open = Snapshot {
        open_triggers: Ok(1),
        ..snap()
    };
    assert_eq!(skip(&open), "open");
}

#[test_id(texpo2v)]
#[test]
fn a_lane_that_is_not_admitted_skips() {
    let s = Snapshot {
        lane_admitted: false,
        ..snap()
    };
    assert_eq!(skip(&s), "lane");
}

#[test_id(tm6bh7y)]
#[test]
fn a_threshold_the_config_lacks_or_garbles_skips_as_unreadable() {
    let mut c = pinned();
    c.remove(THRESHOLD_KEY);
    assert_eq!(judge(&snap(), &c, NOW_S), Verdict::Skip("unreadable".into()));
    c.insert(THRESHOLD_KEY.into(), "many".into());
    assert_eq!(judge(&snap(), &c, NOW_S), Verdict::Skip("unreadable".into()));
}

#[test_id(tndc3kn)]
#[test]
fn a_score_under_the_threshold_skips_and_one_at_it_files() {
    let under = Snapshot {
        live_owing: Ok(2),
        ..snap()
    };
    assert_eq!(skip(&under), "score");
    assert_eq!(skip(&snap()), "file");
}

#[test_id(tmdfafn)]
#[test]
fn an_unreadable_owing_count_scores_as_zero_so_only_landings_count() {
    let s = Snapshot {
        live_owing: Err("x".into()),
        landings_since_lastpass: 5,
        ..snap()
    };
    assert_eq!(score(&s), 5);
    assert_eq!(skip(&s), "file");
}

#[test_id(tavm9rj)]
#[test]
fn a_pass_inside_the_cooldown_holds_the_filing_and_one_a_cooldown_ago_does_not() {
    let inside = Snapshot {
        lastpass: NOW_S - 3599,
        ..snap()
    };
    assert_eq!(skip(&inside), "cooldown");
    let held = looked(&inside, &Carry { lastpass: inside.lastpass });
    assert!(held.effects.is_empty());
    let ended = Snapshot {
        lastpass: NOW_S - 3600,
        ..snap()
    };
    assert_eq!(skip(&ended), "file");
}

#[test_id(tqe5stb)]
#[test]
fn a_score_at_its_bound_opens_one_groom_item_keyed_on_the_pass_it_follows() {
    let s = Snapshot {
        lastpass: NOW_S - 3600,
        ..snap()
    };
    let d = looked(&s, &Carry::default());
    let [Effect::Request(r)] = &d.effects[..] else {
        panic!("expected one request: {:?}", d.effects)
    };
    assert_eq!(
        (r.name.as_str(), r.key.as_str(), r.deadline_ms),
        (FILE, "groom-trigger/6400", DEADLINE_MS)
    );
    let filing: Filing = serde_json::from_str(&r.input).unwrap();
    assert_eq!(filing.dedup, "scope-x,groom-x");
    assert_eq!(filing.bead.title, TITLE);
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tco11iv)]
#[test]
fn a_filing_carries_the_labels_persona_and_home_repo_the_config_names() {
    let Verdict::File(bead) = judge(&snap(), &pinned(), NOW_S) else {
        panic!("expected a filing");
    };
    assert_eq!((bead.kind.as_str(), bead.priority, bead.body.as_str()), ("task", 3, BODY));
    assert_eq!(
        bead.labels,
        ["scope-x", "groom-x", "delivers:note:run-x/groom.log", "groom-trigger"]
    );
    assert_eq!(bead.persona.as_deref(), Some("groomer"));
    assert_eq!(bead.repo.as_deref(), Some("home-x"));
    let none = Snapshot {
        home_repo: String::new(),
        ..snap()
    };
    let Verdict::File(bead) = judge(&none, &pinned(), NOW_S) else {
        panic!("expected a filing");
    };
    assert_eq!(bead.repo, None);
}

#[test_id(ttub35r)]
#[test]
fn the_labels_a_trigger_dedups_on_drop_an_empty_scope() {
    let mut c = pinned();
    assert_eq!(dedup_labels(&c, "SPIRA_GROOMER_LABEL"), "scope-x,groom-x");
    c.insert("SPIRA_SCOPE_LABEL".into(), String::new());
    assert_eq!(dedup_labels(&c, "SPIRA_GROOMER_LABEL"), "groom-x");
    assert_eq!(dedup_list(&c, "SPIRA_GROOMER_LABEL"), ["groom-x"]);
}

#[test_id(tkiit0u)]
#[test]
fn the_wake_for_the_cooldown_end_is_asked_for_only_while_a_pass_exists_and_the_score_holds() {
    let held = Snapshot {
        lastpass: 9_000,
        ..snap()
    };
    assert_eq!(due(&held, &pinned(), NOW_MS), Some(NOW_MS + 2_600 * 1000));
    assert_eq!(looked(&held, &Carry { lastpass: 9_000 }).next_wake_ms, Some(NOW_MS + 2_600_000));
    let never = Snapshot {
        lastpass: 0,
        ..snap()
    };
    assert_eq!(due(&never, &pinned(), NOW_MS), None);
    let low = Snapshot {
        lastpass: 9_000,
        live_owing: Ok(0),
        ..snap()
    };
    assert_eq!(due(&low, &pinned(), NOW_MS), None);
    let ended = Snapshot {
        lastpass: 6_400,
        ..snap()
    };
    assert_eq!(due(&ended, &pinned(), NOW_MS), None);
    let mut c = pinned();
    c.remove(THRESHOLD_KEY);
    assert_eq!(due(&held, &c, NOW_MS), None);
}

#[test_id(ts2u4ct)]
#[test]
fn the_latest_finished_pass_on_the_topic_is_the_last_pass_and_never_moves_it_back() {
    let heard = [
        finished(PASS_TOPIC, 50),
        finished(PASS_TOPIC, 90),
        finished(PASS_TOPIC, 70),
    ];
    assert_eq!(heard_pass(10, PASS_TOPIC, &heard), 90);
    assert_eq!(heard_pass(200, PASS_TOPIC, &heard), 200);
}

#[test_id(tk12cit)]
#[test]
fn a_pass_on_another_topic_or_one_not_finished_is_not_heard() {
    let wanted = format!(
        "topic:{}",
        serde_json::json!({
            "topic": PASS_TOPIC,
            "payload": serde_json::json!({"state": "wanted", "at": 99, "prompt": "p"}).to_string(),
        })
    );
    let heard = [
        finished("persona/mimir/pass", 80),
        wanted,
        "not a topic".into(),
    ];
    assert_eq!(heard_pass(7, PASS_TOPIC, &heard), 7);
}

#[test_id(t4c7xv0)]
#[test]
fn a_wake_probes_with_the_pass_it_heard_carries_it_and_asks_again_a_cadence_on() {
    let d = turn(Event::Woke, &[finished(PASS_TOPIC, 90)], &Carry { lastpass: 10 }, 4_000);
    let [Effect::Probe(p)] = &d.effects[..] else {
        panic!("expected one probe: {:?}", d.effects)
    };
    assert_eq!((p.name.as_str(), p.deadline_ms), (OBSERVE, DEADLINE_MS));
    let look: Look = serde_json::from_str(&p.input).unwrap();
    assert_eq!((look.lastpass, look.config), (90, config().pinned));
    assert_eq!(d.carry, Carry { lastpass: 90 });
    assert_eq!(d.next_wake_ms, Some(4_000 + 3_600_000));
}

#[test_id(t1fetwm)]
#[test]
fn an_unreadable_look_a_failed_one_and_a_heard_event_ask_for_nothing_and_keep_the_carry() {
    let kept = Carry { lastpass: 5 };
    for event in [
        Event::Answered {
            asked: Asked {
                name: OBSERVE.into(),
                input: String::new(),
            },
            outcome: Outcome::Succeeded("not json".into()),
        },
        Event::Answered {
            asked: Asked {
                name: OBSERVE.into(),
                input: String::new(),
            },
            outcome: Outcome::Failed("down".into()),
        },
        Event::Heard {
            tag: "x".into(),
            body: String::new(),
        },
    ] {
        let d = turn(event, &[], &kept, NOW_MS);
        assert_eq!((d.effects.len(), d.next_wake_ms, d.carry.clone()), (0, None, kept.clone()));
    }
    assert_eq!(looked(&snap(), &kept).effects.len(), 1);
}

fn rows(open: &str, live: &str) -> Facts {
    Facts {
        reads: [(OPEN.to_string(), open.to_string()), (LIVE.to_string(), live.to_string())].into(),
        ..Facts::default()
    }
}

#[test_id(tc6u1ho)]
#[test]
fn a_trigger_bead_counts_open_only_while_its_row_is_before_the_builders_handoff_and_unpoisoned() {
    let open = r#"[{"id":"a"},{"id":"b"},{"id":"c"},{"id":"d"}]"#;
    let live = r#"[
        {"bead_id":"a","state":"WORKING"},
        {"bead_id":"b","state":"LANDED"},
        {"bead_id":"c","state":"READY","holds":["poison"]},
        {"bead_id":"z","state":"READY"}
    ]"#;
    assert_eq!(open_triggers(Ok(&rows(open, live))), Ok(1));
    assert_eq!(open_triggers(Ok(&rows("[]", "not read"))), Ok(0), "no bead is no read of the rows");
}

#[test_id(tf3a7sn)]
#[test]
fn an_answer_that_is_not_a_list_or_names_a_hold_that_is_no_name_is_an_error_and_never_zero() {
    assert!(open_triggers(Ok(&rows("{}", "[]"))).is_err());
    assert!(open_triggers(Ok(&rows(r#"[{"id":"a"}]"#, "{}"))).is_err());
    let odd = r#"[{"bead_id":"a","state":"READY","holds":[1]}]"#;
    assert!(open_triggers(Ok(&rows(r#"[{"id":"a"}]"#, odd))).is_err());
    assert!(live_owing(Ok(&rows("[]", odd))).is_err());
    assert!(open_triggers(Err("no facts")).is_err());
}

#[test_id(tj9d4wr)]
#[test]
fn the_rows_owing_the_builder_are_the_ready_working_and_rework_ones() {
    let live = r#"[{"bead_id":"a","state":"READY"},{"bead_id":"b","state":"WORKING"},
        {"bead_id":"c","state":"REWORK"},{"bead_id":"d","state":"CERTIFIED"}]"#;
    assert_eq!(live_owing(Ok(&rows("[]", live))), Ok(3));
}

#[test_id(tq2x8ke)]
#[test]
fn the_open_read_is_asked_under_the_dedup_labels_the_config_pins_and_the_live_read_beside_it() {
    let asks = trigger_asks(&pinned(), "SPIRA_GROOMER_LABEL");
    let label = dedup_labels(&pinned(), "SPIRA_GROOMER_LABEL");
    assert!(matches!(&asks[0], Ask::Read { fact, argv } if fact == OPEN && argv.contains(&Arg::Text(label.clone()))));
    assert!(matches!(&asks[1], Ask::Read { fact, .. } if fact == LIVE));
}

#[test_id(to756bn)]
#[test]
fn no_read_a_trigger_declares_is_one_the_store_refuses_the_runtime() {
    let pinned: BTreeMap<String, String> = [
        ("SPIRA_GROOMER_LABEL", "g"),
        ("SPIRA_MIMIR_LABEL", "m"),
        ("SPIRA_WARDEN_LABEL", "w"),
    ]
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .into();
    for key in ["SPIRA_GROOMER_LABEL", "SPIRA_MIMIR_LABEL", "SPIRA_WARDEN_LABEL"] {
        let asks = trigger_asks(&pinned, key);
        assert!(!asks.is_empty());
        for ask in asks {
            let Ask::Read { fact, argv } = ask else { continue };
            let words: Vec<String> = argv
                .iter()
                .map(|a| match a {
                    Arg::Text(t) => t.clone(),
                    Arg::Carried { initially, .. } => initially.clone(),
                    Arg::Ids(_) => String::new(),
                })
                .collect();
            assert!(!spira_store::lc_call::reads_whole_history(&words), "{key}/{fact} is a whole-history read: {words:?}");
        }
    }
}
