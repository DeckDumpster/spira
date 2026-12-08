//! What the hel observes open under a repository's `.git`. This binary sets PATH and installs the
//! process's store view, so it is its own process.

#[macro_use]
extern crate spira_test_id;

#[path = "git_idle_fixture/mod.rs"]
mod fixture;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use runtime::host::EffectRunner;

use fixture::*;
use spira_runtime::tasks::c::{
    hel_reap_stale as stale, hel_reap_terminal as terminal, hel_sweep as sweep,
};

const TREES: [&str; 3] = ["sp-term01", "sp-term02", "sp-term03"];

fn add_trees(f: &Fixture, root: &Path) {
    std::fs::create_dir_all(root).unwrap();
    for n in TREES {
        git(
            &f.local,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                &format!("spira/{n}"),
                root.join(n).to_str().unwrap(),
            ],
            1,
        );
    }
}

fn observe(f: &Fixture, name: &str, input: &str) -> String {
    f.effects
        .run(
            "k",
            &runtime::EffectSpec::keyed(name, "k", input.to_string(), 60_000),
        )
        .expect(name)
}

fn walk(f: &Fixture) {
    let mut from = String::new();
    loop {
        let s: sweep::Snapshot = serde_json::from_str(&observe(f, sweep::OBSERVE, &from)).unwrap();
        let Some(next) = s.repos.first() else { return };
        from = next.clone();
    }
}

#[test_id(tz21qfb)]
#[test]
fn a_second_sweep_observe_with_nothing_moved_opens_no_ref_and_no_registration() {
    let f = fixture(testkit::env);
    spira_config::process::with_fresh(|| {
        let lc = spira_store::lc_call::LcClient::configured().unwrap();
        let views = store_view::install(Arc::new(store_view::Projection::new(
            lc,
            std::time::Duration::from_secs(3600),
            Arc::new(std::time::Instant::now),
        )));
        views.load().unwrap();
        let _watching = views.hold_watching();
        add_trees(&f, &f.effects.world.run_dir.join("worktree"));
        let roots: Vec<PathBuf> = [&f.local, &f.pr]
            .iter()
            .flat_map(|r| ["refs", "worktrees"].map(|d| r.join(".git").join(d)))
            .filter(|d| d.is_dir())
            .collect();
        for r in [&f.local, &f.pr] {
            testkit::settle_git_refs(r);
        }
        let registration = f.local.join(".git/worktrees").join(TREES[0]).join("gitdir");
        let control = testkit::opens_under(&roots, || drop(std::fs::read(&registration).unwrap()));
        assert_eq!(
            control.get(&registration),
            Some(&1),
            "positive control: {control:?}"
        );
        walk(&f);
        let opened = testkit::opens_under(&roots, || walk(&f));
        assert!(opened.is_empty(), "{opened:#?}");
    })
    .unwrap();
}

/// The registration files `run` opened more than once, and how many it opened at all.
fn reread(f: &Fixture, run: impl FnOnce()) -> (Vec<(PathBuf, usize)>, usize) {
    let opened = testkit::opens_under(&[f.local.join(".git/worktrees")], run);
    let files: Vec<(PathBuf, usize)> = opened.into_iter().filter(|(p, _)| p.is_file()).collect();
    let all = files.len();
    (files.into_iter().filter(|(_, n)| *n > 1).collect(), all)
}

#[test_id(tkdzyzp)]
#[test]
fn a_reaper_observe_reads_each_registration_at_most_once() {
    let f = fixture(testkit::env);
    spira_config::process::with_fresh(|| {
        let root = f.effects.world.run_dir.join("worktree");
        add_trees(&f, &root);
        let mut rows: Vec<(String, String)> = TREES
            .iter()
            .map(|n| (n.to_string(), "LANDED".to_string()))
            .collect();
        rows.push(("sp-live01".into(), "WORKING".into()));
        *f.checkout_rows.lock().unwrap() = rows;
        for name in [terminal::OBSERVE, stale::OBSERVE] {
            if name == stale::OBSERVE {
                // Idle long enough that the merged questions are asked.
                *f.checkout_rows.lock().unwrap() = vec![("sp-live01".into(), "WORKING".into())];
                let old = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
                for n in TREES {
                    let admin = f.local.join(".git/worktrees").join(n);
                    for p in [root.join(n), admin.join("HEAD"), admin.join("index")] {
                        std::fs::File::open(p).unwrap().set_modified(old).unwrap();
                    }
                }
            }
            observe(&f, name, "");
            // A registration dated ahead is never settled, so each key asked for reads it again,
            // however fast the test runs. HEAD's age is what the stale reaper calls idle.
            let ahead = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
            let dated: &[&str] = if name == stale::OBSERVE {
                &["gitdir"]
            } else {
                &["gitdir", "HEAD"]
            };
            for n in TREES {
                for file in dated {
                    std::fs::File::open(f.local.join(".git/worktrees").join(n).join(file))
                        .unwrap()
                        .set_modified(ahead)
                        .unwrap();
                }
            }
            let (twice, read) = reread(&f, || drop(observe(&f, name, "")));
            assert!(read > 0, "positive control: {name} read a registration");
            assert!(twice.is_empty(), "{name}: {twice:#?}");
        }
    })
    .unwrap();
}
