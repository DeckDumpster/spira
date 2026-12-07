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

pub fn main_health_cache(run: &Path) -> PathBuf {
    run.join("main-health-verdicts.json")
}

pub fn flow_state(run: &Path) -> PathBuf {
    run.join("reconciler-flow-state.json")
}

pub fn flow_alerted(run: &Path) -> PathBuf {
    run.join("reconciler-flow-alerted.json")
}

