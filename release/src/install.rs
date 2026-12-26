//! `release install-tarball` (DESIGN.md "install-tarball"): unpack a release tarball built
//! by `spira/build-tarball.sh` beside existing releases, swap `current` atomically, and
//! restart. Replaces `spira/activate.sh` for the public (GitHub tag/tarball) pipeline —
//! `release build`/`verify`/`activate` remain the local, sha-named path (DESIGN.md "build");
//! this is the second, timestamp-named one the public pipeline has always used, and the two
//! never share a release directory.
//!
//! Kept deliberately close to `spira/activate.sh`'s own behaviour rather than upgraded to
//! `activate::switch`'s stricter one (DESIGN.md "install-tarball: differences from
//! activate"): daemon-reload and a failed restart are warnings, not a rollback, because
//! `deploy.sh` already wraps the whole call in its own rollback at a coarser grain, and every
//! active `spira-*.service` unit is restarted rather than only the ones whose `ExecStart`
//! changed, because a tarball install has no prior release's rendered units to diff against.

use crate::config::Config;
use crate::fsutil;
use crate::systemctl::Systemctl;
use spira_config::bounded::Counted as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Extracts a `.tar.gz`/`.tgz` release tarball. A trait so tests never run real `tar`.
pub trait Unpack {
    /// Extract `tarball` into the existing, empty directory `into`.
    fn extract(&self, tarball: &Path, into: &Path) -> Result<(), String>;

    /// The archive's `<top>/MANIFEST` text without unpacking anything; `None` when it cannot
    /// be read.
    fn peek_manifest(&self, tarball: &Path) -> Option<String>;
}

/// The one directory a release tarball holds, which it is named for. Members are asked for by
/// whole name: tars differ on wildcards, and the first install has only the host's own.
fn top_of(tarball: &Path) -> String {
    let base = tarball.file_name().unwrap_or_default().to_string_lossy();
    let stem = base.strip_suffix(".tar.gz").or(base.strip_suffix(".tgz"));
    stem.unwrap_or(&base).to_string()
}

pub struct RealUnpack;

impl Unpack for RealUnpack {
    fn extract(&self, tarball: &Path, into: &Path) -> Result<(), String> {
        // batch-job: tar runs for as long as its work does
        let st = Command::new("tar")
            .arg("-xzf")
            .arg(tarball)
            .arg("-C")
            .arg(into)
            .counted()
            .status()
            .map_err(|e| format!("cannot run tar: {e}"))?;
        if !st.success() {
            return Err(format!("tar -xzf {} failed ({st})", tarball.display()));
        }
        Ok(())
    }

