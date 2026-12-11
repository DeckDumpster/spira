use super::*;
use crate::trigger_groom::{LIVE, OPEN};
use decider::{Effect, Facts};

const NOW_S: i64 = 10_000;
const NOW_MS: u64 = NOW_S as u64 * 1_000;

fn pinned() -> BTreeMap<String, String> {
    [
        (GAP_KEY, "1000"),
        ("SPIRA_MIMIR_LANDING_INTERVAL", "25"),
        ("SPIRA_MIMIR_MAX_BEADS", "7"),
        ("SPIRA_SCOPE_LABEL", "scope-x"),
        ("SPIRA_MIMIR_LABEL", "mimir-x"),
        ("SPIRA_RUN", "run-x"),
        (CADENCE_KEY, "900"),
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
        lastpass: 9_500,
        watermark: 9_000,
        landings_since_watermark: 3,
        invalid_closed_raw: String::new(),
    }
}

fn skip(s: &Snapshot) -> String {
    match judge(s, &pinned(), NOW_S) {
        Verdict::Skip(why) => why,
        Verdict::File(_) => "file".into(),
    }
}

fn filed(s: &Snapshot) -> Bead {
    match judge(s, &pinned(), NOW_S) {
        Verdict::File(b) => b,
        Verdict::Skip(why) => panic!("skipped: {why}"),
    }
}

fn turn(event: Event, delivered: &[String], carried: &Carry, now_ms: u64) -> Decision<Carry> {
    let facts = Facts::default();
    Decide.decide(&Input {
        event: &event,
        now_ms,
        facts: Ok(&facts),
        delivered,
        carried,
        config: &config(),
    })
}

fn answered(name: &str, outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: name.into(),
            input: String::new(),
        },
        outcome,
    }
}

fn reading(s: &Snapshot) -> Reading {
    Reading {
        halted: s.halted,
        lane_admitted: s.lane_admitted,
        watermark: s.watermark,
        landings_since_watermark: s.landings_since_watermark,
        invalid_closed_raw: s.invalid_closed_raw.clone(),
    }
}

/// The store rows the snapshot's open count stands for: that many trigger beads, each with a READY
/// row; an unreadable count is a list that is no list.
fn facts_of(s: &Snapshot) -> Facts {
    let (open, live) = match &s.open_triggers {
        Ok(n) => (
            (0..*n).map(|i| serde_json::json!({"id": format!("t-{i}")})).collect::<Vec<_>>(),
            (0..*n)
                .map(|i| serde_json::json!({"bead_id": format!("t-{i}"), "state": "READY", "holds": []}))
                .collect::<Vec<_>>(),
        ),
        Err(_) => (vec![], vec![]),
    };
    let text = |rows: Vec<serde_json::Value>| match &s.open_triggers {
        Ok(_) => serde_json::Value::Array(rows).to_string(),
        Err(_) => "not a list".to_string(),
    };
    Facts {
        reads: [(OPEN.to_string(), text(open)), (LIVE.to_string(), text(live))].into(),
        ..Facts::default()
    }
}

/// The turn the look's answer calls: the reading outside the store, and the store rows `s` stands for.
fn looked(s: &Snapshot, carried: &Carry) -> Decision<Carry> {
    let carried = Carry { lastpass: s.lastpass, ..carried.clone() };
    let facts = facts_of(s);
    Decide.decide(&Input {
        event: &answered(OBSERVE, Outcome::Succeeded(serde_json::to_string(&reading(s)).unwrap())),
        now_ms: NOW_MS,
        facts: Ok(&facts),
        delivered: &[],
        carried: &carried,
        config: &config(),
    })
}

fn finished(at: u64) -> String {
    let payload = serde_json::json!({"state": "finished", "at": at, "session": "s"}).to_string();
    format!(
        "topic:{}",
        serde_json::json!({"topic": PASS_TOPIC, "payload": payload})
    )
}

