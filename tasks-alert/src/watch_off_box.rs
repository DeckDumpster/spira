//! `watch.off_box`'s row: its decision is the `watch-off-box` decider's, called on the decider
//! contract with the store's `ship-status` as a declared fact; here is the observe that reads the
//! ship directory for it.

use std::collections::BTreeMap;
use std::path::Path;

use decider::Decider;
use runtime::event::*;
use spira_config::process::cfg;
use state_store_sqlite::durability::revlog::{REVLOG, SNAPSHOT};
use state_store_sqlite::durability::ship;
use task_kernel::decide::{Decides, Wiring};

use crate::peers::{LastDrain, LAST_DRAIN};

pub use deciders::watch_off_box::*;

fn mtime_ms(path: &Path) -> Result<u64, String> {
    let t = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .map_err(|e| format!("{}: {e}", path.display()))?;
    t.duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// What `dir` says; `Err` when it cannot be read.
pub fn observe_dir(url: &str, dir: &Path) -> Result<Shipped, String> {
    if url.is_empty() {
        return Ok(Shipped::NoDestination);
    }
    let marker = dir.join("shipped");
    let text =
        std::fs::read_to_string(&marker).map_err(|e| format!("{}: {e}", marker.display()))?;
    let shipped = text
        .trim()
        .parse::<u64>()
        .map_err(|_| format!("{}: not a revision: {:?}", marker.display(), text.trim()))?;
    let shipped_at_ms = mtime_ms(&marker)?;
    let last = dir.join(LAST_DRAIN);
    let last_error = match std::fs::read_to_string(&last) {
        Ok(t) => {
            let drain = serde_json::from_str::<LastDrain>(&t)
                .map_err(|e| format!("{}: {e}", last.display()))?;
            drain.error.filter(|_| drain.kind == REVLOG)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("{}: {e}", last.display())),
    };
    let staged = dir.join("queue").join(SNAPSHOT);
    let oldest_snapshot_ms = ship::names(&runtime::ports::RealFs, &staged)?
        .iter()
        .filter_map(|n| mtime_ms(&staged.join(n)).ok())
        .min();
    Ok(Shipped::Seen {
        shipped,
        shipped_at_ms,
        last_error,
        oldest_snapshot_ms,
    })
}

/// The ship directory's files the observe reads: a change to one wakes the task.
pub fn files<S: task_kernel::Settings>(s: &S) -> Vec<std::path::PathBuf> {
    let dir = ship::dir_at(s.task_config().get(DIR_KEY).cloned(), s.run_dir());
    vec![
        dir.join("shipped"),
        dir.join(LAST_DRAIN),
        dir.join("queue").join(SNAPSHOT),
    ]
}

/// The runner of [`OBSERVE`].
pub fn observe(run: &Path) -> Result<String, String> {
    let dir = ship::dir_at(Some(cfg(DIR_KEY)?), run);
    let seen = observe_dir(&cfg(URL_KEY)?, &dir)?;
    serde_json::to_string(&seen).map_err(|e| e.to_string())
}

/// A row whose config was refused: it decides nothing, and the scheduler's status names why.
struct Refused;

impl Handler for Refused {
    fn interests(&self) -> &[EventKindTag] {
        &[]
    }

    fn handle(&self, _: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
        vec![]
    }
}

/// The decider on its own stream, with `ship-status` fetched by the scheduler; a config value
/// it refuses stops this row alone.
pub fn registration(pinned: &BTreeMap<String, String>) -> Registration {
    let values = decider::Values::of(pinned.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let rows = runtime::row_codec!(STREAM, STATE, ROW_PARTS);
    let config = match Decide::configure(&values) {
        Ok(config) => config,
        Err(why) => {
            return Registration::new(NAME, Refused)
                .with_refused(Some(why))
                .with_rows(rows)
        }
    };
    let decide = Decide::default();
    let asks = decide.declares().to_vec();
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: HEARD,
        source: None,
    };
    Registration::new(NAME, Decides::new(decide, config, wiring))
        .with_facts(&asks)
        .with_rows(rows)
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("watch.off_box/boot", STREAM, EventKind::new(TICK, ""))
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Field("blind_since_ms"),
    runtime::rows::Part::Field("red"),
    runtime::rows::Part::Field("snapshot_red"),
    runtime::rows::Part::Field("blind_red"),
    runtime::rows::Part::Field("watch"),
];

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Only(&[
            "lifecycle/",
            "planning/",
            "batches/",
            "readiness/",
            "deliveries/",
        ]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot,
        cadence_ms: |_| CADENCE_MS,
        files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[(OBSERVE, |e, _, s| {
            e.watch_track(&s.input);
            observe(e.run_dir())
        })],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| registration(&task_kernel::shape::pin(s, NAME, KEYS)),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] =
    &[("watch.off_box.observe", runtime::pools::EffectClass::Store)];

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::taskrig::TaskRig;

    fn pinned(max_age: &str) -> BTreeMap<String, String> {
        KEYS.iter()
            .map(|k| (k.to_string(), "60".to_string()))
            .chain([(MAX_AGE_KEY.to_string(), max_age.to_string())])
            .collect()
    }

    #[test_id(tc4n04g)]
    #[test]
    fn the_deciders_copy_of_the_shippers_cycle_is_the_shippers_own() {
        for (max_age, ship_s) in [(0, 0), (60, 30), (3_600, 30), (3_600, 1_200), (u64::MAX, 7)] {
            let stage_s = ship::stage_every_ms(ship_s, max_age) / 1_000;
            let theirs = crate::peers::PUT_DEADLINE
                .as_secs()
                .saturating_add(stage_s)
                .saturating_add(ship_s.saturating_mul(2));
            assert_eq!(cycle_s(max_age, ship_s), theirs, "{max_age} {ship_s}");
        }
        assert_eq!(PUT_DEADLINE_S, crate::peers::PUT_DEADLINE.as_secs());
    }

    #[test_id(t1q3a8x)]
    #[test]
    fn a_refused_bound_stops_this_row_alone_naming_the_key_and_a_good_one_asks_the_observe() {
        let (_, stream, tick) = boot();
        let mut refused = TaskRig::new(1, registration(&pinned("soon"))).unwrap();
        refused.tick(stream, tick.clone()).unwrap();
        assert!(refused.requested().is_empty());
        let why = refused.engine().status().tasks[0].refused.clone().unwrap();
        assert!(why.contains(MAX_AGE_KEY), "{why}");
        let mut built = TaskRig::new(1, registration(&pinned("600"))).unwrap();
        built.tick(stream, tick).unwrap();
        let asked: Vec<_> = built.requested().iter().map(|q| q.name.as_str()).collect();
        assert_eq!(asked, [OBSERVE]);
    }

    #[test_id(tlbdtfm)]
    #[test]
    fn the_ship_directory_is_read_and_a_missing_or_unreadable_marker_is_an_error() {
        let dir = testkit::TempDir::new("off-box-dir");
        assert_eq!(observe_dir("", dir.path()), Ok(Shipped::NoDestination));
        let missing = observe_dir("s3://b", dir.path()).unwrap_err();
        assert!(missing.contains("shipped"), "{missing}");
        std::fs::write(dir.path().join("shipped"), "x\n").unwrap();
        let unparsable = observe_dir("s3://b", dir.path()).unwrap_err();
        assert!(unparsable.contains("not a revision"), "{unparsable}");
        std::fs::write(dir.path().join("shipped"), "7\n").unwrap();
        std::fs::write(
            dir.path().join(LAST_DRAIN),
            r#"{"kind":"revlog","error":"403"}"#,
        )
        .unwrap();
        let Ok(Shipped::Seen {
            shipped,
            last_error,
            oldest_snapshot_ms,
            ..
        }) = observe_dir("s3://b", dir.path())
        else {
            panic!("a readable directory is seen");
        };
        assert_eq!(
            (shipped, last_error.as_deref(), oldest_snapshot_ms),
            (7, Some("403"), None)
        );
        std::fs::write(
            dir.path().join(LAST_DRAIN),
            r#"{"kind":"snapshot","error":"403"}"#,
        )
        .unwrap();
        let Ok(Shipped::Seen { last_error, .. }) = observe_dir("s3://b", dir.path()) else {
            panic!("a readable directory is seen");
        };
        assert_eq!(
            last_error, None,
            "a snapshot drain's error is not a run upload's"
        );
    }
}
