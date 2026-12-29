//! The lease as lc-serve holds it: the minute's extension, the `lease` verbs, and the refusal
//! of changes without it. A change to work never waits on S3; an outside change asks it anew.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use serde_json::json;
use spira_pub::{topics, Class, Ended, Publisher};

use super::s3::S3;
use super::{Backup, Facts, Kernel, Lease, EXTEND_EVERY};
use crate::callers::Answer;
use crate::control::served::Host;
use crate::serve::compose::Pace;
use crate::{CANNOT_TELL, REFUSED};

pub(crate) const LOG: &str = "lease.log";
/// Retained while a running installation does not hold the lease.
const ALARM: &str = "alarm/lease";
/// How long a request waits for a restarted holder's first extension.
const FIRST_EXTENSION: Duration = Duration::from_secs(2);
/// After claims are restored, how long nothing reclaims them.
const RECLAIM_GRACE: Duration = Duration::from_secs(2 * 60);
const UNSET: &str = "lc-serve holds no lease: restart it after setting lease_url";

#[derive(Clone)]
pub(crate) struct Edge {
    pub url: String,
    pub key_file: String,
}

impl Edge {
    /// `None` while `lease_url` is empty: there is no lease. A key that cannot be read is not
    /// an empty one.
    pub(crate) fn from_process() -> Result<Option<Edge>, String> {
        let cfg = spira_config::process::cfg;
        let url = cfg("SPIRA_LEASE_URL")?;
        Ok(match url.is_empty() {
            true => None,
            false => Some(Edge {
                url,
                key_file: cfg("SPIRA_LEASE_KEY_FILE")?,
            }),
        })
    }
}

type Restore = Box<dyn Fn() -> Result<usize, String> + Send + Sync>;

#[derive(Default)]
struct Resumed {
    held: bool,
    reclaim_from: Option<Duration>,
}

/// The lease as requests meet it.
pub(crate) struct Gate {
    lease: Arc<Lease>,
    /// Takes the running sessions' claims again, for them to renew.
    restore: Restore,
    resumed: Mutex<Resumed>,
    extended: (Mutex<bool>, Condvar),
}

impl Gate {
    pub(crate) fn new(lease: Arc<Lease>, restore: Restore) -> Gate {
        let resumed = Mutex::new(Resumed {
            held: lease.carried(),
            reclaim_from: None,
        });
        Gate {
            lease,
            restore,
            resumed,
            extended: Default::default(),
        }
    }

    /// The holder's minute.
    pub(crate) fn extend(&self) {
        self.lease.extend();
        *self.extended.0.lock().unwrap_or_else(|p| p.into_inner()) = true;
        self.extended.1.notify_all();
    }

    /// Seconds left, or why nothing may be changed. Claims are restored before the first yes
    /// after a no, so nothing that waited on the yes reclaims them.
    pub(crate) fn held(&self) -> Result<u64, String> {
        if self.lease.was_holder() {
            let done = self.extended.0.lock().unwrap_or_else(|p| p.into_inner());
            let _ = self
                .extended
                .1
                .wait_timeout_while(done, FIRST_EXTENSION, |done| !*done);
        }
        let status = self.lease.status();
        let mut resumed = self.resumed.lock().unwrap_or_else(|p| p.into_inner());
        if status.is_err() {
            // Before the first extension a restarted holder does not yet know it lost nothing.
            let extended = *self.extended.0.lock().unwrap_or_else(|p| p.into_inner());
            resumed.held &= !extended;
        } else if !resumed.held {
            let restored = (self.restore)()
                .map_err(|e| format!("the running sessions' claims are not restored: {e}"))?;
            resumed.held = true;
            resumed.reclaim_from = (restored > 0).then(|| self.lease.now() + RECLAIM_GRACE);
        }
        status
    }

    /// Why the request `argv` is not to be run, when it is not.
    pub(crate) fn refusal(&self, argv: &[String]) -> Option<String> {
        if !is_change(argv) {
            return None;
        }
        if let Err(why) = self.held() {
            return Some(why);
        }
        let from = self
            .resumed
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .reclaim_from;
        (is_reclaim(argv) && from.is_some_and(|from| self.lease.now() < from)).then(|| {
            "the lease has just returned: running sessions have until the grace ends to renew their claims"
                .to_string()
        })
    }
}

