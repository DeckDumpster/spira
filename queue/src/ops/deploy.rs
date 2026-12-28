//! land-local's deploy (DESIGN.md §8 D13/D14): a landing of the harness repository publishes
//! a release. After the fast-forward, `release build <head> --bin-dir <the round's tested
//! build>` → `release verify <sha>` → `release activate <sha>` — and each of those three is
//! run from the round's own `--bin-dir` when it holds a `release` binary (§8 D14), never
//! production's, so a fix to how releases are built can deploy itself. Nothing here edits,
//! builds in or links into a checkout; the release crate is the only thing that makes,
//! checks or switches to `spira-releases/<sha>`.

use std::fs;
use std::path::{Path, PathBuf};

use super::World;
use crate::ports::Detached;

/// Cap on waiting for a unit that timed out or did not come up to leave a transitional
/// `ActiveState` before activation is re-attempted.
pub const UNIT_SETTLE_WAIT_SECS: u64 = 180;
const UNIT_SETTLE_POLL_SECS: u64 = 3;

/// `<releases>/current` is a symlink: a release is in force, so a landing activates its own.
/// Absent: nothing runs a release yet (before the cutover), and the release step is skipped
/// (§8 D13) — the first activation is the cutover's.
pub fn release_in_force(releases: &Path) -> bool {
    fs::symlink_metadata(releases.join("current"))
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

/// What `current` names now (for the fault text: "current is untouched, still <x>").
pub fn current_name(releases: &Path) -> String {
    fs::read_link(releases.join("current"))
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "absent".into())
}

/// Everything the deploy needs, fixed before the CAS (every refusal is before it).
#[derive(Debug, Clone)]
pub struct Plan {
    /// The landing repository (`release build --repo`, `release activate --repo`).
    pub repo: PathBuf,
    /// The landing ref (`release activate --landed-ref`: the hotfix supersede rule).
    pub landref: String,
    /// `$SPIRA_RELEASES` (`--releases`).
    pub releases: PathBuf,
    /// `$SPIRA_RUN` (`--run`: history and the hotfix record).
    pub run: PathBuf,
    /// The round's own tested build of the head (`--bin-dir`, law-deploy-the-tested-artifacts).
    /// None only for rollback-local, which re-activates a release that already exists.
    pub bins: Option<PathBuf>,
    /// `$SPIRA_DB`, handed to every release child (verify's pre-activate store check).
    pub db: String,
    /// Where an activation running in a unit of its own records its failure itself, so the
    /// record outlives a caller that the activation's restarts killed. Only a landing sets it.
    pub fault_marker: Option<PathBuf>,
}

/// How a deploy ended. `Fault` is loud and makes land-local exit 1; the landing itself is
/// already recorded and is never reverted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Activated(String),
    Fault(String),
    /// Not activated: a later landing moved the landing ref past this head, and its release
    /// carries this one (over-broad-scopes #3).
    Superseded(String),
}

impl Plan {
    fn common(&self) -> Vec<String> {
        vec![
            "--releases".into(),
            self.releases.display().to_string(),
            "--run".into(),
            self.run.display().to_string(),
        ]
    }
}

