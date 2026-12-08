//! A `sentinel-pass` observe whose inputs have not moved reads no file, ref or process table again:
//! the landing log, the repository registry, the push branches, the claim reads and the strand
//! classification are held until a cheap key over each moves, while the clock and the holders of
//! WORKING rows are read on every pass. One test: the projection installs once per process, and the
//! rig edits the environment.

#[macro_use]
extern crate spira_test_id;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use runtime::units::ScriptedUnits;
use serde_json::{json, Value};
use spira_store::lc_call::{LcClient, Reply, Transport};
use store_view::Projection;

/// The epic's children: `c1` and `c2` have branches in the push repository by the end, the rest never do.
const CHILDREN: [&str; 12] = [
    "c1", "c2", "c3", "c4", "c5", "c6", "c7", "c8", "c9", "c10", "c11", "c12",
];

#[derive(Default)]
struct Store {
    written: AtomicBool,
    runtime_written: AtomicBool,
    watches: AtomicU64,
    claimable: AtomicBool,
    asked: Mutex<Vec<String>>,
    idle: Mutex<()>,
    wake: Condvar,
}

impl Store {
    fn write(&self, flag: &AtomicBool) {
        flag.store(true, Ordering::SeqCst);
        drop(self.idle.lock().unwrap());
        self.wake.notify_all();
    }
}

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
        let row = |id: &str, state: &str| json!({ "bead_id": id, "state": state, "version": "1", "holds": "[]", "stack": "{}", "express": "0", "repo": "alpha", "tip": "t1", "updated_at": 4_000_000_000_i64 });
        let has = |w: &str| argv.iter().any(|a| a == w);
        self.asked.lock().unwrap().push(argv.join(" "));
        match argv[0].as_str() {
            "rc" => ok(json!({ "ok": { "items": [], "list_rev": 5 } }).to_string()),
            "watch" => {
                let unheld = argv.windows(2).any(|w| w[0] == "--wait-ms" && w[1] == "0");
                let mut counted = false;
                let mut parked = self.idle.lock().unwrap();
                loop {
                    if self.written.swap(false, Ordering::SeqCst) {
                        self.claimable.store(true, Ordering::SeqCst);
                        return ok(json!({ "events": [{ "key": "planning/sp-new" }], "through": 9 }).to_string());
                    }
                    if self.runtime_written.swap(false, Ordering::SeqCst) {
                        self.watches.fetch_add(1, Ordering::SeqCst);
                        return ok(json!({ "events": [{ "key": "runtime/state/sentinel-pass/k" }], "through": 10 }).to_string());
                    }
                    if !counted {
                        counted = true;
                        self.watches.fetch_add(1, Ordering::SeqCst);
                        if unheld {
                            return ok(json!({ "progress_rev": 5 }).to_string());
                        }
                    }
                    parked = self.wake.wait(parked).unwrap();
                }
            }
            "list" if has("--ids") => ok(Value::Array(CHILDREN.iter().map(|c| row(c, "DONE")).collect()).to_string()),
            "list" if has("--live") => ok(json!([row("sp-cert", "CERTIFIED"), row("sp-w", "WORKING")]).to_string()),
            "list" => ok("[]".into()),
            "content" if has("--parent") => ok(Value::Array(CHILDREN.iter().map(|c| json!({ "id": c, "status": "closed", "parent": "e1", "issue_type": "task" })).collect()).to_string()),
            "content" if has("--id") => ok("[]".into()),
            "content" => ok(json!([{ "id": "e1", "title": "epic", "status": "open", "issue_type": "epic", "labels": ["spira"] }, { "id": "sp-cert", "status": "open", "issue_type": "task" }, { "id": "sp-w", "status": "open", "issue_type": "task" }]).to_string()),
            "plan" if argv.get(1).map(String::as_str) == Some("edges") => ok(json!({ "edges": [] }).to_string()),
            "plan" => ok(json!({ "watermark": 1, "items": [] }).to_string()),
            "claimable" => ok(json!({ "rev": 5, "cannot_tell": 0, "content_error": null, "beads": if self.claimable.load(Ordering::SeqCst) { vec![ready_bead("sp-new")] } else { vec![] } }).to_string()),
            "section" => ok(json!({ "sections": [], "ok": true }).to_string()),
            other => Err(format!("unscripted {other}")),
        }
    }
}

