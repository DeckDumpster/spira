//! A registered repository other than the harness: its tiers run in its own image.
//!
//! The repository declares its entry in the tree under test (`.spira/testenv.toml`), the
//! way the gate string lives in `gate.steps`: the entry changes in the same commit as the
//! code it tests.

use std::collections::BTreeMap;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Deserialize;

pub use spira_config::foreign_cache::sanitise;
use spira_config::foreign_cache::{self, CACHE_CARGO, CACHE_TARGET};

use crate::runtime::{ContainerRuntime, Overlay, RunRequest, RC_CANCELLED, RC_DEADLINE};
use crate::util::git_bounded;

pub const DECL: &str = ".spira/testenv.toml";

/// What reading a commit's [`DECL`] found. `Absent` is only ever said of a commit that exists: a
/// read that failed must never pass as a repository declaring nothing.
pub enum Declaration {
    Text(String),
    Absent,
    Unreadable { repo: PathBuf, why: String },
}

impl From<Option<&str>> for Declaration {
    fn from(text: Option<&str>) -> Self {
        text.map_or(Self::Absent, |t| Self::Text(t.to_string()))
    }
}

pub fn read_declaration(repo: &Path, rev: &str) -> Declaration {
    read_declaration_with(repo, rev, git_bounded)
}

/// [`read_declaration`] under the caller's own bound on each git call.
pub fn read_declaration_with(
    repo: &Path,
    rev: &str,
    git: impl Fn(&Path, &[&str]) -> Result<String, String>,
) -> Declaration {
    // `ls-tree` answers an absent file with success and no entry, and a missing commit with failure.
    let commit = format!("{rev}^{{commit}}");
    git(repo, &["ls-tree", "--full-tree", &commit, "--", DECL])
        .and_then(|entry| {
            if entry.is_empty() {
                return Ok(Declaration::Absent);
            }
            git(repo, &["show", &format!("{rev}:{DECL}")]).map(Declaration::Text)
        })
        .unwrap_or_else(|why| Declaration::Unreadable {
            repo: repo.to_path_buf(),
            why,
        })
}

/// The refusal every reader of an unreadable declaration gives.
pub fn unreadable(rev: &str, repo: &Path, why: &str) -> String {
    format!(
        "{rev}: Git could not read {DECL} in {}: {why}",
        repo.display()
    )
}

