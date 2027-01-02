//! The toolchain a boxed session builds in, as its host side hands it to the session's checks.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Toolbox {
    /// Host directories, mounted read-only where they are on the host.
    pub dirs: Vec<PathBuf>,
    /// A host directory and where it is mounted read-only.
    pub mounts: Vec<(PathBuf, String)>,
    pub env: Vec<(String, String)>,
    /// The host's cargo home, whose registry and git caches `mounts` hands on and supplied crates go into.
    #[serde(default)]
    pub cargo_home: PathBuf,
}

impl Toolbox {
    /// The toolbox `raw` names; `None` when it is unset or empty.
    pub fn parse(raw: Option<&str>) -> Result<Option<Toolbox>, String> {
        match raw.filter(|r| !r.is_empty()) {
            None => Ok(None),
            Some(r) => serde_json::from_str(r)
                .map(Some)
                .map_err(|e| format!("the box's toolbox does not parse: {e}")),
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Every read-only mount: (host path, container path).
    pub fn ro_mounts(&self) -> Vec<(PathBuf, String)> {
        self.dirs
            .iter()
            .map(|d| (d.clone(), d.display().to_string()))
            .chain(self.mounts.iter().cloned())
            .collect()
    }
}

/// Where `deps-lint` keeps its sources' answers, outside the tree. Not a config key: the gate
/// lints under a fixture config, whose paths do not exist.
pub fn kept_lint_answers() -> Option<PathBuf> {
    let set = |k| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    set("XDG_CACHE_HOME")
        .or_else(|| set("HOME").map(|h| h.join(".cache")))
        .map(|c| c.join("spira-lint/deps-lint"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    #[test_id(tqdyiqy)]
    #[test]
    fn a_toolbox_survives_the_environment_and_unset_is_none() {
        let t = Toolbox {
            dirs: vec!["a".into()],
            mounts: vec![("r".into(), "cargo/registry".into())],
            env: vec![("PATH".into(), "a/bin".into())],
            cargo_home: "c".into(),
        };
        assert_eq!(Toolbox::parse(Some(&t.to_json())).unwrap(), Some(t.clone()));
        assert_eq!(Toolbox::parse(Some("")).unwrap(), None);
        assert_eq!(Toolbox::parse(None).unwrap(), None);
        assert!(Toolbox::parse(Some("{")).is_err());
        assert_eq!(t.ro_mounts()[0], ("a".into(), "a".to_string()));
    }
}
