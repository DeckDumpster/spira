//! `watch.off_box`: the row's topic says when the control store's newest off-box revision
//! falls behind, measured from what was uploaded.

use std::sync::{Arc, Mutex};

use runtime::ports::Clock;
use runtime::taskrig::{effects_runnable, TaskRig};
use spira_runtime::tasks::d::acceptance as acc;
use spira_runtime::tasks::e::watch_off_box::*;
use testkit::TempDir;

const BOUND_S: u64 = 90;
const CYCLE_S: u64 = 319;
const SNAPSHOT_S: u64 = 1_200;
const KEY_ERROR: &str = "AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY are not in the environment";

type World = Arc<Mutex<Result<Snapshot, String>>>;

fn head_120() -> Result<ShipHead, String> {
    Ok(ShipHead {
        head: 120,
        oldest_unshipped: None,
    })
}

fn config() -> Config {
    Config {
        max_age_s: BOUND_S,
        snapshot_s: SNAPSHOT_S,
        cycle_s: CYCLE_S,
    }
}

/// `head` against `shipped`, the first unshipped revision waiting since `since_ms`.
fn seen_since(head: u64, shipped: u64, last_error: Option<&str>, since_ms: u64) -> Snapshot {
    let oldest_unshipped = (head > shipped).then_some(Unshipped {
        rev: shipped + 1,
        since_ms,
    });
    Snapshot::Seen {
        head,
        oldest_unshipped,
        shipped,
        shipped_at_ms: 1_795_369_405_000,
        last_error: last_error.map(str::to_string),
        oldest_snapshot_ms: None,
    }
}

fn seen(head: u64, shipped: u64, last_error: Option<&str>) -> Snapshot {
    seen_since(head, shipped, last_error, 0)
}

fn registration() -> runtime::event::Registration {
    woken(WatchOffBox::new(config()))
}

fn settings() -> spira_runtime::Settings {
    acc::pinned_settings(&[]).expect("settings from the complete fixture")
}

fn woken(task: WatchOffBox) -> runtime::event::Registration {
    spira_runtime::waking(acc::row(NAME), &settings(), task.registration())
}

fn new_rig(reg: runtime::event::Registration) -> TaskRig {
    TaskRig::new(1, reg).unwrap().with_sweep()
}

/// What wakes the task when the shipper moves `shipped`.
fn shipped_moved(r: &mut TaskRig) {
    let shipped = (acc::row(NAME).files)(&settings())
        .into_iter()
        .find(|f| f.ends_with("shipped"))
        .unwrap();
    r.deliver_files(&[&shipped.to_string_lossy()]).unwrap();
}

fn store_moved(r: &mut TaskRig, rev: u64) {
    r.deliver(
        runtime::event::STORE_STREAM,
        runtime::StoreChanged {
            rev,
            keys: vec!["lifecycle/sp-x".into()],
            reload: false,
            ..Default::default()
        }
        .kind(),
    )
    .unwrap();
}

fn rig(world: &World) -> TaskRig {
    rig_with(world, config())
}

fn rig_with(world: &World, cfg: Config) -> TaskRig {
    let w = world.clone();
    let mut r = new_rig(woken(WatchOffBox::new(cfg)))
        .double(OBSERVE, move |_| {
            w.lock()
                .unwrap()
                .clone()
                .map(|s| serde_json::to_string(&s).unwrap())
        })
        .double(
            spira_runtime::watchers::WATCH_PUBLISH,
            |_| Ok(String::new()),
        );
    let (_, stream, kind) = WatchOffBox::boot();
    r.tick(stream, kind).unwrap();
    acc::assert_healthy(&r, STREAM);
    r
}

fn lines(r: &TaskRig) -> Vec<String> {
    crate::published(r)
        .into_iter()
        .flat_map(|c| {
            c.set
                .into_values()
                .map(|v| v.text)
                .chain(c.clear.into_iter().map(|s| format!("CLEAR {s}")))
                .collect::<Vec<_>>()
        })
        .collect()
}