/// podman's own failure (no such image, cannot start): the harness, not the tier.
pub const RC_PODMAN: i32 = 125;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decl {
    pub image: String,
    /// The repository's full CI entry point, run by a round VM (`round-vm run --ci-entry`).
    #[serde(default)]
    pub ci_entry: Option<String>,
    /// The repository's one language runtime, enforced by spira-lint's `one-runtime` rule.
    #[serde(default)]
    pub runtime: Option<String>,
    /// Toolchains that are the build tool of the same service (a frontend's node).
    #[serde(default)]
    pub build_tools: Vec<String>,
    #[serde(default = "default_workdir")]
    pub workdir: String,
    #[serde(default)]
    pub timeout: Option<u64>,
    /// Wall-clock cap on the whole check when the caller names no deadline.
    #[serde(default)]
    pub cap: Option<u64>,
    #[serde(default)]
    pub default: Vec<String>,
    /// The fast compile-and-lint tiers a tip must pass before it may be submitted.
    #[serde(default)]
    pub lint: Vec<String>,
    /// How to build and serve this repository's pages and capture them (`testenv shots`).
    /// Declaring it makes a change under `frontend/` carry screenshots to be submitted.
    #[serde(default)]
    pub shots: Option<Shots>,
    /// How to run this repository's Playwright specs in a container (`testenv ui`).
    #[serde(default)]
    pub ui: Option<Ui>,
    pub tier: BTreeMap<String, Tier>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shots {
    pub argv: Vec<String>,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub timeout: Option<u64>,
    /// The viewport widths a submission must hold an image for.
    #[serde(default = "default_widths")]
    pub widths: Vec<u32>,
    /// The `localStorage` key the pages keep their theme in; `--themes` needs it.
    #[serde(default)]
    pub theme_key: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ui {
    /// Builds and serves the fixture site, then runs Playwright over `$UI_SPECS`. Unset: install
    /// the Playwright project's dependencies and run it, for a config that starts its own server.
    #[serde(default)]
    pub argv: Vec<String>,
    /// Overrides the Playwright image pinned from the project's `@playwright/test` version.
    #[serde(default)]
    pub image: Option<String>,
    /// The directory holding `playwright.config.*`, relative to the tree root.
    #[serde(default)]
    pub dir: Option<String>,
    #[serde(default)]
    pub timeout: Option<u64>,
}

fn default_widths() -> Vec<u32> {
    vec![390, 1280]
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tier {
    pub argv: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub timeout: Option<u64>,
    /// Overrides the repository's `image` for this tier only (a Node check beside Rust tiers).
    #[serde(default)]
    pub image: Option<String>,
    /// Paths this tier covers: a submit whose diff touches one owes a recorded passing run of it.
    /// `dir/` is a prefix, `*.ext` a suffix, anything else an exact path.
    #[serde(default)]
    pub paths: Vec<String>,
    /// What this tier needs that its image does not carry (`podman`, `systemd`, `git`): it runs on
    /// a round VM, and a need the host cannot give is a fault naming it, never a red.
    #[serde(default)]
    pub needs: Vec<String>,
    /// The registered fixtures this tier reads: only a check policy sets it.
    #[serde(skip)]
    pub fixtures: Vec<TierFixture>,
}

/// A registered fixture a tier reads, and the digest it must still hold when the tier starts.
#[derive(Debug, Clone)]
pub struct TierFixture {
    pub name: String,
    pub host: PathBuf,
    pub sha256: String,
}

impl Tier {
    /// Each of this tier's fixtures against its registered digest, immediately before its
    /// container starts; the first that is missing, unreadable or changed is the refusal.
    pub fn verify_fixtures(&self) -> Result<(), String> {
        for f in &self.fixtures {
            match spira_config::check_policy::digest_path(&f.host) {
                Ok(d) if d == f.sha256 => {}
                Ok(d) => {
                    return Err(format!(
                        "fixture {}: registered digest {} but {} holds {d}",
                        f.name,
                        f.sha256,
                        f.host.display()
                    ))
                }
                Err(e) => {
                    return Err(format!(
                        "fixture {}: registered digest {}, but {} cannot be read: {e}",
                        f.name,
                        f.sha256,
                        f.host.display()
                    ))
                }
            }
        }
        Ok(())
    }
}

pub use spira_config::check_policy::fixture_env;

/// What a tier's fixtures add to its container: their read-only mounts and the variables naming
/// where each is.
type FixtureMounts = (Vec<(PathBuf, String)>, Vec<(String, String)>);

fn fixture_mounts(tier: &Tier) -> FixtureMounts {
    tier.fixtures
        .iter()
        .map(|f| {
            let at = format!("{}/{}", system_paths::guest::FOREIGN_FIXTURES, f.name);
            ((f.host.clone(), at.clone()), (fixture_env(&f.name), at))
        })
        .unzip()
}

/// Replaces each fixture's mount source with a private copy that any identity reads, verified
/// against the registered digest, so the registered path's modes are neither relied on nor changed.
fn copy_fixtures(
    tier: &Tier,
    run_dir: &Path,
    mounts: &mut [(PathBuf, String)],
) -> Result<(), String> {
    for (f, mount) in tier.fixtures.iter().zip(mounts) {
        let copy = run_dir.join("upper").join("fixtures").join(&f.name);
        crate::offline::readable_copy(&f.host, &copy)
            .map_err(|e| format!("fixture {}: {e}", f.name))?;
        let held = spira_config::check_policy::digest_path(&copy)
            .map_err(|e| format!("fixture {}: {e}", f.name))?;
        if held != f.sha256 {
            return Err(format!(
                "fixture {}: registered digest {} but the copy of {} holds {held}",
                f.name,
                f.sha256,
                f.host.display()
            ));
        }
        mount.0 = copy;
    }
    Ok(())
}

fn path_covers(pattern: &str, path: &str) -> bool {
    match pattern.strip_prefix('*') {
        Some(suffix) => path.ends_with(suffix),
        None if pattern.ends_with('/') => path.starts_with(pattern),
        None => path == pattern,
    }
}

fn default_workdir() -> String {
    system_paths::guest::WORK.into()
}

fn plausible_tier(n: &str) -> bool {
    !n.is_empty()
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

impl Decl {
    pub fn parse(text: &str) -> Result<Decl, String> {
        let d: Decl = spira_config::parse_foreign(text).map_err(|e| format!("{DECL}: {e}"))?;
        if d.image.trim().is_empty() {
            return Err(format!("{DECL}: image is empty"));
        }
        if d.tier.is_empty() {
            return Err(format!("{DECL}: declares no tier"));
        }
        for (n, t) in &d.tier {
            if !plausible_tier(n) {
                return Err(format!("{DECL}: tier name {n:?} is not a plain word"));
            }
            if t.argv.is_empty() {
                return Err(format!("{DECL}: tier {n} has no argv"));
            }
            if t.image.as_deref().is_some_and(|i| i.trim().is_empty()) {
                return Err(format!("{DECL}: tier {n}: image is empty"));
            }
            if t.needs.iter().any(|d| !plausible_tier(d)) {
                return Err(format!("{DECL}: tier {n}: needs must be plain words"));
            }
            if t.paths.iter().any(|p| {
                p.trim().is_empty() || p.starts_with('/') || p.split('/').any(|c| c == "..")
            }) {
                return Err(format!(
                    "{DECL}: tier {n}: paths must be non-empty paths inside the tree"
                ));
            }
        }
        if let Some(sh) = &d.shots {
            if sh.argv.is_empty()
                || sh.widths.is_empty()
                || sh.widths.contains(&0)
                || sh.image.as_deref().is_some_and(|i| i.trim().is_empty())
                || sh.theme_key.as_deref().is_some_and(|k| k.trim().is_empty())
            {
                return Err(format!(
                    "{DECL}: shots needs an argv, an image and theme_key that are not empty, and non-zero widths"
                ));
            }
        }
        if let Some(ui) = &d.ui {
            if ui.image.as_deref().is_some_and(|i| i.trim().is_empty())
                || ui.dir.as_deref().is_some_and(|x| {
                    x.trim().is_empty() || x.starts_with('/') || x.split('/').any(|c| c == "..")
                })
            {
                return Err(format!(
                    "{DECL}: ui image must not be empty and dir must be a path inside the tree"
                ));
            }
        }
        if let Some(n) = d.default.iter().find(|n| !d.tier.contains_key(*n)) {
            return Err(format!("{DECL}: default names undeclared tier {n}"));
        }
        if let Some(n) = d.lint.iter().find(|n| !d.tier.contains_key(*n)) {
            return Err(format!("{DECL}: lint names undeclared tier {n}"));
        }
        Ok(d)
    }

    /// The image tier `name` runs in: its own when it names one, else the repository's.
    pub fn image_for(&self, name: &str) -> &str {
        self.tier
            .get(name)
            .and_then(|t| t.image.as_deref())
            .unwrap_or(&self.image)
    }

    /// The tiers a diff over `changed` obliges a submit to have passed, in declaration order.
    pub fn owed(&self, changed: &[&str]) -> Vec<String> {
        self.tier
            .iter()
            .filter(|(_, t)| {
                t.paths
                    .iter()
                    .any(|p| changed.iter().any(|c| path_covers(p, c)))
            })
            .map(|(n, _)| n.clone())
            .collect()
    }

    /// The declaration a check policy stands for: its checks as tiers, every one a default.
    pub fn from_policy(p: &spira_config::check_policy::CheckPolicy) -> Decl {
        Decl {
            image: p.check.first().map(|c| c.image.clone()).unwrap_or_default(),
            ci_entry: None,
            runtime: None,
            build_tools: vec![],
            workdir: default_workdir(),
            timeout: None,
            cap: None,
            default: p.check_names(),
            lint: vec![],
            shots: None,
            ui: None,
            tier: p
                .check
                .iter()
                .map(|c| {
                    let fixtures = c
                        .fixtures
                        .iter()
                        .filter_map(|n| p.fixture_named(n))
                        .map(|f| TierFixture {
                            name: f.name.clone(),
                            host: PathBuf::from(&f.path),
                            sha256: f.sha256.clone(),
                        })
                        .collect();
                    (
                        c.name.clone(),
                        Tier {
                            argv: c.argv.clone(),
                            env: c.env.clone(),
                            timeout: c.timeout,
                            image: Some(c.image.clone()),
                            paths: vec![],
                            needs: c.needs.clone(),
                            fixtures,
                        },
                    )
                })
                .collect(),
        }
    }

    pub fn known(&self, name: &str) -> bool {
        self.tier.contains_key(name)
    }

    /// With no `--suites`: the declared default, else every tier.
    pub fn default_tiers(&self) -> Vec<String> {
        if self.default.is_empty() {
            self.tier.keys().cloned().collect()
        } else {
            self.default.clone()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Pass,
    Red,
    Fault(&'static str),
}

const LOCK_POLL: Duration = Duration::from_secs(2);
/// What a waiting tier's log line says ahead of the holder's name.
pub const WAITING_FOR: &str = "waiting for the warm cache held by ";
/// A publish tries the lock once; a test process also retries briefly, because another test
/// thread's fork holds every open descriptor, and so every lock, until its exec.
#[cfg(not(test))]
const PUBLISH_ATTEMPTS: u32 = 1;
#[cfg(test)]
const PUBLISH_ATTEMPTS: u32 = 20;

/// The wall a forge repository's check may take when neither the caller nor the declaration
/// names one: the suite cap.
pub const DEFAULT_CAP: u64 = 900;

/// A repository's warm build state on the host, kept between runs: cargo's target dir and
/// registry. A testenv run never builds in the warm target and never copies its data: the target is
/// mounted as an overlay lower layer ([`Overlay`] says what a Mac does instead) and the run writes
/// to its own upper layer, whose files the merge moves into the warm target only when the run passes. The lock is shared for the life of a run and
/// exclusive to write the target, so runs overlap and only a writer waits for them to finish.
/// The other writer is a round-vm host round, which builds in the target directly under the
/// exclusive lock, so the target also holds what a red or stopped round compiled.
pub struct Cache {
    dir: PathBuf,
    bound: Bound,
    share: Option<Share>,
    poll: Duration,
    clock: Arc<dyn ports::Clock>,
    remover: crate::runtime::TreeRemover,
}

/// Milliseconds since it was made, on the monotonic clock.
struct Monotonic(Instant);

impl ports::Clock for Monotonic {
    fn now_ms(&self) -> u64 {
        self.0.elapsed().as_millis() as u64
    }
}

/// A named run directory that two testenv calls take turns in: one checkout and one overlay
/// upper, so the second call builds on what the first compiled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Share {
    pub key: String,
    /// Leave the share for the next call when this one passes (`--share-keep`); else this
    /// call is the last and publishes it.
    pub keep: bool,
}

/// Where a share's checkout lives, or None when the call has no share: the choice between a
/// share's own tree and a warm or scratch slot.
pub fn share_tree(cache_root: &Path, repo: &str, share: Option<&Share>) -> Option<PathBuf> {
    share.map(|s| Cache::new(cache_root, repo).share_dir(&s.key).join("tree"))
}

/// How large a warm target may grow and how long a repository's target may sit unused
/// (sp-ejhs5j). A run merges only what it newly built and nothing ever removes an artifact,
/// so a warm target keeps every lock variant and invocation it has ever seen: dumpstar's
/// held ~100 copies of each workspace crate, 117 GB, 2026-11-02. Over the cutoff the target
/// is dropped whole and the next run builds cold once; per-artifact pruning by age would
/// delete live dependencies, since cargo never touches an artifact it reuses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Bound {
    /// Another repository's target unused for this long is removed. None: never.
    pub idle: Option<Duration>,
}

/// How old an unreferenced run directory must be before the reaper takes it: past any tier's cap.
pub const STALE_RUN_AGE: Duration = Duration::from_secs(3600);

/// Removes the run directory on every exit from a tier's run, including a panic.
struct RunDirGuard(PathBuf, crate::runtime::TreeRemover);

impl Drop for RunDirGuard {
    fn drop(&mut self) {
        (self.1)(&self.0);
    }
}

/// Every run directory under `<root>/<repo>/runs`, with its age (`None` when its mtime cannot
/// be read, which is never stale).
pub fn run_dirs(root: &Path) -> Vec<(PathBuf, Option<Duration>)> {
    let mut out = Vec::new();
    let Ok(repos) = std::fs::read_dir(root) else {
        return out;
    };
    for repo in repos.flatten() {
        let Ok(runs) = std::fs::read_dir(repo.path().join("runs")) else {
            continue;
        };
        for run in runs.flatten() {
            let path = run.path();
            if !path.is_dir() {
                continue;
            }
            let age = std::fs::metadata(&path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok());
            out.push((path, age));
        }
    }
    out.sort();
    out
}

/// Whether a run directory this old, busy or not, is the reaper's to take.
pub fn is_stale(age: Option<Duration>, min_age: Duration, busy: bool) -> bool {
    !busy && age.is_some_and(|a| a >= min_age)
}

/// Run directories under `<root>/<repo>/runs` that nothing references and that are older than
/// `min_age`: the leftovers of a run killed before it could clean up. Returns `(path, bytes)`
/// for each one removed (or that would be, when `dry`).
pub fn reap_stale_runs(
    root: &Path,
    min_age: Duration,
    dry: bool,
    busy: &dyn Fn(&Path) -> bool,
) -> Vec<(PathBuf, u64)> {
    reap_stale_runs_with(
        root,
        min_age,
        dry,
        busy,
        &*crate::runtime::podman_tree_remover(),
    )
}

/// [`reap_stale_runs`] removing through `remove`: the selected backend's, not Podman's.
pub fn reap_stale_runs_with(
    root: &Path,
    min_age: Duration,
    dry: bool,
    busy: &dyn Fn(&Path) -> bool,
    remove: &dyn Fn(&Path) -> bool,
) -> Vec<(PathBuf, u64)> {
    let mut out = Vec::new();
    for (path, age) in run_dirs(root) {
        if !is_stale(age, min_age, false) || busy(&path) {
            continue;
        }
        let bytes = crate::reap::size_of(&path);
        if dry || remove(&path) {
            out.push((path, bytes));
        }
    }
    out
}

/// Removes each repository's warm target that a merge left over `max_bytes` (0 = no cutoff) and
/// no run holds. The host's to run: it sizes whole directories.
pub fn enforce_cutoffs(root: &Path, max_bytes: u64) -> Vec<(PathBuf, u64)> {
    let mut gone = Vec::new();
    if max_bytes == 0 {
        return gone;
    }
    for e in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let dir = e.path();
        let target = dir.join("target");
        if !target.is_dir() {
            continue;
        }
        let Some(_ex) = foreign_cache::try_flock(&dir, libc::LOCK_EX) else {
            continue;
        };
        let bytes = crate::reap::size_of(&target);
        if bytes > max_bytes && std::fs::remove_dir_all(&target).is_ok() {
            let _ = std::fs::create_dir_all(&target);
            gone.push((target, bytes));
        }
    }
    gone
}

pub struct Attached {
    _shared: std::fs::File,
    pub overlay: Overlay,
    pub waited: Duration,
}

impl Cache {
    pub fn new(root: &Path, repo: &str) -> Cache {
        Cache {
            dir: foreign_cache::dir(root, repo),
            bound: Bound::default(),
            share: None,
            poll: LOCK_POLL,
            clock: Arc::new(Monotonic(Instant::now())),
            remover: crate::runtime::podman_tree_remover(),
        }
    }

    /// Run directories are removed by `remover`: the selected backend's, not Podman's.
    pub fn removing_with(self, remover: crate::runtime::TreeRemover) -> Cache {
        Cache { remover, ..self }
    }

    fn remove(&self, run: &Path) -> bool {
        (self.remover)(run)
    }

    pub fn polled(self, poll: Duration) -> Cache {
        Cache { poll, ..self }
    }

    #[cfg(test)]
    fn clocked(self, clock: Arc<dyn ports::Clock>) -> Cache {
        Cache { clock, ..self }
    }

    pub fn shared(self, share: Option<Share>) -> Cache {
        Cache { share, ..self }
    }

    fn share_dir(&self, key: &str) -> PathBuf {
        self.run_dir(&format!("share-{}", sanitise(key)))
    }

    pub fn bounded(self, bound: Bound) -> Cache {
        Cache { bound, ..self }
    }

    fn prepare(&self) -> std::io::Result<()> {
        foreign_cache::prepare(&self.dir)
    }

    /// Removes the warm target of every other repository whose target has gone unused for
    /// the idle window and that no run holds. Returns what it removed.
    fn reap_idle(&self) -> Vec<PathBuf> {
        let (Some(idle), Some(root)) = (self.bound.idle, self.dir.parent()) else {
            return Vec::new();
        };
        let mut gone = Vec::new();
        for e in std::fs::read_dir(root).into_iter().flatten().flatten() {
            let dir = e.path();
            let target = dir.join("target");
            if dir == self.dir || !target.is_dir() {
                continue;
            }
            let age = std::fs::metadata(&target)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok());
            if age.is_none_or(|a| a < idle) {
                continue;
            }
            let other = Cache {
                dir: dir.clone(),
                bound: self.bound,
                share: None,
                poll: self.poll,
                clock: self.clock.clone(),
                remover: self.remover.clone(),
            };
            let Some(_ex) = other.flock(libc::LOCK_EX) else {
                continue;
            };
            if std::fs::remove_dir_all(&target).is_ok() {
                gone.push(target);
            }
        }
        gone
    }

    fn run_dir(&self, cname: &str) -> PathBuf {
        self.dir.join("runs").join(cname)
    }

    /// The directory holding a run's upper and work layers: the share's, or the run's own.
    fn layer_dir(&self, cname: &str) -> PathBuf {
        match &self.share {
            Some(sh) => self.share_dir(&sh.key),
            None => self.run_dir(cname),
        }
    }

    fn mounts(&self) -> Vec<(PathBuf, String)> {
        vec![(self.dir.join("cargo"), CACHE_CARGO.into())]
    }

    fn env(&self) -> [(&'static str, &'static str); 3] {
        [
            ("CARGO_TARGET_DIR", CACHE_TARGET),
            ("CARGO_HOME", CACHE_CARGO),
            ("CARGO_INCREMENTAL", "0"),
        ]
    }

    fn flock(&self, op: i32) -> Option<std::fs::File> {
        foreign_cache::try_flock(&self.dir, op)
    }

    /// Take the shared lock, behind any waiting writer, and make the run's upper layer, naming
    /// who it waits for. The run's cap clock stands still while it waits. Err names the fault
    /// when the wait reaches `deadline` or the run is cancelled.
    fn attach(
        &self,
        cname: &str,
        tree: &Path,
        workdir: &str,
        deadline: Option<Instant>,
        log: &dyn Fn(&str),
    ) -> Result<Attached, &'static str> {
        let since_ms = self.clock.now_ms();
        let budget = deadline.map(|d| d.saturating_duration_since(Instant::now()));
        let waited_so_far = || Duration::from_millis(self.clock.now_ms().saturating_sub(since_ms));
        let mut told = false;
        let mut held = None;
        let shared = loop {
            let writer = foreign_cache::waiting_writer(&self.dir);
            if writer.is_none() {
                if let Some(f) = self.flock(libc::LOCK_SH) {
                    break f;
                }
            }
            if !told {
                held = Some(crate::cap::hold());
                let who = writer.unwrap_or_else(|| foreign_cache::holder(&self.dir));
                log(&format!("{cname}: {WAITING_FOR}{who}"));
                told = true;
            }
            if crate::runtime::cancelled() {
                return Err("cancelled");
            }
            if budget.is_some_and(|b| waited_so_far() >= b) {
                return Err("cache-wait");
            }
            std::thread::sleep(self.poll);
        };
        drop(held);
        let waited = if told {
            waited_so_far()
        } else {
            Duration::ZERO
        };
        if told {
            log(&format!(
                "{cname}: warm cache free after {}s",
                waited.as_secs()
            ));
        }
        let run = self.layer_dir(cname);
        let (upper, work) = (run.join("upper"), run.join("work"));
        match &self.share {
            Some(sh) if upper.is_dir() && work.is_dir() => {
                log(&format!("{cname}: continuing share {}", sh.key))
            }
            Some(sh) => {
                if !sh.keep {
                    log(&format!("share {} not found: building cold", sh.key));
                }
            }
            None => {
                self.remove(&run);
            }
        }
        let overlay = Overlay {
            lower: self.dir.join("target"),
            upper,
            work,
            ctr: CACHE_TARGET.into(),
        };
        if let Err(e) = overlay.lay() {
            log(&format!("{cname}: cannot make its layer: {e}"));
            self.remove(&run);
            return Err("cache-dir");
        }
        let guard_path = run.join("guard.json");
        let previous: Option<foreign_cache::guard::OverlayPlan> =
            if self.share.is_some() && guard_path.is_file() {
                std::fs::read(&guard_path)
                    .ok()
                    .and_then(|b| serde_json::from_slice(&b).ok())
            } else {
                None
            };
        match foreign_cache::guard::prepare_overlay(
            &overlay.lower,
            &overlay.upper,
            tree,
            workdir,
            previous.as_ref(),
        ) {
            Ok(Some(plan)) => {
                if let Err(e) = serde_json::to_vec(&plan)
                    .map_err(|e| e.to_string())
                    .and_then(|b| std::fs::write(&guard_path, b).map_err(|e| e.to_string()))
                {
                    log(&format!("{cname}: cannot record target guard: {e}"));
                    if self.share.is_none() {
                        self.remove(&run);
                    }
                    return Err("cache-dir");
                }
            }
            Ok(None) => {
                let _ = std::fs::remove_file(&guard_path);
            }
            Err(e) => {
                log(&format!("{cname}: cannot guard warm target: {e}"));
                if self.share.is_none() {
                    self.remove(&run);
                }
                return Err("cache-dir");
            }
        }
        Ok(Attached {
            _shared: shared,
            overlay,
            waited,
        })
    }

    /// Finish a share an earlier `--share-keep` call left: merge it if the lock is free.
    pub fn publish_share(&self, log: &dyn Fn(&str)) {
        let Some(sh) = &self.share else { return };
        if !self.share_dir(&sh.key).join("upper").is_dir() {
            log(&format!("share {} not found: nothing to publish", sh.key));
            return;
        }
        self.publish(&sh.key, log);
    }

    /// Merge a passing run's upper layer into the warm target once no other run reads it.
    /// Whiteouts are not merged: a file the run deleted stays in the warm target, which costs
    /// disk and never a wrong build. Either way the run's layer is gone afterwards.
    fn publish(&self, cname: &str, log: &dyn Fn(&str)) {
        let run = self.layer_dir(cname);
        let exclusive = (0..PUBLISH_ATTEMPTS).find_map(|n| {
            if n > 0 {
                std::thread::sleep(Duration::from_millis(10));
            }
            foreign_cache::Exclusive::try_take(&self.dir, cname)
        });
        match exclusive {
            Some(_ex) => {
                let held = Instant::now();
                let target = self.dir.join("target");
                let guard_path = run.join("guard.json");
                let plan = if guard_path.is_file() {
                    match std::fs::read(&guard_path)
                        .ok()
                        .and_then(|b| serde_json::from_slice::<foreign_cache::guard::OverlayPlan>(&b).ok())
                    {
                        Some(p) => Some(p),
                        None => {
                            log(&format!("{cname}: warm cache publish skipped: unreadable target guard (not a verdict)"));
                            self.remove(&run);
                            return;
                        }
                    }
                } else {
                    None
                };
                if let Some(plan) = &plan {
                    if !foreign_cache::guard::target_unchanged(&target, plan) {
                        log(&format!("{cname}: warm cache publish skipped: the warm target changed during the run (not a verdict)"));
                        self.remove(&run);
                        return;
                    }
                    if let Err((path, e)) = foreign_cache::guard::prepare_publish(&target, plan) {
                        log(&format!(
                            "{cname}: warm cache publish failed (not a verdict; the warm target is stale): {}: {e}",
                            path.display()
                        ));
                        log(&format!(
                            "{cname}: warm cache merge held the lock {}s",
                            held.elapsed().as_secs()
                        ));
                        self.remove(&run);
                        return;
                    }
                }
                match move_into(&run.join("upper"), &target) {
                    Ok(()) => {
                        if let Some(plan) = &plan {
                            if let Err(e) = foreign_cache::guard::finish_publish(&target, plan) {
                                log(&format!("{cname}: warm target record not written (not a verdict): {e}"));
                            }
                        }
                    }
                    Err((path, e)) => log(&format!(
                        "{cname}: warm cache publish failed (not a verdict; the warm target is stale): {}: {e}",
                        path.display()
                    )),
                }
                log(&format!("{cname}: warm cache merge held the lock {}s", held.elapsed().as_secs()));
            }
            None => log(&format!("{cname}: warm cache publish skipped: the lock is held by a running tier (not a verdict)")),
        }
        self.remove(&run);
    }
}

fn merge_step(rc: i32, secs: u64) -> String {
    format!("warm-cache merge, container rc={rc} after {secs}s")
}

/// Moves everything under `from` onto the same relative path under `to`, replacing what is
/// there; the two must share a filesystem. An overlay whiteout (a character device) stays
/// behind. Err names the path that stopped the merge.
fn move_into(from: &Path, to: &Path) -> Result<(), (PathBuf, std::io::Error)> {
    let at = |path: &Path| {
        let path = path.to_path_buf();
        move |e| (path, e)
    };
    for entry in std::fs::read_dir(from).map_err(at(from))? {
        let entry = entry.map_err(at(from))?;
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type().map_err(at(&src))?;
        if kind.is_char_device() {
            continue;
        }
        if kind.is_dir() {
            let created = match std::fs::create_dir(&dst) {
                Ok(()) => true,
                // A symlink to a directory is refused: moving through it would leave the target.
                Err(_) if std::fs::symlink_metadata(&dst).is_ok_and(|m| m.is_dir()) => false,
                Err(e) => return Err((src, e)),
            };
            move_into(&src, &dst)?;
            // Last, so a read-only mode does not stop the moves into it.
            if created {
                std::fs::metadata(&src)
                    .and_then(|m| std::fs::set_permissions(&dst, m.permissions()))
                    .map_err(at(&src))?;
            }
        } else {
            strip_xattrs(&src)
                .and_then(|()| std::fs::rename(&src, &dst))
                .map_err(at(&src))?;
        }
    }
    Ok(())
}

/// Only Linux's overlay leaves attributes to strip.
#[cfg(not(target_os = "linux"))]
fn strip_xattrs(_: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Removes every extended attribute of `path` itself but the host's `security.*` labels, which
/// an unprivileged process may not remove: a rootless overlay may leave
/// `user.overlay.*` on a file it copied up, which must not reach the next run's lower layer.
#[cfg(target_os = "linux")]
fn strip_xattrs(path: &Path) -> std::io::Result<()> {
    use std::ffi::{CStr, CString};
    use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};

    let c = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: a NUL-terminated path; a zero size only asks for the length.
    let size = unsafe { libc::llistxattr(c.as_ptr(), std::ptr::null_mut(), 0) };
    if size == 0 {
        return Ok(());
    }
    if size < 0 {
        let e = std::io::Error::last_os_error();
        return if e.raw_os_error() == Some(libc::ENOTSUP) {
            Ok(())
        } else {
            Err(e)
        };
    }
    let mut names = vec![0u8; size as usize];
    // SAFETY: the buffer is writable for the length passed.
    let got = unsafe { libc::llistxattr(c.as_ptr(), names.as_mut_ptr().cast(), names.len()) };
    let Ok(got) = usize::try_from(got) else {
        return Err(std::io::Error::last_os_error());
    };
    // Removing a `user.*` attribute needs write permission, which a build's read-only file lacks.
    let meta = std::fs::symlink_metadata(path)?;
    let read_only = meta.is_file() && meta.permissions().mode() & 0o200 == 0;
    if read_only {
        std::fs::set_permissions(
            path,
            std::fs::Permissions::from_mode(meta.permissions().mode() | 0o200),
        )?;
    }
    for name in names[..got]
        .split_inclusive(|b| *b == 0)
        .filter(|n| !n.starts_with(b"security."))
    {
        let name = CStr::from_bytes_with_nul(name).map_err(std::io::Error::other)?;
        // SAFETY: both strings are NUL-terminated.
        if unsafe { libc::lremovexattr(c.as_ptr(), name.as_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    if read_only {
        std::fs::set_permissions(path, meta.permissions())?;
    }
    Ok(())
}

const THREAD_ENV: [&str; 3] = [
    "CARGO_BUILD_JOBS",
    "RUST_TEST_THREADS",
    "NEXTEST_TEST_THREADS",
];

/// What the offline isolation profile checks out afresh for each check.
#[derive(Debug, Clone, Copy)]
pub struct Isolated<'a> {
    pub repo: &'a Path,
    pub commit: &'a str,
}

pub struct TierRun<'a> {
    pub cache: &'a Cache,
    pub rt: &'a dyn ContainerRuntime,
    /// Where a tier with `needs` runs.
    pub host: &'a dyn crate::tierhost::TierHost,
    pub repo: &'a str,
    pub decl: &'a Decl,
    pub tree: &'a Path,
    /// Set under the offline isolation profile: a check mounts its own checkout in place of `tree`,
    /// and no cache, deny list or overlay. The cache must hold no share.
    pub isolated: Option<Isolated<'a>>,
    pub results: &'a Path,
    pub key: &'a str,
    pub deadline: Option<Instant>,
    pub log: &'a (dyn Fn(&str) + Sync),
    /// The jobs the run was handed; every tier is told all of them.
    pub jobs: usize,
    pub pids_limit: u64,
    /// The shared compile cache as a tier's container reaches it.
    pub sccache_endpoint: Option<&'a str>,
    /// The host file of the deny list the run was handed.
    pub deny_list: Option<&'a Path>,
    /// The builder session the containers are started for, and the run directory that records them.
    pub session: Option<(&'a Path, &'a spira_config::session_containers::Owner)>,
}

impl TierRun<'_> {
    /// One tier, and then the end of the run's layers: for a share, the end of the share.
    pub fn run(&self, name: &str) -> (Outcome, u64) {
        let mut excused = Duration::ZERO;
        let r = self.run_tier(name, &mut excused);
        self.settle_share(r.0 == Outcome::Pass, &[(name, r.1)]);
        r
    }

    /// A share that passed and is not kept is published and removed; one that did not pass,
    /// or that is kept past a pass, is removed or left alone respectively.
    fn settle_share(&self, passed: bool, ran: &[(&str, u64)]) {
        let Some(sh) = &self.cache.share else { return };
        let dir = self.cache.share_dir(&sh.key);
        match (passed, sh.keep) {
            (true, true) => {}
            (true, false) => {
                let _merging: Vec<_> = ran
                    .iter()
                    .map(|(name, secs)| {
                        let running = crate::cap::running(name);
                        running.log(&self.log_path(name));
                        running.step(&merge_step(0, *secs));
                        running
                    })
                    .collect();
                self.cache.publish(&sh.key, self.log);
            }
            (false, _) => {
                self.cache.remove(&dir);
            }
        }
    }

    fn log_path(&self, tier: &str) -> PathBuf {
        self.results.join(format!("{tier}.log"))
    }

    /// `excused` is the cache wait already given back to the deadline; this tier's is added.
    fn run_tier(&self, name: &str, excused: &mut Duration) -> (Outcome, u64) {
        let running = crate::cap::running(name);
        let tier = &self.decl.tier[name];
        let t0 = Instant::now();
        if !tier.needs.is_empty() {
            return self.run_on_host(name, &running, t0);
        }
        static RUNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let cname = format!(
            "testenv-foreign-{}-{}-{}-{name}",
            &self.key[..self.key.len().min(12)],
            std::process::id(),
            RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let attached = match self.isolated {
            Some(_) => None,
            None => {
                if self.cache.prepare().is_err() {
                    return (Outcome::Fault("cache-dir"), 0);
                }
                for t in self.cache.reap_idle() {
                    (self.log)(&format!(
                        "{name}: removed {}, unused past the idle window",
                        t.display()
                    ));
                }
                match self.cache.attach(
                    &cname,
                    self.tree,
                    &self.decl.workdir,
                    self.deadline.map(|d| d + *excused),
                    self.log,
                ) {
                    Ok(a) => {
                        *excused += a.waited;
                        Some(a)
                    }
                    Err(reason) => return (Outcome::Fault(reason), t0.elapsed().as_secs()),
                }
            }
        };
        let _run_dir = self
            .cache
            .share
            .is_none()
            .then(|| RunDirGuard(self.cache.run_dir(&cname), self.cache.remover.clone()));
        if let Err(e) = tier.verify_fixtures() {
            (self.log)(&format!("{name}: {e}; the check did not start"));
            return (Outcome::Fault("fixture"), t0.elapsed().as_secs());
        }
        let mut env: Vec<(String, String)> = tier
            .env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (k, v) in self.cache.env() {
            if attached.is_some() && !tier.env.contains_key(k) {
                env.push((k.into(), v.into()));
            }
        }
        for k in THREAD_ENV {
            if !tier.env.contains_key(k) {
                env.push((k.into(), self.jobs.to_string()));
            }
        }
        let mut mounts = attached
            .as_ref()
            .map(|_| self.cache.mounts())
            .unwrap_or_default();
        // A tier with `needs` is told by the round that runs it.
        use spira_config::build::ENDPOINT_ENV;
        if let Some(url) = self
            .sccache_endpoint
            .filter(|_| !tier.env.contains_key(ENDPOINT_ENV))
        {
            env.push((ENDPOINT_ENV.into(), url.into()));
        }
        let (mut ro_mounts, fixture_env) = fixture_mounts(tier);
        env.extend(fixture_env);
        if let Some(list) = self.deny_list.filter(|_| attached.is_some()) {
            use spira_config::unit_tier::DENY_LIST_ENV;
            env.retain(|(k, _)| k != DENY_LIST_ENV);
            env.push((
                DENY_LIST_ENV.into(),
                system_paths::guest::FOREIGN_DENY_LIST.into(),
            ));
            mounts.push((
                list.to_path_buf(),
                system_paths::guest::FOREIGN_DENY_LIST.into(),
            ));
        }
        let mount = match self.isolated {
            None => self.tree.to_path_buf(),
            Some(of) => {
                // Under `upper`, which every backend's tree remover takes whatever owns it.
                let run = self.cache.run_dir(&cname);
                let dir = run.join("upper").join("tree");
                // Sealed before anything below it is opened.
                let made = std::fs::create_dir_all(run.join("upper"))
                    .map_err(|e| format!("{}: {e}", run.display()))
                    .and_then(|()| crate::offline::seal_off_the_host(&run))
                    .and_then(|()| crate::worktree::private_checkout(of.repo, &dir, of.commit))
                    .and_then(|()| crate::offline::open_to_any_identity(&dir, true));
                if let Err(e) = made {
                    (self.log)(&format!(
                        "{name}: cannot make its private checkout of {}: {e}; the check did not start",
                        of.commit
                    ));
                    return (Outcome::Fault("checkout"), t0.elapsed().as_secs());
                }
                if let Err(e) = copy_fixtures(tier, &run, &mut ro_mounts) {
                    (self.log)(&format!("{name}: {e}; the check did not start"));
                    return (Outcome::Fault("fixture"), t0.elapsed().as_secs());
                }
                dir
            }
        };
        let req = RunRequest {
            name: cname.clone(),
            image: self.decl.image_for(name).to_string(),
            mount,
            workdir: self.decl.workdir.clone(),
            env,
            mounts,
            ro_mounts,
            overlays: attached.iter().map(|a| a.overlay.clone()).collect(),
            argv: tier.argv.clone(),
            timeout: tier.timeout.or(self.decl.timeout).map(Duration::from_secs),
            deadline: self.deadline.map(|d| d + *excused),
            output: self.log_path(name),
            cpus: None,
            pids_limit: Some(self.pids_limit),
            ends_itself: true,
            offline: self.isolated.is_some(),
            rootfs: false,
            tmpfs: Vec::new(),
        };
        running.log(&req.output);
        if req.offline {
            running.step("access");
            let access = self.rt.check_access(&req);
            crate::offline::forget_probe(&req.mount);
            if !access.ok() {
                (self.log)(&format!(
                    "{name}: the check's container cannot use its private checkout (rc {}): {}; the check did not start",
                    access.rc,
                    access.output.trim()
                ));
                let out_of_time = req.deadline.is_some_and(|d| Instant::now() >= d);
                let reason = match access.rc {
                    RC_CANCELLED => "cancelled",
                    _ if out_of_time => "deadline-suites",
                    _ => "checkout",
                };
                return (Outcome::Fault(reason), t0.elapsed().as_secs());
            }
        }
        running.step("container");
        if let Some((run, owner)) = self.session {
            if let Err(e) = spira_config::session_containers::register(run, owner, &cname) {
                (self.log)(&format!("{name}: {cname} is not recorded for its session ({e}); the session's end will not find it"));
            }
        }
        let ran = self.rt.run_once(&req);
        let rc = ran.rc;
        if rc == crate::runtime::RC_BACKEND {
            (self.log)(&format!("{name}: {}", ran.output.trim()));
        }
        running.step(&merge_step(rc, t0.elapsed().as_secs()));
        self.rt.purge(&cname);
        if let Some((run, _)) = self.session {
            if !self.rt.exists(&cname) {
                spira_config::session_containers::release(run, &cname);
            }
        }
        let cached = attached.is_some();
        drop(attached);
        if cached && self.cache.share.is_none() {
            if rc == 0 {
                self.cache.publish(&cname, self.log);
            } else {
                self.cache.remove(&self.cache.run_dir(&cname));
            }
        }
        let outcome = match rc {
            0 => Outcome::Pass,
            RC_DEADLINE => Outcome::Fault("deadline-suites"),
            RC_CANCELLED => Outcome::Fault("cancelled"),
            RC_PODMAN => Outcome::Fault("container-run"),
            crate::runtime::RC_BACKEND => Outcome::Fault("container-backend"),
            _ => Outcome::Red,
        };
        (outcome, t0.elapsed().as_secs())
    }

    /// A tier with `needs`: checked against the host before anything starts, then run there.
    fn run_on_host(
        &self,
        name: &str,
        running: &crate::cap::Running,
        t0: Instant,
    ) -> (Outcome, u64) {
        let tier = &self.decl.tier[name];
        let missing = self.host.missing(&tier.needs);
        if !missing.is_empty() {
            for (need, why) in &missing {
                (self.log)(&format!(
                    "{name}: needs {need}, which is missing: {why}. Run it where {need} is provided, or remove {need} from the tier's needs in {DECL}"
                ));
            }
            return (Outcome::Fault("tier-needs"), 0);
        }
        let req = RunRequest {
            name: format!(
                "testenv-foreign-{}-{name}",
                &self.key[..self.key.len().min(12)]
            ),
            image: self.decl.image_for(name).to_string(),
            mount: self.tree.to_path_buf(),
            workdir: self.decl.workdir.clone(),
            env: tier
                .env
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .chain(crate::tierhost::env_of_needs(&tier.needs))
                .collect(),
            mounts: vec![],
            ro_mounts: vec![],
            overlays: vec![],
            argv: tier.argv.clone(),
            timeout: tier.timeout.or(self.decl.timeout).map(Duration::from_secs),
            deadline: self.deadline,
            output: self.log_path(name),
            cpus: None,
            pids_limit: Some(self.pids_limit),
            ends_itself: false,
            offline: false,
            rootfs: false,
            tmpfs: Vec::new(),
        };
        running.log(&req.output);
        running.step("host");
        let rc = self.host.run_once(&req, self.repo).rc;
        let outcome = match rc {
            0 => Outcome::Pass,
            RC_DEADLINE => Outcome::Fault("deadline-suites"),
            RC_CANCELLED => Outcome::Fault("cancelled"),
            RC_PODMAN => Outcome::Fault("tier-host"),
            _ => Outcome::Red,
        };
        (outcome, t0.elapsed().as_secs())
    }

    /// Every tier at once, each in its own container, or one after another under a share, which
    /// has one upper to write; results come back in `tiers` order.
    pub fn run_all(&self, tiers: &[String]) -> Vec<(Outcome, u64)> {
        if self.cache.share.is_some() {
            let mut excused = Duration::ZERO;
            let out: Vec<_> = tiers
                .iter()
                .map(|t| self.run_tier(t, &mut excused))
                .collect();
            let ran: Vec<_> = tiers
                .iter()
                .zip(&out)
                .map(|(t, (_, secs))| (t.as_str(), *secs))
                .collect();
            self.settle_share(out.iter().all(|(o, _)| *o == Outcome::Pass), &ran);
            return out;
        }
        let clock = crate::cap::handle();
        std::thread::scope(|sc| {
            let hs: Vec<_> = tiers
                .iter()
                .map(|t| {
                    let clock = clock.clone();
                    sc.spawn(move || {
                        clock.adopt();
                        self.run(t)
                    })
                })
                .collect();
            hs.into_iter()
                .map(|h| h.join().unwrap_or((Outcome::Fault("container-run"), 0)))
                .collect()
        })
    }
}

/// The first thing a failed tier's log says to fix: a compiler diagnostic with its
/// `file:line`, else the first error line, else the log's last line.
pub fn first_error(log: &str) -> Option<String> {
    let lines: Vec<&str> = log.lines().collect();
    let at = |from: usize| {
        lines[from..].iter().find_map(|l| {
            l.trim_start()
                .strip_prefix("--> ")
                .map(|loc| loc.trim().to_string())
        })
    };
    if let Some(i) = lines.iter().position(|l| {
        let t = l.trim_start();
        t.starts_with("error")
            && !t.starts_with("error: could not compile")
            && !t.starts_with("error: aborting")
            && !is_yaml_fragment(t)
    }) {
        let msg = lines[i].trim();
        return Some(match at(i) {
            Some(loc) => format!("{loc}: {msg}"),
            None => msg.to_string(),
        });
    }
    if let Some(i) = lines
        .iter()
        .position(|l| l.trim_start().starts_with("warning") && !l.contains("generated"))
    {
        if let Some(loc) = at(i) {
            return Some(format!("{loc}: {}", lines[i].trim()));
        }
    }
    let failure = |l: &str| {
        let t = l.trim();
        let low = t.to_lowercase();
        !is_yaml_fragment(t)
            && (t.starts_with(['✘', '✗', '×'])
                || low.contains("error:")
                || low.contains("failed")
                || low.contains("failing"))
    };
    lines
        .iter()
        .find(|l| failure(l))
        .or_else(|| {
            lines
                .iter()
                .rev()
                .find(|l| !l.trim().is_empty() && !is_server_banner(l))
        })
        .or_else(|| lines.iter().rev().find(|l| !l.trim().is_empty()))
        .map(|l| l.trim().to_string())
}

fn is_server_banner(l: &str) -> bool {
    let low = l.to_lowercase();
    (low.contains("serving on") || low.contains("listening on")) && low.contains("http")
}

/// The last `n` lines of a tier's log, for evidence that outlives the scratch tree.
pub fn tail(log: &str, n: usize) -> String {
    let lines: Vec<&str> = log.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

fn is_yaml_fragment(t: &str) -> bool {
    let rest = t
        .trim_start_matches("error")
        .trim_start_matches(|c: char| c == ':' || c.is_whitespace());
    matches!(rest, "" | "|" | "|-" | "|+" | ">" | ">-" | ">+")
}

pub fn tier_status(o: &Outcome) -> gate::tier::Status {
    match o {
        Outcome::Pass => gate::tier::Status::Ok,
        Outcome::Red => gate::tier::Status::Red,
        Outcome::Fault(_) => gate::tier::Status::Fault,
    }
}

pub fn tier_line(name: &str, o: Outcome, secs: u64) -> String {
    match o {
        Outcome::Pass => format!("  {name:<32} ok      {secs}s"),
        Outcome::Red => format!("  {name:<32} RED     after {secs}s"),
        Outcome::Fault(r) => format!("  {name:<32} FAULT   {r} after {secs}s"),
    }
}

#[cfg(test)]
mod tests {
    #[test_id(tv4c9qd)]
    #[test]
    fn only_a_warm_target_over_the_cutoff_is_emptied_and_zero_is_no_cutoff() {
        let root = testkit::TempDir::new("foreign-cutoff");
        for (repo, bytes) in [("big", 1 << 20), ("small", 1)] {
            let t = root.path().join(repo).join("target");
            std::fs::create_dir_all(&t).unwrap();
            std::fs::write(t.join("o"), vec![1u8; bytes]).unwrap();
        }
        assert!(enforce_cutoffs(root.path(), 0).is_empty());
        let gone = enforce_cutoffs(root.path(), 1 << 19);
        assert_eq!(gone.len(), 1, "{gone:?}");
        assert!(!root.path().join("big/target/o").exists());
        assert!(root.path().join("small/target/o").exists());
    }

    #[test_id(tzt36hw)]
    #[test]
    fn a_fixture_that_changed_after_the_run_began_is_refused_when_its_check_starts() {
        let d = testkit::TempDir::new("foreign-fixture-changed");
        std::fs::write(d.path().join("data"), "one").unwrap();
        let digest = spira_config::check_policy::digest_path(&d.path().join("data")).unwrap();
        let policy = spira_config::check_policy::CheckPolicy::parse(
            "r",
            &format!(
                "[[check]]\nname = \"c\"\nargv = [\"x\"]\nimage = \"i\"\nfixtures = [\"f\"]\n[[fixture]]\nname = \"f\"\npath = \"{}\"\nsha256 = \"{digest}\"\n",
                d.path().join("data").display()
            ),
        )
        .unwrap();
        let decl = Decl::from_policy(&policy);
        decl.tier["c"].verify_fixtures().unwrap();
        std::fs::write(d.path().join("data"), "two").unwrap();
        let e = decl.tier["c"].verify_fixtures().unwrap_err();
        assert!(e.contains("fixture f") && e.contains(&digest), "{e}");
    }

    use super::*;
    use std::ffi::CStr;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{mpsc::Receiver, mpsc::Sender, Mutex};
    #[cfg(not(target_os = "macos"))]
    use std::{ffi::CString, os::unix::ffi::OsStrExt};

    fn run_dir_in(root: &Path, name: &str) -> PathBuf {
        let d = root.join("repo/runs").join(name);
        std::fs::create_dir_all(d.join("upper")).unwrap();
        std::fs::write(d.join("upper/f"), vec![0u8; 8192]).unwrap();
        d
    }

    #[test_id(tfj3k10)]
    #[test]
    fn the_reaper_takes_an_aged_unreferenced_run_dir_and_keeps_a_referenced_or_fresh_one() {
        let tmp = testkit::TempDir::new("foreign-reap");
        let root = tmp.path().to_path_buf();
        let (aged, held, work) = (
            run_dir_in(&root, "aged"),
            run_dir_in(&root, "held"),
            run_dir_in(&root, "work"),
        );
        std::fs::create_dir_all(work.join("work/work")).unwrap();
        let none = |_: &Path| false;
        let held2 = held.clone();
        let busy = move |p: &Path| p == held2;
        assert!(
            reap_stale_runs(&root, Duration::from_secs(3600), false, &none).is_empty(),
            "fresh dirs stay"
        );
        let aged_at = std::time::SystemTime::now() - Duration::from_secs(2 * 3600);
        for d in [&aged, &held, &work] {
            std::fs::File::open(d)
                .unwrap()
                .set_modified(aged_at)
                .unwrap();
        }
        let gone = reap_stale_runs(&root, Duration::from_secs(3600), true, &busy);
        assert_eq!(gone.len(), 2, "a dry run reports without removing");
        assert!(aged.exists());
        let gone = reap_stale_runs(&root, Duration::from_secs(3600), false, &busy);
        assert_eq!(gone.len(), 2);
        assert!(gone.iter().all(|(_, b)| *b >= 8192), "{gone:?}");
        assert!(
            !aged.exists() && !work.exists(),
            "aged dirs, overlay workdir included, are gone"
        );
        assert!(held.exists(), "a referenced dir stays");
    }

    #[test_id(tz25f4l)]
    #[test]
    fn the_run_dir_guard_removes_the_dir_on_drop() {
        let tmp = testkit::TempDir::new("foreign-guard");
        let root = tmp.path().to_path_buf();
        let d = run_dir_in(&root, "x");
        drop(RunDirGuard(
            d.clone(),
            crate::runtime::podman_tree_remover(),
        ));
        assert!(!d.exists());
    }

    #[test_id(tr94knk)]
    #[test]
    fn lint_names_only_declared_tiers() {
        let d = Decl::parse("image = \"i\"\nlint = [\"a\"]\n[tier.a]\nargv=[\"x\"]\n").unwrap();
        assert_eq!(d.lint, vec!["a"]);
        let e = Decl::parse("image = \"i\"\nlint = [\"z\"]\n[tier.a]\nargv=[\"x\"]\n").unwrap_err();
        assert!(e.contains("undeclared tier z"), "{e}");
    }

    #[test_id(t2g6otv)]
    #[test]
    fn the_first_error_names_file_and_line() {
        let log = "   Compiling x\nerror: this argument is a mutable reference\n  --> src/binder.rs:222:9\n   |\nerror: could not compile `x`\n";
        assert_eq!(
            first_error(log).unwrap(),
            "src/binder.rs:222:9: error: this argument is a mutable reference"
        );
        assert_eq!(first_error("ok\nboom\n").unwrap(), "boom");
        assert_eq!(
            first_error("  error: |-\n    npm ERR! missing\nerror: ENOENT x\n").unwrap(),
            "error: ENOENT x"
        );
        assert_eq!(first_error(""), None);
        let pw = "Running 2 tests\n  ✘  1 a.spec.ts:3:1 › loads (1.2s)\n  Error: expect(received).toBe(expected)\n  1 failed\n  1 passed\nserving on http://127.0.0.1:18080\n";
        assert_eq!(
            first_error(pw).unwrap(),
            "✘  1 a.spec.ts:3:1 › loads (1.2s)"
        );
        assert_eq!(
            first_error("Running\n  1 failed\nserving on http://x\n").unwrap(),
            "1 failed"
        );
        assert_eq!(
            first_error("Running\ntimed out waiting\ndumpstar serving on http://127.0.0.1:18080\n")
                .unwrap(),
            "timed out waiting"
        );
        assert_eq!(tail("a\nb\nc\n", 2), "b\nc");
    }

    #[test_id(te7y10e)]
    #[test]
    fn another_repositorys_target_unused_past_the_idle_window_is_removed_and_a_fresh_one_kept() {
        let root = testkit::TempDir::new("foreign-idle");
        let idle = Some(Duration::from_secs(3600));
        let stale = Cache::new(root.path(), "stale");
        let fresh = Cache::new(root.path(), "fresh");
        let me = Cache::new(root.path(), "me").bounded(Bound { idle });
        for c in [&stale, &fresh, &me] {
            c.prepare().unwrap();
        }
        let old = std::time::SystemTime::now() - Duration::from_secs(7200);
        std::fs::File::open(stale.dir.join("target"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        let gone = me.reap_idle();
        assert_eq!(gone, vec![stale.dir.join("target")]);
        assert!(
            !stale.dir.join("target").exists()
                && fresh.dir.join("target").is_dir()
                && me.dir.join("target").is_dir()
        );
    }

    #[test_id(txhxhg4)]
    #[test]
    fn a_held_target_is_never_reaped_however_old() {
        let root = testkit::TempDir::new("foreign-idle-held");
        let busy = Cache::new(root.path(), "busy");
        let me = Cache::new(root.path(), "me").bounded(Bound {
            idle: Some(Duration::from_secs(1)),
        });
        busy.prepare().unwrap();
        me.prepare().unwrap();
        std::fs::File::open(busy.dir.join("target"))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(60))
            .unwrap();
        let _held = busy.flock(libc::LOCK_SH).unwrap();
        assert!(me.reap_idle().is_empty());
        assert!(busy.dir.join("target").is_dir());
    }

    #[test_id(ta4jmpa)]
    #[test]
    fn a_tier_image_overrides_the_repo_image_for_that_tier_only() {
        let d = Decl::parse(
            "image = \"r\"\n[tier.a]\nargv=[\"x\"]\n[tier.b]\nargv=[\"x\"]\nimage = \"n\"\n",
        )
        .unwrap();
        assert_eq!(d.image_for("a"), "r");
        assert_eq!(d.image_for("b"), "n");
        let e = Decl::parse("image = \"r\"\n[tier.a]\nargv=[\"x\"]\nimage = \" \"\n").unwrap_err();
        assert!(e.contains("tier a: image is empty"), "{e}");
    }

    #[test_id(t866a9b)]
    #[test]
    fn a_foreign_tier_runs_under_the_configured_pids_limit() {
        let root = testkit::TempDir::new("foreign-pids");
        let tree = testkit::TempDir::new("foreign-pids-tree");
        let results = testkit::TempDir::new("foreign-pids-results");
        let cache = Cache::new(root.path(), "r");
        let decl = Decl::parse("image = \"i\"\n[tier.a]\nargv=[\"x\"]\n").unwrap();
        let rt = crate::fixture::fake::FakeRuntime::new();
        let log = |_: &str| {};
        let run = TierRun {
            cache: &cache,
            rt: &rt,
            host: &crate::fixture::fake::NO_HOST,
            repo: "r",
            decl: &decl,
            tree: tree.path(),
            results: results.path(),
            key: "k",
            deadline: None,
            log: &log,
            jobs: 4,
            pids_limit: 12345,
            sccache_endpoint: None,
            deny_list: None,
            session: None,
            isolated: None,
        };
        run.run("a");
        let calls = rt.once_calls.lock().unwrap();
        assert_eq!(calls.len(), 1, "the tier ran once");
        let args = crate::runtime::podman_run_args(&calls[0]);
        let i = args
            .iter()
            .position(|a| a == crate::runtime::PIDS_LIMIT_FLAG)
            .unwrap_or_else(|| panic!("{args:?}"));
        assert_eq!(args[i + 1], "12345");
    }

    fn container_end_of(
        decl: &str,
        deadline: Instant,
        rc: Option<i32>,
    ) -> (Outcome, u64, Vec<String>) {
        let root = testkit::TempDir::new("foreign-end");
        let tree = testkit::TempDir::new("foreign-end-tree");
        let results = testkit::TempDir::new("foreign-end-results");
        let cache = Cache::new(root.path(), "r");
        let decl = Decl::parse(decl).unwrap();
        let rt = crate::fixture::fake::FakeRuntime::new();
        if let Some(rc) = rc {
            rt.once_rc.lock().unwrap().insert("a".into(), rc);
        }
        let log = |_: &str| {};
        let mut run = shared_run(&cache, &rt, &decl, tree.path(), results.path(), &log);
        run.deadline = Some(deadline);
        let (o, _) = run.run("a");
        let args = crate::runtime::podman_run_args(&rt.once_calls.lock().unwrap()[0]);
        let i = args
            .iter()
            .position(|a| a == crate::runtime::TIMEOUT_FLAG)
            .unwrap_or_else(|| panic!("no end in {args:?}"));
        let end: u64 = args[i + 1].parse().unwrap();
        let purged = rt.purged.lock().unwrap().clone();
        (o, end, purged)
    }

    const GRACE: u64 = crate::runtime::CONTAINER_END_GRACE.as_secs();

    #[test_id(tm5c1kq)]
    #[test]
    fn a_tier_container_ends_itself_at_the_run_deadline_when_it_has_no_timeout() {
        let (_, end, _) = container_end_of(
            "image = \"i\"\n[tier.a]\nargv=[\"x\"]\n",
            Instant::now() + Duration::from_secs(600),
            None,
        );
        assert!((590 + GRACE..=600 + GRACE).contains(&end), "{end}");
    }

    #[test_id(tr8w3np)]
    #[test]
    fn a_tier_container_ends_itself_at_the_tiers_timeout_when_that_is_sooner() {
        let (_, end, _) = container_end_of(
            "image = \"i\"\n[tier.a]\nargv=[\"x\"]\ntimeout = 30\n",
            Instant::now() + Duration::from_secs(600),
            None,
        );
        assert!((20 + GRACE..=30 + GRACE).contains(&end), "{end}");
    }

    #[test_id(tc2d9vz)]
    #[test]
    fn a_tier_that_waited_for_the_cache_has_the_wait_added_to_its_containers_end() {
        let w = Waiting::new("foreign-end-wait");
        let lock = std::sync::Mutex::new(foreign_cache::Exclusive::try_take(
            &w.cache.dir,
            "round-vm x",
        ));
        let lines = std::sync::Mutex::new(Vec::new());
        let log = frees_after_a_wait(&w.clock, &lock, &lines);
        let start = Instant::now();
        w.run(start + Duration::from_secs(60), &log).run("a");
        let req = w.rt.once_calls.lock().unwrap()[0].clone();
        let end = req.container_end(start).unwrap();
        assert_eq!(
            end,
            Duration::from_secs(60) + HELD + crate::runtime::CONTAINER_END_GRACE
        );
        let args = crate::runtime::podman_run_args(&req);
        assert!(
            args.iter().any(|a| a == crate::runtime::TIMEOUT_FLAG),
            "{args:?}"
        );
    }

    #[test_id(td4h7sj)]
    #[test]
    fn a_tier_cut_at_the_deadline_is_still_a_deadline_fault_and_its_container_is_purged() {
        let (o, _, purged) = container_end_of(
            "image = \"i\"\n[tier.a]\nargv=[\"x\"]\n",
            Instant::now() + Duration::from_secs(600),
            Some(crate::runtime::RC_DEADLINE),
        );
        assert_eq!(o, Outcome::Fault("deadline-suites"));
        assert_eq!(purged.len(), 1, "{purged:?}");
        assert!(purged[0].starts_with("testenv-foreign-"), "{purged:?}");
    }

    fn shared_run<'a>(
        cache: &'a Cache,
        rt: &'a crate::fixture::fake::FakeRuntime,
        decl: &'a Decl,
        tree: &'a Path,
        results: &'a Path,
        log: &'a (dyn Fn(&str) + Sync),
    ) -> TierRun<'a> {
        TierRun {
            cache,
            rt,
            host: &crate::fixture::fake::NO_HOST,
            repo: "r",
            decl,
            tree,
            results,
            key: "k",
            deadline: None,
            log,
            jobs: 4,
            pids_limit: 1,
            sccache_endpoint: None,
            deny_list: None,
            session: None,
            isolated: None,
        }
    }

    fn share(key: &str, keep: bool) -> Option<Share> {
        Some(Share {
            key: key.into(),
            keep,
        })
    }

    #[test_id(t69w7ti)]
    #[test]
    fn two_calls_in_one_share_use_one_upper_and_only_the_last_publishes_it() {
        let root = testkit::TempDir::new("foreign-share");
        let tree = testkit::TempDir::new("foreign-share-tree");
        let results = testkit::TempDir::new("foreign-share-results");
        let decl = Decl::parse("image = \"i\"\n[tier.a]\nargv=[\"x\"]\n").unwrap();
        let rt = crate::fixture::fake::FakeRuntime::new();
        let log = |_: &str| {};
        let first_cache = Cache::new(root.path(), "r").shared(share("g", true));
        shared_run(&first_cache, &rt, &decl, tree.path(), results.path(), &log).run("a");
        let upper = first_cache.share_dir("g").join("upper");
        assert!(upper.is_dir(), "a kept share survives its pass");
        std::fs::write(upper.join("built.o"), "x").unwrap();
        assert!(
            !first_cache.dir.join("target/built.o").exists(),
            "a kept share publishes nothing"
        );
        let last_cache = Cache::new(root.path(), "r").shared(share("g", false));
        shared_run(&last_cache, &rt, &decl, tree.path(), results.path(), &log).run("a");
        let calls = rt.once_calls.lock().unwrap();
        assert_eq!(
            (calls[0].mount.clone(), calls[0].overlays[0].upper.clone()),
            (calls[1].mount.clone(), calls[1].overlays[0].upper.clone())
        );
        assert_eq!(calls[1].overlays[0].upper, upper);
        assert!(
            last_cache.dir.join("target/built.o").exists(),
            "the finishing call publishes the first call's build"
        );
        assert!(
            !last_cache.share_dir("g").exists(),
            "the finished share is gone"
        );
    }

    #[test_id(tit8ka6)]
    #[test]
    fn a_publish_never_waits_for_a_held_lock() {
        use std::os::fd::AsRawFd;
        let root = testkit::TempDir::new("foreign-publish-held");
        let cache = Cache::new(root.path(), "r").shared(share("g", false));
        cache.prepare().unwrap();
        let upper = cache.share_dir("g").join("upper");
        std::fs::create_dir_all(&upper).unwrap();
        std::fs::write(upper.join("built.o"), "x").unwrap();
        let holder = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(cache.dir.join("lock"))
            .unwrap();
        // SAFETY: flock on a descriptor we own.
        assert_eq!(unsafe { libc::flock(holder.as_raw_fd(), libc::LOCK_SH) }, 0);
        let lines = std::sync::Mutex::new(Vec::<String>::new());
        let log = |m: &str| lines.lock().unwrap().push(m.to_string());
        cache.publish("g", &log);
        let text = lines.lock().unwrap().join("\n");
        assert!(
            text.contains("warm cache publish skipped")
                && text.contains("not a verdict")
                && !text.contains("waiting"),
            "{text}"
        );
        assert!(!cache.dir.join("target/built.o").exists());
        assert!(!cache.share_dir("g").exists());
    }

    #[test_id(tcbvul9)]
    #[test]
    fn a_tier_started_for_a_builder_session_is_recorded_while_it_runs_and_forgotten_once_removed() {
        use spira_config::session_containers::{owned, Owner, Who};
        let root = testkit::TempDir::new("foreign-session");
        let run = testkit::TempDir::new("foreign-session-run");
        let tree = testkit::TempDir::new("foreign-session-tree");
        let results = testkit::TempDir::new("foreign-session-results");
        let decl = Decl::parse("image = \"i\"\n[tier.unit]\nargv=[\"x\"]\n").unwrap();
        let rt = crate::fixture::fake::FakeRuntime::new();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let (watch, at) = (seen.clone(), run.path().to_path_buf());
        *rt.on_run_once.lock().unwrap() = Some(Box::new(move |_| {
            watch.lock().unwrap().extend(owned(&at, Who::Bead("sp-b1")))
        }));
        let cache = Cache::new(root.path(), "r");
        let owner = Owner {
            bead: "sp-b1".into(),
            unit: "u".into(),
        };
        let log = |_: &str| {};
        let mut tier_run = shared_run(&cache, &rt, &decl, tree.path(), results.path(), &log);
        tier_run.session = Some((run.path(), &owner));
        tier_run.run("unit");
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "recorded when it started: {seen:?}");
        assert!(
            seen[0].starts_with("testenv-foreign-") && seen[0].ends_with("-unit"),
            "{seen:?}"
        );
        assert!(
            owned(run.path(), Who::Bead("sp-b1")).is_empty(),
            "removed, so no longer recorded"
        );
    }

    #[test_id(t5zykp1)]
    #[test]
    fn a_tier_run_outside_any_session_records_nothing() {
        let root = testkit::TempDir::new("foreign-nosession");
        let run = testkit::TempDir::new("foreign-nosession-run");
        let tree = testkit::TempDir::new("foreign-nosession-tree");
        let results = testkit::TempDir::new("foreign-nosession-results");
        let decl = Decl::parse("image = \"i\"\n[tier.unit]\nargv=[\"x\"]\n").unwrap();
        let rt = crate::fixture::fake::FakeRuntime::new();
        let at = run.path().to_path_buf();
        let wrote = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let w = wrote.clone();
        *rt.on_run_once.lock().unwrap() = Some(Box::new(move |_| {
            w.store(
                at.join(spira_config::session_containers::DIR).exists(),
                std::sync::atomic::Ordering::SeqCst,
            )
        }));
        let cache = Cache::new(root.path(), "r");
        let log = |_: &str| {};
        shared_run(&cache, &rt, &decl, tree.path(), results.path(), &log).run("unit");
        assert!(!wrote.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[cfg(not(target_os = "macos"))]
    fn c_path(p: &Path) -> CString {
        CString::new(p.as_os_str().as_bytes()).unwrap()
    }

    const PLANTED: &CStr = c"user.t";

    /// `strip_xattrs` has nothing to do on a Mac, so there is nothing to plant.
    #[cfg(target_os = "macos")]
    fn set_user_xattr(_: &Path) -> bool {
        false
    }

    #[cfg(target_os = "macos")]
    fn planted_xattr_errno(_: &Path) -> Option<i32> {
        None
    }

    /// False when the temp filesystem refuses user xattrs.
    #[cfg(not(target_os = "macos"))]
    fn set_user_xattr(p: &Path) -> bool {
        // SAFETY: NUL-terminated strings and a value of the stated length.
        unsafe {
            libc::lsetxattr(
                c_path(p).as_ptr(),
                PLANTED.as_ptr(),
                b"1".as_ptr().cast(),
                1,
                0,
            ) == 0
        }
    }

    /// Why reading the planted key failed; `None` when the file still carries it.
    #[cfg(not(target_os = "macos"))]
    fn planted_xattr_errno(p: &Path) -> Option<i32> {
        let (path, none) = (c_path(p), std::ptr::null_mut());
        // SAFETY: NUL-terminated strings; a size query writes nothing.
        let got = unsafe { libc::lgetxattr(path.as_ptr(), PLANTED.as_ptr(), none, 0) };
        (got < 0)
            .then(std::io::Error::last_os_error)?
            .raw_os_error()
    }

    fn published(cache: &Cache) -> String {
        let lines = std::sync::Mutex::new(Vec::<String>::new());
        cache.publish("c", &|m: &str| lines.lock().unwrap().push(m.to_string()));
        let text = lines.lock().unwrap().join("\n");
        text
    }

    #[test_id(tv42i0u)]
    #[test]
    fn a_publish_moves_the_upper_files_into_the_target() {
        use std::os::unix::fs::MetadataExt;
        let root = testkit::TempDir::new("foreign-publish-moves");
        let cache = Cache::new(root.path(), "r");
        cache.prepare().unwrap();
        let (run, target) = (cache.run_dir("c"), cache.dir.join("target"));
        let upper = run.join("upper");
        for d in [upper.join("deps"), target.join("deps")] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o710)
            .create(upper.join("new"))
            .unwrap();
        std::fs::create_dir(upper.join("new/inner")).unwrap();
        let dir_mode = std::fs::metadata(upper.join("new")).unwrap().mode();
        std::fs::write(upper.join("deps/a.o"), "new").unwrap();
        std::fs::write(upper.join("new/inner/b.o"), "b").unwrap();
        std::os::unix::fs::symlink("a.o", upper.join("deps/link")).unwrap();
        std::fs::write(target.join("deps/a.o"), "old").unwrap();
        std::fs::write(target.join("deps/gone.o"), "kept").unwrap();
        // The kernel lets anyone make the 0:0 device, which is what an overlay whiteout is; macOS has
        // neither.
        #[cfg(target_os = "linux")]
        // SAFETY: a NUL-terminated path.
        assert_eq!(
            unsafe {
                libc::mknod(
                    c_path(&upper.join("deps/gone.o")).as_ptr(),
                    libc::S_IFCHR | 0o600,
                    0,
                )
            },
            0
        );
        let marked = set_user_xattr(&upper.join("deps/a.o"));
        // A copied-up read-only artifact: removing its xattr needs write permission.
        std::fs::write(upper.join("deps/ro.o"), "ro").unwrap();
        set_user_xattr(&upper.join("deps/ro.o"));
        std::fs::set_permissions(
            upper.join("deps/ro.o"),
            std::fs::Permissions::from_mode(0o444),
        )
        .unwrap();
        let inode = std::fs::metadata(upper.join("deps/a.o")).unwrap().ino();

        let text = published(&cache);

        assert!(!text.contains("failed"), "{text}");
        assert!(text.contains("warm cache merge held the lock"), "{text}");
        let moved = target.join("deps/a.o");
        assert_eq!(
            std::fs::metadata(&moved).unwrap().ino(),
            inode,
            "moved, not copied"
        );
        assert_eq!(std::fs::read_to_string(&moved).unwrap(), "new");
        if marked {
            assert_eq!(
                planted_xattr_errno(&moved),
                Some(libc::ENODATA),
                "{PLANTED:?} survived"
            );
            assert_eq!(
                planted_xattr_errno(&target.join("deps/ro.o")),
                Some(libc::ENODATA),
                "{PLANTED:?} survived on a read-only file"
            );
        }
        assert_eq!(
            std::fs::metadata(target.join("deps/ro.o")).unwrap().mode() & 0o777,
            0o444
        );
        assert_eq!(
            std::fs::read_to_string(target.join("deps/gone.o")).unwrap(),
            "kept",
            "a whiteout is not carried over"
        );
        assert_eq!(
            std::fs::read_link(target.join("deps/link")).unwrap(),
            Path::new("a.o")
        );
        assert_eq!(
            std::fs::read_to_string(target.join("new/inner/b.o")).unwrap(),
            "b"
        );
        assert_eq!(
            std::fs::metadata(target.join("new")).unwrap().mode(),
            dir_mode
        );
        assert!(!run.exists(), "the run dir is gone");
    }

    #[test_id(ts2jcct)]
    #[test]
    fn a_publish_that_cannot_move_a_file_names_it_and_removes_the_run() {
        let root = testkit::TempDir::new("foreign-publish-fails");
        let cache = Cache::new(root.path(), "r");
        cache.prepare().unwrap();
        let upper = cache.run_dir("c").join("upper");
        std::fs::create_dir_all(&upper).unwrap();
        std::fs::write(upper.join("clash"), "a file").unwrap();
        std::fs::create_dir_all(cache.dir.join("target/clash")).unwrap();

        let text = published(&cache);

        let want = format!(
            "c: warm cache publish failed (not a verdict; the warm target is stale): {}: ",
            upper.join("clash").display()
        );
        assert!(text.contains(&want), "{text}");
        assert!(text.contains("warm cache merge held the lock"), "{text}");
        assert!(!cache.run_dir("c").exists());
    }

    #[test_id(tsleyqk)]
    #[test]
    fn a_publish_never_moves_a_file_through_a_symlink_out_of_the_target() {
        let root = testkit::TempDir::new("foreign-publish-symlink");
        let cache = Cache::new(root.path(), "r");
        cache.prepare().unwrap();
        let upper = cache.run_dir("c").join("upper");
        let outside = root.path().join("outside");
        std::fs::create_dir_all(upper.join("d")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(upper.join("d/f"), "x").unwrap();
        std::os::unix::fs::symlink(&outside, cache.dir.join("target/d")).unwrap();

        let text = published(&cache);

        assert!(
            text.contains(&format!(
                "the warm target is stale): {}: ",
                upper.join("d").display()
            )),
            "{text}"
        );
        assert!(!outside.join("f").exists());
        assert!(!cache.run_dir("c").exists());
    }

    fn flock_intent(dir: &Path, who: &str) -> std::fs::File {
        use std::os::fd::AsRawFd;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("intent"))
            .unwrap();
        // SAFETY: flock on a descriptor we own.
        assert_eq!(
            unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        std::io::Write::write_all(&mut f, who.as_bytes()).unwrap();
        f
    }

    struct Waiting {
        _root: testkit::TempDir,
        tree: testkit::TempDir,
        results: testkit::TempDir,
        cache: Cache,
        decl: Decl,
        rt: crate::fixture::fake::FakeRuntime,
        clock: ports::VirtualClock,
    }

    impl Waiting {
        fn new(tag: &str) -> Waiting {
            let root = testkit::TempDir::new(tag);
            let clock = ports::VirtualClock::new(0);
            let cache = Cache::new(root.path(), "r")
                .polled(Duration::from_millis(1))
                .clocked(Arc::new(clock.clone()));
            cache.prepare().unwrap();
            let rt = crate::fixture::fake::FakeRuntime::new();
            // A red tier publishes nothing.
            rt.once_rc
                .lock()
                .unwrap()
                .extend([("a".to_string(), 1), ("b".to_string(), 1)]);
            Waiting {
                cache,
                _root: root,
                tree: testkit::TempDir::new("foreign-wait-tree"),
                results: testkit::TempDir::new("foreign-wait-results"),
                decl: Decl::parse(
                    "image = \"i\"\n[tier.a]\nargv=[\"x\"]\n[tier.b]\nargv=[\"x\"]\n",
                )
                .unwrap(),
                rt,
                clock,
            }
        }

        fn run<'a>(&'a self, deadline: Instant, log: &'a (dyn Fn(&str) + Sync)) -> TierRun<'a> {
            let mut r = shared_run(
                &self.cache,
                &self.rt,
                &self.decl,
                self.tree.path(),
                self.results.path(),
                log,
            );
            r.deadline = Some(deadline);
            r
        }

        fn started(&self) -> usize {
            self.rt.once_calls.lock().unwrap().len()
        }

        fn deadlines(&self) -> Vec<Instant> {
            self.rt
                .once_calls
                .lock()
                .unwrap()
                .iter()
                .map(|c| c.deadline.unwrap())
                .collect()
        }
    }

    const HELD: Duration = Duration::from_millis(15);

    /// A log that frees `lock` once a tier has waited on it for [`HELD`] of the cache's clock,
    /// recording each line.
    fn frees_after_a_wait<'a, T: Send>(
        clock: &ports::VirtualClock,
        lock: &'a std::sync::Mutex<Option<T>>,
        lines: &'a std::sync::Mutex<Vec<String>>,
    ) -> impl Fn(&str) + Sync + 'a {
        let clock = clock.clone();
        move |m: &str| {
            lines.lock().unwrap().push(m.to_string());
            if m.contains("waiting for the warm cache") {
                clock.advance(HELD.as_millis() as u64);
                lock.lock().unwrap().take();
            }
        }
    }

    #[test_id(ti3hpq6)]
    #[test]
    fn a_wait_for_the_cache_is_not_charged_to_the_tiers_cap() {
        let w = Waiting::new("foreign-wait-uncharged");
        let lock = std::sync::Mutex::new(foreign_cache::Exclusive::try_take(
            &w.cache.dir,
            "round-vm x",
        ));
        let lines = std::sync::Mutex::new(Vec::new());
        let log = frees_after_a_wait(&w.clock, &lock, &lines);
        let deadline = Instant::now() + Duration::from_secs(60);
        let (o, _) = w.run(deadline, &log).run("a");
        assert_eq!(o, Outcome::Red);
        assert_eq!(w.started(), 1, "the tier ran once");
        assert_eq!(w.deadlines()[0], deadline + HELD);
    }

    #[test_id(tv0zike)]
    #[test]
    fn a_wait_that_outlasts_the_cap_is_a_cache_wait_fault_naming_the_holder() {
        let w = Waiting::new("foreign-wait-bounded");
        let _held = foreign_cache::Exclusive::try_take(&w.cache.dir, "round-vm x").unwrap();
        let lines = std::sync::Mutex::new(Vec::<String>::new());
        let clock = w.clock.clone();
        let log = |m: &str| {
            lines.lock().unwrap().push(m.to_string());
            clock.advance(60_000);
        };
        let (o, _) = w
            .run(Instant::now() + Duration::from_millis(10), &log)
            .run("a");
        assert_eq!(o, Outcome::Fault("cache-wait"));
        assert_eq!(w.started(), 0);
        let said = lines.lock().unwrap();
        assert_eq!(
            said.iter()
                .filter(|l| l.ends_with("waiting for the warm cache held by round-vm x"))
                .count(),
            1,
            "{said:?}"
        );
    }

    #[test_id(t9vspwi)]
    #[test]
    fn a_tier_waits_behind_a_round_that_is_waiting_for_the_cache() {
        let w = Waiting::new("foreign-wait-intent");
        let lock = std::sync::Mutex::new(Some(flock_intent(&w.cache.dir, "round-vm y")));
        let lines = std::sync::Mutex::new(Vec::new());
        let started_while_held = std::sync::Mutex::new(None);
        let release = frees_after_a_wait(&w.clock, &lock, &lines);
        let log = |m: &str| {
            if m.contains("waiting for the warm cache") {
                *started_while_held.lock().unwrap() = Some(w.started());
            }
            release(m);
        };
        let (o, _) = w
            .run(Instant::now() + Duration::from_secs(60), &log)
            .run("a");
        assert_eq!(
            *started_while_held.lock().unwrap(),
            Some(0),
            "the tier waited: {:?}",
            lines.lock().unwrap()
        );
        assert!(
            lines
                .lock()
                .unwrap()
                .iter()
                .any(|l| l.ends_with("held by round-vm y")),
            "{:?}",
            lines.lock().unwrap()
        );
        assert_eq!((o, w.started()), (Outcome::Red, 1));
    }

    #[test_id(tkm92d8)]
    #[test]
    fn the_runs_cap_clock_stands_still_while_a_concurrent_tier_waits_for_the_cache() {
        let w = Waiting::new("foreign-wait-run-cap");
        let lock = std::sync::Mutex::new(foreign_cache::Exclusive::try_take(
            &w.cache.dir,
            "round-vm x",
        ));
        let lines = std::sync::Mutex::new(Vec::new());
        let log = frees_after_a_wait(&w.clock, &lock, &lines);
        let armed = crate::cap::arm(crate::cap::Cap {
            secs: 600,
            source: "test",
        });
        let held_while_waiting = std::sync::Mutex::new(Vec::new());
        let watched = |m: &str| {
            if m.contains("waiting for the warm cache") {
                held_while_waiting.lock().unwrap().push(armed.is_held());
            }
            log(m);
        };
        let out = w
            .run(Instant::now() + Duration::from_secs(60), &watched)
            .run_all(&["a".to_string()]);
        armed.finish();
        assert_eq!(out[0].0, Outcome::Red);
        assert_eq!(*held_while_waiting.lock().unwrap(), [true]);
    }

    #[test_id(teqptmp)]
    #[test]
    fn a_shares_later_tier_keeps_the_time_an_earlier_tier_spent_waiting() {
        let mut w = Waiting::new("foreign-wait-share");
        w.cache = Cache::new(w._root.path(), "r")
            .shared(share("g", false))
            .polled(Duration::from_millis(1))
            .clocked(Arc::new(w.clock.clone()));
        let lock = std::sync::Mutex::new(foreign_cache::Exclusive::try_take(
            &w.cache.dir,
            "round-vm x",
        ));
        let lines = std::sync::Mutex::new(Vec::new());
        let log = frees_after_a_wait(&w.clock, &lock, &lines);
        let deadline = Instant::now() + Duration::from_secs(60);
        w.run(deadline, &log)
            .run_all(&["a".to_string(), "b".to_string()]);
        let got = w.deadlines();
        assert!(
            got.len() == 2 && got.iter().all(|d| *d == deadline + HELD),
            "{} tiers",
            got.len()
        );
    }

    #[test_id(tjidpjv)]
    #[test]
    fn a_share_whose_run_is_red_leaves_no_directory_whether_kept_or_finished() {
        for keep in [true, false] {
            let root = testkit::TempDir::new("foreign-share-red");
            let tree = testkit::TempDir::new("foreign-share-red-tree");
            let results = testkit::TempDir::new("foreign-share-red-results");
            let decl = Decl::parse("image = \"i\"\n[tier.a]\nargv=[\"x\"]\n").unwrap();
            let rt = crate::fixture::fake::FakeRuntime::new();
            rt.once_rc.lock().unwrap().insert("a".into(), 1);
            let log = |_: &str| {};
            let cache = Cache::new(root.path(), "r").shared(share("g", keep));
            let (o, _) = shared_run(&cache, &rt, &decl, tree.path(), results.path(), &log).run("a");
            assert_eq!(o, Outcome::Red);
            assert!(!cache.share_dir("g").exists(), "keep={keep}");
        }
    }

    #[test_id(tswrvu8)]
    #[test]
    fn a_share_checks_out_in_its_own_tree_and_no_share_in_a_slot() {
        let tmp = testkit::TempDir::new("foreign-share-path");
        let root = tmp.path();
        let got = share_tree(root, "r p", share("g", true).as_ref()).unwrap();
        assert_eq!(got, root.join("r_p/runs/share-g/tree"));
        assert_eq!(share_tree(root, "r", None), None);
    }

    #[test_id(t4bmawk)]
    #[test]
    fn a_tier_cut_at_any_point_names_its_step_and_log() {
        for shared in [false, true] {
            crate::cap::ONLY_MY_UNITS.with(|o| o.set(true));
            let root = testkit::TempDir::new("foreign-steps");
            let tree = testkit::TempDir::new("foreign-steps-tree");
            let results = testkit::TempDir::new("foreign-steps-results");
            let decl = Decl::parse("image = \"i\"\n[tier.a]\nargv=[\"x\"]\n").unwrap();
            let rt = crate::fixture::fake::FakeRuntime::new();
            let merging = std::sync::Mutex::new(Vec::new());
            // The merge logs on the calling thread, while the merge is still the tier's step.
            let log = |m: &str| {
                if m.contains("warm cache merge held the lock") {
                    merging.lock().unwrap().push(crate::cap::describe());
                }
            };
            let cache = Cache::new(root.path(), "r").shared(shared.then(|| Share {
                key: "g".into(),
                keep: false,
            }));
            shared_run(&cache, &rt, &decl, tree.path(), results.path(), &log).run("a");
            let log_line = crate::cap::log_line("a", &results.path().join("a.log"));
            let seen = rt.cut_here.lock().unwrap();
            assert!(
                seen[0].0 == "tier/suite a (in container)",
                "shared={shared}: {seen:?}"
            );
            assert!(seen[0].1.contains(&log_line), "shared={shared}: {seen:?}");
            assert!(
                seen[1]
                    .0
                    .starts_with("tier/suite a (in warm-cache merge, container rc=0 after "),
                "shared={shared}: {seen:?}"
            );
            let merging = merging.lock().unwrap();
            assert!(
                merging.len() == 1
                    && merging[0]
                        .starts_with("tier/suite a (in warm-cache merge, container rc=0 after "),
                "shared={shared}: {merging:?}"
            );
        }
    }

    #[test_id(tz6atbw)]
    #[test]
    fn no_default_means_every_tier() {
        let d =
            Decl::parse("image = \"i\"\n[tier.b]\nargv=[\"x\"]\n[tier.a]\nargv=[\"x\"]\n").unwrap();
        assert_eq!(d.default_tiers(), vec!["a", "b"]);
    }

    #[test_id(t9whlg4)]
    #[test]
    fn bad_declarations_are_refused_by_name() {
        for (text, needle) in [
            ("image = \"i\"\n", "tier"),
            ("image = \"\"\n[tier.a]\nargv=[\"x\"]\n", "image"),
            ("image = \"i\"\n[tier.a]\nargv=[]\n", "no argv"),
            (
                "image = \"i\"\ndefault=[\"z\"]\n[tier.a]\nargv=[\"x\"]\n",
                "undeclared tier z",
            ),
            (
                "image = \"i\"\nstray = 1\n[tier.a]\nargv=[\"x\"]\n",
                "stray",
            ),
            (
                "image = \"i\"\n[tier.\"a/b\"]\nargv=[\"x\"]\n",
                "plain word",
            ),
        ] {
            let e = Decl::parse(text).unwrap_err();
            assert!(e.contains(needle), "{text:?} -> {e}");
        }
    }

    /// Runs real `cargo` against a single fixed workdir and a merged view of `req.overlays[0]`
    /// (honoring Linux `0:0` whiteouts in `upper`), then copies files created or modified by
    /// `cargo` back into `upper` — matching what a container's bind mount and overlayfs do.
    struct CargoOverlayRuntime {
        base: crate::fixture::fake::FakeRuntime,
        ctr_work: PathBuf,
        ctr_target: PathBuf,
        cargo_home: PathBuf,
        /// Optional meeting with another run while both are inside `LOCK_SH`, for proving
        /// they genuinely overlap. A `Barrier` has no deadline.
        overlap: Option<(Sender<()>, Mutex<Receiver<()>>)>,
    }

    impl CargoOverlayRuntime {
        fn new(root: &Path) -> Self {
            CargoOverlayRuntime {
                base: crate::fixture::fake::FakeRuntime::new(),
                ctr_work: root.join("ctr-work"),
                ctr_target: root.join("ctr-target"),
                cargo_home: root.join("cargo-home"),
                overlap: None,
            }
        }
    }

    fn is_whiteout(path: &Path) -> bool {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::MetadataExt;
            std::fs::symlink_metadata(path)
                .is_ok_and(|m| m.file_type().is_char_device() && m.rdev() == 0)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = path;
            false
        }
    }

    /// The toolchain that built this test, over an empty home and nothing inherited.
    fn fixture_cargo<S: AsRef<std::ffi::OsStr>>(
        home: &Path,
        work: &Path,
        target: &Path,
        args: &[S],
    ) -> std::process::Output {
        let cargo = Path::new(env!("CARGO"));
        #[allow(
            clippy::disallowed_methods,
            reason = "test scaffolding: no scheduler task starts it"
        )]
        let out = std::process::Command::new(cargo)
            .args(args)
            .current_dir(work)
            .env_clear()
            // Only the linker is looked up here; the toolchain is named outright.
            .env("PATH", testkit::script_path())
            .env("HOME", home)
            .env("CARGO_HOME", home)
            .env("RUSTC", cargo.with_file_name("rustc"))
            .env("RUSTDOC", cargo.with_file_name("rustdoc"))
            .env("CARGO_TARGET_DIR", target)
            .env("CARGO_INCREMENTAL", "0")
            .env("CARGO_TERM_COLOR", "never")
            .output()
            .expect("cargo runs");
        out
    }

    fn set_mtime(path: &Path, at: std::time::SystemTime) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .and_then(|f| f.set_modified(at))
            .unwrap();
    }

    fn copy_with_mtime(src: &Path, dst: &Path) {
        if let Some(p) = dst.parent() {
            std::fs::create_dir_all(p).unwrap();
        }
        let meta = std::fs::symlink_metadata(src).unwrap();
        if meta.file_type().is_symlink() {
            let target = std::fs::read_link(src).unwrap();
            let _ = std::fs::remove_file(dst);
            std::os::unix::fs::symlink(target, dst).unwrap();
            return;
        }
        let _ = std::fs::remove_file(dst);
        std::fs::copy(src, dst).unwrap();
        let _ = std::fs::set_permissions(dst, meta.permissions());
        if let Ok(m) = meta.modified() {
            set_mtime(dst, m);
        }
    }

    fn mirror_tree(src: &Path, dst: &Path, whiteout_root: Option<&Path>) {
        if !src.is_dir() {
            return;
        }
        std::fs::create_dir_all(dst).unwrap();
        for entry in std::fs::read_dir(src).unwrap().flatten() {
            let name = entry.file_name();
            let s = entry.path();
            let d = dst.join(&name);
            let w = whiteout_root.map(|r| r.join(&name));
            if is_whiteout(&s) || w.as_deref().is_some_and(is_whiteout) {
                continue;
            }
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                mirror_tree(&s, &d, w.as_deref());
            } else {
                copy_with_mtime(&s, &d);
            }
        }
    }

    fn snapshot_files(root: &Path, rel: &Path, out: &mut BTreeMap<PathBuf, std::time::SystemTime>) {
        let dir = root.join(rel);
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return;
        };
        for entry in entries.flatten() {
            let r = rel.join(entry.file_name());
            let p = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.is_dir() {
                snapshot_files(root, &r, out);
            } else if let Ok(m) = meta.modified() {
                out.insert(r, m);
            }
        }
    }

    impl ContainerRuntime for CargoOverlayRuntime {
        fn run_once(&self, req: &crate::runtime::RunRequest) -> crate::runtime::ExecOutcome {
            if let Some((arrived, other)) = &self.overlap {
                // A send fails only if the other run is gone, which the receive reports.
                let _ = arrived.send(());
                other
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(30))
                    .expect("the other run overlaps this one");
            }
            let _ = std::fs::remove_dir_all(&self.ctr_work);
            mirror_tree(&req.mount, &self.ctr_work, None);
            let _ = std::fs::remove_dir_all(&self.ctr_target);
            std::fs::create_dir_all(&self.ctr_target).unwrap();
            let ov = req.overlays.first();
            if let Some(ov) = ov {
                #[cfg(not(target_os = "macos"))]
                mirror_tree(&ov.lower, &self.ctr_target, Some(&ov.upper));
                mirror_tree(&ov.upper, &self.ctr_target, None);
            }
            let mut before = BTreeMap::new();
            snapshot_files(&self.ctr_target, Path::new(""), &mut before);

            assert_eq!(req.argv[0], "cargo");
            let out = fixture_cargo(
                &self.cargo_home,
                &self.ctr_work,
                &self.ctr_target,
                &req.argv[1..],
            );
            let mut combined = String::from_utf8_lossy(&out.stdout).into_owned();
            combined.push_str(&String::from_utf8_lossy(&out.stderr));
            std::fs::write(&req.output, &combined).unwrap();

            if let Some(ov) = ov {
                let mut after = BTreeMap::new();
                snapshot_files(&self.ctr_target, Path::new(""), &mut after);
                for (rel, mtime) in after {
                    if before.get(&rel) == Some(&mtime) {
                        continue;
                    }
                    let dst = ov.upper.join(&rel);
                    // Replacing a whiteout on a parent directory creates a real directory in upper.
                    for anc in rel.ancestors().skip(1) {
                        if anc.as_os_str().is_empty() {
                            break;
                        }
                        let p = ov.upper.join(anc);
                        if is_whiteout(&p) {
                            std::fs::remove_file(&p).unwrap();
                        }
                    }
                    if is_whiteout(&dst) {
                        std::fs::remove_file(&dst).unwrap();
                    }
                    copy_with_mtime(&self.ctr_target.join(&rel), &dst);
                }
            }
            crate::runtime::ExecOutcome {
                rc: out.status.code().unwrap_or(1),
                output: combined,
            }
        }
        fn exec(&self, req: &crate::runtime::ExecRequest) -> crate::runtime::ExecOutcome {
            self.base.exec(req)
        }
        fn inspect(&self, name: &str, format: &str) -> Option<String> {
            self.base.inspect(name, format)
        }
        fn exists(&self, name: &str) -> bool {
            self.base.exists(name)
        }
        fn names_with_prefix(&self, prefix: &str) -> Vec<String> {
            self.base.names_with_prefix(prefix)
        }
        fn list_containers(&self) -> Result<Vec<String>, String> {
            self.base.list_containers()
        }
        fn inspect_container(&self, name: &str) -> Result<Option<crate::whose::Container>, String> {
            self.base.inspect_container(name)
        }
        fn purge(&self, name: &str) {
            self.base.purge(name)
        }
        fn rename(&self, from: &str, to: &str) -> bool {
            self.base.rename(from, to)
        }
        fn testenv_detached(&self, args: &[String]) {
            self.base.testenv_detached(args)
        }
        fn testenv(
            &self,
            args: &[String],
            deadline: Option<Instant>,
        ) -> crate::runtime::ExecOutcome {
            self.base.testenv(args, deadline)
        }
        fn copy_out(
            &self,
            name: &str,
            from: &str,
            to: &Path,
            deadline: Option<Instant>,
        ) -> Result<(), String> {
            self.base.copy_out(name, from, to, deadline)
        }
    }

    fn write_workspace(dir: &Path, lib_src: &str, app_src: &str, mtime: std::time::SystemTime) {
        let files = [
            (
                "Cargo.toml",
                "[workspace]\nresolver = \"2\"\nmembers = [\"crates/*\"]\n",
            ),
            (
                "crates/lib_a/Cargo.toml",
                "[package]\nname = \"lib_a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            ("crates/lib_a/src/lib.rs", lib_src),
            (
                "crates/app/Cargo.toml",
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\nlib_a = { path = \"../lib_a\" }\n",
            ),
            ("crates/app/src/lib.rs", app_src),
            (
                "crates/stable/Cargo.toml",
                "[package]\nname = \"stable\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            (
                "crates/stable/src/lib.rs",
                "pub fn steady() -> u32 { 7 }\n#[test]\nfn steady_ok() { assert_eq!(steady(), 7); }\n",
            ),
        ];
        for (rel, body) in files {
            let p = dir.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, body).unwrap();
            set_mtime(&p, mtime);
        }
    }

    fn compiled_crates(cargo_log: &str) -> Vec<String> {
        cargo_log
            .lines()
            .filter_map(|l| l.trim_start().strip_prefix("Compiling "))
            .filter_map(|rest| rest.split_whitespace().next())
            .map(str::to_string)
            .collect()
    }

    #[test_id(t7fkn1a)]
    #[test]
    fn a_second_tree_with_older_mtimes_compiles_its_own_source_and_a_third_run_rebuilds_nothing() {
        let tmp = testkit::TempDir::new("foreign-two-trees");
        let root = tmp.path();
        let tree1 = root.join("tree1");
        let tree2 = root.join("tree2");
        let now = std::time::SystemTime::now();
        let older = now - Duration::from_secs(3600);
        write_workspace(
            &tree1,
            "pub fn value() -> u32 { 1 }\n",
            "pub fn read() -> u32 { lib_a::value() }\n#[test]\nfn uses_value() { println!(\"SAW_VALUE={}\", read()); assert_eq!(read(), 1); }\n",
            now,
        );
        write_workspace(
            &tree2,
            "pub const EXTRA: u32 = 2;\npub fn value() -> u32 { EXTRA }\n",
            "pub fn read() -> u32 { lib_a::value() }\n#[test]\nfn uses_value() { println!(\"SAW_VALUE={}\", read()); assert_eq!(read(), lib_a::EXTRA); assert_eq!(lib_a::EXTRA, 2); }\n",
            older,
        );

        let cache = Cache::new(&root.join("cache"), "proj");
        let decl = Decl::parse(
            "image = \"i\"\n[tier.gate]\nargv = [\"cargo\", \"test\", \"--offline\", \"--\", \"--nocapture\"]\n",
        )
        .unwrap();
        let rt = CargoOverlayRuntime::new(root);
        let log = |_: &str| {};

        let run_on = |tree: &Path, tag: &str| -> (Outcome, String) {
            let results = root.join(format!("results-{tag}"));
            std::fs::create_dir_all(&results).unwrap();
            let tr = TierRun {
                cache: &cache,
                rt: &rt,
                host: &crate::fixture::fake::NO_HOST,
                repo: "proj",
                decl: &decl,
                tree,
                results: &results,
                key: tag,
                deadline: None,
                log: &log,
                jobs: 2,
                pids_limit: 128,
                sccache_endpoint: None,
                deny_list: None,
                session: None,
                isolated: None,
            };
            let (outcome, _) = tr.run("gate");
            let text = std::fs::read_to_string(results.join("gate.log")).unwrap_or_default();
            (outcome, text)
        };

        let (o1, log1) = run_on(&tree1, "run1");
        assert_eq!(o1, Outcome::Pass, "run 1 failed:\n{log1}");
        assert!(log1.contains("SAW_VALUE=1"), "run 1 log:\n{log1}");

        let (o2, log2) = run_on(&tree2, "run2");
        assert_eq!(o2, Outcome::Pass, "run 2 failed:\n{log2}");
        assert!(
            log2.contains("SAW_VALUE=2"),
            "run 2 ran tree1's stale build instead of tree2's own source:\n{log2}"
        );
        let built2 = compiled_crates(&log2);
        assert!(
            !built2.iter().any(|c| c == "stable"),
            "unchanged crate should stay warm on run 2: {built2:?}\n{log2}"
        );

        let (o3, log3) = run_on(&tree2, "run3");
        assert_eq!(o3, Outcome::Pass, "run 3 failed:\n{log3}");
        assert!(log3.contains("SAW_VALUE=2"), "run 3 log:\n{log3}");
        let built3 = compiled_crates(&log3);
        assert!(
            built3.is_empty(),
            "third run of unchanged tree2 rebuilt crates {built3:?}:\n{log3}"
        );
    }

    #[test_id(t7fkn5e)]
    #[test]
    fn a_stopped_round_or_untracked_build_in_target_does_not_poison_a_later_run() {
        let tmp = testkit::TempDir::new("foreign-stopped-round");
        let root = tmp.path();
        let tree1 = root.join("tree1");
        let tree2 = root.join("tree2");
        let now = std::time::SystemTime::now();
        let older = now - Duration::from_secs(3600);
        // Same app source in both trees; only lib_a's implementation differs.
        let app_src = "pub fn read() -> u32 { lib_a::value() }\n#[test]\nfn uses_value() { println!(\"SAW_VALUE={}\", read()); }\n";
        write_workspace(&tree1, "pub fn value() -> u32 { 1 }\n", app_src, now);
        write_workspace(&tree2, "pub fn value() -> u32 { 2 }\n", app_src, older);

        let cache = Cache::new(&root.join("cache"), "proj");
        cache.prepare().unwrap();
        let decl = Decl::parse(
            "image = \"i\"\n[tier.gate]\nargv = [\"cargo\", \"test\", \"--offline\", \"--\", \"--nocapture\"]\n",
        )
        .unwrap();
        let rt = CargoOverlayRuntime::new(root);
        let log = |_: &str| {};
        let run_on = |tree: &Path, tag: &str| -> (Outcome, String) {
            let results = root.join(format!("results-{tag}"));
            std::fs::create_dir_all(&results).unwrap();
            let tr = TierRun {
                cache: &cache,
                rt: &rt,
                host: &crate::fixture::fake::NO_HOST,
                repo: "proj",
                decl: &decl,
                tree,
                results: &results,
                key: tag,
                deadline: None,
                log: &log,
                jobs: 2,
                pids_limit: 128,
                sccache_endpoint: None,
                deny_list: None,
                session: None,
                isolated: None,
            };
            let (o, _) = tr.run("gate");
            (
                o,
                std::fs::read_to_string(results.join("gate.log")).unwrap_or_default(),
            )
        };

        // Prime target with tree2 so its record matches tree2.
        let (o, log0) = run_on(&tree2, "prime");
        assert_eq!(o, Outcome::Pass, "{log0}");
        assert!(log0.contains("SAW_VALUE=2"), "{log0}");

        // Simulate a landing round that compiled tree1 directly into cache/target and stopped
        // without finishing (both clean_in_place-without-finish AND an untracked direct compile).
        let target = cache.dir.join("target");
        let _stopped =
            foreign_cache::guard::clean_in_place(&target, &tree1, system_paths::guest::WORK)
                .unwrap();
        let build_tree1_into_target = || -> Vec<String> {
            let _ = std::fs::remove_dir_all(&rt.ctr_work);
            mirror_tree(&tree1, &rt.ctr_work, None);
            let out = fixture_cargo(
                &rt.cargo_home,
                &rt.ctr_work,
                &target,
                &["test", "--offline", "--no-run"],
            );
            let log = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{log}");
            compiled_crates(&log)
        };
        build_tree1_into_target();

        let (o_after_stopped, log_after_stopped) = run_on(&tree2, "after-stopped");
        assert_eq!(o_after_stopped, Outcome::Pass, "{log_after_stopped}");
        assert!(
            log_after_stopped.contains("SAW_VALUE=2"),
            "after stopped round:\n{log_after_stopped}"
        );

        // An untracked write over tree2's record: tree1's library is newer than what was just built,
        // so cargo compiles it.
        set_mtime(
            &tree1.join("crates/lib_a/src/lib.rs"),
            std::time::SystemTime::now(),
        );
        let built = build_tree1_into_target();
        assert!(built.iter().any(|c| c == "lib_a"), "{built:?}");

        let (o_after_untracked, log_after_untracked) = run_on(&tree2, "after-untracked");
        assert_eq!(o_after_untracked, Outcome::Pass, "{log_after_untracked}");
        assert!(
            log_after_untracked.contains("SAW_VALUE=2"),
            "after untracked write:\n{log_after_untracked}"
        );
    }

    #[test_id(t7fkn6f)]
    #[test]
    fn overlapping_runs_of_two_trees_share_the_cache_and_each_builds_its_own_source() {
        let tmp = testkit::TempDir::new("foreign-overlap");
        let root = tmp.path();
        let tree1 = root.join("tree1");
        let tree2 = root.join("tree2");
        let now = std::time::SystemTime::now();
        let older = now - Duration::from_secs(3600);
        let app_src = "pub fn read() -> u32 { lib_a::value() }\n#[test]\nfn uses_value() { println!(\"SAW_VALUE={}\", read()); }\n";
        write_workspace(&tree1, "pub fn value() -> u32 { 1 }\n", app_src, now);
        write_workspace(&tree2, "pub fn value() -> u32 { 2 }\n", app_src, older);

        let cache = Cache::new(&root.join("cache"), "proj");
        let decl = Decl::parse(
            "image = \"i\"\n[tier.gate]\nargv = [\"cargo\", \"test\", \"--offline\", \"--\", \"--nocapture\"]\n",
        )
        .unwrap();
        let log = |_: &str| {};

        // Prime cache/target with tree1.
        let rt0 = CargoOverlayRuntime::new(&root.join("rt0"));
        let res0 = root.join("res0");
        std::fs::create_dir_all(&res0).unwrap();
        let (o0, _) = TierRun {
            cache: &cache,
            rt: &rt0,
            host: &crate::fixture::fake::NO_HOST,
            repo: "proj",
            decl: &decl,
            tree: &tree1,
            results: &res0,
            key: "prime",
            deadline: None,
            log: &log,
            jobs: 2,
            pids_limit: 128,
            sccache_endpoint: None,
            deny_list: None,
            session: None,
            isolated: None,
        }
        .run("gate");
        assert_eq!(o0, Outcome::Pass);

        // Now run tree1 and tree2 concurrently under LOCK_SH, meeting inside
        // run_once so both are guaranteed to overlap while reading the shared lower layer.
        let (tx1, rx1) = std::sync::mpsc::channel();
        let (tx2, rx2) = std::sync::mpsc::channel();
        let mut rt1 = CargoOverlayRuntime::new(&root.join("rt1"));
        rt1.overlap = Some((tx1, Mutex::new(rx2)));
        let mut rt2 = CargoOverlayRuntime::new(&root.join("rt2"));
        rt2.overlap = Some((tx2, Mutex::new(rx1)));
        let res1 = root.join("res1");
        let res2 = root.join("res2");
        std::fs::create_dir_all(&res1).unwrap();
        std::fs::create_dir_all(&res2).unwrap();

        let (r1, r2) = std::thread::scope(|s| {
            let h1 = s.spawn(|| {
                TierRun {
                    cache: &cache,
                    rt: &rt1,
                    host: &crate::fixture::fake::NO_HOST,
                    repo: "proj",
                    decl: &decl,
                    tree: &tree1,
                    results: &res1,
                    key: "ov1",
                    deadline: None,
                    log: &log,
                    jobs: 2,
                    pids_limit: 128,
                    sccache_endpoint: None,
                    deny_list: None,
                    session: None,
                    isolated: None,
                }
                .run("gate")
            });
            let h2 = s.spawn(|| {
                TierRun {
                    cache: &cache,
                    rt: &rt2,
                    host: &crate::fixture::fake::NO_HOST,
                    repo: "proj",
                    decl: &decl,
                    tree: &tree2,
                    results: &res2,
                    key: "ov2",
                    deadline: None,
                    log: &log,
                    jobs: 2,
                    pids_limit: 128,
                    sccache_endpoint: None,
                    deny_list: None,
                    session: None,
                    isolated: None,
                }
                .run("gate")
            });
            (h1.join().unwrap(), h2.join().unwrap())
        });
        let log1 = std::fs::read_to_string(res1.join("gate.log")).unwrap();
        let log2 = std::fs::read_to_string(res2.join("gate.log")).unwrap();
        assert_eq!(r1.0, Outcome::Pass, "{log1}");
        assert_eq!(r2.0, Outcome::Pass, "{log2}");
        assert!(log1.contains("SAW_VALUE=1"), "{log1}");
        assert!(log2.contains("SAW_VALUE=2"), "{log2}");
    }
}
