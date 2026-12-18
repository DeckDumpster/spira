//! What `deploy-fault-check` asks of the host: land-local leaves `<queue dir>/<repo>/deploy-fault`
//! (`<head> <why>`) when a landing's release deploy failed. A retry activates the head's built
//! release from its own `bin/release`, or rebuilds one not built yet, and stamps a failure so it
//! is not repeated on unchanged inputs; a marker the release in force carries is cleared.

use release::activate::BUSY_STATUS;
use runtime::units::{UnitSpec, Units};
use spira_config::bounded::Counted as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;

pub struct Cfg {
    pub release_bin: String,
    pub build_timeout_secs: u64,
    /// `$SPIRA_RELEASES`: where an accepted release of the head is looked for. `None` when the
    /// box names none, and the retry only rebuilds.
    pub releases: Option<PathBuf>,
    /// The unit manager an activation that restarts the caller's own unit is started through.
    pub units: Arc<dyn Units>,
    /// Runs the activation that is a child of this process.
    pub exec: Exec,
}

pub type Exec = fn(&mut Command) -> std::io::Result<Output>;

pub fn exec(command: &mut Command) -> std::io::Result<Output> {
    command.counted().output()
}

pub fn parse(marker: &str) -> Option<(&str, &str)> {
    let line = marker.lines().next()?.trim();
    let (head, why) = line.split_once(' ').unwrap_or((line, ""));
    (!head.is_empty() && head.bytes().all(|b| b.is_ascii_hexdigit())).then_some((head, why.trim()))
}

