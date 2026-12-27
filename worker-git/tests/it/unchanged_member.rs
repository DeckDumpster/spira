// A submission with nothing to merge, from the assemble that finds it to what the store is told.

use std::fs;

use batcher_cut::io::{Env, Land, Repo};
use deciders::batcher_local::{Assembled, Leg};
use testkit::git;
use worker_git::batcher_local as worker;

struct Fx {
    _tmp: testkit::TempDir,
    repo: Repo,
    env: Env,
    tip: String,
}

/// A repository on `main` whose newest commits carry `subjects`, and a branch nobody committed to.
fn fixture(subjects: &[&str]) -> Fx {
    let tmp = testkit::TempDir::new("unchanged-member");
    let path = tmp.path().join("repo");
    fs::create_dir(&path).unwrap();
    git(&path, &["init", "-q", "-b", "main"]);
    git(&path, &["commit", "-q", "--allow-empty", "-m", "base"]);
    for s in subjects {
        git(&path, &["commit", "-q", "--allow-empty", "-m", s]);
    }
    let tip = git(&path, &["rev-parse", "HEAD"]);
    let repo = Repo {
        name: "fixture".into(),
        path,
        base: "main".into(),
        forge: "forge".into(),
        land: Land::Local,
    };
    let env = batcher_cut::io::lifecycle_tests_env(tmp.path());
    Fx {
        _tmp: tmp,
        repo,
        env,
        tip,
    }
}

impl Fx {
    fn assembled(&self) -> Assembled {
        let leg = Leg {
            members: vec![("sp-one".into(), self.tip.clone())],
            key: "fixture:1".into(),
            ..Leg::on("fixture")
        };
        worker::assemble_on(&self.env, &self.repo, &leg).unwrap()
    }
}

#[test_id(tzfzafa)]
#[test]
fn a_branch_nobody_committed_to_is_unchanged_with_no_landing_to_name() {
    let fx = fixture(&["sp-one1: another item whose id only starts the same"]);
    let a = fx.assembled();
    assert!(a.merged.is_empty(), "{a:?}");
    assert_eq!(a.unchanged.len(), 1, "{a:?}");
    assert_eq!(a.unchanged[0].id, "sp-one");
    assert_eq!(a.unchanged[0].landed, "");
}

#[test_id(t1b33ye)]
#[test]
fn a_commit_on_the_base_that_names_the_item_is_its_landing_unless_a_revert_followed() {
    let landed = fixture(&["sp-one: the change"]);
    assert_eq!(landed.assembled().unchanged[0].landed, landed.tip);
    let undone = fixture(&["sp-one: the change", "Revert \"sp-one: the change\""]);
    assert_eq!(undone.assembled().unchanged[0].landed, "");
}
