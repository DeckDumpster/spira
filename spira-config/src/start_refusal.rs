//! A dwarf's refusal to start for a cause that stays until someone changes its input, as a typed
//! record under `<run>/start-refusals/`. The scheduler reads the records, never the dwarf's log.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// The rune's sign-in directory holds no Claude sign-in; the input is the directory.
    SignIn,
    /// There is no agent program at the configured path; the input is the path.
    Agent,
    /// The registry resolves the repository to no checkout; the input is the repository name.
    Repo,
}

impl Kind {
    fn slug(self) -> &'static str {
        match self {
            Kind::SignIn => "sign_in",
            Kind::Agent => "agent",
            Kind::Repo => "repo",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Refusal {
    pub kind: Kind,
    pub rune: String,
    /// What changing would end the refusal: the directory, the program path or the repository name.
    pub input: String,
    /// The refusal's full line, fix included.
    pub text: String,
}

impl Refusal {
    fn file_name(&self) -> String {
        let safe: String = self
            .input
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '.') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        format!("{}.{}.{safe}.json", self.rune, self.kind.slug())
    }

    /// Whether the input still refuses. `repo_resolves` answers for a repository name.
    pub fn standing(&self, repo_resolves: &dyn Fn(&str) -> bool) -> bool {
        match self.kind {
            Kind::SignIn => crate::claude_signin::check(Path::new(&self.input)).is_err(),
            Kind::Agent => !agent_present(&self.input),
            Kind::Repo => !repo_resolves(&self.input),
        }
    }
}

/// Whether `program` names an executable: by its path when it has a `/`, else on `PATH`.
pub fn agent_present(program: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let runs = |p: &Path| {
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if program.contains('/') {
        return runs(Path::new(program));
    }
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|d| runs(&d.join(program))))
}

pub fn dir(run: &Path) -> PathBuf {
    run.join("start-refusals")
}

/// Records `r`; `true` when no record of it stood.
pub fn record(run: &Path, r: &Refusal) -> std::io::Result<bool> {
    let d = dir(run);
    std::fs::create_dir_all(&d)?;
    let path = d.join(r.file_name());
    let fresh = !path.exists();
    let tmp = d.join(format!(".{}.{}", r.file_name(), std::process::id()));
    std::fs::write(&tmp, serde_json::to_string(r).unwrap_or_default())?;
    std::fs::rename(&tmp, &path)?;
    Ok(fresh)
}

pub fn clear(run: &Path, r: &Refusal) {
    let _ = std::fs::remove_file(dir(run).join(r.file_name()));
}

/// Every record, in order.
pub fn read_all(run: &Path) -> Vec<Refusal> {
    let mut all: Vec<Refusal> = std::fs::read_dir(dir(run))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".json"))
        .filter_map(|e| serde_json::from_str(&std::fs::read_to_string(e.path()).ok()?).ok())
        .collect();
    all.sort();
    all
}

/// The records whose input still refuses; one whose input has changed is deleted, so the next
/// refusal of it is a new episode.
pub fn standing(run: &Path, repo_resolves: &dyn Fn(&str) -> bool) -> Vec<Refusal> {
    read_all(run)
        .into_iter()
        .filter(|r| {
            let holds = r.standing(repo_resolves);
            if !holds {
                clear(run, r);
            }
            holds
        })
        .collect()
}

/// The repositories a standing repo refusal names, for the claim to leave out.
pub fn refused_repos(run: &Path) -> Vec<String> {
    let mut v: Vec<String> = read_all(run)
        .into_iter()
        .filter(|r| r.kind == Kind::Repo)
        .map(|r| r.input)
        .collect();
    v.dedup();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal(kind: Kind, input: &str) -> Refusal {
        Refusal {
            kind,
            rune: "builder".into(),
            input: input.into(),
            text: "refused; fix it".into(),
        }
    }

    #[test_id(tfko282)]
    #[test]
    fn a_recorded_refusal_reads_back_and_is_new_only_the_first_time() {
        let run = testkit::TempDir::new("start-refusal");
        let r = refusal(Kind::Repo, "ghost/x");
        assert!(record(run.path(), &r).unwrap());
        assert!(!record(run.path(), &r).unwrap());
        assert_eq!(read_all(run.path()), vec![r]);
    }

    #[test_id(tsluufq)]
    #[test]
    fn a_refusal_whose_input_has_changed_is_deleted_and_one_that_stands_is_kept() {
        let run = testkit::TempDir::new("start-refusal-standing");
        let gone = refusal(Kind::Agent, "/nonexistent/agent-bin");
        let here = refusal(Kind::Repo, "ghost");
        record(run.path(), &gone).unwrap();
        record(run.path(), &here).unwrap();
        let repo_resolves = |name: &str| name == "ghost";
        assert_eq!(standing(run.path(), &repo_resolves), vec![gone.clone()]);
        assert_eq!(read_all(run.path()), vec![gone]);
    }
}
