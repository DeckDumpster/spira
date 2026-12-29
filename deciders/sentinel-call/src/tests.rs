use super::*;
use decider::Facts;
use unit_model::{Exit, UnitHandle};

const NOW: u64 = 7_000;
const VIEW: &str = r#"{"rev":4,"beads":[]}"#;

fn config() -> Config {
    Config {
        pinned: [("SPIRA_RUN".to_string(), "run-pinned".to_string())].into(),
    }
}

fn facts() -> Facts {
    Facts {
        reads: [(CLAIMABLE.to_string(), VIEW.to_string())].into(),
        ..Facts::default()
    }
}

fn turn(event: Event, carried: &Carry, now_ms: u64) -> Decision<Carry> {
    let facts = facts();
    Decide::default().decide(&Input {
        event: &event,
        now_ms,
        facts: Ok(&facts),
        delivered: &[],
        carried,
        config: &config(),
    })
}

fn heard(tag: &str, body: &str) -> Event {
    Event::Heard {
        tag: tag.into(),
        body: body.into(),
    }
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

fn observing() -> Carry {
    Carry {
        state: State::Observing,
        ..Carry::default()
    }
}

/// The turn on an observe that read `snap`, from `carried` as it waits for it.
fn observed(snap: &Snapshot, carried: &Carry, now_ms: u64) -> Decision<Carry> {
    let body = serde_json::to_string(snap).unwrap();
    turn(
        answered(OBSERVE, "", Outcome::Succeeded(body)),
        carried,
        now_ms,
    )
}

fn snap(ready: &[(&str, u32)]) -> Snapshot {
    Snapshot {
        roster: ready.iter().map(|(n, _)| n.to_string()).collect(),
        ready_by_rune: ready
            .iter()
            .map(|(n, r)| (n.to_string(), Some(*r)))
            .collect(),
        urgent: Some(vec![]),
        express_ready: Some(0),
        ..Snapshot::default()
    }
}

fn names(d: &Decision<Carry>) -> Vec<&str> {
    d.effects
        .iter()
        .map(|e| match e {
            Effect::Request(r) | Effect::Probe(r) | Effect::Quiet(r) => r.name.as_str(),
            Effect::Emit { tag, .. } => tag.as_str(),
            Effect::Publish(_) => "publish",
            Effect::CarryUnjournaled => "carry-unjournaled",
        })
        .collect()
}

fn requests<'a>(d: &'a Decision<Carry>, name: &str) -> Vec<&'a Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) | Effect::Probe(r) if r.name == name => Some(r),
            _ => None,
        })
        .collect()
}

/// The runes whose start the turn asked for.
fn called_now(d: &Decision<Carry>) -> Vec<String> {
    requests(d, UNIT_START)
        .iter()
        .map(|r| serde_json::from_str::<Start>(&r.input).unwrap().rune)
        .collect()
}

/// The runes the pass decided to call, waiting on the re-check.
fn called(d: &Decision<Carry>) -> Vec<String> {
    d.carry.starting.iter().map(|s| s.rune.clone()).collect()
}

/// A re-check that finds every one of `runes` still startable.
fn clear_for(runes: &[&str]) -> Recheck {
    Recheck {
        runes: runes
            .iter()
            .map(|r| (r.to_string(), RuneCfg::default()))
            .collect(),
        ..Recheck::default()
    }
}

fn recheck_input(runes: &[&str]) -> String {
    serde_json::to_string(&ObserveIn {
        recheck: Some(runes.iter().map(|r| r.to_string()).collect()),
        ..ObserveIn::default()
    })
    .unwrap()
}

fn rechecked(recheck: &Recheck, carried: &Carry, now_ms: u64) -> Decision<Carry> {
    let body = serde_json::to_string(recheck).unwrap();
    turn(
        answered(
            OBSERVE,
            &recheck_input(&["builder"]),
            Outcome::Succeeded(body),
        ),
        carried,
        now_ms,
    )
}

fn ran(key: &str) -> String {
    UnitRan {
        handle: UnitHandle::of(NAME, key).unwrap(),
        exit: Exit::Code(0),
        duration_ms: 1,
    }
    .event_kind()
    .body
}

fn hold(id: &str) -> Hold {
    Hold {
        id: id.into(),
        placed_by: "t".into(),
        placed_at_ms: 1,
        bead: format!("bead-{id}"),
        release: Release::PressureClear,
    }
}

fn band(cpu_over: bool) -> BandRead {
    BandRead::Band(
        serde_json::json!({"cpu": 0.5, "io": 0.1, "cpu_over": cpu_over, "io_over": false, "at": 3}),
    )
}

/// One builder that wants the fleet's last slot, held by an overload hold.
fn held_slot(band: Option<BandRead>) -> Snapshot {
    Snapshot {
        max_live: Some(2),
        other_live: 1,
        holds: vec![hold("h1")],
        band,
        ..snap(&[("builder", 1)])
    }
}

fn started(rune: &str, key: &str) -> Carry {
    let unit = unit_model::unit_name(NAME, key).unwrap();
    Carry {
        in_flight: [(unit.clone(), rune.to_string())].into(),
        legs: [(unit, Leg::Started)].into(),
        ..Carry::default()
    }
}

fn start_input(rune: &str, key: &str) -> String {
    serde_json::to_string(&Start {
        rune: rune.into(),
        key: key.into(),
        require_express: false,
    })
    .unwrap()
}

#[test_id(t9pi8pi)]
#[test]
fn a_tick_while_idle_asks_for_the_observe_with_its_config_its_reading_and_the_claim_view() {
    let carried = Carry {
        reading: Some(Reading {
            at: ReadAt {
                rev: 3,
                ..ReadAt::default()
            },
            ..Reading::default()
        }),
        ..Carry::default()
    };
    let d = turn(Event::Woke, &carried, NOW);
    assert_eq!(d.carry.state, State::Observing);
    let observe = requests(&d, OBSERVE);
    assert_eq!(observe.len(), 1, "{:?}", d.effects);
    let input: ObserveIn = serde_json::from_str(&observe[0].input).unwrap();
    assert_eq!(input.pinned, config().pinned);
    assert_eq!(input.reading, carried.reading);
    assert_eq!(input.claimable.as_deref(), Some(VIEW));
    assert_eq!(observe[0].deadline_ms, OBSERVE_DEADLINE_MS);
}

#[test_id(t8u832y)]
#[test]
fn a_call_wanted_while_idle_asks_for_the_observe() {
    let d = turn(heard(CALL_WANTED, "plan_ready:1"), &Carry::default(), NOW);
    assert_eq!(
        (d.carry.state, names(&d)),
        (State::Observing, vec![OBSERVE])
    );
}

