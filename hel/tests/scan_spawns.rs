//! `scan_repo` costs no git process for a branch merged into the land ref, or unmoved since its last scan.

#[macro_use]
extern crate spira_test_id;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use hel::ports::{Base, Sent, World};
use hel::sweep::BranchScan;
use serde_json::Value;

fn git(dir: &Path, args: &[&str]) {
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_remove("GIT_TRACE2_EVENT")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
}

fn rev_parse(dir: &Path, rev: &str) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", rev])
        .env_remove("GIT_TRACE2_EVENT")
        .output()
        .unwrap();
    String::from_utf8(o.stdout).unwrap().trim().to_string()
}

#[derive(Default)]
struct Quiet {
    landed: RefCell<BTreeSet<String>>,
    terminal: RefCell<BTreeSet<String>>,
    past_builder: RefCell<BTreeSet<String>>,
    /// Beads that differ from the plain one: another record, or none.
    beads: RefCell<BTreeMap<String, Option<Value>>>,
    /// Where orphaned worktrees are judged; nowhere when unset.
    run_worktrees: RefCell<Option<PathBuf>>,
    /// Run once, when the scan reaches its first branch: after the tips are listed, before git is asked about it.
    mid_scan: RefCell<Option<Box<dyn FnOnce()>>>,
    /// Every forge read the scan made, by branch.
    forge_reads: RefCell<Vec<String>>,
    logged: RefCell<Vec<String>>,
}

impl World for Quiet {
    fn base(&self, _root: &Path) -> Option<Base> {
        Some(Base {
            landref: "main".into(),
            landrefs: vec!["main".into()],
            remote: None,
        })
    }
    fn witness(&self, _id: &str) -> Option<String> {
        if let Some(f) = self.mid_scan.take() {
            f();
        }
        None
    }
    fn bead(&self, id: &str) -> Option<Value> {
        self.beads
            .borrow()
            .get(id)
            .cloned()
            .unwrap_or_else(|| Some(serde_json::json!({"id": id, "labels": []})))
    }
    fn send(&self, _: &str, _: &str, _: &Path, _: &str, _: &str) -> Sent {
        unreachable!()
    }
    fn close_on_land(&self, _: &str, _: &str) {}
    fn destroy_worktree(&self, _: &str, _: &Path, _: &Path, _: &str) -> bool {
        unreachable!()
    }
    fn prune(&self, _: &Path) {}
    fn lc_past_builder(&self, id: &str) -> bool {
        self.past_builder.borrow().contains(id)
    }
    fn lc_landed(&self, id: &str) -> bool {
        self.landed.borrow().contains(id)
    }
    fn lc_terminal(&self, id: &str) -> bool {
        self.terminal.borrow().contains(id)
    }
    fn lc_asking(&self, _: &str) -> bool {
        false
    }
    fn content_on_base(&self, _: &str, _: &str) {}
    fn pr_merged_tip(&self, _: &Path, _: &str) -> Option<String> {
        None
    }
    fn pr_view(&self, _: &Path, br: &str) -> hel::ports::PrView {
        self.forge_reads.borrow_mut().push(br.to_string());
        hel::ports::PrView::Failed(hel::ports::PrFailure {
            code: Some(1),
            stderr: "HTTP 502".into(),
        })
    }
    fn emit(&self, _: &str) {}
    fn log(&self, msg: &str) {
        self.logged.borrow_mut().push(msg.to_string());
    }
    fn reaplog(&self) -> String {
        String::new()
    }
    fn worktrees(&self) -> PathBuf {
        self.run_worktrees
            .borrow()
            .clone()
            .unwrap_or_else(|| PathBuf::from("nonexistent-run/worktree"))
    }
}

