//! `--deploy-fault-check` — land-local leaves `<queue dir>/<repo>/deploy-fault`
//! (`<head> <why>`) when the release deploy of a landing failed, and removes it on a
//! successful activation. While it stands the landed fixes are not in force: alarm, and
//! retry at most once per interval. A release of the head that was built and accepted is
//! activated from its own `bin/release`; one not built yet is rebuilt. A marker the release in
//! force already contains is cleared, and a failed retry is not repeated on unchanged inputs.
//! A pass that cannot tell whether the release in force contains the head retries nothing.

use crate::incident::{self, Finding};
use crate::log::log;
use runtime::units::{UnitHandle, UnitSpec, UnitState, Units};
use spira_config::bounded::Counted as _;
use spira_config::input_hash::sha256_hex;
use spira_config::repos::Registry;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

pub struct Cfg {
    pub release_bin: String,
    /// The repo map: a marker's checkout is its repository's row, never `$SPIRA_REPO`.
    pub repos: Registry,
    pub retry_secs: i64,
    pub build_timeout_secs: u64,
    /// `$SPIRA_RELEASES`: where an accepted release of the head is looked for. `None` when the
    /// box names none, and the retry only rebuilds.
    pub releases: Option<PathBuf>,
    /// The unit manager: a rolled-back unit's state is read from it, and an activation that
    /// restarts this check's own unit is started in a unit of its own through it.
    pub units: Arc<dyn Units>,
}

impl Cfg {
    /// The configuration the sentinel runs with: the repo map is resolved in this process.
    pub fn resolve(
        release_bin: String,
        retry_secs: i64,
        build_timeout_secs: u64,
        releases: Option<PathBuf>,
        units: Arc<dyn Units>,
    ) -> Result<Cfg, String> {
        Ok(Cfg {
            release_bin,
            repos: crate::seams::registry()?,
            retry_secs,
            build_timeout_secs,
            releases,
            units,
        })
    }
}

pub fn parse(marker: &str) -> Option<(&str, &str)> {
    let line = marker.lines().next()?.trim();
    let (head, why) = line.split_once(' ').unwrap_or((line, ""));
    (!head.is_empty() && head.bytes().all(|b| b.is_ascii_hexdigit())).then_some((head, why.trim()))
}

pub fn retry_due(last: Option<i64>, now: i64, retry_secs: i64) -> bool {
    last.is_none_or(|t| now - t >= retry_secs)
}

/// The retry stamp: `<head> <epoch>`. A stamp for another head (an earlier fault) is no
/// attempt at this one, so the new head's first retry is due at once; neither is a bare epoch,
/// the format before the stamp named its head, which cannot say whose attempt it was.
fn last_attempt(stamp: &str, head: &str) -> Option<i64> {
    let mut w = stamp.split_whitespace();
    match (w.next(), w.next()) {
        (Some(h), Some(t)) if h == head => t.parse().ok(),
        _ => None,
    }
}

/// What an attempt runs against, as one digest: the same digest would fail the same way.
/// `runs` is the binary the attempt executes, which for an activation is the head's own.
fn attempt_identity(cfg: &Cfg, spec: &str, runs: &str, head: &str) -> String {
    let digest =
        |path: &str| std::fs::read(path).map_or_else(|e| e.kind().to_string(), |b| sha256_hex(&b));
    let mut inputs = format!(
        "{head}\n{}\n{runs} {}\n",
        digest(&cfg.release_bin),
        digest(runs)
    );
    for layer in spec.split(':').filter(|p| !p.is_empty()) {
        inputs.push_str(&format!("{layer} {}\n", digest(layer)));
    }
    sha256_hex(inputs.as_bytes())
}

/// The failure the stamp holds for `head` under `identity`: its lines after `<head> <epoch>`.
fn failed_under<'a>(stamp: &'a str, head: &str, identity: &str) -> Option<&'a str> {
    last_attempt(stamp, head)?;
    let mut lines = stamp.splitn(3, '\n').skip(1);
    (lines.next() == Some(identity)).then(|| lines.next().unwrap_or(""))
}

