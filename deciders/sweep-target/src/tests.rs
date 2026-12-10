use super::*;
use decider::{Asked, Facts};

const NOW: u64 = 5_000_000;
const GIB: u64 = 1 << 30;

fn turn(carried: &Carry, event: Event) -> Decision<Carry> {
    let facts = Facts::default();
    Decide::default().decide(&Input {
        event: &event,
        now_ms: NOW,
        facts: Ok(&facts),
        delivered: &[],
        carried,
        config: &(),
    })
}

fn observed(snap: &Snapshot) -> Decision<Carry> {
    answered(
        OBSERVE,
        Outcome::Succeeded(serde_json::to_string(snap).unwrap()),
    )
}

fn answered(name: &str, outcome: Outcome) -> Decision<Carry> {
    turn(
        &Carry {},
        Event::Answered {
            asked: Asked {
                name: name.into(),
                input: String::new(),
            },
            outcome,
        },
    )
}

fn cand(id: &str, idle: u64, bytes: u64) -> Candidate {
    Candidate {
        id: id.into(),
        target: format!("wt/{id}/target"),
        idle_secs: idle,
        busy: false,
        bytes,
    }
}

fn snap(free_gib: u64, candidates: Vec<Candidate>) -> Snapshot {
    Snapshot {
        free_bytes: Some(free_gib * GIB),
        floor_bytes: 50 * GIB,
        idle_secs_min: 21_600,
        candidates,
        ..Snapshot::default()
    }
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

fn keys(d: &Decision<Carry>) -> Vec<&str> {
    requests(d).iter().map(|r| r.key.as_str()).collect()
}

fn run(path: &str, age: u64, busy: bool) -> ForeignRun {
    ForeignRun {
        path: path.into(),
        age_secs: age,
        busy,
        bytes: 1,
    }
}

#[test_id(t169g2m)]
#[test]
fn a_wake_asks_the_observe_with_no_input_and_nothing_else() {
    let d = turn(&Carry {}, Event::Woke);
    let [Effect::Probe(probe)] = d.effects.as_slice() else {
        panic!("{:?}", d.effects)
    };
    assert_eq!(
        (probe.name.as_str(), probe.input.as_str(), probe.deadline_ms),
        (OBSERVE, "", 60_000)
    );
    assert_eq!((d.carry, d.next_wake_ms), (Carry {}, None));
}

#[test_id(t2t41dc)]
#[test]
fn above_the_disk_floor_no_idle_target_is_removed() {
    let d = observed(&snap(80, vec![cand("sp-a", 99_999, 10 * GIB)]));
    assert!(d.effects.is_empty() && d.next_wake_ms.is_none());
}

#[test_id(tqxxl9r)]
#[test]
fn below_the_floor_the_oldest_idle_targets_go_first_until_the_deficit_is_covered() {
    let d = observed(&snap(
        40,
        vec![
            cand("sp-new", 30_000, 6 * GIB),
            cand("sp-old", 90_000, 6 * GIB),
            cand("sp-mid", 50_000, 6 * GIB),
        ],
    ));
    assert_eq!(keys(&d), ["wt/sp-old/target", "wt/sp-mid/target"]);
    assert!(requests(&d)
        .iter()
        .all(|r| r.name == REMOVE_TARGET && r.deadline_ms == 120_000));
    let removal: Removal = serde_json::from_str(&requests(&d)[0].input).unwrap();
    assert_eq!(
        (removal.candidate.id.as_str(), removal.idle_secs_min),
        ("sp-old", 21_600)
    );
}

#[test_id(t76tmg6)]
#[test]
fn a_target_busy_or_idle_for_less_than_the_threshold_is_never_removed() {
    let busy = Candidate {
        busy: true,
        ..cand("sp-busy", 99_999, GIB)
    };
    let d = observed(&snap(1, vec![busy, cand("sp-young", 100, GIB)]));
    assert!(d.effects.is_empty());
}

#[test_id(tb0l2at)]
#[test]
fn when_the_free_space_could_not_be_read_no_target_is_removed_but_the_stale_runs_still_are() {
    let mut s = snap(0, vec![cand("sp-a", 99_999, GIB)]);
    s.free_bytes = None;
    assert!(observed(&s).effects.is_empty());
    s.foreign_stale = vec![run("fc/r/runs/1", 7_200, false)];
    assert_eq!(keys(&observed(&s)), ["fc/r/runs/1"]);
}

#[test_id(tuj2xd6)]
#[test]
fn a_foreign_run_is_removed_at_the_stale_age_when_not_busy_and_whatever_the_disk_has() {
    let mut s = snap(80, vec![]);
    s.foreign_stale = vec![
        run("fc/a/runs/old", 3_600, false),
        run("fc/a/runs/busy", 9_000, true),
        run("fc/a/runs/young", 3_599, false),
    ];
    let d = observed(&s);
    assert_eq!(keys(&d), ["fc/a/runs/old"]);
    assert_eq!(requests(&d)[0].name, REMOVE_FOREIGN_RUN);
    assert_eq!(requests(&d)[0].deadline_ms, 300_000);
    let sent: ForeignRun = serde_json::from_str(&requests(&d)[0].input).unwrap();
    assert_eq!(sent, run("fc/a/runs/old", 3_600, false));
    assert!(is_stale(Some(3_600), 3_600, false) && !is_stale(None, 3_600, false));
}

#[test_id(t3kgfs2)]
#[test]
fn a_hand_target_is_keyed_by_its_path_and_when_it_was_written_so_a_rebuild_is_a_new_removal() {
    let hand = |written_at| HandTarget {
        path: "/work/x/target".into(),
        guard: "/work/x/guard".into(),
        written_at,
        bytes: 5,
    };
    let mut s = snap(80, vec![]);
    s.hand_stale = vec![hand(100)];
    let first = observed(&s);
    s.hand_stale = vec![hand(200)];
    let rebuilt = observed(&s);
    assert_eq!(keys(&first), ["/work/x/target@100"]);
    assert_eq!(keys(&rebuilt), ["/work/x/target@200"]);
    assert_eq!(
        (
            requests(&first)[0].name.as_str(),
            requests(&first)[0].deadline_ms
        ),
        (REMOVE_HAND_TARGET, 300_000)
    );
    let sent: HandTarget = serde_json::from_str(&requests(&first)[0].input).unwrap();
    assert_eq!(sent, hand(100));
}

#[test_id(tv4gia2)]
#[test]
fn foreign_runs_hand_targets_and_idle_targets_are_acted_on_in_that_order() {
    let mut s = snap(10, vec![cand("sp-a", 99_999, 50 * GIB)]);
    s.foreign_stale = vec![run("fc/a/runs/1", 4_000, false)];
    s.hand_stale = vec![HandTarget {
        path: "/h/target".into(),
        written_at: 7,
        ..HandTarget::default()
    }];
    let d = observed(&s);
    let names: Vec<&str> = requests(&d)
        .iter()
        .map(|r| r.name.as_str())
        .collect();
    assert_eq!(
        names,
        [REMOVE_FOREIGN_RUN, REMOVE_HAND_TARGET, REMOVE_TARGET]
    );
}

#[test_id(t5tvxs2)]
#[test]
fn the_next_wake_is_the_seconds_until_the_soonest_thing_goes_stale() {
    let mut s = snap(80, vec![]);
    s.next_stale_in_secs = Some(90);
    assert_eq!(observed(&s).next_wake_ms, Some(NOW + 90_000));
    s.next_stale_in_secs = None;
    assert_eq!(observed(&s).next_wake_ms, None);
}

#[test_id(tb5yytj)]
#[test]
fn a_request_that_failed_timed_out_was_lost_at_a_restart_or_shadowed_changes_nothing_and_asks_nothing(
) {
    for name in [
        OBSERVE,
        REMOVE_TARGET,
        REMOVE_FOREIGN_RUN,
        REMOVE_HAND_TARGET,
    ] {
        for outcome in [
            Outcome::Failed("no".into()),
            Outcome::TimedOut {
                lost_at_restart: false,
            },
            Outcome::TimedOut {
                lost_at_restart: true,
            },
            Outcome::Shadowed,
        ] {
            let d = answered(name, outcome);
            assert_eq!(
                (d.effects, d.carry, d.next_wake_ms),
                (vec![], Carry {}, None),
                "{name}"
            );
        }
    }
}

#[test_id(tsfalsi)]
#[test]
fn a_removal_that_succeeded_and_a_snapshot_that_is_not_one_change_nothing() {
    for (name, body) in [
        (REMOVE_TARGET, "1234"),
        (REMOVE_FOREIGN_RUN, "0"),
        (OBSERVE, "not a snapshot"),
    ] {
        let d = answered(name, Outcome::Succeeded(body.into()));
        assert!(d.effects.is_empty() && d.next_wake_ms.is_none(), "{name}");
    }
}

#[test_id(tcge3t0)]
#[test]
fn the_pool_of_the_idle_set_is_taken_in_the_order_testenv_reaps_it_and_a_unit_is_not_a_fact() {
    let items = vec![cand("b", 10, 1), cand("a", 10, 1), cand("c", 5, 1)];
    assert_eq!(pick_idle(&items, 5, 100), [1, 0, 2]);
    assert_eq!(pick_idle(&items, 6, 100), [1, 0]);
    assert_eq!(pick_idle(&items, 5, 0), Vec::<usize>::new());
    assert!(Decide::default().declares().is_empty());
}

#[test_id(t20jofj)]
#[test]
fn every_declared_key_must_be_in_the_settings_and_the_config_has_nothing_to_read_from_them() {
    let full: Vec<(&str, &str)> = KEYS.iter().map(|k| (*k, "1")).collect();
    assert_eq!(Decide::configure(&Values::of(full.clone())), Ok(()));
    let why = Decide::configure(&Values::of(full[1..].to_vec())).unwrap_err();
    assert!(why.contains(KEYS[0]), "{why}");
    assert_eq!(Decide::min_gap_ms(&()), CADENCE_MS);
}
