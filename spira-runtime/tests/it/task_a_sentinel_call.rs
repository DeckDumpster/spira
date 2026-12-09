//! Acceptance T1–T6 for `sentinel-call`, instantiated from its contract
//! (`wiki/projects/spira/designs/tasks/sentinel-call.md`, Acceptance) on `TaskRig`. T6 runs two
//! virtual days (the contract asks seven, with scripted dwarf `unit.ran`).

use std::collections::BTreeMap;

use runtime::event::EventKind;

spira_runtime::family_a_acceptance! {
    module: sentinel_call,
    registration: SentinelCall::new(BTreeMap::new()).registration(),
    tick: EventKind::new(TICK, ""),
    test_ids: [ #[test_id(tz5bey6)] #[test_id(tfbp8ns)] #[test_id(t90bmai)] #[test_id(taxxc64)] #[test_id(tafwsk4)] ],
}

/// The contract's idle fixture: world running, every rune `ready=0`.
fn idle() -> Snapshot {
    Snapshot {
        ready_by_rune: [
            ("builder".to_string(), Some(0)),
            ("ops".to_string(), Some(0)),
        ]
        .into(),
        max_live: Some(4),
        express_ready: Some(0),
        ..Snapshot::default()
    }
}

/// Two builder beads ready, nothing live, room under the fleet ceiling.
fn busy() -> Snapshot {
    Snapshot {
        ready_by_rune: [
            ("builder".to_string(), Some(2)),
            ("ops".to_string(), Some(0)),
        ]
        .into(),
        ..idle()
    }
}

fn starts(acts: &[Act]) -> usize {
    acts.iter().filter(|a| a.effect == UNIT_START).count()
}

#[test_id(tfhk46h)]
#[test]
fn t3_every_row_of_the_state_table_is_taken() {
    for (from, on, to) in TABLE {
        assert_eq!(step(*from, *on), Ok(*to), "{from:?} × {on:?}");
    }
    for (from, on, to) in LEG_TABLE {
        assert_eq!(step_leg(*from, *on), Ok(*to), "{from:?} × {on:?}");
    }
}

#[test_id(tk3pr0s)]
#[test]
fn t3_a_foreign_unit_ran_in_idle_is_ignored_and_starting_x_tick_is_refused_naming_starting() {
    assert_eq!(step(State::Idle, Trigger::UnitRanForeign), Ok(State::Idle));
    let refused = step(State::Starting, Trigger::Tick).expect_err("starting × tick is illegal");
    assert!(refused.to_lowercase().contains("starting"), "{refused}");
}

#[test_id(tfw6apz)]
#[test]
fn t3_the_recorded_carry_is_the_carry_read() {
    let mut r = rig(1, busy());
    again(&mut r, 1);
    kit::assert_unpoisoned(&r, STREAM);
    let recorded: Carry = serde_json::from_str(&carried_body(&r)).unwrap();
    let read: ObserveIn = serde_json::from_str(
        &r.requested()
            .iter()
            .rev()
            .find(|q| q.name == OBSERVE)
            .expect("observe was never asked")
            .input,
    )
    .unwrap();
    // A start answered after the last observe moves last_start past what that observe read.
    assert_eq!(
        Carry {
            last_start: None,
            ..read.carry
        },
        Carry {
            last_start: None,
            ..recorded
        }
    );
}

/// `call::tests` (`call.rs:964`): throttled with one express bead ready and 5 free grants 1, not 5.
#[test_id(tdq968r)]
#[test]
fn t5_throttled_with_one_express_bead_grants_one_slot_not_the_pool() {
    let snap = Snapshot {
        throttle: true,
        express_ready: Some(1),
        max_live: Some(5),
        ready_by_rune: [("builder".to_string(), Some(5))].into(),
        ..idle()
    };
    assert_eq!(starts(&decide(&Carry::default(), &snap).1), 1);
}

/// `call_rune`'s gates (`call.rs:577-675`): a halted world, a skew, or paused capacity call nobody.
#[test_id(t1a1kca)]
#[test]
fn t5_a_closed_gate_calls_nobody() {
    for snap in [
        Snapshot {
            world: World::Halted,
            ..busy()
        },
        Snapshot {
            skew: Some("release skew".into()),
            ..busy()
        },
        Snapshot {
            capacity: Capacity::Paused,
            ..busy()
        },
    ] {
        assert_eq!(starts(&decide(&Carry::default(), &snap).1), 0, "{snap:?}");
    }
}

/// `ck7_pool` (`call.rs:981`): live at the fleet ceiling floors the pool at 0; an open fleet
/// calls the ready rune and carries each started unit in flight.
#[test_id(tyr6eyx)]
#[test]
fn t5_a_full_fleet_calls_nobody_and_an_open_one_calls_the_ready_rune() {
    let full = Snapshot {
        live_by_rune: [("builder".to_string(), 4)].into(),
        ..busy()
    };
    assert_eq!(starts(&decide(&Carry::default(), &full).1), 0);
    let (carry, acts) = decide(&Carry::default(), &busy());
    assert!(
        starts(&acts) >= 1
            && acts
                .iter()
                .any(|a| a.effect == UNIT_START && a.input.contains("builder")),
        "{acts:?}"
    );
    assert_eq!(
        carry.in_flight.len(),
        starts(&acts),
        "every started unit is carried in flight"
    );
}

/// A dwarf call starts under `call_argv`'s properties: no time bound, no IO class or weight,
/// and no `ExecStopPost` re-exec.
#[test_id(tqbn2oy)]
#[test]
fn t5_a_dwarf_call_carries_call_argvs_properties() {
    let p = runtime::units::dwarf_props("3600", 20).unwrap();
    assert_eq!(
        p,
        runtime::units::UnitProps {
            cpu_weight: Some(20),
            ..Default::default()
        }
    );
    assert!(
        p.exec_stop_post.is_empty(),
        "the --call-only re-exec is retired"
    );
    assert!(
        runtime::units::dwarf_props("soon", 20).is_err(),
        "a timeout that is not seconds refuses"
    );
}

// ---------------------------------------------------------------------------------------------
// sp-bpnmzg: the fleet ceiling counts every dwarf the scheduler starts.

use std::sync::Arc;

use runtime::ports::{Clock, VirtualClock};
use runtime::units::{self, Exit, ScriptedUnits, StartSpec, UnitFacts, UnitSpec, UnitState, Units};

/// A unit manager whose `sentinel-call` units run an hour, on a virtual clock at `now`.
fn manager(now: u64) -> (Arc<VirtualClock>, ScriptedUnits) {
    let clock = Arc::new(VirtualClock::new(now));
    let u = ScriptedUnits::new(clock.clone());
    u.script(NAME, 3_600_000, Exit::Code(0));
    (clock, u)
}

/// Each `unit_start` act started as `unit_start` starts it: a `unit.start` of the act's key
/// under this task, with the dwarf's properties.
fn start_all(u: &ScriptedUnits, acts: &[Act]) -> usize {
    let mut n = 0;
    for a in acts.iter().filter(|a| a.effect == UNIT_START) {
        let start: Start = serde_json::from_str(&a.input).unwrap();
        let unit = UnitSpec {
            task: NAME.into(),
            key: start.key,
            argv: vec!["rel/bin/dwarf".into(), start.rune],
            env: vec![],
            cwd: None,
        };
        let spec = StartSpec {
            unit,
            props: runtime::units::dwarf_props("3600", 20).unwrap(),
        };
        units::effect(u, units::UNIT_START, &serde_json::to_string(&spec).unwrap()).unwrap();
        n += 1;
    }
    n
}

/// Ten builder beads ready, a builder is not single-flight, and the fleet ceiling is 4.
fn crowded(f: &Fleet, now_ms: u64) -> Snapshot {
    Snapshot {
        ready_by_rune: [("builder".to_string(), Some(10))].into(),
        runes: [("builder".to_string(), RuneCfg::default())].into(),
        roster: vec!["builder".into()],
        max_live: Some(4),
        live_by_rune: f.live_by_rune.clone(),
        other_live: f.other_live,
        live_units: f.live_units.clone(),
        now_ms,
        ..idle()
    }
}

/// The bead's first acceptance: with 4 dwarves started by `unit_start` live, the next tick
/// launches none. Ticks a minute apart, each reading the fleet back from the unit manager.
#[test_id(tu3ry36)]
#[test]
fn sp_bpnmzg_four_live_dwarves_started_by_unit_start_hold_the_next_tick_at_none() {
    let (clock, u) = manager(1_000_000);
    let roster = vec!["builder".to_string()];
    let (mut carry, mut started, mut last) = (Carry::default(), 0, usize::MAX);
    for _ in 0..4 {
        clock.advance(60_000);
        let f = fleet(&u, &roster, &|r: &str| r.to_string()).unwrap();
        let (next, acts) = decide(&carry, &crowded(&f, clock.now_ms()));
        last = start_all(&u, &acts);
        started += last;
        carry = next;
    }
    let f = fleet(&u, &roster, &|r: &str| r.to_string()).unwrap();
    assert_eq!(
        f.total(),
        4,
        "the fleet read back counts the dwarves unit_start started: {f:?}; names {:?}",
        u.list("*")
            .unwrap()
            .iter()
            .map(|d| d.name.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        (started, last),
        (4, 0),
        "4 started under a ceiling of 4, and the tick after launches none"
    );
}

/// The bead's second acceptance: dwarves.sh's count and sentinel-call's count agree on the
/// same unit list — dwarves started by the scheduler and by name, live and ended, beside units
/// that are no dwarf at all.
#[test_id(trd0ueu)]
#[test]
fn sp_bpnmzg_dwarves_sh_and_sentinel_call_count_the_same_units() {
    let (_clock, u) = manager(1_000_000);
    for key in ["builder-1000-0", "builder-1000-1", "ops-1000-0"] {
        let unit = UnitSpec {
            task: NAME.into(),
            key: key.into(),
            argv: vec!["rel/bin/dwarf".into()],
            env: vec![],
            cwd: None,
        };
        u.start(&unit).unwrap();
    }
    let facts = |state| UnitFacts {
        state,
        main_pid: Some(7),
        exit: None,
        since_ms: Some(1),
    };
    u.install(
        "spira-dwarf-builder-1794006550.service",
        facts(UnitState::Active),
    );
    u.install(
        "spira-dwarf-czar-escape-1794006551.service",
        facts(UnitState::Activating),
    );
    u.install(
        "spira-dwarf-builder-1794000000.service",
        facts(UnitState::Failed),
    );
    u.install(
        &units::unit_name(NAME, "builder-900-0").unwrap(),
        facts(UnitState::Inactive),
    );
    u.install(
        &units::unit_name("czar-pass", "r7").unwrap(),
        facts(UnitState::Active),
    );
    u.install("spira-runtime.service", facts(UnitState::Active));

    assert_eq!(
        NAME,
        units::DWARF_TASK,
        "the dwarf set names this task's units"
    );
    let roster = vec!["builder".to_string(), "ops".to_string()];
    let call = fleet(&u, &roster, &|r: &str| r.to_string())
        .unwrap()
        .total() as usize;

    // What `systemctl --user list-units <globs> --no-legend` prints for the same units.
    let word = |s: UnitState| match s {
        UnitState::Active => "active running",
        UnitState::Activating => "activating start",
        UnitState::Deactivating => "deactivating stop",
        UnitState::Failed => "failed failed",
        _ => "inactive dead",
    };
    let globs = spira_world::sysctl::dwarf_globs();
    let lines: Vec<String> = u
        .list("*")
        .unwrap()
        .into_iter()
        .filter(|d| globs.iter().any(|g| units::glob_match(g, &d.name)))
        .map(|d| format!("{} loaded {} dwarf", d.name, word(d.state)))
        .collect();
    let sh = spira_world::sysctl::count_live_dwarves(&lines);

    assert_eq!((sh, call), (5, 5), "dwarves.sh {sh} and sentinel-call {call} must both count the 5 live dwarves (3 scheduler-started, 2 by name)");
}

/// A dwarf directed onto a named bead holds a slot while it lives: four pooled builders and one
/// directed one fill a ceiling of five, so the scheduler calls nobody, and the slot returns when it exits.
#[test_id(t3clhmx)]
#[test]
fn sp_ljgmia_a_directed_dwarf_takes_a_slot_in_the_fleet_ceiling() {
    let (_clock, u) = manager(1_000_000);
    let facts = |state| UnitFacts {
        state,
        main_pid: Some(7),
        exit: None,
        since_ms: Some(1),
    };
    let roster = vec!["builder".to_string()];
    for i in 0..4 {
        u.install(
            &format!("spira-dwarf-builder-{}.service", 1794006550 + i),
            facts(UnitState::Active),
        );
    }
    let directed = format!(
        "{}.service",
        units::directed_unit_stem("builder", 1794006560)
    );
    u.install(&directed, facts(UnitState::Active));
    let call = |u: &ScriptedUnits| {
        let f = fleet(u, &roster, &|r: &str| r.to_string()).unwrap();
        let snap = Snapshot {
            live_by_rune: f.live_by_rune.clone(),
            max_live: Some(5),
            ..busy()
        };
        (f.total(), starts(&decide(&Carry::default(), &snap).1))
    };
    assert_eq!(
        call(&u),
        (5, 0),
        "four pooled and one directed fill a ceiling of five"
    );
    assert_eq!(
        fleet(&u, &roster, &|r: &str| r.to_string())
            .unwrap()
            .live_by_rune
            .get("builder"),
        Some(&5),
        "the directed unit is attributed to its rune"
    );

    u.install(&directed, facts(UnitState::Inactive));
    assert_eq!(
        call(&u).0,
        4,
        "the slot comes back when the directed dwarf exits"
    );
}

/// A manager whose full listing is refused: only names and states can be read from it.
struct StatesOnly(Vec<(String, UnitState)>);

impl Units for StatesOnly {
    fn start(&self, _: &UnitSpec) -> runtime::Result<units::UnitHandle> {
        unimplemented!()
    }
    fn stop(&self, _: &units::UnitHandle) -> runtime::Result<()> {
        unimplemented!()
    }
    fn restart(&self, _: &units::UnitHandle) -> runtime::Result<()> {
        unimplemented!()
    }
    fn facts(&self, _: &units::UnitHandle) -> runtime::Result<UnitFacts> {
        unimplemented!()
    }
    fn live_states(&self, glob: &str) -> runtime::Result<Vec<(String, UnitState)>> {
        Ok(self
            .0
            .iter()
            .filter(|(n, _)| units::glob_match(glob, n))
            .cloned()
            .collect())
    }
}

#[test_id(tclk1sw)]
#[test]
fn the_fleet_is_counted_from_unit_names_and_states_alone() {
    let ours = units::unit_name(NAME, "builder-1000-0").unwrap();
    let u = StatesOnly(vec![
        (ours.clone(), UnitState::Active),
        (
            "spira-dwarf-ops-1794006550.service".into(),
            UnitState::Activating,
        ),
        (
            "spira-dwarf-builder-1794000000.service".into(),
            UnitState::Failed,
        ),
    ]);
    let f = fleet(&u, &["builder".to_string()], &|r: &str| r.to_string()).unwrap();
    assert_eq!(
        f,
        Fleet {
            live_by_rune: [("builder".to_string(), 1)].into(),
            other_live: 1,
            live_units: vec![ours]
        }
    );
}

fn at_work() -> TaskRig {
    let mut r = rig(1, busy());
    r.advance(60_000).unwrap();
    r
}

#[test_id(tmoblyk)]
#[test]
fn the_carry_is_kept_as_rows_and_not_as_one_whole_row() {
    kit::assert_kept_as_rows(&at_work(), NAME);
}

#[test_id(tfroq15)]
#[test]
fn a_boot_repeats_no_side_effect_and_misses_none() {
    kit::assert_boot_matches_but_for(
        &["room_at_ms"],
        at_work,
        registration,
        STREAM,
        EventKind::new(TICK, ""),
    );
}

#[test_id(t6bjbn9)]
#[test]
fn a_started_builders_metric_rides_as_a_probe_and_is_not_journaled() {
    let r = at_work();
    let metrics: Vec<_> = r.requested().iter().filter(|q| q.name == METRIC).collect();
    assert!(
        !metrics.is_empty(),
        "no unit start was answered: {:?}",
        r.requested()
    );
    assert!(metrics.iter().all(|q| !q.journaled), "{metrics:?}");
    assert!(
        r.requested()
            .iter()
            .any(|q| q.name == UNIT_START && q.journaled),
        "the start itself stays journaled"
    );
}

// ---------------------------------------------------------------------------------------------
// sp-kyniae: the carry says since when a task slot has been open.

#[test_id(t9m8uqx)]
#[test]
fn the_carry_keeps_room_since_across_passes_with_room_and_a_full_pass_clears_it() {
    let open = |now_ms| Snapshot { now_ms, ..busy() };
    let (first, _) = decide(&Carry::default(), &open(1_000));
    assert_eq!(
        (first.room_since_ms, first.room_at_ms),
        (Some(1_000), Some(1_000))
    );
    let (second, _) = decide(&first, &open(61_000));
    assert_eq!(
        (second.room_since_ms, second.room_at_ms),
        (Some(1_000), Some(61_000))
    );
    let full = Snapshot {
        now_ms: 121_000,
        live_by_rune: [("builder".to_string(), 4)].into(),
        ..busy()
    };
    let (third, _) = decide(&second, &full);
    assert_eq!(
        (third.room_since_ms, third.room_at_ms),
        (None, Some(121_000))
    );
}

// ---------------------------------------------------------------------------------------------
// sp-ss0j5e: an overload slay holds its slot empty until host/pressure clears.

mod overload_holds {
    use super::*;
    use spira_config::holds::{Band, BandRead, Hold};

    fn hold(bead: &str) -> Hold {
        Hold::overload("concierge", bead, 1_796_411_880_000)
    }

    fn band(cpu_over: bool, io_over: bool) -> Option<BandRead> {
        Some(BandRead::Band(Band {
            cpu: 1.0,
            io: if io_over { 45.0 } else { 2.0 },
            cpu_over,
            io_over,
            at: 1_796_411_900,
            ..Band::default()
        }))
    }

    /// A pool of four builder slots with `live` taken, five builder beads ready, a roomy fleet ceiling.
    fn pool(live: u32, holds: Vec<Hold>, band: Option<BandRead>) -> Snapshot {
        Snapshot {
            roster: vec!["builder".into()],
            runes: shipped_runes(&["builder"]),
            live_by_rune: [("builder".to_string(), live)].into(),
            ready_by_rune: [("builder".to_string(), Some(5))].into(),
            max_dwarves: Some(4),
            max_live: Some(40),
            urgent: Some(vec![]),
            express_ready: Some(0),
            holds,
            band,
            ..Snapshot::default()
        }
    }

    fn lifts(acts: &[Act]) -> Vec<&str> {
        acts.iter()
            .filter(|a| a.effect == HOLD_LIFT)
            .map(|a| a.key.as_str())
            .collect()
    }

    #[test_id(tm1is7o)]
    #[test]
    fn a_hold_keeps_the_freed_slot_empty_while_pressure_is_over_and_lifts_when_it_clears() {
        let h = hold("sp-r084gb");
        let (next, acts) = decide(
            &Carry::default(),
            &pool(3, vec![h.clone()], band(false, true)),
        );
        assert_eq!(starts(&acts), 0, "{acts:?}");
        assert!(lifts(&acts).is_empty());
        let why = &next.uncalled.unwrap()["builder"];
        assert!(why.contains(&h.id) && why.contains("sp-r084gb"), "{why}");
        let (_, acts) = decide(
            &Carry::default(),
            &pool(3, vec![h.clone()], band(false, false)),
        );
        assert_eq!(starts(&acts), 1, "{acts:?}");
        assert_eq!(lifts(&acts), [h.id.as_str()]);
        let lift: HoldLift =
            serde_json::from_str(&acts.iter().find(|a| a.effect == HOLD_LIFT).unwrap().input)
                .unwrap();
        assert_eq!(
            (lift.id, lift.band.io_over),
            (h.id, false),
            "the lift records the reading that cleared it"
        );
    }

    #[test_id(t76kxjg)]
    #[test]
    fn a_hold_stands_while_either_cpu_or_io_is_over() {
        for (cpu, io) in [(true, false), (false, true), (true, true)] {
            let (_, acts) = decide(
                &Carry::default(),
                &pool(3, vec![hold("sp-a")], band(cpu, io)),
            );
            assert_eq!(
                (starts(&acts), lifts(&acts).len()),
                (0, 0),
                "cpu_over={cpu} io_over={io}"
            );
        }
    }

    #[test_id(t4o9jjf)]
    #[test]
    fn each_hold_takes_one_more_slot_and_the_unheld_slots_still_fill() {
        let two = vec![hold("sp-a"), hold("sp-b")];
        assert_eq!(
            starts(&decide(&Carry::default(), &pool(2, two.clone(), band(false, true))).1),
            0
        );
        assert_eq!(
            starts(
                &decide(
                    &Carry::default(),
                    &pool(2, two[..1].to_vec(), band(false, true))
                )
                .1
            ),
            1
        );
        assert_eq!(
            starts(&decide(&Carry::default(), &pool(0, two, band(false, true))).1),
            2,
            "four slots less two holds"
        );
    }

    #[test_id(tl0q7s2)]
    #[test]
    fn the_fleet_ceiling_loses_a_slot_to_a_hold_for_a_task_rune() {
        let snap = Snapshot {
            max_dwarves: None,
            max_live: Some(4),
            ..pool(3, vec![hold("sp-a")], band(false, true))
        };
        let (next, acts) = decide(&Carry::default(), &snap);
        assert_eq!(starts(&acts), 0);
        assert!(next.uncalled.unwrap()["builder"].contains("overload hold"));
        assert_eq!(
            next.task_limit.map(|t| (t.name, t.limit)),
            Some(("ceiling".to_string(), 3))
        );
    }

    #[test_id(tyryl4m)]
    #[test]
    fn a_band_that_cannot_be_read_leaves_every_hold_standing_and_says_why() {
        let h = hold("sp-a");
        let unread = Some(BandRead::Unreadable(
            "pressure-band.json: no such file".into(),
        ));
        for band in [unread, None] {
            let (next, acts) = decide(&Carry::default(), &pool(3, vec![h.clone()], band.clone()));
            assert_eq!((starts(&acts), lifts(&acts).len()), (0, 0), "{band:?}");
            let why = &next.uncalled.unwrap()["builder"];
            assert!(
                why.contains(&h.id) && why.contains("unreadable") || why.contains("not read"),
                "{why}"
            );
        }
        assert_eq!(
            starts(&decide(&Carry::default(), &pool(3, vec![], None)).1),
            1,
            "with no hold the band is not asked"
        );
    }

    #[test_id(twqg5na)]
    #[test]
    fn a_reactive_rune_starts_as_it_does_today_while_a_hold_stands() {
        let roster = ["builder", "mender", "skuld"];
        let urgent = [
            vec![],
            vec![UrgentBead {
                id: "sp-p0".into(),
                p0: true,
                express: true,
            }],
        ];
        for urgent in urgent {
            let snap = Snapshot {
                roster: roster.iter().map(|n| n.to_string()).collect(),
                runes: shipped_runes(&roster),
                live_by_rune: [("builder".to_string(), 3)].into(),
                ready_by_rune: [
                    ("builder".to_string(), Some(4)),
                    ("mender".to_string(), Some(1)),
                    ("skuld".to_string(), Some(1)),
                ]
                .into(),
                max_dwarves: Some(4),
                max_live: Some(40),
                urgent: Some(urgent),
                express_ready: Some(0),
                holds: vec![hold("sp-a")],
                band: band(false, true),
                ..Snapshot::default()
            };
            let ran = |snap: &Snapshot| -> Vec<String> {
                decide(&Carry::default(), snap)
                    .1
                    .iter()
                    .filter(|a| a.effect == UNIT_START || a.effect == PREEMPT)
                    .map(|a| a.input.clone())
                    .collect()
            };
            let held = ran(&snap);
            assert!(
                held.iter().any(|s| s.contains("\"rune\":\"skuld\"")),
                "{held:?}"
            );
            assert!(
                held.iter().all(|s| !s.contains("\"rune\":\"builder\"")),
                "no builder takes the held slot: {held:?}"
            );
            let unheld = ran(&Snapshot {
                holds: vec![],
                band: None,
                live_by_rune: [("builder".to_string(), 4)].into(),
                ..snap
            });
            assert_eq!(
                held.iter()
                    .filter(|s| !s.contains("\"rune\":\"builder\""))
                    .collect::<Vec<_>>(),
                unheld.iter().collect::<Vec<_>>(),
                "the reactive runes start as with the pool full and no hold"
            );
        }
    }

    #[test_id(tma6cut)]
    #[test]
    fn the_lift_effects_publish_empty_on_the_topic_of_what_they_lift() {
        let broker = testkit::broker::Broker::up();
        let socket = broker.socket().to_path_buf();
        let run = testkit::TempDir::new("lift-topics");
        let h = hold("sp-a");
        spira_config::holds::place(run.path(), &h).unwrap();
        let stop = spira_config::scoped_stop::pause_repo(
            run.path(),
            "fixrepo",
            &["rounds".to_string()],
            "ci",
            "red",
            "fixed",
            5,
        )
        .unwrap();
        let topics = [format!("stop/{}", h.id), "stop/fixrepo".to_string()];
        testkit::broker::retain(&socket, &topics.clone().map(|t| (t, "{}".into())));
        let dial = spira_runtime::compose::Dial::new(move |name| {
            let mut options = spira_pub::Options::new(
                &socket,
                std::sync::Arc::new(ports::VirtualClock::new(0)),
                Box::new(ports::SeededRng::new(1)),
            );
            options.connect_deadline = std::time::Duration::from_secs(3600);
            spira_pub::Publisher::with(name, options)
        });
        let e = spira_runtime::Effects {
            dial: dial.clone(),
            world: spira_runtime::world::World {
                run_dir: run.path().to_path_buf(),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(broker.retained("stop/#").len(), 2, "positive control");
        let lift = spira_runtime::tasks::a::sentinel_call::HoldLift {
            id: h.id.clone(),
            band: Band::default(),
            at_ms: 9,
        };
        hold_lift(&e, &serde_json::to_string(&lift).unwrap()).unwrap();
        let cfg = spira_runtime::tasks::d::watch_mend::Config {
            run: run.path().display().to_string(),
        };
        let reached = format!(r#"{{"repo":"fixrepo","since":{}}}"#, stop.since);
        spira_runtime::tasks::d::watch_mend::lift_stop(&cfg, &|stop| dial.say_stop(stop), &reached)
            .unwrap();
        assert_eq!(broker.retained("stop/#"), []);
    }

    #[test_id(tig2698)]
    #[test]
    fn a_hold_is_a_file_a_restarted_task_reads_back_and_the_lift_effect_records_it() {
        let run = testkit::TempDir::new("overload-hold-restart");
        let h = hold("sp-r084gb");
        spira_config::holds::place(run.path(), &h).unwrap();
        let e = spira_runtime::Effects {
            world: spira_runtime::world::World {
                run_dir: run.path().to_path_buf(),
                ..Default::default()
            },
            ..Default::default()
        };
        let read = || Snapshot {
            holds: spira_config::holds::standing(run.path()).unwrap(),
            band: Some(spira_config::holds::read_band(run.path())),
            ..pool(3, vec![], None)
        };
        let (before, _) = decide(&Carry::default(), &read());
        assert!(
            before.uncalled.unwrap()["builder"].contains(&h.id),
            "the hold stands with no band recorded"
        );
        let cleared = Band {
            cpu: 0.0,
            io: 0.0,
            cpu_over: false,
            io_over: false,
            at: 7,
            ..Band::default()
        };
        std::fs::create_dir_all(spira_config::holds::band_path(run.path()).parent().unwrap())
            .unwrap();
        std::fs::write(
            spira_config::holds::band_path(run.path()),
            serde_json::to_string(&cleared).unwrap(),
        )
        .unwrap();
        let (_, acts) = decide(&Carry::default(), &read());
        let lift = acts
            .iter()
            .find(|a| a.effect == HOLD_LIFT)
            .expect("a clear band lifts");
        hold_lift(&e, &lift.input).unwrap();
        hold_lift(&e, &lift.input).expect("a retried lift is harmless");
        assert!(spira_config::holds::standing(run.path())
            .unwrap()
            .is_empty());
        let recorded = spira_config::holds::lifted(run.path()).unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(
            recorded[0].by,
            spira_config::holds::LiftedBy::Pressure(cleared)
        );
    }
}

// ---------------------------------------------------------------------------------------------
// sp-yui1x5: a session is held only by the bound classes its rune declares.

/// Each named rune's call settings parsed from the checkout's rune files. Parsed by path, never
/// through `runes_dir`: that resolves `SPIRA_TOML`, which a sibling test in this process may have
/// pointed at the complete fixture, whose runes directory does not exist.
fn shipped_runes(names: &[&str]) -> BTreeMap<String, RuneCfg> {
    let dir = testkit::manifest_dir().join("../spira/runes");
    names
        .iter()
        .map(|n| {
            let f = dir.join(format!("{n}.rune"));
            let text =
                std::fs::read_to_string(&f).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
            let vars =
                spira_config::rune_file::parse(&f.to_string_lossy(), &text, &|_| None).unwrap();
            let get = |k: &str| vars.get(k).cloned().unwrap_or_default();
            let uses: Vec<String> = get("RUNE_USES")
                .split_whitespace()
                .map(str::to_string)
                .collect();
            assert!(
                uses.iter()
                    .all(|u| spira_config::runes::RESOURCE_CLASSES.contains(&u.as_str())),
                "{n}: {uses:?}"
            );
            let cfg = RuneCfg {
                single_flight: get("RUNE_SINGLE_FLIGHT") == "1",
                elastic: get("RUNE_ELASTIC") == "1",
                uses,
                reactive: get("RUNE_REACTIVE") == "1",
            };
            (n.to_string(), cfg)
        })
        .collect()
}

#[test_id(tovcn0n)]
#[test]
fn skuld_starts_while_the_build_disk_class_is_full() {
    let roster = ["builder", "mender", "ops", "skuld"];
    let snap = Snapshot {
        roster: roster.iter().map(|n| n.to_string()).collect(),
        runes: shipped_runes(&roster),
        live_by_rune: [
            ("builder".to_string(), 6),
            ("mender".to_string(), 1),
            ("ops".to_string(), 1),
        ]
        .into(),
        ready_by_rune: [
            ("builder".to_string(), Some(4)),
            ("mender".to_string(), Some(0)),
            ("ops".to_string(), Some(0)),
            ("skuld".to_string(), Some(1)),
        ]
        .into(),
        max_dwarves: Some(7),
        max_live: Some(40),
        urgent: Some(vec![]),
        express_ready: Some(0),
        ..Snapshot::default()
    };
    let mut r = rig(1, snap);
    r.advance(60_000).unwrap();
    let started: std::collections::BTreeSet<String> = r
        .requested()
        .iter()
        .filter(|q| q.name == UNIT_START)
        .map(|q| q.input.clone())
        .collect();
    assert_eq!(started.len(), 1, "{started:?}");
    assert!(
        started.iter().all(|s| s.contains("\"rune\":\"skuld\"")),
        "{started:?}"
    );
}

#[test_id(te8vh1i)]
#[test]
fn sp_lhumql_a_p0_behind_a_full_pool_does_not_hold_skuld() {
    let roster = ["builder", "mender", "ops", "skuld"];
    let snap = Snapshot {
        roster: roster.iter().map(|n| n.to_string()).collect(),
        runes: shipped_runes(&roster),
        live_by_rune: [("builder".to_string(), 5)].into(),
        ready_by_rune: [
            ("builder".to_string(), Some(2)),
            ("mender".to_string(), Some(0)),
            ("ops".to_string(), Some(0)),
            ("skuld".to_string(), Some(2)),
        ]
        .into(),
        max_dwarves: Some(5),
        max_live: Some(40),
        urgent: Some(vec![UrgentBead {
            id: "sp-7nj5be".into(),
            p0: true,
            express: false,
        }]),
        express_ready: Some(0),
        ..Snapshot::default()
    };
    let mut r = rig(1, snap);
    again(&mut r, 1);
    let started: Vec<String> = r
        .requested()
        .iter()
        .filter(|q| q.name == UNIT_START)
        .map(|q| q.input.clone())
        .collect();
    assert_eq!(started.len(), 2, "{started:?}");
    assert!(
        started.iter().all(|s| s.contains("\"rune\":\"skuld\"")),
        "{started:?}"
    );
}

#[test_id(tzn0jyu)]
#[test]
fn call_world_binds_only_the_classes_that_have_a_limit() {
    let snap = Snapshot {
        max_dwarves: Some(7),
        class_limits: [("memory".to_string(), 3)].into(),
        ..idle()
    };
    let w = call_world(&snap);
    assert_eq!(
        w.limits,
        BTreeMap::from([("build-disk".to_string(), 7), ("memory".to_string(), 3)])
    );
    let unbound = call_world(&idle());
    assert!(unbound.limits.is_empty());
}

#[test_id(theiqxr)]
#[test]
fn a_decided_pass_carries_each_bound_class_as_it_left_it_and_the_carry_round_trips() {
    let snap = Snapshot {
        max_dwarves: Some(7),
        class_limits: [("memory".to_string(), 3)].into(),
        ..idle()
    };
    let (carry, _) = decide(&Carry::default(), &snap);
    let bound = carry
        .bound
        .clone()
        .expect("a decided pass carries its bound classes");
    assert_eq!(
        bound
            .iter()
            .map(|b| (b.class.as_str(), b.limit))
            .collect::<Vec<_>>(),
        [("build-disk", 7), ("memory", 3)]
    );
    let back: Carry = serde_json::from_str(&serde_json::to_string(&carry).unwrap()).unwrap();
    assert_eq!(back.bound, carry.bound);
    let limit = carry
        .task_limit
        .clone()
        .expect("a decided pass carries the limit that bound task work");
    assert_eq!((limit.name.as_str(), limit.limit), ("ceiling", 4));
    assert_eq!(back.task_limit, carry.task_limit);
    assert_eq!(
        Carry::default().bound,
        None,
        "no pass yet is not an empty array"
    );
}

#[test_id(thre9c0)]
#[test]
fn a_decided_pass_carries_why_each_ready_rune_got_no_call_and_the_carry_round_trips() {
    let full = Snapshot {
        live_by_rune: [("builder".to_string(), 4)].into(),
        ..busy()
    };
    let (carry, _) = decide(&Carry::default(), &full);
    let uncalled = carry
        .uncalled
        .clone()
        .expect("a decided pass carries its uncalled runes");
    assert_eq!(
        uncalled.keys().collect::<Vec<_>>(),
        ["builder"],
        "ops has nothing ready: {uncalled:?}"
    );
    assert!(
        uncalled["builder"].contains("4/4 dwarf(s) live across the whole fleet"),
        "{uncalled:?}"
    );
    let back: Carry = serde_json::from_str(&serde_json::to_string(&carry).unwrap()).unwrap();
    assert_eq!(back.uncalled, carry.uncalled);
    assert_eq!(
        Carry::default().uncalled,
        None,
        "no pass yet is not an empty map"
    );
}

fn unit_start_with_pause(until_offset: i64) -> Result<String, String> {
    let run = testkit::TempDir::new("sentinel-call-pause-run");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    std::fs::write(
        run.path().join("capacity-pause"),
        format!("{} iso why\n", now + until_offset),
    )
    .unwrap();
    let e = spira_runtime::Effects {
        world: spira_runtime::world::World {
            run_dir: run.path().to_path_buf(),
            ..Default::default()
        },
        ..Default::default()
    };
    let input = serde_json::to_string(&Start {
        rune: "builder".into(),
        key: "builder-1-0".into(),
        require_express: false,
    })
    .unwrap();
    unit_start(
        &e,
        &runtime::event::EffectSpec::keyed(UNIT_START, "k", input, 10_000),
    )
}

const CAPACITY_REFUSAL: &str = "the account's capacity is paused or unreadable — not calling";

#[test_id(thsa20x)]
#[test]
fn unit_start_does_not_refuse_on_a_capacity_pause_whose_time_has_passed() {
    let err = unit_start_with_pause(-60).unwrap_err();
    assert!(!err.contains(CAPACITY_REFUSAL), "{err}");
}

#[test_id(ttutwus)]
#[test]
fn unit_start_still_refuses_on_a_capacity_pause_in_the_future() {
    let err = unit_start_with_pause(3600).unwrap_err();
    assert!(err.contains(CAPACITY_REFUSAL), "{err}");
}

#[test_id(tb6jk6v)]
#[test]
fn a_unit_start_lost_at_a_restart_is_not_counted_as_a_failed_start() {
    let mut r = TaskRig::new(1, registration())
        .unwrap()
        .hanging(UNIT_START)
        .double(OBSERVE, |_| Ok(serde_json::to_string(&busy()).unwrap()));
    for e in EFFECTS.iter().filter(|e| ![OBSERVE].contains(e)) {
        r = r.double(e, |_| Ok("{}".into()));
    }
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    assert!(
        r.requested().iter().any(|q| q.name == UNIT_START),
        "{:?}",
        r.requested()
    );
    r.reopen(registration()).unwrap();
    r.run_until_idle().unwrap();
    assert!(
        !r.requested()
            .iter()
            .any(|q| q.name == METRIC && q.input.contains("failed")),
        "{:?}",
        r.requested()
    );
    assert!(
        !carried_body(&r).contains("\"last_start\":{"),
        "{}",
        carried_body(&r)
    );
}

fn rig_starting(start: Result<String, String>, metric: Result<String, String>) -> TaskRig {
    let mut r = TaskRig::new(1, registration())
        .unwrap()
        .double(OBSERVE, |_| Ok(serde_json::to_string(&busy()).unwrap()));
    for e in EFFECTS
        .iter()
        .filter(|e| ![OBSERVE, UNIT_START, METRIC].contains(e))
    {
        r = r.double(e, |_| Ok("{}".into()));
    }
    r = r
        .double(UNIT_START, move |_| start.clone())
        .double(METRIC, move |_| metric.clone());
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    r.run_until_idle().unwrap();
    r
}

fn carried_body(r: &TaskRig) -> String {
    r.journaled()
        .into_iter()
        .rev()
        .find(|e| e.kind.tag == STATE)
        .expect("no carried state")
        .kind
        .body
}

fn last_start(body: &str) -> serde_json::Value {
    serde_json::from_str::<serde_json::Value>(body).unwrap()["last_start"].clone()
}

#[test_id(t3wq8kd)]
#[test]
fn a_refused_builder_start_stays_in_the_carried_state_after_its_metric_fails() {
    let r = rig_starting(
        Err("sentinel-call.unit_start builder: SPIRA_RELEASE is not set — x".into()),
        Err("call: row not stored: metrics endpoint is not configured".into()),
    );
    let body = carried_body(&r);
    assert!(
        body.contains("last_start") && body.contains("SPIRA_RELEASE is not set"),
        "{body}"
    );
    let last = last_start(&body);
    assert_eq!(last["rune"], "builder");
    assert_eq!(last["ok"], false);
    assert!(
        last["detail"]
            .as_str()
            .unwrap()
            .contains("SPIRA_RELEASE is not set"),
        "{last}"
    );
}

#[test_id(tz6h2np)]
#[test]
fn a_started_builder_shows_ok_in_the_carried_state() {
    let r = rig_starting(Ok("{}".into()), Ok("{}".into()));
    let body = carried_body(&r);
    assert!(body.contains("last_start"), "{body}");
    let last = last_start(&body);
    assert!(last["ok"] == true && last["detail"].is_null(), "{last}");
}

#[test_id(tq4v9xe)]
#[test]
fn a_failing_metric_push_does_not_stop_the_next_ticks_builder_start() {
    let mut r = rig_starting(
        Ok("{}".into()),
        Err("call: row not stored: metrics endpoint is not configured".into()),
    );
    r.advance(60_000).unwrap();
    r.run_until_idle().unwrap();
    assert!(
        r.requested()
            .iter()
            .filter(|q| q.name == UNIT_START)
            .count()
            >= 2,
        "{:?}",
        r.requested()
    );
}

// ---------------------------------------------------------------------------------------------
// What a real call observe sends the store.

mod observe_store_calls {
    use std::path::Path;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use runtime::units::{ScriptedUnits, UnitFacts, UnitState};
    use serde_json::{json, Value};
    use spira_runtime::tasks::a::sentinel_call as sc;
    use spira_runtime::tasks::a::sentinel_call::{decide, observe, Carry, ObserveIn, Snapshot};
    use spira_store::lc_call::LcClient;

    use crate::task_a_sentinel_pass::observe_store_calls::{in_own_process, serve, Fake};

    const CLAIM_VERBS: [&str; 3] = ["plan", "claimable", "publish-readiness"];

    /// A ready P0 builder bead as `claimable` answers it.
    fn bead(id: &str, reason: Option<&str>) -> Value {
        let holds = if reason.is_some() {
            r#"["wait"]"#
        } else {
            "[]"
        };
        let verdict = if reason.is_some() {
            "snoozed"
        } else {
            "claimable"
        };
        let row = json!({ "bead_id": id, "state": "READY", "version": "1", "holds": holds, "stack": "{}", "express": "0", "repo": "spira", "reason": reason });
        let labels = json!([
            "spira",
            spira_config::process::cfg("SPIRA_PLAN_LABEL").unwrap()
        ]);
        let content = json!({ "id": id, "title": id, "status": "open", "issue_type": "task", "priority": 0, "labels": labels });
        json!({ "bead_id": id, "verdict": verdict, "runes": ["builder"], "row": row, "content": content })
    }

    struct Rig {
        fake: Arc<Fake>,
        views: Option<Arc<store_view::Projection>>,
        units: Arc<ScriptedUnits>,
        e: spira_runtime::Effects,
        carry: Carry,
    }

    impl Rig {
        /// One ready bead; with `loaded`, a projection watching what the runtime's does.
        fn new(dir: &Path, loaded: bool) -> Rig {
            let fake = Arc::new(Fake::default());
            *fake.claimable.lock().unwrap() = vec![bead("sp-a", None)];
            let sock = dir.join("lc.sock");
            serve(&sock, fake.clone());
            let views = loaded.then(|| {
                let projection = store_view::Projection::new(
                    LcClient::socket(&sock),
                    Duration::from_secs(600),
                    Arc::new(Instant::now),
                );
                let views = store_view::install(Arc::new(
                    projection.with_prefixes(&spira_runtime::tasks::watched_prefixes()),
                ));
                views.load().unwrap();
                views
            });
            let units = Arc::new(ScriptedUnits::new(Arc::new(runtime::ports::WallClock)));
            let e = spira_runtime::Effects {
                world: spira_runtime::world::World {
                    lc_socket: sock,
                    run_dir: dir.join("run"),
                    ..Default::default()
                },
                units: Some(units.clone()),
                ..Default::default()
            };
            Rig {
                fake,
                views,
                units,
                e,
                carry: Carry::default(),
            }
        }

        /// One tick: the observe over the carried read, and the carry the decision keeps.
        fn pass(&mut self) -> (Snapshot, Vec<String>) {
            self.fake.asked.lock().unwrap().clear();
            let input = serde_json::to_string(&ObserveIn {
                carry: self.carry.clone(),
                pinned: Default::default(),
            })
            .unwrap();
            let snap: Snapshot =
                serde_json::from_str(&observe(&self.e, &input).expect("the observe answers"))
                    .unwrap();
            self.carry = serde_json::from_str(
                &serde_json::to_string(&decide(&self.carry, &snap).0).unwrap(),
            )
            .unwrap();
            let sent = self
                .fake
                .asked
                .lock()
                .unwrap()
                .iter()
                .map(|argv| argv[0].clone())
                .filter(|v| CLAIM_VERBS.contains(&v.as_str()))
                .collect();
            eprintln!("observe sent {:?}", self.fake.asked.lock().unwrap());
            (snap, sent)
        }

        /// The watch delivering a write of `key` at `rev`.
        fn write(&self, key: &str, rev: u64) {
            let answer =
                json!({ "events": [{ "key": key, "rev": rev, "value": {} }], "through": rev })
                    .to_string();
            self.views
                .as_ref()
                .expect("a loaded view")
                .apply_watch(Some(Ok(answer)))
                .expect("the event applies");
        }
    }

    /// `body` over a loaded, watched view, after a first pass that read the store.
    fn after_a_first_pass(dir: &Path, body: fn(&mut Rig, Snapshot)) {
        let mut rig = Rig::new(dir, true);
        let views = rig.views.clone().unwrap();
        let _watching = views.hold_watching();
        let (first, sent) = rig.pass();
        assert!(
            sent.iter().any(|v| v == "claimable") && sent.iter().any(|v| v == "publish-readiness"),
            "the first pass reads: {sent:?}"
        );
        assert_eq!(
            first.ready_by_rune.get("builder"),
            Some(&Some(1)),
            "{first:?}"
        );
        assert_eq!(first.urgent.as_ref().map(Vec::len), Some(1), "{first:?}");
        body(&mut rig, first);
    }

    fn reads_again(rig: &mut Rig) -> Snapshot {
        let (snap, sent) = rig.pass();
        assert!(
            sent.iter().any(|v| v == "claimable") && sent.iter().any(|v| v == "publish-readiness"),
            "{sent:?}"
        );
        snap
    }

    #[test_id(ty1oxd8)]
    #[test]
    fn a_hold_placed_or_a_band_recorded_between_passes_is_read_on_the_next_pass() {
        in_own_process(module_path!(), |dir| {
            let mut rig = Rig::new(dir, false);
            let run = rig.e.world.run_dir.clone();
            assert!(rig.pass().0.holds.is_empty());
            let h = spira_config::holds::Hold::overload("concierge", "sp-a", 1_000);
            spira_config::holds::place(&run, &h).unwrap();
            let (held, _) = rig.pass();
            assert_eq!(
                held.holds,
                std::slice::from_ref(&h),
                "a new hold ends the answer a quiet pass kept"
            );
            assert!(
                matches!(
                    held.band,
                    Some(spira_config::holds::BandRead::Unreadable(_))
                ),
                "{:?}",
                held.band
            );
            let clear = spira_config::holds::Band {
                cpu: 0.0,
                io: 0.0,
                cpu_over: false,
                io_over: false,
                at: 9,
                ..Default::default()
            };
            std::fs::create_dir_all(spira_config::holds::band_path(&run).parent().unwrap())
                .unwrap();
            std::fs::write(
                spira_config::holds::band_path(&run),
                serde_json::to_string(&clear).unwrap(),
            )
            .unwrap();
            assert_eq!(
                rig.pass().0.band,
                Some(spira_config::holds::BandRead::Band(clear))
            );
            rig.carry = Carry::default();
            let (restarted, _) = rig.pass();
            assert_eq!(
                restarted.holds,
                [h],
                "a task that starts afresh finds the hold standing"
            );
        });
    }

    #[test_id(ta4bsdu)]
    #[test]
    fn a_second_call_observe_at_the_same_revision_asks_the_store_nothing_and_answers_the_same() {
        in_own_process(module_path!(), |dir| {
            after_a_first_pass(dir, |rig, first| {
                let (second, sent) = rig.pass();
                assert!(sent.is_empty(), "{sent:?}");
                assert_eq!(
                    (&second.ready_by_rune, &second.urgent, second.express_ready),
                    (&first.ready_by_rune, &first.urgent, first.express_ready)
                );
                assert!(rig.pass().1.is_empty(), "and so does the third");
            })
        });
    }

    #[test_id(tdqefad)]
    #[test]
    fn a_write_the_claim_does_not_read_leaves_the_counts_reused() {
        in_own_process(module_path!(), |dir| {
            after_a_first_pass(dir, |rig, _| {
                rig.write("conditions/watcher/x", 9);
                let sent = rig.pass().1;
                assert!(sent.is_empty(), "{sent:?}");
            })
        });
    }

    #[test_id(tn1qg1x)]
    #[test]
    fn a_readiness_write_makes_the_next_call_observe_read_the_new_count() {
        in_own_process(module_path!(), |dir| {
            after_a_first_pass(dir, |rig, _| {
                *rig.fake.claimable.lock().unwrap() = vec![bead("sp-a", None), bead("sp-b", None)];
                rig.write("readiness/sp-b", 9);
                let snap = reads_again(rig);
                assert_eq!(
                    snap.ready_by_rune.get("builder"),
                    Some(&Some(2)),
                    "{snap:?}"
                );
                assert_eq!(snap.urgent.map(|u| u.len()), Some(2));
            })
        });
    }

    #[test_id(t7n8iaz)]
    #[test]
    fn a_dwarf_arriving_or_a_scoped_stop_changing_is_read_again_with_no_store_write() {
        in_own_process(module_path!(), |dir| {
            after_a_first_pass(dir, |rig, _| {
                *rig.fake.claimable.lock().unwrap() = vec![];
                rig.units.install(
                    "spira-dwarf-builder-1794006550.service",
                    UnitFacts {
                        state: UnitState::Active,
                        main_pid: Some(7),
                        exit: None,
                        since_ms: Some(1),
                    },
                );
                cockpit_collect::probes::inputs::units_moved();
                assert_eq!(
                    reads_again(rig).ready_by_rune.get("builder"),
                    Some(&Some(0)),
                    "the held view's older answer is not reused"
                );
                assert!(rig.pass().1.is_empty());
                spira_config::scoped_stop::reserve(
                    &rig.e.world.run_dir,
                    "sp-z",
                    "o",
                    "why",
                    "later",
                    1,
                )
                .unwrap();
                reads_again(rig);
            })
        });
    }

    #[test_id(tj7ggrs)]
    #[test]
    fn counts_read_beside_a_snoozed_bead_are_read_again_once_the_snooze_ends() {
        in_own_process(module_path!(), |dir| {
            after_a_first_pass(dir, |rig, _| {
                *rig.fake.claimable.lock().unwrap() = vec![
                    bead("sp-a", None),
                    bead("sp-s", Some("snooze-until:9999999999")),
                ];
                rig.write("lifecycle/sp-s", 9);
                reads_again(rig);
                let at = &mut rig.carry.reading.as_mut().expect("a read is carried").at;
                assert_eq!(at.until_s, Some(9_999_999_999));
                assert!(
                    rig.pass().1.is_empty(),
                    "nothing is read while the snooze runs"
                );
                rig.carry.reading.as_mut().unwrap().at.until_s = Some(1);
                reads_again(rig);
            })
        });
    }

    #[test_id(t89jh45)]
    #[test]
    fn with_no_view_loaded_each_call_observe_reads_the_store() {
        in_own_process(module_path!(), |dir| {
            let mut rig = Rig::new(dir, false);
            for _ in 0..2 {
                assert_eq!(
                    reads_again(&mut rig).ready_by_rune.get("builder"),
                    Some(&Some(1))
                );
                assert_eq!(rig.carry.reading, None, "no revision, nothing to reuse");
            }
        });
    }

    #[test_id(tkjl6wj)]
    #[test]
    fn a_claim_view_the_held_view_already_has_is_not_asked_again_on_a_moved_revision() {
        in_own_process(module_path!(), |dir| {
            after_a_first_pass(dir, |rig, _| {
                rig.write("lifecycle/sp-a", 9);
                rig.views
                    .as_ref()
                    .unwrap()
                    .claim_view()
                    .expect("another reader asks first");
                let sent = rig.pass().1;
                assert!(!sent.iter().any(|v| v == "claimable"), "{sent:?}");
            })
        });
    }

    #[test_id(txi4oim)]
    #[test]
    fn a_held_view_that_still_calls_an_ended_snooze_snoozed_is_not_reused() {
        in_own_process(module_path!(), |dir| {
            after_a_first_pass(dir, |rig, _| {
                *rig.fake.claimable.lock().unwrap() =
                    vec![bead("sp-a", None), bead("sp-s", Some("snooze-until:1"))];
                rig.write("lifecycle/sp-s", 9);
                reads_again(rig);
                reads_again(rig);
            })
        });
    }

    #[test_id(t699otm)]
    #[test]
    fn a_deferred_bead_ends_the_reuse_when_its_deferral_does() {
        in_own_process(module_path!(), |dir| {
            after_a_first_pass(dir, |rig, _| {
                let mut later = bead("sp-d", None);
                later["content"]["defer_until"] = json!("2100-01-01T00:00:00Z");
                *rig.fake.claimable.lock().unwrap() = vec![bead("sp-a", None), later];
                rig.write("planning/sp-d", 9);
                reads_again(rig);
                assert_eq!(
                    rig.carry.reading.as_ref().and_then(|r| r.at.until_s),
                    Some(4_102_444_800)
                );
            })
        });
    }

    #[test_id(t8b6o6o)]
    #[test]
    fn a_stack_conflict_marker_or_an_occupied_worktree_changing_is_read_again() {
        in_own_process(module_path!(), |dir| {
            after_a_first_pass(dir, |rig, _| {
                let run = rig.e.world.run_dir.clone();
                spira_config::stack_conflict::record(&run, "sp-p", "t1");
                reads_again(rig);
                assert!(rig.pass().1.is_empty());
                let marker = std::fs::File::options()
                    .write(true)
                    .open(run.join("stack-conflict/sp-p"))
                    .unwrap();
                marker
                    .set_modified(
                        std::time::SystemTime::now()
                            - spira_config::stack_conflict::MAX_AGE
                            - Duration::from_secs(60),
                    )
                    .unwrap();
                reads_again(rig);
                assert!(rig.pass().1.is_empty());

                let tree = run.join("worktree/sp-a");
                std::fs::create_dir_all(&tree).unwrap();
                let hold = run.join("hold-sp-a.pid");
                std::fs::write(&hold, std::process::id().to_string()).unwrap();
                reads_again(rig);
                assert!(rig.pass().1.is_empty());
                std::fs::remove_file(&hold).unwrap();
                reads_again(rig);
            })
        });
    }

    #[test_id(tcwa7wp)]
    #[test]
    fn a_read_the_store_refused_in_part_is_tried_again_on_the_next_tick() {
        in_own_process(module_path!(), |dir| {
            after_a_first_pass(dir, |rig, _| {
                *rig.fake.refused.lock().unwrap() = Some("publish-readiness");
                rig.write("readiness/sp-a", 9);
                reads_again(rig);
                assert_eq!(rig.carry.reading, None, "a refused publish");
                reads_again(rig);
                *rig.fake.refused.lock().unwrap() = None;
                reads_again(rig);
                assert!(rig.carry.reading.is_some());

                *rig.fake.refused.lock().unwrap() = Some("claimable");
                rig.write("readiness/sp-a", 12);
                assert_eq!(rig.pass().0.urgent, None);
                assert_eq!(rig.carry.reading, None, "an unreadable claim view");
            })
        });
    }

    #[test_id(tukictr)]
    #[test]
    fn counts_another_run_of_the_service_read_are_read_again() {
        in_own_process(module_path!(), |dir| {
            after_a_first_pass(dir, |rig, _| {
                rig.carry
                    .reading
                    .as_mut()
                    .expect("a read is carried")
                    .at
                    .reader = 1;
                reads_again(rig);
            })
        });
    }

    fn release() -> std::path::PathBuf {
        std::path::PathBuf::from(std::env::var("SPIRA_RELEASE").unwrap())
    }

    fn started_argv0(units: &ScriptedUnits) -> String {
        let calls = units.calls();
        let name = calls
            .iter()
            .find_map(|c| c.strip_prefix("start "))
            .unwrap_or_else(|| panic!("no unit started: {calls:?}"));
        units.argv(name)[0].clone()
    }

    fn unit_start_rig(dir: &Path) -> (spira_runtime::Effects, Arc<ScriptedUnits>) {
        let units = Arc::new(ScriptedUnits::new(Arc::new(runtime::ports::WallClock)));
        units.script(sc::NAME, 1_000, runtime::units::Exit::Code(0));
        let e = spira_runtime::Effects {
            world: spira_runtime::world::World {
                run_dir: dir.join("run"),
                ..Default::default()
            },
            units: Some(units.clone()),
            ..Default::default()
        };
        (e, units)
    }

    fn start_builder(e: &spira_runtime::Effects) -> Result<String, String> {
        let input = serde_json::to_string(&sc::Start {
            rune: "builder".into(),
            key: "builder-1-0".into(),
            require_express: false,
        })
        .unwrap();
        sc::unit_start(
            e,
            &runtime::event::EffectSpec::keyed(sc::UNIT_START, "k", input, 10_000),
        )
    }

    #[test_id(t3a4ccu)]
    #[test]
    fn unit_start_execs_the_dwarf_the_release_ships_whatever_the_path_holds() {
        in_own_process(module_path!(), |dir| {
            let dwarf = release().join("bin/dwarf");
            testkit::write_exe(&dwarf, "");
            testkit::write_exe(release().join("bin/testenv"), "");
            let (e, units) = unit_start_rig(dir);
            start_builder(&e).expect("the release's dwarf starts");
            assert_eq!(started_argv0(&units), dwarf.to_string_lossy());
        });
    }

    #[test_id(tof3grf)]
    #[test]
    fn unit_start_refuses_naming_the_release_when_it_ships_no_dwarf() {
        in_own_process(module_path!(), |dir| {
            let (e, units) = unit_start_rig(dir);
            let err = start_builder(&e).unwrap_err();
            assert!(
                err.contains("SPIRA_RELEASE")
                    && err.contains(release().to_str().unwrap())
                    && !err.contains("PATH"),
                "{err}"
            );
            assert!(units.calls().is_empty(), "{:?}", units.calls());
        });
    }
}

#[test_id(t1ttkyf)]
#[test]
fn a_slot_refusal_is_kept_as_a_row_so_a_boot_does_not_lose_it() {
    let full = Snapshot {
        live_by_rune: [("builder".to_string(), 4)].into(),
        ..busy()
    };
    let rows = kit::assert_kept_as_rows(&rig(1, full), NAME);
    assert!(rows.iter().any(|r| r == "slot_refusal"), "{rows:?}");
}
