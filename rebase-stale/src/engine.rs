//! The one operation: rebase `spira/<id>` onto its land ref mechanically, re-certify it, and
//! record what happened. Every branch of the flow ends in exactly one log line (once the repo
//! has resolved) and one `Exit`.

use std::fs::File;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::git::{fresh_scratch, Git};
use crate::holder::{classify, Holder};
use crate::record::{Exit, LogRecord, Outcome};
use crate::resolve::{resolve_stop, ConflictFile, Rules};
use crate::seam::{Gate, Seam};

#[derive(Clone, Debug)]
pub struct Config {
    /// `$SPIRA_RUN` — the sanctioned worktree root is `<run>/worktree`.
    pub run: PathBuf,
    /// `SPIRA_REBASE_STALE_LOG`.
    pub log: PathBuf,
    pub git_name: String,
    pub git_email: String,
    pub lock_wait: Duration,
    /// Each git call's deadline, as `bounded_for` reads it.
    pub git_deadline: &'static str,
}

/// What the binary prints and returns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub exit: Exit,
    pub stdout: Option<String>,
    pub stderr: Option<String>,
}

fn not_attempted(msg: String) -> Report {
    refusal(Exit::NotAttempted, msg)
}

fn refusal(exit: Exit, msg: String) -> Report {
    Report {
        exit,
        stdout: None,
        stderr: Some(format!("rebase-stale: {msg}")),
    }
}

/// How [`lock`] says another process has it.
const HELD: &str = "another rebase-stale holds";

