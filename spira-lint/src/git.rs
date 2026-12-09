//! What git answered, told apart from a git that could not answer. Only an answer may be
//! judged; anything else refuses with [`COULD_NOT_ANSWER`] and git's own words.

use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::Output;

use crate::LintError;

/// The gate's "could not run" status: a harness fault, never a red.
pub const COULD_NOT_ANSWER: u8 = 75;

const NOT_A_WORK_TREE: &[&str] = &["not a git repository", "must be run in a work tree"];

/// `fatal:` lines that say the object or path asked for is not there.
const NO_SUCH_OBJECT: &[&str] = &[
    "does not exist in",
    "exists on disk, but not in",
    "invalid object name",
    "Not a valid object name",
    "bad revision",
    "unknown revision",
];

/// One git call that produced no data.
pub struct Failed {
    command: String,
    deadline: Option<&'static str>,
    ran: io::Result<Output>,
}

impl Failed {
    /// `ran`'s stdout, or the failure; `deadline` is the seconds after which the caller kills it.
    pub fn check(
        args: &[&str],
        deadline: Option<&'static str>,
        ran: io::Result<Output>,
    ) -> Result<Vec<u8>, Failed> {
        match ran {
            Ok(o) if o.status.success() => Ok(o.stdout),
            ran => Err(Failed {
                command: format!("git {}", args.join(" ")),
                deadline,
                ran,
            }),
        }
    }

    fn stderr(&self) -> String {
        self.ran.as_ref().map_or_else(
            |_| String::new(),
            |o| String::from_utf8_lossy(&o.stderr).trim_end().to_string(),
        )
    }

    fn fatal_saying(&self, phrases: &[&str]) -> bool {
        let fatal = matches!(&self.ran, Ok(o) if o.status.code() == Some(128));
        fatal && phrases.iter().any(|p| self.stderr().contains(p))
    }

    /// git ran and said this directory is not in a work tree.
    pub fn says_no_work_tree(&self) -> bool {
        self.fatal_saying(NOT_A_WORK_TREE)
    }

    /// git ran and answered a read of history with "no": a quiet exit 1, or a missing object.
    pub fn says_no(&self) -> bool {
        let quiet =
            matches!(&self.ran, Ok(o) if o.status.code() == Some(1)) && self.stderr().is_empty();
        quiet || self.fatal_saying(NO_SUCH_OBJECT)
    }

    /// `git <args>: <stderr>`, the form a rule reads an answered "no" in.
    pub fn brief(&self) -> String {
        format!("{}: {}", self.command, self.stderr().trim())
    }

    /// The command, git's exit status and its stderr verbatim.
    pub fn report(&self) -> String {
        let status = match &self.ran {
            Err(e) => format!("no exit status, it could not be started: {e}"),
            Ok(o) => match (o.status.code(), self.deadline) {
                (Some(124), Some(secs)) => {
                    format!("exit status 124, killed at its {secs}s deadline")
                }
                (Some(c @ (126 | 127)), _) => format!("exit status {c}, it could not be started"),
                (Some(c), _) => format!("exit status {c}"),
                (None, _) => format!(
                    "no exit status, killed by signal {}",
                    o.status.signal().unwrap_or(0)
                ),
            },
        };
        let stderr = self.stderr();
        let stderr = if stderr.is_empty() {
            "stderr: (empty)".to_string()
        } else {
            format!("stderr:\n{stderr}")
        };
        format!(
            "git could not answer `{}`: {status}\n{stderr}",
            self.command
        )
    }
}

const SHOW_TOPLEVEL: &[&str] = &["rev-parse", "--show-toplevel"];