fn refused(cfg: &Cfg, spec: &str, runs: &str, failure: &str) -> String {
    let own = if runs == cfg.release_bin {
        String::new()
    } else {
        format!(" or {runs}")
    };
    format!("{failure}. The retry is refused until an input changes: the release binary {}{own}, or the configuration {spec}", cfg.release_bin)
}

pub fn retry_build(cfg: &Cfg, repo: &str, head: &str) -> Retry {
    let out = Command::new("timeout")
        .arg(cfg.build_timeout_secs.to_string())
        .arg(&cfg.release_bin)
        .args(["build", head, "--repo", repo])
        .counted()
        .output();
    match out {
        Ok(o) if o.status.success() => {
            Retry::Not(format!("retry `release build {head}` succeeded"))
        }
        Ok(o) => Retry::Failed(format!(
            "retry `release build {head}` failed ({}): {}",
            o.status,
            String::from_utf8_lossy(&o.stderr)
                .lines()
                .last()
                .unwrap_or("")
        )),
        Err(e) => Retry::Not(format!("retry could not run {}: {e}", cfg.release_bin)),
    }
}

/// How a retry ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Retry {
    /// The head's release is active: the marker is obsolete.
    Activated(String),
    /// A build or activation ran and failed: not repeated on the same inputs.
    Failed(String),
    /// Anything else, as the alarm's "last attempt" text.
    Not(String),
}

/// `git merge-base --is-ancestor a b` in `repo`; `Err` when git cannot say.
pub fn is_ancestor(repo: &str, a: &str, b: &str) -> Result<bool, String> {
    let o = Command::new("timeout")
        .args(["5", "git", "-C", repo, "merge-base", "--is-ancestor", a, b])
        .counted()
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    match o.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(format!(
            "git merge-base --is-ancestor {a} {b} in {repo:?} ({}): {}",
            o.status,
            String::from_utf8_lossy(&o.stderr)
                .trim()
                .replace('\n', " | ")
        )),
    }
}

/// Where a fault stands against the release in force, when that can be told.
enum Standing {
    /// The release in force already carries the head: how.
    Carried(String),
    /// It does not, and a retry may run against this release in force and checkout.
    Behind {
        current: String,
        state: String,
        repo: String,
    },
}

fn standing_of(
    checkout: &Result<String, String>,
    status: Result<(String, String), String>,
    head: &str,
) -> Result<Standing, String> {
    let (current, state) = status?;
    if current == head {
        return Ok(Standing::Carried(format!("{head} is already current")));
    }
    let repo = checkout.clone()?;
    if !current.is_empty() && is_ancestor(&repo, head, &current)? {
        return Ok(Standing::Carried(format!(
            "current {current} contains {head}; a later release is in force"
        )));
    }
    Ok(Standing::Behind {
        current,
        state,
        repo,
    })
}

/// What `release status --json` says: the release in force, and the head's machine state.
fn release_status(cfg: &Cfg, head: &str) -> Result<(String, String), String> {
    let o = Command::new("timeout")
        .arg("5")
        .arg(&cfg.release_bin)
        .args(["status", "--json"])
        .counted()
        .output()
        .map_err(|e| format!("cannot run {}: {e}", cfg.release_bin))?;
    if !o.status.success() {
        return Err(format!(
            "release status --json exited {}: {}",
            o.status,
            String::from_utf8_lossy(&o.stderr)
                .lines()
                .last()
                .unwrap_or("")
        ));
    }
    let v: serde_json::Value =
        serde_json::from_slice(&o.stdout).map_err(|e| format!("release status --json: {e}"))?;
    let current = v["current"].as_str().unwrap_or("").to_string();
    let state = v["releases"]
        .as_array()
        .and_then(|rs| rs.iter().find(|r| r["sha"] == head))
        .and_then(|r| r["state"].as_str())
        .unwrap_or("unrecorded")
        .to_string();
    Ok((current, state))
}

const UNDO_MARK: &str = "UNDO INCOMPLETE:";

