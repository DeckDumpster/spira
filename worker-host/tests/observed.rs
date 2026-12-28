// What a pass of `sentinel-call.observe` reads: nothing while nothing moved, and after one change
// the answer a full read gives.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[macro_use]
extern crate spira_test_id;

use deciders::sentinel_call as sc;
use file_watch::{Inotify, WatchMask};
use runtime::ports::VirtualClock;
use runtime::units::{BusWake, UnitChanges, UnitSpec, Units};
use spira_config::{admission::RealProcs, build_dir, holds, session};
use testkit::lc_store::LcStore;
use worker_host::{sentinel_call, Env};

const CLAIMS: &str = r#"{"rev":4,"beads":[]}"#;
const TREES: usize = 40;
const FOLDERS: usize = 20;
const REPOS: [&str; 3] = ["one", "two", "three"];

/// A unit manager's signals, said by the test.
#[derive(Default)]
struct Said(AtomicBool);

impl UnitChanges for Said {
    fn follow_changes(&self) -> runtime::Result<BusWake> {
        Err(runtime::RuntimeError::new("no bus in a test"))
    }
    fn drain_changes(&self) -> runtime::Result<bool> {
        Ok(self.0.swap(false, Ordering::SeqCst))
    }
}

struct World {
    root: testkit::TempDir,
    store: LcStore,
    run: PathBuf,
    base: PathBuf,
    units: Arc<dyn Units>,
    said: Arc<Said>,
    builder: Child,
    _env: testkit::EnvGuard,
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = self.builder.kill();
        let _ = self.builder.wait();
    }
}

fn sleeper() -> Child {
    Command::new("sleep")
        .arg("600")
        .stdin(Stdio::null())
        .spawn()
        .expect("sleep starts")
}

fn start_session(run: &Path, bead: &str, pid: u32) {
    let pidfile = run.join(format!("dwarf-builder-{bead}.pid"));
    std::fs::write(
        pidfile.with_extension("session"),
        session::holder_for("dwarf-builder", pid, &RealProcs),
    )
    .unwrap();
    std::fs::write(&pidfile, pid.to_string()).unwrap();
}

/// Many worktrees and build folders, one live builder, one standing hold.
fn world() -> World {
    let store = LcStore::serving("host-observed");
    let root = testkit::TempDir::new("host-observed");
    let (run, base, runes) = (
        root.path().join("run"),
        root.path().join("builds"),
        root.path().join("runes"),
    );
    for n in 0..TREES {
        std::fs::create_dir_all(run.join(format!("worktree/sp-tree{n}/src"))).unwrap();
    }
    for repo in REPOS {
        for n in 1..=FOLDERS {
            std::fs::create_dir_all(base.join(repo).join(format!("{n}/debug"))).unwrap();
            std::fs::write(base.join(repo).join(format!("{n}.lock")), "").unwrap();
        }
    }
    std::fs::create_dir_all(&runes).unwrap();
    std::fs::write(
        runes.join("builder.rune"),
        "RUNE_NAME=builder\nRUNE_LABELS=plan\nRUNE_BUILDS=1\n",
    )
    .unwrap();
    let toml = spira_config::process::fixture_toml(
        root.path(),
        &[
            ("SPIRA_RUN", &run.to_string_lossy()),
            ("SPIRA_LC_SOCKET", &store.socket().to_string_lossy()),
            (build_dir::BASE_ENV, &base.to_string_lossy()),
            (build_dir::CEILING_ENV, "1"),
        ],
    );
    let env = testkit::env(&[
        (spira_config::process::TOML_ENV, toml.to_str()),
        ("SPIRA_RUNES_DIR", runes.to_str()),
    ]);
    let units = runtime::units::from_value(Arc::new(VirtualClock::new(0)), Some("scripted"))
        .unwrap()
        .units();
    units
        .start(&UnitSpec {
            task: sc::NAME.into(),
            key: "builder-1-0".into(),
            argv: vec!["dwarf".into()],
            env: vec![],
            cwd: None,
        })
        .unwrap();
    let builder = sleeper();
    start_session(&run, "sp-live", builder.id());
    holds::place(&run, &holds::Hold::overload("t", "sp-held", 1)).unwrap();
    World {
        root,
        store,
        run,
        base,
        units,
        said: Arc::default(),
        builder,
        _env: env,
    }
}

impl World {
    /// The program as it starts: it holds no read yet.
    fn program(&self) -> Env {
        let mut env = Env::pinned(None).expect("the fixture pins an environment");
        assert_eq!(env.lc_socket, self.store.socket());
        env.units = Some(self.units.clone());
        env.unit_changes = Some(self.said.clone());
        env
    }
}

fn pass(env: &Env, last: Option<&sc::Snapshot>) -> sc::Snapshot {
    let input = sc::ObserveIn {
        pinned: [("SPIRA_RUNES".to_string(), "builder".to_string())].into(),
        claimable: Some(CLAIMS.into()),
        reading: last.and_then(|s| {
            Some(sc::Reading {
                at: s.read_at.clone()?,
                ready_by_rune: s.ready_by_rune.clone(),
                waiting_by_rune: s.waiting_by_rune.clone(),
                urgent: s.urgent.clone(),
                express_ready: s.express_ready,
            })
        }),
        recheck: None,
    };
    let said = sentinel_call::observe(env, &serde_json::to_string(&input).unwrap()).unwrap();
    serde_json::from_str(&said).unwrap()
}

