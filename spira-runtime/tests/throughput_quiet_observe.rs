//! A `watch.throughput` observe whose inputs have not moved reads no file and no ref again: the
//! halt and activation records, the repo map, the landing refs and the round record files are
//! held until a cheap key over each moves, and the snapshot is still computed from them at the
//! `now` it is given. One test: the projection installs once per process, and the rig edits the
//! environment.

#[macro_use]
extern crate spira_test_id;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use spira_runtime::tasks::e::watch_throughput::Snapshot;
use spira_runtime::world::World;
use spira_store::lc_call::{LcClient, Reply, Transport};
use store_view::Projection;

struct Store;

impl Transport for Store {
    fn exchange(&self, argv: &[String], _: Option<&str>, _: Duration) -> Result<Reply, String> {
        let ok = |out: String| {
            Ok(Reply {
                code: 0,
                out,
                err: String::new(),
                read_ended: false,
            })
        };
        match argv[0].as_str() {
            "rc" => ok(json!({ "ok": { "items": [], "list_rev": 5 } }).to_string()),
            "watch" => {
                let held = argv.windows(2).any(|w| w[0] == "--wait-ms" && w[1] != "0");
                if held {
                    loop {
                        std::thread::park();
                    }
                }
                ok(json!({ "progress_rev": 5 }).to_string())
            }
            "show-batch" => ok(json!({ "state": "OPEN" }).to_string()),
            "list" => ok("[]".into()),
            other => Err(format!("unscripted {other}")),
        }
    }
}

fn git(dir: &Path, date: &str, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .env("GIT_COMMITTER_DATE", date)
        .env("GIT_AUTHOR_DATE", date)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn commit(dir: &Path, subject: &str, at: u64) {
    git(
        dir,
        &format!("@{at} +0000"),
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            subject,
        ],
    );
}

fn landed(snap: &Snapshot, repo: &str) -> u64 {
    snap.landings
        .iter()
        .find(|l| l.repo == repo)
        .map_or(0, |l| l.hourly.iter().sum())
}