/// The units that failed to restart on the new release and again, in the undo, on the previous
/// one. The same failure on both releases is the host's, not the release's.
fn host_failed_units(why: &str) -> Vec<String> {
    let Some((activation, undo)) = why.split_once(UNDO_MARK) else {
        return Vec::new();
    };
    let mut units: Vec<String> = Vec::new();
    let mut rest = undo;
    while let Some((before, after)) = rest.split_once(" on the previous release:") {
        if let Some(unit) = before
            .rsplit_once("restart ")
            .map(|(_, u)| u.trim())
            .filter(|u| !u.is_empty() && !u.contains(char::is_whitespace))
        {
            if activation.contains(&format!("{unit}: restart failed:"))
                && !units.iter().any(|x| x == unit)
            {
                units.push(unit.to_string());
            }
        }
        rest = after;
    }
    units
}

/// The first of `units` that is not active, with the state it is in.
fn not_active(cfg: &Cfg, units: &[String]) -> Option<(String, String)> {
    units.iter().find_map(
        |u| match cfg.units.facts(&UnitHandle::named(u)).map(|f| f.state) {
            Ok(UnitState::Active) => None,
            Ok(state) => Some((u.clone(), format!("{state:?}").to_lowercase())),
            Err(e) => Some((u.clone(), format!("unread: {e}"))),
        },
    )
}

pub const ACTIVATION_TASK: &str = "release-activate";

/// Runs in the unit that carries a retried activation: takes the activation lock, and on a
/// failed activation records it as the retry's failure, since the checking process that
/// started it may be the unit the activation restarts.
pub const RECORD_RETRY: &str = r#"lock=$1; stamp=$2; at=$3; identity=$4; secs=$5; head=$6; shift 6
exec 9>>"$lock"
flock -n 9 || exit 0
err=$(timeout "$secs" "$@" 2>&1 >/dev/null); rc=$?
[ "$rc" -eq 0 ] && exit 0
last=$(printf '%s\n' "$err" | awk 'NF { l = $0 } END { print l }')
printf '%s\n%s\nretry `release activate %s` failed (exit status: %s): %s' "$at" "$identity" "$head" "$rc" "$last" > "$stamp.new" && mv "$stamp.new" "$stamp"
exit "$rc"
"#;

/// Where an activation runs.
pub enum Run<'a> {
    /// A child of this process, waited on.
    Child,
    /// A unit of its own that survives this process; its failure is recorded in `stamp`.
    OwnUnit {
        stamp: &'a Path,
        at: &'a str,
        identity: &'a str,
    },
}

fn activation_live(cfg: &Cfg, head: &str) -> Option<String> {
    let name = runtime::units::unit_name(ACTIVATION_TASK, head).ok()?;
    let state = cfg.units.facts(&UnitHandle::named(&name)).ok()?.state;
    matches!(state, UnitState::Active | UnitState::Activating).then_some(name)
}

