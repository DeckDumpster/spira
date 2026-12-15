//! The git operations the release producer needs, behind a trait so activation's hotfix
//! rule is tested without a repository.

use spira_config::bounded::Counted as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use spira_config::bounded::CALL_TIMEOUT_SECS;

/// What a bounded git read was asked.
#[derive(Clone, Copy)]
enum Read<'a> {
    Commit(&'a str),
    Ancestry(&'a str, &'a str),
}

/// The error text for a read that did not give its answer. Only a silent exit 1 is `--quiet`
/// git saying the object is missing; any other failure says nothing about the object.
fn read_error(read: Read, repo: &Path, out: &Output) -> String {
    let (asked, missing) = match read {
        Read::Commit(rev) => (
            format!("rev-parse {rev}^{{commit}}"),
            Some((rev, "is not a commit in")),
        ),
        Read::Ancestry(a, b) => (format!("merge-base --is-ancestor {a} {b}"), None),
    };
    let repo = repo.display();
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stderr = stderr.trim();
    let said = if stderr.is_empty() {
        String::new()
    } else {
        format!(": {stderr}")
    };
    match (out.status.code(), missing) {
        (Some(1), Some((what, says))) if stderr.is_empty() => format!("{what} {says} {repo}"),
        (Some(0), _) => format!(
            "git {asked} in {repo} exited 0 but printed no object id: {:?}",
            String::from_utf8_lossy(&out.stdout).trim()
        ),
        (Some(124), _) => {
            format!("git {asked} in {repo} was cut at its {CALL_TIMEOUT_SECS} s deadline")
        }
        (Some(126 | 127), _) => {
            format!(
                "git could not be started or is not executable: git {asked} in {repo} ({}){said}",
                out.status
            )
        }
        _ => format!("git {asked} failed in {repo} ({}){said}", out.status),
    }
}

pub trait Git {
    /// `<rev>` in `repo` as a full sha.
    fn resolve(&self, repo: &Path, rev: &str) -> Result<String, String>;
    /// Extract the tree of `sha` into the existing, empty directory `into`.
    fn archive(&self, repo: &Path, sha: &str, into: &Path) -> Result<(), String>;
    /// Whether `ancestor` is an ancestor of (or equal to) `of`.
    fn is_ancestor(&self, repo: &Path, ancestor: &str, of: &str) -> Result<bool, String>;
    /// The tree id of commit `sha` in `repo`.
    fn tree_id(&self, repo: &Path, sha: &str) -> Result<String, String>;
    /// The tree id git would give the files under `dir`: every path with its content, kind and
    /// executable bit, and no filter or attribute applied.
    fn tree_of_dir(&self, dir: &Path) -> Result<String, String>;
}

pub struct RealGit;

impl Git for RealGit {
    fn resolve(&self, repo: &Path, rev: &str) -> Result<String, String> {
        let out = spira_config::bounded::bounded("git")
            .arg("-C")
            .arg(repo)
            .args(["rev-parse", "--verify", "--quiet"])
            .arg(format!("{rev}^{{commit}}"))
            .output()
            .map_err(|e| format!("cannot run git: {e}"))?;
        let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !out.status.success() || !crate::is_sha(&sha) {
            return Err(read_error(Read::Commit(rev), repo, &out));
        }
        Ok(sha)
    }

    fn archive(&self, repo: &Path, sha: &str, into: &Path) -> Result<(), String> {
        // batch-job: git history or network operation, as long as the repository is large
        let mut git = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["archive", "--format=tar", sha])
            .stdout(Stdio::piped())
            .counted()
            .spawn()
            .map_err(|e| format!("cannot run git archive: {e}"))?;
        let stdout = git.stdout.take().ok_or("git archive: no stdout")?;
        // batch-job: tar runs for as long as its work does
        let tar = Command::new("tar")
            .arg("-x")
            .arg("-C")
            .arg(into)
            .stdin(stdout)
            .counted()
            .status();
        let g = git.wait().map_err(|e| format!("git archive: {e}"))?;
        let t = tar.map_err(|e| format!("cannot run tar: {e}"))?;
        if !g.success() {
            return Err(format!("git archive {sha} failed ({g})"));
        }
        if !t.success() {
            return Err(format!("tar -x of {sha} failed ({t})"));
        }
        Ok(())
    }

    fn is_ancestor(&self, repo: &Path, ancestor: &str, of: &str) -> Result<bool, String> {
        let out = spira_config::bounded::bounded("git")
            .arg("-C")
            .arg(repo)
            .args(["merge-base", "--is-ancestor", ancestor, of])
            .output()
            .map_err(|e| format!("cannot run git: {e}"))?;
        match out.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(read_error(Read::Ancestry(ancestor, of), repo, &out)),
        }
    }

    fn tree_id(&self, repo: &Path, sha: &str) -> Result<String, String> {
        let out = spira_config::bounded::bounded("git")
            .arg("-C")
            .arg(repo)
            .args(["rev-parse", "--verify", "--quiet"])
            .arg(format!("{sha}^{{tree}}"))
            .output()
            .map_err(|e| format!("cannot run git: {e}"))?;
        let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !out.status.success() || !crate::is_sha(&id) {
            return Err(read_error(Read::Commit(sha), repo, &out));
        }
        Ok(id)
    }

    fn tree_of_dir(&self, dir: &Path) -> Result<String, String> {
        tree_of_dir(dir)
    }
}

