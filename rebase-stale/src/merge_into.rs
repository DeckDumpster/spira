//! Resolves a member's mechanical conflict into a round by merging, not rebasing: the member's
//! branch gains one merge commit on its certified tip, so the tip the member was certified at
//! stays an ancestor of the one the round merges.

use std::path::Path;

use crate::git::{fresh_scratch, Git};
use crate::holder::{classify_with, Holder};
use crate::resolve::{resolve_stop, ConflictFile, Rules};
use crate::seam::BeadStatus;

pub struct Job<'a> {
    pub id: &'a str,
    pub certified_tip: &'a str,
    pub onto: &'a str,
    pub onto_label: &'a str,
    pub batch: &'a str,
    /// A scratch worktree path that is not named after a bead and not on `spira/<id>`.
    pub scratch: &'a Path,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileProof {
    pub path: String,
    pub against_onto: String,
    pub against_certified: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    pub tip: String,
    pub files: Vec<FileProof>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Resolved(Resolved),
    Unresolved(Vec<ConflictFile>),
}

const DIFF_LINES: usize = 400;

pub use lifecycle::mending::dropped_lines;

struct Stages {
    path: String,
    base: String,
    ours: String,
    theirs: String,
}

fn unresolved(path: &str, reason: impl Into<String>) -> Outcome {
    Outcome::Unresolved(vec![ConflictFile {
        path: path.into(),
        reason: reason.into(),
        quoted: String::new(),
    }])
}

fn clip(text: String) -> String {
    let n = text.lines().count();
    if n <= DIFF_LINES {
        return text;
    }
    let head: Vec<&str> = text.lines().take(DIFF_LINES).collect();
    format!("{}\n[{} more lines]", head.join("\n"), n - DIFF_LINES)
}

fn proof_of(sg: &Git, onto: &str, certified: &str, tip: &str, path: &str) -> FileProof {
    let diff = |from: &str| {
        let r = sg.run(["diff", &format!("{from}:{path}"), &format!("{tip}:{path}")]);
        clip(if r.ok {
            r.stdout
        } else {
            format!("(no diff: {})", r.stderr.trim())
        })
    };
    FileProof {
        path: path.into(),
        against_onto: diff(onto),
        against_certified: diff(certified),
    }
}

fn proof(sg: &Git, job: &Job, tip: &str, path: &str) -> FileProof {
    proof_of(sg, job.onto, job.certified_tip, tip, path)
}

/// The proof notes of a merge `tip` a mender made on `member`: per file both sides changed, what the
/// resolution changed against the other side and against the member's tip.
pub fn resolution_notes(
    repo: &Git,
    id: &str,
    member: &str,
    tip: &str,
    onto_label: &str,
) -> Vec<String> {
    let Some(onto) = repo.rev(&format!("{tip}^2")) else {
        return vec![];
    };
    let Some(fork) = repo.out(["merge-base", member, &onto]) else {
        return vec![];
    };
    let changed = |to: &str| -> Vec<String> {
        repo.run(["diff", "--name-only", &fork, to])
            .stdout
            .lines()
            .map(String::from)
            .collect()
    };
    let theirs = changed(&onto);
    changed(member)
        .into_iter()
        .filter(|p| theirs.contains(p))
        .map(|p| proof_note(id, onto_label, &proof_of(repo, &onto, member, tip, &p)))
        .collect()
}

/// Merges `job.onto` into `job.certified_tip` in a scratch worktree. On Resolved the merge
/// commit exists and no branch has moved.
pub fn resolve_into(repo: &Git, job: &Job, rules: &Rules) -> Outcome {
    let sg = match fresh_scratch(repo, job.scratch, job.certified_tip) {
        Ok(g) => g,
        Err(e) => return unresolved("", e),
    };
    let out = merge_in(&sg, job, rules);
    if sg.mid_merge() {
        let _ = sg.run(["merge", "--abort"]);
    }
    let _ = repo.run([
        "worktree".as_ref(),
        "remove".as_ref(),
        "--force".as_ref(),
        job.scratch.as_os_str(),
    ]);
    out
}

