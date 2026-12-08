//! `sweep.reclaim`'s registered probe runner on a real `Effects`. Its own binary because it edits
//! `SPIRA_TOML`.

#[macro_use]
extern crate spira_test_id;

use runtime::host::EffectRunner;
use spira_runtime::tasks::c::sweep_reclaim::{self as task, Backlog, Repo, Snapshot};
use spira_runtime::Effects;

#[test_id(ttbmu12)]
#[test]
fn the_probe_runner_observes_the_configured_wiki_checkout_and_its_backlog() {
    let dir = testkit::TempDir::new("sweep-reclaim-runners");
    let sub = |name: &str| {
        let d = dir.path().join(name);
        std::fs::create_dir_all(&d).unwrap();
        d.display().to_string()
    };
    let (wiki, run, tmp, cache, home) = (
        sub("wiki"),
        sub("run"),
        sub("tmp"),
        sub("cache"),
        sub("home"),
    );
    let git = |args: &[&str]| {
        assert!(
            std::process::Command::new("git")
                .arg("-C")
                .arg(&wiki)
                .args(args)
                .output()
                .unwrap()
                .status
                .success(),
            "git {args:?}"
        )
    };
    git(&["init", "-q"]);
    std::fs::write(dir.path().join("wiki/page"), "one\n").unwrap();
    git(&["hash-object", "-w", "page"]);
    let toml = spira_config::process::fixture_toml(
        &dir,
        &[
            ("SPIRA_WIKI", &wiki),
            ("SPIRA_RUN", &run),
            ("SPIRA_TMP_PROBE_PATH", &tmp),
            ("SPIRA_RECLAIM_CACHE_DIR", &cache),
        ],
    );
    // HOME holds the unit dir the log targets are read from.
    let _env = testkit::env(&[("SPIRA_TOML", toml.to_str()), ("HOME", Some(&home))]);
    let map = dir.path().join("repos");
    std::fs::write(&map, "").unwrap();
    let effects = Effects {
        world: spira_runtime::world::World {
            repo_map: map,
            ..Default::default()
        },
        ..Default::default()
    };

    spira_config::process::with_fresh(|| {
        let probe = runtime::EffectSpec::probe(task::OBSERVE, "", 10_000);
        let snap: Snapshot =
            serde_json::from_str(&effects.run(&probe.key, &probe).unwrap()).unwrap();
        assert_eq!(
            snap.repos,
            [Repo {
                name: "wiki".into(),
                path: wiki.clone(),
                backlog: Some(Backlog {
                    loose: 1,
                    unindexed_packs: 0
                }),
                ..Default::default()
            }]
        );
    })
    .unwrap();
}