#[test_id(ty0l1h4)]
#[test]
fn every_wake_while_observing_asks_again_and_stays_observing() {
    let mut carried = started("builder", "builder-1-0");
    carried.legs.clear();
    carried.state = State::Observing;
    for event in [
        Event::Woke,
        heard(CALL_WANTED, ""),
        heard(UNIT_RAN, &ran("builder-1-0")),
    ] {
        let d = turn(event.clone(), &carried, NOW);
        assert_eq!(
            (d.carry.state, names(&d)),
            (State::Observing, vec![OBSERVE]),
            "{event:?}"
        );
    }
}

#[test_id(trav40b)]
#[test]
fn a_unit_ran_for_a_dwarf_it_started_ends_that_leg_and_looks_again() {
    let mut carried = started("builder", "builder-1-0");
    carried.legs.clear();
    let d = turn(heard(UNIT_RAN, &ran("builder-1-0")), &carried, NOW);
    assert!(d.carry.in_flight.is_empty() && d.carry.legs.is_empty());
    assert_eq!(
        (d.carry.state, names(&d)),
        (State::Observing, vec![OBSERVE])
    );
}

#[test_id(ts4758w)]
#[test]
fn a_unit_ran_for_a_unit_it_did_not_start_changes_nothing_where_its_own_is_looked_at() {
    let carried = started("builder", "builder-1-0");
    let foreign = UnitRan {
        handle: UnitHandle::of("landing-start", "landing").unwrap(),
        exit: Exit::Code(0),
        duration_ms: 1,
    }
    .event_kind()
    .body;
    let d = turn(heard(UNIT_RAN, &foreign), &carried, NOW);
    assert_eq!((&d.carry, d.effects.len()), (&carried, 0));
    let own = turn(heard(UNIT_RAN, &ran("builder-9-0")), &carried, NOW);
    assert_eq!(names(&own), [OBSERVE]);
}

#[test_id(tgzgaov)]
#[test]
fn an_observe_answer_no_observe_waits_for_is_refused_by_the_table_and_one_awaited_is_decided() {
    let s = snap(&[("builder", 1)]);
    let stray = observed(&s, &Carry::default(), NOW);
    assert_eq!((stray.carry, stray.effects.len()), (Carry::default(), 0));
    let awaited = observed(&s, &observing(), NOW);
    assert_eq!(called(&awaited), ["builder"]);
}

#[test_id(tn09srp)]
#[test]
fn a_pass_with_nothing_to_call_returns_to_idle_and_records_the_room() {
    let d = observed(&snap(&[("builder", 0)]), &observing(), NOW);
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!(d.carry.state, State::Idle);
    assert_eq!(d.carry.room_at_ms, Some(NOW));
    assert_eq!(d.carry.uncalled, Some(BTreeMap::new()));
}

#[test_id(tgbqo3v)]
#[test]
fn a_rune_with_ready_work_is_started_once_under_a_unit_named_for_the_pass() {
    let d = observed(&snap(&[("builder", 1)]), &observing(), NOW);
    assert_eq!(d.carry.state, State::Starting);
    assert_eq!(names(&d), [OBSERVE]);
    let asked: ObserveIn = serde_json::from_str(&requests(&d, OBSERVE)[0].input).unwrap();
    assert_eq!(
        (asked.recheck, asked.pinned, asked.claimable),
        (Some(vec!["builder".to_string()]), config().pinned, None)
    );
    let d = rechecked(&clear_for(&["builder"]), &d.carry, NOW + 5);
    assert_eq!(d.carry.state, State::Idle);
    assert!(d.carry.starting.is_empty());
    let starts = requests(&d, UNIT_START);
    assert_eq!(starts.len(), 1);
    let start: Start = serde_json::from_str(&starts[0].input).unwrap();
    assert_eq!(
        (start.rune.as_str(), start.key.as_str()),
        ("builder", "builder-7000-0")
    );
    let unit = unit_model::unit_name(NAME, "builder-7000-0").unwrap();
    assert_eq!(
        (starts[0].key.as_str(), starts[0].deadline_ms),
        (unit.as_str(), 10_000)
    );
    assert_eq!(
        d.carry.in_flight.get(&unit).map(String::as_str),
        Some("builder")
    );
    assert_eq!(d.carry.legs.get(&unit), Some(&Leg::Started));
}

#[test_id(t6a51pd)]
#[test]
fn an_observe_that_failed_or_timed_out_returns_to_idle_and_looks_again_a_cadence_later() {
    for outcome in [
        Outcome::Failed("no unit manager".into()),
        Outcome::TimedOut {
            lost_at_restart: false,
        },
    ] {
        let d = turn(answered(OBSERVE, "", outcome.clone()), &observing(), NOW);
        assert_eq!(d.carry.state, State::Idle, "{outcome:?}");
        assert!(d.effects.is_empty(), "{outcome:?}");
        assert_eq!(d.next_wake_ms, None, "{outcome:?}");
    }
    let lost = turn(
        answered(
            OBSERVE,
            "",
            Outcome::TimedOut {
                lost_at_restart: true,
            },
        ),
        &observing(),
        NOW,
    );
    assert_eq!((lost.carry.state, lost.next_wake_ms), (State::Idle, None));
}

#[test_id(t8t3508)]
#[test]
fn a_start_that_succeeded_runs_its_leg_is_recorded_and_counted_ok() {
    let carried = started("builder", "builder-1-0");
    let unit = unit_model::unit_name(NAME, "builder-1-0").unwrap();
    let ok = Outcome::Succeeded("started".into());
    let d = turn(
        answered(
            UNIT_START,
            &start_input("builder", "builder-1-0"),
            ok.clone(),
        ),
        &carried,
        NOW,
    );
    assert_eq!(d.carry.legs.get(&unit), Some(&Leg::Running));
    let last = d.carry.last_start.clone().unwrap();
    assert_eq!(
        (last.unit.as_str(), last.ok, last.at_ms),
        (unit.as_str(), true, NOW)
    );
    let metric = requests(&d, METRIC);
    assert!(metric[0].input.contains("\"ok\""), "{}", metric[0].input);
    assert_eq!(d.next_wake_ms, None);
    let again = turn(
        answered(UNIT_START, &start_input("builder", "builder-1-0"), ok),
        &d.carry,
        NOW,
    );
    assert_eq!(
        again.carry.legs.get(&unit),
        Some(&Leg::Running),
        "a running leg does not start again"
    );
}