fn run_for(r: &mut TaskRig, secs: u64) {
    for _ in 0..secs / 15 {
        r.advance(CADENCE_MS).unwrap();
    }
    acc::assert_healthy(r, STREAM);
}

fn stalled_world(error: Option<&str>) -> World {
    Arc::new(Mutex::new(Ok(seen(1_859_610, 1_859_605, error))))
}

fn grow(world: &World, by: u64) {
    if let Ok(Snapshot::Seen { head, .. }) = &mut *world.lock().unwrap() {
        *head += by;
    }
}

#[test_id(t8doxi1)]
#[test]
fn a_stalled_uploader_pages_once_with_the_wait_the_revision_and_the_error_and_once_more_when_current(
) {
    let world = stalled_world(Some(KEY_ERROR));
    let mut r = rig(&world);
    for _ in 0..(BOUND_S / 15 + 2) {
        grow(&world, 10);
        store_moved(&mut r, 1);
        r.advance(CADENCE_MS).unwrap();
    }
    let said = lines(&r);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].contains("RED: ")
            && said[0].contains("1859605")
            && said[0].contains(KEY_ERROR)
            && said[0].contains(&format!("past {BOUND_S}s")),
        "{said:?}"
    );
    for rev in 2..82 {
        grow(&world, 10);
        store_moved(&mut r, rev);
        r.advance(CADENCE_MS).unwrap();
    }
    assert_eq!(lines(&r).len(), 1, "the standing red says nothing more");
    let head = match &*world.lock().unwrap() {
        Ok(Snapshot::Seen { head, .. }) => *head,
        other => panic!("{other:?}"),
    };
    *world.lock().unwrap() = Ok(seen(head, head, None));
    shipped_moved(&mut r);
    r.advance(CADENCE_MS).unwrap();
    let said = lines(&r);
    assert_eq!(said.len(), 2, "{said:?}");
    assert_eq!(said[1], "CLEAR all", "{said:?}");
    run_for(&mut r, 600);
    assert_eq!(lines(&r).len(), 2);
}

#[test_id(tksy815)]
#[test]
fn a_stalled_stager_with_the_queue_empty_pages_the_same() {
    let world = stalled_world(None);
    let mut r = rig(&world);
    run_for(&mut r, CYCLE_S - 15);
    assert!(
        lines(&r).is_empty(),
        "inside the shipper's worst healthy cycle a wait with no refusal is not news"
    );
    run_for(&mut r, 60);
    let said = lines(&r);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].contains("RED: ")
            && said[0].contains("1859605")
            && said[0].contains("error: none")
            && said[0].contains(&format!("past {CYCLE_S}s")),
        "{said:?}"
    );
    run_for(&mut r, 600);
    assert_eq!(lines(&r).len(), 1);
}

#[test_id(tvhoh7u)]
#[test]
fn a_copy_that_follows_its_head_inside_the_bound_is_silent_and_so_is_an_idle_store() {
    let world: World = Arc::new(Mutex::new(Ok(seen(1_000, 1_000, None))));
    let mut r = rig(&world);
    for i in 0..400u64 {
        *world.lock().unwrap() = Ok(seen_since(
            1_000 + 10 * (i + 1),
            1_000 + 10 * i,
            None,
            r.clock.now_ms(),
        ));
        store_moved(&mut r, i + 1);
        r.advance(CADENCE_MS).unwrap();
    }
    assert!(lines(&r).is_empty(), "{:?}", lines(&r));
    *world.lock().unwrap() = Ok(seen(5_000, 5_000, None));
    shipped_moved(&mut r);
    run_for(&mut r, 6 * 3_600);
    assert!(
        lines(&r).is_empty(),
        "an idle store whose shipped is hours old is not behind"
    );
}

