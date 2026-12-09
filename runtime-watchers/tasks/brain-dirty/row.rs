use std::marker::PhantomData;

use task_kernel::{Duty, Period, Reads, Settings, Task};

use crate::*;
use std::path::{Path, PathBuf};
use task_kernel::dirs::{dirs_to_depth, repo_map_files, subdirs};
use task_kernel::topics::{HEARS_STOPS, HEARS_WORLD, LAND_REF_TOPICS, PUBLISH_REF_TOPICS, SPIRA_BRANCH_TOPICS};
use crate::rows::design_dirs;

use super::*;

pub struct TaskRow<S, E>(PhantomData<(S, E)>);

impl<S: Config, E: Host> TaskRow<S, E> {
    pub const TASK: Task<S, E> =         Task {
            name: NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[],
            boot: boot,
            cadence_ms: |s| s.watchers().tasks.brain_dirty.interval_ms,
            files: brain_files::<S>,
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            wake: task_kernel::wake::keep,
            effects: &[READ, WATCH_PUBLISH],
            runners: &[(READ, |e, _, s| e.wiki_dirty(s))],
            keys: &[&["SPIRA_RUNTIME_BRAIN_DIRTY_SECS", "SPIRA_BRAIN_DIRTY_AGE"]],
            build: |s| registration(s.watchers().tasks.brain_dirty.clone()),
        };
}

pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("source-disk.wiki.dirty", Git),
    ]
};

/// Every directory under `root`, `root` first, outside any `.git`; empty when `root` is not a directory.
fn dirs_under(root: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    let mut todo = vec![root.to_path_buf()];
    while let Some(dir) = todo.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        todo.extend(
            entries
                .flatten()
                .filter(|e| e.file_name() != ".git" && e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path()),
        );
        out.push(dir);
    }
    out.sort();
    out
}

/// The brain checkout: every directory outside `.git`, and the two files a commit or an add moves.
fn brain_files<S: Config>(s: &S) -> Vec<PathBuf> {
    if s.wiki().as_os_str().is_empty() {
        return vec![];
    }
    let mut files = dirs_under(s.wiki());
    files.extend(["HEAD", "index"].map(|f| s.wiki().join(".git").join(f)));
    files
}