#[test_id(ts80kk1)]
#[test]
fn a_start_that_failed_ends_its_leg_and_is_recorded_with_its_detail_and_counted_failed() {
    let carried = started("builder", "builder-1-0");
    let d = turn(
        answered(
            UNIT_START,
            &start_input("builder", "builder-1-0"),
            Outcome::Failed("no slot".into()),
        ),
        &carried,
        NOW,
    );
    assert!(d.carry.in_flight.is_empty() && d.carry.legs.is_empty());
    let last = d.carry.last_start.clone().unwrap();
    assert_eq!((last.ok, last.detail.as_deref()), (false, Some("no slot")));
    assert!(d.carry.uncalled.as_ref().unwrap()["builder"].ends_with("failed: no slot"));
    assert!(requests(&d, METRIC)[0].input.contains("failed"));
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tm237fx)]
#[test]
fn a_start_shadowed_under_observe_moves_no_leg_and_is_neither_recorded_nor_counted() {
    let carried = started("builder", "builder-1-0");
    let d = turn(
        answered(
            UNIT_START,
            &start_input("builder", "builder-1-0"),
            Outcome::Shadowed,
        ),
        &carried,
        NOW,
    );
    assert_eq!(d.carry.legs, carried.legs);
    assert_eq!(d.carry.last_start, carried.last_start);
    assert!(requests(&d, METRIC).is_empty());
}

#[test_id(ty4q1fj)]
#[test]
fn a_halted_world_calls_nobody_and_says_why_once() {
    let mut s = snap(&[("builder", 3)]);
    s.world = World::Halted;
    let d = observed(&s, &observing(), NOW);
    assert!(called(&d).is_empty());
    let why = d.carry.refusal.clone().unwrap();
    assert!(why.contains("halted"), "{why}");
    assert_eq!(names(&d), [REFUSED]);
    let again = observed(
        &s,
        &Carry {
            state: State::Observing,
            ..d.carry
        },
        NOW + 1,
    );
    assert!(
        again.effects.is_empty(),
        "an unchanged refusal is not said again"
    );
}

#[test_id(tbm84r3)]
#[test]
fn a_draining_world_calls_nobody_and_says_why() {
    let mut s = snap(&[("builder", 3)]);
    s.world = World::Draining;
    let d = observed(&s, &observing(), NOW);
    assert!(called(&d).is_empty());
    assert!(d.carry.refusal.unwrap().contains("draining"));
}

#[test_id(t08ieu8)]
#[test]
fn a_paused_account_calls_nobody_and_says_why() {
    let mut s = snap(&[("builder", 3)]);
    s.capacity = Capacity::Paused;
    let d = observed(&s, &observing(), NOW);
    assert!(called(&d).is_empty());
    assert!(d.carry.refusal.unwrap().contains("out of capacity"));
}

#[test_id(tg9kv8n)]
#[test]
fn release_skew_calls_nobody_and_says_why() {
    let mut s = snap(&[("builder", 3)]);
    s.skew = Some("the current release is r2".into());
    let d = observed(&s, &observing(), NOW);
    assert!(called(&d).is_empty());
    let why = d.carry.refusal.unwrap();
    assert!(why.contains("RELEASE SKEW") && why.contains("r2"), "{why}");
}

#[test_id(tdaamjb)]
#[test]
fn a_standing_hold_keeps_its_slot_empty_while_the_band_is_over() {
    let d = observed(&held_slot(Some(band(true))), &observing(), NOW);
    assert!(called(&d).is_empty() && requests(&d, HOLD_LIFT).is_empty());
    let why = &d.carry.uncalled.as_ref().unwrap()["builder"];
    assert!(
        why.contains("overload hold h1 (slay of bead-h1) keeps 1 slot(s) empty — lifts when host/pressure clears"),
        "{why}"
    );
    assert_eq!(d.carry.holds, [hold("h1")]);
}

#[test_id(thfuhh4)]
#[test]
fn a_band_that_could_not_be_read_keeps_the_holds_and_says_why() {
    let unread = observed(
        &held_slot(Some(BandRead::Unreadable("no file".into()))),
        &observing(),
        NOW,
    );
    let why = &unread.carry.uncalled.as_ref().unwrap()["builder"];
    assert!(
        why.contains("host/pressure unreadable (no file), holds stand"),
        "{why}"
    );
    assert_eq!(unread.carry.holds, [hold("h1")]);
    let unasked = observed(&held_slot(None), &observing(), NOW);
    let why = &unasked.carry.uncalled.as_ref().unwrap()["builder"];
    assert!(why.contains("host/pressure was not read"), "{why}");
}

#[test_id(tjffip0)]
#[test]
fn a_clear_band_lifts_each_standing_hold_keyed_by_its_id_and_frees_its_slot() {
    let d = observed(&held_slot(Some(band(false))), &observing(), NOW);
    let lifts = requests(&d, HOLD_LIFT);
    assert_eq!(lifts.len(), 1);
    assert_eq!(lifts[0].key, "h1");
    let lift: HoldLift = serde_json::from_str(&lifts[0].input).unwrap();
    assert_eq!(
        (
            lift.id.as_str(),
            lift.at_ms,
            lift.band["cpu_over"].as_bool()
        ),
        ("h1", NOW, Some(false))
    );
    assert!(d.carry.holds.is_empty());
    assert_eq!(called(&d), ["builder"]);
}

#[test_id(tpio70m)]
#[test]
fn a_full_fleet_with_a_p0_express_bead_waiting_preempts_the_youngest_reactive_dwarf() {
    let mut s = snap(&[("builder", 1), ("watcher", 0)]);
    s.runes.insert(
        "watcher".into(),
        RuneCfg {
            reactive: true,
            ..RuneCfg::default()
        },
    );
    s.live_by_rune.insert("watcher".into(), 2);
    s.max_live = Some(2);
    let dwarf = |bead: &str, started_ms| LiveUnit {
        unit: format!("dwarf-watcher-{bead}"),
        rune: "watcher".into(),
        bead: bead.into(),
        started_ms,
        ..LiveUnit::default()
    };
    s.reactive_dwarves = vec![dwarf("sp-old", 1), dwarf("sp-young", 5)];
    s.urgent = Some(vec![UrgentBead {
        id: "sp-x".into(),
        p0: true,
        express: true,
    }]);
    let d = observed(&s, &observing(), NOW);
    assert_eq!(names(&d), [PREEMPT, PREEMPT_LOG, OBSERVE]);
    let preempt: Preempt = serde_json::from_str(&requests(&d, PREEMPT)[0].input).unwrap();
    assert_eq!(
        (
            preempt.rune.as_str(),
            preempt.bead.as_str(),
            preempt.express.as_str(),
            preempt.at_ms
        ),
        ("watcher", "sp-young", "sp-x", NOW)
    );
    assert_eq!(requests(&d, PREEMPT_LOG)[0].key, "sp-young:sp-x");
    assert_eq!(called(&d), ["builder"]);
}

