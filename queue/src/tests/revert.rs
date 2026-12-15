//! `queue revert`: a landing undone, its release reused or rolled back, its item sent back.

use super::round::round_world;
use super::*;

const TIP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const GIVEN: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const REVERT: &str = "rv-l0";
const REAPPLY: &str = "rv-rv-l0";
const BRANCH: &str = "refs/heads/spira/sp-z";

/// sp-z landed as the merge `l0` (parents b0 and its tip) and `hd` was landed after it; a round
/// `hand-1` of sp-a and sp-b is open.
fn world() -> T {
    let t = round_world();
    assert_eq!(
        t.run(&[
            "round",
            "open",
            "--members",
            "sp-a:ta,sp-b:tb",
            "--name",
            "hand-1"
        ]),
        0,
        "{}",
        t.err()
    );
    t.git.set("refs/heads/local/main", "hd");
    t.git.set(BRANCH, TIP);
    t.git.ancestor("l0", "hd");
    t.git.ancestor("b0", "l0");
    t.git.ancestor(TIP, "l0");
    *t.git.log.borrow_mut() = vec![
        RangeCommit {
            sha: "hd".into(),
            parents: vec!["l0".into()],
            subject: "spira: land sp-y — other".into(),
        },
        RangeCommit {
            sha: "l0".into(),
            parents: vec!["b0".into(), TIP.into()],
            subject: "spira: land sp-z — the change".into(),
        },
    ];
    t.lc_row("sp-z", "LANDED", TIP, 100);
    t.lc.bead_rows
        .borrow_mut()
        .insert("sp-z".into(), ("LANDED".into(), "7".into()));
    t
}

fn revert(t: &T, extra: &[&str]) -> i32 {
    let mut argv = vec![
        "revert",
        "sp-z",
        "--by",
        "concierge",
        "--reason",
        "its release failed activation",
    ];
    argv.extend_from_slice(extra);
    t.run(&argv)
}

fn calls(t: &T) -> Vec<String> {
    t.git.calls.borrow().clone()
}

fn lc_calls(t: &T) -> Vec<String> {
    t.lc.calls.borrow().clone()
}

fn unchanged(t: &T) {
    assert_eq!(
        t.landed_ref().as_deref(),
        Some("hd"),
        "the landing ref is unmoved"
    );
    assert_eq!(
        t.git.get(BRANCH).as_deref(),
        Some(TIP),
        "the item's branch is unmoved"
    );
    assert_eq!(
        t.lc.bead_row("sp-z").map(|r| r.state).as_deref(),
        Some("LANDED")
    );
    assert!(
        !lc_calls(t).iter().any(|c| c.starts_with("event bead sp-z")),
        "{:?}",
        lc_calls(t)
    );
    assert!(!t.landing_log().contains("QUEUE REVERT"));
}

#[cfg(feature = "integration")]
#[test_id(tbjqhsn)]
#[test]
fn a_revert_that_sends_the_item_back_publishes_its_branch() {
    let broker = testkit::broker::Broker::up();
    let mut t = world();
    t.refs = refs_on(broker.socket());
    assert_eq!(revert(&t, &["--round", "subvert"]), 0, "{}", t.err());
    assert_eq!(
        retained_ref(&mut t, &broker, "refs/heads/spira/sp-z"),
        [
            serde_json::json!({"repo": "spira", "ref": "refs/heads/spira/sp-z", "old": TIP, "new": REAPPLY})
        ]
    );
}