fn is_reclaim(argv: &[String]) -> bool {
    match argv.first().map(String::as_str) {
        Some("holder-dead") => true,
        Some("event") => argv
            .windows(2)
            .any(|w| w[0] == "--kind" && w[1].contains("HolderDead")),
        _ => false,
    }
}

struct Served {
    /// The reason it could not be set up stands for every answer.
    gate: Result<Arc<Gate>, String>,
    log: PathBuf,
    host: Host,
}

static SERVED: OnceLock<Served> = OnceLock::new();

struct StoreFacts(Host);

impl Facts for StoreFacts {
    fn head(&self) -> Result<u64, String> {
        self.0.store()?.contract().head().map_err(|e| e.to_string())
    }

    fn backup(&self) -> Result<Backup, String> {
        let head = self.head()?;
        let oldest = crate::durability::served_oldest_unshipped(head)
            .ok_or("no off-box backup is configured (lc_backup_url)")??;
        Ok(Backup {
            shipped_through: oldest.map_or(head, |(rev, _)| rev.saturating_sub(1)),
            complete: oldest.is_none(),
        })
    }
}

fn say(log: &Path, at: i64, text: &str) {
    crate::disk::log_line(log, format!("t={at} {text}\n"));
}

/// The alarm's text: a running installation is one the operator has not halted.
pub(crate) fn alarm(status: &Result<u64, String>, halted: bool) -> Option<String> {
    let why = status.as_ref().err().filter(|_| !halted)?;
    Some(format!(
        "this installation is running without the active-installation lease, so it changes nothing: {why}"
    ))
}

/// Publishes in-process: it must not depend on filing an item, which needs the lease.
fn announce(publisher: Option<&Publisher>, text: Option<&str>, since: i64) {
    let Some(p) = publisher else { return };
    let queued = match text {
        Some(text) => p.publish(
            Class::State,
            ALARM,
            &json!({ "text": text, "since": since, "at": since }),
        ),
        None => p.clear(ALARM),
    };
    let _ = p.connect();
    if let Err(e) = queued {
        eprintln!("spira-lc serve: {ALARM} not published: {e}");
    }
}

/// Starts the holder's thread. Nothing here reaches S3 on the caller's thread.
pub(crate) fn install(
    edge: &Edge,
    run: &Path,
    host: &Host,
    pace: Arc<dyn Pace>,
    publisher: Result<Publisher, String>,
) -> Result<(), String> {
    let lease = S3::new(&edge.url, &edge.key_file).and_then(|bucket| {
        let boot = spira_provider_sdk::process::boot_id().ok_or("the boot id cannot be read")?;
        Lease::open(
            run,
            boot,
            Box::new(bucket),
            Arc::new(Kernel),
            Box::new(StoreFacts(host.clone())),
        )
        .map(Arc::new)
    });
    let log = run.join(LOG);
    let gate = lease.map(|lease| {
        let host = host.clone();
        let restore: Restore = Box::new(move || match host.configured() {
            // No store, no claims.
            None => Ok(0),
            Some(store) => store?
                .restore_claims(&crate::control::served::request_id())
                .map_err(|e| e.to_string()),
        });
        Arc::new(Gate::new(lease, restore))
    });
    if let Err(e) = &gate {
        eprintln!("spira-lc serve: the lease is not set up: {e}");
    }
    let served = Served {
        gate: gate.clone(),
        log: log.clone(),
        host: host.clone(),
    };
    SERVED
        .set(served)
        .map_err(|_| "the lease is already set".to_string())?;
    let halted = run.join("world.halted");
    let host = host.clone();
    let publisher = publisher
        .inspect_err(|e| eprintln!("spira-lc serve: {ALARM} is not published: {e}"))
        .ok();
    if let Some(p) = &publisher {
        p.resident();
        p.ended_values(Ended::Clears, &[topics::ALARMS]);
    }
    std::thread::spawn(move || {
        let mut held = false;
        let mut since = None;
        loop {
            let now = match &gate {
                Ok(gate) => {
                    gate.extend();
                    gate.held()
                }
                Err(e) => Err(format!("the lease is not set up: {e}")),
            };
            match &now {
                Ok(_) if !held => say(&log, host.now(), "holding the lease"),
                Err(why) if held => say(
                    &log,
                    host.now(),
                    &format!("stopped holding the lease: {why}"),
                ),
                _ => {}
            }
            held = now.is_ok();
            let text = alarm(&now, halted.exists());
            since = text.as_ref().map(|_| since.unwrap_or_else(|| host.now()));
            announce(
                publisher.as_ref(),
                text.as_deref(),
                since.unwrap_or_default(),
            );
            pace.wait("lease", EXTEND_EVERY);
        }
    });
    Ok(())
}