#[test_id(tj7vx9p)]
#[test]
fn an_observe_failing_past_the_bound_says_cannot_tell_with_the_probes_error_once() {
    let world: World = Arc::new(Mutex::new(Err("lc-serve: connection refused".into())));
    let mut r = rig(&world);
    run_for(&mut r, BOUND_S - 15);
    assert!(
        lines(&r).is_empty(),
        "inside the bound a failed observe is not yet news"
    );
    run_for(&mut r, 60);
    let said = lines(&r);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].contains("CANNOT TELL: ") && said[0].contains("lc-serve: connection refused"),
        "{said:?}"
    );
    run_for(&mut r, 600);
    assert_eq!(lines(&r).len(), 1);
    *world.lock().unwrap() = Ok(seen(7, 7, None));
    store_moved(&mut r, 1);
    r.advance(BOUND_S * 1_000).unwrap();
    assert!(
        lines(&r).last().is_some_and(|l| l.starts_with("CLEAR ")),
        "{:?}",
        lines(&r)
    );
}

#[test_id(t8skra3)]
#[test]
fn an_observe_that_times_out_past_the_bound_says_cannot_tell_too() {
    let world: World = Arc::new(Mutex::new(Ok(seen(1, 1, None))));
    let mut r =
        new_rig(registration())
            .timing_out()
            .double(
                spira_runtime::watchers::WATCH_PUBLISH,
                |_| Ok(String::new()),
            );
    let (_, stream, kind) = WatchOffBox::boot();
    r.tick(stream, kind).unwrap();
    run_for(&mut r, BOUND_S + 60);
    let said = lines(&r);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].contains("CANNOT TELL: ") && said[0].contains("timed out"),
        "{said:?}"
    );
    drop(world);
}

#[test_id(tbw6hry)]
#[test]
fn a_restart_mid_red_neither_pages_again_nor_loses_the_crossing() {
    let world = stalled_world(Some(KEY_ERROR));
    let mut r = rig(&world);
    run_for(&mut r, BOUND_S + 30);
    assert_eq!(lines(&r).len(), 1);
    r.reopen(registration()).unwrap();
    let (_, stream, kind) = WatchOffBox::boot();
    r.tick(stream, kind).unwrap();
    run_for(&mut r, 300);
    assert_eq!(lines(&r).len(), 1, "{:?}", lines(&r));
    *world.lock().unwrap() = Ok(seen(1_859_610, 1_859_610, None));
    shipped_moved(&mut r);
    r.advance(CADENCE_MS).unwrap();
    assert!(
        lines(&r).last().is_some_and(|l| l.starts_with("CLEAR ")),
        "the red survived the restart: {:?}",
        lines(&r)
    );
}

#[test_id(trqodug)]
#[test]
fn the_clock_of_a_wait_survives_a_restart() {
    let world = stalled_world(None);
    let mut r = rig(&world);
    run_for(&mut r, CYCLE_S - 30);
    assert!(lines(&r).is_empty());
    r.reopen(registration()).unwrap();
    let (_, stream, kind) = WatchOffBox::boot();
    r.tick(stream, kind).unwrap();
    run_for(&mut r, 60);
    assert_eq!(
        lines(&r).len(),
        1,
        "the wait counts from before the restart: {:?}",
        lines(&r)
    );
}

#[test_id(t1pz7wk)]
#[test]
fn a_staged_snapshot_past_its_bound_pages_with_its_own_wording_and_clears() {
    let stale = |at: Option<u64>| {
        Ok(Snapshot::Seen {
            oldest_unshipped: None,
            head: 9,
            shipped: 9,
            shipped_at_ms: 1,
            last_error: None,
            oldest_snapshot_ms: at,
        })
    };
    let world: World = Arc::new(Mutex::new(stale(Some(0))));
    let mut r = rig(&world);
    run_for(&mut r, SNAPSHOT_S - 60);
    assert!(lines(&r).is_empty());
    run_for(&mut r, 120);
    let said = lines(&r);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].contains("RED: ")
            && said[0].contains("snapshot")
            && said[0].contains(&format!("past {SNAPSHOT_S}s")),
        "{said:?}"
    );
    run_for(&mut r, 300);
    assert_eq!(lines(&r).len(), 1);
    *world.lock().unwrap() = stale(None);
    let staged = (acc::row(NAME).files)(&settings())
        .into_iter()
        .find(|f| f.ends_with("snapshot"))
        .unwrap();
    r.deliver_files(&[&staged.join("7").to_string_lossy()])
        .unwrap();
    r.advance(CADENCE_MS).unwrap();
    assert!(
        lines(&r).last().is_some_and(|l| l == "CLEAR all"),
        "{:?}",
        lines(&r)
    );
}

