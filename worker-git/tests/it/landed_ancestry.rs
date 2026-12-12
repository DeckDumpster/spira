// The transitions observe asks git a fixed few things per repository, and a git that does not
// answer costs only what it was asked.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use spira_otel::fixture::Sink;
use task_kernel::world::World;
use worker_git::alerted::Alerted;
use worker_git::gate_records::WAIT;
use worker_git::transitions::{RunFacts, Snapshot, STORE_BOUND};

/// A cap on a wait for a signal.
const CAP: Duration = Duration::from_secs(30);

/// A checkout on `branch` mapped as repo `r`, and the observer that reads it.
struct Fixture {
    root: testkit::TempDir,
    repo: PathBuf,
}

impl Fixture {
    fn new(branch: &str) -> Fixture {
        let root = testkit::TempDir::new("landed-ancestry");
        let repo = root.mkdir("repo");
        testkit::git(&repo, &["init", "-q", "-b", branch]);
        testkit::git(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
        std::fs::create_dir_all(root.path().join("run")).unwrap();
        std::fs::write(
            root.path().join("map"),
            format!("r|{}|push|{branch}|\n", repo.display()),
        )
        .unwrap();
        Fixture { root, repo }
    }

    fn head(&self) -> String {
        testkit::git(&self.repo, &["rev-parse", "HEAD"])
    }

    /// A commit on the landing branch.
    fn landed(&self) -> String {
        testkit::git(&self.repo, &["commit", "-q", "--allow-empty", "-m", "on"]);
        self.head()
    }

    /// A commit on a branch of its own.
    fn unlanded(&self, branch: &str, name: &str) -> String {
        testkit::git(&self.repo, &["checkout", "-q", "-b", name]);
        testkit::git(&self.repo, &["commit", "-q", "--allow-empty", "-m", name]);
        let tip = self.head();
        testkit::git(&self.repo, &["checkout", "-q", branch]);
        tip
    }

    /// `release` is the commit the release in force was built from.
    fn observer(&self, release: Option<String>) -> Alerted {
        let mut alerted = Alerted::new(World {
            run_dir: self.root.path().join("run"),
            repo_map: self.root.path().join("map"),
            ..Default::default()
        });
        alerted.run_volume.read = Some(Arc::new(move |_, _| RunFacts {
            releases: Some(Ok(vec![release::machine::Release {
                sha: "cur".into(),
                events: vec![],
            }])),
            current: release.clone(),
            ..Default::default()
        }));
        alerted
    }
}

fn observe(alerted: &Alerted, root: &Path, tips: &[String], landings: &[String]) -> Snapshot {
    observe_beads_of("r", alerted, root, tips, landings)
}

fn observe_beads_of(
    repo: &str,
    alerted: &Alerted,
    root: &Path,
    tips: &[String],
    landings: &[String],
) -> Snapshot {
    let beads: Vec<_> = tips
        .iter()
        .enumerate()
        .map(|(i, tip)| {
            let state = if i % 2 == 0 { "SUBMITTED" } else { "CERTIFIED" };
            serde_json::json!({"id": format!("sp-{i:02}"), "repo": repo, "state": state, "since": 5, "tip": tip})
        })
        .collect();
    let landed: Vec<_> = landings
        .iter()
        .enumerate()
        .map(|(i, commit)| serde_json::json!({"at": 100 + i, "commit": commit}))
        .collect();
    let input = serde_json::json!({
        "window_s": 2100,
        "certify_par": 1,
        "releases": root.join("releases"),
        "release_repo": "r",
        "dwell": {"beads": beads, "horizon": 1, "last": {}, "landed_after": {"r": landed}},
    });
    serde_json::from_str(&alerted.transitions_snapshot(&input.to_string()).unwrap()).unwrap()
}

fn landed_of(snap: &Snapshot) -> Vec<bool> {
    snap.beads.iter().map(|b| b.landed).collect()
}

#[test_id(tvu26qy)]
#[test]
fn the_git_processes_an_observe_starts_do_not_grow_with_the_waiting_beads() {
    let f = Fixture::new("local/main");
    let release = f.head();
    let landings: Vec<String> = (0..5).map(|_| f.landed()).collect();
    let tips: Vec<String> = (0..10)
        .map(|i| match i % 2 {
            0 => f.landed(),
            _ => f.unlanded("local/main", &format!("spira/sp-{i}")),
        })
        .collect();
    let alerted = f.observer(Some(release));

    let started = |n: usize| {
        let (snap, starts) = spira_config::bounded::counting(|| {
            observe(&alerted, f.root.path(), &tips[..n], &landings)
        });
        assert!(snap.readable, "{}", snap.why);
        assert_eq!(snap.landed_unread, Default::default());
        starts.get("git").copied().unwrap_or(0)
    };

    let (one, ten) = (started(1), started(10));
    assert!(one > 0, "the count must be able to see git");
    assert_eq!(ten, one);
}

#[test_id(t6yoqph)]
#[test]
fn a_landed_tip_is_marked_landed_and_an_unlanded_or_unknown_one_is_not() {
    for branch in ["local/main", "trunk"] {
        let f = Fixture::new(branch);
        let landed = f.landed();
        let unlanded = f.unlanded(branch, "spira/sp-x");
        let unknown = "0123456789012345678901234567890123456789".to_string();
        let tips = [landed, unlanded, unknown];

        let snap = observe(&f.observer(None), f.root.path(), &tips, &[]);

        assert_eq!(landed_of(&snap), [true, false, false], "{branch}");
        assert_eq!(snap.landed_unread, Default::default(), "{branch}");
    }
}

#[test_id(tkr8795)]
#[test]
fn the_oldest_landing_no_release_contains_is_the_unreleased_one() {
    let f = Fixture::new("local/main");
    let inside = f.landed();
    let release = f.head();
    let outside = f.landed();
    let newest = f.landed();

    let snap = observe(
        &f.observer(Some(release)),
        f.root.path(),
        &[],
        &[inside, outside, newest],
    );

    assert_eq!(snap.landed_after.get("r"), Some(&101));
}

#[test_id(tqubbtc)]
#[test]
fn a_git_that_fails_leaves_the_beads_waiting_and_says_why() {
    let f = Fixture::new("local/main");
    let tips = [f.landed()];
    std::fs::write(f.repo.join(".git/config"), "[core\n").unwrap();

    let snap = observe(&f.observer(None), f.root.path(), &tips, &[]);

    assert!(snap.readable, "{}", snap.why);
    assert_eq!(landed_of(&snap), [false]);
    let why = &snap.landed_unread["r"];
    assert!(why.starts_with("git on repo r failed: "), "{why}");
}

/// Makes every git command in `repo` block reading its config until the returned writer drops.
fn stall_git(repo: &Path) -> PathBuf {
    let fifo = repo.join(".git/stall");
    let path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: `path` is a nul-terminated string that outlives the call.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    let mut config = std::fs::OpenOptions::new()
        .append(true)
        .open(repo.join(".git/config"))
        .unwrap();
    writeln!(config, "[include]\n\tpath = {}", fifo.display()).unwrap();
    fifo
}

#[test_id(ttrmxs9)]
#[test]
fn a_git_that_does_not_answer_leaves_a_readable_snapshot_naming_the_repository() {
    let f = Fixture::new("local/main");
    let tips = [f.landed(), f.landed()];
    let release = f.head();
    let landings = [f.landed()];
    let fifo = stall_git(&f.repo);
    let sink = Sink::start();
    let mut alerted = f.observer(Some(release));
    alerted.world.metrics_endpoint = Some(sink.addr().to_string());
    let writers = Mutex::new(vec![]);
    let asked = Arc::new(Mutex::new(BTreeSet::new()));
    let seen = Arc::clone(&asked);
    alerted.ancestry.waiting = Some(Arc::new(move |repo, _, span| {
        assert!(span > Duration::ZERO && span <= WAIT, "{span:?}");
        seen.lock().unwrap().insert(repo.to_string());
        // Opening for write returns once git has opened the fifo to read it.
        let writer = std::fs::OpenOptions::new().write(true).open(&fifo);
        writers.lock().unwrap().push(writer.unwrap());
    }));

    let snap = observe(&alerted, f.root.path(), &tips, &landings);

    assert!(snap.readable, "{}", snap.why);
    assert_eq!(*asked.lock().unwrap(), BTreeSet::from(["r".to_string()]));
    assert_eq!(landed_of(&snap), [false, false]);
    let why = "git on repo r had not answered";
    assert_eq!(snap.landed_unread["r"], why);
    // A landing not read is not reported as one no release contains.
    assert_eq!(snap.landings_unread.as_deref(), Some(why));
    assert_eq!(snap.landed_after.get("r"), None);
    let pushed = loop {
        let seen = sink.received(CAP);
        if seen.iter().any(|p| p.label("open_phase") == Some("done")) {
            break seen;
        }
    };
    assert!(
        pushed
            .iter()
            .any(|p| p.name == "spira_observe_phase_seconds_open"
                && p.label("open_phase") == Some("mark_landed")),
        "{pushed:?}"
    );
}

#[test_id(tg6x478)]
#[test]
fn a_land_ref_that_does_not_resolve_leaves_the_landings_read() {
    let f = Fixture::new("trunk");
    let release = f.head();
    let tips = [f.landed()];
    let outside = f.landed();
    // With no local/main and no branch checked out there is no land ref to walk from.
    testkit::git(&f.repo, &["checkout", "-q", "--detach"]);

    let snap = observe(&f.observer(Some(release)), f.root.path(), &tips, &[outside]);

    assert_eq!(landed_of(&snap), [false]);
    let why = &snap.landed_unread["r"];
    assert!(why.starts_with("git on repo r failed: "), "{why}");
    assert_eq!(snap.landings_unread, None);
    assert_eq!(snap.landed_after.get("r"), Some(&100));
}

#[test_id(twgh103)]
#[test]
fn a_bead_of_a_repository_with_no_checkout_is_answered_by_the_release_repositorys() {
    let f = Fixture::new("local/main");
    let tips = [f.landed(), f.unlanded("local/main", "spira/sp-x")];
    let alerted = f.observer(None);

    let snap = observe_beads_of("elsewhere", &alerted, f.root.path(), &tips, &[]);
    assert_eq!(landed_of(&snap), [true, false]);
    assert_eq!(snap.landed_unread, Default::default());

    std::fs::write(f.repo.join(".git/config"), "[core\n").unwrap();
    let snap = observe_beads_of("elsewhere", &alerted, f.root.path(), &tips, &[]);
    assert_eq!(landed_of(&snap), [false, false]);
    let why = &snap.landed_unread["elsewhere"];
    assert!(why.starts_with("git on repo r failed: "), "{why}");
}

#[test_id(td8wn0y)]
#[test]
fn the_wait_for_the_ancestry_shrinks_with_what_is_left_of_the_bound() {
    let f = Fixture::new("local/main");
    let tips = [f.landed()];
    let mut alerted = f.observer(None);
    let now = Arc::new(Mutex::new(Instant::now()));
    let read = Arc::clone(&now);
    alerted.world.time.now = Some(Arc::new(move || *read.lock().unwrap()));
    let facts = alerted.run_volume.read.take().unwrap();
    // All but 1.5 s of the bound goes before the ancestry is reached.
    alerted.run_volume.read = Some(Arc::new(move |run, releases| {
        *now.lock().unwrap() += STORE_BOUND - Duration::from_millis(1500);
        facts(run, releases)
    }));
    let spans = Arc::new(Mutex::new(vec![]));
    let seen = Arc::clone(&spans);
    alerted.ancestry.waiting = Some(Arc::new(move |_, answered, span| {
        seen.lock().unwrap().push(span);
        answered.recv_timeout(CAP).unwrap(); // clock-safe: caps the wait for the read's answer
    }));

    observe(&alerted, f.root.path(), &tips, &[]);

    assert_eq!(*spans.lock().unwrap(), [Duration::from_millis(500)]);
}