#[test_id(tq0ob5e)]
#[test]
fn an_observe_whose_inputs_have_not_moved_reads_nothing_and_each_moved_input_is_read_again() {
    let dir = testkit::TempDir::new("throughput-quiet-observe");
    let (run, queue) = (dir.join("run"), dir.join("queue"));
    std::fs::create_dir_all(run.join("release")).unwrap();
    std::fs::create_dir_all(queue.join("alpha")).unwrap();
    let text = |p: &Path| p.display().to_string();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();

    let repo = |name: &str| {
        let path = dir.join(name);
        std::fs::create_dir(&path).unwrap();
        git(&path, "@0 +0000", &["init", "-q", "-b", "main"]);
        path
    };
    let alpha = repo("alpha");
    for (i, bead) in ["sp-a", "sp-b", "sp-c"].iter().enumerate() {
        commit(&alpha, &format!("land {bead}"), now - 600 + i as u64);
    }
    let beta = repo("beta");
    commit(&beta, "land sp-z", now - 500);
    // Refs written within the racy window are read to be keyed; a settled checkout is not.
    for repo in [&alpha, &beta] {
        let settled = Command::new("find")
            .arg(repo.join(".git"))
            .args(["-exec", "touch", "-d", "1 hour ago", "{}", "+"])
            .status()
            .unwrap();
        assert!(settled.success());
    }
    let map = dir.join("repos");
    let one = format!("alpha|{}|queue.local|main\n", alpha.display());
    std::fs::write(&map, &one).unwrap();

    let mut release = release::machine::Release::new(&"a".repeat(40));
    for to in [
        release::machine::ReleaseState::Cut,
        release::machine::ReleaseState::Accepted,
        release::machine::ReleaseState::Published,
        release::machine::ReleaseState::Activated,
    ] {
        release.record(to, "t", now - 30).unwrap();
    }
    release::machine::save(&run.join("release"), &release).unwrap();
    std::fs::write(run.join("world.halted"), "why: drill\n").unwrap();
    std::fs::write(queue.join("alpha/round.b-1"), "batch_id=b-1\n").unwrap();
    std::fs::write(queue.join("alpha/round.b-2"), "batch_id=b-2\n").unwrap();

    let toml = spira_config::process::fixture_toml(
        dir.path(),
        &[
            ("SPIRA_RUN", &text(&run)),
            ("SPIRA_REPO_MAP", &text(&map)),
            ("SPIRA_HOME_REPO", "alpha"),
            ("SPIRA_ID_PREFIX", "sp"),
        ],
    );
    let home = spira_config::process::fixture_home();
    let _env = testkit::env(&[
        ("SPIRA_TOML", Some(&text(&toml))),
        ("SPIRA_HOME", Some(&text(&home))),
        ("SPIRA_RUN", Some(&text(&run))),
    ]);

    let frozen = std::time::Instant::now();
    let views = Projection::new(
        LcClient::over(Arc::new(Store), true),
        Duration::from_secs(30),
        Arc::new(move || frozen),
    );
    let _watch = spira_runtime::store::run(views).expect("the first install stands");
    let installed = store_view::shared().unwrap();
    // clock-safe: a cap on the wait for the watch thread to start
    for _ in 0..6000 {
        if installed.watching() {
            break;
        }
        // clock-safe: a poll interval under that cap
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(installed.watching());

    let world = World {
        run_dir: run.clone(),
        queue_dir: queue.clone(),
        repo_map: map.clone(),
        home_repo: "alpha".into(),
        lc_socket: dir.join("none.sock"),
        batches_on_store: true,
        ..World::default()
    };
    let snapshot = |at: u64| -> Snapshot {
        let input =
            json!({ "now": at, "abandon_window_s": 3600, "stall_s": 1_000_000 }).to_string();
        let out = world.throughput_snapshot(&input).unwrap();
        let snap: Snapshot = serde_json::from_str(&out).unwrap();
        assert!(snap.readable, "{}", snap.why);
        snap
    };

    let first = snapshot(now);
    assert_eq!(landed(&first, "alpha"), 3);
    assert_eq!(first.records.held.len() + first.records.clear.len(), 2);
    assert!(first.halt.is_some() && first.activated_at.is_some());
    let before = runtime::ports::thread_read_calls().unwrap();
    let second = snapshot(now);
    let reads = runtime::ports::read_calls_since(before).unwrap();
    assert_eq!(second, first);
    assert_eq!(
        reads, 0,
        "a second observe over unmoved inputs read {reads} times"
    );

    // A new landing on the ref.
    commit(&alpha, "land sp-d", now - 1);
    assert_eq!(
        landed(&snapshot(now), "alpha"),
        4,
        "a commit naming a bead is read"
    );
    // A round record file removed.
    std::fs::remove_file(queue.join("alpha/round.b-2")).unwrap();
    let records = snapshot(now).records;
    assert_eq!(
        records.held.len() + records.clear.len(),
        1,
        "a removed round record leaves the records: {records:?}"
    );
    // The halt record written.
    std::fs::write(run.join("world.halted"), "why: second drill, longer\n").unwrap();
    assert_eq!(
        snapshot(now).halt.map(|h| h.why).as_deref(),
        Some("second drill, longer")
    );
    // A newer activation record.
    let mut later = release::machine::Release::new(&"b".repeat(40));
    for to in [
        release::machine::ReleaseState::Cut,
        release::machine::ReleaseState::Accepted,
        release::machine::ReleaseState::Published,
        release::machine::ReleaseState::Activated,
    ] {
        later.record(to, "t", now - 5).unwrap();
    }
    release::machine::save(&run.join("release"), &later).unwrap();
    assert_eq!(
        snapshot(now).activated_at,
        Some(now - 5),
        "a new release record is read"
    );
    // A second repository in the map.
    std::fs::write(
        &map,
        format!("{one}beta|{}|queue.local|main\n", beta.display()),
    )
    .unwrap();
    let two = snapshot(now);
    assert_eq!(
        landed(&two, "beta"),
        1,
        "the map's second repository adds its row"
    );
    assert_eq!(two.landings.len(), 2);

    // Time moves with nothing else: a landing leaves the day.
    let aged = snapshot(now + 24 * 3600 + 3600);
    assert_eq!(
        landed(&aged, "alpha"),
        0,
        "a landing older than the window is dropped from unmoved inputs"
    );
}
