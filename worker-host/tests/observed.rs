// What a pass of `sentinel-call.observe` reads: nothing while nothing moved, and after one change
// the answer a full read gives.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

#[macro_use]
extern crate spira_test_id;

use deciders::sentinel_call as sc;
use file_watch::{Inotify, WatchDescriptor, WatchMask};
use runtime::ports::VirtualClock;
use runtime::units::{BusWake, Exit, ScriptedUnits, UnitChanges, UnitSpec, Units};
use spira_config::{admission::RealProcs, build_dir, holds, session, start_refusal};
use testkit::lc_store::LcStore;
use worker_host::{sentinel_call, Env};

/// One claimable item with a worktree: only a named item's worktree can decide a call.
const CLAIMS: &str = r#"{"rev":4,"beads":[{"bead_id":"sp-tree0","verdict":"claimable","runes":["builder"],"row":{"bead_id":"sp-tree0","state":"READY","holds":[],"tip":null}}]}"#;
const TREES: usize = 40;
const FOLDERS: usize = 20;
const REPOS: [&str; 3] = ["one", "two", "three"];

/// A unit manager's signals: the test names the unit that changed.
#[derive(Default)]
struct Said(Mutex<Option<String>>);

impl Said {
    fn of(&self, unit: &str) {
        *self.0.lock().unwrap() = Some(unit.to_string());
    }
}

impl UnitChanges for Said {
    fn follow_changes(&self) -> runtime::Result<BusWake> {
        Err(runtime::RuntimeError::new("no bus in a test"))
    }
    fn drain_changes(&self) -> runtime::Result<bool> {
        self.drain_matching(&|_| true)
    }
    fn drain_matching(&self, wanted: &dyn Fn(&str) -> bool) -> runtime::Result<bool> {
        Ok(self.0.lock().unwrap().take().is_some_and(|u| wanted(&u)))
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
    /// A user has few inotify instances and each world takes several: one world at a time.
    _alone: std::fs::File,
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
    // This test program is the one file every one of its processes already has.
    let alone = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
    alone.lock().unwrap();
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
    let release = root.path().join("release");
    std::fs::create_dir_all(release.join("bin")).unwrap();
    std::os::unix::fs::symlink(testkit::bin_exe("spira-lc"), release.join("bin/spira-lc")).unwrap();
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
        (spira_config::RELEASE_ENV, release.to_str()),
    ]);
    let scripted = ScriptedUnits::new(Arc::new(VirtualClock::new(0)));
    scripted.script(sc::NAME, 600_000, Exit::Code(0));
    let units: Arc<dyn Units> = Arc::new(scripted);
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
        _alone: alone,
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
    pass_pinned(env, last, &[])
}