/// Blob ids come from `git hash-object --no-filters`, the entries go into a throwaway index and
/// `write-tree --missing-ok` names the tree, so nothing is written to any repository.
fn tree_of_dir(dir: &Path) -> Result<String, String> {
    use crate::fsutil::{self, Node};
    let scratch = tree_scratch()?;
    let result = (|| {
        let git_dir = scratch.join("git");
        run_git(&scratch, &git_dir, None, &["init", "--bare", "-q"], b"")?;
        let mut files = Vec::new();
        let mut entries = Vec::new();
        for (rel, node) in fsutil::walk(dir)? {
            if rel.contains('\n') {
                return Err(format!("{rel:?}: a path with a newline cannot be hashed"));
            }
            match node {
                Node::Dir => {}
                Node::File => files.push(rel),
                Node::Link(target) => {
                    let id = run_git(
                        &scratch,
                        &git_dir,
                        None,
                        &["hash-object", "--no-filters", "--stdin"],
                        target.as_bytes(),
                    )?;
                    entries.push(format!("120000 {} \t{rel}\n", id.trim()));
                }
            }
        }
        let listed: String = files.iter().map(|f| format!("{f}\n")).collect();
        let ids = run_git(
            dir,
            &git_dir,
            None,
            &["hash-object", "--no-filters", "--stdin-paths"],
            listed.as_bytes(),
        )?;
        let ids: Vec<&str> = ids.lines().collect();
        if ids.len() != files.len() {
            return Err(format!(
                "git hash-object named {} blobs for {} files",
                ids.len(),
                files.len()
            ));
        }
        for (rel, id) in files.iter().zip(ids) {
            let mode = if fsutil::is_executable(&dir.join(rel)) {
                "100755"
            } else {
                "100644"
            };
            entries.push(format!("{mode} {id}\t{rel}\n"));
        }
        let index = scratch.join("index");
        run_git(
            &scratch,
            &git_dir,
            Some(&index),
            &["update-index", "--add", "--index-info"],
            entries.concat().as_bytes(),
        )?;
        let id = run_git(
            &scratch,
            &git_dir,
            Some(&index),
            &["write-tree", "--missing-ok"],
            b"",
        )?;
        Ok(id.trim().to_string())
    })();
    let _ = std::fs::remove_dir_all(&scratch);
    result
}

fn tree_scratch() -> Result<std::path::PathBuf, String> {
    let scratch = std::env::temp_dir().join(format!("release-tree-id-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;
    Ok(scratch)
}

fn run_git(
    cwd: &Path,
    git_dir: &Path,
    index: Option<&Path>,
    args: &[&str],
    stdin: &[u8],
) -> Result<String, String> {
    use std::io::Write;
    // batch-job: git reads every file of one tree, as long as the tree takes
    let mut cmd = Command::new("git");
    cmd.current_dir(cwd)
        .env("GIT_DIR", git_dir)
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(index) = index {
        cmd.env("GIT_INDEX_FILE", index);
    }
    let mut child = cmd
        .counted()
        .spawn()
        .map_err(|e| format!("cannot run git {}: {e}", args[0]))?;
    let mut input = child.stdin.take().ok_or("git: no stdin")?;
    let bytes = stdin.to_vec();
    let feed = std::thread::spawn(move || input.write_all(&bytes));
    let out = child
        .wait_with_output()
        .map_err(|e| format!("git {}: {e}", args[0]))?;
    let _ = feed.join();
    if !out.status.success() {
        return Err(format!(
            "git {} failed ({}): {}",
            args[0],
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    const REPO: &str = "round-work";
    const SHA: &str = "f5d2a356fef6493027202a851cc3bd369eea35e6";
    const FATAL: &str = "fatal: not a git repository (or any of the parent directories): .git";

    fn said(read: Read, code: i32, stdout: &str, stderr: &str) -> String {
        let out = Output {
            status: ExitStatus::from_raw(code << 8),
            stdout: stdout.into(),
            stderr: stderr.into(),
        };
        read_error(read, Path::new(REPO), &out)
    }

    #[test_id(tds9a0d)]
    #[test]
    fn a_failing_git_is_reported_with_its_status_and_stderr() {
        let m = said(Read::Commit(SHA), 128, "", &format!("{FATAL}\n"));
        assert!(m.contains("128") && m.ends_with(FATAL), "{m}");
        assert!(!m.contains("is not a commit"), "{m}");
    }

    #[test_id(t1b4mh9)]
    #[test]
    fn a_deadline_kill_is_called_a_deadline() {
        for read in [Read::Commit(SHA), Read::Ancestry("aaa", "bbb")] {
            let m = said(read, 124, "", "");
            assert!(m.ends_with("was cut at its 5 s deadline"), "{m}");
            assert!(!m.contains("is not a commit"), "{m}");
        }
    }

    #[test_id(trzpojo)]
    #[test]
    fn only_a_silent_exit_1_says_the_object_is_missing() {
        assert_eq!(
            said(Read::Commit(SHA), 1, "", ""),
            format!("{SHA} is not a commit in {REPO}")
        );
        let m = said(Read::Commit(SHA), 1, "", "error: object file is empty");
        assert!(
            m.contains("object file is empty") && !m.contains("is not a commit"),
            "{m}"
        );
    }

    #[test_id(ttf3o12)]
    #[test]
    fn a_git_that_cannot_be_run_is_reported_as_not_started() {
        for code in [126, 127] {
            let m = said(Read::Commit(SHA), code, "", "");
            assert!(
                m.starts_with("git could not be started or is not executable"),
                "{m}"
            );
        }
    }

    #[test_id(tpil4vl)]
    #[test]
    fn an_exit_0_without_an_id_quotes_what_git_printed() {
        let m = said(Read::Commit(SHA), 0, "warning: odd\n", "");
        assert!(
            m.contains("exited 0") && m.contains("\"warning: odd\""),
            "{m}"
        );
    }
}