/// The store's socket, for the verbs the claim reads send past the projection.
fn serve(path: &Path, store: Arc<Store>) {
    let listener = UnixListener::bind(path).unwrap();
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let store = store.clone();
            std::thread::spawn(move || {
                let mut line = String::new();
                if BufReader::new(&conn).read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let request: Value = serde_json::from_str(line.trim()).unwrap();
                let argv: Vec<String> =
                    serde_json::from_value(request.get("argv").cloned().unwrap_or(request))
                        .unwrap();
                let (code, out) = match store.exchange(&argv, None, Duration::from_secs(1)) {
                    Ok(r) => (r.code, r.out),
                    Err(e) => (1, e),
                };
                let _ = (&conn).write_all(
                    format!("{}\n{out}", json!({ "exit_code": code, "len": out.len() })).as_bytes(),
                );
            });
        }
    });
}

/// A ready bead as `claimable` answers it.
fn ready_bead(id: &str) -> Value {
    let row = json!({ "bead_id": id, "state": "READY", "version": "1", "holds": "[]", "stack": "{}", "express": "0", "repo": "alpha" });
    let labels = json!([
        "spira",
        spira_config::process::cfg("SPIRA_PLAN_LABEL").unwrap()
    ]);
    let content = json!({ "id": id, "title": id, "status": "open", "issue_type": "task", "priority": 0, "labels": labels });
    json!({ "bead_id": id, "verdict": "claimable", "runes": ["builder"], "row": row, "content": content })
}

struct Shared(Arc<Store>);

impl Transport for Shared {
    fn exchange(&self, argv: &[String], stdin: Option<&str>, d: Duration) -> Result<Reply, String> {
        self.0.exchange(argv, stdin, d)
    }
}

/// What a pass reads on purpose each time beyond the detectors: the WORKING holder's lease and the
/// claim key's rune and pidfile reads. Unheld, the twelve children's `git show-ref` alone read more.
const FRESH_READS: u64 = 12;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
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

fn settle(repo: &Path) {
    let touched = Command::new("find")
        .arg(repo.join(".git"))
        .args(["-exec", "touch", "-d", "1 hour ago", "{}", "+"])
        .status()
        .unwrap();
    assert!(touched.success());
}

fn now_s() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

