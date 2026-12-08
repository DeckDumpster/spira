//! `VmRunner`'s fence probe against a real git tree and the real `gate fence-run`.

#[macro_use]
extern crate spira_test_id;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use batcher::core::Member;
use batcher::drive::RoundRunner;
use batcher_cut::io::{lifecycle_tests_env, Land, Repo};
use batcher_cut::vm::VmRunner;

fn gate_bin() -> PathBuf {
    testkit::bin_exe("gate")
}

fn member(id: &str, tip: &str) -> Member {
    Member {
        id: id.into(),
        tip: tip.into(),
        title: String::new(),
        priority: None,
        express: false,
        base_fix: false,
        certified_at: 0,
        stack: Default::default(),
        blocked_by: vec![],
        provisional: false,
        entangled: vec![],
    }
}

#[test_id(tklfmx3)]
#[test]
fn a_fence_rerun_is_red_exactly_on_the_subset_that_breaks_it() {
    let d = testkit::TempDir::new("fence-green");
    let mut env = lifecycle_tests_env(d.path());
    env.gate_bin = gate_bin();
    let toml = spira_config::process::fixture_toml(d.path(), &[])
        .display()
        .to_string();
    let release = d.path().join("release").display().to_string();
    let _env = testkit::env(&[
        ("SPIRA_TOML", Some(&toml)),
        (spira_config::RELEASE_ENV, Some(&release)),
    ]);
    let repo = Repo {
        name: "fx".into(),
        path: d.path().join("repo"),
        base: "main".into(),
        forge: PathBuf::new(),
        land: Land::Local,
    };
    let r = &repo.path;
    fs::create_dir_all(r.join("spira")).unwrap();
    testkit::git(r, &["init", "-q", "-b", "main"]);
    fs::write(r.join("gate.steps"), "step bash spira/poisoned.sh\n").unwrap();
    fs::write(r.join("spira/poisoned.sh"), "if [ -e poison ]; then echo \"poisoned.sh: poison present at callers.rs:726\" >&2; exit 1; fi\n").unwrap();
    let commit = |msg: &str| {
        testkit::git(r, &["add", "-A"]);
        testkit::git(
            r,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-qm",
                msg,
            ],
        );
        testkit::git(r, &["rev-parse", "HEAD"]).trim().to_string()
    };
    let base = commit("base");
    let branch = |name: &str, file: &str| {
        testkit::git(r, &["checkout", "-q", "-b", name, "main"]);
        fs::write(r.join(file), "x\n").unwrap();
        commit(name)
    };
    let (bad, good) = (branch("bad", "poison"), branch("good", "harmless"));
    testkit::git(r, &["checkout", "-q", "main"]);
    let (bad, good) = (member("sp-bad", &bad), member("sp-good", &good));
    let mut run = VmRunner::new(&env, &repo, &repo.path, &base, "r1", BTreeMap::new()).unwrap();
    run.set_members(&[bad.clone(), good.clone()]);

    assert_eq!(
        run.filter_green_in("fence-poisoned", &[], std::slice::from_ref(&good)),
        Some(true)
    );
    assert_eq!(
        run.filter_green_in("fence-poisoned", &[], std::slice::from_ref(&bad)),
        Some(false)
    );
}