fn pass_pinned(env: &Env, last: Option<&sc::Snapshot>, more: &[(&str, &str)]) -> sc::Snapshot {
    let input = sc::ObserveIn {
        pinned: [("SPIRA_RUNES", "builder")]
            .iter()
            .chain(more)
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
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
struct Reads {
    inotify: Inotify,
    dirs: HashMap<WatchDescriptor, PathBuf>,
}

impl Reads {
    fn of(root: &Path) -> Reads {
        let inotify = Inotify::init().unwrap();
        let mut dirs = HashMap::new();
        let mut left = vec![root.to_path_buf()];
        while let Some(dir) = left.pop() {
            let wd = inotify
                .watches()
                .add(&dir, WatchMask::OPEN | WatchMask::ACCESS)
                .unwrap();
            left.extend(
                std::fs::read_dir(&dir)
                    .unwrap()
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir()),
            );
            dirs.insert(wd, dir);
        }
        // The walk above listed what it watches.
        let mut reads = Reads { inotify, dirs };
        reads.take();
        reads
    }

    fn take(&mut self) -> Vec<PathBuf> {
        let mut buf = [0u8; 65536];
        let mut read = Vec::new();
        while let Ok(events) = self.inotify.read_events(&mut buf) {
            let before = read.len();
            read.extend(events.map(|e| {
                let dir = &self.dirs[&e.wd];
                e.name.map_or_else(|| dir.clone(), |n| dir.join(n))
            }));
            if read.len() == before {
                break;
            }
        }
        read
    }
}

impl World {
    /// Those of `read` that are inside a worktree or a build folder.
    fn inside(&self, read: &[PathBuf]) -> Vec<PathBuf> {
        let trees = self.run.join("worktree");
        read.iter()
            .filter(|p| {
                let tree = p.starts_with(&trees) && **p != trees;
                let folder = p.strip_prefix(&self.base).is_ok_and(|in_base| {
                    in_base
                        .iter()
                        .nth(1)
                        .is_some_and(|n| n.to_string_lossy().parse::<u64>().is_ok())
                });
                tree || folder
            })
            .cloned()
            .collect()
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
    assert!(
        !reads.take().is_empty(),
        "positive control: a full read is seen"
    );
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
    assert_eq!(reads.take(), Vec::<PathBuf>::new());
    assert_eq!(third, second);
    // Asking who holds the build folders, as the usage sampler does, changes none of them.
    build_dir::held(std::slice::from_ref(&w.base));
    reads.take();
    assert_eq!(pass(&env, Some(&third)), third);
    assert_eq!(reads.take(), Vec::<PathBuf>::new());
}

/// After `change`, the next pass of a program that holds a read answers as one that holds none,
/// and reads inside no worktree and no build folder.
fn heard(w: &World, what: &str, env: &Env, change: impl FnOnce()) {
    let first = pass(env, None);
    let held = pass(env, Some(&first));
    let mut reads = Reads::of(w.root.path());
    assert_eq!(pass(env, Some(&held)), held, "{what}: before the change");
    let idle = reads.take();
    assert!(
        idle.is_empty(),
        "{what}: held before the change, read {idle:?}"
    );
    // The host allows few inotify instances: one counter at a time.
    drop(reads);
    change();
    // Armed again: a change may make a folder.
    let mut reads = Reads::of(w.root.path());
    let next = pass(env, Some(&held));
    let read = reads.take();
    assert!(!read.is_empty(), "{what}: the change is read");
    assert_eq!(w.inside(&read), Vec::<PathBuf>::new(), "{what}");
    assert_eq!(next, pass(&w.program(), Some(&held)), "{what}");
    assert_ne!(next, held, "{what}: the change decides something");
    let unread = |s: sc::Snapshot| sc::Snapshot { read_at: None, ..s };
    assert_eq!(unread(next), unread(pass(&w.program(), None)), "{what}");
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

#[test_id(tc8m4vj)]
#[test]
fn a_disk_running_short_and_having_room_again_are_heard() {
    let w = world();
    let env = w.program();
    let said = w.base.join(build_dir::pool::NO_ROOM);
    heard(&w, "no room said", &env, || put(said.clone(), "short"));
    heard(&w, "no room withdrawn", &env, || {
        std::fs::remove_file(&said).unwrap();
    });
}

fn put(path: PathBuf, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

#[test_id(th9wc4n)]
#[test]
fn a_hold_a_pause_and_every_other_record_a_call_turns_on_are_heard() {
    let w = world();
    let env = w.program();
    let run = &w.run;
    heard(&w, "hold", &env, || {
        holds::place(run, &holds::Hold::overload("t", "sp-next", 2)).unwrap();
    });
    heard(&w, "pressure band", &env, || {
        put(
            holds::band_path(run),
            r#"{"cpu":0.1,"io":0.1,"cpu_over":false,"io_over":false,"at":5}"#,
        );
    });
    heard(&w, "pressure band written again", &env, || {
        put(
            holds::band_path(run),
            r#"{"cpu":0.9,"io":0.1,"cpu_over":true,"io_over":false,"at":6}"#,
        );
    });
    heard(&w, "pause", &env, || {
        put(
            run.join("capacity-pause"),
            "9999999999 2286-01-01T00:00:00Z out\n",
        );
    });
    heard(&w, "world halted", &env, || {
        put(run.join("world.halted"), "")
    });
    heard(&w, "queue throttled", &env, || {
        put(run.join("queue-throttled"), "")
    });
    heard(&w, "scoped stop", &env, || {
        put(
            spira_config::scoped_stop::dir(run).join("repo-one.json"),
            r#"{"repo":"one","lanes":["claims"],"owner":"t","reason":"r","until":"later","since":1}"#,
        );
    });
    heard(&w, "stack conflict", &env, || {
        spira_config::stack_conflict::record(run, "sp-pre", "abc");
    });
    heard(&w, "keep marker", &env, || {
        put(run.join("worktree/sp-tree0/.spira-keep"), "");
    });
    heard(&w, "keep marker removed", &env, || {
        std::fs::remove_file(run.join("worktree/sp-tree0/.spira-keep")).unwrap();
    });
    heard(&w, "rune file", &env, || {
        put(
            w.root.path().join("runes/builder.rune"),
            "RUNE_NAME=builder\nRUNE_LABELS=plan\nRUNE_BUILDS=1\nRUNE_ELASTIC=1\n",
        );
    });
    let rune = w.root.path().join("runes/builder.rune");
    let reactive = "RUNE_NAME=builder\nRUNE_BUILDS=1\nRUNE_REACTIVE=1\nRUNE_LABELS=plan";
    heard(&w, "rune made reactive", &env, || {
        put(rune.clone(), &format!("{reactive}\n"));
    });
    heard(&w, "reactive rune's labels", &env, || {
        put(rune.clone(), &format!("{reactive},spike\n"));
    });
    let agent = w.root.path().join("agent-bin");
    heard(&w, "start refusal", &env, || {
        start_refusal::record(
            run,
            &start_refusal::Refusal {
                kind: start_refusal::Kind::Agent,
                rune: "builder".into(),
                input: agent.display().to_string(),
                text: "no agent".into(),
            },
        )
        .unwrap();
    });
    heard(&w, "refusal mended", &env, || {
        testkit::write_exe(&agent, "#!/bin/sh\n");
    });
}

#[test_id(ts5jr7v)]
#[test]
fn a_session_or_holder_that_starts_and_one_that_dies_leaving_its_files_are_heard() {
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
    let mut holder = sleeper();
    heard(&w, "holder start", &env, || {
        put(w.run.join("hold-sp-tree0.pid"), &holder.id().to_string());
    });
    heard(&w, "holder end", &env, || {
        holder.kill().unwrap();
        holder.wait().unwrap();
    });
    let cgroup = w.root.path().join("cgroup/holder.scope");
    std::fs::create_dir_all(&cgroup).unwrap();
    heard(&w, "unit holder", &env, || {
        put(
            w.run.join("hold-sp-tree0.unit"),
            &format!("holder.scope\n{}\n", cgroup.display()),
        );
    });
    heard(&w, "unit holder gone", &env, || {
        std::fs::remove_dir(&cgroup).unwrap();
    });
}

#[test_id(tpn6c2r)]
#[test]
fn a_reading_is_not_carried_across_a_change_of_pinned_settings() {
    let w = world();
    let env = w.program();
    let first = pass(&env, None);
    let held = pass(&env, Some(&first));
    assert_eq!(held.read_at, first.read_at);
    let moved = pass_pinned(&env, Some(&held), &[("SPIRA_SCOPE_LABEL", "elsewhere")]);
    assert_ne!(moved.read_at, held.read_at);
}

/// The first millisecond at which a program that holds a read, taken with `written` in place,
/// reads again with nothing changed but its clock.
fn read_again_at(w: &World, deadline_ms: u64) {
    let now = Arc::new(AtomicU64::new(0));
    let clock = now.clone();
    let mut env = w.program();
    env.observed = sentinel_call::Observed::clocked(move || clock.load(Ordering::SeqCst));
    let first = pass(&env, None);
    let held = pass(&env, Some(&first));
    let mut reads = Reads::of(w.root.path());
    now.store(deadline_ms - 1, Ordering::SeqCst);
    pass(&env, Some(&held));
    assert_eq!(reads.take(), Vec::<PathBuf>::new(), "before {deadline_ms}");
    now.store(deadline_ms, Ordering::SeqCst);
    pass(&env, Some(&held));
    assert!(!reads.take().is_empty(), "at {deadline_ms}");
}

#[test_id(tdl4k7w)]
#[test]
fn a_pause_a_conflict_marker_and_a_sessionless_lease_are_each_read_again_when_they_end() {
    let w = world();
    let pause = w.run.join("capacity-pause");
    put(pause.clone(), "9999999999 2286-01-01T00:00:00Z out\n");
    read_again_at(&w, 9_999_999_999_000);
    std::fs::remove_file(pause).unwrap();

    spira_config::stack_conflict::record(&w.run, "sp-pre", "abc");
    let ends = spira_config::stack_conflict::ends(&w.run, "sp-pre").unwrap();
    read_again_at(
        &w,
        ends.duration_since(UNIX_EPOCH).unwrap().as_millis() as u64,
    );
    std::fs::remove_dir_all(w.run.join(spira_config::stack_conflict::DIR)).unwrap();

    let pidfile = w.run.join("dwarf-builder-sp-leased.pid");
    put(pidfile.with_extension("lease"), "9999999999");
    put(pidfile, "1");
    read_again_at(&w, 9_999_999_999_000);
}

#[test_id(tn2fy6p)]
#[test]
fn a_dwarf_unit_the_manager_says_changed_is_read_again_and_another_unit_is_not() {
    let w = world();
    let env = w.program();
    let live = w.units.live_states("*").unwrap();
    let dwarf = live[0].0.clone();
    heard(&w, "unit end", &env, || {
        w.units
            .stop(&runtime::units::UnitHandle::named(&dwarf))
            .unwrap();
        w.said.of(&dwarf);
    });
    let held = pass(&env, None);
    let mut reads = Reads::of(w.root.path());
    w.said.of("cron.service");
    pass(&env, Some(&held));
    assert_eq!(reads.take(), Vec::<PathBuf>::new());
}

#[test_id(th4q9qp)]
#[test]
fn a_pass_sends_a_finished_walks_request_and_again_until_the_mail_takes_it_once() {
    let w = world();
    let (down, sent) = (w.root.path().join("down"), w.root.path().join("sent"));
    std::fs::write(&down, "").unwrap();
    testkit::write_exe(
        w.root.path().join("release/bin/mail"),
        &format!(
            "#!/bin/sh\n[ -e {down} ] && exit 1\ncat >/dev/null\necho sent >>{sent}\n",
            down = down.display(),
            sent = sent.display()
        ),
    );
    // This store holds no content, so the title read is answered here and the rest passed on.
    let lc = w.root.path().join("release/bin/spira-lc");
    std::fs::remove_file(&lc).unwrap();
    testkit::write_exe(
        &lc,
        &format!(
            "#!/bin/sh\n[ \"$1 $2\" = 'content show' ] && exec echo '[{{\"title\":\"A walk\"}}]'\nexec {real} \"$@\"\n",
            real = testkit::bin_exe("spira-lc").display()
        ),
    );
    let walks = pilgrimage::Walks::new(
        &w.run,
        spira_config::process::metrics_sink("spira-pilgrimage"),
        100,
    );
    walks.start("sp-walk", 50).unwrap();
    walks.finish("sp-walk", &[]).unwrap();
    let env = w.program();

    pass(&env, None);
    assert!(!sent.exists());
    std::fs::remove_file(&down).unwrap();
    pass(&env, None);
    pass(&env, None);
    assert_eq!(std::fs::read_to_string(&sent).unwrap(), "sent\n");
}
