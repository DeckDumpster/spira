//! `move`: puts a mend commit on a round member's branch, the one way a mender may.

use crate::pack::Spec;
use crate::verbs::{load_spec, record, World};
use lifecycle::mending::ProbeRecord;
use rebase_stale::git::Git;
use rebase_stale::holder::{classify_with, Holder};
use rebase_stale::merge_into::move_branch;
use rebase_stale::seam::BeadStatus;
use std::path::Path;

pub const USAGE: &str = "work mender move <spec> <bead> <commit>";

fn refuse(bead: &str, why: impl std::fmt::Display) -> String {
    format!("move: {bead} is unchanged: {why}")
}

fn status_of(w: &dyn World, id: &str) -> BeadStatus {
    let (code, out) = w.lc(&["show", id]);
    let state = (code == 0)
        .then(|| serde_json::from_str::<serde_json::Value>(&out).ok())
        .flatten()
        .and_then(|v| v["bead"]["state"].as_str().map(String::from));
    state.map_or(BeadStatus::Unreachable, BeadStatus::Known)
}

fn recorded_tip(w: &dyn World, spec: &Spec, bead: &str) -> Result<String, String> {
    let (code, out) = w.lc(&["mending", "tips", "--batch", &spec.batch, "--beads", bead]);
    if code != 0 {
        return Err(format!("spira-lc mending tips refused ({code}): {out}"));
    }
    let tips: serde_json::Value =
        serde_json::from_str(&out).map_err(|e| format!("spira-lc mending tips: {e}"))?;
    match tips.get(bead).and_then(|t| t.as_str()) {
        Some(t) => Ok(t.to_string()),
        None => spec
            .members
            .iter()
            .find(|m| m.bead == bead)
            .map(|m| m.tip.clone())
            .ok_or_else(|| format!("{bead} has no recorded tip")),
    }
}

fn is_ancestor(w: &dyn World, repo: &str, a: &str, b: &str) -> bool {
    w.git(repo, &["merge-base", "--is-ancestor", a, b]).is_ok()
}

pub fn move_member(
    w: &dyn World,
    run: &Path,
    spec_path: &str,
    bead: &str,
    commit: &str,
) -> Result<String, String> {
    let spec = load_spec(w, spec_path)?;
    if !spec.members.iter().any(|m| m.bead == bead) {
        let round: Vec<&str> = spec.members.iter().map(|m| m.bead.as_str()).collect();
        return Err(refuse(
            bead,
            format!(
                "it is not a member of round {}, whose members are {}",
                spec.batch,
                round.join(", ")
            ),
        ));
    }
    let repo = spec.repo.as_str();
    let commit_id = |rev: &str| {
        w.git(
            repo,
            &["rev-parse", "--verify", &format!("{rev}^{{commit}}")],
        )
        .map(|s| s.trim().to_string())
    };
    let to = commit_id(commit).map_err(|e| refuse(bead, format!("{commit} is no commit: {e}")))?;
    let branch = format!("spira/{bead}");
    let from = commit_id(&format!("refs/heads/{branch}"))
        .map_err(|e| refuse(bead, format!("{branch} cannot be read: {e}")))?;
    let recorded = recorded_tip(w, &spec, bead)?;
    if !is_ancestor(w, repo, &recorded, &from) {
        return Err(refuse(
            bead,
            format!(
                "{branch} at {from} is not built on {recorded}, the tip this round last recorded"
            ),
        ));
    }
    if !is_ancestor(w, repo, &recorded, &to) {
        return Err(refuse(
            bead,
            format!("{to} does not descend from {recorded}, the tip this round last recorded; build the fix on it"),
        ));
    }
    if !is_ancestor(w, repo, &from, &to) {
        return Err(refuse(
            bead,
            format!("{to} is not a fast-forward of {branch} at {from}; build the fix on that head"),
        ));
    }
    if from == to {
        return Ok(format!("{branch} is already at {to}"));
    }
    let git = Git::new(repo, "mender", "mender@localhost");
    let status = |id: &str| status_of(w, id);
    let leftover = match classify_with(&git, &branch, bead, run, &status) {
        Holder::Live { path, witness } => {
            return Err(refuse(
                bead,
                format!("a live session holds {}: {witness}", path.display()),
            ))
        }
        Holder::Dirty { path, why } => {
            return Err(refuse(
                bead,
                format!(
                    "the worktree {} cannot be moved with its branch: {why}",
                    path.display()
                ),
            ))
        }
        Holder::Foreign { path } => {
            return Err(refuse(
                bead,
                format!(
                    "{branch} is checked out at {}, outside the harness's worktrees",
                    path.display()
                ),
            ))
        }
        Holder::None => None,
        Holder::Leftover { path } => Some(path),
    };
    move_branch(&git, run, bead, &from, &to, &status).map_err(|e| refuse(bead, e))?;
    if let Some(path) = leftover {
        let wt = Git::new(&path, "mender", "mender@localhost");
        let followed = wt.rev("HEAD").as_deref() == Some(to.as_str())
            && wt.porcelain().is_some_and(|s| s.trim().is_empty());
        if !followed {
            return Err(format!(
                "move: {branch} is at {to} but the worktree {} did not follow it; reset it to {branch}",
                path.display()
            ));
        }
    }
    let warning = record(
        w,
        &spec,
        ProbeRecord {
            call: "move".into(),
            answer: format!("{bead} {from} {to}"),
            ..ProbeRecord::default()
        },
    );
    Ok(format!("moved {branch} from {from} to {to}{warning}"))
}

