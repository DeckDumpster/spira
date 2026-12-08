//! What `sim run` needs around a scenario: finding it by name, refusing to run beside a
//! production store, and the marked run directory it writes and removes.

use std::path::{Path, PathBuf};

/// The file a run directory carries; [`down`] removes no directory without it.
pub const MARKER: &str = ".sim-world";
/// The run directory's log of effects.
pub const EXEC_LOG: &str = "exec.log";

pub const PRODUCTION_LOCATORS: &[&str] = &[
    "SPIRA_LC_PASSWORD_FILE",
    "SPIRA_LC_SOCKET",
    "SPIRA_RUN",
    "SPIRA_DB",
    "SPIRA_TOML",
];

pub fn refuse_production(env: &dyn Fn(&str) -> Option<String>) -> Result<(), String> {
    let seen: Vec<&str> = PRODUCTION_LOCATORS
        .iter()
        .copied()
        .filter(|k| env(k).is_some_and(|v| !v.is_empty()))
        .collect();
    if seen.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "refusing to run a scenario while a production locator is set: {}; unset them (env -u {})",
            seen.join(", "),
            seen.join(" -u ")
        ))
    }
}

/// A scenario argument: a path, or a bare name of a scenario shipped under `sim/scenarios/` in
/// the harness `home`.
pub fn is_bare_name(arg: &str) -> bool {
    !arg.contains('/') && !arg.ends_with(".toml")
}

pub fn scenario_path(home: &Path, arg: &str) -> PathBuf {
    if is_bare_name(arg) {
        let shipped = home.join("sim/scenarios").join(format!("{arg}.toml"));
        if shipped.is_file() {
            return shipped;
        }
    }
    PathBuf::from(arg)
}

pub fn parse_bead_state(spec: &str) -> Result<(String, String), String> {
    match spec.split_once(':') {
        Some((b, s)) if !b.is_empty() && !s.is_empty() => Ok((b.to_string(), s.to_string())),
        _ => Err(format!("{spec:?} is not <bead>:<STATE>")),
    }
}

/// Removes a run directory, and only a directory carrying [`MARKER`].
pub fn down(dir: &Path) -> Result<(), String> {
    if !dir.join(MARKER).is_file() {
        return Err(format!("{} is not a sim run directory", dir.display()));
    }
    std::fs::remove_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t23yrch)]
    #[test]
    fn a_bare_name_is_found_under_the_home_and_a_path_is_returned_as_given() {
        let h = testkit::TempDir::new("scenario-home");
        let dir = h.path().join("sim/scenarios");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("x.toml"), "").unwrap();
        assert_eq!(scenario_path(h.path(), "x"), dir.join("x.toml"));
        assert_eq!(
            scenario_path(h.path(), "a/b.toml"),
            PathBuf::from("a/b.toml")
        );
    }

    #[test_id(tvkdivf)]
    #[test]
    fn a_run_is_refused_beside_a_production_locator_naming_each_one() {
        let e = refuse_production(&|k| {
            matches!(k, "SPIRA_TOML" | "SPIRA_LC_SOCKET").then(|| "x".to_string())
        })
        .unwrap_err();
        assert!(e.contains("env -u SPIRA_LC_SOCKET -u SPIRA_TOML"), "{e}");
        assert_eq!(refuse_production(&|_| Some(String::new())), Ok(()));
    }

    #[test_id(tl7dfd4)]
    #[test]
    fn down_removes_only_a_directory_that_carries_the_marker() {
        let t = testkit::TempDir::new("rundir-down");
        let dir = t.path().join("d");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(down(&dir).is_err() && dir.is_dir());
        std::fs::write(dir.join(MARKER), "").unwrap();
        down(&dir).unwrap();
        assert!(!dir.exists());
    }
}