#[test_id(tkqiywn)]
#[test]
fn revert_lands_the_revert_and_sends_the_item_to_rework() {
    let t = world();
    assert_eq!(revert(&t, &["--round", "subvert"]), 0, "{}", t.err());
    let git = calls(&t);
    assert!(
        git.iter().any(|c| c.starts_with("revert-onto onto=hd commit=l0 parent=b0 message=Revert \"spira: land sp-z — the change\"|")
            && c.contains("This reverts commit l0.|") && c.contains("queue revert sp-z by concierge: its release failed activation")),
        "{git:?}"
    );
    assert_eq!(t.landed_ref().as_deref(), Some(REVERT));
    assert_eq!(
        t.git.get(BRANCH).as_deref(),
        Some(REAPPLY),
        "the branch re-applies the change on the revert"
    );
    assert!(git.iter().any(|c| c.starts_with(&format!("revert-onto onto={REVERT} commit={REVERT} parent=hd message=Reapply \"spira: land sp-z — the change\""))), "{git:?}");
    let event = lc_calls(&t)
        .into_iter()
        .find(|c| c.starts_with("event bead sp-z LANDED 7 {\"Reverted\":"))
        .unwrap_or_default();
    let v: serde_json::Value =
        serde_json::from_str(event.trim_start_matches("event bead sp-z LANDED 7 ")).unwrap();
    assert_eq!(v["Reverted"]["revert_sha"], REVERT);
    assert_eq!(v["Reverted"]["tip"], REAPPLY);
    assert_eq!(v["Reverted"]["break_glass"]["evidence_tip"], REVERT);
    assert_eq!(
        t.lc.bead_row("sp-z").map(|r| r.state).as_deref(),
        Some("REWORK")
    );
    assert!(
        !lc_calls(&t)
            .iter()
            .any(|c| c.contains("Delivered") || c.contains("ContentOnBase")),
        "{:?}",
        lc_calls(&t)
    );
    assert!(
        lc_calls(&t)
            .iter()
            .any(|c| c.starts_with("fact sp-z send-back concierge")),
        "{:?}",
        lc_calls(&t)
    );
    let log = t.landing_log();
    assert!(
        log.contains("QUEUE REVERT")
            && log.contains("landing=l0 revert=rv-l0 by=concierge round=subvert voided=hand-1"),
        "{log}"
    );
    let mails = t.lib.mails.borrow().clone();
    assert!(
        mails
            .iter()
            .any(|(_, b)| b.contains("Members: - reverts=sp-z:aaaa")),
        "{mails:?}"
    );
    assert!(
        t.git.get("refs/archive/rounds/1").is_some(),
        "the landing is archived"
    );
    assert!(!t.qfile("cut-hold").exists());
}

#[test_id(tlmoub4)]
#[test]
fn revert_under_an_open_round_needs_a_policy_and_subvert_voids_it() {
    let t = world();
    assert_eq!(revert(&t, &[]), 2);
    assert!(
        t.err().contains("--round wait|subvert is required") && t.err().contains("nothing changed"),
        "{}",
        t.err()
    );
    unchanged(&t);
    assert!(t.qfile("round").exists());
    assert_eq!(revert(&t, &["--round", "subvert"]), 0, "{}", t.err());
    let abandon = t
        .landing_log()
        .lines()
        .find(|l| l.contains("ROUND-ABANDON"))
        .unwrap_or_default()
        .to_string();
    assert!(
        abandon.contains("cause=hand-landing by=concierge bead=sp-z"),
        "{abandon}"
    );
    assert!(!t.qfile("round").exists(), "the round is closed");
}

#[test_id(toe1gyv)]
#[test]
fn a_dry_run_names_the_cost_and_changes_nothing() {
    let t = world();
    assert_eq!(revert(&t, &["--dry-run"]), 0, "{}", t.err());
    assert!(
        t.out().contains("round hand-1 will be voided"),
        "{}",
        t.out()
    );
    unchanged(&t);
    assert!(t.qfile("round").exists());
}

fn harness_world() -> (T, PathBuf) {
    let mut t = world();
    t.lib.s.home_repo = "spira".into();
    release_in_force(&t);
    t.git.trees.borrow_mut().insert(REVERT.into(), T1.into());
    t.git.trees.borrow_mut().insert("r0".into(), T1.into());
    t.git.ancestor("r0", REVERT);
    let rel = t.s().releases.clone().unwrap();
    fs::create_dir_all(rel.join("r0/bin")).unwrap();
    testkit::write_exe(rel.join("r0/bin/release"), "#!/bin/sh\n");
    (t, rel)
}

#[test_id(tompgqb)]
#[test]
fn revert_of_a_harness_landing_reuses_the_release_with_its_tree() {
    let (t, rel) = harness_world();
    assert_eq!(revert(&t, &["--dry-run"]), 0, "{}", t.err());
    assert!(
        t.out().contains("reuses an existing release's binaries"),
        "{}",
        t.out()
    );
    assert_eq!(revert(&t, &["--round", "subvert"]), 0, "{}", t.err());
    let builds: Vec<String> = t
        .scripts
        .calls
        .borrow()
        .iter()
        .filter(|c| c.starts_with("build_release "))
        .cloned()
        .collect();
    assert!(builds.is_empty(), "{builds:?}");
    let argv = release_argv(&t).join("\n");
    assert!(
        argv.contains(&format!("build {REVERT}"))
            && argv.contains(&format!("--bin-dir {}", rel.join("r0/bin").display())),
        "{argv}"
    );
    assert!(
        release_argv(&t)
            .iter()
            .any(|a| a.starts_with(&format!("activate {REVERT} "))),
        "{argv}"
    );
    assert_eq!(t.landed_ref().as_deref(), Some(REVERT));
}

