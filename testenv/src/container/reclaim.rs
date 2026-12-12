//! What a killed image build leaves: its stage under the scratch root and the working
//! containers buildah held for it. The next cold build removes both before it stages.

use super::{sv, Driver, Io};
use std::collections::BTreeSet;
use std::path::Path;

const STAGE_PREFIX: &str = "image-build-";
/// Held by the build for as long as any process of it lives.
pub const STAGE_LOCK: &str = "build.lock";
/// The build's `--default-mounts-file`: what identifies a working container as its own.
pub const STAGE_MARK: &str = "working-containers.mounts";

pub(super) fn stage_name(pid: u32, now: u64) -> String {
    format!("{STAGE_PREFIX}{pid}-{now}")
}

/// The builder's pid, for a name [`stage_name`] made and no other.
fn builder_pid(name: &str) -> Option<u32> {
    let (pid, now) = name.strip_prefix(STAGE_PREFIX)?.split_once('-')?;
    now.parse::<u64>().ok()?;
    pid.parse().ok()
}

impl Driver<'_> {
    pub(super) fn reclaim_dead_builds(&self) {
        let held_on_to = if self.docker() {
            Some(BTreeSet::new())
        } else {
            self.reclaim_containers()
        };
        // A container left behind keeps its stage: the lock there is what next judges it.
        if let Some(stages) = held_on_to {
            self.reclaim_stages(&stages);
        }
    }

    /// The lock decides. A stage with none is being made, or is already gone: its pid does.
    fn dead_stage(&self, name: &str) -> bool {
        let Some(pid) = builder_pid(name) else {
            return false;
        };
        match self
            .host
            .held(&self.conf.scratch_root.join(name).join(STAGE_LOCK))
        {
            Some(held) => !held,
            None => !self.host.pid_live(pid),
        }
    }

    /// The dead stages whose containers would not go; `None` when they cannot be listed.
    fn reclaim_containers(&self) -> Option<BTreeSet<String>> {
        let ask = |a: &[&str]| self.host.engine(&sv(a), Io::Quiet);
        // podman lists buildah's containers but shows nothing a build set on them.
        let (info, store) = ask(&[
            "info",
            "--format",
            "{{.Store.GraphRoot}}/{{.Store.GraphDriverName}}-containers",
        ]);
        let (ps, ids) = ask(&[
            "ps",
            "-a",
            "--external",
            "--no-trunc",
            "--format",
            "{{.ID}}",
        ]);
        if info != 0 || ps != 0 {
            self.err("testenv: cannot list working containers — nothing reclaimed");
            return None;
        }
        let mut stuck = BTreeSet::new();
        for id in ids.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let record = Path::new(store.trim())
                .join(id)
                .join("userdata/buildah.json");
            let Some(stage) = self.host.read(&record).and_then(|r| self.marked_stage(&r)) else {
                continue;
            };
            if !self.dead_stage(&stage) {
                continue;
            }
            if ask(&["rm", "-f", id]).0 == 0 {
                self.err(&format!(
                    "testenv: reclaimed working container {id} of the dead build {stage}"
                ));
            } else {
                self.err(&format!(
                    "testenv: could not remove working container {id} of the dead build {stage}"
                ));
                stuck.insert(stage);
            }
        }
        Some(stuck)
    }

    /// The stage under this scratch root that a container's record is marked with.
    fn marked_stage(&self, record: &[u8]) -> Option<String> {
        let record: serde_json::Value = serde_json::from_slice(record).ok()?;
        let mark = Path::new(record.get("defaultMountsFilePath")?.as_str()?);
        let stage = mark.parent()?;
        if mark.file_name()? != STAGE_MARK || stage.parent()? != self.conf.scratch_root {
            return None;
        }
        stage.file_name()?.to_str().map(str::to_string)
    }

    fn reclaim_stages(&self, keep: &BTreeSet<String>) {
        let root = &self.conf.scratch_root;
        for name in self.host.subdirs(root) {
            if keep.contains(&name) || !self.dead_stage(&name) {
                continue;
            }
            let dir = root.join(&name);
            self.host.remove_tree(&dir);
            if self.host.subdirs(root).contains(&name) {
                self.err(&format!(
                    "testenv: could not remove {} of a dead build",
                    dir.display()
                ));
            } else {
                self.err(&format!(
                    "testenv: reclaimed {} of a dead build",
                    dir.display()
                ));
            }
        }
    }
}
