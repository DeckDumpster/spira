//! `release verify <sha>` (DESIGN.md "verify"). Reports every failure, not just the first.

use crate::config::Config;
use crate::deps_check::{self, SpiraEnv};
use crate::fsutil;
use crate::manifest::Manifest;
use crate::spira_env::{self, Nix};
use spira_config::bounded::Counted as _;
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct VerifyOpts<'a> {
    pub pre_activate: bool,
    pub system_dirs: Vec<PathBuf>,
    pub clean_worker: Option<crate::host::CleanWorker>,
    pub nix: &'a dyn Nix,
}

/// The release directory for `sha`, if `sha` is a full sha and it exists.
pub fn release_dir(cfg: &Config, sha: &str) -> Result<PathBuf, String> {
    if !crate::is_sha(sha) {
        return Err(format!(
            "{sha:?} is not a full commit sha (40 hex digits); releases are named by exactly that"
        ));
    }
    let d = cfg.releases.join(sha);
    if !d.is_dir() {
        return Err(format!("no release {sha} in {}", cfg.releases.display()));
    }
    Ok(d)
}

/// Whether `name` is a release directory not named by its commit: one `install-tarball` named by
/// version. A link such as `current` is not one.
pub fn is_named_by_version(releases: &Path, name: &str) -> bool {
    !crate::is_sha(name)
        && Path::new(name).file_name().is_some_and(|f| f == name)
        && std::fs::symlink_metadata(releases.join(name)).is_ok_and(|m| m.is_dir())
}

/// The file half of verify: MANIFEST names this sha and matches the tree exactly.
pub fn check_files(rel: &Path, sha: &str) -> Vec<String> {
    let m = match Manifest::load(rel) {
        Ok(m) => m,
        Err(e) => return vec![e],
    };
    let mut problems = Vec::new();
    if m.commit != sha {
        problems.push(format!(
            "MANIFEST says commit {}, but the release is named {sha}",
            m.commit
        ));
    }
    match m.check(rel) {
        Ok(p) => problems.extend(p),
        Err(e) => problems.push(e),
    }
    problems
}

/// Every failure verify found, and how many of them are a program that only missed its time limit.
#[derive(Debug, Default)]
pub struct Findings {
    pub problems: Vec<String>,
    pub late: usize,
    /// How many of `problems` are a clash with an executable only this worker has.
    pub host_conflicts: usize,
}

impl Findings {
    pub fn add_programs(&mut self, faults: Vec<crate::programs::Problem>) {
        for p in faults {
            self.late += usize::from(p.late);
            self.problems.push(p.why);
        }
    }

    /// The exit a failing verify ends with: [`crate::HOST_FAULT_EXIT`] when nothing but late
    /// programs failed it, so the same release is worth verifying again.
    pub fn exit(&self) -> u8 {
        if self.host_conflicts > 0 && self.host_conflicts == self.problems.len() {
            crate::HOST_CONFLICT_EXIT
        } else if self.late > 0 && self.late == self.problems.len() {
            crate::HOST_FAULT_EXIT
        } else {
            1
        }
    }
}

pub fn verify(cfg: &Config, sha: &str, o: &VerifyOpts) -> Result<Vec<String>, String> {
    findings(cfg, sha, o).map(|f| f.problems)
}

/// `release verify`'s whole decision: a release with any problem exits non-zero and stays
/// as recorded; one without is recorded `accepted`.
pub fn verdict(cfg: &Config, sha: &str, o: &VerifyOpts) -> Result<(), (u8, String)> {
    let found = findings(cfg, sha, o).map_err(|e| (1, e))?;
    if !found.problems.is_empty() {
        let lines = found.problems.join("\n  ");
        return Err((
            found.exit(),
            format!("release {sha} FAILS verify:\n  {lines}"),
        ));
    }
    crate::machine::record(cfg, sha, crate::machine::ReleaseState::Accepted, "verified")
        .map_err(|e| (1, e))
}

/// `release verify` of a release named by version: its listed programs and nothing else, and no
/// record, records being by commit.
pub fn published_verdict(cfg: &Config, name: &str) -> Result<(), (u8, String)> {
    let problems = crate::import::published_problems(&cfg.releases.join(name));
    if problems.is_empty() {
        return Ok(());
    }
    let lines = problems.join("\n  ");
    Err((1, format!("release {name} FAILS verify:\n  {lines}")))
}

