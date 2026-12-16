//! Where the reconciler family keeps its files under the run directory — one definition, so
//! the passes that write them and the detectors that read them cannot disagree.

use std::path::{Path, PathBuf};

pub fn main_health_tree(run: &Path) -> PathBuf {
    run.join("main-health-tree")
}

pub fn main_health_log(run: &Path, class: &str) -> PathBuf {
    run.join(format!("main-health-{class}.log"))
}

pub fn main_health_deny_list(run: &Path) -> PathBuf {
    run.join("main-health-deny-list")
}

/// When each main-health row was first asked and owed an answer, in one runtime life.
pub fn main_health_asked(run: &Path) -> PathBuf {
    run.join("main-health-asked.json")
}

pub fn main_health_cache(run: &Path) -> PathBuf {
    run.join("main-health-verdicts.json")
}