/// Every open and read of a file or listing under `root`, store aside.
struct Reads(Inotify);

impl Reads {
    fn of(root: &Path) -> Reads {
        let inotify = Inotify::init().unwrap();
        let mut dirs = vec![root.to_path_buf()];
        while let Some(dir) = dirs.pop() {
            inotify
                .watches()
                .add(&dir, WatchMask::OPEN | WatchMask::ACCESS)
                .unwrap();
            dirs.extend(
                std::fs::read_dir(&dir)
                    .unwrap()
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir()),
            );
        }
        // The walk above listed what it watches.
        let mut reads = Reads(inotify);
        reads.take();
        reads
    }

    fn take(&mut self) -> usize {
        let mut buf = [0u8; 65536];
        let mut n = 0;
        while let Ok(events) = self.0.read_events(&mut buf) {
            let seen = events.count();
            if seen == 0 {
                break;
            }
            n += seen;
        }
        n
    }
}

#[test_id(tu3kd8a)]
#[test]
fn a_pass_with_nothing_changed_reads_nothing_with_a_live_builder_a_hold_and_a_pause() {
    let w = world();
    std::fs::write(
        w.run.join("capacity-pause"),
        "9999999999 2286-01-01T00:00:00Z out\n",
    )
    .unwrap();
    let env = w.program();
    let mut reads = Reads::of(w.root.path());
    // The first pass makes what the claim reads leave behind; the second sees it.
    let first = pass(&env, None);
    assert!(reads.take() > 0, "positive control: a full read is seen");
    let second = pass(&env, Some(&first));
    reads.take();
    assert_eq!(second.live_dwarves.len(), 1);
    assert_eq!(second.holds.len(), 1);
    assert_eq!(second.capacity, sc::Capacity::Paused);
    // A live dwarf renewing its lease decides nothing.
    let lease = w.run.join("dwarf-builder-sp-live.lease");
    let renewed = lease.with_extension("lease.tmp");
    std::fs::write(&renewed, "9999999999").unwrap();
    std::fs::rename(&renewed, &lease).unwrap();
    reads.take();
    let third = pass(&env, Some(&second));
    assert_eq!(reads.take(), 0);
    assert_eq!(third, second);
}

/// After `change`, the next pass of a program that holds a read answers as one that holds none.
fn heard(w: &World, what: &str, env: &Env, change: impl FnOnce()) {
    let first = pass(env, None);
    let held = pass(env, Some(&first));
    let mut reads = Reads::of(w.root.path());
    assert_eq!(pass(env, Some(&held)), held, "{what}: before the change");
    assert_eq!(
        reads.take(),
        0,
        "{what}: the read is held before the change"
    );
    change();
    reads.take();
    let next = pass(env, Some(&held));
    assert!(reads.take() > 0, "{what}: the change is read");
    assert_eq!(next, pass(&w.program(), Some(&held)), "{what}");
    assert_ne!(next, held, "{what}: the change decides something");
}

#[test_id(te6qm2r)]
#[test]
fn a_build_lease_taken_and_returned_is_heard() {
    let w = world();
    let env = w.program();
    let bases = [w.base.clone()];
    let mut lease = None;
    heard(&w, "lease taken", &env, || {
        lease =
            Some(build_dir::lease_for(&bases, "t", "one", 1, build_dir::HolderKind::Hand).unwrap());
    });
    heard(&w, "lease returned", &env, || {
        lease.take().unwrap().release();
    });
}

#[test_id(th9wc4n)]
#[test]
fn a_hold_and_a_pause_are_heard() {
    let w = world();
    let env = w.program();
    heard(&w, "hold", &env, || {
        holds::place(&w.run, &holds::Hold::overload("t", "sp-next", 2)).unwrap();
    });
    heard(&w, "pause", &env, || {
        std::fs::write(
            w.run.join("capacity-pause"),
            "9999999999 2286-01-01T00:00:00Z out\n",
        )
        .unwrap();
    });
}

#[test_id(ts5jr7v)]
#[test]
fn a_session_started_and_one_that_dies_leaving_its_files_are_heard() {
    let w = world();
    let env = w.program();
    let mut other = sleeper();
    heard(&w, "session start", &env, || {
        start_session(&w.run, "sp-new", other.id());
    });
    heard(&w, "session end", &env, || {
        other.kill().unwrap();
        other.wait().unwrap();
    });
}

#[test_id(tn2fy6p)]
#[test]
fn a_unit_the_manager_says_changed_is_read_again() {
    let w = world();
    let env = w.program();
    heard(&w, "unit end", &env, || {
        let live = w.units.live_states("*").unwrap();
        for (name, _) in live {
            w.units
                .stop(&runtime::units::UnitHandle::named(&name))
                .unwrap();
        }
        w.said.0.store(true, Ordering::SeqCst);
    });
}