#[test_id(tubbqak)]
#[test]
fn a_halted_world_opens_nothing_before_anything_else_is_read() {
    let s = Snapshot {
        halted: true,
        open_triggers: Err("x".into()),
        lastpass: 0,
        landings_since_watermark: 99,
        ..snap()
    };
    assert_eq!(skip(&s), "halted");
    assert!(looked(&s, &Carry::default()).effects.is_empty());
    let running = Snapshot {
        halted: false,
        open_triggers: Ok(0),
        ..s
    };
    assert_eq!(looked(&running, &Carry::default()).effects.len(), 1);
}

#[test_id(tn6efiu)]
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

#[test_id(tppqef8)]
#[test]
fn a_lane_that_is_not_admitted_skips() {
    let s = Snapshot {
        lane_admitted: false,
        ..snap()
    };
    assert_eq!(skip(&s), "lane");
}

#[test_id(t78hxjg)]
#[test]
fn a_missing_or_garbled_bound_in_the_config_skips_as_unreadable() {
    for key in [GAP_KEY, "SPIRA_MIMIR_LANDING_INTERVAL", "SPIRA_MIMIR_MAX_BEADS"] {
        let mut c = pinned();
        c.remove(key);
        assert_eq!(judge(&snap(), &c, NOW_S), Verdict::Skip("unreadable".into()), "{key}");
        c.insert(key.into(), "lots".into());
        assert_eq!(judge(&snap(), &c, NOW_S), Verdict::Skip("unreadable".into()), "{key}");
    }
}

#[test_id(t5dvj52)]
#[test]
fn a_pass_with_no_reason_to_run_skips() {
    assert_eq!(skip(&snap()), "no-trigger");
}

#[test_id(tk8rgys)]
#[test]
fn a_gap_since_the_last_pass_files_naming_the_elapsed_seconds() {
    let s = Snapshot {
        lastpass: 9_000,
        ..snap()
    };
    let bead = filed(&s);
    assert_eq!(bead.title, "Mimir pass — 1000s elapsed");
    assert!(bead.body.contains("cut at most 7 remedy beads"));
    assert!(bead.body.contains("lastpass ts=9000, watermark ts=9000"));
    let just_short = Snapshot {
        lastpass: 9_001,
        ..snap()
    };
    assert_eq!(skip(&just_short), "no-trigger");
}

#[test_id(tfjulzt)]
#[test]
fn a_retrospective_is_opened_once_the_landings_past_the_watermark_reach_the_interval() {
    let s = Snapshot {
        landings_since_watermark: 25,
        ..snap()
    };
    assert_eq!(filed(&s).title, "Mimir pass — 25 landings");
    let d = looked(&s, &Carry::default());
    let [Effect::Request(r)] = &d.effects[..] else {
        panic!("expected one request: {:?}", d.effects)
    };
    assert_eq!(
        (r.name.as_str(), r.key.as_str(), r.deadline_ms),
        (FILE, "mimir-sweep/9500", DEADLINE_MS) // literal-ok: an idempotency-key shape, not the sweep label
    );
    let filing: crate::trigger_groom::Filing = serde_json::from_str(&r.input).unwrap();
    assert_eq!(filing.dedup, "scope-x,mimir-x");
    let short = Snapshot {
        landings_since_watermark: 24,
        ..snap()
    };
    assert_eq!(skip(&short), "no-trigger");
}

#[test_id(tbm4os4)]
#[test]
fn invalid_closed_rows_file_and_ride_in_the_body_once_each() {
    let s = Snapshot {
        invalid_closed_raw:
            "INVALID-CLOSED sp-b — x\nINVALID-CLOSED sp-b — again\nALLOWED-IC sp-a — q\n".into(),
        ..snap()
    };
    let bead = filed(&s);
    assert_eq!(bead.title, "Mimir pass — 1 invalid-closed row(s)");
    assert!(bead.body.ends_with("INVALID-CLOSED sp-b — x"));
    let allowed_only = Snapshot {
        invalid_closed_raw: "ALLOWED-IC sp-a — q\n".into(),
        ..snap()
    };
    assert_eq!(skip(&allowed_only), "no-trigger");
}

#[test_id(tkp32lq)]
#[test]
fn a_filing_carries_the_labels_the_config_names_and_no_persona() {
    let bead = filed(&Snapshot {
        lastpass: 0,
        ..snap()
    });
    assert_eq!((bead.kind.as_str(), bead.priority), ("task", 3));
    assert_eq!(bead.labels, ["scope-x", "mimir-x", "delivers:note:run-x/mimir.log"]);
    assert_eq!((bead.persona, bead.repo), (None, None));
}

