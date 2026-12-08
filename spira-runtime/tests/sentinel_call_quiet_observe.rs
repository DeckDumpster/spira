//! A `sentinel-call` observe, and the plan pool's read in `sentinel-pass`, whose local inputs have
//! not moved since the last read run none of the gather again: no rune file, run-directory file,
//! fleet listing or `rune-exclude`. A change to any one of them is read in full.

#[macro_use]
extern crate spira_test_id;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use runtime::units::{
    ScriptedUnits, UnitDetail, UnitFacts, UnitHandle, UnitSpec, UnitState, Units,
};
use spira_runtime::tasks::a::sentinel_call::{
    gathers_run, local_key, observe, Carry, ObserveIn, Snapshot,
};

/// The scripted manager, counting how often the fleet is listed.
struct Counting {
    inner: ScriptedUnits,
    listed: AtomicU64,
}

impl Units for Counting {
    fn start(&self, spec: &UnitSpec) -> runtime::Result<UnitHandle> {
        self.inner.start(spec)
    }
    fn stop(&self, h: &UnitHandle) -> runtime::Result<()> {
        self.inner.stop(h)
    }
    fn restart(&self, h: &UnitHandle) -> runtime::Result<()> {
        self.inner.restart(h)
    }
    fn facts(&self, h: &UnitHandle) -> runtime::Result<UnitFacts> {
        self.inner.facts(h)
    }
    fn list(&self, glob: &str) -> runtime::Result<Vec<UnitDetail>> {
        self.listed.fetch_add(1, Ordering::SeqCst);
        self.inner.list(glob)
    }
}

/// One config and one runes directory for the whole binary: the process keeps the first config it reads.
fn shared() -> &'static (testkit::TempDir, std::path::PathBuf) {
    static SHARED: OnceLock<(testkit::TempDir, std::path::PathBuf)> = OnceLock::new();
    SHARED.get_or_init(|| {
        let dir = testkit::TempDir::new("sentinel-call-quiet");
        let runes = dir.path().join("runes");
        std::fs::create_dir_all(&runes).unwrap();
        let toml = spira_config::process::fixture_toml(
            dir.path(),
            &[
                ("SPIRA_RUNES_DIR", runes.to_str().unwrap()),
                (
                    spira_config::build_dir::BASE_ENV,
                    dir.path().join("builds").to_str().unwrap(),
                ),
            ],
        );
        (dir, toml)
    })
}

struct Rig {
    _env: testkit::EnvGuard,
    run: testkit::TempDir,
    rune: std::path::PathBuf,
    units: Arc<Counting>,
    e: spira_runtime::Effects,
}

impl Rig {
    fn new() -> Rig {
        let (dir, toml) = shared();
        let _env = testkit::env(&[
            ("SPIRA_TOML", toml.to_str()),
            (
                "SPIRA_HOME",
                testkit::manifest_dir().join("../spira").to_str(),
            ),
        ]);
        let rune = dir.path().join("runes/builder.rune");
        std::fs::write(
            &rune,
            "RUNE_NAME=builder\nRUNE_LABELS=plan\nRUNE_EXCLUDE_LABELS=held\n",
        )
        .unwrap();
        let run = testkit::TempDir::new("sentinel-call-quiet-run");
        let units = Arc::new(Counting {
            inner: ScriptedUnits::new(Arc::new(runtime::ports::WallClock)),
            listed: AtomicU64::new(0),
        });
        let e = spira_runtime::Effects {
            world: spira_runtime::world::World {
                run_dir: run.path().to_path_buf(),
                ..Default::default()
            },
            units: Some(units.clone()),
            ..Default::default()
        };
        Rig {
            _env,
            run,
            rune,
            units,
            e,
        }
    }

    fn observe(&self) -> Snapshot {
        let input = serde_json::to_string(&ObserveIn {
            carry: Carry::default(),
            pinned: Default::default(),
        })
        .unwrap();
        serde_json::from_str(&observe(&self.e, &input).expect("the observe answers")).unwrap()
    }

