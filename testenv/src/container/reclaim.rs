//! What an image build leaves: its stage under the scratch root and the working containers
//! buildah held for it. Both go when the build ends, by the build itself or, when that was
//! killed, by the reaper it started; the next cold build sweeps whatever both missed.

use super::{sv, Driver, Io};
use spira_config::bounded::Counted as _;
use std::collections::BTreeSet;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::process::{ChildStdin, Command, Stdio};

const STAGE_PREFIX: &str = "image-build-";
/// Held by the build for as long as any process of it lives.
pub const STAGE_LOCK: &str = "build.lock";
/// The build's `--default-mounts-file`: what identifies a working container as its own.
pub const STAGE_MARK: &str = "working-containers.mounts";
/// `testenv container <verb> <stage>`: what a build starts to outlive it.
pub(super) const DETACH_VERB: &str = "reap-detach";
pub(super) const REAP_VERB: &str = "reap";
const REAP_LOG: &str = "image-reclaim.log";
const REAP_LOG_CAP: u64 = 64 * 1024;

/// A build's hold on its reaper, which acts once this is dropped or its holder dies.
#[derive(Default)]
pub struct Watch(#[allow(dead_code, reason = "held for its drop")] Option<ChildStdin>);

/// Starts a reaper no kill of this build reaches: not its process group, not its process
/// tree, and, where there is a user bus, not its cgroup. A scope that cannot be had is an
/// error, not a reason to start the reaper where a unit stop takes it too.
pub(super) fn start_reaper(
    exe: &Path,
    scratch_root: &Path,
    stage: &str,
    say: &dyn Fn(&str),
) -> Result<Watch, String> {
    let bus = crate::scope::BUS_VARS
        .iter()
        .all(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()));
    let mut c = if bus {
        let mut c = spira_config::bounded::bounded_for("systemd-run", "5");
        c.args(["--user", "--scope", "--collect", "--quiet", "--"])
            .arg(exe);
        c
    } else {
        say("testenv: no user bus — the reaper shares this build's cgroup, so stopping that unit stops it too");
        spira_config::bounded::bounded_for(exe, "5")
    };
    let log = scratch_root.join(REAP_LOG);
    let full = std::fs::metadata(&log).is_ok_and(|m| m.len() > REAP_LOG_CAP);
    let log = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(!full)
        .truncate(full)
        .open(&log)
        .map_err(|e| format!("{}: {e}", log.display()))?;
    c.args(["container", DETACH_VERB, stage])
        .current_dir(scratch_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log));
    // SAFETY: only async-signal-safe calls. The reaper outlives the caller's locks.
    unsafe { c.pre_exec(crate::util::cloexec_above_stderr) };
    let launcher = c.get_program().to_string_lossy().into_owned();
    let mut child = c.spawn().map_err(|e| format!("{launcher}: {e}"))?;
    let pipe = child.stdin.take();
    match child.wait() {
        Ok(s) if s.success() => Ok(Watch(pipe)),
        Ok(s) => Err(format!("{launcher}: {s} (see {REAP_LOG})")),
        Err(e) => Err(format!("{launcher}: {e}")),
    }
}

/// The first of the two processes: it starts the reaper in a session of its own and exits,
/// so the reaper is no descendant of the build.
pub(super) fn detach_reaper(exe: &Path, stage: &str) -> std::io::Result<()> {
    // batch-job: the reaper lives as long as the build it watches
    let mut c = Command::new(exe);
    c.args(["container", REAP_VERB, stage]);
    crate::util::detach(&mut c);
    c.counted().spawn().map(drop)
}

/// Blocks until the build that started this reaper is over: first its testenv, which closes
/// the pipe on stdin, then every process still holding the stage lock.
pub(super) fn await_build_end(lock: &Path) {
    let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
    if let Ok(f) = std::fs::File::open(lock) {
        // SAFETY: flock on a descriptor we own; released when the File is dropped.
        unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) };
    }
}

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
        self.reclaim(None);
    }

    /// One build's remains. A process still holding its lock leaves them to the reaper.
    pub(super) fn reclaim_ended(&self, stage: &str) {
        let staged = self.host.subdirs(&self.conf.scratch_root);
        if staged.iter().any(|n| n == stage) && self.dead_stage(stage) {
            self.reclaim(Some(stage));
        }
    }

    pub(super) fn cmd_reap(&self, stage: &str) -> i32 {
        self.host
            .await_build_end(&self.conf.scratch_root.join(stage).join(STAGE_LOCK));
        self.reclaim_ended(stage);
        0
    }

    fn reclaim(&self, only: Option<&str>) {
        let held_on_to = if self.docker() {
            Some(BTreeSet::new())
        } else {
            self.reclaim_containers(only)
        };
        // A container left behind keeps its stage: the lock there is what next judges it.
        if let Some(stages) = held_on_to {
            self.reclaim_stages(only, &stages);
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
    fn reclaim_containers(&self, only: Option<&str>) -> Option<BTreeSet<String>> {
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
            if only.is_some_and(|o| o != stage) || !self.dead_stage(&stage) {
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

    fn reclaim_stages(&self, only: Option<&str>, keep: &BTreeSet<String>) {
        let root = &self.conf.scratch_root;
        for name in self.host.subdirs(root) {
            if only.is_some_and(|o| o != name) || keep.contains(&name) || !self.dead_stage(&name) {
                continue;
            }
            let dir = root.join(&name);
            self.host.remove_tree(&dir);
            if self.host.subdirs(root).contains(&name) {
                self.err(&format!(
                    "testenv: could not remove {} of a dead build",
                    dir.display()
                ));
            } else if only.is_none() {
                self.err(&format!(
                    "testenv: reclaimed {} of a dead build",
                    dir.display()
                ));
            }
        }
    }
}