fn last_line(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    text.lines().last().unwrap_or("").to_string()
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
            last_line(&o.stderr)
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
    /// Anything else: looked at again on the next pass.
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

pub const ACTIVATION_TASK: &str = "release-activate";

/// Runs in the unit that carries a retried activation: takes the activation lock, and on a
/// failed activation records it as the retry's failure, since the checking process that
/// started it may be the unit the activation restarts.
const RECORD_RETRY: &str = r#"lock=$1; stamp=$2; at=$3; identity=$4; secs=$5; head=$6; busy=$7; shift 7
exec 9>>"$lock"
flock -n 9 || exit 0
err=$(timeout "$secs" "$@" 2>&1 >/dev/null); rc=$?
if [ "$rc" -eq 0 ]; then
  exec 9>&-
  queue=${1%/*/bin/release}/current/bin/queue
  [ -x "$queue" ] && "$queue" activate-landed "$(basename "$(dirname "$lock")")"
  exit 0
fi
[ "$rc" -eq "$busy" ] && { rm -f "$stamp"; exit 0; }
last=$(printf '%s\n' "$err" | awk 'NF { l = $0 } END { print l }')
printf '%s\n%s\nretry `release activate %s` failed (exit status: %s): %s' "$at" "$identity" "$head" "$rc" "$last" > "$stamp.new" && mv "$stamp.new" "$stamp"
exit "$rc"
"#;

/// Where an activation runs.
enum Run<'a> {
    /// A child of this process, waited on.
    Child { stamp: &'a Path },
    /// A unit of its own that survives this process; its failure is recorded in `stamp`.
    OwnUnit {
        stamp: &'a Path,
        at: &'a str,
        identity: &'a str,
    },
}

/// Activate the head's built release from its own binary, under the activation lock land-local
/// takes (`<queue dir>/<repo>/lock.activate`), and only when the release machine has it
/// accepted (or published: an activation started and did not finish; or rolled back, when
/// `redrive` says its rollback's cause is one an activation clears: the undo failed the same way,
/// or the store could not be reached) and the head is newer
/// than `current`: a hand activation of a later release does not clear the marker, and
/// activating the head over it would roll back.
fn retry_activate(
    cfg: &Cfg,
    releases: &Path,
    repo_dir: &Path,
    head: &str,
    (current, state, repo): (&str, &str, &str),
    (redrive, run): (bool, Run),
) -> Retry {
    if !(matches!(state, "accepted" | "published") || (redrive && state == "rolled_back")) {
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
    let stamp = match run {
        Run::Child { stamp } => stamp,
        Run::OwnUnit {
            stamp,
            at,
            identity,
        } => {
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
    };
    // batch-job: release activation restarts units and drains oneshots, bounded by timeout(1)
    let out = (cfg.exec)(
        Command::new("timeout")
            .arg(cfg.build_timeout_secs.to_string())
            .arg(&bin)
            .args(["activate", head, "--repo", repo]),
    );
    match out {
        Ok(o) if o.status.success() => {
            drop(lock);
            activate_landed(cfg, releases, repo_dir);
            Retry::Activated(format!("retry `release activate {head}` succeeded"))
        }
        Ok(o) if o.status.code() == Some(BUSY_STATUS.into()) => {
            let _ = std::fs::remove_file(stamp);
            Retry::Not(format!(
                "not activated: another activation is running; retrying next pass ({})",
                last_line(&o.stderr)
            ))
        }
        Ok(o) => Retry::Failed(format!(
            "retry `release activate {head}` failed ({}): {}",
            o.status,
            last_line(&o.stderr)
        )),
        Err(e) => Retry::Not(format!("retry could not run {}: {e}", bin.display())),
    }
}

/// A landing may have been restarted away while the retry held the activation lock.
fn activate_landed(cfg: &Cfg, releases: &Path, repo_dir: &Path) {
    let queue = releases.join("current/bin/queue");
    let Some(name) = repo_dir.file_name().filter(|_| queue.is_file()) else {
        return;
    };
    // batch-job: an activation, bounded by timeout(1)
    let out = (cfg.exec)(
        Command::new("timeout")
            .arg(cfg.build_timeout_secs.to_string())
            .arg(&queue)
            .arg("activate-landed")
            .arg(name),
    );
    if !matches!(&out, Ok(o) if o.status.success()) {
        eprintln!("deploy-fault: `queue activate-landed` failed: {out:?}");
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
        BUSY_STATUS.to_string(),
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

fn blind_path(run_dir: &Path, name: &str) -> PathBuf {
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
    /// Whether the rolled-back release is activated again in a unit of its own: its units failed
    /// again on the previous release, or the store could not be reached.
    pub redrive: bool,
}

/// One retry: the attempt stamped (`<head> <epoch>`) before it runs, an activation of the built
/// release, else a rebuild; a failure is stamped under the attempt's identity.
pub fn retry(cfg: &Cfg, repo_dir: &Path, stamp: &Path, a: Attempt) -> Retry {
    let Attempt {
        head,
        identity,
        built,
        behind,
        redrive,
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
            if redrive {
                (
                    true,
                    Run::OwnUnit {
                        stamp,
                        at: &at,
                        identity,
                    },
                )
            } else {
                (false, Run::Child { stamp })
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

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::ports::VirtualClock;
    use runtime::units::ScriptedUnits;

    const HEAD: &str = "ae22e0018f8c0000000000000000000000000000";

    fn redriven(state: &str, redrive: bool) -> Retry {
        let units = Arc::new(ScriptedUnits::new(Arc::new(VirtualClock::new(0))));
        units.script(ACTIVATION_TASK, 1000, runtime::units::Exit::Code(0));
        let dir = testkit::TempDir::new("deploy-fault-redrive");
        let cfg = Cfg {
            release_bin: "release".into(),
            build_timeout_secs: 60,
            releases: None,
            units,
            exec,
        };
        let stamp = dir.path().join("stamp");
        retry_activate(
            &cfg,
            dir.path(),
            dir.path(),
            HEAD,
            ("", state, "checkout"),
            (
                redrive,
                Run::OwnUnit {
                    stamp: &stamp,
                    at: "at",
                    identity: "id",
                },
            ),
        )
    }

    #[test_id(ttofvv4)]
    #[test]
    fn a_rolled_back_release_is_activated_in_its_own_unit_only_when_a_redrive_is_asked() {
        let Retry::Not(started) = redriven("rolled_back", true) else {
            panic!("not a refusal to wait")
        };
        assert!(started.contains("started in its own unit"), "{started}");
        let Retry::Not(refused) = redriven("rolled_back", false) else {
            panic!("not refused")
        };
        assert_eq!(
            refused,
            format!("not activated: release {HEAD} is rolled_back, not accepted")
        );
    }

    fn activation_ending(exec: Exec) -> (Retry, Option<String>) {
        let dir = testkit::TempDir::new("deploy-fault-child");
        let cfg = Cfg {
            release_bin: "release".into(),
            build_timeout_secs: 60,
            releases: None,
            units: Arc::new(ScriptedUnits::new(Arc::new(VirtualClock::new(0)))),
            exec,
        };
        let stamp = dir.path().join("stamp");
        let tried = retry(
            &cfg,
            dir.path(),
            &stamp,
            Attempt {
                head: HEAD,
                at: 7,
                identity: "id",
                built: Some(dir.path()),
                behind: ("", "accepted", "checkout"),
                redrive: false,
            },
        );
        (tried, std::fs::read_to_string(&stamp).ok())
    }

    fn ended(code: i32, stderr: &str) -> std::io::Result<Output> {
        Ok(Output {
            status: std::os::unix::process::ExitStatusExt::from_raw(code << 8),
            stdout: Vec::new(),
            stderr: stderr.into(),
        })
    }

    #[test_id(tcq5yqd)]
    #[test]
    fn an_activation_refused_for_a_running_one_is_no_attempt_and_names_it() {
        let (tried, stamp) = activation_ending(|_| {
            ended(
                BUSY_STATUS.into(),
                "release: an activation of beef is running; nothing changed\n",
            )
        });
        assert_eq!(
            tried,
            Retry::Not("not activated: another activation is running; retrying next pass (release: an activation of beef is running; nothing changed)".into())
        );
        assert_eq!(stamp, None);
    }

    #[test_id(trrmzl5)]
    #[test]
    fn an_activation_that_fails_otherwise_is_stamped_as_a_failure() {
        let (tried, stamp) = activation_ending(|_| ended(1, "boom\n"));
        let failure = format!("retry `release activate {HEAD}` failed (exit status: 1): boom");
        assert_eq!(tried, Retry::Failed(failure.clone()));
        assert_eq!(stamp, Some(format!("{HEAD} 7\nid\n{failure}")));
    }
}