/// A repo with `merged` branches at main's tip and two that are not; the git processes one
/// `scan_repo` of it starts.
fn spawns(dir: &Path, merged: usize) -> usize {
    let root = dir.join(format!("repo{merged}"));
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "base"]);
    for i in 0..merged {
        git(&root, &["branch", &format!("spira/sp-m{i:03}")]);
    }
    for i in 0..2 {
        git(
            &root,
            &["checkout", "-q", "-b", &format!("spira/sp-u{i}"), "main"],
        );
        git(
            &root,
            &["commit", "-q", "--allow-empty", "-m", &format!("sp-u{i}")],
        );
    }
    git(&root, &["checkout", "-q", "main"]);
    let trace = dir.join(format!("trace{merged}"));
    let guard = testkit::env(&[("GIT_TRACE2_EVENT", Some(trace.to_str().unwrap()))]);
    let scan = hel::sweep::scan_repo(
        &Quiet::default(),
        &root,
        "submitted",
        false,
        None,
        std::time::Duration::from_secs(600),
    )
    .ok()
    .unwrap();
    drop(guard);
    assert_eq!(scan.branches.len(), merged + 2);
    assert!(scan
        .branches
        .iter()
        .filter(|b| b.br.starts_with("spira/sp-m"))
        .all(|b| b.content_on_base && b.ahead == Some(0)));
    std::fs::read_to_string(trace)
        .unwrap()
        .lines()
        .filter(|l| l.contains("\"event\":\"start\""))
        .count()
}

#[test_id(txhdaon)]
#[test]
fn the_git_processes_a_scan_starts_do_not_grow_with_the_branches_merged_into_the_land_ref() {
    let t = testkit::TempDir::new("hel-scan-spawns");
    let few = spawns(t.path(), 5);
    let many = spawns(t.path(), 50);
    assert_eq!(
        few, many,
        "5 merged branches cost {few} git processes, 50 cost {many}"
    );
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().map(Result::unwrap) {
        let dest = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_tree(&e.path(), &dest);
        } else {
            std::fs::copy(e.path(), dest).unwrap();
        }
    }
}

fn scan(w: &Quiet, root: &Path) -> Vec<BranchScan> {
    hel::sweep::scan_repo(
        w,
        root,
        "submitted",
        false,
        None,
        std::time::Duration::from_secs(600),
    )
    .ok()
    .unwrap()
    .branches
}

/// Scans `root`, checks the answer against the first scan of a copy at a path never scanned, and
/// returns which of the two unmerged branches the scan's own git processes named.
fn rescan(dir: &Path, w: &Quiet, root: &Path, step: &str) -> Vec<&'static str> {
    let fresh_root = dir.join(format!("fresh-{step}"));
    copy_tree(root, &fresh_root);
    let trace = dir.join(format!("trace-{step}"));
    let guard = testkit::env(&[("GIT_TRACE2_EVENT", Some(trace.to_str().unwrap()))]);
    let got = scan(w, root);
    drop(guard);
    let guard = testkit::env(&[("GIT_TRACE2_EVENT", None)]);
    let fresh = scan(w, &fresh_root);
    drop(guard);
    assert_eq!(got, fresh, "{step}: reuse changed a scan");
    let trace = std::fs::read_to_string(trace).unwrap();
    let starts: Vec<&str> = trace
        .lines()
        .filter(|l| l.contains("\"event\":\"start\""))
        .collect();
    assert!(!starts.is_empty(), "{step}: the trace saw no git at all");
    // `base_names` names the bead, not the branch.
    ["spira/sp-u0", "spira/sp-u1"]
        .into_iter()
        .filter(|b| {
            starts
                .iter()
                .any(|l| l.contains(b) || l.contains(&format!("--grep={}\"", &b[6..])))
        })
        .collect()
}