/// Activate the head's built release from its own binary, under the activation lock land-local
/// takes (`<queue dir>/<repo>/lock.activate`), and only when the release machine has it
/// accepted (or published: an activation started and did not finish; or rolled back, when
/// `host_fault` says the rollback's undo failed the same way) and the head is newer
/// than `current`: a hand activation of a later release does not clear the marker, and
/// activating the head over it would roll back.
pub fn retry_activate(
    cfg: &Cfg,
    releases: &Path,
    repo_dir: &Path,
    head: &str,
    (current, state, repo): (&str, &str, &str),
    (host_fault, run): (bool, Run),
) -> Retry {
    if !(matches!(state, "accepted" | "published") || (host_fault && state == "rolled_back")) {
        return Retry::Not(format!(
            "not activated: release {head} is {state}, not accepted"
        ));
    }
    if !current.is_empty() {
        match is_ancestor(repo, current, head) {
            Ok(true) => {}
            Ok(false) => {
                return Retry::Activated(format!(
                    "current {current} is not an ancestor of {head}; a later release is in force"
                ))
            }
            Err(e) => {
                return Retry::Not(format!(
                "not activated: cannot tell whether {head} is newer than current {current}: {e}"
            ))
            }
        }
    }
    let lock = match std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(repo_dir.join("lock.activate"))
    {
        Ok(f) => f,
        Err(e) => {
            return Retry::Not(format!(
                "not activated: cannot open the activation lock: {e}"
            ))
        }
    };
    if lock.try_lock().is_err() {
        return Retry::Not(
            "not activated: another activation holds the lock; retrying next pass".into(),
        );
    }
    let bin = releases.join(head).join("bin/release");
    if let Run::OwnUnit {
        stamp,
        at,
        identity,
    } = run
    {
        drop(lock);
        return start_in_own_unit(
            cfg,
            &repo_dir.join("lock.activate"),
            &bin,
            head,
            repo,
            (stamp, at, identity),
        );
    }
    // batch-job: release activation restarts units and drains oneshots, bounded by timeout(1)
    let out = Command::new("timeout")
        .arg(cfg.build_timeout_secs.to_string())
        .arg(&bin)
        .args(["activate", head, "--repo", repo])
        .counted()
        .output();
    match out {
        Ok(o) if o.status.success() => {
            Retry::Activated(format!("retry `release activate {head}` succeeded"))
        }
        Ok(o) => Retry::Failed(format!(
            "retry `release activate {head}` failed ({}): {}",
            o.status,
            String::from_utf8_lossy(&o.stderr)
                .lines()
                .last()
                .unwrap_or("")
        )),
        Err(e) => Retry::Not(format!("retry could not run {}: {e}", bin.display())),
    }
}

pub fn start_in_own_unit(
    cfg: &Cfg,
    lock: &Path,
    bin: &Path,
    head: &str,
    repo: &str,
    (stamp, at, identity): (&Path, &str, &str),
) -> Retry {
    let mut argv: Vec<String> = ["sh", "-c", RECORD_RETRY, "activate-retry"]
        .map(String::from)
        .to_vec();
    argv.extend([
        lock.display().to_string(),
        stamp.display().to_string(),
        at.to_string(),
        identity.to_string(),
        cfg.build_timeout_secs.to_string(),
        head.to_string(),
        bin.display().to_string(),
        "activate".to_string(),
        head.to_string(),
        "--repo".to_string(),
        repo.to_string(),
    ]);
    let spec = UnitSpec {
        task: ACTIVATION_TASK.into(),
        key: head.into(),
        argv,
        env: std::env::vars().collect(),
        cwd: std::env::current_dir().ok(),
    };
    match cfg.units.start(&spec) {
        Ok(h) => Retry::Not(format!(
            "`release activate {head}` started in its own unit {}; the next pass reads its end from the release state",
            h.name
        )),
        Err(e) => Retry::Not(format!(
            "not activated: cannot start `release activate {head}` in a unit of its own: {e}"
        )),
    }
}

pub fn stamp_path(run_dir: &Path, name: &str) -> PathBuf {
    run_dir.join(format!("deploy-fault-retry.{name}"))
}

pub fn blind_path(run_dir: &Path, name: &str) -> PathBuf {
    run_dir.join(format!("deploy-fault-blind.{name}"))
}

/// One attempt at a fault's head.
pub struct Attempt<'a> {
    pub head: &'a str,
    /// Epoch seconds.
    pub at: i64,
    pub identity: &'a str,
    /// The release store, when the head's release is built in it.
    pub built: Option<&'a Path>,
    /// The release in force, the head's state, and the checkout.
    pub behind: (&'a str, &'a str, &'a str),
    /// Whether the units the activation failed on failed again on the previous release.
    pub host_fault: bool,
}