    fn peek_manifest(&self, tarball: &Path) -> Option<String> {
        // batch-job: tar reads one member, as long as the archive takes
        let out = Command::new("tar")
            .arg("-xzOf")
            .arg(tarball)
            .arg(format!("{}/MANIFEST", top_of(tarball)))
            .counted()
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

/// The installing release's own tree, unpacked to a scratch directory for as long as this
/// process runs: removed on drop.
pub struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `spira/` of the release in `tarball`: the key registry (`conf.d`, `conf.toml.d`) and `runes/` a fresh box's config is read with.
pub fn tarball_home(tarball: &Path) -> Result<(Scratch, PathBuf), String> {
    let scratch =
        Scratch(std::env::temp_dir().join(format!("release-install-home-{}", std::process::id())));
    std::fs::create_dir_all(&scratch.0).map_err(|e| format!("{}: {e}", scratch.0.display()))?;
    // batch-job: tar reads one directory out of the tarball being installed
    let st = std::process::Command::new("tar")
        .arg("-xzf")
        .arg(tarball)
        .arg("-C")
        .arg(&scratch.0)
        .args(["conf.d", "conf.toml.d", "runes"].map(|d| format!("{}/spira/{d}", top_of(tarball))))
        .counted()
        .status()
        .map_err(|e| format!("cannot run tar: {e}"))?;
    if !st.success() {
        return Err(format!(
            "{} carries no spira/conf.d, spira/conf.toml.d or spira/runes ({st})",
            tarball.display()
        ));
    }
    let top = std::fs::read_dir(&scratch.0)
        .map_err(|e| e.to_string())?
        .flatten()
        .next()
        .ok_or("empty extraction")?
        .path();
    Ok((scratch, top.join("spira")))
}

pub struct InstallOpts {
    pub dry_run: bool,
    pub settle: Duration,
    /// Skip the unconditional "restart every active spira-*.service" step (DESIGN.md
    /// "install-tarball"). For a caller that renders unit files immediately afterward
    /// (deploy.sh's `_render_release_units`, and the acceptance harness's own
    /// install_tarball+install_sh pair) that blind restart is pure duplication: every
    /// ExecStart line is templated from the release's own path
    /// (release/DESIGN.md "Render" — `SPIRA_HOME`/`SPIRA_PROD` are `<rel>/spira`, not
    /// `current/spira`), so restarting BEFORE the render re-templates those lines just
    /// bounces the unit back onto the release it was already running — it cannot be what
    /// switches a running unit onto the new release. The render's own restart (only units
    /// whose `Exec*` actually changed) is what does that, moments later. Two restarts of
    /// the same unit within the same handful of seconds raced a socket/run-dir release the
    /// first instance was still tearing down and failed the second with "the control
    /// process exited with error code" for a freshly restarted unit, deterministically
    /// enough under host load to roll back a release that added nothing wrong (acceptance
    /// phase B, sp-r15cf). Default false — a standalone `release install-tarball` with no
    /// render to follow still needs its own restart to bring the box up to date.
    pub skip_restart: bool,
}

impl Default for InstallOpts {
    fn default() -> Self {
        InstallOpts {
            dry_run: false,
            settle: Duration::from_secs(3),
            skip_restart: false,
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Installed {
    /// The release directory name (`spira-<timestamp>`, from the tarball's own basename).
    pub name: String,
    /// False when `spira-releases/<name>` already existed and nothing was unpacked
    /// (releases are immutable; re-installing the same tarball is a no-op unpack).
    pub fresh: bool,
    pub restarted: Vec<String>,
    pub restart_failed: Vec<String>,
    pub pruned: Vec<String>,
    pub prune_failed: Vec<String>,
    /// One line for each config key kept at a value the new release no longer ships.
    pub notices: Vec<String>,
}

/// The release name a tarball's own filename promises: `spira-<timestamp>`, extension
/// stripped. `activate.sh`'s exact rule — the tarball and the directory it unpacks to name
/// each other, so a caller passing the wrong file is refused before anything is written.
pub fn release_name_from_tarball(tarball: &Path) -> Result<String, String> {
    let base = tarball
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("not a valid filename: {}", tarball.display()))?;
    let name = base
        .strip_suffix(".tar.gz")
        .or_else(|| base.strip_suffix(".tgz"))
        .ok_or_else(|| format!("expected a .tar.gz tarball, got: {base}"))?;
    if !name.starts_with("spira-") || name.len() <= "spira-".len() {
        return Err(format!(
            "tarball must be named spira-<timestamp>.tar.gz, got: {base}"
        ));
    }
    Ok(name.to_string())
}

/// Removes a directory when dropped, unless disarmed — the same "stage never survives a
/// failure" guard `build::build` uses.
struct Cleanup(Option<PathBuf>);
impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = fsutil::remove_tree(&p);
        }
    }
}

/// `release install-tarball <tarball>`.
pub fn install(
    cfg: &Config,
    sc: &dyn Systemctl,
    un: &dyn Unpack,
    tarball: &Path,
    o: &InstallOpts,
) -> Result<Installed, String> {
    if !tarball.is_file() {
        return Err(format!("tarball not found: {}", tarball.display()));
    }
    let name = release_name_from_tarball(tarball)?;
    let dir = cfg.releases.join(&name);

    if o.dry_run {
        eprintln!(
            "release: DRY RUN: would unpack {} -> {}",
            tarball.display(),
            dir.display()
        );
        eprintln!("release: DRY RUN: would swap current -> {name}");
        if o.skip_restart {
            eprintln!("release: DRY RUN: would daemon-reload (--skip-restart: the caller's own render restarts what changed)");
        } else {
            eprintln!(
                "release: DRY RUN: would daemon-reload and restart active spira-*.service units"
            );
        }
        return Ok(Installed {
            name,
            ..Default::default()
        });
    }

    let fresh = fs::symlink_metadata(&dir).is_err();
    if !fresh {
        eprintln!("release: {name} already present — skipping unpack");
    } else {
        fs::create_dir_all(&cfg.releases)
            .map_err(|e| format!("cannot create {}: {e}", cfg.releases.display()))?;
        let pid = std::process::id();
        let unpack_tmp = cfg.releases.join(format!(".unpack-{pid}"));
        let _ = fsutil::remove_tree(&unpack_tmp);
        fs::create_dir(&unpack_tmp)
            .map_err(|e| format!("cannot create {}: {e}", unpack_tmp.display()))?;
        let mut guard = Cleanup(Some(unpack_tmp.clone()));

        eprintln!(
            "release: unpacking {}",
            tarball.file_name().unwrap_or_default().to_string_lossy()
        );
        un.extract(tarball, &unpack_tmp)?;

        let produced = unpack_tmp.join(&name);
        if !produced.is_dir() {
            return Err(format!(
                "{} did not unpack to the expected directory {name}/ (looked in {})",
                tarball.display(),
                unpack_tmp.display()
            ));
        }
        // Before the move, so a failure leaves no release that a re-run would skip.
        spira_config::pin::create(&produced)
            .map_err(|e| format!("{name}: cannot create the release's pin file: {e}"))?;
        // Move BEFORE marking read-only: renaming a directory across a different parent
        // (`.unpack-<pid>/` -> `cfg.releases/`) rewrites its own `..` entry, which needs
        // write permission on the directory being moved — a read-only `produced` would
        // make every install fail right here. `spira/activate.sh` chmods after its own
        // `mv` for the same reason.
        fs::rename(&produced, &dir).map_err(|e| {
            format!(
                "cannot move {} to {}: {e}",
                produced.display(),
                dir.display()
            )
        })?;
        guard.0 = None;
        let _ = fsutil::remove_tree(&unpack_tmp);
        fsutil::set_readonly(&dir)
            .map_err(|e| format!("could not make {} read-only: {e}", dir.display()))?;
    }

    // Before the swap, while `current` still names the release being replaced.
    let cur_link = cfg.releases.join(crate::activate::CURRENT);
    let notices = match cur_link.exists() {
        true => crate::config_delta::converge_in_place(cfg, &dir, &cur_link),
        false => Vec::new(),
    };

    // Atomically swap the current symlink via rename(2): a temp symlink beside `current`,
    // then renamed over it (same directory, same filesystem).
    fsutil::atomic_symlink(&cur_link, &name)?;
    eprintln!("release: current -> {name}");

    if let Err(e) = sc.daemon_reload() {
        eprintln!("release: WARN: daemon-reload failed — continuing: {e}");
    }

    let mut restarted = Vec::new();
    let mut restart_failed = Vec::new();
    if o.skip_restart {
        eprintln!("release: --skip-restart — the caller's own render will restart what changed");
    } else {
        match sc.list_active("spira-*.service") {
            Ok(units) if units.is_empty() => {
                eprintln!("release: no active spira-*.service units to restart")
            }
            Ok(units) => {
                eprintln!("release: restarting: {}", units.join(" "));
                let now = std::time::Instant::now;
                let opened = crate::systemctl::Watch::open(sc, &now);
                match opened {
                    Err(e) => eprintln!("release: WARN: {e}; no unit was restarted"),
                    Ok(mut watch) => {
                        for u in units {
                            match watch.mark(&u).and_then(|()| sc.restart(&u)) {
                                Ok(()) => restarted.push(u),
                                Err(e) => restart_failed.push(format!("{u}: {e}")),
                            }
                        }
                        if !restart_failed.is_empty() {
                            eprintln!(
                                "release: WARN: some units failed to restart: {}",
                                restart_failed.join("; ")
                            );
                        }
                        for s in watch.settle(sc, &restarted, o.settle) {
                            match (&s.stuck, s.state) {
                                (Some(why), _) => eprintln!("release: WARN: {}: {why}", s.unit),
                                (None, Ok(st)) if st.active == "active" => {}
                                (None, Ok(st)) => eprintln!(
                                    "release: WARN: {} is {} after restart (Result={})",
                                    s.unit, st.active, st.result
                                ),
                                (None, Err(e)) => eprintln!(
                                    "release: WARN: cannot read the state of {}: {e}",
                                    s.unit
                                ),
                            }
                        }
                    }
                }
            }
            Err(e) => eprintln!(
                "release: WARN: could not list active spira-*.service units — continuing: {e}"
            ),
        }
    }

    let (pruned, prune_failed) = prune(cfg, &name);
    if !prune_failed.is_empty() {
        eprintln!(
            "release: WARN: prune encountered an error — release count may exceed {}: {}",
            cfg.keep,
            prune_failed.join("; ")
        );
    }

    eprintln!("release: done — {name} is now current");
    Ok(Installed {
        name,
        fresh,
        restarted,
        restart_failed,
        pruned,
        prune_failed,
        notices,
    })
}

/// Keep the newest `cfg.keep` timestamp-named (`spira-*`) release directories, newest name
/// first (the name IS the timestamp, so lexical order is chronological order — `lib.sh`'s
/// `_prune_candidates`), never removing whatever `current` now names or a live process pinned.
/// Best-effort: a failure to remove a candidate is reported, never fails the install.
fn prune(cfg: &Config, current_name: &str) -> (Vec<String>, Vec<String>) {
    let mut names: Vec<String> = match fs::read_dir(&cfg.releases) {
        Ok(rd) => rd
            .flatten()
            .filter(|e| {
                e.file_name().to_string_lossy().starts_with("spira-")
                    && e.path().is_dir()
                    && !e.file_type().map(|t| t.is_symlink()).unwrap_or(true)
            })
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect(),
        Err(_) => return (Vec::new(), Vec::new()),
    };
    names.sort();
    names.reverse();
    let mut removed = Vec::new();
    let mut failed = Vec::new();
    for (i, name) in names.into_iter().enumerate() {
        if i < cfg.keep || name == current_name {
            continue;
        }
        match spira_config::pin::pinned(&cfg.releases.join(&name)) {
            Ok(false) => {}
            Ok(true) => continue,
            Err(e) => {
                failed.push(format!("{name}: cannot read its pin, so it is kept: {e}"));
                continue;
            }
        }
        eprintln!("release: prune: removing {name}");
        match fsutil::remove_tree(&cfg.releases.join(&name)) {
            Ok(()) => removed.push(name),
            Err(e) => failed.push(format!("{name}: {e}")),
        }
    }
    (removed, failed)
}
