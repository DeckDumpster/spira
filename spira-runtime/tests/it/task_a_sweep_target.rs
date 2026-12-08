//! Acceptance T1–T6 for `sweep.target`, instantiated from its contract
//! (`wiki/projects/spira/designs/tasks/sweep-target.md`, Acceptance) on `TaskRig`. T6 runs two
//! virtual days (the contract asks seven, with a seeded fill curve); its idle budget is the
//! contract's "no journaled events while above the floor".

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use runtime::event::EventKind;

spira_runtime::family_a_acceptance! {
    module: sweep_target,
    registration: SweepTarget::new(BTreeMap::new()).registration(),
    tick: EventKind::new(TICK, ""),
    test_ids: [ #[test_id(t5pp9ik)] #[test_id(to2ldgs)] #[test_id(tf5yxwl)] #[test_id(tnrbg4t)] #[test_id(tabijmd)] ],
}

const GIB: u64 = 1 << 30;

fn target(id: &str, idle_secs: u64, busy: bool, gib: u64) -> Candidate {
    Candidate {
        id: id.into(),
        target: format!("run/worktree/{id}/target"),
        idle_secs,
        busy,
        bytes: gib * GIB,
    }
}

/// The contract's idle fixture: free space at the floor and an empty foreign-cache.
fn idle() -> Snapshot {
    Snapshot {
        free_bytes: Some(50 * GIB),
        floor_bytes: 50 * GIB,
        idle_secs_min: 21_600,
        candidates: vec![target("old", 90_000, false, 8)],
        foreign_stale: vec![],
        hand_stale: vec![],
        next_stale_in_secs: None,
    }
}

/// 20 GiB short of the floor, with idle, young and busy targets.
fn busy() -> Snapshot {
    Snapshot {
        free_bytes: Some(30 * GIB),
        candidates: vec![
            target("young", 600, false, 30),
            target("older", 90_000, false, 12),
            target("busy", 99_000, true, 30),
            target("oldest", 95_000, false, 10),
            target("spare", 50_000, false, 10),
        ],
        ..idle()
    }
}

fn removed(acts: &[Act]) -> Vec<&str> {
    acts.iter()
        .filter(|a| a.effect == REMOVE_TARGET)
        .map(|a| a.key.as_str())
        .collect()
}

/// A recorded removal is not replayed: once the run is gone from the world it is asked for once.
#[test_id(tyhim2m)]
#[test]
fn t3_a_recorded_removal_is_not_replayed() {
    let stale = ForeignRun {
        path: "run/foreign-cache/spira/runs/r1".into(),
        age_secs: 7_200,
        busy: false,
        bytes: GIB,
    };
    let world = Arc::new(Mutex::new(Snapshot {
        foreign_stale: vec![stale],
        ..idle()
    }));
    let (seen, gone) = (world.clone(), world.clone());
    let mut r = TaskRig::new(1, registration())
        .unwrap()
        .double(OBSERVE, move |_| {
            Ok(serde_json::to_string(&*seen.lock().unwrap()).unwrap())
        })
        .double(REMOVE_TARGET, |_| Ok("0".into()))
        .double(REMOVE_FOREIGN_RUN, move |_| {
            gone.lock().unwrap().foreign_stale.clear();
            Ok(GIB.to_string())
        });
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    r.advance(5 * CADENCE_MS).unwrap();
    kit::assert_unpoisoned(&r, STREAM);
    let asked: Vec<_> = r
        .requested()
        .iter()
        .filter(|q| q.name == REMOVE_FOREIGN_RUN)
        .collect();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].journaled, "the removal is recorded");
}

/// `reap.rs:165-188` (`reap_idle`): below the floor, idle non-busy targets go oldest first until
/// the deficit is covered; the young and the busy stay. One target of overshoot is allowed.
#[test_id(t3jv1j6)]
#[test]
fn t5_below_the_floor_idle_targets_go_oldest_first() {
    let (_, acts) = decide(&Carry::default(), &busy());
    assert_eq!(removed(&acts).len(), 2, "{acts:?}");
    assert!(
        acts[0].input.contains("oldest") && acts[1].input.contains("older"),
        "{acts:?}"
    );
    assert!(
        acts.iter()
            .all(|a| !a.input.contains("young") && !a.input.contains("/busy/")),
        "{acts:?}"
    );
}

/// `target_reap_main.rs:87-88`: at or above the floor no target is touched.
#[test_id(tt1usad)]
#[test]
fn t5_above_the_floor_no_target_is_touched() {
    assert_eq!(
        removed(&decide(&Carry::default(), &idle()).1),
        Vec::<&str>::new()
    );
}