/// An exclusive flock held for the life of the value.
pub struct Lock(#[allow(dead_code)] File);

pub fn lock(path: &Path, wait: Duration) -> Result<Lock, String> {
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let start = Instant::now();
    loop {
        // SAFETY: flock on an fd this function owns; no memory is shared.
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(Lock(f));
        }
        if start.elapsed() >= wait {
            return Err(format!("{HELD} {}", path.display()));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn basename(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repo".into())
}

enum RebaseEnd {
    Done { mechanical: bool },
    Conflict(Vec<ConflictFile>),
    Refused(String),
}

fn continue_or_skip(sg: &Git) -> bool {
    if sg.run(["rebase", "--continue"]).ok {
        return true;
    }
    // A stop whose resolution changes nothing leaves an empty commit git will not make.
    sg.mid_rebase()
        && sg.unmerged_paths().is_empty()
        && sg.ok(["diff", "--cached", "--quiet"])
        && sg.run(["rebase", "--skip"]).ok
}

fn rebase(sg: &Git, onto: &str, rules: &Rules) -> RebaseEnd {
    let first = sg.run(["rebase", "-q", onto]);
    let mut mechanical = false;
    let mut guard = 0;
    while sg.mid_rebase() {
        guard += 1;
        if guard > 1000 {
            return RebaseEnd::Refused("rebase did not converge".into());
        }
        if sg.unmerged_paths().is_empty() {
            if !continue_or_skip(sg) && sg.mid_rebase() && sg.unmerged_paths().is_empty() {
                return RebaseEnd::Refused(format!(
                    "rebase stopped with nothing conflicted: {}",
                    first.stderr.lines().last().unwrap_or("").trim()
                ));
            }
            continue;
        }
        match resolve_stop(sg, rules) {
            Ok(_) => {
                mechanical = true;
                if !continue_or_skip(sg) && sg.mid_rebase() && sg.unmerged_paths().is_empty() {
                    return RebaseEnd::Refused(
                        "rebase --continue refused after a mechanical resolution".into(),
                    );
                }
            }
            Err(files) => return RebaseEnd::Conflict(files),
        }
    }
    if !sg.is_ancestor(onto, "HEAD") {
        return RebaseEnd::Refused(format!(
            "git refused the rebase: {}",
            first.stderr.lines().last().unwrap_or("").trim()
        ));
    }
    RebaseEnd::Done { mechanical }
}

/// Runs the whole operation. `repo_arg` is the optional second CLI argument.
pub fn run(
    id: &str,
    repo_arg: Option<&str>,
    cfg: &Config,
    seam: &dyn Seam,
    rules: &Rules,
) -> Report {
    let name = match repo_arg {
        Some(n) if !n.is_empty() => n.to_string(),
        _ => match seam.home_repo() {
            Ok(n) => n,
            Err(e) => return not_attempted(e),
        },
    };
    let info = match seam.repo(&name) {
        Ok(i) => i,
        Err(e) => return not_attempted(e),
    };
    let br = format!("spira/{id}");
    let bref = format!("refs/heads/{br}");
    let repo = Git::new(&info.path, &cfg.git_name, &cfg.git_email).bounded_to(cfg.git_deadline);
    let log = |o: Outcome, reason: &str| LogRecord::now(id, &name, o, reason).append(&cfg.log);

    if !repo.ok(["show-ref", "--verify", "-q", &bref]) {
        return not_attempted(format!("no such branch {br} in {name}"));
    }
    let Some(land_sha) = repo.rev(&info.landref) else {
        return not_attempted(format!(
            "land ref {} does not resolve in {name}",
            info.landref
        ));
    };
    if repo.is_ancestor(&land_sha, &bref) {
        log(Outcome::Current, "");
        return Report {
            exit: Exit::Ok,
            stdout: Some(format!(
                "rebase-stale: {br} already contains {} — nothing to do",
                info.landref
            )),
            stderr: None,
        };
    }

    let tag = basename(&info.path);
    let _lock = match lock(
        &cfg.run.join(format!("rebase-stale.{tag}.lock")),
        cfg.lock_wait,
    ) {
        Ok(l) => l,
        Err(e) if e.starts_with(HELD) => return refusal(Exit::Busy, e),
        Err(e) => return not_attempted(e),
    };

    let busy = |h: &Holder| -> Option<Report> {
        let why = match h {
            Holder::None | Holder::Leftover { .. } => return None,
            Holder::Live { path, witness } => format!(
                "checked out in a live worktree {} ({witness})",
                path.display()
            ),
            Holder::Dirty { path, why } => format!(
                "its leftover worktree {} cannot be touched: {why}",
                path.display()
            ),
            Holder::Foreign { path } => format!(
                "checked out outside the sanctioned root at {}",
                path.display()
            ),
        };
        log(Outcome::Busy, &why);
        let exit = match h {
            Holder::Live { .. } => Exit::Busy,
            _ => Exit::NotAttempted,
        };
        Some(refusal(exit, format!("{br} is {why} — leaving it")))
    };
    let holder = classify(&repo, &br, id, &cfg.run, seam);
    if let Some(r) = busy(&holder) {
        return r;
    }

    let Some(old_tip) = repo.rev(&bref) else {
        log(Outcome::Error, "cannot read the branch tip");
        return not_attempted(format!("cannot read {br}"));
    };
    let scratch = cfg
        .run
        .join("worktree")
        .join(format!(".rebase-stale.{tag}"));
    let sg = match fresh_scratch(&repo, &scratch, &old_tip) {
        Ok(g) => g,
        Err(e) => {
            log(Outcome::Error, &e);
            return not_attempted(e);
        }
    };

    let mechanical = match rebase(&sg, &land_sha, rules) {
        RebaseEnd::Done { mechanical } => mechanical,
        end => {
            let (files, detail) = match end {
                RebaseEnd::Conflict(files) => {
                    let names: Vec<String> = files.iter().map(|f| f.path.clone()).collect();
                    let quoted: String = files
                        .iter()
                        .map(|f| format!("\n--- {} --- ({})\n{}", f.path, f.reason, f.quoted))
                        .collect::<Vec<_>>()
                        .join("");
                    (names.join(" "), quoted)
                }
                RebaseEnd::Refused(why) => (String::new(), format!("\n{why}")),
                RebaseEnd::Done { .. } => unreachable!(),
            };
            let _ = sg.run(["rebase", "--abort"]);
            let _ = sg.run(["checkout", "-q", "-f", "--detach", &land_sha]);
            log(
                Outcome::Conflict,
                &format!(
                    "files: {}",
                    if files.is_empty() { "refused" } else { &files }
                ),
            );
            seam.bump_requeue(id, "merge-conflict");
            seam.reopen(
                id,
                "rebase-conflict",
                &format!(
                    "rebase-stale: {br} does not rebase mechanically onto {}.\n\nConflicting file(s): {}\n{}",
                    info.landref,
                    if files.is_empty() { "unknown" } else { &files },
                    detail
                ),
            );
            return Report {
                exit: Exit::Conflict,
                stdout: None,
                stderr: Some(format!(
                    "rebase-stale: {br} has a real conflict — returned to a dwarf; files: {}",
                    if files.is_empty() { "unknown" } else { &files }
                )),
            };
        }
    };
    let Some(new_tip) = sg.rev("HEAD") else {
        log(Outcome::Error, "cannot read the rebased tip");
        return not_attempted("cannot read the rebased tip".into());
    };

    // Re-ask immediately before anything outside the scratch tree moves.
    let holder = classify(&repo, &br, id, &cfg.run, seam);
    if let Some(r) = busy(&holder) {
        return r;
    }
    if !repo.ok(["update-ref", &bref, &new_tip, &old_tip]) {
        log(Outcome::Error, "the branch moved during the rebase");
        return not_attempted(format!(
            "{br} moved while it was being rebased — leaving it"
        ));
    }
    let sync = |h: &Holder| {
        if let Holder::Leftover { path } = h {
            // The leftover is on this very branch and was verified clean: its HEAD now names
            // the moved ref, so bring its index and files along.
            let _ = repo.at(path).run(["reset", "-q", "--hard", "HEAD"]);
        }
    };
    sync(&holder);

    let (gate, gate_out) = seam.submit(&br, &name);
    if gate == Gate::NoVerdict {
        let _ = repo.run(["update-ref", &bref, &old_tip, &new_tip]);
        sync(&holder);
        log(Outcome::Error, "gate-no-verdict");
        return not_attempted(format!(
            "{br} rebased but the gate reached no verdict — left at its pre-rebase tip, not reopened"
        ));
    }
    if gate == Gate::BaseRed {
        let _ = repo.run(["update-ref", &bref, &old_tip, &new_tip]);
        sync(&holder);
        log(Outcome::Error, "gate-base-red");
        return not_attempted(format!(
            "{br} rebased but the base fails its own gate — left at its pre-rebase tip, not reopened, no attempt charged"
        ));
    }
    if gate != Gate::Green {
        let _ = repo.run(["update-ref", &bref, &old_tip, &new_tip]);
        sync(&holder);
        log(Outcome::GateRed, &format!("tip={new_tip}"));
        seam.reopen(
            id,
            "rebase-gate-red",
            &format!(
                "rebase-stale: {br} rebased mechanically onto {} (new tip {new_tip}) but failed its gate there. Left at its pre-rebase tip {old_tip} — the rebase itself was mechanical and does not need repeating, only the gate failure below.\n\n{gate_out}",
                info.landref
            ),
        );
        return Report {
            exit: Exit::GateRed,
            stdout: None,
            stderr: Some(format!(
                "rebase-stale: {br} rebased but failed its gate at {new_tip} — returned to a dwarf"
            )),
        };
    }

    let (outcome, kind) = if mechanical {
        (Outcome::Mechanical, "mechanical")
    } else {
        (Outcome::Clean, "clean")
    };
    log(outcome, &format!("tip={new_tip}"));
    seam.note(id, &format!("rebase-stale: rebased {br} onto {} ({kind}) and re-certified at {new_tip}. No dwarf session used.", info.landref));
    Report {
        exit: Exit::Ok,
        stdout: Some(format!(
            "rebase-stale: {br} rebased ({kind}) and certified at {new_tip}"
        )),
        stderr: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TESTS_RS: &str = "mod tests {\n    #[test]\n    fn base() {\n    }\n}\n";

    fn add_test(name: &str) -> String {
        TESTS_RS.replace(
            "}\n}\n",
            &format!("}}\n    #[test]\n    fn {name}() {{\n    }}\n}}\n"),
        )
    }

    fn diverged(tmp: &testkit::TempDir, branch_text: &str, main_text: &str) -> Git {
        let dir = tmp.path().to_path_buf();
        let g = Git::new(&dir, "t", "t@example.invalid");
        let commit = |text: &str, msg: &str| {
            std::fs::write(dir.join("tests.rs"), text).unwrap();
            assert!(g.run(["commit", "-q", "-am", msg]).ok);
        };
        assert!(g.run(["init", "-q", "-b", "main"]).ok);
        std::fs::write(dir.join("tests.rs"), TESTS_RS).unwrap();
        assert!(g.run(["add", "tests.rs"]).ok);
        assert!(g.run(["commit", "-q", "-m", "base"]).ok);
        assert!(g.run(["checkout", "-q", "-b", "branch"]).ok);
        commit(branch_text, "branch test");
        assert!(g.run(["checkout", "-q", "main"]).ok);
        commit(main_text, "main test");
        assert!(g.run(["checkout", "-q", "branch"]).ok);
        g
    }

    struct Fake(PathBuf);

    impl Seam for Fake {
        fn home_repo(&self) -> Result<String, String> {
            Ok("r".into())
        }
        fn repo(&self, name: &str) -> Result<crate::seam::RepoInfo, String> {
            Ok(crate::seam::RepoInfo {
                name: name.into(),
                path: self.0.clone(),
                landref: "main".into(),
            })
        }
        fn bead_status(&self, _: &str) -> crate::seam::BeadStatus {
            crate::seam::BeadStatus::Known("DONE".into())
        }
        fn reopen(&self, _: &str, _: &str, _: &str) {}
        fn bump_requeue(&self, _: &str, _: &str) {}
        fn note(&self, _: &str, _: &str) {}
        fn submit(&self, _: &str, _: &str) -> (Gate, String) {
            (Gate::Green, String::new())
        }
    }

    /// A repository whose `spira/sp-x` is behind `main` and rebases cleanly, with the scratch
    /// worktree an earlier run created.
    fn behind(tmp: &testkit::TempDir) -> (Git, Config, PathBuf) {
        let dir = tmp.path().join("repo");
        std::fs::create_dir_all(&dir).unwrap();
        // No wall-clock deadline: a loaded gate would kill git before it says anything.
        let g = Git::new(&dir, "t", "t@example.invalid").bounded_to("0");
        let commit = |file: &str| {
            std::fs::write(dir.join(file), file).unwrap();
            assert!(g.run(["add", file]).ok);
            assert!(g.run(["commit", "-q", "-m", file]).ok);
        };
        assert!(g.run(["init", "-q", "-b", "main"]).ok);
        commit("base");
        assert!(g.run(["checkout", "-q", "-b", "spira/sp-x"]).ok);
        commit("theirs");
        assert!(g.run(["checkout", "-q", "main"]).ok);
        commit("ours");
        let run_dir = tmp.path().join("run");
        let cfg = Config {
            log: run_dir.join("rebase-stale.log"),
            run: run_dir.clone(),
            git_name: "t".into(),
            git_email: "t@example.invalid".into(),
            lock_wait: Duration::ZERO,
            git_deadline: "0",
        };
        let scratch = run_dir.join("worktree/.rebase-stale.repo");
        std::fs::create_dir_all(run_dir.join("worktree")).unwrap();
        let path = scratch.to_str().unwrap();
        assert!(
            g.run(["worktree", "add", "-q", "--detach", path, "main"])
                .ok
        );
        (g, cfg, scratch)
    }

    fn admin_dir(scratch: &Path) -> PathBuf {
        Git::new(scratch, "t", "t@example.invalid")
            .git_path("index")
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf()
    }

    fn assert_rebases_after(leftover: impl FnOnce(&Path, &Path)) {
        let tmp = testkit::TempDir::new("rebase-stale-leftover");
        let (g, cfg, scratch) = behind(&tmp);
        leftover(&scratch, &admin_dir(&scratch));

        let r = run(
            "sp-x",
            None,
            &cfg,
            &Fake(g.dir.clone()),
            &Rules::standard(None),
        );

        let log = std::fs::read_to_string(&cfg.log).unwrap();
        assert!(log.contains("outcome=clean"), "{log} {r:?}");
        assert!(g.is_ancestor("main", "spira/sp-x"));
    }

    #[test_id(t7z4bb0)]
    #[test]
    fn an_index_lock_a_dead_run_left_in_the_scratch_worktree_does_not_stop_the_rebase() {
        assert_rebases_after(|_, admin| std::fs::write(admin.join("index.lock"), "").unwrap());
    }

    #[test_id(t9tob44)]
    #[test]
    fn a_registration_a_killed_worktree_add_left_locked_with_no_directory_is_replaced() {
        assert_rebases_after(|scratch, admin| {
            std::fs::write(admin.join("locked"), "initializing").unwrap();
            std::fs::remove_dir_all(scratch).unwrap();
        });
    }

    #[test_id(ts2txib)]
    #[test]
    fn a_scratch_worktree_whose_git_file_names_nothing_is_replaced() {
        assert_rebases_after(|scratch, _| {
            std::fs::write(scratch.join(".git"), "gitdir: /nonexistent\n").unwrap()
        });
    }

    #[test_id(tc5fn97)]
    #[test]
    fn a_scratch_reset_that_still_fails_reports_gits_own_words() {
        let tmp = testkit::TempDir::new("rebase-stale-unresettable");
        let (g, cfg, _) = behind(&tmp);
        std::fs::write(g.dir.join(".git/info/attributes"), "* filter=broken\n").unwrap();
        assert!(g.run(["config", "filter.broken.smudge", "false"]).ok);
        assert!(g.run(["config", "filter.broken.required", "true"]).ok);

        let r = run(
            "sp-x",
            None,
            &cfg,
            &Fake(g.dir.clone()),
            &Rules::standard(None),
        );

        assert_eq!(r.exit, Exit::NotAttempted);
        let log = std::fs::read_to_string(&cfg.log).unwrap();
        for said in [log, r.stderr.unwrap()] {
            assert!(said.contains("smudge filter broken failed"), "{said}");
        }
    }

    #[test_id(t0gcdiq)]
    #[test]
    fn a_held_lock_is_busy_and_so_worth_asking_again() {
        let tmp = testkit::TempDir::new("rebase-stale-held");
        let (g, cfg, _) = behind(&tmp);
        let cfg = Config {
            lock_wait: Duration::ZERO,
            ..cfg
        };
        let _other = lock(&cfg.run.join("rebase-stale.repo.lock"), Duration::ZERO).unwrap();

        let r = run(
            "sp-x",
            None,
            &cfg,
            &Fake(g.dir.clone()),
            &Rules::standard(None),
        );

        assert_eq!(r.exit, Exit::Busy, "{r:?}");
    }

    #[test_id(t5y6l9f)]
    #[test]
    fn a_branch_with_a_live_holder_is_busy() {
        let tmp = testkit::TempDir::new("rebase-stale-live");
        let (g, cfg, _) = behind(&tmp);
        let held = cfg.run.join("worktree/sp-x");
        assert!(
            g.run([
                "worktree",
                "add",
                "-q",
                held.to_str().unwrap(),
                "spira/sp-x"
            ])
            .ok
        );
        std::fs::write(
            cfg.run.join("hold-sp-x.pid"),
            std::process::id().to_string(),
        )
        .unwrap();

        let r = run(
            "sp-x",
            None,
            &cfg,
            &Fake(g.dir.clone()),
            &Rules::standard(None),
        );

        assert_eq!(r.exit, Exit::Busy, "{r:?}");
    }

    #[test_id(tdk4i1x)]
    #[test]
    fn a_branch_and_the_landing_ref_each_adding_a_test_at_the_end_of_a_module_rebase_mechanically()
    {
        let tmp = testkit::TempDir::new("rebase-stale-insert");
        let dir = tmp.path().to_path_buf();
        let g = diverged(&tmp, &add_test("theirs"), &add_test("ours"));
        let end = rebase(&g, "main", &Rules::standard(None));

        assert!(matches!(end, RebaseEnd::Done { mechanical: true }));
        let merged = std::fs::read_to_string(dir.join("tests.rs")).unwrap();
        assert!(merged.find("fn ours").unwrap() < merged.find("fn theirs").unwrap());
        assert_eq!(merged.matches("\n}\n").count(), 1);
    }

    #[test_id(tnp6cw3)]
    #[test]
    fn a_branch_that_edits_a_base_line_while_the_landing_ref_inserts_stays_a_real_conflict() {
        let tmp = testkit::TempDir::new("rebase-stale-edit");
        let edited = TESTS_RS.replace("fn base()", "fn renamed()");
        let landed = TESTS_RS.replace("fn base() {\n", "fn base() {\n        landed();\n");
        let g = diverged(&tmp, &edited, &landed);

        let end = rebase(&g, "main", &Rules::standard(None));

        let RebaseEnd::Conflict(files) = end else {
            panic!("expected a real conflict")
        };
        assert!(
            files[0].reason.contains("insertion union refused"),
            "{}",
            files[0].reason
        );
        assert!(files[0].quoted.contains("<<<<<<<"));
    }
}