#[test_id(ts8q28s)]
#[test]
fn an_observe_whose_inputs_have_not_moved_reads_only_what_the_detectors_read_and_each_moved_input_is_read_again(
) {
    let dir = testkit::TempDir::new("sentinel-pass-quiet-observe");
    let run = dir.join("run");
    std::fs::create_dir_all(&run).unwrap();
    let text = |p: &Path| p.display().to_string();

    let alpha = dir.join("alpha");
    std::fs::create_dir(&alpha).unwrap();
    git(&alpha, &["init", "-q", "-b", "main"]);
    git(
        &alpha,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "base",
        ],
    );
    git(&alpha, &["branch", "spira/c1"]);
    settle(&alpha);
    let map = dir.join("repos");
    std::fs::write(&map, format!("alpha|{}|push|main\n", alpha.display())).unwrap();

    let log: String = (0..20_000)
        .map(|i| format!("{i:>47} landing line of the one megabyte log\n"))
        .collect();
    assert!(log.len() >= 1_000_000);
    std::fs::write(run.join("landing.log"), &log).unwrap();
    std::fs::write(run.join("dwarf-other-sp-w.pid"), "1\n").unwrap();
    let lease = |until: i64| {
        std::fs::write(run.join("dwarf-other-sp-w.lease"), format!("{until}\n")).unwrap()
    };
    lease(now_s() + 3600);

    let real_git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|d| d.join("git"))
        .find(|p| p.is_file())
        .unwrap();
    let (spawned, bin) = (dir.join("git-spawned"), dir.join("bin"));
    std::fs::create_dir(&bin).unwrap();
    testkit::write_exe(
        bin.join("git"),
        &format!(
            "#!/bin/sh\necho \"$@\" >> {}\nexec {} \"$@\"\n",
            spawned.display(),
            real_git.display()
        ),
    );
    for (tool, answer) in [
        ("podman", "case \"$1\" in volume) echo '[]';; esac"),
        ("systemctl", ""),
    ] {
        testkit::write_exe(bin.join(tool), &format!("#!/bin/sh\n{answer}\n"));
    }
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let release = spira_config::process::fixture_release(dir.path(), true);
    std::fs::create_dir_all(release.join("bin")).unwrap();
    for tool in ["spira-lc", "spira-config", "target-reap"] {
        testkit::write_exe(release.join("bin").join(tool), "");
    }
    let (sock, runes) = (dir.join("lc.sock"), dir.join("runes"));
    std::fs::create_dir(&runes).unwrap();
    std::fs::copy(
        testkit::manifest_dir().join("../spira/runes/builder.rune"),
        runes.join("builder.rune"),
    )
    .unwrap();
    let declared = [
        ("SPIRA_RUN", text(&run)),
        ("SPIRA_REPO_MAP", text(&map)),
        ("SPIRA_HOME_REPO", "alpha".into()),
        ("SPIRA_ID_PREFIX", "sp".into()),
        ("SPIRA_LC_SOCKET", text(&sock)),
        ("SPIRA_LC_LIFECYCLE_ON_STORE", "1".into()),
        ("SPIRA_LC_STORE_PATH", text(&dir.join("store"))),
        ("SPIRA_RUNES_DIR", text(&runes)),
    ];
    let toml = spira_config::process::fixture_toml(
        dir.path(),
        &declared
            .iter()
            .map(|(k, v)| (*k, v.as_str()))
            .collect::<Vec<_>>(),
    );
    let home = spira_config::process::fixture_home();
    let _env = testkit::env(&[
        ("SPIRA_TOML", Some(&text(&toml))),
        ("SPIRA_HOME", Some(&text(&home))),
        ("SPIRA_RUN", Some(&text(&run))),
        ("SPIRA_RELEASE", Some(&text(&release))),
        ("PATH", Some(&path)),
        (
            "SPIRA_RELEASE_BIN",
            Some(&text(&release.join("bin/release"))),
        ),
    ]);

    let store = Arc::new(Store::default());
    serve(&sock, store.clone());
    let frozen = std::time::Instant::now();
    let views = Projection::new(
        LcClient::over(Arc::new(Shared(store.clone())), true),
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

    let units = Arc::new(ScriptedUnits::new(Arc::new(runtime::ports::WallClock)));
    let e = spira_runtime::Effects {
        world: spira_runtime::world::World {
            run_dir: run.clone(),
            repo_map: map.clone(),
            home_repo: "alpha".into(),
            lc_socket: dir.join("none.sock"),
            ..Default::default()
        },
        units: Some(units),
        ..Default::default()
    };
    let input = json!({ "pinned": { "SPIRA_SCOPE_LABEL": "spira", "SPIRA_RED_TRACKER_LABEL": "spira-red-tracker" } }).to_string();
    let observe = || -> Value {
        serde_json::from_str(
            &spira_runtime::tasks::a::sentinel_pass::observe(&e, &input)
                .expect("the observe answers"),
        )
        .unwrap()
    };

    let first = observe();
    assert_eq!(
        first["unlanded"]["e1"],
        json!(["spira/c1 in alpha"]),
        "the fixture's epic is complete with one branch live: {first}"
    );
    assert_eq!(first["holder_alive"]["sp-w"], json!(true));
    assert!(
        first["plan_ready"].is_number(),
        "the fixture's ready count answers, or it could never be held: {first}"
    );
    assert!(first["land_log_tail"].as_str().unwrap().lines().count() == 30);

    let nine: Vec<&str> = sentinel::tower::CHECKS
        .into_iter()
        .filter(|c| {
            ![
                "lock-holders-check",
                "sccache-wedge-check",
                "session-leftover-check",
            ]
            .contains(c)
        })
        .collect();
    assert_eq!(nine.len(), 9);
    let detectors = || {
        let before = runtime::ports::thread_read_calls().unwrap();
        for c in &nine {
            drop(sentinel::tower::run(c, &e.tower));
        }
        runtime::ports::read_calls_since(before).unwrap()
    };
    detectors();
    let allowed = detectors();

    let show_refs = || {
        std::fs::read_to_string(&spawned)
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("show-ref"))
            .count()
    };
    assert!(
        show_refs() >= CHILDREN.len() - 1,
        "the first observe asked git about each child without a branch"
    );
    let asked = show_refs();
    let before = runtime::ports::thread_read_calls().unwrap();
    let second = observe();
    let reads = runtime::ports::read_calls_since(before).unwrap();
    eprintln!("second observe: {reads} read calls; the nine detectors alone: {allowed}");
    assert!(reads <= allowed + FRESH_READS, "a second observe over unmoved inputs read {reads} times, the nine detectors read {allowed}");
    assert_eq!(
        show_refs(),
        asked,
        "a second observe started no git over unmoved refs"
    );
    assert!(
        second["now_ms"].as_u64() > first["now_ms"].as_u64(),
        "the clock is read on every pass"
    );
    assert_eq!(second["plan_ready"], first["plan_ready"]);

    // A holder whose lease runs out between the passes.
    lease(now_s() - 10);
    assert_eq!(
        observe()["holder_alive"]["sp-w"],
        json!(false),
        "a holder's lease is read on every pass"
    );

    // A line appended to the landing log.
    let mut grown = log.clone();
    grown.push_str("a new line of the log\n");
    std::fs::write(run.join("landing.log"), grown).unwrap();
    assert!(observe()["land_log_tail"]
        .as_str()
        .unwrap()
        .ends_with("a new line of the log"));

    // A new branch of the epic's second child in the push repository.
    git(&alpha, &["branch", "spira/c2"]);
    assert_eq!(
        observe()["unlanded"]["e1"],
        json!(["spira/c1 in alpha", "spira/c2 in alpha"])
    );

    // A stack-conflict marker.
    assert!(observe()["conflict_markers"]
        .as_object()
        .unwrap()
        .is_empty());
    spira_config::stack_conflict::record(&run, "sp-cert", "t1");
    assert_eq!(observe()["conflict_markers"]["sp-cert"][0], json!("t1"));

    // A store write that moves the claim revision.
    let (rev, ready) = (installed.claim_rev(), observe()["plan_ready"].clone());
    store.write(&store.written);
    // clock-safe: a cap on the wait for the watch thread to apply the write
    for _ in 0..6000 {
        if installed.claim_rev() != rev {
            break;
        }
        // clock-safe: a poll interval under that cap
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_ne!(
        installed.claim_rev(),
        rev,
        "the double's write moved the claim revision"
    );
    let after = observe()["plan_ready"].as_u64().unwrap();
    assert_eq!(
        after,
        ready.as_u64().unwrap() + 1,
        "a moved claim revision reads the plan pool again"
    );

    // A second repository in the map.
    let beta = dir.join("beta");
    std::fs::create_dir(&beta).unwrap();
    git(&beta, &["init", "-q", "-b", "main"]);
    git(
        &beta,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "base",
        ],
    );
    git(&beta, &["branch", "spira/c3"]);
    settle(&beta);
    std::fs::write(
        &map,
        format!(
            "alpha|{}|push|main\nbeta|{}|push|main\n",
            alpha.display(),
            beta.display()
        ),
    )
    .unwrap();
    assert_eq!(
        observe()["unlanded"]["e1"],
        json!(["spira/c1 in alpha", "spira/c2 in alpha", "spira/c3 in beta"]),
        "the map's second repository is asked"
    );

    // The scheduler's own commit, which names only `runtime/` keys: no detector and no strand read runs for it.
    let runtime_write = || {
        let taken = store.watches.load(Ordering::SeqCst);
        store.write(&store.runtime_written);
        // clock-safe: a cap on the wait for the watch thread to take the write
        for _ in 0..6000 {
            if !store.runtime_written.load(Ordering::SeqCst) {
                break;
            }
            // clock-safe: a poll interval under that cap
            std::thread::sleep(Duration::from_millis(5));
        }
        // clock-safe: a cap on the wait for the watch asked once the write is applied
        for _ in 0..6000 {
            if store.watches.load(Ordering::SeqCst) > taken + 1 {
                break;
            }
            // clock-safe: a poll interval under that cap
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let counts = || {
        (
            sentinel::tower::detector_runs(),
            sentinel::edge::strand_reads(),
        )
    };
    // A ref written under git_refs::RACY_SECS ago moves the refs digest once more when that window passes.
    settle(&alpha);
    settle(&beta);
    observe();
    let settled = observe();
    let (runs, strands) = counts();
    runtime_write();
    let held = observe();
    assert_eq!(
        counts(),
        (runs, strands),
        "an observe after a store change naming only runtime/ keys ran a detector or a strand read"
    );
    assert_eq!(held["tower"], settled["tower"]);
    assert_eq!(held["strand"], settled["strand"]);
    assert_eq!(
        held["tower"].as_array().unwrap().len(),
        sentinel::tower::CHECKS.len()
    );

    // One detector's input: the dolt log moves, and that detector alone runs.
    std::fs::write(
        run.join("dolt-beads.log"),
        "a line the drop detector reads\n",
    )
    .unwrap();
    observe();
    assert_eq!(
        counts(),
        (runs + 1, strands),
        "a moved dolt log runs the dolt-drop check alone"
    );

    // A registered repository's ref: the strand read runs again.
    git(&alpha, &["branch", "spira/c4"]);
    observe();
    assert_eq!(
        counts().1,
        strands + 1,
        "a moved ref of a registered repository reads strand again"
    );
}
