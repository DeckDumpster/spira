//! `publish.observe` asks the forge for a repository's open publish PRs only when the decision can
//! use the answer. A target of its own: the test edits the process environment.

#[macro_use]
extern crate spira_test_id;
use spira_runtime::tasks::a::publish::edge;

fn sh(dir: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn store_socket(path: &std::path::Path) {
    use std::io::{BufRead, Write};
    let listener = std::os::unix::net::UnixListener::bind(path).unwrap();
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let mut line = String::new();
            if std::io::BufReader::new(&conn)
                .read_line(&mut line)
                .unwrap_or(0)
                == 0
            {
                continue;
            }
            let out = serde_json::json!({ "ok": { "items": [], "list_rev": 5 } }).to_string();
            let _ = (&conn).write_all(
                format!(
                    "{}\n{out}",
                    serde_json::json!({ "exit_code": 0, "len": out.len() })
                )
                .as_bytes(),
            );
        }
    });
}

#[test_id(t9lgwmo)]
#[test]
fn an_observe_asks_the_forge_for_open_prs_only_of_the_repo_whose_head_is_ahead_of_it() {
    let dir = testkit::TempDir::new("publish-observe-asks");
    let run = dir.join("run");
    std::fs::create_dir_all(&run).unwrap();
    let text = |p: &std::path::Path| p.display().to_string();
    let mut map = String::new();
    for name in ["nowhere", "settled", "ahead"] {
        let repo = dir.join(name);
        let forge = dir.join(format!("{name}-forge.git"));
        std::fs::create_dir(&repo).unwrap();
        sh(&repo, &["init", "-q", "-b", "main"]);
        sh(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
        sh(&repo, &["branch", "local/main"]);
        sh(&repo, &["init", "-q", "--bare", &text(&forge)]);
        sh(&repo, &["remote", "add", "origin", &text(&forge)]);
        sh(&repo, &["push", "-q", "origin", "main"]);
        sh(&repo, &["fetch", "-q", "origin", "main"]);
        if name == "ahead" {
            sh(&repo, &["checkout", "-q", "local/main"]);
            sh(&repo, &["commit", "-q", "--allow-empty", "-m", "landed"]);
        }
        map.push_str(&format!(
            "{name}|{}|queue.local|local/main|||\n",
            repo.display()
        ));
    }
    let map_path = dir.join("fixture.repos");
    std::fs::write(&map_path, map).unwrap();

    let calls = dir.join("gh-calls");
    let bin = dir.join("bin");
    std::fs::create_dir(&bin).unwrap();
    testkit::write_exe(
        bin.join("gh"),
        &format!("#!/bin/sh\necho \"$PWD: $@\" >> {}\n", calls.display()),
    );
    let gh = text(&bin.join("gh"));

    let sock = dir.join("lc.sock");
    store_socket(&sock);
    let (run_s, map_s, sock_s) = (text(&run), text(&map_path), text(&sock));
    let toml = spira_config::process::fixture_toml(
        dir.path(),
        &[
            ("SPIRA_RUN", &run_s),
            ("SPIRA_REPO_MAP", &map_s),
            ("SPIRA_HOME_REPO", "nowhere"),
            ("SPIRA_LC_SOCKET", &sock_s),
            ("SPIRA_LC_LIFECYCLE_ON_STORE", "1"),
            ("SPIRA_FORGE", ""),
            ("SPIRA_GH", &gh),
        ],
    );
    let mut doc = std::fs::read_to_string(&toml).unwrap();
    doc.push_str("\n[publish.nowhere]\nremote = \"none\"\n");
    std::fs::write(&toml, doc).unwrap();
    let home = spira_config::process::fixture_home();
    let _env = testkit::env(&[
        ("SPIRA_TOML", Some(&text(&toml))),
        ("SPIRA_HOME", Some(&text(&home))),
        ("SPIRA_RUN", Some(&run_s)),
        ("SPIRA_REPO_MAP", None),
        ("SPIRA_HOME_REPO", None),
    ]);

    let e = spira_runtime::Effects {
        world: spira_runtime::world::World {
            run_dir: run.clone(),
            queue_dir: dir.join("queue"),
            repo_map: map_path.clone(),
            home_repo: "nowhere".into(),
            lc_socket: sock.clone(),
            ..Default::default()
        },
        ..Default::default()
    };
    let spec = runtime::EffectSpec::probe("publish.observe", "", 1000);
    spira_config::process::with_fresh(|| edge::observe(&e, "", &spec))
        .unwrap()
        .expect("the observe answers");
    let lists = || -> Vec<String> {
        let asked = std::fs::read_to_string(&calls).unwrap_or_default();
        asked
            .lines()
            .filter(|l| l.contains(": pr list"))
            .map(|l| l.split(": ").next().unwrap().to_string())
            .collect()
    };
    let at = |name: &str| text(&dir.join(name));
    assert_eq!(
        lists(),
        [at("ahead")],
        "only the repo whose head the forge lacks is asked"
    );

    let queue = e.world.queue_dir.join("settled");
    std::fs::create_dir_all(&queue).unwrap();
    std::fs::write(
        queue.join("publish"),
        "pr=7\nhead=h\nbranch=spira/publish/1\n",
    )
    .unwrap();
    spira_config::scoped_stop::pause_repo(
        &run,
        "ahead",
        &["publish".to_string()],
        "test",
        "held",
        "released",
        1,
    )
    .unwrap();
    let again = runtime::EffectSpec::probe("publish.observe", r#"{"read":true}"#, 1000);
    spira_config::process::with_fresh(|| edge::observe(&e, "", &again))
        .unwrap()
        .expect("the second observe answers");
    assert_eq!(
        lists(),
        [at("ahead"), at("settled")],
        "a record is asked about at the forge; a stopped lane is not"
    );

    spira_config::scoped_stop::unpause_repo(&run, "ahead", &["publish".to_string()]).unwrap();
    spira_config::process::with_fresh(|| edge::observe(&e, "", &spec))
        .unwrap()
        .expect("the third observe answers");
    assert_eq!(
        lists(),
        [at("ahead"), at("settled"), at("ahead")],
        "the read made under the stop does not serve the released lane"
    );
}

/// A repo with a bare origin and a planted `refs/remotes/origin/main.lock` of the given age, run
/// with a stale bound of 600 s (a non-default of the shipped 600 is not needed: the bound is read).
fn locked_fetch(
    name: &str,
    lock_age: std::time::Duration,
    branch: &str,
) -> (
    testkit::TempDir,
    std::path::PathBuf,
    std::path::PathBuf,
    Result<String, String>,
) {
    let dir = testkit::TempDir::new(name);
    let run = dir.join("run");
    std::fs::create_dir_all(&run).unwrap();
    let (repo, forge) = (dir.join("repo"), dir.join("forge.git"));
    std::fs::create_dir(&repo).unwrap();
    let text = |p: &std::path::Path| p.display().to_string();
    sh(&repo, &["init", "-q", "-b", "main"]);
    sh(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
    sh(&repo, &["init", "-q", "--bare", &text(&forge)]);
    sh(&repo, &["remote", "add", "origin", &text(&forge)]);
    sh(&repo, &["push", "-q", "origin", "main"]);
    sh(&repo, &["update-ref", "-d", "refs/remotes/origin/main"]);
    let lock = repo.join(".git/refs/remotes/origin/main.lock");
    std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
    std::fs::File::create(&lock)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - lock_age)
        .unwrap();
    let run_s = text(&run);
    let toml = spira_config::process::fixture_toml(
        dir.path(),
        &[("SPIRA_RUN", &run_s), ("SPIRA_GIT_LOCK_STALE_SECS", "300")],
    );
    let home = spira_config::process::fixture_home();
    let _env = testkit::env(&[
        ("SPIRA_TOML", Some(&text(&toml))),
        ("SPIRA_HOME", Some(&text(&home))),
        ("SPIRA_RUN", Some(&run_s)),
    ]);
    let got = spira_config::process::with_fresh(|| {
        spira_runtime::tasks::a::queue_step::edge::git(
            &repo,
            &["fetch", "--quiet", "origin", branch],
            std::time::Duration::from_secs(30),
        )
    })
    .unwrap();
    (dir, run, lock, got)
}

#[test_id(t8y09ad)]
#[test]
fn a_dead_writers_ref_lock_is_cleared_and_the_fetch_then_succeeds() {
    let (_dir, run, lock, got) = locked_fetch(
        "publish-dead-lock",
        std::time::Duration::from_secs(900),
        "main",
    );
    assert!(got.is_ok(), "{got:?}");
    assert!(!lock.exists());
    let log = std::fs::read_to_string(run.join("landing.log")).unwrap();
    let line = log
        .lines()
        .find(|l| l.starts_with("GIT_LOCK_CLEARED "))
        .unwrap_or_else(|| panic!("{log}"));
    assert!(
        line.contains(&format!("lock={}", lock.display())) && line.contains("age_s="),
        "{line}"
    );
}

#[test_id(txyb8lj)]
#[test]
fn a_young_ref_lock_is_left_and_the_fetch_fails_with_gits_message() {
    let (_dir, run, lock, got) =
        locked_fetch("publish-young-lock", std::time::Duration::ZERO, "main");
    assert!(
        got.as_ref().is_err_and(|e| e.contains("File exists")),
        "{got:?}"
    );
    assert!(lock.exists());
    assert!(!std::fs::read_to_string(run.join("landing.log"))
        .unwrap_or_default()
        .contains("GIT_LOCK_CLEARED"));
}

#[test_id(ttgx4se)]
#[test]
fn a_failure_that_names_no_lock_leaves_gits_message_and_an_old_lock_untouched() {
    let (_dir, run, lock, got) = locked_fetch(
        "publish-no-lock-failure",
        std::time::Duration::from_secs(900),
        "absent",
    );
    assert!(
        got.as_ref()
            .is_err_and(|e| e.contains("couldn't find remote ref")),
        "{got:?}"
    );
    assert!(lock.exists());
    assert!(!std::fs::read_to_string(run.join("landing.log"))
        .unwrap_or_default()
        .contains("GIT_LOCK_CLEARED"));
}

#[test_id(t9fq2xe)]
#[test]
fn an_observe_whose_fetch_fails_carries_gits_message() {
    let dir = testkit::TempDir::new("publish-observe-fetch-fails");
    let run = dir.join("run");
    std::fs::create_dir_all(&run).unwrap();
    let text = |p: &std::path::Path| p.display().to_string();
    let repo = dir.join("broken");
    std::fs::create_dir(&repo).unwrap();
    sh(&repo, &["init", "-q", "-b", "main"]);
    sh(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
    sh(&repo, &["branch", "local/main"]);
    sh(
        &repo,
        &["remote", "add", "origin", &text(&dir.join("missing.git"))],
    );
    let map_path = dir.join("fixture.repos");
    std::fs::write(
        &map_path,
        format!("broken|{}|queue.local|local/main|||\n", repo.display()),
    )
    .unwrap();

    let sock = dir.join("lc.sock");
    store_socket(&sock);
    let (run_s, map_s, sock_s) = (text(&run), text(&map_path), text(&sock));
    let toml = spira_config::process::fixture_toml(
        dir.path(),
        &[
            ("SPIRA_RUN", &run_s),
            ("SPIRA_REPO_MAP", &map_s),
            ("SPIRA_HOME_REPO", "broken"),
            ("SPIRA_LC_SOCKET", &sock_s),
            ("SPIRA_LC_LIFECYCLE_ON_STORE", "1"),
            ("SPIRA_FORGE", ""),
        ],
    );
    let home = spira_config::process::fixture_home();
    let _env = testkit::env(&[
        ("SPIRA_TOML", Some(&text(&toml))),
        ("SPIRA_HOME", Some(&text(&home))),
        ("SPIRA_RUN", Some(&run_s)),
        ("SPIRA_REPO_MAP", None),
        ("SPIRA_HOME_REPO", None),
    ]);

    let e = spira_runtime::Effects {
        world: spira_runtime::world::World {
            run_dir: run.clone(),
            queue_dir: dir.join("queue"),
            repo_map: map_path.clone(),
            home_repo: "broken".into(),
            lc_socket: sock.clone(),
            ..Default::default()
        },
        ..Default::default()
    };
    let spec = runtime::EffectSpec::probe("publish.observe", "", 1000);
    let body = spira_config::process::with_fresh(|| edge::observe(&e, "", &spec))
        .unwrap()
        .expect("the observe answers");
    let snap: spira_runtime::tasks::a::publish::Snapshot = serde_json::from_str(&body).unwrap();
    let broken = &snap.repos["broken"];
    assert_eq!(broken.forge_sha, None);
    assert!(
        broken
            .fetch_error
            .as_ref()
            .is_some_and(|m| m.contains("does not appear to be a git repository")),
        "{:?}",
        broken.fetch_error
    );
}

/// The real observe for `publish.observe`; every other effect of every task answers nothing.
struct Observes(spira_runtime::Effects);

impl runtime::host::EffectRunner for Observes {
    fn run(&self, key: &str, spec: &runtime::EffectSpec) -> Result<String, String> {
        if spec.name != spira_runtime::tasks::a::publish::OBSERVE {
            return Ok(String::new());
        }
        spira_config::process::with_fresh(|| edge::observe(&self.0, key, spec)).unwrap()
    }
}

#[test_id(tbzn3zo)]
#[test]
fn publish_reads_the_forge_only_on_a_forge_cause() {
    use runtime::host::{Submit, VirtualDriver};
    use runtime::ports::VirtualClock;
    use runtime::sources::{ScriptedSource, Sources};
    use runtime::{
        EventKind, FileChanged, ForgeChanged, ForgeKind, MemJournal, NullMarker, NullSink,
        StoreChanged, TopicChanged,
    };
    use spira_runtime::tasks::a::publish;
    use std::sync::Arc;

    let dir = testkit::TempDir::new("publish-forge-causes");
    let (run, queue) = (dir.join("run"), dir.join("queue"));
    std::fs::create_dir_all(&run).unwrap();
    std::fs::create_dir_all(queue.join("spira")).unwrap();
    let text = |p: &std::path::Path| p.display().to_string();
    let (repo, forge) = (dir.join("repo"), dir.join("forge.git"));
    std::fs::create_dir(&repo).unwrap();
    sh(&repo, &["init", "-q", "-b", "main"]);
    sh(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
    sh(&repo, &["init", "-q", "--bare", &text(&forge)]);
    sh(&repo, &["remote", "add", "origin", &text(&forge)]);
    sh(&repo, &["push", "-q", "origin", "main"]);
    sh(&repo, &["checkout", "-q", "-b", "local/main"]);
    sh(&repo, &["commit", "-q", "--allow-empty", "-m", "landed"]);
    let head = spira_config::git_refs::sha_of(&repo, "local/main").unwrap();
    // An open publish PR at this head with its CI pending: nothing to do until the forge says otherwise.
    std::fs::write(
        queue.join("spira/publish"),
        format!("pr=7\nhead={head}\nbranch=spira/publish/1\n"),
    )
    .unwrap();
    let map_path = dir.join("fixture.repos");
    std::fs::write(
        &map_path,
        format!("spira|{}|queue.local|local/main|||\n", repo.display()),
    )
    .unwrap();

    let calls = dir.join("calls");
    let bin = dir.join("bin");
    std::fs::create_dir(&bin).unwrap();
    testkit::write_exe(
        bin.join("gh"),
        &format!(
            "#!/bin/sh\necho \"gh $@\" >> {}\ncase \"$*\" in 'pr view'*state*) echo OPEN;; esac\n",
            calls.display()
        ),
    );
    let path = std::env::var("PATH").unwrap();
    let real_git = std::env::split_paths(&path)
        .map(|d| d.join("git"))
        .find(|g| g.is_file())
        .unwrap();
    testkit::write_exe(bin.join("git"), &format!("#!/bin/sh\ncase \"$3\" in fetch) echo \"git $3 $4 $5 $6\" >> {};; esac\nexec {} \"$@\"\n", calls.display(), real_git.display()));

    let sock = dir.join("lc.sock");
    store_socket(&sock);
    let (run_s, map_s, sock_s, gh) = (
        text(&run),
        text(&map_path),
        text(&sock),
        text(&bin.join("gh")),
    );
    let toml = spira_config::process::fixture_toml(
        dir.path(),
        &[
            ("SPIRA_RUN", &run_s),
            ("SPIRA_REPO_MAP", &map_s),
            ("SPIRA_HOME_REPO", "spira"),
            ("SPIRA_LC_SOCKET", &sock_s),
            ("SPIRA_LC_LIFECYCLE_ON_STORE", "1"),
            ("SPIRA_FORGE", ""),
            ("SPIRA_GH", &gh),
        ],
    );
    let home = spira_config::process::fixture_home();
    let shimmed = format!("{}:{path}", bin.display());
    let _env = testkit::env(&[
        ("SPIRA_TOML", Some(&text(&toml))),
        ("SPIRA_HOME", Some(&text(&home))),
        ("SPIRA_RUN", Some(&run_s)),
        ("SPIRA_REPO_MAP", None),
        ("SPIRA_HOME_REPO", None),
        ("PATH", Some(&shimmed)),
    ]);

    const NOW: u64 = 1_794_294_300_000;
    const STEP: u64 = 100_000;
    let world = spira_runtime::world::World {
        run_dir: run.clone(),
        queue_dir: queue.clone(),
        repo_map: map_path.clone(),
        home_repo: "spira".into(),
        lc_socket: sock.clone(),
        ..Default::default()
    };
    let mut settings = spira_runtime::settings::fixture();
    settings.world = world.clone();
    let delivery = |kind: ForgeKind, id: &str| {
        Submit::new(
            &ForgeChanged::submit_id(id),
            runtime::FORGE_STREAM,
            ForgeChanged {
                repository: "acme/widgets".into(),
                kind,
                number: None,
            }
            .kind(),
        )
    };
    let moved = |seq: u64, paths: Vec<std::path::PathBuf>| {
        FileChanged {
            seq,
            paths: paths.iter().map(|p| text(p)).collect(),
            ..Default::default()
        }
        .submit()
    };
    let causes: Vec<(&str, bool, Submit)> = vec![
        (
            "a change under lifecycle/",
            false,
            StoreChanged {
                rev: 3,
                keys: vec!["lifecycle/sp-a".into()],
                after: Some(2),
                ..Default::default()
            }
            .submit(),
        ),
        (
            "a file change in the run directory",
            false,
            moved(1, vec![run.join("some.marker")]),
        ),
        (
            "a pull_request delivery",
            true,
            delivery(ForgeKind::PullRequest, "pr"),
        ),
        ("a push delivery", true, delivery(ForgeKind::Push, "push")),
        (
            "publish_wanted",
            true,
            Submit::new(
                "wanted",
                publish::STREAM,
                EventKind::new(publish::PUBLISH_WANTED, "{}"),
            ),
        ),
        (
            "a land-ref move",
            true,
            Submit::new(
                "landed",
                runtime::event::TOPIC_STREAM,
                TopicChanged {
                    topic: "ref/spira/refs/heads/local/main".into(),
                    payload: "{}".into(),
                }
                .kind(),
            ),
        ),
    ];
    let script = causes
        .iter()
        .enumerate()
        .map(|(i, (_, _, s))| {
            (
                NOW + (i as u64 + 1) * STEP,
                Submit::new(&s.id, &s.stream, s.kind.clone()),
            )
        })
        .collect();

    let clock = VirtualClock::new(NOW);
    let changes = Arc::new(runtime::changes::ScriptedChanges::default());
    changes.set(2);
    let effects = spira_runtime::Effects {
        world,
        ..Default::default()
    };
    let mut engine = spira_config::process::with_fresh(|| {
        spira_runtime::open_engine(
            &settings,
            MemJournal::new(),
            Arc::new(clock.clone()),
            Arc::new(NullMarker),
            Arc::new(NullSink),
            vec![],
            std::time::Duration::from_secs(10),
        )
    })
    .unwrap()
    .unwrap()
    .with_sweep(86_400_000, changes)
    .with_forge_repos(["acme/widgets".to_string()].into());
    spira_runtime::start_causes(&mut engine, &settings, 2);
    let mut sources = Sources::default();
    sources
        .register(Box::new(ScriptedSource::new(
            "causes.script",
            Arc::new(clock.clone()),
            script,
        )))
        .unwrap();
    let mut d = VirtualDriver::new(engine, clock, Arc::new(Observes(effects)))
        .with_sources(sources)
        .unwrap();

    let take = || {
        let asked = std::fs::read_to_string(&calls).unwrap_or_default();
        let _ = std::fs::remove_file(&calls);
        asked
    };
    let read = |asked: &str| {
        asked.contains("git fetch --quiet origin main")
            && asked.contains("gh pr list")
            && asked.contains("gh pr view 7")
    };
    d.run_until(NOW + STEP / 2).unwrap();
    let boot = take();
    assert!(read(&boot), "the runtime's start reads the forge: {boot:?}");
    for (i, (what, forge_cause, _)) in causes.iter().enumerate() {
        if *what == "a land-ref move" {
            sh(
                &repo,
                &["commit", "-q", "--allow-empty", "-m", "landed again"],
            );
        }
        d.run_until(NOW + (i as u64 + 1) * STEP + STEP / 2).unwrap();
        let asked = take();
        if *forge_cause {
            assert!(read(&asked), "{what} reads the forge: {asked:?}");
        } else {
            assert_eq!(asked, "", "{what} starts no fetch and no forge call");
        }
    }
}

#[test_id(ttmy7a2)]
#[test]
fn an_observe_whose_fetch_fails_counts_what_the_last_forge_tip_lacks() {
    let dir = testkit::TempDir::new("publish-observe-trail");
    let run = dir.join("run");
    std::fs::create_dir_all(&run).unwrap();
    let text = |p: &std::path::Path| p.display().to_string();
    let (repo, forge) = (dir.join("behind"), dir.join("forge.git"));
    std::fs::create_dir(&repo).unwrap();
    sh(&repo, &["init", "-q", "-b", "main"]);
    sh(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
    sh(&repo, &["init", "-q", "--bare", &text(&forge)]);
    sh(&repo, &["remote", "add", "origin", &text(&forge)]);
    sh(&repo, &["push", "-q", "origin", "main"]);
    sh(&repo, &["fetch", "-q", "origin", "main"]);
    sh(&repo, &["checkout", "-q", "-b", "local/main"]);
    for i in 0..3 {
        sh(
            &repo,
            &["commit", "-q", "--allow-empty", "-m", &format!("c{i}")],
        );
    }
    std::fs::remove_dir_all(&forge).unwrap();
    let map_path = dir.join("fixture.repos");
    std::fs::write(
        &map_path,
        format!("behind|{}|queue.local|local/main|||\n", repo.display()),
    )
    .unwrap();

    let sock = dir.join("lc.sock");
    store_socket(&sock);
    let (run_s, map_s, sock_s) = (text(&run), text(&map_path), text(&sock));
    let toml = spira_config::process::fixture_toml(
        dir.path(),
        &[
            ("SPIRA_RUN", &run_s),
            ("SPIRA_REPO_MAP", &map_s),
            ("SPIRA_HOME_REPO", "behind"),
            ("SPIRA_LC_SOCKET", &sock_s),
            ("SPIRA_LC_LIFECYCLE_ON_STORE", "1"),
            ("SPIRA_FORGE", ""),
        ],
    );
    let home = spira_config::process::fixture_home();
    let _env = testkit::env(&[
        ("SPIRA_TOML", Some(&text(&toml))),
        ("SPIRA_HOME", Some(&text(&home))),
        ("SPIRA_RUN", Some(&run_s)),
        ("SPIRA_REPO_MAP", None),
        ("SPIRA_HOME_REPO", None),
    ]);
    let e = spira_runtime::Effects {
        world: spira_runtime::world::World {
            run_dir: run.clone(),
            queue_dir: dir.join("queue"),
            repo_map: map_path.clone(),
            home_repo: "behind".into(),
            lc_socket: sock.clone(),
            ..Default::default()
        },
        ..Default::default()
    };
    let spec = runtime::EffectSpec::probe("publish.observe", "", 1000);
    let body = spira_config::process::with_fresh(|| edge::observe(&e, "", &spec))
        .unwrap()
        .expect("the observe answers");
    let snap: spira_runtime::tasks::a::publish::Snapshot = serde_json::from_str(&body).unwrap();
    let trail = snap.repos["behind"].trail.clone().unwrap().unwrap();
    assert_eq!(trail.count, 3);
    assert!(trail.oldest_arrival.is_some());
    assert!(!snap.repos["behind"].unfetched);

    sh(
        &repo,
        &["update-ref", "refs/remotes/origin/main", "local/main"],
    );
    let again = runtime::EffectSpec::probe("publish.observe", r#"{"read":true}"#, 1000);
    let body = spira_config::process::with_fresh(|| edge::observe(&e, "", &again))
        .unwrap()
        .expect("the second observe answers");
    let snap: spira_runtime::tasks::a::publish::Snapshot = serde_json::from_str(&body).unwrap();
    assert!(snap.repos["behind"].unfetched);
    assert_eq!(snap.repos["behind"].fetch_error, None);
}
