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

fn retry_build(cfg: &Cfg, repo: &str, head: &str) -> Retry {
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
enum Retry {
    /// The head's release is active: the marker is obsolete.
    Activated(String),
    /// A build or activation ran and failed: not repeated on the same inputs.
    Failed(String),
    /// Anything else, as the alarm's "last attempt" text.
    Not(String),
}

/// `git merge-base --is-ancestor a b` in `repo`; `Err` when git cannot say.
fn is_ancestor(repo: &str, a: &str, b: &str) -> Result<bool, String> {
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

const ACTIVATION_TASK: &str = "release-activate";

/// Runs in the unit that carries a retried activation: takes the activation lock, and on a
/// failed activation records it as the retry's failure, since the checking process that
/// started it may be the unit the activation restarts.
const RECORD_RETRY: &str = r#"lock=$1; stamp=$2; at=$3; identity=$4; secs=$5; head=$6; shift 6
exec 9>>"$lock"
flock -n 9 || exit 0
err=$(timeout "$secs" "$@" 2>&1 >/dev/null); rc=$?
[ "$rc" -eq 0 ] && exit 0
last=$(printf '%s\n' "$err" | awk 'NF { l = $0 } END { print l }')
printf '%s\n%s\nretry `release activate %s` failed (exit status: %s): %s' "$at" "$identity" "$head" "$rc" "$last" > "$stamp.new" && mv "$stamp.new" "$stamp"
exit "$rc"
"#;

/// Where an activation runs.
enum Run<'a> {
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
fn retry_activate(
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

fn start_in_own_unit(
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
        let stamp = run_dir.join(format!("deploy-fault-retry.{name}"));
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
        let blind = run_dir.join(format!("deploy-fault-blind.{name}"));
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
                        let at = format!("{head} {now}");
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
                            let _ = std::fs::write(&stamp, &at);
                            let tried = match built {
                                Some(releases) => retry_activate(
                                    cfg,
                                    releases,
                                    &e.path(),
                                    head,
                                    (&current, &state, &repo),
                                    if host_units.is_empty() {
                                        (false, Run::Child)
                                    } else {
                                        (
                                            true,
                                            Run::OwnUnit {
                                                stamp: &stamp,
                                                at: &at,
                                                identity: &identity,
                                            },
                                        )
                                    },
                                ),
                                None => retry_build(cfg, &repo, head),
                            };
                            match tried {
                                Retry::Failed(failure) => {
                                    let _ = std::fs::write(
                                        &stamp,
                                        format!("{head} {now}\n{identity}\n{failure}"),
                                    );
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

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::units::UnitState;

    fn scripted_units() -> Arc<dyn Units> {
        Arc::new(runtime::units::ScriptedUnits::new(Arc::new(
            runtime::ports::VirtualClock::new(0),
        )))
    }

    #[test_id(t4lj8r0)]
    #[test]
    fn parses_head_and_reason_and_rejects_garbage() {
        assert_eq!(
            parse("abc123 release build exited 1\n"),
            Some(("abc123", "release build exited 1"))
        );
        assert_eq!(parse("abc123\n"), Some(("abc123", "")));
        assert_eq!(parse("not-a-sha why"), None);
        assert_eq!(parse(""), None);
    }

    /// A repo map with the one row `name` at `checkout`.
    fn mapped(name: &str, checkout: &Path) -> Registry {
        Registry::new(
            Some(&format!(
                "{name} | {} | queue.local | local/main |  |\n",
                checkout.display()
            )),
            &Default::default(),
            checkout,
        )
    }

    /// A git repository with two commits; returns (dir, older, newer).
    fn two_commits(root: &Path) -> (std::path::PathBuf, String, String) {
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let o = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(
                o.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&o.stderr)
            );
            String::from_utf8_lossy(&o.stdout).trim().to_string()
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "a"]);
        let a = git(&["rev-parse", "HEAD"]);
        git(&["commit", "-q", "--allow-empty", "-m", "b"]);
        let b = git(&["rev-parse", "HEAD"]);
        (repo, a, b)
    }

    /// sp-6ugk85: a release left accepted and unactivated (its landing's activation was lost)
    /// is activated by the next check, from the release's own binary, and the marker clears.
    /// A retry stamp left by an earlier fault does not hold back a new head's first retry.
    #[test_id(tlvprq0)]
    #[test]
    fn an_accepted_release_left_unactivated_is_activated_by_the_next_check() {
        let t = testkit::TempDir::new("deploy-fault-activate");
        let (repo, old, head) = two_commits(t.path());
        let (queue, run_dir, releases) = (
            t.path().join("queue"),
            t.path().join("run"),
            t.path().join("releases"),
        );
        for d in [
            queue.join("spira"),
            run_dir.clone(),
            releases.join(&old),
            releases.join(&head).join("bin"),
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        let status = t.path().join("release");
        testkit::write_exe(&status, &format!("#!/bin/sh\necho '{{\"current\":\"{old}\",\"releases\":[{{\"sha\":\"{head}\",\"state\":\"accepted\"}}]}}'\n"));
        let calls = t.path().join("calls");
        testkit::write_exe(
            releases.join(&head).join("bin/release"),
            &format!("#!/bin/sh\necho \"$*\" >> {}\n", calls.display()),
        );
        std::fs::write(
            queue.join("spira/deploy-fault"),
            format!("{head} no release binary at /gone/release\n"),
        )
        .unwrap();
        std::fs::write(
            run_dir.join("deploy-fault-retry.spira"),
            format!("{old} 990"),
        )
        .unwrap();
        let cfg = Cfg {
            release_bin: status.display().to_string(),
            repos: mapped("spira", &repo),
            retry_secs: 1800,
            build_timeout_secs: 5,
            releases: Some(releases.clone()),
            units: scripted_units(),
        };
        run(1000, &queue, &run_dir, "db", "spira", &cfg);
        let got = std::fs::read_to_string(&calls).unwrap_or_default();
        assert!(
            got.starts_with(&format!("activate {head} --repo {}", repo.display())),
            "the check activates the release: {got:?}"
        );
        assert!(
            !queue.join("spira/deploy-fault").exists(),
            "a successful activation clears the marker"
        );
    }

    #[test_id(tt4ggk8)]
    #[test]
    fn the_alarm_title_names_the_repo_the_release_and_the_first_failed_unit() {
        let head = "0123456789abcdef0123456789abcdef01234567";
        let why = "release activate exited 1: activating x failed, rolled back to y | spira-runtime-prod.service: restart failed: Job for spira-runtime-prod.service failed | other.service: did not come up";
        assert_eq!(
            fault_title("spira", head, why),
            "LAND DEPLOY FAULT: spira release 0123456789ab not activated — spira-runtime-prod.service: restart failed: Job for spira-runtime-prod.service failed"
        );
    }

    #[test_id(tmm4efp)]
    #[test]
    fn a_why_naming_no_unit_is_cut_to_200_chars() {
        assert_eq!(first_failure(&"x".repeat(300)).len(), 200);
    }

    #[test_id(tsvlx2a)]
    #[test]
    fn a_retry_stamp_counts_only_for_the_head_it_names() {
        assert_eq!(last_attempt("abc 100", "abc"), Some(100));
        assert_eq!(last_attempt("def 100", "abc"), None);
        assert_eq!(last_attempt("100", "abc"), None);
    }

    #[test_id(tw08y34)]
    #[test]
    fn retry_waits_out_the_interval() {
        assert!(retry_due(None, 100, 1800));
        assert!(!retry_due(Some(100), 1899, 1800));
        assert!(retry_due(Some(100), 1900, 1800));
    }

    /// A fault on `head` with no built release, a `release` that answers `status` with `current`
    /// and fails every build, recording it.
    struct NotBuilt {
        t: testkit::TempDir,
        cfg: Cfg,
        head: String,
        units: Arc<runtime::units::ScriptedUnits>,
        _env: testkit::EnvGuard,
    }

    impl NotBuilt {
        fn new(superseded: bool) -> Self {
            Self::in_state(superseded, "accepted")
        }

        fn in_state(superseded: bool, state: &str) -> Self {
            crate::incident::recorder::start();
            let t = testkit::TempDir::new("deploy-fault-not-built");
            let (repo, old, new) = two_commits(t.path());
            let (head, current) = if superseded { (old, new) } else { (new, old) };
            for d in ["queue/spira", "run", "releases"] {
                std::fs::create_dir_all(t.path().join(d)).unwrap();
            }
            let layer = t.path().join("config-layer");
            std::fs::write(&layer, "[spira]\n").unwrap();
            let env = testkit::env(&[("SPIRA_TOML", layer.to_str())]);
            let bin = t.path().join("release");
            testkit::write_exe(&bin, &format!("#!/bin/sh\nif [ \"$1\" = status ]; then echo '{{\"current\":\"{current}\",\"releases\":[{{\"sha\":\"{head}\",\"state\":\"{state}\"}}]}}'; exit 0; fi\necho \"$*\" >> {}\necho 'release: refused; nothing changed' >&2\nexit 1\n", t.path().join("calls").display()));
            std::fs::write(
                t.path().join("queue/spira/deploy-fault"),
                format!("{head} release build exited 1\n"),
            )
            .unwrap();
            let units = Arc::new(runtime::units::ScriptedUnits::new(Arc::new(
                runtime::ports::VirtualClock::new(0),
            )));
            units.script(ACTIVATION_TASK, 60_000, runtime::units::Exit::Code(0));
            let cfg = Cfg {
                release_bin: bin.display().to_string(),
                repos: mapped("spira", &repo),
                retry_secs: 1800,
                build_timeout_secs: 5,
                releases: Some(t.path().join("releases")),
                units: units.clone(),
            };
            NotBuilt {
                t,
                cfg,
                head,
                units,
                _env: env,
            }
        }

        fn pass(&self, now: i64) {
            run(
                now,
                &self.t.path().join("queue"),
                &self.t.path().join("run"),
                "db",
                "spira",
                &self.cfg,
            );
        }

        fn ran(&self, verb: &str) -> usize {
            std::fs::read_to_string(self.t.path().join("calls"))
                .unwrap_or_default()
                .lines()
                .filter(|l| l.starts_with(verb))
                .count()
        }

        fn builds(&self) -> usize {
            self.ran("build ")
        }

        /// Gives the head an accepted release whose `activate` fails.
        fn build_release(&self) -> String {
            let bin = format!("releases/{}/bin", self.head);
            std::fs::create_dir_all(self.t.path().join(&bin)).unwrap();
            let bin = format!("{bin}/release");
            testkit::write_exe(
                self.t.path().join(&bin),
                &format!(
                    "#!/bin/sh\necho \"$*\" >> {}\nexit 1\n",
                    self.t.path().join("calls").display()
                ),
            );
            bin
        }

        fn last_alarm(&self) -> String {
            let calls = crate::incident::recorder::calls();
            calls
                .iter()
                .rev()
                .find_map(|c| match c {
                    crate::incident::recorder::Call::Raised(f) => Some(f.body.clone()),
                    _ => None,
                })
                .unwrap_or_default()
        }

        fn append(&self, file: &str, text: &str) {
            use std::io::Write as _;
            std::fs::OpenOptions::new()
                .append(true)
                .open(self.t.path().join(file))
                .unwrap()
                .write_all(text.as_bytes())
                .unwrap();
        }
    }

    const HOST_FAULT: &str = "release activate exited 1: activating x failed, rolled back to y | spira-runtime-prod.service: restart failed: unit manager: systemd: auth: Resource temporarily unavailable (os error 11) | UNDO INCOMPLETE: | restart spira-runtime-prod.service on the previous release: systemctl --user restart spira-runtime-prod.service failed (exit status: 1)";
    const UNIT: &str = "spira-runtime-prod.service";

    impl NotBuilt {
        fn rolled_back(why: &str, unit: Option<UnitState>) -> Self {
            let f = Self::in_state(false, "rolled_back");
            f.build_release();
            std::fs::write(
                f.t.path().join("queue/spira/deploy-fault"),
                format!("{} {why}\n", f.head),
            )
            .unwrap();
            if let Some(state) = unit {
                f.units.install(
                    UNIT,
                    runtime::units::UnitFacts {
                        state,
                        main_pid: None,
                        exit: None,
                        since_ms: None,
                    },
                );
            }
            f
        }

        fn started(&self) -> Vec<String> {
            let name = runtime::units::unit_name(ACTIVATION_TASK, &self.head).unwrap();
            self.units.argv(&name)
        }
    }

    #[test_id(t1hq6mw)]
    #[test]
    fn a_rollback_whose_undo_failed_on_the_same_unit_is_activated_once_that_unit_is_active() {
        let f = NotBuilt::rolled_back(HOST_FAULT, Some(UnitState::Active));
        f.pass(1000);
        let argv = f.started();
        let bin =
            f.t.path()
                .join("releases")
                .join(&f.head)
                .join("bin/release");
        let want = [bin.display().to_string(), "activate".into(), f.head.clone()];
        assert!(
            argv.windows(3).any(|w| w == want),
            "`release activate <head>` runs from the head's own binary in a unit: {argv:?}"
        );
        assert_eq!(f.ran("activate "), 0, "this process does not run it");
        assert!(f.t.path().join("queue/spira/deploy-fault").exists());
        assert!(
            !f.last_alarm().contains("not accepted"),
            "{}",
            f.last_alarm()
        );
    }

    #[test_id(tzgq5t9)]
    #[test]
    fn a_retry_still_running_in_its_unit_is_not_started_again() {
        let f = NotBuilt::rolled_back(HOST_FAULT, Some(UnitState::Active));
        f.pass(1000);
        f.pass(1001);
        let starts = f
            .units
            .calls()
            .iter()
            .filter(|c| c.starts_with("start "))
            .count();
        assert_eq!(starts, 1, "{:?}", f.units.calls());
        assert!(
            f.last_alarm().contains("is still running in"),
            "{}",
            f.last_alarm()
        );
    }

    #[test_id(t7c4v2d)]
    #[test]
    fn a_rollback_whose_unit_is_not_yet_active_waits_for_it_and_activates_nothing() {
        let f = NotBuilt::rolled_back(HOST_FAULT, Some(UnitState::Activating));
        f.pass(1000);
        assert!(f.started().is_empty());
        assert_eq!(f.ran("activate "), 0);
        let alarm = f.last_alarm();
        assert!(
            alarm.contains(&format!("waits for {UNIT} to be active")),
            "{alarm}"
        );
    }

    #[test_id(tr2w7kb)]
    #[test]
    fn a_failed_activation_in_its_own_unit_stamps_the_failure_under_its_identity() {
        let t = testkit::TempDir::new("deploy-fault-wrapper");
        let (bin, stamp) = (t.path().join("release"), t.path().join("stamp"));
        testkit::write_exe(
            &bin,
            "#!/bin/sh\necho first >&2\necho 'last words' >&2\nexit 3\n",
        );
        let o = Command::new("sh")
            .args(["-c", RECORD_RETRY, "activate-retry"])
            .arg(t.path().join("lock"))
            .arg(&stamp)
            .args(["abc 1000", "ident", "5", "abc"])
            .arg(&bin)
            .output()
            .unwrap();
        assert_eq!(o.status.code(), Some(3));
        let text = std::fs::read_to_string(&stamp).unwrap();
        assert_eq!(
            failed_under(&text, "abc", "ident"),
            Some("retry `release activate abc` failed (exit status: 3): last words")
        );
    }

    #[test_id(tn3k8fy)]
    #[test]
    fn a_rolled_back_release_whose_undo_did_not_fail_is_not_activated() {
        let why = "release activate exited 1: activating x failed, rolled back to y | spira-runtime-prod.service: restart failed: Job failed";
        let f = NotBuilt::rolled_back(why, Some(UnitState::Active));
        f.pass(1000);
        assert!(f.started().is_empty());
        assert_eq!(f.ran("activate "), 0);
        assert!(
            f.last_alarm().contains("is rolled_back, not accepted"),
            "{}",
            f.last_alarm()
        );
    }

    #[test_id(tq9d2xe)]
    #[test]
    fn an_undo_failure_on_another_unit_than_the_activations_does_not_make_it_the_hosts() {
        let why = "other.service: restart failed: x | UNDO INCOMPLETE: | restart spira-runtime-prod.service on the previous release: y";
        assert!(host_failed_units(why).is_empty());
        assert_eq!(host_failed_units(HOST_FAULT), [UNIT]);
        let one_line = "x.service: restart failed: e | UNDO INCOMPLETE: restart x.service on the previous release: systemctl failed";
        assert_eq!(host_failed_units(one_line), ["x.service"]);
    }

    #[test_id(tfex8g7)]
    #[test]
    fn a_fault_the_release_in_force_contains_is_cleared_with_its_alarm_and_nothing_is_built() {
        let f = NotBuilt::new(true);
        let reference = format!("incident:deploy-fault:spira:{}", f.head);
        std::fs::write(
            f.t.path().join("run/incident-alarms.tsv"),
            format!("{reference}\t1\t1\tt\n"),
        )
        .unwrap();
        std::fs::write(
            f.t.path().join("run/deploy-fault-retry.spira"),
            format!("{} 990", f.head),
        )
        .unwrap();
        f.pass(1000);
        assert_eq!(f.builds(), 0, "a superseded head is not built");
        assert!(
            !f.t.path().join("queue/spira/deploy-fault").exists(),
            "the marker clears, even before a retry is due"
        );
        assert_eq!(
            crate::incident::recorder::calls(),
            [crate::incident::recorder::Call::Cleared(reference)]
        );
    }

    #[test_id(t0c2ckg)]
    #[test]
    fn a_failed_retry_is_refused_while_its_inputs_are_unchanged() {
        let f = NotBuilt::new(false);
        f.pass(1000);
        assert_eq!(f.builds(), 1);
        let first = f.last_alarm();
        f.pass(1000 + 1800);
        assert_eq!(f.builds(), 1, "the same build is not run again");
        let second = f.last_alarm();
        assert!(
            second.contains("retry is refused")
                && second.contains("release: refused; nothing changed"),
            "{second}"
        );
        assert!(
            second.contains(&f.cfg.release_bin) && second.contains("config-layer"),
            "it names what would change it: {second}"
        );
        assert_eq!(
            first, second,
            "the alarm the intake files at the failure already says so"
        );
    }

    #[test_id(t5k11t1)]
    #[test]
    fn a_changed_release_binary_is_retried() {
        let f = NotBuilt::new(false);
        f.pass(1000);
        f.append("release", "# another release\n");
        f.pass(1000 + 1800);
        assert_eq!(f.builds(), 2);
    }

    #[test_id(t3tu1cm)]
    #[test]
    fn a_changed_configuration_is_retried_once_the_interval_has_passed() {
        let f = NotBuilt::new(false);
        f.pass(1000);
        f.append("config-layer", "task_modes = \"\"\n");
        f.pass(1000 + 60);
        assert_eq!(f.builds(), 1, "not before the retry interval");
        f.pass(1000 + 1800);
        assert_eq!(f.builds(), 2);
    }

    #[test_id(teac6ip)]
    #[test]
    fn a_failed_activation_is_refused_until_the_heads_own_binary_changes() {
        let f = NotBuilt::new(false);
        let bin = f.build_release();
        f.pass(1000);
        f.pass(1000 + 1800);
        assert_eq!(f.ran("activate "), 1);
        assert!(
            f.last_alarm().contains("retry is refused") && f.last_alarm().contains(&bin),
            "{}",
            f.last_alarm()
        );
        f.append(&bin, "# rebuilt\n");
        f.pass(1000 + 3600);
        assert_eq!(f.ran("activate "), 2);
    }

    #[test_id(tmqkv22)]
    #[test]
    fn a_new_failure_ends_the_held_alarm_once_so_the_intake_files_its_text() {
        use crate::incident::recorder::Call;
        let f = NotBuilt::new(false);
        let reference = format!("incident:deploy-fault:spira:{}", f.head);
        std::fs::write(
            f.t.path().join("run/incident-alarms.tsv"),
            format!("{reference}\t1\t1\tt\n"),
        )
        .unwrap();
        f.pass(1000);
        f.pass(1000 + 1800);
        let calls = crate::incident::recorder::calls();
        assert!(
            matches!(&calls[..], [Call::Cleared(r), Call::Raised(_), Call::Raised(_)] if *r == reference),
            "{calls:?}"
        );
    }

    /// The world the production unit gives the check: no `$SPIRA_REPO`, the repo map in the
    /// configuration, and a marker for the commit before the one in force.
    struct Production {
        t: testkit::TempDir,
        head: String,
        current: String,
        _env: testkit::EnvGuard,
    }

    impl Production {
        fn new(row: &str) -> Self {
            crate::incident::recorder::start();
            crate::log::capture::start();
            let t = testkit::TempDir::new("deploy-fault-production");
            let (repo, head, current) = two_commits(t.path());
            for d in ["queue/spira", "run", "releases"] {
                std::fs::create_dir_all(t.path().join(d)).unwrap();
            }
            let path = |p: &str| t.path().join(p).display().to_string();
            let map = t.path().join("fixture.repos");
            std::fs::write(
                &map,
                format!(
                    "{row} | {} | queue.local | local/main |  |\n",
                    repo.display()
                ),
            )
            .unwrap();
            let toml = spira_config::process::fixture_toml(
                t.path(),
                &[
                    ("SPIRA_REPO_MAP", map.to_str().unwrap()),
                    ("SPIRA_HOME_REPO", "spira"),
                ],
            );
            let bin = t.path().join("release");
            testkit::write_exe(&bin, &format!("#!/bin/sh\nif [ \"$1\" = status ]; then echo '{{\"current\":\"{current}\",\"releases\":[]}}'; exit 0; fi\necho \"$*\" >> {}\nexit 1\n", path("calls")));
            std::fs::write(
                t.path().join("queue/spira/deploy-fault"),
                format!("{head} release build exited 1\n"),
            )
            .unwrap();
            std::fs::write(
                t.path().join("run/deploy-fault-retry.spira"),
                format!("{head} 1"),
            )
            .unwrap();
            let home = spira_config::process::fixture_home().display().to_string();
            let env = testkit::env(&[
                ("SPIRA_TOML", toml.to_str()),
                ("SPIRA_HOME", Some(&home)),
                ("SPIRA_RELEASE", None),
                ("SPIRA_REPO", None),
                ("SPIRA_REPO_MAP", None),
                ("SPIRA_HOME_REPO", None),
            ]);
            Production {
                t,
                head,
                current,
                _env: env,
            }
        }

        fn pass(&self) {
            let at = |p: &str| self.t.path().join(p);
            let cfg = spira_config::process::with_fresh(|| {
                Cfg::resolve(
                    at("release").display().to_string(),
                    1800,
                    5,
                    Some(at("releases")),
                    scripted_units(),
                )
            })
            .unwrap()
            .unwrap();
            run(100_000, &at("queue"), &at("run"), "db", "spira", &cfg);
        }

        fn calls(&self) -> String {
            std::fs::read_to_string(self.t.path().join("calls")).unwrap_or_default()
        }

        fn exists(&self, file: &str) -> bool {
            self.t.path().join(file).exists()
        }

        fn raised(&self) -> Vec<String> {
            let calls = crate::incident::recorder::calls();
            calls
                .into_iter()
                .filter_map(|c| match c {
                    crate::incident::recorder::Call::Raised(f) => Some(f.body),
                    crate::incident::recorder::Call::Cleared(_) => None,
                })
                .collect()
        }
    }

    #[test_id(t8pm3uv)]
    #[test]
    fn with_no_repo_in_the_environment_the_repo_map_checkout_clears_a_carried_fault() {
        let p = Production::new("spira");
        p.pass();
        assert_eq!(p.calls(), "", "nothing is built or activated");
        assert!(
            !p.exists("queue/spira/deploy-fault") && !p.exists("run/deploy-fault-retry.spira"),
            "the marker and its stamp go"
        );
        let lines = crate::log::capture::take();
        let (head, current) = (&p.head, &p.current);
        assert!(
            lines.iter().any(
                |l| l.contains(&format!("current {current} contains {head}"))
                    && l.ends_with("marker cleared")
            ),
            "{lines:?}"
        );
    }

    #[test_id(t2obtlh)]
    #[test]
    fn a_marker_whose_repository_the_map_does_not_name_is_not_retried_and_the_alarm_says_so() {
        let p = Production::new("elsewhere");
        p.pass();
        assert_eq!(p.calls(), "", "nothing is built or activated");
        assert!(p.exists("queue/spira/deploy-fault"), "the marker stands");
        let unresolved = "names no checkout for repository \"spira\"";
        let bodies = p.raised();
        assert!(
            bodies.len() == 1 && bodies[0].contains(unresolved),
            "{bodies:?}"
        );
        let lines = crate::log::capture::take();
        assert!(lines.iter().any(|l| l.contains(unresolved)), "{lines:?}");
    }

    #[test_id(tgob2t9)]
    #[test]
    fn when_git_cannot_answer_nothing_is_retried_and_a_held_alarm_is_filed_afresh_once() {
        use crate::incident::recorder::Call;
        let f = NotBuilt::new(false);
        let gone = f.t.path().join("not-a-checkout");
        std::fs::create_dir(&gone).unwrap();
        let cfg = Cfg {
            release_bin: f.cfg.release_bin.clone(),
            repos: mapped("spira", &gone),
            retry_secs: 1800,
            build_timeout_secs: 5,
            releases: None,
            units: scripted_units(),
        };
        let reference = format!("incident:deploy-fault:spira:{}", f.head);
        std::fs::write(
            f.t.path().join("run/incident-alarms.tsv"),
            format!("{reference}\t1\t1\tt\n"),
        )
        .unwrap();
        for now in [1000, 1000 + 1800] {
            run(
                now,
                &f.t.path().join("queue"),
                &f.t.path().join("run"),
                "db",
                "spira",
                &cfg,
            );
        }
        assert_eq!((f.builds(), f.ran("activate ")), (0, 0));
        assert!(f.t.path().join("queue/spira/deploy-fault").exists());
        assert!(
            f.last_alarm().contains("fatal: not a git repository"),
            "{}",
            f.last_alarm()
        );
        let calls = crate::incident::recorder::calls();
        assert!(
            matches!(&calls[..], [Call::Cleared(r), Call::Raised(_), Call::Raised(_)] if *r == reference),
            "{calls:?}"
        );
    }

    #[test_id(t8tarci)]
    #[test]
    fn a_release_status_that_cannot_answer_stops_the_retry_and_the_alarm_says_why() {
        let f = NotBuilt::new(false);
        testkit::write_exe(f.t.path().join("release"), &format!("#!/bin/sh\nif [ \"$1\" = status ]; then echo 'release: no machine record' >&2; exit 3; fi\necho \"$*\" >> {}\n", f.t.path().join("calls").display()));
        f.pass(1000);
        assert_eq!((f.builds(), f.ran("activate ")), (0, 0));
        assert!(f.t.path().join("queue/spira/deploy-fault").exists());
        assert!(
            f.last_alarm().contains("release: no machine record"),
            "{}",
            f.last_alarm()
        );
    }
}