fn args(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// The `release` binary to run (§8 D14): `<bins>/release`, the round's own build — the same
/// commit that is about to ship, so a fix to how releases are BUILT can deploy itself. A
/// bin-dir without one is a refusal, never another release's binary. With no bin-dir, the
/// declared release's own (`$SPIRA_RELEASE`).
fn release_bin(
    bins: Option<&Path>,
    declared: impl FnOnce() -> Result<PathBuf, String>,
) -> Result<PathBuf, String> {
    match bins {
        Some(dir) => {
            let candidate = dir.join("release");
            if super::simple::is_executable(&candidate) {
                Ok(candidate)
            } else {
                Err(format!("no release binary at {} — the round's own build ships one; there is no fallback to another release", candidate.display()))
            }
        }
        None => declared(),
    }
}

/// Why a `release` step gave no success.
enum StepFail {
    /// The fault text of a non-zero exit, and the exit.
    Exited(String, i32),
    /// A detached step whose end was never observed: what could not be read.
    Unread(String),
}

/// Run one `release` step; forward its stderr (release prefixes its own lines); Err is the
/// fault text.
fn step(w: &World, plan: &Plan, bin: &Path, what: &str, a: Vec<String>) -> Result<String, String> {
    step_in(w, plan, bin, what, a, None)
        .map(|(out, _)| out)
        .map_err(|e| match e {
            StepFail::Exited(why, _) | StepFail::Unread(why) => why,
        })
}

/// [`step`], run in a transient unit of its own named for `detached` when that is given.
fn step_in(
    w: &World,
    plan: &Plan,
    bin: &Path,
    what: &str,
    mut a: Vec<String>,
    detached: Option<(&str, &Path)>,
) -> Result<(String, String), StepFail> {
    a.extend(plan.common());
    let r = match detached {
        Some((key, log)) => match w.scripts.release_detached(
            key,
            bin,
            &a,
            &plan.db,
            log,
            plan.fault_marker.as_deref(),
        ) {
            Detached::Ended(r) => r,
            Detached::Unread(why) => return Err(StepFail::Unread(why)),
        },
        None => w.scripts.release(bin, &a, &plan.db),
    };
    let err = r.err.trim_end_matches('\n');
    if !err.is_empty() {
        w.err(err);
    }
    if r.rc != 0 {
        return Err(StepFail::Exited(step_failure(what, r.rc, err), r.rc));
    }
    Ok((r.out, err.to_string()))
}

/// The fault text of a `release` step that exited `rc` having said `err`.
pub(crate) fn step_failure(what: &str, rc: i32, err: &str) -> String {
    format!("release {what} exited {rc}: {}", failure_lines(err))
}

/// A step's stderr as one line: its non-empty lines joined, or `no output`.
pub(crate) fn failure_lines(err: &str) -> String {
    let lines: Vec<&str> = err
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        "no output".to_string()
    } else {
        lines.join(" | ")
    }
}

/// Why [`build_and_verify`] gave no release.
pub enum Unbuilt {
    /// The head's: it would fail again.
    Tree(String),
    /// `release build` or `release verify` failed only for a cause outside the head ([`release::HOST_CONFLICT_EXIT`], [`release::HOST_FAULT_EXIT`]).
    Host(String),
}

impl std::fmt::Display for Unbuilt {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Unbuilt::Tree(why) | Unbuilt::Host(why) => f.write_str(why),
        }
    }
}

impl From<String> for Unbuilt {
    fn from(why: String) -> Unbuilt {
        Unbuilt::Tree(why)
    }
}

/// Build (from the tested binaries) and verify `head`'s release; the sha on success.
pub fn build_and_verify(w: &World, plan: &Plan, head: &str) -> Result<String, Unbuilt> {
    let Some(bins) = &plan.bins else {
        return Err(Unbuilt::Tree(
            "no tested build to publish (--bin-dir)".into(),
        ));
    };
    let bin = release_bin(Some(bins), || w.scripts.release_tool())?;
    let (out, _) = step_in(
        w,
        plan,
        &bin,
        "build",
        args(&[
            "build",
            head,
            "--repo",
            &plan.repo.display().to_string(),
            "--bin-dir",
            &bins.display().to_string(),
        ]),
        None,
    )
    .map_err(|e| match e {
        StepFail::Exited(why, rc) if rc == i32::from(release::HOST_CONFLICT_EXIT) => {
            Unbuilt::Host(why)
        }
        StepFail::Exited(why, _) | StepFail::Unread(why) => Unbuilt::Tree(why),
    })?;
    let sha = out
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .to_string();
    if sha != head {
        return Err(Unbuilt::Tree(format!(
            "release build answered {sha:?} for {head} — not the landed commit"
        )));
    }
    match step_in(w, plan, &bin, "verify", args(&["verify", &sha]), None) {
        Ok(_) => Ok(sha),
        Err(StepFail::Exited(why, rc))
            if [release::HOST_FAULT_EXIT, release::HOST_CONFLICT_EXIT]
                .map(i32::from)
                .contains(&rc) =>
        {
            Err(Unbuilt::Host(why))
        }
        Err(StepFail::Exited(why, _) | StepFail::Unread(why)) => Err(Unbuilt::Tree(why)),
    }
}