#[test_id(tltbt7w)]
#[test]
fn a_rescan_starts_git_only_for_the_branches_whose_tip_bead_state_or_land_ref_moved() {
    let t = testkit::TempDir::new("hel-scan-memo");
    let root = t.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "base"]);
    git(&root, &["branch", "spira/sp-m"]);
    for i in 0..2 {
        git(
            &root,
            &["checkout", "-q", "-b", &format!("spira/sp-u{i}"), "main"],
        );
        git(
            &root,
            &["commit", "-q", "--allow-empty", "-m", &format!("sp-u{i}")],
        );
    }
    git(&root, &["checkout", "-q", "main"]);
    let w = Quiet::default();
    let both = ["spira/sp-u0", "spira/sp-u1"];

    assert_eq!(rescan(t.path(), &w, &root, "first"), both);
    assert_eq!(rescan(t.path(), &w, &root, "unmoved"), [""; 0]);

    git(&root, &["checkout", "-q", "spira/sp-u0"]);
    git(
        &root,
        &["commit", "-q", "--allow-empty", "-m", "sp-u0: more"],
    );
    git(&root, &["checkout", "-q", "main"]);
    assert_eq!(rescan(t.path(), &w, &root, "tip"), ["spira/sp-u0"]);

    w.landed.borrow_mut().insert("sp-u1".into());
    assert_eq!(rescan(t.path(), &w, &root, "landed"), ["spira/sp-u1"]);

    git(
        &root,
        &["commit", "-q", "--allow-empty", "-m", "main moves"],
    );
    assert_eq!(rescan(t.path(), &w, &root, "land-ref"), both);
}

#[test_id(t437hlh)]
#[test]
fn a_git_read_that_failed_is_asked_again_by_the_next_scan() {
    let t = testkit::TempDir::new("hel-scan-failed-read");
    let root = t.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "base"]);
    git(&root, &["checkout", "-q", "-b", "spira/sp-u0"]);
    std::fs::write(root.join("f"), "work\n").unwrap();
    git(&root, &["add", "f"]);
    git(&root, &["commit", "-q", "-m", "sp-u0"]);
    git(&root, &["checkout", "-q", "main"]);
    let tree = rev_parse(&root, "spira/sp-u0^{tree}");
    let object = root.join(".git/objects").join(&tree[..2]).join(&tree[2..]);
    let hidden = t.path().join("hidden-tree");
    let w = Quiet::default();

    let _guard = testkit::env(&[("GIT_TRACE2_EVENT", None)]);
    std::fs::rename(&object, &hidden).unwrap();
    assert!(
        !scan(&w, &root)[0].merges_clean,
        "merge-tree cannot read the branch's tree"
    );
    std::fs::rename(&hidden, &object).unwrap();
    assert!(
        scan(&w, &root)[0].merges_clean,
        "the failed merge-tree was held as a conflict"
    );
}

fn commit_file(root: &Path, file: &str, msg: &str) {
    std::fs::write(root.join(file), "work\n").unwrap();
    git(root, &["add", file]);
    git(root, &["commit", "-q", "-m", msg]);
}

/// `main` and `spira/sp-u0`, `spira/sp-u1`, each one commit of its own file whose subject is `subject(i)`.
fn two_branches(dir: &Path, subject: impl Fn(usize) -> String) -> PathBuf {
    let root = dir.join("repo");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "base"]);
    for i in 0..2 {
        git(
            &root,
            &["checkout", "-q", "-b", &format!("spira/sp-u{i}"), "main"],
        );
        commit_file(&root, &format!("f{i}"), &subject(i));
    }
    git(&root, &["checkout", "-q", "main"]);
    root
}

#[test_id(ty5z6nx)]
#[test]
fn every_git_fact_of_an_unmoved_branch_is_reused_as_it_was_read() {
    let t = testkit::TempDir::new("hel-scan-memo-facts");
    let root = two_branches(t.path(), |_| "tweak".into());
    // sp-u1's change reaches main by another route, under its name; sp-u0's never does.
    commit_file(&root, "f1", "sp-u1: by another route");
    let w = Quiet::default();
    w.landed.borrow_mut().insert("sp-u0".into());

    assert_eq!(
        rescan(t.path(), &w, &root, "first"),
        ["spira/sp-u0", "spira/sp-u1"]
    );
    assert_eq!(rescan(t.path(), &w, &root, "unmoved"), [""; 0]);

    let _guard = testkit::env(&[("GIT_TRACE2_EVENT", None)]);
    let got = scan(&w, &root);
    assert!(
        got[0].cherry_unapplied && !got[0].landed_by_subject,
        "the LANDED path was reached: {:?}",
        got[0]
    );
    assert!(
        !got[1].has_own_commit && !got[1].only_stacked_base && got[1].base_names,
        "the evidence path was walked to its end: {:?}",
        got[1]
    );
}

