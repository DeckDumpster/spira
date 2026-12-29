//! Finding programs on a `PATH`.

use std::path::Path;

fn is_executable_file(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// `command -v <name>` over `path` (a colon-separated PATH string). An empty segment means the current directory, exactly as the shell resolves one.
pub fn which(path: &str, name: &str) -> Option<std::path::PathBuf> {
    path.split(':')
        .map(|dir| Path::new(if dir.is_empty() { "." } else { dir }).join(name))
        .find(|p| is_executable_file(p))
}

/// `spira_require <bin> [<bin>...]` -> `Ok(())`, or `Err` holding the diagnostic: each missing
/// program, the PATH that was searched, then where to fix it.
pub fn require(bins: &[&str], path: &str, conf_file: &str) -> Result<(), String> {
    let missing: Vec<&str> = bins
        .iter()
        .copied()
        .filter(|b| which(path, b).is_none())
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let mut msg = String::new();
    for b in &missing {
        msg.push_str(&format!("spira: required program not found on PATH: {b}\n"));
    }
    msg.push_str(&format!("spira: PATH is {path}\n"));
    msg.push_str(&format!(
        "spira: if it is installed elsewhere, set SPIRA_PATH in {conf_file}\n"
    ));
    Err(msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tsxl6fy)]
    #[test]
    fn require_names_each_missing_program_and_the_path_searched() {
        let dir = testkit::TempDir::new("spira-config-deps-require-missing");
        let path = dir.path().to_string_lossy().into_owned();
        let bins = ["spira-no-such-a", "spira-no-such-b"];
        let err = require(&bins, &path, "etc/spira/spira.toml").unwrap_err();
        for b in bins {
            assert!(err.contains(&format!("not found on PATH: {b}\n")), "{err}");
        }
        assert!(err.contains(&format!("PATH is {path}")), "{err}");
        assert!(
            err.contains("set SPIRA_PATH in etc/spira/spira.toml"),
            "{err}"
        );
    }
}