/// `release verify <sha>` alone (rollback-local: the release already exists; never rebuilt).
pub fn verify(w: &World, plan: &Plan, sha: &str) -> Result<(), String> {
    let bin = release_bin(plan.bins.as_deref(), || w.scripts.release_tool())?;
    step(w, plan, &bin, "verify", args(&["verify", sha])).map(|_| ())
}

/// Switch the running system onto `sha` (`release activate`, which applies the hotfix
/// supersede rule against `--landed-ref`).
pub fn activate(w: &World, plan: &Plan, sha: &str) -> Result<(), String> {
    let first = match activate_once(w, plan, sha) {
        Ok(()) => return Ok(()),
        Err(e) => e,
    };
    let units = transient_units(&first);
    if units.is_empty() {
        if !release::systemctl::unanswered(&first) {
            return Err(first);
        }
        w.err(format!("queue land-local: activation rolled back because a read of state got no answer ({}); the activation is being retried once", first.lines().find(|l| release::systemctl::unanswered(l)).unwrap_or(&first)));
        return activate_once(w, plan, sha).map_err(|second| {
            format!("{first}; retry after the unanswered read also failed: {second}")
        });
    }
    w.err(format!("queue land-local: activation hit a unit timeout ({}); waiting for it to settle, then re-attempting once", units.join(", ")));
    for u in &units {
        settle_unit(w, u);
    }
    activate_once(w, plan, sha).map_err(|second| {
        format!("{first}; re-attempt after the units settled also failed: {second}")
    })
}

/// Whether an [`activate`] failure is `release` refusing while another activation runs.
pub fn busy(why: &str) -> bool {
    why.starts_with(&format!(
        "release activate exited {}:",
        release::activate::BUSY_STATUS
    ))
}

/// Units a failed activation names as having timed out on restart or not come up. Empty for
/// any other failure, which is not retried.
fn transient_units(err: &str) -> Vec<String> {
    let mut units: Vec<String> = Vec::new();
    for line in err.lines() {
        let timed_out = line.contains(": restart failed:") && line.contains("exit status: 124");
        if !(timed_out || line.contains(": did not come up")) {
            continue;
        }
        let Some(cut) = line
            .find(": restart failed:")
            .or_else(|| line.find(": did not come up"))
        else {
            continue;
        };
        let unit = line[..cut]
            .rsplit(|c: char| c.is_whitespace())
            .next()
            .unwrap_or("");
        if unit.ends_with(".service") && !units.iter().any(|u| u == unit) {
            units.push(unit.to_string());
        }
    }
    units
}

fn settle_unit(w: &World, unit: &str) {
    let deadline = w.clock.now() + UNIT_SETTLE_WAIT_SECS;
    loop {
        let st = w.scripts.unit_active_state(unit);
        if matches!(st.as_str(), "active" | "failed" | "inactive") || w.clock.now() >= deadline {
            return;
        }
        w.clock.sleep(UNIT_SETTLE_POLL_SECS);
    }
}

/// The binary that activates `sha`: the release's own `bin/release`, which `release build`
/// copied from the round's tested build of the same commit (sp-6ugk85). The round's build
/// directory is not kept for the activation — a deferred activation runs after it is gone, and
/// the round VM's build never leaves one on the host — so refusing for its absence left an
/// accepted release unactivated. A release without one falls back to [`release_bin`].
fn activation_bin(w: &World, plan: &Plan, sha: &str) -> Result<PathBuf, String> {
    let own = plan.releases.join(sha).join("bin").join("release");
    if super::simple::is_executable(&own) {
        return Ok(own);
    }
    release_bin(plan.bins.as_deref(), || w.scripts.release_tool())
}

