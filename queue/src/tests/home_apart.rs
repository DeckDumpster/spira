//! A Home repository whose runtime is managed apart (`SPIRA_HOME_REPO_SHIPS_RELEASE` false):
//! no landing of it builds, verifies or activates a release.

use super::round::{batch_of, declare_own_testenv, round_world, T_ROUND};
use super::*;

fn apart() -> T {
    let mut t = T::new(LandMode::QueueLocal);
    t.lib.s.home_repo = "spira".into();
    t.lib.s.home_ships_release = Some(false);
    local_repo(&t);
    release_in_force(&t);
    t
}

fn current(t: &T) -> PathBuf {
    fs::read_link(t.s().releases.clone().unwrap().join("current")).unwrap()
}

fn land(t: &T, extra: &[&str]) -> i32 {
    let mut argv = vec!["land-local", "--head", "h1", "--members", "sp-a:ta"];
    argv.extend_from_slice(extra);
    t.run(&argv)
}

#[test_id(tjrw9q1)]
#[test]
fn a_landing_of_the_home_repository_with_no_worktree_lands_and_calls_no_release() {
    let t = apart();
    let before = current(&t);
    assert_eq!(land(&t, &[]), 0, "{}", t.err());
    assert_eq!(t.landed_ref().as_deref(), Some("h1"));
    assert!(release_argv(&t).is_empty(), "{:?}", release_argv(&t));
    assert_eq!(current(&t), before);
}

#[test_id(tjrw9q2)]
#[test]
fn a_landing_handed_a_worktree_with_no_built_binaries_lands_all_the_same() {
    let t = apart();
    let wt = testkit::TempDir::new("queue-apart-wt");
    t.git.set("HEAD", "h1");
    let path = wt.path().display().to_string();
    assert_eq!(land(&t, &["--worktree", &path]), 0, "{}", t.err());
    assert_eq!(t.landed_ref().as_deref(), Some("h1"));
    assert!(release_argv(&t).is_empty(), "{:?}", release_argv(&t));
}

#[test_id(tjrw9q3)]
#[test]
fn a_landing_with_the_key_unregistered_is_refused_naming_it() {
    let mut t = apart();
    t.lib.s.home_ships_release = None;
    assert_ne!(land(&t, &[]), 0);
    assert!(
        t.err().contains("SPIRA_HOME_REPO_SHIPS_RELEASE"),
        "{}",
        t.err()
    );
    assert_eq!(t.git.get("refs/heads/local/main").as_deref(), Some("b0"));
}

#[test_id(tjrw9q4)]
#[test]
fn a_rollback_of_the_home_repository_needs_no_release_of_the_previous_head() {
    let t = apart();
    fs::write(t.qfile("round-seq"), "2\n").unwrap();
    t.git.set("refs/archive/rounds/1", "p1");
    t.git.set("refs/heads/local/main", "h2");
    let before = current(&t);
    assert_eq!(t.run(&["rollback-local"]), 0, "{}", t.err());
    assert_eq!(t.git.get("refs/heads/local/main").as_deref(), Some("p1"));
    assert!(release_argv(&t).is_empty(), "{:?}", release_argv(&t));
    assert_eq!(current(&t), before);
    assert!(!t.out().contains("release"), "{}", t.out());
}

#[test_id(tjrw9q5)]
#[test]
fn a_text_only_tip_lands_by_lint_when_the_release_in_force_has_no_binding() {
    let mut t = T::new(LandMode::QueueLocal);
    t.lib.s.home_repo = "spira".into();
    t.lib.s.home_ships_release = Some(false);
    t.lib.s.text_only.push("README.md".into());
    text_branch(&t, &[("README.md", 1, 0)]);
    release_in_force_at(&t, "r0");
    assert_eq!(t.run(&["submit", "spira/sp-a"]), 0, "{}", t.err());
    assert_eq!(t.landed_ref().as_deref(), Some("t1"));
    assert!(t.out().contains("lands by lint, no round"), "{}", t.out());
    assert!(release_argv(&t).is_empty(), "{:?}", release_argv(&t));
}

const HEAD: &str = "mergedta";
const PROVIDER_PATH: &str = "provider/src/lib.rs";

fn manifest(t: &T) -> Vec<u8> {
    fs::read(t.s().releases.clone().unwrap().join("current/MANIFEST")).unwrap()
}

/// A release in force whose commit the repository never held, with a MANIFEST recording it.
fn release_of_a_commit_the_repository_never_held(t: &T) {
    release_in_force_at(t, "r0");
    let rel = t.s().releases.clone().unwrap();
    fs::write(
        rel.join("r0/MANIFEST"),
        "release r0\nrepo spira\ncommit ffffffffffffffffffffffffffffffffffffffff\n",
    )
    .unwrap();
}