/// One retry: the attempt stamped (`<head> <epoch>`) before it runs, an activation of the built
/// release, else a rebuild; a failure is stamped under the attempt's identity.
pub fn retry(cfg: &Cfg, repo_dir: &Path, stamp: &Path, a: Attempt) -> Retry {
    let Attempt {
        head,
        identity,
        built,
        behind,
        host_fault,
        ..
    } = a;
    let at = format!("{head} {}", a.at);
    let _ = std::fs::write(stamp, &at);
    let tried = match built {
        Some(releases) => retry_activate(
            cfg,
            releases,
            repo_dir,
            head,
            behind,
            if host_fault {
                (
                    true,
                    Run::OwnUnit {
                        stamp,
                        at: &at,
                        identity,
                    },
                )
            } else {
                (false, Run::Child)
            },
        ),
        None => retry_build(cfg, behind.2, head),
    };
    if let Retry::Failed(failure) = &tried {
        let _ = std::fs::write(stamp, format!("{at}\n{identity}\n{failure}"));
    }
    tried
}

/// A fault the release in force carries: its blind file, its retry stamp, and its marker while the
/// marker still names `head` (a later fault's marker is not this one's to clear).
pub fn clear(repo_dir: &Path, run_dir: &Path, name: &str, head: &str) -> Result<String, String> {
    let gone = |path: &Path| match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("{}: {e}", path.display()))
        }
        _ => Ok(()),
    };
    gone(&blind_path(run_dir, name))?;
    gone(&stamp_path(run_dir, name))?;
    let marker = repo_dir.join("deploy-fault");
    let names_head = std::fs::read_to_string(&marker)
        .ok()
        .is_some_and(|t| parse(&t).is_some_and(|(h, _)| h == head));
    if names_head {
        gone(&marker)?;
        Ok(format!("{name} {head}: marker cleared"))
    } else {
        Ok(format!("{name} {head}: no marker names {head}"))
    }
}

/// The first failed-unit segment of a fault's `why` (`<unit>.service: ...`), else `why` cut short.
fn first_failure(why: &str) -> String {
    why.split(" | ")
        .map(str::trim)
        .find(|seg| {
            seg.split_once(": ").is_some_and(|(t, _)| {
                !t.contains(char::is_whitespace)
                    && (t.ends_with(".service") || t.ends_with(".timer"))
            })
        })
        .map_or_else(|| why.chars().take(200).collect(), str::to_string)
}

fn fault_title(repo: &str, head: &str, why: &str) -> String {
    let short: String = head.chars().take(12).collect();
    format!(
        "LAND DEPLOY FAULT: {repo} release {short} not activated — {}",
        first_failure(why)
    )
}