#[test_id(tcec4hp)]
#[test]
fn a_failed_activation_rolls_back_and_exits_deploy_fault() {
    let (t, _rel) = harness_world();
    t.scripts
        .activate_seq
        .borrow_mut()
        .push_back((1, "activation refused".into()));
    assert_eq!(revert(&t, &["--round", "subvert"]), 3, "{}", t.err());
    assert!(
        release_argv(&t)
            .iter()
            .any(|a| a.starts_with("activate r1 ")),
        "the previous release is re-activated: {:?}",
        release_argv(&t)
    );
    assert!(
        t.landing_log().contains("verify=failed"),
        "{}",
        t.landing_log()
    );
    assert_eq!(
        t.landed_ref().as_deref(),
        Some(REVERT),
        "the landing stays recorded"
    );
    assert_eq!(
        t.lc.bead_row("sp-z").map(|r| r.state).as_deref(),
        Some("REWORK"),
        "the item is still sent back"
    );
}

#[test_id(tlewnub)]
#[test]
fn revert_refusals_change_nothing() {
    let t = world();
    t.lc_row(
        "sp-s",
        "SUBMITTED",
        "cccccccccccccccccccccccccccccccccccccccc",
        100,
    );
    assert_eq!(
        t.run(&[
            "revert",
            "sp-s",
            "--by",
            "concierge",
            "--reason",
            "r",
            "--round",
            "subvert"
        ]),
        1
    );
    assert!(
        t.err().contains("sp-s is SUBMITTED, not LANDED")
            && t.err().contains("queue rework")
            && t.err().contains("nothing changed"),
        "{}",
        t.err()
    );
    unchanged(&t);

    let t = world();
    *t.git.log.borrow_mut() = vec![RangeCommit {
        sha: "hd".into(),
        parents: vec!["l0".into()],
        subject: "later".into(),
    }];
    assert_eq!(revert(&t, &["--round", "subvert"]), 1);
    assert!(
        t.err().contains("landed by fast-forward")
            && t.err().contains("--tip")
            && t.err().contains("nothing changed"),
        "{}",
        t.err()
    );
    unchanged(&t);

    let t = world();
    t.git
        .revert_conflicts
        .borrow_mut()
        .insert("l0".into(), vec!["src/a.rs".into(), "src/b.rs".into()]);
    assert_eq!(revert(&t, &["--round", "subvert"]), 1);
    assert!(
        t.err().contains("src/a.rs, src/b.rs")
            && t.err().contains("--tip")
            && t.err().contains("nothing changed"),
        "{}",
        t.err()
    );
    unchanged(&t);
    assert!(t.qfile("round").exists());

    let t = T::new(LandMode::Queue);
    assert_eq!(revert(&t, &["--round", "subvert"]), 1);
    assert!(
        t.err().contains("revert PR") && t.err().contains("nothing changed"),
        "{}",
        t.err()
    );

    let t = world();
    assert_eq!(
        t.run(&["revert", "sp-z", "--by", "dwarf", "--reason", "r", "--round", "subvert"]),
        1
    );
    assert!(t.err().contains("nothing changed"), "{}", t.err());
    unchanged(&t);
}

#[test_id(t8hxo3p)]
#[test]
fn revert_with_a_given_tip_lands_it() {
    let t = world();
    t.git.ancestor("hd", GIVEN);
    t.git.commits.borrow_mut().insert(GIVEN.into());
    *t.git.log.borrow_mut() = vec![
        RangeCommit {
            sha: GIVEN.into(),
            parents: vec!["hd".into()],
            subject: "Revert \"spira: land sp-z — the change\"".into(),
        },
        RangeCommit {
            sha: "l0".into(),
            parents: vec!["b0".into(), TIP.into()],
            subject: "spira: land sp-z — the change".into(),
        },
    ];
    assert_eq!(
        revert(&t, &["--round", "subvert", "--tip", GIVEN]),
        0,
        "{}",
        t.err()
    );
    assert!(
        !calls(&t)
            .iter()
            .any(|c| c.starts_with("revert-onto onto=hd")),
        "{:?}",
        calls(&t)
    );
    assert_eq!(t.landed_ref().as_deref(), Some(GIVEN));
    assert!(
        lc_calls(&t)
            .iter()
            .any(|c| c.contains("\"revert_sha\":\"bbbb")),
        "{:?}",
        lc_calls(&t)
    );
}