fn merge_in(sg: &Git, job: &Job, rules: &Rules) -> Outcome {
    let _ = sg.run(["merge", "--no-ff", "--no-commit", job.onto]);
    if !sg.mid_merge() {
        return unresolved("", "git merge did not start");
    }
    let stages: Vec<Stages> = sg
        .unmerged_paths()
        .into_iter()
        .map(|path| Stages {
            base: sg.stage(1, &path).unwrap_or_default(),
            ours: sg.stage(2, &path).unwrap_or_default(),
            theirs: sg.stage(3, &path).unwrap_or_default(),
            path,
        })
        .collect();
    if let Err(files) = resolve_stop(sg, rules) {
        return Outcome::Unresolved(files);
    }
    for s in stages.iter().filter(|s| !rules.is_derived(&s.path)) {
        let result = std::fs::read_to_string(sg.dir.join(&s.path)).unwrap_or_default();
        for (side, text) in [("the member", &s.ours), (job.onto_label, &s.theirs)] {
            if let Some(line) = dropped_lines(&s.base, text, &result).first() {
                return unresolved(
                    &s.path,
                    format!("the resolution drops a line {side} added: {line}"),
                );
            }
        }
    }
    let paths: Vec<String> = stages.iter().map(|s| s.path.clone()).collect();
    let message = format!(
        "{}\n\n{}\n",
        resolution_subject(job.id, job.onto_label, job.batch),
        paths
            .iter()
            .map(|p| format!("- {p}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    if !sg
        .run_stdin(["commit", "-q", "--no-verify", "-F", "-"], &message)
        .ok
    {
        return unresolved("", "the resolution commit was refused");
    }
    let Some(tip) = sg.rev("HEAD") else {
        return unresolved("", "the resolution commit has no HEAD");
    };
    let files = paths.iter().map(|p| proof(sg, job, &tip, p)).collect();
    Outcome::Resolved(Resolved { tip, files })
}

pub fn resolution_subject(id: &str, onto_label: &str, batch: &str) -> String {
    format!("spira: {id}: resolve conflict with {onto_label} for round {batch}")
}

/// Whether `subject` is a resolution made for round `batch` (any round when `batch` is empty).
pub fn is_resolution_subject(subject: &str, id: &str, batch: &str) -> bool {
    let Some(rest) = subject.strip_prefix(&format!("spira: {id}: resolve conflict with ")) else {
        return false;
    };
    match rest.rsplit_once(" for round ") {
        Some((_, b)) => batch.is_empty() || b == batch,
        None => false,
    }
}

/// [`is_resolution_subject`] for whichever item and round made it.
pub fn is_resolution_subject_of_any(subject: &str) -> bool {
    subject.strip_prefix("spira: ").is_some_and(|rest| {
        rest.split_once(": ")
            .is_some_and(|(id, _)| is_resolution_subject(subject, id, ""))
    })
}

/// Where a resolution put back off its member's branch is kept.
pub const RESOLVED_PREFIX: &str = "refs/spira/resolved/";

pub fn proof_note(id: &str, onto_label: &str, f: &FileProof) -> String {
    format!(
        "resolved-conflict {id} {path}\n\nagainst {onto_label}:\n{o}\n\nagainst the certified tip:\n{c}",
        path = f.path,
        o = f.against_onto,
        c = f.against_certified,
    )
}

pub fn unresolved_note(id: &str, onto_label: &str, files: &[ConflictFile]) -> String {
    let body: String = files
        .iter()
        .map(|f| format!("\n--- {} --- ({})\n{}", f.path, f.reason, f.quoted))
        .collect();
    format!("rebase-conflict: {id} does not merge mechanically onto {onto_label}.\n{body}")
}

pub fn unresolved_paths(files: &[ConflictFile]) -> String {
    let named: Vec<&str> = files
        .iter()
        .map(|f| f.path.as_str())
        .filter(|p| !p.is_empty())
        .collect();
    if named.is_empty() {
        "unknown".into()
    } else {
        named.join(" ")
    }
}

/// The ref that keeps the tip a member's worktree was reset past.
pub const SUPERSEDED_PREFIX: &str = "refs/spira/superseded/";

/// Moves `refs/heads/spira/<id>` from `from` to `to` by compare-and-swap, once nobody holds the
/// branch. A leftover worktree on it is brought along; a live, dirty or foreign holder refuses.
pub fn move_branch(
    repo: &Git,
    run: &Path,
    id: &str,
    from: &str,
    to: &str,
    status: &dyn Fn(&str) -> BeadStatus,
) -> Result<(), String> {
    move_branch_past(repo, run, id, from, to, "", status)
}

/// [`move_branch`] for a branch whose member recorded `old_tip` (possibly abbreviated): a worktree
/// that holds only that tip is brought to `to`, the tip kept at `refs/spira/superseded/<id>`.
pub fn move_branch_past(
    repo: &Git,
    run: &Path,
    id: &str,
    from: &str,
    to: &str,
    old_tip: &str,
    status: &dyn Fn(&str) -> BeadStatus,
) -> Result<(), String> {
    let branch = format!("spira/{id}");
    let holder = classify_with(repo, &branch, id, run, status);
    let mut superseded = None;
    match &holder {
        Holder::None | Holder::Leftover { .. } => {}
        Holder::Dirty { path, .. } if !old_tip.is_empty() => {
            match supersedable(repo, path, id, old_tip, to) {
                Ok(full) => superseded = Some((path.clone(), full)),
                Err(why) => {
                    return Err(format!(
                        "held: {branch} is {holder:?}; not reset to {to}: {why}"
                    ))
                }
            }
        }
        other => return Err(format!("held: {branch} is {other:?}")),
    }
    if !repo.ok(["update-ref", &format!("refs/heads/{branch}"), to, from]) {
        return Err(format!(
            "{branch} moved from {from} while it was being resolved"
        ));
    }
    if let Some((_, full)) = &superseded {
        if !repo.ok(["update-ref", &format!("{SUPERSEDED_PREFIX}{id}"), full]) {
            return Err(format!(
                "held: {branch} is {holder:?}; not reset to {to}: the old tip {full} could not be kept at {SUPERSEDED_PREFIX}{id}"
            ));
        }
    }
    match (holder, superseded) {
        (_, Some((path, _))) => {
            let wt = Git::new(path, &repo.name, &repo.email);
            let reset = wt.run(["reset", "-q", "--hard", to]);
            if !reset.ok {
                return Err(format!(
                    "{branch} moved, but its worktree could not be reset to {to}: {}",
                    reset.stderr.trim()
                ));
            }
        }
        (Holder::Leftover { path }, None) => {
            let _ = Git::new(path, &repo.name, &repo.email).run(["reset", "-q", "--hard", "HEAD"]);
        }
        _ => {}
    }
    Ok(())
}

/// The full sha of `old_tip` when the worktree at `path` holds that commit and nothing else, and
/// resetting it to `to` overwrites no ignored file; otherwise the condition that failed.
fn supersedable(
    repo: &Git,
    path: &Path,
    id: &str,
    old_tip: &str,
    to: &str,
) -> Result<String, String> {
    let wt = Git::new(path, &repo.name, &repo.email);
    if wt.mid_rebase() || wt.mid_merge() {
        return Err("a rebase or merge is in progress there".into());
    }
    let hex = (4..=40).contains(&old_tip.len()) && old_tip.bytes().all(|b| b.is_ascii_hexdigit());
    let full = hex
        .then(|| repo.rev(old_tip))
        .flatten()
        .filter(|f| f.len() == 40)
        .ok_or_else(|| format!("the recorded old tip {old_tip:?} is not one commit"))?;
    match wt.out(["symbolic-ref", "-q", "HEAD"]) {
        Some(head) if head == format!("refs/heads/spira/{id}") => {}
        Some(head) => return Err(format!("its HEAD is {head}, not spira/{id}")),
        None if wt.rev("HEAD").as_deref() == Some(full.as_str()) => {}
        None => return Err(format!("its HEAD is detached somewhere other than {full}")),
    }
    let status = wt
        .out(["status", "--porcelain", "-z", "--ignored"])
        .ok_or("its status cannot be read")?;
    let entries: Vec<&str> = status.split('\0').collect();
    if entries.iter().any(|e| e.starts_with("??")) {
        return Err("it has untracked files".into());
    }
    if !wt.ok(["diff", "--quiet"]) {
        return Err("its files differ from its index".into());
    }
    let index_tree = wt.out(["write-tree"]).ok_or("its index cannot be read")?;
    if repo
        .out(["rev-parse", &format!("{full}^{{tree}}")])
        .as_deref()
        != Some(index_tree.trim())
    {
        return Err(format!("its index is not the tree of {full}"));
    }
    for ignored in entries.iter().filter_map(|e| e.strip_prefix("!! ")) {
        let tracked = repo.out(["ls-tree", "-r", "--name-only", to, "--", ignored]);
        if tracked.is_none_or(|t| !t.trim().is_empty()) {
            return Err(format!("the ignored {ignored} is tracked at {to}"));
        }
    }
    Ok(full)
}

/// Deletes `refs/spira/superseded/<id>` of every item whose lifecycle row is terminal; the ids it
/// deleted. An item whose row cannot be read keeps its ref.
pub fn prune_superseded(repo: &Git, status: &dyn Fn(&str) -> BeadStatus) -> Vec<String> {
    let listed = repo
        .out(["for-each-ref", "--format=%(refname)", SUPERSEDED_PREFIX])
        .unwrap_or_default();
    let mut gone = vec![];
    for name in listed.lines() {
        let Some(id) = name.strip_prefix(SUPERSEDED_PREFIX) else {
            continue;
        };
        let terminal =
            matches!(status(id), BeadStatus::Known(s) if spira_store::lc_state::is_terminal(&s));
        if terminal && repo.ok(["update-ref", "-d", name]) {
            gone.push(id.to_string());
        }
    }
    gone
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn repo_with(
        tmp: &testkit::TempDir,
        base: &str,
        member: &str,
        onto: &str,
        file: &str,
    ) -> (Git, String, String) {
        let dir = tmp.path().to_path_buf();
        let g = Git::new(&dir, "t", "t@example.invalid");
        let commit = |text: &str, msg: &str| {
            std::fs::write(dir.join(file), text).unwrap();
            assert!(g.run(["add", file]).ok);
            assert!(g.run(["commit", "-q", "-m", msg]).ok);
        };
        assert!(g.run(["init", "-q", "-b", "main"]).ok);
        commit(base, "base");
        assert!(g.run(["checkout", "-q", "-b", "member"]).ok);
        commit(member, "member");
        let certified = g.rev("HEAD").unwrap();
        assert!(g.run(["checkout", "-q", "main"]).ok);
        commit(onto, "onto");
        let onto = g.rev("HEAD").unwrap();
        (g, certified, onto)
    }

    fn job<'a>(
        tmp: &'a testkit::TempDir,
        certified: &'a str,
        onto: &'a str,
        scratch: &'a Path,
    ) -> Job<'a> {
        let _ = tmp;
        Job {
            id: "sp-x",
            certified_tip: certified,
            onto,
            onto_label: "the landing ref",
            batch: "b-1",
            scratch,
        }
    }

    const LIST: &str = "fn a() {\n}\n\nconst ALL: &[&str] = &[\n    \"one\",\n    \"two\",\n];\n";

    #[test_id(tl2c9d3)]
    #[test]
    fn dropped_lines_names_a_line_a_side_added_that_the_result_lacks() {
        let base = "a\nb\n";
        let side = "a\nnew\nb\n";
        assert_eq!(dropped_lines(base, side, "a\nb\n"), ["new"]);
        assert!(dropped_lines(base, side, "a\nnew\nb\nother\n").is_empty());
        assert!(
            dropped_lines(base, "a\n\nb\n", "a\nb\n").is_empty(),
            "a blank line is no content"
        );
    }

    #[test_id(tq8d1ke)]
    #[test]
    fn two_insertions_into_one_list_resolve_into_a_merge_commit_on_the_certified_tip() {
        let tmp = testkit::TempDir::new("merge-into-list");
        let member = LIST.replace("    \"two\",\n", "    \"two\",\n    \"mine\",\n");
        let onto = LIST.replace("    \"two\",\n", "    \"two\",\n    \"theirs\",\n");
        let (g, certified, onto) = repo_with(&tmp, LIST, &member, &onto, "list.rs");
        let scratch = tmp.path().join("scratch");
        let out = resolve_into(
            &g,
            &job(&tmp, &certified, &onto, &scratch),
            &Rules::standard(None),
        );
        let Outcome::Resolved(r) = out else {
            panic!("expected a resolution, got {out:?}")
        };
        assert!(g.is_ancestor(&certified, &r.tip) && g.is_ancestor(&onto, &r.tip));
        assert_eq!(
            g.out(["rev-parse", &format!("{}^1", r.tip)]).unwrap(),
            certified
        );
        let subject = g.out(["log", "-1", "--format=%s", &r.tip]).unwrap();
        assert_eq!(
            subject,
            "spira: sp-x: resolve conflict with the landing ref for round b-1"
        );
        let text = g.out(["show", &format!("{}:list.rs", r.tip)]).unwrap();
        assert!(
            text.contains("\"mine\"") && text.contains("\"theirs\""),
            "{text}"
        );
        assert_eq!(r.files.len(), 1);
        assert!(
            r.files[0].against_onto.contains("+    \"mine\","),
            "{}",
            r.files[0].against_onto
        );
        assert!(
            r.files[0].against_certified.contains("+    \"theirs\","),
            "{}",
            r.files[0].against_certified
        );
        assert!(
            !g.mid_merge() && !scratch.exists(),
            "the scratch tree is gone"
        );
        assert_eq!(g.rev("member").unwrap(), certified, "no branch moved");
    }

    #[test_id(tx5m0pa)]
    #[test]
    fn both_sides_changing_one_line_of_a_body_is_unresolved_with_its_hunk_quoted() {
        let tmp = testkit::TempDir::new("merge-into-body");
        let base = "fn a() {\n    one();\n}\n";
        let (g, certified, onto) = repo_with(
            &tmp,
            base,
            "fn a() {\n    mine();\n}\n",
            "fn a() {\n    theirs();\n}\n",
            "body.rs",
        );
        let scratch = tmp.path().join("scratch");
        let out = resolve_into(
            &g,
            &job(&tmp, &certified, &onto, &scratch),
            &Rules::standard(None),
        );
        let Outcome::Unresolved(files) = out else {
            panic!("expected unresolved")
        };
        assert_eq!(files[0].path, "body.rs");
        assert!(
            files[0].quoted.contains("mine();") && files[0].quoted.contains("theirs();"),
            "{}",
            files[0].quoted
        );
        assert!(!g.mid_merge() && !scratch.exists());
    }

    #[test_id(tg4w7ns)]
    #[test]
    fn the_branch_moves_by_compare_and_swap_and_a_stale_from_refuses() {
        let tmp = testkit::TempDir::new("merge-into-move");
        let (g, certified, onto) = repo_with(&tmp, "a\n", "a\nm\n", "a\no\n", "f.txt");
        assert!(g.run(["branch", "spira/sp-x", &certified]).ok);
        let run = tmp.path().join("run");
        std::fs::create_dir_all(&run).unwrap();
        let known = |_: &str| BeadStatus::Known("CERTIFIED".into());
        assert!(
            move_branch(&g, &run, "sp-x", &onto, &certified, &known).is_err(),
            "a stale from refuses"
        );
        move_branch(&g, &run, "sp-x", &certified, &onto, &known).unwrap();
        assert_eq!(g.rev("spira/sp-x").unwrap(), onto);
    }

    #[test_id(t7j3rfa)]
    #[test]
    fn a_branch_held_by_a_working_bead_is_not_moved() {
        let tmp = testkit::TempDir::new("merge-into-held");
        let (g, certified, onto) = repo_with(&tmp, "a\n", "a\nm\n", "a\no\n", "f.txt");
        let run = tmp.path().join("run");
        let wt = run.join("worktree").join("sp-x");
        std::fs::create_dir_all(&run).unwrap();
        assert!(
            g.run([
                "worktree".as_ref(),
                "add".as_ref(),
                "-q".as_ref(),
                "-b".as_ref(),
                "spira/sp-x".as_ref(),
                wt.as_os_str(),
                certified.as_ref()
            ])
            .ok
        );
        let working = |_: &str| BeadStatus::Known("WORKING".into());
        let err = move_branch(&g, &run, "sp-x", &certified, &onto, &working).unwrap_err();
        assert!(err.starts_with("held:"), "{err}");
        assert_eq!(g.rev("spira/sp-x").unwrap(), certified);
    }

    fn leftover_on(tmp: &testkit::TempDir, g: &Git, at: &str) -> (PathBuf, PathBuf) {
        let run = tmp.path().join("run");
        let wt = run.join("worktree").join("sp-x");
        std::fs::create_dir_all(&run).unwrap();
        assert!(
            g.run([
                "worktree".as_ref(),
                "add".as_ref(),
                "-q".as_ref(),
                "-b".as_ref(),
                "spira/sp-x".as_ref(),
                wt.as_os_str(),
                at.as_ref()
            ])
            .ok
        );
        (run, wt)
    }

    /// Commits `text` onto `spira/sp-x` from a detached worktree, leaving the member's worktree behind.
    fn commit_elsewhere(g: &Git, tmp: &testkit::TempDir, name: &str, text: &str) -> String {
        let tip = g.rev("spira/sp-x").unwrap();
        let dir = tmp.path().join(name);
        assert!(
            g.run([
                "worktree".as_ref(),
                "add".as_ref(),
                "-q".as_ref(),
                "--detach".as_ref(),
                dir.as_os_str(),
                tip.as_ref()
            ])
            .ok
        );
        let e = Git::new(&dir, "t", "t@example.invalid");
        std::fs::write(dir.join("f.txt"), text).unwrap();
        assert!(e.run(["commit", "-q", "-a", "-m", "judged"]).ok);
        let c = e.rev("HEAD").unwrap();
        assert!(g.run(["update-ref", "refs/heads/spira/sp-x", &c, &tip]).ok);
        c
    }

    #[test_id(tsf5gm8)]
    #[test]
    fn a_leftover_behind_a_commit_made_elsewhere_is_brought_to_the_tip_by_a_same_head_move() {
        let tmp = testkit::TempDir::new("merge-into-behind");
        let (g, certified, _onto) = repo_with(&tmp, "a\n", "a\nm\n", "a\no\n", "f.txt");
        let (run, wt) = leftover_on(&tmp, &g, &certified);
        let new = commit_elsewhere(&g, &tmp, "e1", "a\nm\nfixed\n");
        let known = |_: &str| BeadStatus::Known("CERTIFIED".into());
        move_branch(&g, &run, "sp-x", &new, &new, &known).unwrap();
        let w = Git::new(&wt, "t", "t@example.invalid");
        assert_eq!(w.porcelain().unwrap(), "");
        assert_eq!(w.rev("HEAD").unwrap(), new);
        assert_eq!(
            std::fs::read_to_string(wt.join("f.txt")).unwrap(),
            "a\nm\nfixed\n"
        );
    }

    #[test_id(tm0972j)]
    #[test]
    fn a_leftover_behind_the_judged_tip_follows_a_real_move_to_a_later_commit() {
        let tmp = testkit::TempDir::new("merge-into-behind-move");
        let (g, certified, _onto) = repo_with(&tmp, "a\n", "a\nm\n", "a\no\n", "f.txt");
        let (run, wt) = leftover_on(&tmp, &g, &certified);
        let judged = commit_elsewhere(&g, &tmp, "e1", "a\nm\nfixed\n");
        let later = commit_elsewhere(&g, &tmp, "e2", "a\nm\nfixed\nmore\n");
        assert!(
            g.run(["update-ref", "refs/heads/spira/sp-x", &judged, &later])
                .ok
        );
        let known = |_: &str| BeadStatus::Known("CERTIFIED".into());
        move_branch(&g, &run, "sp-x", &judged, &later, &known).unwrap();
        let w = Git::new(&wt, "t", "t@example.invalid");
        assert_eq!(w.porcelain().unwrap(), "");
        assert_eq!(w.rev("HEAD").unwrap(), later);
    }

    /// Moves `spira/sp-x` onto a commit that does not descend from its tip, as a judgement's rebase does.
    fn rebase_elsewhere(g: &Git, tmp: &testkit::TempDir, onto: &str, text: &str) -> String {
        let tip = g.rev("spira/sp-x").unwrap();
        let dir = tmp.path().join("rebased");
        assert!(
            g.run([
                "worktree".as_ref(),
                "add".as_ref(),
                "-q".as_ref(),
                "--detach".as_ref(),
                dir.as_os_str(),
                onto.as_ref()
            ])
            .ok
        );
        let e = Git::new(&dir, "t", "t@example.invalid");
        std::fs::write(dir.join("f.txt"), text).unwrap();
        assert!(e.run(["commit", "-q", "-a", "-m", "rebased"]).ok);
        let c = e.rev("HEAD").unwrap();
        assert!(g.run(["update-ref", "refs/heads/spira/sp-x", &c, &tip]).ok);
        c
    }

    /// A member's worktree still holding its certified tip after the judgement rebased its branch.
    fn superseded_member(tmp: &testkit::TempDir) -> (Git, PathBuf, PathBuf, String, String) {
        let (g, certified, onto) = repo_with(tmp, "a\n", "a\nm\n", "a\no\n", "f.txt");
        let (run, wt) = leftover_on(tmp, &g, &certified);
        let moved = rebase_elsewhere(&g, tmp, &onto, "a\no\nm\n");
        (g, run, wt, certified, moved)
    }

    fn move_past(g: &Git, run: &Path, old: &str, to: &str) -> Result<(), String> {
        let known = |_: &str| BeadStatus::Known("CERTIFIED".into());
        move_branch_past(g, run, "sp-x", to, to, old, &known)
    }

    #[test_id(tn4r8ye)]
    #[test]
    fn a_worktree_holding_only_the_old_tip_is_brought_to_the_moved_head_and_the_tip_is_kept_by_a_ref(
    ) {
        let tmp = testkit::TempDir::new("merge-into-superseded");
        let (g, run, wt, certified, moved) = superseded_member(&tmp);
        let short = &certified[..12];
        move_past(&g, &run, short, &moved).unwrap();
        let w = Git::new(&wt, "t", "t@example.invalid");
        assert_eq!(w.porcelain().unwrap(), "");
        assert_eq!(w.rev("HEAD").unwrap(), moved);
        assert_eq!(
            std::fs::read_to_string(wt.join("f.txt")).unwrap(),
            "a\no\nm\n"
        );
        assert_eq!(g.rev("refs/spira/superseded/sp-x").unwrap(), certified);
    }

    #[test_id(tq1w5hc)]
    #[test]
    fn a_worktree_with_more_than_the_old_tip_is_kept_and_the_error_names_the_condition() {
        let hold_pid = |run: &Path, _: &Path| {
            std::fs::write(run.join("hold-sp-x.pid"), std::process::id().to_string()).unwrap()
        };
        let untracked = |_: &Path, wt: &Path| std::fs::write(wt.join("new.txt"), "mine\n").unwrap();
        let rebasing = |_: &Path, wt: &Path| {
            let w = Git::new(wt, "t", "t@example.invalid");
            std::fs::create_dir_all(w.git_path("rebase-merge").unwrap()).unwrap();
        };
        let edited = |_: &Path, wt: &Path| std::fs::write(wt.join("f.txt"), "precious\n").unwrap();
        type Spoil = fn(&Path, &Path);
        let cases: [(&str, Spoil, &str); 4] = [
            ("an untracked file", untracked, "untracked"),
            (
                "a rebase in progress",
                rebasing,
                "rebase or merge is in progress",
            ),
            ("a live holder", hold_pid, "hold-sp-x.pid"),
            ("an edit", edited, "uncommitted changes"),
        ];
        for (what, spoil, named) in cases {
            let tmp = testkit::TempDir::new("merge-into-superseded-kept");
            let (g, run, wt, certified, moved) = superseded_member(&tmp);
            spoil(&run, &wt);
            let before = std::fs::read_to_string(wt.join("f.txt")).unwrap();
            let err = move_past(&g, &run, &certified, &moved).unwrap_err();
            assert!(err.contains(named), "{what}: {err}");
            assert_eq!(
                std::fs::read_to_string(wt.join("f.txt")).unwrap(),
                before,
                "{what}"
            );
            assert!(g.rev("refs/spira/superseded/sp-x").is_none(), "{what}");
            assert!(wt.exists(), "{what}");
        }
    }

    #[test_id(tj6s3pa)]
    #[test]
    fn an_old_tip_that_resolves_to_no_single_commit_keeps_the_worktree() {
        let tmp = testkit::TempDir::new("merge-into-superseded-unresolved");
        let (g, run, wt, _certified, moved) = superseded_member(&tmp);
        for old in ["0123456789ab", "zz", "HEAD", "abc"] {
            let err = move_past(&g, &run, old, &moved).unwrap_err();
            assert!(err.contains("is not one commit"), "{old}: {err}");
        }
        assert_eq!(std::fs::read_to_string(wt.join("f.txt")).unwrap(), "a\nm\n");
    }

    #[test_id(tw2x9ld)]
    #[test]
    fn an_ignored_file_stays_through_the_reset_unless_the_moved_head_tracks_it() {
        let tmp = testkit::TempDir::new("merge-into-superseded-ignored");
        let (g, run, wt, certified, moved) = superseded_member(&tmp);
        std::fs::write(g.git_path("info/exclude").unwrap(), "*.log\n").unwrap();
        std::fs::write(wt.join("scratch.log"), "mine\n").unwrap();
        move_past(&g, &run, &certified, &moved).unwrap();
        assert_eq!(
            std::fs::read_to_string(wt.join("scratch.log")).unwrap(),
            "mine\n"
        );
        assert_eq!(
            Git::new(&wt, "t", "t@example.invalid").rev("HEAD").unwrap(),
            moved
        );

        let tmp = testkit::TempDir::new("merge-into-superseded-ignored-tracked");
        let (g, run, wt, certified, _moved) = superseded_member(&tmp);
        std::fs::write(g.git_path("info/exclude").unwrap(), "*.log\n").unwrap();
        std::fs::write(wt.join("scratch.log"), "mine\n").unwrap();
        let dir = tmp.path().join("tracks");
        let onto = g.rev("main").unwrap();
        assert!(
            g.run([
                "worktree".as_ref(),
                "add".as_ref(),
                "-q".as_ref(),
                "--detach".as_ref(),
                dir.as_os_str(),
                onto.as_ref()
            ])
            .ok
        );
        let e = Git::new(&dir, "t", "t@example.invalid");
        std::fs::write(dir.join("scratch.log"), "theirs\n").unwrap();
        assert!(e.run(["add", "-f", "scratch.log"]).ok);
        assert!(e.run(["commit", "-q", "-m", "tracks it"]).ok);
        let head = e.rev("HEAD").unwrap();
        let from = g.rev("spira/sp-x").unwrap();
        assert!(
            g.run(["update-ref", "refs/heads/spira/sp-x", &head, &from])
                .ok
        );
        let err = move_past(&g, &run, &certified, &head).unwrap_err();
        assert!(
            err.contains("ignored") && err.contains("scratch.log"),
            "{err}"
        );
        assert_eq!(
            std::fs::read_to_string(wt.join("scratch.log")).unwrap(),
            "mine\n"
        );
    }

    #[test_id(tp5c7gk)]
    #[test]
    fn a_superseded_ref_is_deleted_once_its_item_is_terminal_and_kept_while_it_is_not_or_unreadable(
    ) {
        let tmp = testkit::TempDir::new("merge-into-superseded-prune");
        let (g, run, _wt, certified, moved) = superseded_member(&tmp);
        move_past(&g, &run, &certified, &moved).unwrap();
        let name = "refs/spira/superseded/sp-x";
        for kept in [
            BeadStatus::Known("SUBMITTED".into()),
            BeadStatus::Unreachable,
        ] {
            assert!(prune_superseded(&g, &|_: &str| kept.clone()).is_empty());
            assert_eq!(g.rev(name).unwrap(), certified);
        }
        let landed = |_: &str| BeadStatus::Known("LANDED".into());
        assert_eq!(prune_superseded(&g, &landed), ["sp-x"]);
        assert!(g.rev(name).is_none());
    }

    #[test_id(tbbh9q5)]
    #[test]
    fn a_leftover_with_an_edit_no_commit_carries_stays_dirty_and_unchanged() {
        let tmp = testkit::TempDir::new("merge-into-edit");
        let (g, certified, onto) = repo_with(&tmp, "a\n", "a\nm\n", "a\no\n", "f.txt");
        let (run, wt) = leftover_on(&tmp, &g, &certified);
        std::fs::write(wt.join("f.txt"), "precious\n").unwrap();
        let known = |_: &str| BeadStatus::Known("CERTIFIED".into());
        let err = move_branch(&g, &run, "sp-x", &certified, &onto, &known).unwrap_err();
        assert!(err.contains("it has uncommitted changes"), "{err}");
        assert_eq!(
            std::fs::read_to_string(wt.join("f.txt")).unwrap(),
            "precious\n"
        );
    }

    #[test_id(tf3adap)]
    #[test]
    fn a_leftover_holding_an_untracked_file_stays_dirty() {
        let tmp = testkit::TempDir::new("merge-into-untracked");
        let (g, certified, onto) = repo_with(&tmp, "a\n", "a\nm\n", "a\no\n", "f.txt");
        let (run, wt) = leftover_on(&tmp, &g, &certified);
        std::fs::write(wt.join("new.txt"), "mine\n").unwrap();
        let known = |_: &str| BeadStatus::Known("CERTIFIED".into());
        let err = move_branch(&g, &run, "sp-x", &certified, &onto, &known).unwrap_err();
        assert!(err.contains("it has uncommitted changes"), "{err}");
        assert!(wt.join("new.txt").exists());
    }

    #[test_id(tvs3ani)]
    #[test]
    fn the_holder_of_a_worktree_behind_its_branch_is_a_leftover_not_dirty() {
        let tmp = testkit::TempDir::new("merge-into-classify");
        let (g, certified, _onto) = repo_with(&tmp, "a\n", "a\nm\n", "a\no\n", "f.txt");
        let (run, _wt) = leftover_on(&tmp, &g, &certified);
        commit_elsewhere(&g, &tmp, "e1", "a\nm\nfixed\n");
        let known = |_: &str| BeadStatus::Known("CERTIFIED".into());
        let h = classify_with(&g, "spira/sp-x", "sp-x", &run, &known);
        assert!(matches!(h, Holder::Leftover { .. }), "{h:?}");
    }

    #[test_id(tpfzrcb)]
    #[test]
    fn a_leftover_with_a_staged_edit_no_commit_carries_stays_dirty_and_unchanged() {
        let tmp = testkit::TempDir::new("merge-into-staged");
        let (g, certified, onto) = repo_with(&tmp, "a\n", "a\nm\n", "a\no\n", "f.txt");
        let (run, wt) = leftover_on(&tmp, &g, &certified);
        std::fs::write(wt.join("f.txt"), "precious\n").unwrap();
        assert!(
            Git::new(&wt, "t", "t@example.invalid")
                .run(["add", "f.txt"])
                .ok
        );
        let known = |_: &str| BeadStatus::Known("CERTIFIED".into());
        let err = move_branch(&g, &run, "sp-x", &certified, &onto, &known).unwrap_err();
        assert!(err.contains("it has uncommitted changes"), "{err}");
        assert_eq!(
            std::fs::read_to_string(wt.join("f.txt")).unwrap(),
            "precious\n"
        );
    }

    #[test_id(t01ncdl)]
    #[test]
    fn two_branches_each_adding_a_crate_merge_with_only_cargo_lock_regenerated() {
        let tmp = testkit::TempDir::new("merge-into-crates");
        let dir = tmp.path().to_path_buf();
        let g = Git::new(&dir, "t", "t@example.invalid");
        let write = |rel: &str, text: &str| {
            let p = dir.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        let add_crate = |name: &str| {
            write(
                &format!("{name}/Cargo.toml"),
                &format!("[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2021\"\n"),
            );
            write(&format!("{name}/src/lib.rs"), "");
            let meta = std::process::Command::new("cargo")
                .args(["metadata", "-q", "--offline", "--format-version", "1"])
                .current_dir(&dir)
                .output()
                .unwrap();
            assert!(meta.status.success());
            assert!(g.run(["add", "-A"]).ok);
            assert!(g.run(["commit", "-q", "-m", name]).ok);
        };
        assert!(g.run(["init", "-q", "-b", "main"]).ok);
        write(
            "Cargo.toml",
            "[workspace]\nmembers = [\"[a-z]*\"]\nresolver = \"2\"\n",
        );
        add_crate("seed");
        assert!(g.run(["checkout", "-q", "-b", "mine"]).ok);
        add_crate("crate-mine");
        let certified = g.rev("HEAD").unwrap();
        assert!(g.run(["checkout", "-q", "main"]).ok);
        add_crate("crate-theirs");
        let onto = g.rev("HEAD").unwrap();
        let scratch = tmp.path().join("scratch");
        let out = resolve_into(
            &g,
            &job(&tmp, &certified, &onto, &scratch),
            &Rules::standard(None),
        );
        let Outcome::Resolved(r) = out else {
            panic!("expected a resolution, got {out:?}")
        };
        let lock = g.out(["show", &format!("{}:Cargo.lock", r.tip)]).unwrap();
        for name in ["seed", "crate-mine", "crate-theirs"] {
            assert!(lock.contains(&format!("name = \"{name}\"")), "{lock}");
        }
        let paths: Vec<_> = r.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["Cargo.lock"]);
    }
}