pub fn run(now: i64, queue_dir: &Path, run_dir: &Path, db: &str, home_repo: &str, cfg: &Cfg) {
    let Ok(entries) = std::fs::read_dir(queue_dir) else {
        return;
    };
    // The faults still standing, and the repos whose marker says nothing either way.
    let (mut standing, mut unread) = (Vec::new(), Vec::new());
    for e in entries.flatten() {
        let marker = e.path().join("deploy-fault");
        let name = e.file_name().to_string_lossy().into_owned();
        let text = match std::fs::read_to_string(&marker) {
            Ok(text) => text,
            Err(err) => {
                if !matches!(
                    err.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) {
                    unread.push(format!("incident:deploy-fault:{name}:"));
                }
                continue;
            }
        };
        let Some((head, why)) = parse(&text) else {
            unread.push(format!("incident:deploy-fault:{name}:"));
            log(&format!(
                "watchtower: deploy-fault-check: unreadable marker {}",
                marker.display()
            ));
            continue;
        };
        let stamp = stamp_path(run_dir, &name);
        let stamped = std::fs::read_to_string(&stamp).unwrap_or_default();
        let last = last_attempt(&stamped, head);
        let built = cfg
            .releases
            .as_deref()
            .filter(|r| r.join(head).join("bin/release").is_file());
        let spec = spira_config::process::spec().unwrap_or_default();
        let runs = built.map_or_else(
            || cfg.release_bin.clone(),
            |r| r.join(head).join("bin/release").display().to_string(),
        );
        let identity = attempt_identity(cfg, &spec, &runs, head);
        let mut newly_failed = false;
        let checkout = crate::seams::mapped_checkout(&cfg.repos, &name);
        // Why the last pass could not tell, so that a new reason is filed once.
        let blind = blind_path(run_dir, &name);
        let retried = match standing_of(&checkout, release_status(cfg, head), head) {
            Err(cannot) => {
                let said = format!("{head}\n{cannot}");
                if std::fs::read_to_string(&blind).ok().as_deref() != Some(said.as_str()) {
                    let _ = std::fs::write(&blind, said);
                    newly_failed = true;
                }
                Retry::Not(format!(
                    "no retry: cannot tell whether the release in force contains {head}: {cannot}"
                ))
            }
            Ok(standing) => {
                let _ = std::fs::remove_file(&blind);
                match standing {
                    Standing::Carried(how) => Retry::Activated(how),
                    Standing::Behind {
                        current,
                        state,
                        repo,
                    } => {
                        let host_units = if state == "rolled_back" {
                            host_failed_units(why)
                        } else {
                            Vec::new()
                        };
                        let waiting = not_active(cfg, &host_units);
                        if let Some(failure) = failed_under(&stamped, head, &identity) {
                            Retry::Not(refused(cfg, &spec, &runs, failure))
                        } else if let Some(unit) = activation_live(cfg, head) {
                            Retry::Not(format!(
                                "`release activate {head}` is still running in {unit}"
                            ))
                        } else if let Some((unit, unit_state)) = waiting {
                            Retry::Not(format!(
                                "not activated: waits for {unit} to be active (it is {unit_state}); its restart failed on the previous release too, so the fault is the host's"
                            ))
                        } else if !host_units.is_empty() || retry_due(last, now, cfg.retry_secs) {
                            let tried = retry(
                                cfg,
                                &e.path(),
                                &stamp,
                                Attempt {
                                    head,
                                    at: now,
                                    identity: &identity,
                                    built,
                                    behind: (&current, &state, &repo),
                                    host_fault: !host_units.is_empty(),
                                },
                            );
                            match tried {
                                Retry::Failed(failure) => {
                                    newly_failed = true;
                                    Retry::Not(refused(cfg, &spec, &runs, &failure))
                                }
                                other => other,
                            }
                        } else {
                            Retry::Not(format!(
                                "retry not yet due (last attempt {}s ago, every {}s)",
                                now - last.unwrap_or(now),
                                cfg.retry_secs
                            ))
                        }
                    }
                }
            }
        };
        let retried = match retried {
            Retry::Activated(how) => {
                let _ = std::fs::remove_file(&blind);
                let _ = std::fs::remove_file(&marker);
                let _ = std::fs::remove_file(&stamp);
                log(&format!(
                    "watchtower: deploy-fault-check: {name} {head} — {how}; marker cleared"
                ));
                continue;
            }
            Retry::Failed(t) | Retry::Not(t) => t,
        };
        let body = format!(
            "{head} landed on {name} but its release was not activated: {why}\n\nCurrent is untouched, so the landed work is not in force. Last attempt: {retried}.\n\nThe marker {} clears when the release in force contains {head}, or when this check activates {head}'s accepted release; to retry by hand: `release build {head} --repo {}` then `release verify {head}` and `release activate {head}`.\n",
            marker.display(),
            checkout.unwrap_or_else(|_| format!("<checkout of {name}>"))
        );
        let reference = format!("incident:deploy-fault:{name}:{head}");
        let f = Finding::new(db, home_repo, &fault_title(&name, head, why), &body)
            .priority(1)
            .reference(reference.clone())
            .cause("deploy-fault");
        // The intake drops the body of a reference it already holds, so a new failure ends the
        // held alarm and is filed afresh.
        if newly_failed {
            incident::clear_ended(run_dir, |r| r == reference);
        }
        standing.push(reference);
        incident::alarm(&f);
        log(&format!(
            "watchtower: deploy-fault-check: {name} {head} — {retried}"
        ));
    }
    incident::clear_ended(run_dir, |r| {
        r.starts_with("incident:deploy-fault:")
            && !standing.iter().any(|s| s == r)
            && !unread.iter().any(|u| r.starts_with(u.as_str()))
    });
}
