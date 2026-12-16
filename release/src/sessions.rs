//! A change of saga version lets running sessions finish before it takes effect: the dwarf
//! that judges a session must read the version its adapter wrote.

use crate::activate::{current, Ctx};
use crate::config::Config;
use crate::verify;
use spira_config::bounded::Counted as _;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The saga version a release reads and writes, as it ships it.
pub const VERSION_FILE: &str = "spira/saga-version";

/// Runs the release's own `world` with `args`.
pub fn run_world(cfg: &Config, rel: &Path, args: &[&str]) -> Result<(), String> {
    let bin = rel.join("bin").join("world");
    // batch-job: the drain waits for running sessions and bounds itself by its own timeout
    let mut cmd = Command::new(&bin);
    cmd.args(args).env_remove("SPIRA_REPO");
    for (k, v) in verify::pre_activate_env(cfg, rel)? {
        cmd.env(k, v);
    }
    let status = cmd
        .counted()
        .status()
        .map_err(|e| format!("cannot run {}: {e}", bin.display()))?;
    match status.success() {
        true => Ok(()),
        false => Err(format!("{} {} failed ({status})", bin.display(), args[0])),
    }
}

/// Holds the world drained across a switch; dropping it resumes a drain it began.
pub(crate) struct Held<'c, 'a> {
    ctx: &'c Ctx<'a>,
    resume: Option<PathBuf>,
}

impl Drop for Held<'_, '_> {
    fn drop(&mut self) {
        if let Some(from) = &self.resume {
            if let Err(e) = (self.ctx.world)(self.ctx.cfg, from, &["resume"]) {
                (self.ctx.report)(&format!(
                    "release: WARN: the world is still draining, run `world resume`: {e}"
                ));
            }
        }
    }
}

/// Before switching to the release at `next`: when its saga version differs from the running
/// release's, drain the world, and refuse the switch if sessions do not finish.
pub(crate) fn finish_first<'c, 'a>(ctx: &'c Ctx<'a>, next: &Path) -> Result<Held<'c, 'a>, String> {
    let mut held = Held { ctx, resume: None };
    let Some(sha) = current(ctx.cfg) else {
        return Ok(held);
    };
    let running = ctx.cfg.releases.join(sha);
    let version = |rel: &Path| std::fs::read_to_string(rel.join(VERSION_FILE)).ok();
    if version(&running) == version(next) {
        return Ok(held);
    }
    let draining = ctx
        .cfg
        .run
        .as_ref()
        .is_some_and(|run| run.join("world.draining").exists());
    if !draining {
        held.resume = Some(running.clone());
    }
    (ctx.report)("release: the saga version changes; letting running sessions finish first");
    let pid = std::process::id().to_string();
    let args = ["drain", "--owner", "release-activate", "--owner-pid", &pid];
    (ctx.world)(ctx.cfg, &running, &args).map_err(|e| {
        format!("running sessions have not finished, and the saga version changes: {e}")
    })?;
    Ok(held)
}