#[test_id(t5fmsjk)]
#[test]
fn each_bead_fact_in_the_key_rereads_only_the_branch_whose_fact_changed() {
    let t = testkit::TempDir::new("hel-scan-memo-bead");
    let root = two_branches(t.path(), |i| format!("sp-u{i}"));
    let w = Quiet::default();
    rescan(t.path(), &w, &root, "first");
    let bead = |v: Option<Value>| {
        w.beads.borrow_mut().insert("sp-u1".into(), v);
    };
    let changes: [(&str, &dyn Fn()); 7] = [
        ("terminal", &|| {
            w.terminal.borrow_mut().insert("sp-u1".into());
        }),
        ("past-builder", &|| {
            w.past_builder.borrow_mut().insert("sp-u1".into());
        }),
        ("submitted", &|| {
            bead(Some(
                serde_json::json!({"id": "sp-u1", "labels": ["submitted"]}),
            ))
        }),
        ("superseded", &|| {
            bead(Some(
                serde_json::json!({"id": "sp-u1", "labels": ["submitted"], "dependencies": [{"type": "supersedes"}]}),
            ))
        }),
        // Asks no new fact, so only the key can make this one read again.
        ("unsuperseded", &|| {
            bead(Some(
                serde_json::json!({"id": "sp-u1", "labels": ["submitted"]}),
            ))
        }),
        ("plain", &|| {
            bead(Some(serde_json::json!({"id": "sp-u1", "labels": []})))
        }),
        ("no-bead", &|| bead(None)),
    ];
    for (step, change) in changes {
        change();
        assert_eq!(rescan(t.path(), &w, &root, step), ["spira/sp-u1"], "{step}");
    }
}

#[test_id(ticccb5)]
#[test]
fn a_branch_that_left_the_tips_is_forgotten() {
    let t = testkit::TempDir::new("hel-scan-memo-prune");
    let root = two_branches(t.path(), |i| format!("sp-u{i}"));
    let w = Quiet::default();
    rescan(t.path(), &w, &root, "first");
    let tip = rev_parse(&root, "spira/sp-u0");

    git(&root, &["branch", "-q", "-D", "spira/sp-u0"]);
    {
        let _guard = testkit::env(&[("GIT_TRACE2_EVENT", None)]);
        assert_eq!(scan(&w, &root).len(), 1);
    }
    git(&root, &["branch", "spira/sp-u0", &tip]);
    assert_eq!(rescan(t.path(), &w, &root, "recreated"), ["spira/sp-u0"]);
}

#[test_id(tn00d8k)]
#[test]
fn answers_read_after_a_branch_moved_mid_scan_are_not_held_for_the_tip_it_left() {
    let t = testkit::TempDir::new("hel-scan-memo-moved");
    let root = two_branches(t.path(), |i| format!("sp-u{i}"));
    let listed = rev_parse(&root, "spira/sp-u0");
    let w = Quiet::default();
    let moved = root.clone();
    *w.mid_scan.borrow_mut() = Some(Box::new(move || {
        git(&moved, &["update-ref", "refs/heads/spira/sp-u0", "main"])
    }));
    {
        let _guard = testkit::env(&[("GIT_TRACE2_EVENT", None)]);
        scan(&w, &root);
    }
    git(&root, &["update-ref", "refs/heads/spira/sp-u0", &listed]);
    assert_eq!(rescan(t.path(), &w, &root, "back"), ["spira/sp-u0"]);
}

/// `refs_digest` moves once more as a recent write settles in real time: what git just wrote is
/// made settled, so the count does not depend on how long the steps took.
fn settle(path: &Path) {
    if path.is_dir() {
        for e in std::fs::read_dir(path).unwrap() {
            settle(&e.unwrap().path());
        }
    }
    if let Ok(f) = std::fs::File::open(path) {
        f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000))
            .unwrap();
    }
}