fn provider_round() -> T {
    let mut t = round_world();
    t.lib.s.home_repo = "spira".into();
    t.lib.s.home_ships_release = Some(false);
    release_of_a_commit_the_repository_never_held(&t);
    *t.git.merged_as.borrow_mut() = Some(HEAD.into());
    t.git.trees.borrow_mut().insert(HEAD.into(), T_ROUND.into());
    t.git.ancestor("b0", HEAD);
    t.git.ancestor("ta", HEAD);
    t.git.stat("b0", HEAD, &[(PROVIDER_PATH, 3, 1)]);
    t.git.stat("local/main", "ta", &[(PROVIDER_PATH, 3, 1)]);
    *t.scripts.round_vm.borrow_mut() = RunOut::default();
    *t.scripts.round_vm_results.borrow_mut() = vec![("test-a.sh".into(), "ok 3 1 fp p e 0".into())];
    t.git.set("refs/heads/spira/sp-a", "ta");
    t
}

fn open_pass_land(t: &T) -> String {
    assert_eq!(
        t.run(&["round", "open", "--members", "sp-a:ta"]),
        0,
        "{}",
        t.err()
    );
    let batch = batch_of(t);
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert_eq!(t.run(&["round", "land", &batch]), 0, "{}", t.err());
    batch
}

/// The queue's half of the chain: `work submit` hands the branch over, and everything after
/// it runs here with the release in force left as it was found.
#[test_id(tjrwq01)]
#[test]
fn a_provider_only_candidate_submits_certifies_lands_and_publishes_with_the_runtime_untouched() {
    let t = provider_round();
    let (link, bytes) = (current(&t), manifest(&t));

    assert_eq!(t.run(&["submit", "spira/sp-a"]), 0, "{}", t.err());
    open_pass_land(&t);
    assert_eq!(t.landed_ref().as_deref(), Some(HEAD));

    full_suite_passed(&t, HEAD);
    t.git.set("refs/remotes/origin/main", "f0");
    t.git.ancestor("f0", HEAD);
    *t.git.log.borrow_mut() = vec![RangeCommit {
        sha: HEAD.into(),
        parents: vec!["b0".into(), "ta".into()],
        subject: "spira: land sp-a".into(),
    }];
    assert_eq!(t.run(&["publish"]), 0, "{}\n{}", t.out(), t.err());
    assert!(
        fs::read_to_string(t.qfile("publish"))
            .unwrap()
            .contains(&format!("head={HEAD}")),
        "the publish record names the landed candidate"
    );

    assert!(release_argv(&t).is_empty(), "{:?}", release_argv(&t));
    assert_eq!(current(&t), link);
    assert_eq!(manifest(&t), bytes);
}

#[test_id(tjrwq02)]
#[test]
fn a_round_landing_a_non_text_member_of_the_home_repository_calls_no_release() {
    let t = provider_round();
    let (link, bytes) = (current(&t), manifest(&t));
    open_pass_land(&t);
    assert_eq!(t.landed_ref().as_deref(), Some(HEAD));
    assert!(release_argv(&t).is_empty(), "{:?}", release_argv(&t));
    assert_eq!(current(&t), link);
    assert_eq!(manifest(&t), bytes);
}

/// Guards `publish`, which sp-jrw9rb did not change: a range holding a Home landing opens its
/// publish PR whatever the release in force holds, and builds no release.
#[test_id(tjrwq03)]
#[test]
fn a_publish_of_a_range_the_release_in_force_lacks_opens_its_pr_and_calls_no_release() {
    let mut t = T::new(LandMode::QueueLocal);
    t.lib.s.home_repo = "spira".into();
    t.lib.s.home_ships_release = Some(false);
    publishable(&t);
    release_of_a_commit_the_repository_never_held(&t);
    let (link, bytes) = (current(&t), manifest(&t));
    assert_eq!(t.run(&["publish"]), 0, "{}\n{}", t.out(), t.err());
    assert!(
        t.lib.has("push origin m3:refs/heads/spira/publish/"),
        "{:?}",
        t.lib.calls.borrow()
    );
    assert!(release_argv(&t).is_empty(), "{:?}", release_argv(&t));
    assert_eq!(current(&t), link);
    assert_eq!(manifest(&t), bytes);
}

#[test_id(tjrwq04)]
#[test]
fn a_home_repository_that_declares_its_own_testenv_runs_its_ci_entry_certifies_and_lands_with_no_release(
) {
    let t = provider_round();
    *t.scripts.round_vm.borrow_mut() = RunOut {
        rc: 2,
        out: String::new(),
        err: "round-vm must not run".into(),
    };
    let (link, bytes) = (current(&t), manifest(&t));
    assert_eq!(
        t.run(&["round", "open", "--members", "sp-a:ta"]),
        0,
        "{}",
        t.err()
    );
    let batch = batch_of(&t);
    declare_own_testenv(&t);
    assert_eq!(t.run(&["round", "certify", &batch]), 0, "{}", t.err());
    assert!(
        t.scripts
            .calls
            .borrow()
            .iter()
            .any(|c| c.starts_with("repo-round-vm ") && c.contains("entry=deploy/ci.sh all")),
        "{:?}",
        t.scripts.calls.borrow()
    );
    assert_eq!(t.run(&["round", "land", &batch]), 0, "{}", t.err());
    assert_eq!(t.landed_ref().as_deref(), Some(HEAD));
    assert!(release_argv(&t).is_empty(), "{:?}", release_argv(&t));
    assert_eq!(current(&t), link);
    assert_eq!(manifest(&t), bytes);
}