/// `foreign.rs:275`: stale, unbusy foreign runs go every tick; a busy or young one stays.
#[test_id(t29vtw6)]
#[test]
fn t5_only_stale_unbusy_foreign_runs_go() {
    let runs = vec![
        ForeignRun {
            path: "f/stale".into(),
            age_secs: 3_600,
            busy: false,
            bytes: 1,
        },
        ForeignRun {
            path: "f/busy".into(),
            age_secs: 9_000,
            busy: true,
            bytes: 1,
        },
        ForeignRun {
            path: "f/young".into(),
            age_secs: 3_599,
            busy: false,
            bytes: 1,
        },
    ];
    let acts = decide(
        &Carry::default(),
        &Snapshot {
            foreign_stale: runs,
            ..idle()
        },
    )
    .1;
    assert_eq!(
        acts.iter()
            .filter(|a| a.effect == REMOVE_FOREIGN_RUN)
            .map(|a| a.key.as_str())
            .collect::<Vec<_>>(),
        ["f/stale"]
    );
}

/// `target_reap_main.rs:89-92`: unreadable free space reclaims nothing.
#[test_id(tmecio0)]
#[test]
fn t5_unreadable_free_space_reclaims_nothing() {
    assert_eq!(
        removed(
            &decide(
                &Carry::default(),
                &Snapshot {
                    free_bytes: None,
                    ..busy()
                }
            )
            .1
        ),
        Vec::<&str>::new()
    );
}

fn at_work() -> TaskRig {
    let mut r = rig(1, busy());
    r.advance(CADENCE_MS).unwrap();
    r
}

#[test_id(tvr40r6)]
#[test]
fn nothing_is_kept_because_every_tick_re_observes() {
    let r = at_work();
    assert!(!r.requested().is_empty());
    let kept: Vec<_> = r
        .journal
        .state()
        .into_iter()
        .filter(|((t, _), v)| t == NAME && !v.is_empty())
        .collect();
    assert!(kept.is_empty(), "{kept:?}");
}

#[test_id(t82kn47)]
#[test]
fn a_boot_repeats_no_side_effect_and_misses_none() {
    kit::assert_boot_matches_an_unstopped_run(
        at_work,
        registration,
        STREAM,
        EventKind::new(TICK, ""),
    );
}

fn hand(path: &str, written_at: u64) -> HandTarget {
    HandTarget {
        path: path.into(),
        guard: path.trim_end_matches("target").trim_end_matches('/').into(),
        written_at,
        bytes: GIB,
    }
}

/// A hand-built target is removed above the floor too, once, whatever stands in it, and keyed by
/// when it was last written so a rebuild at the same path is a new removal.
#[test_id(ty7gtas)]
#[test]
fn a_stale_hand_built_target_goes_at_any_free_space() {
    let snap = Snapshot {
        hand_stale: vec![hand("h/a/target", 100), hand("h/b/target", 100)],
        ..idle()
    };
    let acts = decide(&Carry::default(), &snap).1;
    assert_eq!(
        acts.iter()
            .filter(|a| a.effect == REMOVE_HAND_TARGET)
            .map(|a| a.key.as_str())
            .collect::<Vec<_>>(),
        ["h/a/target@100", "h/b/target@100"]
    );
    let rebuilt = Snapshot {
        hand_stale: vec![hand("h/a/target", 900)],
        ..idle()
    };
    assert_eq!(
        decide(&Carry::default(), &rebuilt).1[0].key,
        "h/a/target@900"
    );
}

fn sleeper_in(dir: &std::path::Path) -> std::process::Child {
    std::process::Command::new("sleep")
        .arg("600")
        .current_dir(dir)
        .spawn()
        .unwrap()
}

fn age(p: &std::path::Path, secs: u64) {
    std::fs::File::open(p)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(secs))
        .unwrap();
}

fn observed(run: &std::path::Path, floor_bytes: u64) -> Snapshot {
    serde_json::from_str(&observe_in(run, floor_bytes, 0, &[], 3_600).unwrap()).unwrap()
}