/// A held scan of `root` and the number of git processes it started.
fn held_scan(dir: &Path, w: &Quiet, root: &Path, step: &str) -> (Vec<BranchScan>, usize) {
    for p in ["refs", "HEAD", "packed-refs"] {
        settle(&root.join(".git").join(p));
    }
    let trace = dir.join(format!("held-{step}"));
    let guard = testkit::env(&[("GIT_TRACE2_EVENT", Some(trace.to_str().unwrap()))]);
    let scan = hel::sweep::scan_repo_held(
        w,
        root,
        "submitted",
        false,
        None,
        std::time::Duration::from_secs(600),
    )
    .ok()
    .unwrap();
    drop(guard);
    assert!(scan.complete, "{step}");
    let trace = std::fs::read_to_string(trace).unwrap_or_default();
    (
        scan.branches,
        trace
            .lines()
            .filter(|l| l.contains("\"event\":\"start\""))
            .count(),
    )
}

#[test_id(ttomfev)]
#[test]
fn an_unmoved_rescan_starts_no_git_and_a_new_worktree_registration_is_read() {
    let t = testkit::TempDir::new("hel-scan-held");
    let root = two_branches(t.path(), |i| format!("sp-u{i}"));
    git(&root, &["branch", "spira/sp-m", "main"]);
    let w = Quiet::default();

    let (first, started) = held_scan(t.path(), &w, &root, "first");
    assert!(started > 0, "the trace sees git");
    let (again, started) = held_scan(t.path(), &w, &root, "unmoved");
    assert_eq!(started, 0, "an unmoved rescan");
    assert_eq!(again, first);

    let tree = t.path().join("wt");
    git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            tree.to_str().unwrap(),
            "spira/sp-u0",
        ],
    );
    let (moved, started) = held_scan(t.path(), &w, &root, "registered");
    assert!(started > 0, "a new registration is read");
    assert!(
        moved
            .iter()
            .any(|b| b.br == "spira/sp-u0" && b.worktree.is_some()),
        "{moved:?}"
    );
    assert_eq!(held_scan(t.path(), &w, &root, "after").1, 0);
}

#[test_id(tgnuhoh)]
#[test]
fn a_git_read_with_no_answer_is_not_held_and_never_makes_an_orphan() {
    let t = testkit::TempDir::new("hel-scan-held-unanswered");
    let root = two_branches(t.path(), |i| format!("sp-u{i}"));
    let trees = t.path().join("run");
    let gone = trees.join("sp-gone");
    git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "spira/sp-gone",
            gone.to_str().unwrap(),
        ],
    );
    git(&root, &["update-ref", "-d", "refs/heads/spira/sp-gone"]);
    let w = Quiet::default();
    *w.run_worktrees.borrow_mut() = Some(trees);

    // A git that gives no answer to the one verb the marker file names, for this repository only.
    let real = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|d| d.join("git"))
        .find(|g| g.is_file())
        .unwrap();
    let bin = t.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let marker = t.path().join("fails");
    testkit::write_exe(bin.join("git"), &format!("#!/bin/sh\ncase \"$*\" in *\"{}\"*) [ -e {m} ] && case \"$*\" in *\"$(cat {m})\"*) exit 128;; esac;; esac\nexec {} \"$@\"\n", root.display(), real.display(), m = marker.display()));
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let _guard = testkit::env(&[("PATH", Some(&path)), ("GIT_TRACE2_EVENT", None)]);
    let held = || {
        hel::sweep::scan_repo_held(
            &w,
            &root,
            "submitted",
            false,
            None,
            std::time::Duration::from_secs(600),
        )
        .ok()
        .unwrap()
    };

    for verb in ["worktree list", "show-ref"] {
        std::fs::write(&marker, verb).unwrap();
        let unanswered = held();
        assert!(!unanswered.complete, "{verb}");
        assert!(
            unanswered.orphans.is_empty(),
            "{verb}: {:?}",
            unanswered.orphans
        );
        std::fs::remove_file(&marker).unwrap();
    }
    let answered = held();
    assert!(
        answered.complete,
        "nothing moved, and the failed reads were asked again"
    );
    assert_eq!(
        answered
            .orphans
            .iter()
            .map(|o| o.id.as_str())
            .collect::<Vec<_>>(),
        ["sp-gone"]
    );
}