    /// What `body` read: the gathers run and the fleet listings made.
    fn reads(&self, body: impl FnOnce() -> Snapshot) -> (u64, u64, Snapshot) {
        let (gathers, listed) = (gathers_run(), self.units.listed.load(Ordering::SeqCst));
        let snap = body();
        (
            gathers_run() - gathers,
            self.units.listed.load(Ordering::SeqCst) - listed,
            snap,
        )
    }

    fn after_a_first_observe(&self) -> Snapshot {
        let (gathers, listed, first) = self.reads(|| self.observe());
        assert_eq!((gathers, listed > 0), (1, true), "the first observe reads");
        assert!(first.runes.contains_key("builder"), "{first:?}");
        first
    }
}

fn lease(run: &Path, name: &str) {
    let ahead = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    std::fs::write(run.join(format!("{name}.pid")), "1\n").unwrap();
    std::fs::write(run.join(format!("{name}.lease")), format!("{ahead}\n")).unwrap();
}

#[test_id(tdxarz1)]
#[test]
fn a_second_call_observe_with_nothing_changed_reads_no_input_and_answers_the_same() {
    let rig = Rig::new();
    let first = rig.after_a_first_observe();
    let (gathers, listed, second) = rig.reads(|| rig.observe());
    assert_eq!(
        (gathers, listed),
        (0, 0),
        "no rune file, run-directory file, fleet listing or rune-exclude is read"
    );
    assert_eq!(
        (
            &second.runes,
            &second.roster,
            &second.world,
            second.capacity,
            &second.live_by_rune
        ),
        (
            &first.runes,
            &first.roster,
            &first.world,
            first.capacity,
            &first.live_by_rune
        )
    );
}

#[test_id(to8yb5l)]
#[test]
fn a_changed_rune_file_is_read_again_and_answers_from_the_new_value() {
    let rig = Rig::new();
    rig.after_a_first_observe();
    std::fs::write(
        &rig.rune,
        "RUNE_NAME=builder\nRUNE_LABELS=plan\nRUNE_EXCLUDE_LABELS=held\nRUNE_SINGLE_FLIGHT=1\n",
    )
    .unwrap();
    let (gathers, _, snap) = rig.reads(|| rig.observe());
    assert_eq!(gathers, 1);
    assert!(snap.runes["builder"].single_flight, "{snap:?}");
}

#[test_id(t3wdygp)]
#[test]
fn a_changed_capacity_file_is_read_again_and_answers_from_the_new_value() {
    let rig = Rig::new();
    rig.after_a_first_observe();
    let ahead = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    std::fs::write(
        rig.run.path().join("capacity-pause"),
        format!("{ahead} 2026-12-02T00:00:00Z spent\n"),
    )
    .unwrap();
    let (gathers, _, snap) = rig.reads(|| rig.observe());
    assert_eq!(gathers, 1);
    assert_eq!(
        snap.capacity,
        spira_runtime::tasks::a::sentinel_call::Capacity::Paused
    );
}

#[test_id(tdx4q7q)]
#[test]
fn a_new_dwarf_pidfile_is_read_again_and_answers_from_the_new_value() {
    let rig = Rig::new();
    rig.after_a_first_observe();
    lease(rig.run.path(), "dwarf-builder-sp-x");
    let (gathers, _, snap) = rig.reads(|| rig.observe());
    assert_eq!(gathers, 1);
    assert_eq!(
        snap.live_dwarves
            .iter()
            .map(|d| d.bead.as_str())
            .collect::<Vec<_>>(),
        ["sp-x"]
    );
}