fn refused(what: &str, why: &str) {
    if let Some(s) = SERVED.get() {
        say(&s.log, s.host.now(), &format!("refused {what}: {why}"));
    }
}

/// Whether lc-serve's own passes may change work: always without a lease.
pub(crate) fn may_change() -> bool {
    SERVED
        .get()
        .is_none_or(|s| s.gate.as_ref().is_ok_and(|g| g.held().is_ok()))
}

/// The answer to a request that changes work without the lease. It is not kept against the
/// request's id: a later send is judged again.
pub(crate) fn refusal(argv: &[String]) -> Option<Answer> {
    let why = match &SERVED.get()?.gate {
        Ok(gate) => gate.refusal(argv),
        Err(e) => is_change(argv).then(|| format!("the lease is not set up: {e}")),
    }?;
    refused(&format!("change to work: {}", described(argv)), &why);
    Some(Answer {
        code: CANNOT_TELL,
        stderr: format!(
            "cannot tell: this installation does not hold the active-installation lease, so nothing was changed: {why}\n"
        ),
        rejudge: true,
        ..Default::default()
    })
}

/// Verbs a machine without the lease still runs, its own bookkeeping or reads; every other one not otherwise
/// read is a change to work, so a new verb is one until it is listed here.
const NOT_WORK: &[&str] = &[
    "lease",
    // journals, caches and derived records
    "journal",
    "fact",
    "rc",
    "lock",
    "section",
    "publish-section",
    "publish-readiness",
    "mark-rejudge",
    "republish-state",
    "republish-dependents",
    "git-fact",
    "gate-wait",
    "gh-closeout",
    "backfill-history-audits",
    // alerts, the operator's halt and preferences, session ends
    "condition",
    "incidents",
    "incoming-hold",
    "bias",
    "create-duty",
    "change-duty",
    "close-duty",
    "mark-duty",
    "unclaim",
    "disposition",
    "phase",
    // reads
    "watch",
    "history",
    "event-seq",
    "audits",
    "dwell",
    "store-usage",
    "plane-bead",
    "plane-ejected",
    "plane-gate-red",
    "claimable",
    "topics",
    "rostered",
    "show-ask",
    "list-asks",
    "list-ask-duties-owed",
    "list-ask-notes-owed",
    "show-duty",
    "list-duties",
    "duty-deadlines",
    "show-batch",
    "batches-of",
    "batch-progress",
    "show-attempt",
    "list-attempts",
    "await-attempt",
    "owed-attempt",
    "stats",
    "writer-grants",
    "ship-status",
    "store-await",
    "filing-await",
    "mend-watch",
    "task-reads",
    "ops-view",
    "ops-refusals",
    "ops-transitions",
    "ops-bead",
    "ops-graph",
    "planning-watermark",
    "plane-watermarks",
    "skew-check",
    "state",
    "holds",
    "held",
    "list-held",
    "list-state",
];

/// Whether `argv` changes work, in the control store or the planning store.
pub(crate) fn is_change(argv: &[String]) -> bool {
    let at = |i: usize| argv.get(i).map(String::as_str).unwrap_or_default();
    let has = |f: &str| argv.iter().any(|a| a == f);
    let verb = at(0);
    if verb.starts_with("admin-") || NOT_WORK.contains(&verb) || crate::serve::only_reads(argv) {
        return false;
    }
    match verb {
        // The hold a session ended by `world stop` resumes from.
        "hold" => {
            !(at(2) == "wait" && argv.iter().any(|a| spira_store::lc_state::is_checkpoint(a)))
        }
        "work" => match at(2) {
            "show" | "logs" | "cite-check" => false,
            "sheet" => !matches!(at(3), "read" | "list" | "search" | "open-items"),
            _ => true,
        },
        "mending" => !matches!(at(1), "list" | "tips" | "moves"),
        "reconcile-asks" | "reconcile-epics" => has("--apply"),
        "reconcile-content" | "backfill-repo" | "backfill-claim-inputs" | "drop-orphans" => {
            !has("--dry-run")
        }
        _ => true,
    }
}