#[test_id(tr509o4)]
#[test]
fn a_failed_forge_read_is_kept_with_gh_exit_and_stderr_and_not_asked_again_for_the_same_tip() {
    let _env = testkit::env_read();
    let t = testkit::TempDir::new("hel-scan-h1-failed");
    let root = t.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "base"]);
    git(&root, &["checkout", "-q", "-b", "spira/sp-h1"]);
    std::fs::write(root.join("work"), "one").unwrap();
    git(&root, &["add", "work"]);
    git(&root, &["commit", "-q", "-m", "work"]);
    git(&root, &["checkout", "-q", "main"]);
    let w = Quiet::default();
    w.beads.borrow_mut().insert(
        "sp-h1".into(),
        Some(serde_json::json!({"id": "sp-h1", "labels": ["submitted"]})),
    );
    let scan = || {
        hel::sweep::scan_repo_held(
            &w,
            &root,
            "submitted",
            false,
            None,
            std::time::Duration::from_secs(600),
        )
        .ok()
        .unwrap()
    };

    let first = scan();
    let failure = first.branches[0]
        .pr_failure
        .clone()
        .expect("the failed read is on the branch's record");
    assert_eq!(
        (failure.code, failure.stderr.as_str()),
        (Some(1), "HTTP 502")
    );
    assert!(
        w.logged
            .borrow()
            .iter()
            .any(|l| l.contains("spira/sp-h1") && l.contains("exit 1") && l.contains("HTTP 502")),
        "{:?}",
        w.logged
    );
    assert!(
        first.complete,
        "one branch's failed read does not stop the snapshot being held"
    );
    git(&root, &["branch", "unrelated"]);
    let again = scan();
    assert_eq!(
        again.branches[0].pr_failure,
        Some(failure),
        "the failure is still on the record"
    );
    assert_eq!(
        *w.forge_reads.borrow(),
        ["spira/sp-h1"],
        "a rescan with the same tip spawned no gh"
    );
}

#[test_id(t9dbv5r)]
#[test]
fn a_held_base_is_resolved_again_when_the_declaration_the_config_or_a_ref_changes() {
    let _env = testkit::env_read();
    let t = testkit::TempDir::new("hel-held-base");
    let root = t.path().join("r");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "x"]);
    git(&root, &["branch", "other"]);
    git(&root, &["update-ref", "refs/remotes/up/main", "HEAD"]);
    let world = |declared: &str| {
        let map = format!("r|{}|push|{declared}||\n", root.display());
        let registry =
            spira_config::repos::Registry::new(Some(&map), &Default::default(), t.path());
        hel::real::Real::minimal(t.path().to_path_buf(), t.path().to_path_buf(), None)
            .with_registry(registry)
    };
    let base = |declared: &str| {
        let b = world(declared).base(&root).expect("a base");
        (b.landrefs, b.remote)
    };
    let held = |declared: &str| {
        settle(&root.join(".git"));
        base(declared)
    };
    let refs = |r: &[&str]| r.iter().map(|s| s.to_string()).collect::<Vec<_>>();

    assert_eq!(held("up/main"), (refs(&["up/main", "main"]), None));
    assert_eq!(
        base("other"),
        (refs(&["other"]), None),
        "another declared base"
    );

    assert_eq!(held("up/main"), (refs(&["up/main", "main"]), None));
    git(&root, &["remote", "add", "up", "nowhere"]);
    assert_eq!(
        base("up/main"),
        (refs(&["up/main", "main"]), Some("up".into())),
        "a remote configured"
    );

    assert_eq!(held("up/main").0, refs(&["up/main", "main"]));
    git(&root, &["checkout", "-q", "other"]);
    git(&root, &["branch", "-q", "-D", "main"]);
    assert_eq!(
        base("up/main").0,
        refs(&["up/main"]),
        "the local land branch gone"
    );

    git(&root, &["remote", "add", "origin", "nowhere"]);
    git(&root, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    git(&root, &["update-ref", "refs/remotes/origin/dev", "HEAD"]);
    git(
        &root,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    assert_eq!(held("").0[0], "origin/main");
    git(
        &root,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/dev",
        ],
    );
    assert_eq!(base("").0[0], "origin/dev", "the remote's default moved");
}
