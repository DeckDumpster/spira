//! `sweep.reclaim` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by the host paths it declares, asking the program that owns the host
//! to observe and then for each clean-up, and resuming the pass the earlier release journaled.

use std::sync::Arc;

use deciders::sweep_reclaim::{
    Backlog, CacheFile, Candidate, Decide, LogFile, Repo, Snapshot, Verdict, CACHE_CAP_KEY,
    CACHE_DIR_KEY, CADENCE_KEY, CAP_LOG, LOG_CAP_KEY, LOG_KEEP_KEY, MAINTAIN, NAME, OBSERVE,
    REMOVE_TMP, STORE_ROOT_KEY, TMP_IDLE_KEY, TMP_ROOT_KEY, TRIM_CACHE,
};
use runtime::journal::{Journal, StateRow, Turn};
use runtime::taskrig::TaskRig;

use super::{declared_wake, registered, rig_of, Given, Pins};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const GIB: u64 = 1 << 30;

fn set() -> Vec<(&'static str, &'static str)> {
    vec![
        (CADENCE_KEY, "7200"),
        (CACHE_CAP_KEY, "2"),
        (TMP_IDLE_KEY, "2"),
        (LOG_CAP_KEY, "1"),
        (LOG_KEEP_KEY, "3"),
        (CACHE_DIR_KEY, ""),
        (STORE_ROOT_KEY, ""),
        (TMP_ROOT_KEY, ""),
        ("SPIRA_RUN", ""),
        ("SPIRA_WIKI", ""),
    ]
}

fn snapshot() -> String {
    serde_json::to_string(&Snapshot {
        repos: vec![Repo {
            name: "wiki".into(),
            path: "wiki-here".into(),
            error: String::new(),
            backlog: Some(Backlog {
                loose: 500,
                unindexed_packs: 0,
            }),
        }],
        cache: vec![CacheFile {
            mtime: 1,
            bytes: 3 * GIB,
            path: "cache/a".into(),
        }],
        tmp: vec![Candidate {
            path: "tmp/old".into(),
            bytes: 1,
            age: 9,
            verdict: Verdict::Reclaim,
        }],
        logs: vec![LogFile {
            path: "run/big.log".into(),
            bytes: 5 << 20,
        }],
    })
    .unwrap()
}

fn rig() -> (TaskRig, String, runtime::event::EventKind) {
    let (declared, reg) = registered::<Decide>(DECLARATION, ROW, &set());
    let (rig, stream, tick) = rig_of(&declared, reg, Arc::new(Given::default()));
    let rig = rig
        .double(OBSERVE, |_| Ok(snapshot()))
        .double(REMOVE_TMP, |_| Ok("reclaimed".into()))
        .double(MAINTAIN, |_| Ok("maintained".into()))
        .double(TRIM_CACHE, |_| Ok("trimmed".into()))
        .double(CAP_LOG, |_| Ok("capped".into()));
    (rig, stream, tick)
}

fn asked(rig: &TaskRig) -> Vec<(String, String, bool)> {
    rig.requested()
        .iter()
        .map(|r| (r.name.clone(), r.key.clone(), r.journaled))
        .collect()
}

fn journal_state(rig: &mut TaskRig, phase: &str, pending: &str) {
    let rows = [("phase", phase), ("pending", pending)].map(|(skey, value)| StateRow {
        task: NAME.into(),
        skey: skey.into(),
        value: value.into(),
        at: 0,
    });
    rig.journal
        .commit(&Turn {
            state: rows.to_vec(),
            tasks: [NAME.to_string()].into(),
            ..Turn::default()
        })
        .expect("the carry is stored");
}

#[test_id(tu6p1fz)]
#[test]
fn the_directory_alone_declares_the_stream_the_five_requests_their_pools_and_no_period() {
    let (declared, _) = registered::<Decide>(DECLARATION, ROW, &set());
    assert_eq!(declared.name, NAME);
    assert_eq!(declared.stream.as_deref(), Some("task.sweep.reclaim"));
    assert_eq!(
        declared.effects,
        [OBSERVE, TRIM_CACHE, MAINTAIN, REMOVE_TMP, CAP_LOG]
    );
    assert_eq!(
        declared.pools.get(MAINTAIN),
        Some(&task_declaration::Pool::Git)
    );
    assert_eq!(
        declared.pools.get(OBSERVE),
        Some(&task_declaration::Pool::Store)
    );
    assert_eq!(
        declared.pools.get(REMOVE_TMP),
        None,
        "the removals run in the host pool"
    );
    assert!(
        declared.reads.is_empty() && declared.wakes.is_empty(),
        "no store row is read"
    );
    assert_eq!(
        declared.period, None,
        "a task runs on a cause, not on a period"
    );
    assert!(declared.signal.is_empty(), "nothing here is a signal");
}