/// A request in as few words as say which change it is: no bodies.
pub(super) fn described(argv: &[String]) -> String {
    let short = |a: &String| a.chars().take(80).collect::<String>();
    let mut said: Vec<String> = argv.iter().take(3).map(short).collect();
    if let Some(kind) = argv
        .iter()
        .position(|a| a == "--kind")
        .and_then(|i| argv.get(i + 1))
    {
        said.push(format!("--kind {}", short(kind)));
    }
    spira_config::redact::redact_line(&said.join(" ").replace('\n', " "))
}

const USAGE: &str =
    "usage: spira-lc lease show | acquire [--force --why <why>] | release | check | status";

/// `lease show|acquire|release|check`; `lease status`, from memory, as the scheduler asks; and
/// `lease outside <what>` as the outside door does.
pub(crate) fn verb(args: &[String]) -> (i32, String) {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let no = |why: &str| (REFUSED, format!("refused: {why}"));
    let Some(served) = SERVED.get() else {
        return match words.as_slice() {
            ["show"] => (0, serde_json::json!({ "lease": "off" }).to_string()),
            ["status"] | ["outside", _] => no(UNSET),
            _ => (
                CANNOT_TELL,
                "cannot tell: lc-serve holds no lease: lease_url is empty, or this is not lc-serve"
                    .into(),
            ),
        };
    };
    let gate = match &served.gate {
        Ok(g) => g,
        Err(e) => {
            if let ["outside", what] = words.as_slice() {
                refused(&format!("outside change: {what}"), e);
            }
            return match words.as_slice() {
                ["status"] | ["outside", _] => no(&format!("the lease is not set up: {e}")),
                _ => (
                    CANNOT_TELL,
                    format!("cannot tell: the lease is not set up: {e}"),
                ),
            };
        }
    };
    let lease = &gate.lease;
    let answered = |r: Result<String, String>| match r {
        Ok(out) => (0, out),
        Err(e) => (REFUSED, format!("refused: {e}")),
    };
    let log = |text: &str| say(&served.log, served.host.now(), text);
    match words.as_slice() {
        ["show"] => answered(lease.show()),
        ["check"] => answered(lease.check().map(|s| format!("held: {s} seconds left"))),
        ["release"] => {
            let done = lease.release();
            if done.is_ok() {
                log("released the lease");
            }
            answered(done)
        }
        ["acquire"] => {
            let done = lease.acquire(false);
            if done.is_ok() {
                log("acquired the lease");
            }
            answered(done)
        }
        ["acquire", "--force", "--why", why] if !why.trim().is_empty() => {
            let done = lease.acquire(true);
            if done.is_ok() {
                log(&format!("acquired the lease with --force: {why}"));
            }
            answered(done)
        }
        ["status"] => answered(gate.held().map(|s| format!("held {s}"))),
        ["outside", what] => match gate.held().and_then(|_| lease.admit()) {
            Ok(_) => (0, String::new()),
            Err(why) => {
                refused(&format!("outside change: {what}"), &why);
                no(&why)
            }
        },
        _ => (CANNOT_TELL, USAGE.into()),
    }
}

/// The seconds a refused `lease release` says to wait before asking again.
pub(crate) fn release_wait(answer: &str) -> Option<u64> {
    let rest = answer
        .strip_prefix("refused: ")?
        .strip_prefix(super::WAIT)?;
    rest.split(':').next()?.parse().ok()
}

/// `release` also needs the planning store's backup complete, which only the operator's
/// database credential can say: asked here, in the caller's process, before lc-serve is.
pub(crate) fn planning_backup_complete() -> Result<(), String> {
    if Edge::from_process()?.is_none() {
        return Ok(());
    }
    let script = spira_config::process::spira_home().join("lc-backup.sh");
    let mut command = crate::proc::bounded_for(&script, "120")?;
    command.arg("complete");
    let out = state_store::phases::child("lc-backup.sh", || command.output())
        .map_err(|e| format!("{}: {e}", script.display()))?;
    if out.status.success() {
        return Ok(());
    }
    Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
}