#[test_id(tmmhg3w)]
#[test]
fn a_reactive_rune_starts_over_its_class_limit_where_a_task_rune_is_held() {
    let mut s = snap(&[("builder", 1), ("watcher", 1)]);
    let uses = |reactive| RuneCfg {
        reactive,
        uses: vec![plan::BUILD_DISK.into()],
        ..RuneCfg::default()
    };
    s.runes.insert("builder".into(), uses(false));
    s.runes.insert("watcher".into(), uses(true));
    s.live_by_rune.insert("builder".into(), 1);
    s.max_dwarves = Some(1);
    let d = observed(&s, &observing(), NOW);
    assert_eq!(called(&d), ["watcher"]);
    assert!(d.carry.uncalled.unwrap()["builder"].contains("build-disk 2 of 1 held — no backfill"));
}

#[test_id(ty7dq6v)]
#[test]
fn a_roster_left_empty_is_read_in_the_order_of_the_ready_counts_and_an_unread_count_is_not_zero() {
    let mut s = snap(&[]);
    s.ready_by_rune.insert("b".into(), None);
    s.ready_by_rune.insert("a".into(), Some(1));
    let d = observed(&s, &observing(), NOW);
    assert_eq!(called(&d), ["a"]);
    assert!(d.carry.uncalled.unwrap()["b"].contains("could not be read"));
}

#[test_id(tz7kag8)]
#[test]
fn a_unit_no_longer_live_leaves_the_units_in_flight_and_a_live_one_stays() {
    let mut carried = observing();
    for unit in ["gone", "live"] {
        carried.in_flight.insert(unit.into(), "builder".into());
        carried.legs.insert(unit.into(), Leg::Running);
    }
    let mut s = snap(&[]);
    s.live_units = vec!["live".into()];
    let d = observed(&s, &carried, NOW);
    assert_eq!(d.carry.in_flight.keys().collect::<Vec<_>>(), ["live"]);
    assert_eq!(d.carry.legs.keys().collect::<Vec<_>>(), ["live"]);
}

#[test_id(trg7wrd)]
#[test]
fn the_first_pass_with_room_stamps_when_room_began_and_a_later_one_keeps_it() {
    let s = snap(&[("builder", 1)]);
    let first = observed(&s, &observing(), NOW);
    assert_eq!(first.carry.room_since_ms, Some(NOW));
    let later = observed(
        &s,
        &Carry {
            state: State::Observing,
            ..first.carry
        },
        NOW + 2_000,
    );
    assert_eq!(later.carry.room_since_ms, Some(NOW));
    assert_eq!(later.carry.room_at_ms, Some(NOW + 2_000));
}

#[test_id(tdwthqq)]
#[test]
fn a_pass_whose_claim_answers_may_be_reused_carries_them_and_one_that_may_not_carries_none() {
    let mut s = snap(&[("builder", 0)]);
    let unread = observed(&s, &observing(), NOW);
    assert_eq!(
        (unread.carry.state, unread.carry.reading),
        (State::Idle, None)
    );
    s.read_at = Some(ReadAt {
        rev: 3,
        ..ReadAt::default()
    });
    let reading = observed(&s, &observing(), NOW).carry.reading.unwrap();
    assert_eq!(reading.at.rev, 3);
    assert_eq!(reading.ready_by_rune.get("builder"), Some(&Some(0)));
}

fn slot_world(
    builder: (u32, Option<plan::Rank>),
    batcher: (u32, u32, Option<plan::Rank>),
) -> Snapshot {
    let mut s = snap(&[("builder", 1), ("batcher", batcher.1)]);
    s.runes.insert(
        "builder".into(),
        RuneCfg {
            elastic: true,
            uses: vec![plan::BUILD_DISK.into()],
            ..RuneCfg::default()
        },
    );
    s.runes.insert(
        "batcher".into(),
        RuneCfg {
            single_flight: true,
            ..RuneCfg::default()
        },
    );
    s.live_by_rune = [("builder".into(), builder.0), ("batcher".into(), batcher.0)].into();
    s.waiting_by_rune = [("builder", builder.1), ("batcher", batcher.2)]
        .into_iter()
        .filter_map(|(r, rank)| Some((r.to_string(), waiting(None, &[rank?]))))
        .collect();
    s.max_live = Some(6);
    s.max_dwarves = Some(6);
    s
}

fn rank(express: bool, priority: i64) -> Option<plan::Rank> {
    Some(plan::Rank {
        express,
        rework: false,
        repair: false,
        priority,
    })
}

fn waiting(since: Option<i64>, ranks: &[plan::Rank]) -> plan::Waiting {
    plan::Waiting {
        since,
        ranks: ranks.to_vec(),
    }
}

#[test_id(tdkwc18)]
#[test]
fn the_last_slot_goes_to_the_builder_when_the_batcher_is_at_its_single_flight_cap() {
    let mut s = slot_world((4, rank(true, 0)), (1, 1, rank(false, 2)));
    s.max_dwarves = Some(5);
    let d = observed(&s, &observing(), NOW);
    assert_eq!(called(&d), ["builder"]);
    assert!(!d.carry.uncalled.unwrap().contains_key("builder"));
}

#[test_id(tcm9re2)]
#[test]
fn the_last_slot_goes_to_a_p0_express_builder_over_a_lower_ranked_batcher() {
    let s = slot_world((5, rank(true, 0)), (0, 2, rank(false, 2)));
    assert_eq!(called(&observed(&s, &observing(), NOW)), ["builder"]);
}

#[test_id(t2qoi6q)]
#[test]
fn the_last_slot_stays_for_a_batcher_that_ranks_at_or_above_the_builder() {
    for (batch, build) in [
        (rank(false, 0), rank(false, 2)),
        (rank(false, 2), rank(false, 2)),
    ] {
        let d = observed(&slot_world((5, build), (0, 1, batch)), &observing(), NOW);
        assert_eq!(called(&d), ["batcher"]);
        assert_eq!(
            d.carry.uncalled.unwrap().get("builder").map(String::as_str),
            Some("1 fleet slot remaining, held back — batcher has 1 ready bead(s)")
        );
    }
}