#[test_id(tj2d8vc)]
#[test]
fn the_row_wakes_on_the_cache_the_tmp_root_and_the_run_directory_at_least_the_cadence_apart() {
    let run = testkit::TempDir::new("reclaim-wake");
    let (declared, _) = registered::<Decide>(DECLARATION, ROW, &set());
    let cache = run.path().join("cache-here");
    let tmp = run.path().join("tmp-here");
    let named = |cache_dir: &str, store_root: &str| {
        let (cache_dir, store_root, tmp) = (
            cache_dir.to_string(),
            store_root.to_string(),
            tmp.display().to_string(),
        );
        let mut config = set();
        config.retain(|(k, _)| ![CACHE_DIR_KEY, STORE_ROOT_KEY, TMP_ROOT_KEY].contains(k));
        let config: Vec<(&str, &str)> = config
            .into_iter()
            .chain([
                (CACHE_DIR_KEY, cache_dir.as_str()),
                (STORE_ROOT_KEY, store_root.as_str()),
                (TMP_ROOT_KEY, tmp.as_str()),
            ])
            .collect();
        declared_wake::<Decide>(&declared, &Pins::of(&config, run.path()))
    };
    let wake = named(&cache.display().to_string(), "");
    assert_eq!(wake.min_gap_ms, 7_200_000);
    assert!(wake.reads.is_empty(), "the store is never a cause");
    for path in [&cache, &tmp, &run.path().to_path_buf()] {
        assert!(
            wake.files.contains(path),
            "{path:?} not in {:?}",
            wake.files
        );
    }
    let store = run.path().join("store-root");
    let fallback = named("", &store.display().to_string());
    assert!(fallback.files.contains(&store) && !fallback.files.contains(&cache));
    let default = named("", "");
    assert!(
        default.files.contains(&run.path().join("sccache-dav")),
        "{:?}",
        default.files
    );
}

#[test_id(tq5n0yh)]
#[test]
fn a_wake_observes_and_then_asks_each_clean_up_under_its_key_with_the_maintenance_journaled() {
    let (mut rig, stream, tick) = rig();
    rig.tick(&stream, tick).expect("the tick runs");
    assert_eq!(
        asked(&rig),
        [
            (OBSERVE.to_string(), OBSERVE.to_string(), false),
            (REMOVE_TMP.to_string(), "tmp/old:9".to_string(), true),
            (MAINTAIN.to_string(), "maintain:wiki".to_string(), true),
            (TRIM_CACHE.to_string(), "cache".to_string(), true),
            (
                CAP_LOG.to_string(),
                "log:run/big.log:5242880".to_string(),
                true
            ),
        ]
    );
}

#[test_id(tw7a3kp)]
#[test]
fn the_pass_the_earlier_release_journaled_as_reclaiming_is_resumed_so_a_wake_asks_nothing() {
    let (mut fresh, stream, tick) = rig();
    fresh.tick(&stream, tick.clone()).expect("the tick runs");
    assert_eq!(asked(&fresh).len(), 5, "a fresh engine observes and acts");
    let (mut resumed, _, _) = rig();
    journal_state(&mut resumed, "\"reclaiming\"", "2");
    let (_, reg) = registered::<Decide>(DECLARATION, ROW, &set());
    resumed.reopen(reg).expect("the runtime restarts");
    resumed.tick(&stream, tick).expect("the tick runs");
    assert_eq!(
        asked(&resumed),
        [],
        "the pass in flight is not started over"
    );
}

#[test_id(tk9b4ms)]
#[test]
fn the_pass_the_earlier_release_journaled_as_observing_is_resumed_so_a_wake_observes_again() {
    let (mut resumed, stream, tick) = rig();
    journal_state(&mut resumed, "\"observing\"", "0");
    let (_, reg) = registered::<Decide>(DECLARATION, ROW, &set());
    resumed.reopen(reg).expect("the runtime restarts");
    resumed.tick(&stream, tick).expect("the tick runs");
    assert_eq!(asked(&resumed)[0].0, OBSERVE);
}