pub fn findings(cfg: &Config, sha: &str, o: &VerifyOpts) -> Result<Findings, String> {
    let mut programs = Findings::default();
    let rel = release_dir(cfg, sha)?;
    let mut problems = check_files(&rel, sha);
    match fsutil::writable_paths(&rel) {
        Ok(w) if !w.is_empty() => {
            let shown: Vec<&str> = w.iter().take(5).map(String::as_str).collect();
            problems.push(format!(
                "{} path(s) are writable, e.g. {}",
                w.len(),
                shown.join(", ")
            ));
        }
        Ok(_) => {}
        Err(e) => problems.push(e),
    }
    let mut host_conflicts = 0;
    let found = crate::build::clash_list(&rel, &o.system_dirs);
    if !found.is_empty() {
        let refusal = crate::host::refusal(sha, found, o.clean_worker.as_ref());
        host_conflicts = usize::from(refusal.host_conflict);
        problems.push(format!("name clash: {refusal}"));
    }
    problems.extend(spira_config::release_env::model_bin_problems(&rel));
    match crate::units::check_binaries(&rel) {
        Ok(p) => problems.extend(p),
        Err(e) => problems.push(e),
    }
    problems.extend(crate::symbols::problems(&rel));
    if o.pre_activate {
        match pre_activate_env(cfg, &rel) {
            Ok(envs) => problems.extend(deps_problems(&rel, &envs[2].1, o.nix, cfg.tailscale())),
            Err(e) => problems.push(format!("deps: cannot build the release's own PATH: {e}")),
        }
        match pre_activate_env(cfg, &rel) {
            Ok(envs) => {
                let mut envs = envs.to_vec();
                let scratch = match staged_config(cfg, &rel) {
                    Ok(Some((dir, spec))) => {
                        envs.push(("SPIRA_TOML".to_string(), spec));
                        Some(dir)
                    }
                    Ok(None) => None,
                    Err(e) => {
                        problems.push(format!(
                            "cannot apply the release's config delta for pre-activate: {e}"
                        ));
                        return Ok(Findings {
                            problems,
                            late: 0,
                            host_conflicts,
                        });
                    }
                };
                problems.extend(pre_activate_script(&rel, &envs));
                programs.add_programs(crate::programs::faults(
                    &rel,
                    &envs,
                    crate::programs::LIMITS,
                ));
                if let Some(d) = scratch {
                    let _ = std::fs::remove_dir_all(d);
                }
            }
            Err(e) => problems.push(format!(
                "cannot build the release's own PATH for pre-activate: {e}"
            )),
        }
    }
    problems.append(&mut programs.problems);
    Ok(Findings {
        problems,
        late: programs.late,
        host_conflicts,
    })
}

fn pre_activate_script(rel: &Path, envs: &[(String, String)]) -> Vec<String> {
    let pa = rel.join("spira/pre-activate.sh");
    if !fsutil::is_executable(&pa) {
        return vec![format!(
            "{} is missing; refusing an unverifiable release",
            pa.display()
        )];
    }
    // batch-job: this runs whatever its caller names, as long as that takes
    let mut cmd = Command::new(&pa);
    cmd.arg(rel);
    cmd.envs(envs.iter().map(|(k, v)| (k, v)));
    match cmd.counted().output() {
        Ok(out) if out.status.success() => vec![],
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr);
            let mut tail: Vec<&str> = err.lines().rev().take(10).collect();
            tail.reverse();
            vec![format!(
                "pre-activate failed ({}): {}",
                out.status,
                tail.join(" | ")
            )]
        }
        Err(e) => vec![format!("cannot run {}: {e}", pa.display())],
    }
}

/// The dependency check, against the env `rel`'s own flake builds. The build is linked in a
/// scratch dir: the installed env link is activation's to move.
pub(crate) fn deps_problems(
    rel: &Path,
    path: &str,
    nix: &dyn Nix,
    tailscale: Result<bool, String>,
) -> Vec<String> {
    if !spira_env::has_flake(rel) {
        return deps_check::problems(rel, path, SpiraEnv::Installed);
    }
    let scratch = match crate::config_delta::scratch_dir() {
        Ok(d) => d,
        Err(e) => return cannot_build(rel, path, &e),
    };
    let out = scratch.join("spira-env");
    let tailscale = match tailscale {
        Ok(t) => t,
        Err(e) => return cannot_build(rel, path, &e),
    };
    let problems = match nix.build(&spira_env::target(rel, tailscale), &out) {
        Ok(()) => deps_check::problems(rel, path, SpiraEnv::Built(&out.join("bin"))),
        Err(e) => cannot_build(rel, path, &e),
    };
    let _ = std::fs::remove_dir_all(&scratch);
    problems
}

fn cannot_build(rel: &Path, path: &str, why: &str) -> Vec<String> {
    let mut problems = vec![format!("deps: cannot build the release's spira-env: {why}")];
    problems.extend(deps_check::problems(rel, path, SpiraEnv::Unbuilt));
    problems
}

/// The config layers with the release's own delta applied, in a scratch dir, and the
/// `SPIRA_TOML` naming them: pre-activate judges the release against the config it will run
/// with, never the one in force. The delta is completed as activation completes it. `None`
/// when the completed delta is empty.
pub(crate) fn staged_config(cfg: &Config, rel: &Path) -> Result<Option<(PathBuf, String)>, String> {
    let (Some(delta), _) =
        crate::config_delta::complete_for(cfg, rel, crate::config_delta::load(rel)?)?
    else {
        return Ok(None);
    };
    let txn = crate::config_delta::prepare(cfg, rel, &delta, true)?;
    let dir = crate::config_delta::scratch_dir()?;
    match txn.stage(&dir) {
        Ok(spec) => Ok(Some((dir, spec))),
        Err(e) => {
            let _ = std::fs::remove_dir_all(&dir);
            Err(e)
        }
    }
}

/// The `SPIRA_RELEASE`, `SPIRA_HOME` and `PATH` overrides `verify`'s pre-activate child runs
/// with, built from `rel` — the release **under verification** — never inherited from the
/// caller. A bare command inside `pre-activate.sh` would otherwise resolve against the
/// caller's `PATH`, and the registry check against the caller's `SPIRA_HOME`: `locate_home`
/// prefers `SPIRA_HOME` over `SPIRA_RELEASE`, so a service's inherited home would judge the
/// new binary against the active release's `conf.d`.
pub(crate) fn pre_activate_env(cfg: &Config, rel: &Path) -> Result<[(String, String); 3], String> {
    let rel_str = rel.display().to_string();
    let tail = cfg.path_tail()?;
    let env_bin = spira_config::spira_env_bin(&cfg.home()?.display().to_string());
    let path = spira_config::release_path_with_env_and_tail(&rel_str, &env_bin, &tail)?;
    Ok([
        (spira_config::RELEASE_ENV.to_string(), rel_str),
        (
            "SPIRA_HOME".to_string(),
            rel.join("spira").display().to_string(),
        ),
        ("PATH".to_string(), path),
    ])
}