/// Under the run folder: one log per activation, out of the folder programs list.
const RELEASE_LOGS: &str = "release-logs";

fn activate_once(w: &World, plan: &Plan, sha: &str) -> Result<(), String> {
    let bin = activation_bin(w, plan, sha)?;
    let key: String = sha.chars().take(12).collect();
    let logs = plan.run.join(RELEASE_LOGS);
    std::fs::create_dir_all(&logs).map_err(|e| format!("{}: {e}", logs.display()))?;
    let log = logs.join(format!("release-activate-{key}.log"));
    let detached = w
        .scripts
        .own_unit_restarted_by(&plan.releases.join(sha))
        .map(|_| (key.as_str(), log.as_path()));
    let ran = step_in(
        w,
        plan,
        &bin,
        "activate",
        args(&[
            "activate",
            sha,
            "--repo",
            &plan.repo.display().to_string(),
            "--landed-ref",
            &plan.landref,
        ]),
        detached,
    );
    let (out, failure) = match ran {
        Ok(said) => said,
        Err(StepFail::Exited(why, _)) => return Err(why),
        // The release state, not the failed read, says whether the activation took.
        Err(StepFail::Unread(why)) => {
            let cur = current_name(&plan.releases);
            if cur != sha {
                return Err(format!("release activate {sha}: {why}; current is {cur}"));
            }
            w.err(format!(
                "queue land-local: {why}; current is {sha}, so release {sha} is in effect"
            ));
            return Ok(());
        }
    };
    let out = out.trim_end_matches('\n');
    if !out.is_empty() {
        w.out(out);
    }
    let cur = current_name(&plan.releases);
    if cur != sha {
        let lines: Vec<&str> = failure
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        let unit_lines: Vec<&str> = lines.iter().copied().filter(|l| names_unit(l)).collect();
        let shown = if unit_lines.is_empty() {
            lines
        } else {
            unit_lines
        };
        return Err(format!(
            "release activate {sha} exited 0 but current is {cur}: {}",
            shown.join(" | ")
        ));
    }
    Ok(())
}

/// A stderr line that opens with a unit name and `: `.
fn names_unit(line: &str) -> bool {
    line.split_once(": ").is_some_and(|(t, _)| {
        !t.contains(char::is_whitespace) && (t.ends_with(".service") || t.ends_with(".timer"))
    })
}

/// D13 after the CAS: build → verify → activate.
pub fn run(w: &World, plan: &Plan, head: &str) -> Outcome {
    let sha = match build_and_verify(w, plan, head) {
        Ok(s) => s,
        Err(why) => return Outcome::Fault(why.to_string()),
    };
    match activate(w, plan, &sha) {
        Ok(()) => Outcome::Activated(sha),
        Err(why) => Outcome::Fault(why),
    }
}

#[cfg(test)]
mod release_bin_tests {
    use super::*;

    #[test_id(t3iakd5)]
    #[test]
    fn a_bin_dir_without_a_release_binary_refuses_naming_it() {
        let root = testkit::TempDir::new("deploy-release-bin");
        let bins = root.join("nonexistent");
        let e = release_bin(Some(bins.as_path()), || Ok(PathBuf::from("unused"))).unwrap_err();
        assert!(
            e.contains(&format!("no release binary at {}/release", bins.display())),
            "{e}"
        );
    }

    #[test_id(trf0efo)]
    #[test]
    fn no_bin_dir_runs_the_declared_releases_own_binary() {
        assert_eq!(
            release_bin(None, || Ok(PathBuf::from("r/bin/release"))).unwrap(),
            PathBuf::from("r/bin/release")
        );
        assert!(release_bin(None, || Err("SPIRA_RELEASE is not set".into()))
            .unwrap_err()
            .contains("SPIRA_RELEASE"));
    }
}
