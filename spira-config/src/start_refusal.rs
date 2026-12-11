//! A dwarf's refusal to start for a cause that stays until someone changes its input, as a typed
//! record under `<run>/start-refusals/`. The scheduler reads the records, never the dwarf's log.

use std::path::{Path, PathBuf};
pub use unit_model::refusal::{Kind, Refusal};

fn file_name(r: &Refusal) -> String {
    let safe: String = r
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
    match r.kind {
        Kind::Repo => format!("{}.{safe}.json", r.kind.slug()),
        _ => format!("{}.{}.{safe}.json", r.rune, r.kind.slug()),
    }
}

/// Whether the input of `r` still refuses. `repo_resolves` answers for a repository name.
pub fn holds(r: &Refusal, repo_resolves: &dyn Fn(&str) -> bool) -> bool {
    match r.kind {
        Kind::SignIn => crate::claude_signin::check(Path::new(&r.input)).is_err(),
        Kind::Agent => !agent_present(&r.input),
        Kind::Repo => !repo_resolves(&r.input),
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
    let path = d.join(file_name(r));
    let fresh = !path.exists();
    let tmp = d.join(format!(".{}.{}", file_name(r), std::process::id()));
    std::fs::write(&tmp, serde_json::to_string(r).unwrap_or_default())?;
    std::fs::rename(&tmp, &path)?;
    Ok(fresh)
}

pub fn clear(run: &Path, r: &Refusal) {
    let _ = std::fs::remove_file(dir(run).join(file_name(r)));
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
            let stands = holds(r, repo_resolves);
            if !stands {
                clear(run, r);
            }
            stands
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
        let gone = refusal(
            Kind::Agent,
            &run.path().join("agent-bin").display().to_string(),
        );
        let here = refusal(Kind::Repo, "ghost");
        record(run.path(), &gone).unwrap();
        record(run.path(), &here).unwrap();
        let repo_resolves = |name: &str| name == "ghost";
        assert_eq!(standing(run.path(), &repo_resolves), vec![gone.clone()]);
        assert_eq!(read_all(run.path()), vec![gone]);
    }
}