#[test_id(t8fscb4)]
#[test]
fn a_given_tip_that_is_not_a_child_of_the_head_is_refused() {
    let t = world();
    t.git.commits.borrow_mut().insert(GIVEN.into());
    assert_eq!(revert(&t, &["--round", "subvert", "--tip", GIVEN]), 1);
    assert!(
        t.err().contains("not a commit whose parent is hd") && t.err().contains("nothing changed"),
        "{}",
        t.err()
    );
    unchanged(&t);
}

#[test_id(tt5q7sy)]
#[test]
fn a_refused_reverted_event_exits_fail_names_the_command_and_keeps_the_landing() {
    let t = world();
    t.lc.event_refused.set(Some("stale version"));
    assert_eq!(revert(&t, &["--round", "subvert"]), 1);
    assert!(
        t.err().contains(
            "spira-lc event bead sp-z --expect LANDED --version 7 --actor concierge --kind"
        ),
        "{}",
        t.err()
    );
    assert_eq!(
        t.landed_ref().as_deref(),
        Some(REVERT),
        "the landing is not undone"
    );
}

#[test_id(tesg4zd)]
#[test]
fn the_batcher_may_revert() {
    let t = world();
    assert_eq!(
        t.run(&[
            "revert",
            "sp-z",
            "--by",
            "batcher",
            "--reason",
            "red on the landing ref",
            "--round",
            "subvert"
        ]),
        0,
        "{}",
        t.err()
    );
    assert_eq!(t.landed_ref().as_deref(), Some(REVERT));
}

#[test_id(t8lg5ce)]
#[test]
fn revert_of_a_harness_landing_reuses_a_release_bound_to_the_commit_with_its_tree() {
    let (t, rel) = harness_world();
    fs::remove_dir_all(rel.join("r0")).unwrap();
    fs::create_dir_all(rel.join("rb/bin")).unwrap();
    testkit::write_exe(rel.join("rb/bin/release"), "#!/bin/sh\n");
    ::release::bind::save(
        &::release::deploy::state_dir(&t.s().run),
        &::release::bind::Binding {
            release: "rb".into(),
            commit: "r0".into(),
            tree: T1.into(),
        },
    )
    .unwrap();

    assert_eq!(revert(&t, &["--round", "subvert"]), 0, "{}", t.err());

    let argv = release_argv(&t).join("\n");
    assert!(
        argv.contains(&format!("--bin-dir {}", rel.join("rb/bin").display())),
        "{argv}"
    );
}

fn building_world() -> T {
    let mut t = world();
    t.lib.s.home_repo = "spira".into();
    release_in_force(&t);
    t.git.set("HEAD", REVERT);
    t.git.trees.borrow_mut().insert(REVERT.into(), T1.into());
    t
}

#[test_id(tzdzxc5)]
#[test]
fn a_revert_whose_tree_no_release_has_is_built_in_a_worktree_at_the_revert() {
    let t = building_world();
    fs::write(t.s().run.join("release-build-secs"), "412\n").unwrap();
    assert_eq!(revert(&t, &["--dry-run"]), 0, "{}", t.err());
    assert!(
        t.out().contains(
            "will build the release from the revert before landing (last build took 412s)"
        ),
        "{}",
        t.out()
    );
    assert_eq!(revert(&t, &["--round", "subvert"]), 0, "{}", t.err());
    let builds: Vec<String> = t
        .scripts
        .calls
        .borrow()
        .iter()
        .filter(|c| c.starts_with("build_release "))
        .cloned()
        .collect();
    assert!(
        builds.len() == 1 && builds[0].contains("/worktree/") && builds[0].ends_with(" sp-z"),
        "{builds:?}"
    );
    assert!(
        release_argv(&t)
            .iter()
            .any(|a| a.starts_with(&format!("activate {REVERT} "))),
        "{:?}",
        release_argv(&t)
    );
    assert_eq!(t.landed_ref().as_deref(), Some(REVERT));
}