#[test_id(ti1k80d)]
#[test]
fn no_destination_is_never_red() {
    let world: World = Arc::new(Mutex::new(Ok(Snapshot::NoDestination)));
    let mut r = rig(&world);
    run_for(&mut r, 3_600);
    assert!(lines(&r).is_empty());
}

#[test_id(tke398n)]
#[test]
fn the_real_observe_reads_shipped_and_the_drains_error_and_refuses_a_missing_or_unreadable_shipped()
{
    let dir = TempDir::new("off-box-observe");
    let head = || {
        Ok(ShipHead {
            head: 120,
            oldest_unshipped: None,
        })
    };
    assert!(
        observe_dir("s3://b/p/", dir.path(), head).is_err(),
        "an absent shipped is an error, never 0"
    );
    std::fs::write(dir.path().join("shipped"), "junk").unwrap();
    assert!(
        observe_dir("s3://b/p/", dir.path(), head).is_err(),
        "an unparsable shipped is an error"
    );
    std::fs::write(dir.path().join("shipped"), "100\n").unwrap();
    match observe_dir("s3://b/p/", dir.path(), head).unwrap() {
        Snapshot::Seen {
            head,
            shipped,
            shipped_at_ms,
            last_error,
            oldest_snapshot_ms,
            ..
        } => {
            assert_eq!(
                (head, shipped, last_error, oldest_snapshot_ms),
                (120, 100, None, None)
            );
            assert!(shipped_at_ms > 1_700_000_000_000, "{shipped_at_ms}");
        }
        other => panic!("{other:?}"),
    }
    std::fs::write(
        dir.path().join("last-drain.json"),
        r#"{"at_ms":1,"kind":"revlog","uploaded":0,"error":"403"}"#,
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("queue/snapshot")).unwrap();
    std::fs::write(dir.path().join("queue/snapshot/7"), "x").unwrap();
    match observe_dir("s3://b/p/", dir.path(), head).unwrap() {
        Snapshot::Seen {
            last_error,
            oldest_snapshot_ms,
            ..
        } => assert_eq!(
            (last_error.as_deref(), oldest_snapshot_ms.is_some()),
            (Some("403"), true)
        ),
        other => panic!("{other:?}"),
    }
    let asked = Mutex::new(false);
    assert_eq!(
        observe_dir("", dir.path(), || {
            *asked.lock().unwrap() = true;
            Err("unasked".into())
        })
        .unwrap(),
        Snapshot::NoDestination
    );
    assert!(
        !*asked.lock().unwrap(),
        "no destination asks lc-serve nothing"
    );
    assert!(
        observe_dir("s3://b/p/", dir.path(), || Err("no control store".into()))
            .unwrap_err()
            .contains("no control store")
    );
}

#[test_id(tky6u2b)]
#[test]
fn t1_the_row_declares_the_store_and_ship_directory_it_decides_from_and_no_period() {
    let t = acc::row(NAME);
    assert_eq!(
        (t.stream(), t.effects, t.keys.concat()),
        (STREAM, EFFECTS, KEYS.to_vec())
    );
    let s = acc::pinned_settings(&[(DIR_KEY, "ship/elsewhere")])
        .expect("settings from the complete fixture");
    assert_eq!((t.cadence_ms)(&s), 15_000);
    assert!(
        t.period.is_none(),
        "no period: a deadline or a change wakes it"
    );
    assert_eq!(
        t.reads.prefixes(),
        [
            "lifecycle/",
            "planning/",
            "batches/",
            "readiness/",
            "deliveries/"
        ]
    );
    let files: Vec<String> = (t.files)(&s)
        .iter()
        .map(|f| f.display().to_string())
        .collect();
    let dir = std::path::Path::new("ship/elsewhere");
    let want: Vec<String> = ["shipped", "last-drain.json", "queue/snapshot"]
        .iter()
        .map(|f| dir.join(f).display().to_string())
        .collect();
    assert_eq!(files, want);
    assert_eq!(
        Config::pinned().map(|_| ()),
        Ok(()),
        "every key resolves through the config door"
    );
    let mut r = TaskRig::new(1, (t.build)(&s)).unwrap();
    let (_, stream, kind) = (t.boot)();
    r.tick(stream, kind).unwrap();
    assert_eq!(
        r.requested()
            .iter()
            .map(|q| q.name.as_str())
            .collect::<Vec<_>>(),
        [OBSERVE]
    );
}

