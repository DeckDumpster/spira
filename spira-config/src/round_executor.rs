//! `[repo.<name>] round_executor`: the adapter program that runs a repository's rounds elsewhere.

use std::path::{Path, PathBuf};

pub const FIELD: &str = "round_executor";

/// The adapter named for `repo` in the document `spec` names. Absent is `None`; a value that is
/// not an absolute path to an executable file is refused, naming the key and the path.
pub fn read_in(spec: &Path, repo: &str) -> Result<Option<PathBuf>, String> {
    let merged = crate::merge_layers(&spec.to_string_lossy())?;
    let key = format!("repo.{repo}.{FIELD}");
    let Some(value) = merged
        .get("repo")
        .and_then(|r| r.get(repo))
        .and_then(|r| r.get(FIELD))
    else {
        return Ok(None);
    };
    let Some(text) = value.as_str() else {
        return Err(format!("{key} must be a path"));
    };
    check(&key, text).map(Some)
}

/// [`read_in`] over the configuration in force; no document names no executor.
pub fn read(repo: &str) -> Result<Option<PathBuf>, String> {
    match crate::discover(None) {
        None => Ok(None),
        Some(spec) => read_in(&spec, repo),
    }
}

/// Every adapter some repository names, as written: a path that no longer resolves is still
/// that repository's.
pub fn registered() -> Result<std::collections::BTreeSet<PathBuf>, String> {
    match crate::discover(None) {
        None => Ok(Default::default()),
        Some(spec) => registered_in(&spec),
    }
}

fn registered_in(spec: &Path) -> Result<std::collections::BTreeSet<PathBuf>, String> {
    let merged = crate::merge_layers(&spec.to_string_lossy())?;
    let repos = merged.get("repo").and_then(|r| r.as_table());
    Ok(repos
        .into_iter()
        .flat_map(|t| t.values())
        .filter_map(|r| r.get(FIELD)?.as_str())
        .map(PathBuf::from)
        .collect())
}

fn check(key: &str, text: &str) -> Result<PathBuf, String> {
    use std::os::unix::fs::PermissionsExt;
    let path = PathBuf::from(text);
    if !path.is_absolute() {
        return Err(format!("{key} = {text:?} is not an absolute path"));
    }
    match std::fs::metadata(&path) {
        Err(e) => Err(format!("{key} = {text:?}: {e}")),
        Ok(m) if !m.is_file() || m.permissions().mode() & 0o111 == 0 => {
            Err(format!("{key} = {text:?} is not an executable file"))
        }
        Ok(_) => Ok(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(dir: &testkit::TempDir, executor: Option<&str>) -> PathBuf {
        let line = executor
            .map(|e| format!("round_executor = {e:?}\n"))
            .unwrap_or_default();
        let p = dir.path().join("spira.toml");
        std::fs::write(
            &p,
            format!(
                "[spira]\nid_prefix = \"sp\"\n[repo.r]\npath = \"/p\"\nmode = \"push\"\n{line}"
            ),
        )
        .unwrap();
        p
    }

    #[test_id(t8c3qrn)]
    #[test]
    fn an_absent_key_names_no_executor() {
        let dir = testkit::TempDir::new("rexec-absent");
        assert_eq!(read_in(&doc(&dir, None), "r").unwrap(), None);
        assert_eq!(read_in(&doc(&dir, None), "other").unwrap(), None);
    }

    #[test_id(tr54nxo)]
    #[test]
    fn a_relative_missing_or_unexecutable_path_is_refused_by_name() {
        let dir = testkit::TempDir::new("rexec-bad");
        let plain = dir.path().join("plain");
        std::fs::write(&plain, "x").unwrap();
        let gone = dir.path().join("gone");
        for bad in [
            "adapter.sh",
            gone.to_str().unwrap(),
            plain.to_str().unwrap(),
        ] {
            let e = read_in(&doc(&dir, Some(bad)), "r").unwrap_err();
            assert!(
                e.contains("repo.r.round_executor") && e.contains(bad),
                "{e}"
            );
        }
    }

    #[test_id(tvmqfs0)]
    #[test]
    fn the_registered_adapters_include_one_that_no_longer_resolves() {
        let dir = testkit::TempDir::new("rexec-all");
        let spec = doc(&dir, Some("adapters/gone"));
        assert_eq!(
            registered_in(&spec).unwrap(),
            std::collections::BTreeSet::from([PathBuf::from("adapters/gone")])
        );
        assert!(registered_in(&doc(&dir, None)).unwrap().is_empty());
    }

    #[test_id(tfm9mf1)]
    #[test]
    fn an_executable_absolute_path_is_the_executor() {
        let dir = testkit::TempDir::new("rexec-ok");
        let exe = dir.path().join("adapter");
        testkit::write_exe(&exe, "#!/bin/sh\n");
        assert_eq!(
            read_in(&doc(&dir, Some(exe.to_str().unwrap())), "r").unwrap(),
            Some(exe)
        );
    }
}