#[test_id(t4mt230)]
#[test]
fn a_filing_inside_the_gap_is_recent_and_one_a_gap_ago_or_none_is_not() {
    let c = pinned();
    assert!(recently_filed(Some(5_000), 5_000 + 999_999, &c));
    assert!(!recently_filed(Some(5_000), 5_000 + 1_000_000, &c));
    assert!(!recently_filed(None, 5_000, &c));
    let mut no_gap = c.clone();
    no_gap.remove(GAP_KEY);
    assert!(!recently_filed(Some(5_000), 5_000, &no_gap));
    assert_eq!(gap_ms(&c), Some(1_000_000));
    assert_eq!(gap_ms(&no_gap), None);
}

#[test_id(tv3ixso)]
#[test]
fn a_recent_filing_holds_the_next_one_and_asks_to_be_woken_when_its_window_ends() {
    let wants = Snapshot {
        lastpass: 1_000,
        landings_since_watermark: 25,
        ..snap()
    };
    let carried = Carry {
        filed_at: Some(NOW_MS - 500_000),
        lastpass: 1_000,
    };
    let d = looked(&wants, &carried);
    assert!(d.effects.is_empty());
    assert_eq!(d.next_wake_ms, Some(NOW_MS - 500_000 + 1_000_000));
    assert_eq!(d.carry, carried);
    let after = Carry {
        filed_at: Some(NOW_MS - 1_000_000),
        ..carried
    };
    assert_eq!(looked(&wants, &after).effects.len(), 1);
}

#[test_id(tcilt1y)]
#[test]
fn the_time_condition_is_due_a_gap_after_the_last_pass_only_while_commits_wait() {
    let waiting = Snapshot {
        landings_since_watermark: 1,
        ..snap()
    };
    assert_eq!(due(&waiting, &pinned(), None, NOW_MS), Some(NOW_MS + 500_000));
    assert_eq!(looked(&waiting, &Carry::default()).next_wake_ms, Some(NOW_MS + 500_000));
    let idle = Snapshot {
        landings_since_watermark: 0,
        ..snap()
    };
    assert_eq!(due(&idle, &pinned(), None, NOW_MS), None);
    let overdue = Snapshot {
        lastpass: 1_000,
        landings_since_watermark: 1,
        ..snap()
    };
    assert_eq!(due(&overdue, &pinned(), None, NOW_MS), None);
    let mut c = pinned();
    c.remove(GAP_KEY);
    assert_eq!(due(&waiting, &c, None, NOW_MS), None);
}

#[test_id(tli8gvn)]
#[test]
fn the_idempotency_key_names_the_pass_it_follows() {
    assert_eq!(filing_key(42), "mimir-sweep/42"); // literal-ok: an idempotency-key shape, not the sweep label
}

#[test_id(t7gfakc)]
#[test]
fn a_wake_probes_with_the_pass_it_heard_carries_it_and_asks_again_a_cadence_on() {
    let carried = Carry {
        filed_at: Some(7),
        lastpass: 10,
    };
    let d = turn(Event::Woke, &[finished(90)], &carried, 4_000);
    let [Effect::Probe(p)] = &d.effects[..] else {
        panic!("expected one probe: {:?}", d.effects)
    };
    assert_eq!((p.name.as_str(), p.deadline_ms), (OBSERVE, DEADLINE_MS));
    let look: crate::trigger_groom::Look = serde_json::from_str(&p.input).unwrap();
    assert_eq!((look.lastpass, look.config), (90, config().pinned));
    assert_eq!(
        d.carry,
        Carry {
            filed_at: Some(7),
            lastpass: 90
        }
    );
    assert_eq!(d.next_wake_ms, Some(4_000 + 900_000));
}