/// The work tree holding the current directory, as `run` (git, under the call deadline) says.
pub fn work_tree_root(
    run: impl FnOnce(&[&str]) -> io::Result<Output>,
) -> Result<PathBuf, LintError> {
    let deadline = Some(spira_config::bounded::CALL_TIMEOUT_SECS);
    match Failed::check(SHOW_TOPLEVEL, deadline, run(SHOW_TOPLEVEL)) {
        Ok(out) => Ok(PathBuf::from(String::from_utf8_lossy(&out).trim())),
        Err(f) if f.says_no_work_tree() => Err(LintError::NotARepo(format!(
            "not inside a git work tree and no --root given\n{}",
            f.stderr()
        ))),
        Err(f) => Err(LintError::GitSilent(f.report())),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{judge, DiffScope, Entry, Finding, Rule, Tree};
    use std::path::Path;
    use std::process::ExitStatus;

    pub(crate) fn exited(code: i32, stderr: &str) -> io::Result<Output> {
        Ok(Output {
            status: ExitStatus::from_raw(code << 8),
            stdout: Vec::new(),
            stderr: stderr.as_bytes().to_vec(),
        })
    }

    type Ran = fn() -> io::Result<Output>;

    /// Each way git can fail to answer, with what the refusal must carry.
    const SILENT: &[(Ran, &str, &str)] = &[
        (
            || Err(io::Error::other("Resource temporarily unavailable")),
            "could not be started",
            "Resource temporarily unavailable",
        ),
        (|| exited(127, ""), "exit status 127", "stderr: (empty)"),
        (
            || exited(124, "warning: slow disk\n"),
            "exit status 124, killed at its",
            "warning: slow disk",
        ),
        (
            || exited(128, "fatal: unable to read tree\n"),
            "exit status 128",
            "fatal: unable to read tree",
        ),
        (
            || exited(1, "error: could not read the index\n"),
            "exit status 1",
            "error: could not read the index",
        ),
    ];

    const NOT_A_REPO: &str =
        "fatal: not a git repository (or any of the parent directories): .git\n";

    #[test_id(t02ish8)]
    #[test]
    fn a_git_that_cannot_say_where_the_work_tree_is_refuses_75_with_its_status_and_stderr() {
        for (ran, status, stderr) in SILENT {
            let e = work_tree_root(|_| ran()).unwrap_err();
            let said = e.to_string();
            assert_eq!(e.exit_code(3), COULD_NOT_ANSWER, "{said}");
            for want in ["git rev-parse --show-toplevel", status, stderr] {
                assert!(said.contains(want), "{want:?} not in {said}");
            }
            assert!(!said.contains("not inside a git work tree"), "{said}");
        }
    }

    #[test_id(tcpichm)]
    #[test]
    fn gits_own_not_a_repository_answer_stays_exit_3_with_the_work_tree_message() {
        let e = work_tree_root(|_| exited(128, NOT_A_REPO)).unwrap_err();
        assert_eq!(e.exit_code(3), 3);
        assert!(
            e.to_string()
                .starts_with("not inside a git work tree and no --root given"),
            "{e}"
        );
        assert!(e.to_string().contains(NOT_A_REPO.trim_end()), "{e}");
    }

    #[test_id(tkdvwf6)]
    #[test]
    fn a_tree_that_cannot_be_listed_refuses_75_with_gits_stderr() {
        for (ran, status, stderr) in SILENT {
            let Err(e) = Tree::walk(Path::new("tree"), |_| ran()) else {
                panic!("a walk with no listing passed")
            };
            let said = e.to_string();
            assert_eq!(e.exit_code(4), COULD_NOT_ANSWER, "{said}");
            let status = status.trim_end_matches(", killed at its");
            for want in ["git ls-files -z", status, stderr] {
                assert!(said.contains(want), "{want:?} not in {said}");
            }
        }
        let Err(e) = Tree::walk(Path::new("tree"), |_| exited(128, NOT_A_REPO)) else {
            panic!("a walk of no repository passed")
        };
        assert_eq!(e.exit_code(4), 4, "{e}");
        assert!(
            e.to_string().contains("tree is not a git repository"),
            "{e}"
        );
    }

    #[test_id(trvcoby)]
    #[test]
    fn a_rules_git_read_that_gets_no_answer_is_kept_as_a_fault_and_a_no_is_not() {
        let answered: &[Ran] = &[
            || exited(1, ""),
            || exited(128, "fatal: path 'a' does not exist in 'HEAD'\n"),
        ];
        for ran in answered {
            let t = Tree::from_paths(Path::new("tree"), ["a"], [""; 0])
                .with_git_run(Box::new(|_| ran()));
            assert!(t.git(&["show", "HEAD:a"]).is_err());
            assert_eq!(t.git_fault(), None);
        }
        for (ran, _, stderr) in SILENT {
            let t = Tree::from_paths(Path::new("tree"), ["a"], [""; 0])
                .with_git_run(Box::new(|_| ran()));
            assert_eq!(t.show("HEAD", "a"), None);
            let fault = t.git_fault().expect("a swallowed failure is still kept");
            assert!(
                fault.contains("git show HEAD:a") && fault.contains(stderr),
                "{fault}"
            );
        }
    }

    struct SwallowsTheRead;
    impl Rule for SwallowsTheRead {
        fn name(&self) -> &'static str {
            "swallows"
        }
        fn hint(&self) -> &'static str {
            "Read the tree through the git door."
        }
        fn applies_to(&self, _: &Entry) -> bool {
            true
        }
        fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
            let _ = tree.show("HEAD", "a");
            Ok(Vec::new())
        }
    }

    #[test_id(tmwh8i3)]
    #[test]
    fn a_verdict_reached_over_a_silent_git_is_refused_75_not_reported_clean() {
        let tree = |ran: Ran| {
            Tree::from_paths(Path::new("tree"), ["a"], [""; 0])
                .with_base(Some("main".into()))
                .with_git_run(Box::new(move |_| ran()))
        };
        let rules: Vec<Box<dyn Rule>> = vec![Box::new(SwallowsTheRead)];
        assert!(judge(&tree(|| exited(1, "")), &rules).is_ok());
        let silent: Ran = || exited(128, "fatal: unable to read tree\n");
        let Err(e) = judge(&tree(silent), &rules) else {
            panic!("a rule that swallowed a failed read passed")
        };
        assert_eq!(e.exit_code(3), COULD_NOT_ANSWER, "{e}");
        let Err(e) = DiffScope::from_tree(&tree(silent)) else {
            panic!("a diff scope read from a silent git")
        };
        assert_eq!(e.exit_code(3), COULD_NOT_ANSWER, "{e}");
    }
}