#[test_id(twivtqm)]
#[test]
fn a_failed_release_build_lands_nothing_and_voids_no_round() {
    let t = building_world();
    *t.scripts.build_refused.borrow_mut() =
        Some("cargo build --profile release failed (rc=101)".into());
    assert_eq!(revert(&t, &["--round", "subvert"]), 1);
    assert!(
        t.err().contains("the release build failed") && t.err().contains("nothing landed"),
        "{}",
        t.err()
    );
    assert_eq!(t.landed_ref().as_deref(), Some("hd"));
    assert_eq!(t.git.get(BRANCH).as_deref(), Some(TIP));
    assert!(t.qfile("round").exists() && !t.qfile("cut-hold").exists());
    assert!(!lc_calls(&t)
        .iter()
        .any(|c| c.starts_with("event bead sp-z")));
}

#[test_id(tr1sgbh)]
#[test]
fn wait_lands_after_the_round_ends_and_rebuilds_the_revert_on_the_head_it_moved_to() {
    let t = world();
    let seen = std::rc::Rc::new(Cell::new(0u32));
    let s = seen.clone();
    let (lc, git): (*const FLc, *const FGit) = (&t.lc, &t.git);
    *t.clock.on_sleep.borrow_mut() = Some(Box::new(move || {
        s.set(s.get() + 1);
        if s.get() == 2 {
            // SAFETY: the world outlives the verb that sleeps.
            let (lc, git) = unsafe { (&*lc, &*git) };
            lc.batch_states
                .borrow_mut()
                .insert("hand-1".into(), ("LANDED".into(), "9".into()));
            git.set("refs/heads/local/main", "hd2");
            git.ancestor("hd", "hd2");
            git.ancestor("l0", "hd2");
        }
    }));
    assert_eq!(revert(&t, &["--round", "wait"]), 0, "{}", t.err());
    let git = calls(&t);
    assert!(
        git.iter()
            .any(|c| c.starts_with("revert-onto onto=hd commit=l0")),
        "{git:?}"
    );
    assert!(
        git.iter()
            .any(|c| c.starts_with("revert-onto onto=hd2 commit=l0 parent=b0")),
        "{git:?}"
    );
    assert_eq!(t.landed_ref().as_deref(), Some(REVERT));
    assert!(!t.lc.has("abandon-batch"), "wait voids nothing");
}

#[test_id(tezqb4m)]
#[test]
fn a_reapplication_that_cannot_be_built_keeps_the_landing_and_leaves_the_row_landed() {
    let t = world();
    t.git
        .revert_conflicts
        .borrow_mut()
        .insert(REVERT.into(), vec!["x".into()]);
    assert_eq!(revert(&t, &["--round", "subvert"]), 1);
    assert!(
        t.err().contains("re-application could not be built"),
        "{}",
        t.err()
    );
    assert_eq!(t.landed_ref().as_deref(), Some(REVERT));
    assert_eq!(t.git.get(BRANCH).as_deref(), Some(TIP));
    assert_eq!(
        t.lc.bead_row("sp-z").map(|r| r.state).as_deref(),
        Some("LANDED")
    );
}

#[test_id(tjrw9q7)]
#[test]
fn revert_of_the_home_repository_whose_runtime_is_managed_apart_builds_no_release() {
    let (mut t, _rel) = harness_world();
    t.lib.s.home_ships_release = Some(false);
    t.git
        .trees
        .borrow_mut()
        .insert(REVERT.into(), "other".into());
    assert_eq!(revert(&t, &["--round", "subvert"]), 0, "{}", t.err());
    let builds = t
        .scripts
        .calls
        .borrow()
        .iter()
        .filter(|c| c.starts_with("build_release "))
        .count();
    assert_eq!(builds, 0);
    assert!(release_argv(&t).is_empty(), "{:?}", release_argv(&t));
    assert_eq!(t.landed_ref().as_deref(), Some(REVERT));
}

#[test_id(t1e6bqy)]
#[test]
fn revert_of_the_home_repository_with_the_key_unregistered_is_refused_naming_it() {
    let (mut t, _rel) = harness_world();
    t.lib.s.home_ships_release = None;
    assert_ne!(revert(&t, &["--round", "subvert"]), 0);
    assert!(
        t.err().contains("SPIRA_HOME_REPO_SHIPS_RELEASE"),
        "{}",
        t.err()
    );
    assert_ne!(t.landed_ref().as_deref(), Some(REVERT));
}