#[test_id(twt2em6)]
#[test]
fn a_unit_the_fleet_gained_is_read_again_and_answers_from_the_new_value() {
    let rig = Rig::new();
    rig.after_a_first_observe();
    rig.units.inner.install(
        "spira-dwarf-builder-1794006550.service",
        UnitFacts {
            state: UnitState::Active,
            main_pid: Some(7),
            exit: None,
            since_ms: Some(1),
        },
    );
    cockpit_collect::probes::inputs::units_moved();
    let (gathers, listed, snap) = rig.reads(|| rig.observe());
    assert_eq!((gathers, listed > 0), (1, true));
    assert_eq!(snap.live_by_rune.get("builder"), Some(&1), "{snap:?}");
}

#[test_id(tdzsmo4)]
#[test]
fn the_plan_pools_local_key_with_nothing_changed_runs_no_gather() {
    let rig = Rig::new();
    let pinned = Default::default();
    let (gathers, _, _) = rig.reads(|| {
        local_key(&rig.e, &pinned).unwrap();
        Snapshot::default()
    });
    assert_eq!(gathers, 1, "the first key reads");
    let (gathers, listed, _) = rig.reads(|| {
        local_key(&rig.e, &pinned).unwrap();
        Snapshot::default()
    });
    assert_eq!((gathers, listed), (0, 0));
    let held = local_key(&rig.e, &pinned).unwrap();
    std::fs::write(
        &rig.rune,
        "RUNE_NAME=builder\nRUNE_LABELS=plan\nRUNE_EXCLUDE_LABELS=held\nRUNE_ELASTIC=1\n",
    )
    .unwrap();
    assert_ne!(
        local_key(&rig.e, &pinned).unwrap(),
        held,
        "a changed rune file changes the key"
    );
}

#[test_id(twzaw9b)]
#[test]
fn a_dwarf_whose_lease_lapses_with_no_file_written_is_gone_from_the_next_observe() {
    let rig = Rig::new();
    lease(rig.run.path(), "dwarf-builder-sp-x");
    let (gathers, _, snap) = rig.reads(|| rig.observe());
    assert_eq!((gathers, snap.live_dwarves.len()), (1, 1));
    let path = rig.run.path().join("dwarf-builder-sp-x.lease");
    let (ahead, mtime) = (
        std::fs::read_to_string(&path).unwrap(),
        std::fs::metadata(&path).unwrap().modified().unwrap(),
    );
    let lapsed = format!("{}\n", ahead.trim().parse::<u64>().unwrap() - 7200);
    assert_eq!(lapsed.len(), ahead.len());
    std::fs::write(&path, lapsed).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    let (gathers, _, snap) = rig.reads(|| rig.observe());
    assert_eq!(
        (gathers, snap.live_dwarves.len()),
        (1, 0),
        "a live dwarf's answer is never held"
    );
}

#[test_id(tl6p9fh)]
#[test]
fn a_run_directory_file_the_gather_does_not_read_leaves_the_held_answer_standing() {
    let rig = Rig::new();
    let first = rig.after_a_first_observe();
    let pinned = Default::default();
    let held = local_key(&rig.e, &pinned).unwrap();
    let name = "watchdog-restarts.json";
    let (tmp, dest) = (
        rig.run.path().join(format!("{name}.tmp")),
        rig.run.path().join(name),
    );
    std::fs::write(&tmp, "{}\n").unwrap();
    std::fs::rename(&tmp, &dest).unwrap();
    let (gathers, listed, second) = rig.reads(|| rig.observe());
    assert_eq!(
        (gathers, listed),
        (0, 0),
        "an unread run-directory file moves no key"
    );
    assert_eq!(
        (
            &second.runes,
            &second.roster,
            &second.world,
            second.capacity,
            &second.live_by_rune
        ),
        (
            &first.runes,
            &first.roster,
            &first.world,
            first.capacity,
            &first.live_by_rune
        )
    );
    let (gathers, _, _) = rig.reads(|| {
        assert_eq!(local_key(&rig.e, &pinned).unwrap(), held);
        Snapshot::default()
    });
    assert_eq!(gathers, 0, "the plan pool's key runs no gather either");
}