#[test_id(tjbrjwp)]
#[test]
fn the_last_slot_stays_for_the_batcher_when_a_rank_is_unread_and_says_so() {
    for (batch, build) in [(None, rank(true, 0)), (rank(false, 2), None)] {
        let d = observed(&slot_world((5, build), (0, 1, batch)), &observing(), NOW);
        assert_eq!(called(&d), ["batcher"]);
        assert!(d.carry.uncalled.unwrap()["builder"].contains("rank could not be read"));
    }
}

#[test_id(t30q0mp)]
#[test]
fn a_batcher_refused_for_capacity_does_not_keep_the_last_slot() {
    let mut s = slot_world((5, rank(true, 0)), (0, 1, rank(false, 0)));
    s.capacity_by_rune
        .insert("batcher".into(), Capacity::Paused);
    assert_eq!(called(&observed(&s, &observing(), NOW)), ["builder"]);
}

#[test_id(tbmm21e)]
#[test]
fn the_mender_is_called_with_a_p0_express_builder_item_waiting() {
    let mut s = slot_world((5, rank(true, 0)), (0, 0, None));
    s.roster.push("mender".into());
    s.ready_by_rune.insert("mender".into(), Some(1));
    s.runes.insert(
        "mender".into(),
        RuneCfg {
            reactive: true,
            ..RuneCfg::default()
        },
    );
    s.urgent = Some(vec![UrgentBead {
        id: "sp-x".into(),
        p0: true,
        express: true,
    }]);
    assert_eq!(called(&observed(&s, &observing(), NOW)), ["mender"]);
}

/// A full fleet but one slot, with one ready bead for each `(rune, reactive, since, rank)`.
fn one_slot(runes: &[(&str, bool, i64, plan::Rank)]) -> Snapshot {
    let mut s = snap(&runes.iter().map(|r| (r.0, 1)).collect::<Vec<_>>());
    for (name, reactive, since, rank) in runes {
        s.runes.insert(
            name.to_string(),
            RuneCfg {
                reactive: *reactive,
                ..RuneCfg::default()
            },
        );
        s.waiting_by_rune
            .insert(name.to_string(), waiting(Some(*since), &[*rank]));
    }
    s.other_live = 5;
    s.max_live = Some(6);
    s
}

fn p(priority: i64) -> plan::Rank {
    rank(false, priority).unwrap()
}

fn urgent_p0(id: &str) -> Option<Vec<UrgentBead>> {
    Some(vec![UrgentBead {
        id: id.into(),
        p0: true,
        express: false,
    }])
}

#[test_id(tmrmipk)]
#[test]
fn the_one_free_slot_goes_to_the_highest_ranked_reactive_rune_whatever_the_roster_order() {
    let s = one_slot(&[
        ("skuld", true, 1, p(2)),
        ("source-check", true, 3, p(0)),
        ("root-cause", true, 2, p(1)),
    ]);
    let d = observed(&s, &observing(), NOW);
    assert_eq!(called(&d), ["source-check"]);
    let why = &d.carry.uncalled.unwrap()["skuld"];
    assert!(why.contains("source-check won the slot (P0, waiting since 3)"), "{why}");
}

#[test_id(tmnhl7c)]
#[test]
fn a_planned_p1_takes_the_slot_ahead_of_a_reactive_p2() {
    let s = one_slot(&[("skuld", true, 1, p(2)), ("builder", false, 2, p(1))]);
    assert_eq!(called(&observed(&s, &observing(), NOW)), ["builder"]);
}

#[test_id(tauckw2)]
#[test]
fn between_p0s_the_longer_wait_wins_over_the_planned_rune() {
    let mut s = one_slot(&[("builder", false, 9, p(0)), ("skuld", true, 1, p(0))]);
    s.urgent = urgent_p0("sp-x");
    assert_eq!(called(&observed(&s, &observing(), NOW)), ["skuld"]);
}

#[test_id(tz67uwy)]
#[test]
fn a_planned_p0_takes_the_slot_ahead_of_a_reactive_p2_that_waited_longer() {
    let mut s = one_slot(&[("skuld", true, 1, p(2)), ("builder", false, 9, p(0))]);
    s.urgent = urgent_p0("sp-x");
    assert_eq!(called(&observed(&s, &observing(), NOW)), ["builder"]);
}

#[test_id(t4gsaz9)]
#[test]
fn equal_ranks_go_to_the_longer_wait_whichever_comes_first_in_the_roster() {
    for (first, second) in [(9, 1), (1, 9)] {
        let s = one_slot(&[("skuld", true, first, p(1)), ("root-cause", true, second, p(1))]);
        let longer = if first < second { "skuld" } else { "root-cause" };
        assert_eq!(called(&observed(&s, &observing(), NOW)), [longer]);
    }
}

#[test_id(tu4yj06)]
#[test]
fn a_single_flight_rune_with_a_live_dwarf_leaves_the_slot_to_the_next_rank() {
    let mut s = one_slot(&[("skuld", true, 1, p(0)), ("root-cause", true, 2, p(2))]);
    s.runes.get_mut("skuld").unwrap().single_flight = true;
    s.live_by_rune.insert("skuld".into(), 1);
    s.other_live = 4;
    assert_eq!(called(&observed(&s, &observing(), NOW)), ["root-cause"]);
}

#[test_id(td6sqqc)]
#[test]
fn a_planned_runes_lower_ranked_beads_do_not_ride_in_on_its_best() {
    let mut s = one_slot(&[("builder", false, 1, p(0)), ("skuld", true, 2, p(1))]);
    s.ready_by_rune.insert("builder".into(), Some(3));
    s.waiting_by_rune
        .insert("builder".into(), waiting(Some(1), &[p(0), p(2), p(2)]));
    s.other_live = 4;
    let d = observed(&s, &observing(), NOW);
    assert_eq!(called(&d), ["builder", "skuld"]);
}

#[test_id(tv2oqqz)]
#[test]
fn a_repair_outranks_a_fresh_bead_of_higher_priority() {
    let repair = plan::Rank { repair: true, ..p(2) };
    let s = one_slot(&[("skuld", true, 1, p(0)), ("root-cause", true, 2, repair)]);
    assert_eq!(called(&observed(&s, &observing(), NOW)), ["root-cause"]);
}

#[test_id(t5rt6ja)]
#[test]
fn a_planned_p0_the_urgent_read_lists_keeps_the_slot_when_no_rank_is_read() {
    let mut s = one_slot(&[("skuld", true, 1, p(2)), ("builder", false, 2, p(0))]);
    s.waiting_by_rune.clear();
    s.urgent = urgent_p0("sp-x");
    s.runes.get_mut("builder").unwrap().elastic = true;
    assert_eq!(called(&observed(&s, &observing(), NOW)), ["builder"]);
}