#[test_id(tf0u05h)]
#[test]
fn t4_every_effect_has_a_runner_and_a_double_and_the_module_spawns_nothing() {
    assert_eq!(
        acc::launcher(&acc::module_source("e/watch_off_box.rs")),
        None
    );
    let real: Vec<&str> = spira_runtime::tasks::routes().keys().copied().collect();
    let names = sim::doubles::service().names();
    let sim: Vec<&str> = names.iter().map(String::as_str).collect();
    assert_eq!(effects_runnable(EFFECTS, &real, &sim), Ok(()));
}

#[test_id(tyaaqin)]
#[test]
fn the_carry_is_kept_as_rows_and_a_boot_repeats_no_page() {
    let red = || rig(&stalled_world(Some(KEY_ERROR)));
    let mut r = red();
    run_for(&mut r, BOUND_S + 30);
    let rows = spira_runtime::tasks::a::kit::assert_kept_as_rows(&r, NAME);
    assert_eq!(
        rows,
        [
            "blind_red",
            "blind_since_ms",
            "red",
            "snapshot_red",
            "watch"
        ]
    );
    spira_runtime::tasks::a::kit::assert_boot_matches_an_unstopped_run(
        red,
        registration,
        STREAM,
        runtime::event::EventKind::new(TICK, ""),
    );
}

#[test_id(tyjr72g)]
#[test]
fn removing_the_destination_clears_both_open_pages() {
    let stale = Ok(Snapshot::Seen {
        oldest_unshipped: Some(Unshipped {
            rev: 6,
            since_ms: 0,
        }),
        head: 9,
        shipped: 5,
        shipped_at_ms: 1,
        last_error: None,
        oldest_snapshot_ms: Some(0),
    });
    let world: World = Arc::new(Mutex::new(stale));
    let mut r = rig(&world);
    run_for(&mut r, SNAPSHOT_S + 60);
    assert_eq!(lines(&r).len(), 2, "{:?}", lines(&r));
    *world.lock().unwrap() = Ok(Snapshot::NoDestination);
    shipped_moved(&mut r);
    r.advance(CADENCE_MS).unwrap();
    let said = lines(&r);
    assert_eq!(said.len(), 3, "{said:?}");
    assert!(
        said[1].contains("snapshot"),
        "both are held on the one subject: {said:?}"
    );
    assert_eq!(said[2], "CLEAR all", "{said:?}");
}

const SHAPE_MAX_AGE_S: u64 = 60;

fn shape_config() -> Config {
    Config {
        max_age_s: SHAPE_MAX_AGE_S,
        ..config()
    }
}

#[test_id(tn1xsn4)]
#[test]
fn the_waits_the_scheduler_stalls_make_page_nothing() {
    // A stall's clock starts when the scheduler first answers it.
    let drained = || Ok(seen(10, 10, None));
    let stalled = || Ok(seen(11, 10, None));
    let blind = || Err("lc-serve: connection refused".to_string());
    let shapes: [Vec<(Result<Snapshot, String>, u64)>; 5] = [
        vec![(stalled(), 75), (drained(), 30)],
        vec![(stalled(), 60), (drained(), 30)],
        vec![(stalled(), 90), (blind(), 15), (drained(), 30)],
        vec![
            (stalled(), 60),
            (drained(), 15),
            (Ok(seen(12, 10, None)), 60),
            (drained(), 30),
        ],
        vec![(blind(), 30), (drained(), 600)],
    ];
    for (n, shape) in shapes.into_iter().enumerate() {
        let world: World = Arc::new(Mutex::new(drained()));
        let mut r = rig_with(&world, shape_config());
        for (mut answer, secs) in shape {
            if let Ok(Snapshot::Seen {
                oldest_unshipped: Some(u),
                ..
            }) = &mut answer
            {
                u.since_ms = r.clock.now_ms();
            }
            *world.lock().unwrap() = answer;
            shipped_moved(&mut r);
            run_for(&mut r, secs);
        }
        assert!(lines(&r).is_empty(), "shape {n}: {:?}", lines(&r));
    }
}

