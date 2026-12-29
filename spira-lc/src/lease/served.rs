//! The lease as lc-serve holds it: the minute's extension, the `lease` verbs, and the log of
//! what it would have refused. It refuses nothing, and no request waits on S3 for it.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock};

use super::s3::S3;
use super::{Backup, Facts, Kernel, Lease, EXTEND_EVERY};
use crate::control::served::Host;
use crate::serve::compose::Pace;
use crate::{CANNOT_TELL, REFUSED};

pub(crate) const LOG: &str = "lease.log";
/// Outside changes waiting for their `HEAD`; past it they are logged as unchecked.
const QUEUE: usize = 256;

#[derive(Clone)]
pub(crate) struct Edge {
    pub url: String,
    pub key_file: String,
}

impl Edge {
    /// `None` while `lease_url` is empty: there is no lease.
    pub(crate) fn from_process() -> Option<Edge> {
        let cfg = spira_config::process::cfg;
        let url = cfg("SPIRA_LEASE_URL").ok().filter(|u| !u.is_empty())?;
        Some(Edge {
            url,
            key_file: cfg("SPIRA_LEASE_KEY_FILE").unwrap_or_default(),
        })
    }
}

struct Served {
    /// The reason it could not be set up stands for every answer.
    lease: Result<Arc<Lease>, String>,
    log: PathBuf,
    host: Host,
    outside: SyncSender<String>,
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

/// Starts the lease's two threads. Nothing here reaches S3 on the caller's thread.
pub(crate) fn install(
    edge: &Edge,
    run: &Path,
    host: &Host,
    pace: Arc<dyn Pace>,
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
    let (outside, asked) = sync_channel::<String>(QUEUE);
    if let Err(e) = &lease {
        eprintln!("spira-lc serve: the lease is not set up: {e}");
    }
    let served = Served {
        lease: lease.clone(),
        log: log.clone(),
        host: host.clone(),
        outside,
    };
    SERVED
        .set(served)
        .map_err(|_| "the lease is already set".to_string())?;
    let Ok(lease) = lease else { return Ok(()) };
    let (holder, holder_log, holder_host) = (lease.clone(), log, host.clone());
    std::thread::spawn(move || {
        let mut held = false;
        loop {
            holder.extend();
            let now = holder.status();
            match &now {
                Ok(_) if !held => say(&holder_log, holder_host.now(), "holding the lease"),
                Err(why) if held => say(
                    &holder_log,
                    holder_host.now(),
                    &format!("stopped holding the lease: {why}"),
                ),
                _ => {}
            }
            held = now.is_ok();
            pace.wait("lease", EXTEND_EVERY);
        }
    });
    std::thread::spawn(move || {
        for what in asked {
            if let Err(why) = lease.check() {
                refused(&format!("outside change: {what}"), &why);
            }
        }
    });
    Ok(())
}

fn refused(what: &str, why: &str) {
    if let Some(s) = SERVED.get() {
        say(&s.log, s.host.now(), &format!("would refuse {what}: {why}"));
    }
}

/// Verbs that are a standby's own bookkeeping, or read only; every other one not otherwise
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
    "holder-dead",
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

/// Logs a request that would have been refused. Memory only, beside a queued log line.
pub(crate) fn note_request(argv: &[String]) {
    let Some(served) = SERVED.get() else { return };
    if !is_change(argv) {
        return;
    }
    let why = match &served.lease {
        Ok(lease) => lease.status().err(),
        Err(e) => Some(format!("the lease is not set up: {e}")),
    };
    if let Some(why) = why {
        refused(&format!("change to work: {}", described(argv)), &why);
    }
}

const USAGE: &str = "usage: spira-lc lease show | acquire [--force --why <why>] | release | check";

/// `lease show|acquire|release|check`, and `lease outside <what>` as the outside door says it.
pub(crate) fn verb(args: &[String]) -> (i32, String) {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let Some(served) = SERVED.get() else {
        return match words.as_slice() {
            ["show"] => (0, serde_json::json!({ "lease": "off" }).to_string()),
            ["outside", _] => (0, String::new()),
            _ => (
                CANNOT_TELL,
                "cannot tell: lc-serve holds no lease: lease_url is empty, or this is not lc-serve"
                    .into(),
            ),
        };
    };
    let lease = match &served.lease {
        Ok(l) => l,
        Err(e) => {
            if let ["outside", what] = words.as_slice() {
                refused(&format!("outside change: {what}"), e);
                return (0, String::new());
            }
            return (
                CANNOT_TELL,
                format!("cannot tell: the lease is not set up: {e}"),
            );
        }
    };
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
        ["outside", what] => {
            let what = what.to_string();
            if let Err(TrySendError::Full(what) | TrySendError::Disconnected(what)) =
                served.outside.try_send(what)
            {
                refused(
                    &format!("outside change: {what}"),
                    "the lease could not be checked",
                );
            }
            (0, String::new())
        }
        _ => (CANNOT_TELL, USAGE.into()),
    }
}

/// `release` also needs the planning store's backup complete, which only the operator's
/// database credential can say: asked here, in the caller's process, before lc-serve is.
pub(crate) fn planning_backup_complete() -> Result<(), String> {
    if Edge::from_process().is_none() {
        return Ok(());
    }
    let script = spira_config::process::spira_home().join("lc-backup.sh");
    let out = state_store::phases::child("lc-backup.sh", || {
        spira_config::bounded::bounded_for(&script, "120")
            .arg("complete")
            .output()
    })
    .map_err(|e| format!("{}: {e}", script.display()))?;
    if out.status.success() {
        return Ok(());
    }
    Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
}