#[test_id(t8jqv5r)]
#[test]
fn a_builder_held_back_for_the_batcher_is_still_said_to_want_a_slot() {
    let s = slot_world((5, rank(false, 2)), (0, 1, rank(false, 0)));
    let why = observed(&s, &observing(), NOW).carry.slot_refusal.unwrap();
    assert!(why.starts_with("builder: 1 fleet slot remaining"), "{why}");
}

#[test_id(trnefov)]
#[test]
fn the_next_wake_is_the_soonest_of_a_snooze_a_capacity_pause_and_a_marker_still_to_come() {
    let mut s = snap(&[]);
    s.read_at = Some(ReadAt {
        until_s: Some(30),
        ..ReadAt::default()
    });
    s.capacity_ends_s = Some(25);
    let now = 10_000;
    assert_eq!(observed(&s, &observing(), now).next_wake_ms, Some(25_000));
    s.marker_ends_ms = vec![14_000, 40_000];
    assert_eq!(observed(&s, &observing(), now).next_wake_ms, Some(14_000));
    s.marker_ends_ms = vec![now];
    s.capacity_ends_s = Some(5);
    assert_eq!(
        observed(&s, &observing(), now).next_wake_ms,
        Some(30_000),
        "a time already reached is not a wake"
    );
}

#[test_id(twcqai2)]
#[test]
fn the_bulk_ready_lines_carry_each_runes_best_rank() {
    let r = plan::parse_waiting("builder 3 50 100:0 000:2\nbatcher 1 - 000:2\nspike 0\n");
    assert_eq!(r["builder"].ranks[0], rank(true, 0).unwrap());
    assert_eq!(r["batcher"].ranks[0], rank(false, 2).unwrap());
    assert!(!r.contains_key("spike"));
    assert_eq!((r["builder"].since, r["batcher"].since), (Some(50), None));
}

#[test_id(t0w0bgq)]
#[test]
fn a_reading_holds_only_while_its_revision_inputs_deadline_and_reader_stand() {
    let at = ReadAt {
        rev: 5,
        local: "L".into(),
        until_s: Some(100),
        reader: 42,
    };
    assert!(at.holds_for(5, "L", 99, 42));
    assert!(!at.holds_for(5, "L", 100, 42));
    assert!(!at.holds_for(6, "L", 99, 42));
    assert!(!at.holds_for(5, "M", 99, 42));
    assert!(!at.holds_for(5, "L", 99, 43));
}

#[test_id(txqj737)]
#[test]
fn a_start_the_recheck_refuses_is_not_asked_for_and_is_recorded_and_counted_failed() {
    let pending = observed(&snap(&[("builder", 1)]), &observing(), NOW).carry;
    let clear = clear_for(&["builder"]);
    let cases = [
        (
            Recheck {
                world: World::Halted,
                ..clear.clone()
            },
            "the world is Halted — not calling",
        ),
        (
            Recheck {
                world: World::Draining,
                ..clear.clone()
            },
            "the world is Draining — not calling",
        ),
        (
            Recheck {
                skew: Some("built 2 releases ago".into()),
                ..clear.clone()
            },
            "RELEASE SKEW — built 2 releases ago",
        ),
        (
            Recheck {
                capacity_by_rune: [("builder".to_string(), Capacity::Paused)].into(),
                ..clear.clone()
            },
            "the account's capacity is paused or unreadable — not calling",
        ),
        (
            Recheck {
                capacity: Capacity::Unknown,
                ..clear.clone()
            },
            "the account's capacity is paused or unreadable — not calling",
        ),
        (
            Recheck {
                runes: BTreeMap::new(),
                ..clear.clone()
            },
            "no rune in the runes",
        ),
    ];
    for (recheck, why) in cases {
        let d = rechecked(&recheck, &pending, NOW + 5);
        assert_eq!(names(&d), [METRIC], "{why}");
        assert_eq!(d.carry.state, State::Idle);
        assert!(d.carry.in_flight.is_empty() && d.carry.starting.is_empty());
        let last = d.carry.last_start.clone().unwrap();
        assert_eq!(
            (last.ok, last.detail),
            (false, Some(format!("{UNIT_START} builder: {why}")))
        );
        assert_eq!(d.carry.uncalled.as_ref().unwrap()["builder"], format!("{UNIT_START} builder: {why}"));
        assert!(requests(&d, METRIC)[0].input.contains("failed"));
        assert_eq!(d.next_wake_ms, None);
    }
}

#[test_id(t1ighyz)]
#[test]
fn a_recheck_that_could_not_read_starts_nothing_and_looks_again_a_cadence_later() {
    let pending = observed(&snap(&[("builder", 1)]), &observing(), NOW).carry;
    let d = turn(
        answered(
            OBSERVE,
            &recheck_input(&["builder"]),
            Outcome::Failed("no run dir".into()),
        ),
        &pending,
        NOW + 5,
    );
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!(d.carry.state, State::Idle);
    assert!(d.carry.starting.is_empty() && d.carry.in_flight.is_empty());
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tl2yg1t)]
#[test]
fn a_wake_while_the_starts_wait_on_the_recheck_asks_for_nothing_and_a_stray_recheck_starts_nothing()
{
    let pending = observed(&snap(&[("builder", 1)]), &observing(), NOW).carry;
    for event in [Event::Woke, heard(CALL_WANTED, "")] {
        let d = turn(event, &pending, NOW + 5);
        assert!(d.effects.is_empty(), "{:?}", d.effects);
        assert_eq!(d.carry, pending);
    }
    let d = rechecked(&clear_for(&["builder"]), &Carry::default(), NOW);
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!(d.carry, Carry::default());
}

#[test_id(t261hb7)]
#[test]
fn a_passs_observe_answered_while_the_starts_wait_on_the_recheck_is_not_taken_for_it() {
    let pending = observed(&snap(&[("builder", 1)]), &observing(), NOW).carry;
    let d = observed(&snap(&[("builder", 1)]), &pending, NOW + 5);
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!(d.carry, pending);
    let d = rechecked(&clear_for(&["builder"]), &pending, NOW + 6);
    assert_eq!(called_now(&d), ["builder"]);
}

