//! The override `batcher recut` writes reaches the machine through the real observe, which
//! removes one no unjudged round can take.

#[macro_use]
extern crate spira_test_id;
use batcher_cut::pace;
use runtime::event::EffectSpec;
use spira_runtime::tasks::a::batcher_local::*;
use spira_runtime::Effects;

#[test_id(t9mf9xi)]
#[test]
fn the_observe_reports_a_usable_override_and_removes_one_that_is_not() {
    let dir = testkit::TempDir::new("batcher-recut-observe");
    let run = dir.path().join("run");
    std::fs::create_dir_all(&run).unwrap();
    let tree = dir.path().join("repo");
    std::fs::create_dir_all(&tree).unwrap();
    testkit::git(&tree, &["init", "-q", "-b", "main"]);
    testkit::git(
        &tree,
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
    let map = dir.path().join("repos");
    std::fs::write(&map, format!("spira|{}|queue.local|main\n", tree.display())).unwrap();
    let sock = dir.path().join("lc.sock");
    let release = dir.path().join("release");
    std::fs::create_dir_all(release.join("bin")).unwrap();
    for tool in [
        "gate",
        "queue",
        "rebase-stale",
        "round-vm",
        "testenv",
        "test-registry",
        "tsd-write",
    ] {
        testkit::write_exe(release.join("bin").join(tool), "#!/bin/sh\nexit 0\n");
    }
    testkit::write_exe(
        release.join("bin").join("spira-lc"),
        "#!/bin/sh\necho '[]'\n",
    );
    let text = |p: &std::path::Path| p.display().to_string();
    let toml = spira_config::process::fixture_toml(
        &dir,
        &[
            ("SPIRA_LC_SOCKET", &text(&sock)),
            ("SPIRA_RUN", &text(&run)),
            ("SPIRA_REPO_MAP", &text(&map)),
            ("SPIRA_HOME_REPO", "spira"),
            ("SPIRA_BATCHER_ENABLE", "1"),
        ],
    );
    let home = spira_config::process::fixture_home();
    let _env = testkit::env(&[
        ("SPIRA_TOML", Some(&text(&toml))),
        ("SPIRA_HOME", Some(&text(&home))),
        ("SPIRA_RELEASE", Some(&text(&release))),
        ("SPIRA_REPO_MAP", Some(&text(&map))),
        ("SPIRA_HOME_REPO", Some("spira")),
        ("XDG_RUNTIME_DIR", Some(&text(&run))),
    ]);
    let _door = spira_lc::door::MemoryDoor::serve(&sock).unwrap();

    let files = pace::Files::new(&run, "spira");
    files
        .allow_recut("r9", "operator", "the mirror is back", 1)
        .unwrap();
    files
        .allow_recut("r1", "operator", "a mistyped round", 2)
        .unwrap();
    let carry = Carry {
        repos: [(
            "spira".to_string(),
            RepoCarry {
                unjudged: vec![Unjudged {
                    rounds: vec!["r9".into()],
                    ..Unjudged::default()
                }],
                ..RepoCarry::default()
            },
        )]
        .into(),
    };
    let spec = EffectSpec::probe(OBSERVE, serde_json::to_string(&carry).unwrap(), 10_000);
    let snap: Snapshot =
        serde_json::from_str(&edge::observe(&Effects::default(), "", &spec).unwrap()).unwrap();

    let batches = |r: &[pace::Recut]| r.iter().map(|r| r.batch.clone()).collect::<Vec<_>>();
    assert_eq!(batches(&snap.repos["spira"].recuts), ["r9"]);
    assert_eq!(batches(&files.recuts()), ["r9"]);
}