#[test_id(t0gk9y2)]
#[test]
fn a_tick_reads_no_proc_and_judges_runs_by_their_cache_lock() {
    let t = testkit::TempDir::new("sweep-foreign-lock");
    let cache = t.path().join("foreign-cache");
    let (held, free) = (cache.join("repo-a/runs/c"), cache.join("repo-b/runs/c"));
    for d in [&held, &free] {
        std::fs::create_dir_all(d.join("upper")).unwrap();
        std::fs::write(d.join("upper/f"), b"x").unwrap();
        age(d, 7_200);
    }
    let _run_holds_it =
        spira_config::foreign_cache::try_flock(&cache.join("repo-a"), libc::LOCK_SH).unwrap();
    let mut child = sleeper_in(&free);
    let snap = observed(t.path(), 0);
    child.kill().unwrap();
    child.wait().unwrap();
    let by = |p: &std::path::Path| {
        snap.foreign_stale
            .iter()
            .find(|r| r.path == p.display().to_string())
            .unwrap()
            .clone()
    };
    assert!(by(&held).busy, "the shared lock is held");
    assert!(
        !by(&free).busy,
        "a process standing in the run is not a reason: the lock is free"
    );
    let refused = remove_foreign_run(&serde_json::to_string(&by(&held)).unwrap()).unwrap_err();
    assert!(refused.contains("busy"), "{refused}");
    assert!(held.exists());
    remove_foreign_run(&serde_json::to_string(&by(&free)).unwrap()).unwrap();
    assert!(!free.exists());
}

#[test_id(tm4w1c8)]
#[test]
fn below_the_floor_a_worktree_is_busy_by_its_dwarf_lease_not_by_a_process_in_it() {
    let t = testkit::TempDir::new("sweep-worktree-lease");
    let run = t.path();
    let (leased, quiet) = (
        run.join("worktree/sp-aaa111"),
        run.join("worktree/sp-bbb222"),
    );
    for d in [&leased, &quiet] {
        std::fs::create_dir_all(d.join("target")).unwrap();
        std::fs::write(d.join("target/o"), b"x").unwrap();
    }
    let pidfile = run.join("dwarf-1-sp-aaa111.pid");
    std::fs::write(&pidfile, "1").unwrap();
    let deadline = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 600;
    std::fs::write(hel::reap::lease_file(&pidfile), deadline.to_string()).unwrap();
    let mut child = sleeper_in(&quiet);
    let snap = observed(run, u64::MAX);
    let busy_of = |id: &str| snap.candidates.iter().find(|c| c.id == id).unwrap().busy;
    assert!(busy_of("sp-aaa111"), "a live lease");
    assert!(!busy_of("sp-bbb222"), "a sleeping child in it");
    let input = |c: &Candidate| {
        serde_json::to_string(&Removal {
            candidate: c.clone(),
            idle_secs_min: 0,
        })
        .unwrap()
    };
    let c = |id: &str| snap.candidates.iter().find(|c| c.id == id).unwrap();
    assert!(remove_target_in(run, &input(c("sp-aaa111")))
        .unwrap_err()
        .contains("busy"));
    remove_target_in(run, &input(c("sp-bbb222"))).unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(leased.join("target").exists() && !quiet.join("target").exists());
}

#[test_id(tq8d2v5)]
#[test]
fn a_hold_pidfile_keeps_a_worktree_busy_through_observe_and_removal() {
    let t = testkit::TempDir::new("sweep-worktree-hold");
    let run = t.path();
    let d = run.join("worktree/sp-ccc333");
    std::fs::create_dir_all(d.join("target")).unwrap();
    std::fs::write(
        run.join("hold-sp-ccc333.pid"),
        std::process::id().to_string(),
    )
    .unwrap();
    let snap = observed(run, u64::MAX);
    assert!(snap.candidates[0].busy);
    let input = serde_json::to_string(&Removal {
        candidate: snap.candidates[0].clone(),
        idle_secs_min: 0,
    })
    .unwrap();
    assert!(remove_target_in(run, &input).unwrap_err().contains("busy"));
    assert!(d.join("target").exists());
}

#[test_id(tr5n7b1)]
#[test]
fn a_hand_target_is_removed_whatever_stands_in_it_and_spared_within_the_threshold() {
    let t = testkit::TempDir::new("sweep-hand-real");
    let root = t.path().join("scratch");
    let target = root.join("proj/target");
    std::fs::create_dir_all(target.join("debug")).unwrap();
    std::fs::write(target.join("debug/a.o"), b"x").unwrap();
    let roots = vec![root];
    let mut child = sleeper_in(&target);
    let _open = std::fs::File::open(target.join("debug/a.o")).unwrap();
    let day = std::time::Duration::from_secs(86_400);
    let now = std::time::SystemTime::now();
    assert!(
        observe_hand(&roots, now, 2 * 86_400).is_empty(),
        "written within the threshold"
    );
    let snap = observe_hand(&roots, now + 10 * day, 2 * 86_400);
    assert_eq!(snap.len(), 1);
    let input = serde_json::to_string(&snap[0]).unwrap();
    assert!(remove_hand(&input, &roots, now, 2 * 86_400)
        .unwrap_err()
        .contains("within the threshold"));
    assert!(target.exists());
    remove_hand(&input, &roots, now + 10 * day, 2 * 86_400).unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(!target.exists());
}
