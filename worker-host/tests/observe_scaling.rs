// worker-host/tests/observe_scaling.rs
// What one pass of `sentinel-call.observe` costs, with builders live and with old worktrees,
// build folders and finished files behind. One test program: it sets the process environment.

use std::sync::Arc;

#[macro_use]
extern crate spira_test_id;

use deciders::sentinel_call as sc;
use runtime::ports::VirtualClock;
use spira_config::build_dir;
use testkit::lc_store::LcStore;
use testkit::scaling::{count, live_builders, shape, History, Seeded};
use worker_host::{sentinel_call, Env};

struct Host {
    root: testkit::TempDir,
    toml: std::path::PathBuf,
}

#[test_id(tq8sm3v)]
#[test]
fn an_observe_reads_the_live_builders_and_nothing_old() {
    let store = LcStore::serving("observe-scaling");
    let hosts = Seeded::new(|history: History| {
        let root = testkit::TempDir::new("observe-scaling");
        let (run, base, runes) = (
            root.path().join("run"),
            root.path().join("builds"),
            root.path().join("runes"),
        );
        history.seed_run(&run);
        history.seed_trees(&run.join("worktree"));
        for (n, tree) in history
            .seed_trees(&base.join("old"))
            .into_iter()
            .enumerate()
        {
            let slot = base.join(format!("spira/{}", n + 1));
            std::fs::create_dir_all(slot.parent().unwrap()).unwrap();
            std::fs::rename(tree, &slot).unwrap();
            std::fs::write(slot.with_extension("lock"), "").unwrap();
            std::fs::write(slot.with_extension(format!("idle.{n}")), "").unwrap();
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
            ],
        );
        Host { root, toml }
    });
    let units = runtime::units::from_value(Arc::new(VirtualClock::new(0)), Some("scripted"))
        .unwrap()
        .units();
    let got = shape("worker-host", |history, beads| {
        let host = hosts.at(history);
        let runes = host.root.path().join("runes");
        let _env = testkit::env(&[
            (spira_config::process::TOML_ENV, host.toml.to_str()),
            ("SPIRA_RUNES_DIR", runes.to_str()),
        ]);
        live_builders(&host.root.path().join("run"), beads);
        let mut env = Env::pinned(None).expect("the fixture pins an environment");
        env.units = Some(units.clone());
        env.run_dir = host.root.path().join("run");
        let input = serde_json::json!({
            "pinned": { "SPIRA_RUNES": "builder", "SPIRA_RUN": env.run_dir },
            "claimable": r#"{"rev":4,"beads":[]}"#,
        })
        .to_string();
        let (said, counts) = count(|| sentinel_call::observe(&env, &input));
        let snap: sc::Snapshot =
            serde_json::from_str(&said.expect("the observe is answered")).unwrap();
        let live = snap.live_dwarves.len();
        eprintln!("{history:?} {beads}: {live} live, {counts:?}");
        counts
    });
    assert_eq!(got, Ok(()));
}
