//! Removes what the retired Ops persona left on a box: a session still running, and the copies of
//! its rune an operator's own directories hold (the release's own tree simply no longer ships it).

use std::path::{Path, PathBuf};

use crate::systemctl::Systemctl;

/// The scheduler's transient units for the retired task, one per run.
const SESSION_UNITS: &str = "spira-run-persona.ops-*.service";
const RUNE_FILES: [&str; 2] = ["ops.rune", "ops.md"];

/// The files that were present in one of `dirs` and are now gone.
pub fn remove(systemctl: &dyn Systemctl, dirs: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    // best-effort: a pattern that matches no unit is refused
    let _ = systemctl.kill(SESSION_UNITS);
    let mut removed = Vec::new();
    for p in dirs
        .iter()
        .filter(|d| !d.as_os_str().is_empty())
        .flat_map(|d| RUNE_FILES.map(|f| d.join(f)))
    {
        match std::fs::remove_file(&p) {
            Ok(()) => removed.push(p),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("cannot remove the retired {}: {e}", p.display())),
        }
    }
    Ok(removed)
}

/// The directories an install reads runes from.
pub fn rune_dirs() -> Vec<PathBuf> {
    ["SPIRA_RUNES_DIR", "SPIRA_RUNES_OVERLAY"]
        .iter()
        .filter_map(|k| crate::bootstrap::declared(k))
        .map(|d| Path::new(&d).to_path_buf())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::systemctl::FakeSystemctl;

    #[test_id(ty3czc6)]
    #[test]
    fn the_retired_rune_files_and_session_go_and_every_other_rune_stays() {
        let d = testkit::TempDir::new("retired-persona");
        for f in ["ops.rune", "ops.md", "builder.md"] {
            std::fs::write(d.join(f), "x").unwrap();
        }
        let sc = FakeSystemctl::default();
        let dirs = [d.path().to_path_buf(), PathBuf::new()];
        assert_eq!(remove(&sc, &dirs).unwrap().len(), 2);
        assert!(d.join("builder.md").exists() && !d.join("ops.md").exists());
        assert!(remove(&sc, &dirs).unwrap().is_empty());
    }
}