#[test_id(ts7b6xs)]
#[test]
fn a_refused_revlog_drain_pages_past_the_bound_and_an_error_free_stall_only_past_the_cycle() {
    let world = stalled_world(Some(KEY_ERROR));
    let mut r = rig_with(&world, shape_config());
    run_for(&mut r, SHAPE_MAX_AGE_S - 15);
    assert!(lines(&r).is_empty());
    run_for(&mut r, 30);
    assert_eq!(lines(&r).len(), 1, "{:?}", lines(&r));
    assert!(lines(&r)[0].contains(KEY_ERROR), "{:?}", lines(&r));
    let world = stalled_world(None);
    let mut r = rig_with(&world, shape_config());
    run_for(&mut r, CYCLE_S + 30);
    run_for(&mut r, 600);
    assert_eq!(lines(&r).len(), 1, "{:?}", lines(&r));
}

#[test_id(t3x44cj)]
#[test]
fn a_snapshot_drains_refusal_is_not_a_run_uploads() {
    let dir = TempDir::new("off-box-snapshot-refusal");
    std::fs::write(dir.path().join("shipped"), "100\n").unwrap();
    std::fs::write(
        dir.path().join("last-drain.json"),
        r#"{"at_ms":1,"kind":"snapshot","uploaded":0,"error":"403"}"#,
    )
    .unwrap();
    match observe_dir("s3://b/p/", dir.path(), head_120).unwrap() {
        Snapshot::Seen { last_error, .. } => assert_eq!(last_error, None),
        other => panic!("{other:?}"),
    }
    std::fs::write(
        dir.path().join("last-drain.json"),
        r#"{"at_ms":1,"kind":"revlog","uploaded":0,"error":"403"}"#,
    )
    .unwrap();
    match observe_dir("s3://b/p/", dir.path(), head_120).unwrap() {
        Snapshot::Seen { last_error, .. } => assert_eq!(last_error.as_deref(), Some("403")),
        other => panic!("{other:?}"),
    }
}

#[test_id(tmbj1jp)]
#[test]
fn a_standing_red_survives_an_err_and_blindness_says_cannot_tell_once_across_a_reopen_then_clears()
{
    let world = stalled_world(Some(KEY_ERROR));
    let mut r = rig(&world);
    run_for(&mut r, BOUND_S + 30);
    assert_eq!(lines(&r).len(), 1);
    *world.lock().unwrap() = Err("lc-serve: connection refused".into());
    store_moved(&mut r, 1);
    run_for(&mut r, BOUND_S - 15);
    assert_eq!(
        lines(&r).len(),
        1,
        "an Err inside the bound neither clears the RED nor adds a line: {:?}",
        lines(&r)
    );
    run_for(&mut r, 60);
    let said = lines(&r);
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(
        said[1].contains("CANNOT TELL: ") && said[1].contains("stands"),
        "{said:?}"
    );
    r.reopen(registration()).unwrap();
    let (_, stream, kind) = WatchOffBox::boot();
    r.tick(stream, kind).unwrap();
    run_for(&mut r, 600);
    assert_eq!(
        lines(&r).len(),
        2,
        "blindness is said once, across a reopen: {:?}",
        lines(&r)
    );
    *world.lock().unwrap() = Ok(seen(1_859_610, 1_859_610, None));
    store_moved(&mut r, 2);
    r.advance(BOUND_S * 1_000).unwrap();
    let said = lines(&r);
    assert_eq!(said.len(), 3, "{said:?}");
    assert_eq!(said[2], "CLEAR all", "{said:?}");
    run_for(&mut r, 600);
    assert_eq!(lines(&r).len(), 3);
}