#[test_id(trnvt0r)]
#[test]
fn a_filing_that_succeeded_is_carried_and_the_next_wake_is_a_gap_on() {
    let d = turn(
        answered(FILE, Outcome::Succeeded("sp-new".into())),
        &[],
        &Carry {
            filed_at: None,
            lastpass: 3,
        },
        NOW_MS,
    );
    assert_eq!(
        d.carry,
        Carry {
            filed_at: Some(NOW_MS),
            lastpass: 3
        }
    );
    assert_eq!(d.next_wake_ms, Some(NOW_MS + 1_000_000));
    assert!(d.effects.is_empty());
    let failed = turn(answered(FILE, Outcome::Failed("no".into())), &[], &Carry::default(), NOW_MS);
    assert_eq!(failed.carry, Carry::default());
}

#[test_id(tp3ewyq)]
#[test]
fn an_unreadable_look_and_a_heard_event_ask_for_nothing_and_keep_the_carry() {
    let kept = Carry {
        filed_at: Some(1),
        lastpass: 5,
    };
    for event in [
        answered(OBSERVE, Outcome::Succeeded("not json".into())),
        answered(OBSERVE, Outcome::Failed("down".into())),
        Event::Heard {
            tag: "x".into(),
            body: String::new(),
        },
    ] {
        let d = turn(event, &[], &kept, NOW_MS);
        assert_eq!((d.effects.len(), d.next_wake_ms, d.carry.clone()), (0, None, kept.clone()));
    }
    let wants = Snapshot {
        landings_since_watermark: 25,
        ..snap()
    };
    assert_eq!(looked(&wants, &kept).effects.len(), 1);
}

#[test_id(tdo0hga)]
#[test]
fn the_time_and_landing_conditions_fire_at_their_thresholds() {
    assert!(time_trigger(10800, 10800));
    assert!(!time_trigger(10799, 10800));
    assert!(landing_trigger(25, 25));
    assert!(!landing_trigger(24, 25));
}

#[test_id(tb0vact)]
#[test]
fn the_detector_rows_are_filtered_to_the_two_kinds_and_deduped_by_bead() {
    let raw = "ALLOWED-IC sp-aaa — quoted\nINVALID-CLOSED sp-bbb — close reason contains 'maybe': title\nUNFILED-FOLLOW sp-ccc — follow-on phrase: title\nINVALID-CLOSED sp-bbb — repeated\n";
    assert_eq!(
        invalid_closed_rows(raw),
        vec![
            "INVALID-CLOSED sp-bbb — close reason contains 'maybe': title".to_string(),
            "UNFILED-FOLLOW sp-ccc — follow-on phrase: title".to_string(),
        ]
    );
    assert_eq!(invalid_closed_rows(""), Vec::<String>::new());
    assert_eq!(
        invalid_closed_rows("ALLOWED-IC sp-aaa — quoted\n"),
        Vec::<String>::new()
    );
}

#[test_id(tjdr2k8)]
#[test]
fn the_reason_names_each_condition_that_holds_in_order() {
    let all = TriggerReason {
        time: true,
        landing: true,
        invalid_closed: true,
    };
    assert_eq!(
        reason_text(&all, 11000, 30, 2),
        "11000s elapsed, 30 landings, 2 invalid-closed row(s)"
    );
    let landing = TriggerReason {
        time: false,
        landing: true,
        invalid_closed: false,
    };
    assert_eq!(reason_text(&landing, 0, 30, 0), "30 landings");
    let none = TriggerReason {
        time: false,
        landing: false,
        invalid_closed: false,
    };
    assert!(!none.any() && all.any());
}

#[test_id(ttpl3m0)]
#[test]
fn the_description_names_the_reason_and_carries_the_closed_record_rows_when_there_are_any() {
    let d = description(3, "30 landings", 100, 50, None);
    assert!(d.starts_with("Scheduled trigger:"));
    assert!(d.contains("at most 3 remedy beads"));
    assert!(d.contains("Trigger: 30 landings (lastpass ts=100, watermark ts=50)"));
    assert!(!d.contains("Closed-record rows"));
    let with = description(3, "2 invalid-closed row(s)", 100, 50, Some("INVALID-CLOSED sp-bbb — x"));
    assert!(with.contains(
        "Closed-record rows (detect_invalid_closed output):\nINVALID-CLOSED sp-bbb — x"
    ));
}