fn disk_world(class_limit: u32, builder_live: u32) -> Snapshot {
    let mut s = snap(&[("builder", 3), ("watcher", 2)]);
    s.runes.insert(
        "builder".into(),
        RuneCfg {
            elastic: true,
            uses: vec![plan::BUILD_DISK.into()],
            ..RuneCfg::default()
        },
    );
    s.runes.insert(
        "watcher".into(),
        RuneCfg {
            reactive: true,
            uses: vec![plan::BUILD_DISK.into()],
            ..RuneCfg::default()
        },
    );
    s.live_by_rune.insert("builder".into(), builder_live);
    s.class_limits.insert(plan::BUILD_DISK.into(), class_limit);
    s.max_live = Some(9);
    s.max_dwarves = Some(9);
    s
}

#[test_id(t9ozlh2)]
#[test]
fn a_pass_records_the_room_its_calls_left_in_the_tightest_limit() {
    let mut s = disk_world(5, 1);
    s.ready_by_rune.insert("watcher".into(), Some(0));
    let d = observed(&s, &observing(), NOW);
    assert_eq!(called(&d), ["builder", "builder", "builder"]);
    assert_eq!(d.carry.open_room, Some(1));
}

#[test_id(t4kwv7d)]
#[test]
fn a_full_class_leaves_task_room_none_and_a_waiting_reactive_rune_still_counts() {
    let mut s = disk_world(1, 1);
    s.ready_by_rune.insert("watcher".into(), Some(0));
    assert_eq!(observed(&s, &observing(), NOW).carry.open_room, Some(0));
    s.ready_by_rune.insert("watcher".into(), Some(2));
    let d = observed(&s, &observing(), NOW);
    assert_eq!(called(&d), ["watcher"]);
    assert_eq!(d.carry.open_room, Some(1), "the reactive work this pass's call left waiting");
}

#[test_id(tf0ur3k)]
#[test]
fn a_refused_task_rune_a_throttle_and_a_single_flight_cap_each_close_the_room_they_hold() {
    let mut paused = disk_world(5, 1);
    paused.ready_by_rune.insert("watcher".into(), Some(0));
    paused.capacity_by_rune.insert("builder".into(), Capacity::Paused);
    let d = observed(&paused, &observing(), NOW);
    assert!(d.carry.uncalled.as_ref().unwrap().contains_key("builder"));
    assert_eq!(d.carry.open_room, Some(0), "class room is not room for work a refusal holds");

    let mut throttled = disk_world(5, 1);
    throttled.ready_by_rune.insert("watcher".into(), Some(0));
    throttled.throttle = true;
    assert_eq!(observed(&throttled, &observing(), NOW).carry.open_room, Some(0));

    let mut single = disk_world(1, 1);
    single.runes.get_mut("watcher").unwrap().single_flight = true;
    single.ready_by_rune.insert("watcher".into(), Some(3));
    single.live_by_rune.insert("watcher".into(), 1);
    assert_eq!(observed(&single, &observing(), NOW).carry.open_room, Some(0));
}