#[test_id(tqwenws)]
#[test]
fn the_cycle_is_an_upload_deadline_plus_the_staging_period_plus_two_ship_ticks() {
    assert_eq!(cycle_s(60, 2), 319);
    assert_eq!(cycle_s(100, 4), 300 + 25 + 8);
    assert_eq!(cycle_s(8, 5), 300 + 5 + 10);
}

#[test_id(tw2w1y7)]
#[test]
fn a_snapshot_refusal_beside_a_stalled_revlog_pages_only_past_the_cycle() {
    let dir = TempDir::new("off-box-snapshot-stall");
    std::fs::write(dir.path().join("shipped"), "100\n").unwrap();
    std::fs::write(
        dir.path().join("last-drain.json"),
        r#"{"at_ms":1,"kind":"snapshot","uploaded":0,"error":"403"}"#,
    )
    .unwrap();
    let observed = observe_dir("s3://b/p/", dir.path(), || {
        Ok(ShipHead {
            head: 120,
            oldest_unshipped: Some(Unshipped {
                rev: 101,
                since_ms: 0,
            }),
        })
    })
    .unwrap();
    let world: World = Arc::new(Mutex::new(Ok(observed)));
    let mut r = rig(&world);
    run_for(&mut r, CYCLE_S - 15);
    assert!(lines(&r).is_empty(), "{:?}", lines(&r));
    run_for(&mut r, 45);
    assert_eq!(lines(&r).len(), 1, "{:?}", lines(&r));
}

#[test_id(t6lmbmp)]
#[test]
fn a_ship_status_with_no_waiting_key_is_blindness_and_not_nothing_waiting() {
    assert_eq!(
        ShipHead::parse(r#"{"head":7,"oldest_unshipped":null}"#),
        Ok(ShipHead {
            head: 7,
            oldest_unshipped: None
        })
    );
    assert_eq!(
        ShipHead::parse(r#"{"head":7,"oldest_unshipped":{"rev":6,"since_ms":9}}"#),
        Ok(ShipHead {
            head: 7,
            oldest_unshipped: Some(Unshipped {
                rev: 6,
                since_ms: 9
            })
        })
    );
    assert!(ShipHead::parse(r#"{"head":7}"#)
        .unwrap_err()
        .contains("oldest_unshipped"));
    assert!(ShipHead::parse(r#"{"oldest_unshipped":null}"#)
        .unwrap_err()
        .contains("head"));
}

#[test_id(tw42opj)]
#[test]
fn an_idle_store_with_a_destination_asks_the_observe_once_in_a_virtual_day_through_the_row() {
    let world: World = Arc::new(Mutex::new(Ok(seen(1_000, 1_000, None))));
    let mut r = rig(&world);
    r.advance(24 * 3_600_000).unwrap();
    let looks: Vec<u64> = r
        .requested()
        .iter()
        .filter(|q| q.name == OBSERVE)
        .map(|q| q.at)
        .collect();
    assert_eq!(looks, [0]);
    assert!(acc::row(NAME).period.is_none());
}

#[test_id(t0sy77e)]
#[test]
fn a_standing_cannot_tell_is_looked_at_once_and_clears_when_the_store_moves_and_answers() {
    let world: World = Arc::new(Mutex::new(Err("lc-serve: connection refused".into())));
    let mut r = rig(&world);
    r.advance(24 * 3_600_000).unwrap();
    let looks = r.requested().iter().filter(|q| q.name == OBSERVE).count() as u64;
    assert_eq!(
        looks, 2,
        "the first look and the blindness crossing, then none in a blind day"
    );
    assert_eq!(lines(&r).len(), 1, "{:?}", lines(&r));
    *world.lock().unwrap() = Ok(seen(7, 7, None));
    store_moved(&mut r, 1);
    r.advance(BOUND_S * 1_000).unwrap();
    assert!(
        lines(&r).last().is_some_and(|l| l.starts_with("CLEAR ")),
        "{:?}",
        lines(&r)
    );
}
