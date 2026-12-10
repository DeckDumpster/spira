//! The paths a repository's gate owns, registered by the operator in `[repo.<name>] gate_owned`,
//! beside the `own` lines of the landing ref's `gate.steps`. A change to one enters a round only
//! once its own gate has passed it.

use std::path::Path;

pub const FIELD: &str = "gate_owned";

const MODE: &str = crate::gate_source::QUEUE_LOCAL;

/// Why `path` cannot be a gate-owned path, by the rules of an `own` line.
pub fn path_fault(path: &str) -> Option<String> {
    if path.is_empty() {
        return Some("is empty".into());
    }
    if path.contains(char::is_whitespace) {
        return Some("takes one path, with no whitespace in it".into());
    }
    if path.starts_with('/') || path.split('/').any(|c| c == "..") {
        return Some("must be repo-relative, with no `..`".into());
    }
    None
}

/// Whether `path` is under an owned entry: an exact one, or a directory one (ending in `/`).
pub fn owns(owned: &[String], path: &str) -> bool {
    owned.iter().any(|o| {
        if o.ends_with('/') {
            path.starts_with(o.as_str())
        } else {
            path == o
        }
    })
}

/// `registered` and `lines` together, each path once.
pub fn union(registered: &[String], lines: &[String]) -> Vec<String> {
    let mut all = registered.to_vec();
    for l in lines {
        if !all.contains(l) {
            all.push(l.clone());
        }
    }
    all
}

/// The registered list of `repo`, every path checked: a bad one is refused naming the repository
/// and the path.
pub fn validate(repo: &str, paths: &[String]) -> Result<(), String> {
    let at = format!("repo.{repo}.{FIELD}");
    for (i, p) in paths.iter().enumerate() {
        if let Some(why) = path_fault(p) {
            return Err(format!("{at}: {p:?} {why}"));
        }
        if paths[..i].contains(p) {
            return Err(format!("{at}: {p:?} is listed twice"));
        }
    }
    Ok(())
}

pub fn refusal_for_mode(repo: &str, mode: &str) -> Option<String> {
    (mode != MODE).then(|| {
        format!(
            "repo.{repo}.{FIELD}: refused on a {mode} repository: only a {MODE} repository's gate is what admits a change to a round; clear it with `spira-config repo own rm {repo}` first"
        )
    })
}

/// The list registered for `repo` in the document `spec` names; a list that cannot be read is an
/// `Err` and never an empty one.
pub fn read_in(spec: &Path, repo: &str) -> Result<Vec<String>, String> {
    let merged = crate::merge_layers(&spec.to_string_lossy())?;
    let Some(value) = merged
        .get("repo")
        .and_then(|r| r.get(repo))
        .and_then(|r| r.get(FIELD))
    else {
        return Ok(Vec::new());
    };
    let at = format!("repo.{repo}.{FIELD}");
    let paths: Vec<String> = value
        .clone()
        .try_into()
        .map_err(|e: toml::de::Error| format!("{at}: not a list of paths: {e}"))?;
    validate(repo, &paths)?;
    Ok(paths)
}

/// [`read_in`] over the configuration in force; no document is an empty list.
pub fn read(repo: &str) -> Result<Vec<String>, String> {
    match crate::discover(None) {
        None => Ok(Vec::new()),
        Some(spec) => read_in(&spec, repo),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tas9gxp)]
    #[test]
    fn a_path_is_refused_by_the_rules_of_an_own_line_naming_the_repository_and_the_path() {
        let abs = format!("{}abs", std::path::MAIN_SEPARATOR);
        for bad in ["", abs.as_str(), "../x", "a/../b", "a b"] {
            let e = validate("r", &[bad.to_string()]).unwrap_err();
            assert!(
                e.contains("repo.r.gate_owned") && e.contains(&format!("{bad:?}")),
                "{e}"
            );
        }
        let e = validate("r", &["a".into(), "a".into()]).unwrap_err();
        assert!(e.contains("\"a\"") && e.contains("twice"), "{e}");
        validate("r", &["ci/checks.toml".into(), "ci/".into()]).unwrap();
    }

    #[test_id(t642bhu)]
    #[test]
    fn a_trailing_slash_owns_a_directory_prefix_and_nothing_else_does() {
        let owned = vec!["ci/checks.toml".to_string(), "gate/".to_string()];
        assert!(owns(&owned, "ci/checks.toml"));
        assert!(owns(&owned, "gate/a/b.rs"));
        assert!(!owns(&owned, "ci/checks.toml.bak"));
        assert!(!owns(&owned, "gates/a"));
    }

    #[test_id(tcmqetf)]
    #[test]
    fn only_a_queue_local_repository_takes_a_list() {
        assert!(refusal_for_mode("r", "queue.local").is_none());
        for m in ["pr", "queue.forge", "push", "hold"] {
            assert!(
                refusal_for_mode("r", m).unwrap().contains("repo own rm r"),
                "{m}"
            );
        }
    }
}