#[cfg(all(test, feature = "integration"))]
mod tests {
    use super::*;
    use crate::probe::{ProbeAnswer, ProbeRequest};
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn commit(dir: &Path, file: &str, text: &str) -> String {
        std::fs::write(dir.join(file), text).unwrap();
        git(dir, &["add", file]);
        git(dir, &["commit", "-q", "-m", file]);
        git(dir, &["rev-parse", "HEAD"])
    }

    struct Round {
        repo: PathBuf,
        run: PathBuf,
        worktree: PathBuf,
        spec: PathBuf,
        recorded: String,
        state: RefCell<String>,
        events: RefCell<Vec<String>>,
        _tmp: testkit::TempDir,
    }

    fn round() -> Round {
        let tmp = testkit::TempDir::new("mender-move");
        let repo = tmp.path().join("repo");
        let run = tmp.path().join("run");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        commit(&repo, "base", "base");
        git(&repo, &["checkout", "-q", "-b", "spira/sp-a"]);
        let recorded = commit(&repo, "member", "member");
        git(&repo, &["checkout", "-q", "main"]);
        let worktree = run.join("worktree/sp-a");
        std::fs::create_dir_all(run.join("worktree")).unwrap();
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                worktree.to_str().unwrap(),
                "spira/sp-a",
            ],
        );
        let spec = tmp.path().join("spec.json");
        std::fs::write(
            &spec,
            serde_json::json!({
                "batch": "r-1", "pass": 1, "suite": "s", "repo": repo, "base": "main",
                "output": "", "members": [{"bead": "sp-a", "tip": recorded}],
            })
            .to_string(),
        )
        .unwrap();
        Round {
            repo,
            run,
            worktree,
            spec,
            recorded,
            state: RefCell::new("SUBMITTED".into()),
            events: RefCell::default(),
            _tmp: tmp,
        }
    }

    impl Round {
        fn mend(&self, on: &str, label: &str) -> String {
            git(&self.repo, &["checkout", "-q", "-b", "mend", on]);
            let sha = commit(&self.repo, "mend", &format!("mend {label}"));
            git(&self.repo, &["checkout", "-q", "main"]);
            git(&self.repo, &["branch", "-q", "-D", "mend"]);
            sha
        }

        fn run(&self, bead: &str, commit: &str) -> Result<String, String> {
            move_member(self, &self.run, self.spec.to_str().unwrap(), bead, commit)
        }

        fn branch(&self) -> String {
            git(&self.repo, &["rev-parse", "refs/heads/spira/sp-a"])
        }

        fn snapshot(&self) -> (String, String, String, String) {
            (
                self.branch(),
                git(&self.worktree, &["rev-parse", "HEAD"]),
                git(&self.worktree, &["status", "--porcelain"]),
                git(&self.worktree, &["diff", "HEAD"]),
            )
        }

        fn refused_and_unchanged(&self, bead: &str, commit: &str, cause: &str) {
            let before = self.snapshot();
            let err = self.run(bead, commit).unwrap_err();
            assert!(err.contains(cause), "{err}");
            assert_eq!(self.snapshot(), before);
            assert!(self.events.borrow().is_empty());
        }
    }

    impl World for Round {
        fn lc(&self, args: &[&str]) -> (i32, String) {
            match args {
                ["mending", "tips", ..] => {
                    (0, serde_json::json!({"sp-a": self.recorded}).to_string())
                }
                ["show", _] => (
                    0,
                    serde_json::json!({"bead": {"state": *self.state.borrow()}}).to_string(),
                ),
                ["mending", "event", ..] => {
                    self.events.borrow_mut().push(args.join(" "));
                    (0, String::new())
                }
                other => (2, format!("unexpected {other:?}")),
            }
        }
        fn git(&self, repo: &str, args: &[&str]) -> Result<String, String> {
            let out = Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .output()
                .unwrap();
            match out.status.success() {
                true => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
                false => Err(String::from_utf8_lossy(&out.stderr).into_owned()),
            }
        }
        fn read(&self, path: &str) -> Result<String, String> {
            std::fs::read_to_string(path).map_err(|e| e.to_string())
        }
        fn deadline_secs(&self) -> Result<u64, String> {
            Err("unused".into())
        }
        fn wiki(&self) -> Result<String, String> {
            Err("unused".into())
        }
        fn now(&self) -> i64 {
            0
        }
        fn sleep(&self, _: u64) {}
        fn probe_request(&self, _: &str, _: &str, _: &ProbeRequest) -> Result<(), String> {
            Err("unused".into())
        }
        fn probe_answer(&self, _: &str, _: &str) -> Result<Option<ProbeAnswer>, String> {
            Ok(None)
        }
    }

    #[test_id(tcorso8)]
    #[test]
    fn a_member_branch_in_a_clean_leftover_worktree_moves_and_the_worktree_follows() {
        let r = round();
        let mend = r.mend(&r.recorded, "a");
        r.run("sp-a", &mend).unwrap();
        assert_eq!(r.branch(), mend);
        assert_eq!(git(&r.worktree, &["rev-parse", "HEAD"]), mend);
        assert_eq!(git(&r.worktree, &["status", "--porcelain"]), "");
        assert!(std::fs::read_to_string(r.worktree.join("mend"))
            .unwrap()
            .starts_with("mend"));
        let events = r.events.borrow();
        assert!(
            events.len() == 1 && events[0].contains("\"call\":\"move\""),
            "{events:?}"
        );
    }

    #[test_id(takhqac)]
    #[test]
    fn a_leftover_already_behind_its_branch_ends_at_the_new_commit_clean() {
        let r = round();
        let first = r.mend(&r.recorded, "a");
        git(
            &r.repo,
            &["update-ref", "refs/heads/spira/sp-a", &first, &r.recorded],
        );
        assert!(!git(&r.worktree, &["status", "--porcelain"]).is_empty());
        git(&r.repo, &["checkout", "-q", "-b", "next", &first]);
        let next = commit(&r.repo, "next", "next");
        git(&r.repo, &["checkout", "-q", "main"]);
        r.run("sp-a", &next).unwrap();
        assert_eq!(git(&r.worktree, &["rev-parse", "HEAD"]), next);
        assert_eq!(git(&r.worktree, &["status", "--porcelain"]), "");
    }

    #[test_id(tdyayd6)]
    #[test]
    fn a_non_member_is_refused_naming_the_round() {
        let r = round();
        let mend = r.mend(&r.recorded, "a");
        r.refused_and_unchanged("sp-other", &mend, "not a member of round r-1");
    }

    #[test_id(t40g3na)]
    #[test]
    fn a_commit_not_descending_from_the_recorded_tip_is_refused() {
        let r = round();
        let stray = r.mend("main", "a");
        r.refused_and_unchanged("sp-a", &stray, "does not descend from");
    }

    #[test_id(tme8ogu)]
    #[test]
    fn a_commit_that_is_not_a_fast_forward_of_the_branch_is_refused() {
        let r = round();
        let ahead = r.mend(&r.recorded, "a");
        git(
            &r.repo,
            &["update-ref", "refs/heads/spira/sp-a", &ahead, &r.recorded],
        );
        git(&r.worktree, &["reset", "-q", "--hard", "HEAD"]);
        let sibling = r.mend(&r.recorded, "b");
        assert_ne!(ahead, sibling);
        r.refused_and_unchanged("sp-a", &sibling, "not a fast-forward");
    }

    #[test_id(ti76f8v)]
    #[test]
    fn a_worktree_with_an_edit_or_an_untracked_file_is_refused() {
        let r = round();
        let mend = r.mend(&r.recorded, "a");
        std::fs::write(r.worktree.join("member"), "edited").unwrap();
        r.refused_and_unchanged("sp-a", &mend, "uncommitted changes");
        git(&r.worktree, &["checkout", "--", "member"]);
        std::fs::write(r.worktree.join("stray"), "x").unwrap();
        r.refused_and_unchanged("sp-a", &mend, "uncommitted changes");
    }

    #[test_id(tgyqo1g)]
    #[test]
    fn a_worktree_held_by_a_live_session_is_refused() {
        let r = round();
        let mend = r.mend(&r.recorded, "a");
        *r.state.borrow_mut() = "WORKING".into();
        r.refused_and_unchanged("sp-a", &mend, "a live session holds");
    }
}