#[test_id(tqijptj)]
#[test]
fn a_start_refusal_is_said_once_with_its_full_text_and_a_refused_rune_is_not_called() {
    let refusal = Refusal {
        kind: Kind::SignIn,
        rune: "builder".into(),
        input: "accounts/builder".into(),
        text: "builder: no sign-in in /accounts/builder. Fix: sign in".into(),
    };
    let mut s = snap(&[("builder", 3), ("scribe", 1)]);
    s.start_refusals = vec![refusal.clone()];
    let first = observed(&s, &observing(), NOW);
    assert_eq!(called(&first), ["scribe"]);
    let said: Vec<_> = first
        .effects
        .iter()
        .filter_map(|e| match e {
            Effect::Emit { tag, body, .. } if tag == START_REFUSED => Some(body.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(said, std::slice::from_ref(&refusal.text));
    let again = observed(
        &s,
        &Carry {
            state: State::Observing,
            ..first.carry
        },
        NOW + 1,
    );
    assert!(
        again
            .effects
            .iter()
            .all(|e| !matches!(e, Effect::Emit { tag, .. } if tag == START_REFUSED)),
        "said again"
    );
}

#[test_id(tnr7m3q)]
#[test]
fn a_rune_is_called_no_more_than_its_sign_ins_carry_and_running_out_is_said_once() {
    let mut s = snap(&[("builder", 5), ("scribe", 1)]);
    s.sign_in_room = [("builder".to_string(), 2)].into();
    let calls = |d: &Decision<Carry>| called(d).iter().filter(|r| *r == "builder").count();
    assert_eq!(calls(&observed(&s, &observing(), NOW)), 2);

    s.sign_in_room = [("builder".to_string(), 0)].into();
    let said = |d: &Decision<Carry>| {
        d.effects
            .iter()
            .filter(|e| matches!(e, Effect::Emit { tag, .. } if tag == REFUSED))
            .count()
    };
    let first = observed(&s, &observing(), NOW);
    assert_eq!((calls(&first), said(&first)), (0, 1));
    assert_eq!(first.next_wake_ms, Some(NOW + CADENCE_MS));
    let carry = Carry {
        state: State::Observing,
        ..first.carry
    };
    assert_eq!(said(&observed(&s, &carry, NOW + CADENCE_MS)), 0, "said again");
}

#[test_id(tt85rb3)]
#[test]
fn a_repository_refusal_is_said_but_withholds_no_rune_for_the_claim_does() {
    let mut s = snap(&[("builder", 2)]);
    s.start_refusals = vec![Refusal {
        kind: Kind::Repo,
        rune: "builder".into(),
        input: "ghost".into(),
        text: "builder: names repo:ghost".into(),
    }];
    let d = observed(&s, &observing(), NOW);
    assert!(called(&d).contains(&"builder".to_string()));
}

fn split_dwarf(rune: &str, bead: &str, directed: Directed) -> LiveUnit {
    LiveUnit {
        unit: format!("dwarf-{rune}-{bead}"),
        rune: rune.into(),
        bead: bead.into(),
        record_unit: match directed {
            Directed::Unrecorded => String::new(),
            _ => format!("unit-{bead}"),
        },
        directed,
        ..LiveUnit::default()
    }
}

fn directed_by_concierge() -> Directed {
    Directed::Yes(unit_model::fleet::Direction {
        by: "concierge".into(),
        reason: "r".into(),
    })
}

fn class(count: u32, beads: &[&str]) -> unit_model::fleet::Class {
    unit_model::fleet::Class {
        count,
        beads: beads.iter().map(|b| b.to_string()).collect(),
    }
}

fn split_snap() -> Snapshot {
    let mut s = snap(&[("builder", 0), ("watcher", 0)]);
    s.runes.insert(
        "watcher".into(),
        RuneCfg {
            reactive: true,
            ..RuneCfg::default()
        },
    );
    s.live_by_rune = [("builder".to_string(), 4), ("watcher".to_string(), 2)].into();
    s.other_live = 1;
    s.live_dwarves = vec![
        split_dwarf("builder", "a", Directed::No),
        split_dwarf("builder", "b", Directed::No),
        split_dwarf("builder", "c", directed_by_concierge()),
        split_dwarf("watcher", "d", Directed::No),
        split_dwarf("watcher", "e", directed_by_concierge()),
    ];
    s.counted_units = ["a", "b", "c", "d", "e"]
        .iter()
        .map(|b| format!("unit-{b}"))
        .collect();
    s
}

#[test_id(twyq4zz)]
#[test]
fn a_pass_puts_each_dwarf_the_ceiling_counted_into_one_class() {
    let s = split_snap();
    let split = observed(&s, &observing(), NOW).carry.split.unwrap();
    assert_eq!(split.at_ms, NOW);
    assert_eq!(split.pool, class(2, &["a", "b"]));
    assert_eq!(split.directed, class(2, &["c", "e"]));
    assert_eq!(split.lane, class(1, &["d"]));
    assert_eq!(split.other, class(1, &[]));
    assert_eq!(split.unrecorded, class(1, &[]));
    assert_eq!(split.total(), s.live_by_rune.values().sum::<u32>() + 1);
}

#[test_id(tcendg4)]
#[test]
fn a_record_the_unit_listing_did_not_count_is_in_no_class() {
    let mut s = split_snap();
    s.live_dwarves
        .insert(0, split_dwarf("builder", "stale", Directed::No));
    s.live_by_rune.insert("builder".into(), 4);
    let split = observed(&s, &observing(), NOW).carry.split.unwrap();
    assert_eq!(split.pool, class(2, &["a", "b"]));
    assert_eq!(split.directed, class(2, &["c", "e"]));
    assert_eq!(split.unrecorded, class(1, &[]));
    assert_eq!(split.total(), 4 + 2 + 1);
}

#[test_id(tt7sh80)]
#[test]
fn a_dwarf_with_no_bead_is_counted_and_not_named_and_an_unrecorded_one_is_named_from_its_pidfile() {
    let mut s = split_snap();
    s.live_by_rune = [("watcher".to_string(), 2), ("builder".to_string(), 1)].into();
    s.live_dwarves = vec![split_dwarf("builder", "old", Directed::Unrecorded)];
    let mut sweep = split_dwarf("watcher", "", Directed::No);
    sweep.record_unit = "unit-sweep".into();
    s.unplanned_dwarves = vec![
        sweep,
        split_dwarf("stranger", "x", Directed::No),
        split_dwarf("stranger", "y", directed_by_concierge()),
    ];
    s.other_live = 3;
    s.counted_units = ["unit-sweep", "unit-x", "unit-y"].map(String::from).into();
    let split = observed(&s, &observing(), NOW).carry.split.unwrap();
    assert_eq!(split.lane, class(1, &[]));
    assert_eq!(split.other, class(2, &["x"]));
    assert_eq!(split.directed, class(1, &["y"]));
    assert_eq!(split.unrecorded, class(2, &["old"]));
}

#[test_id(t506m9a)]
#[test]
fn items_the_claim_view_marks_are_published_again_one_call_at_a_time_and_a_failure_is_said() {
    let woke_at = |carried: &Carry, now_ms: u64, ids: &[String], rev: u64| {
        let beads: Vec<_> = ids
            .iter()
            .map(|id| serde_json::json!({"bead_id": id, "republish": rev}))
            .chain([serde_json::json!({"bead_id": "sp-fine"})])
            .collect();
        let view = serde_json::json!({"rev": 4, "beads": beads}).to_string();
        let facts = Facts {
            reads: [(CLAIMABLE.to_string(), view)].into(),
            ..Facts::default()
        };
        Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms,
            facts: Ok(&facts),
            delivered: &[],
            carried,
            config: &config(),
        })
    };
    let woke = |carried: &Carry, now_ms: u64, ids: &[String]| woke_at(carried, now_ms, ids, 3);
    let named = |d: &Decision<Carry>| {
        d.effects.iter().find_map(|e| match e {
            Effect::Request(r) if r.name == decider::STORE_CALL => {
                Some((r.input.clone(), decider::store_argv(&r.input).unwrap()))
            }
            _ => None,
        })
    };
    let answer = |carried: &Carry, input: &str, outcome: Outcome| {
        turn(answered(decider::STORE_CALL, input, outcome), carried, NOW)
    };
    let two = ["sp-a".to_string(), "sp-c".to_string()];
    let first = woke(&Carry::default(), NOW, &two);
    let (input, argv) = named(&first).expect("a call");
    assert_eq!(argv, [REPUBLISH, "--changed", "sp-a,sp-c"]);
    assert!(named(&woke(&Carry::default(), NOW, &[])).is_none());

    let again = Carry {
        state: State::Idle,
        ..first.carry.clone()
    };
    assert!(named(&woke(&again, NOW + 1, &two)).is_none(), "one at a time");
    assert!(named(&woke(&again, NOW + REPUBLISH_DEADLINE_MS, &two)).is_some());

    let failed = answer(&again, &input, Outcome::Failed("no store".into()));
    let said = |d: &Decision<Carry>| {
        d.effects
            .iter()
            .any(|e| matches!(e, Effect::Emit { tag, body, .. } if tag == PUBLISH_FAILED && body.contains("no store")))
    };
    assert!(said(&failed));
    assert!(!said(&answer(&failed.carry, &input, Outcome::Failed("no store".into()))));
    assert!(named(&woke(&failed.carry, NOW + 1, &two)).is_some());

    let many: Vec<String> = (0..=MOST_REPUBLISHED).map(|n| format!("sp-{n:03}")).collect();
    let full = woke(&Carry::default(), NOW, &many);
    let (input, argv) = named(&full).expect("a call");
    assert_eq!(argv[2].split(',').count(), MOST_REPUBLISHED);
    let done = answer(&full.carry, &input, Outcome::Succeeded("1".into()));
    let idle = |carry: Carry| Carry {
        state: State::Idle,
        ..carry
    };
    let rest = woke(&idle(done.carry), NOW + 1, &many);
    let (input, argv) = named(&rest).expect("a call");
    assert_eq!(argv[2], "sp-100", "those already asked are not asked again");
    let all = idle(answer(&rest.carry, &input, Outcome::Succeeded("1".into())).carry);
    assert!(named(&woke(&all, NOW + 2, &many)).is_none(), "nothing changed");
    assert!(named(&woke_at(&all, NOW + 2, &many, 4)).is_some(), "judged anew");
}
