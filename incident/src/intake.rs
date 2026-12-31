//! The intake: one production event into a bead through its row on the control store, as the
//! `incident file` / `systemd` subcommands run it, here so that a Spira caller files
//! in-process ([`file_payload`]) instead of spawning `incident.sh file`. A raise upserts the
//! reference's row, claims it, files it and records the end on it; [`file_pending`] files the
//! rows a raiser left behind. Nothing here writes a file.

use std::io::Read;
use std::process::ExitCode;

use spira_config::runes::Partition;
use spira_pub::report::Bus;
use spira_store::incident::{Clear, Payload, Recorded, Row, State};

use crate::decide;
use crate::ports::{Bd, Clock, Mailer, Rows};
use crate::run::{self, FileConfig, FileOutcome};

/// The detector a failed systemd unit's incident declares: the unit's own later run.
pub const UNIT_DETECTOR: &str = "unit-run";

/// `std::env::var`, trimmed to "set and non-empty" — no `spira_config` fallback. Used only
/// inside [`resolved_config`]'s own init, which must not call back into [`env`] (that
/// would recurse into `resolved_config()` while it is still being built).
pub fn raw_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// The declared harness home: `SPIRA_HOME`, else `$SPIRA_RELEASE/spira`; neither set is a
/// refusal naming them.
pub fn spira_home_dir() -> Result<std::path::PathBuf, String> {
    spira_config::resolve::locate_home_for_process()
}

/// Wave 4.8 ("retire conf re-import seams in Rust"): this crate used to read every
/// `SPIRA_*` key straight out of its own process environment, with no snapshot and no
/// the config document load at all (wave4-decomposition.md row (b) names incident by file:
/// SPIRA_HOME_REPO, SPIRA_WATCHER_INTERVAL_S). Resolved once, lazily, and cached:
/// `spira_config::resolve_for_process`, using [`spira_home_dir`] for `SPIRA_HOME` and
/// `spira_config::resolve::derive_home_repo` for `SPIRA_REPO`. A resolution failure
/// (unreadable registry, containment refusal) yields an empty
/// [`spira_config::resolve::Resolved`] — [`env`]'s own callers see exactly the behaviour
/// this crate had before this bead, never a panic.
pub fn resolved_config() -> &'static spira_config::resolve::Resolved {
    static RESOLVED: std::sync::OnceLock<spira_config::resolve::Resolved> =
        std::sync::OnceLock::new();
    RESOLVED.get_or_init(|| {
        let env_map: std::collections::BTreeMap<String, String> = std::env::vars().collect();
        let home = match spira_home_dir() {
            Ok(h) => h,
            Err(e) => {
                eprintln!("incident: {e}");
                return spira_config::resolve::Resolved::default();
            }
        };
        let repo = spira_config::resolve::derive_home_repo(&home, &env_map);
        spira_config::resolve::resolve_or_say("incident", &home, &repo, &env_map)
    })
}

/// Registered config keys (`spira/conf.d`) this crate's generic `env()` seam also serves —
/// $SPIRA_TOML only, through `spira_config::process::cfg`, never the raw environment, never
/// a fallback (per Ryan 2026-10-05: one source of config). Every other name `env()` is
/// called with is NOT in `spira/conf.d` (an ad hoc override with no registry entry, same as
/// it has always been for the bash function) and keeps the old env/registry/default chain.
pub const REGISTERED: &[&str] = &[
    "SPIRA_RUN",
    "SPIRA_INCIDENT_LABEL",
    "SPIRA_DB",
    "SPIRA_WATCHER_INTERVAL_S",
    "SPIRA_INCIDENT_PRIORITY",
    "SPIRA_HOME_REPO",
    "SPIRA_ASK_LABEL",
    "SPIRA_REPO_MAP",
    "SPIRA_PLAN_LABEL",
];

/// The environment, then `spira_config::resolve()`'s in-process answer — never the
/// reverse, so an explicit env override still wins exactly as it did before this bead.
/// EXCEPT for a registered key (see [`REGISTERED`]), which this never reads from the
/// environment at all.
pub fn env(name: &str) -> Option<String> {
    if REGISTERED.contains(&name) {
        return spira_config::process::cfg(name).ok();
    }
    raw_env(name).or_else(|| {
        let v = resolved_config().get(name);
        (!v.is_empty()).then(|| v.to_string())
    })
}

pub fn env_or(name: &str, default: &str) -> String {
    env(name).unwrap_or_else(|| default.to_string())
}

/// An incident files below a user-reported bug (priority 3 against the user's 1) unless configured.
pub fn priority_of(configured: Option<String>) -> String {
    configured.unwrap_or_else(|| "3".to_string())
}

/// The kernel's host name, as `hostname` printed it; `?` when there is none.
pub fn hostname() -> String {
    spira_provider_sdk::host::name().unwrap_or_else(|| "?".to_string())
}

pub fn unit_from_cgroup() -> String {
    let raw =
        std::fs::read_to_string(format!("{}/cgroup", system_paths::PROC_SELF)).unwrap_or_default();
    let first_line = raw.lines().next().unwrap_or("");
    let last = first_line.rsplit('/').next().unwrap_or("");
    if last.ends_with(".service") || last.ends_with(".timer") || last.ends_with(".scope") {
        last.to_string()
    } else {
        "?".to_string()
    }
}

/// Every value read from the environment, resolved once per run — mirrors incident.sh's
/// top-of-script variable block.
pub struct Env {
    pub db: Option<String>,
    pub fenrir_at: u32,
    pub fenrir_exempt: bool,
    pub dedup_lookback_days: i64,
    pub watcher_interval_s: i64,
    pub cause: String,
    pub labels: String,
    pub root_cause_label: String,
    pub plan_labels: Option<String>,
    pub repo: Option<String>,
    pub kind: String,
    pub priority: String,
    pub actor: Option<String>,
    pub delivers_pref: Option<String>,
    pub sop_ledger: String,
    pub spira_run: String,
    pub home_repo: String,
    pub known_repos: Vec<String>,
    pub ask_label: String,
    pub incident_label: String,
    pub skuld_label: String,
    pub roster: fn() -> Result<Vec<Partition>, String>,
    /// The broker alarms are retained on.
    pub bus: Bus,
    pub express: bool,
    pub reference: Option<String>,
    pub unit: String,
    pub path: String,
    pub lock_path: std::path::PathBuf,
    pub lock_wait_s: u64,
    pub retired_keys: Vec<String>,
    /// The repository map's file: where a repository's admitted lanes are read.
    pub repo_map: Option<std::path::PathBuf>,
    /// What the filer says of its condition's end; a Rust filer must declare it.
    pub clear: Option<spira_store::incident::Clear>,
}

/// The claim partitions of the personas this host runs.
fn rostered() -> Result<Vec<Partition>, String> {
    let home = spira_home_dir()?;
    let roster = spira_config::process::cfg("SPIRA_RUNES").ok();
    spira_config::runes::partitions(&home, roster.as_deref(), "", "")
}

/// The label the operator's asks carry. Declared config only: an ask under a guessed label is
/// one nothing reads.
fn ask_label() -> Result<String, String> {
    spira_config::process::cfg("SPIRA_ASK_LABEL").map_err(|e| format!("SPIRA_ASK_LABEL: {e}"))
}

impl Env {
    pub fn load() -> Result<Env, String> {
        ask_label().map(Env::with_ask_label)
    }

    fn with_ask_label(ask_label: String) -> Env {
        let spira_run = env_or("SPIRA_RUN", system_paths::TMP);
        let incident_label = env_or("SPIRA_INCIDENT_LABEL", "incident");
        Env {
            db: env("SPIRA_DB"),
            fenrir_at: env("SPIRA_FENRIR_AT")
                .and_then(|v| v.parse().ok())
                .unwrap_or(5),
            fenrir_exempt: env("SPIRA_FENRIR_EXEMPT").as_deref() == Some("1"),
            dedup_lookback_days: env("SPIRA_INCIDENT_DEDUP_LOOKBACK")
                .and_then(|v| v.parse().ok())
                .unwrap_or(7),
            watcher_interval_s: env("SPIRA_WATCHER_INTERVAL_S")
                .and_then(|v| v.parse().ok())
                .unwrap_or(1800),
            cause: decide::sanitize_cause(&env_or("SPIRA_INCIDENT_CAUSE", "unrecorded")),
            labels: decide::incident_labels(
                env(spira_config::INCIDENT_LABELS_ENV).as_deref(),
                env("SPIRA_SCOPE_LABEL").as_deref(),
                &incident_label,
            ),
            root_cause_label: env_or("SPIRA_ROOT_CAUSE_LABEL", "root-cause"),
            plan_labels: env("SPIRA_PLAN_LABEL")
                .map(|p| decide::incident_labels(None, env("SPIRA_SCOPE_LABEL").as_deref(), &p)),
            repo: env("SPIRA_INCIDENT_REPO"),
            kind: env_or("SPIRA_INCIDENT_TYPE", "bug"),
            priority: priority_of(env("SPIRA_INCIDENT_PRIORITY")),
            actor: env("SPIRA_INCIDENT_ACTOR").or_else(|| env("BEADS_ACTOR")),
            delivers_pref: env("SPIRA_INCIDENT_DELIVERS"),
            sop_ledger: env_or(
                "SPIRA_SOP_LEDGER",
                &format!("{spira_run}/sop/applied.jsonl"),
            ),
            home_repo: env_or("SPIRA_HOME_REPO", "spira"),
            known_repos: repo_names(),
            ask_label,
            incident_label: incident_label.clone(),
            skuld_label: env_or("SPIRA_SKULD_LABEL", ""),
            roster: rostered,
            bus: Bus::Configured,
            express: env("SPIRA_INCIDENT_EXPRESS").as_deref() == Some("1"),
            reference: env("SPIRA_INCIDENT_REF"),
            unit: env_or("SPIRA_INCIDENT_UNIT", &unit_from_cgroup()),
            path: env_or("SPIRA_INCIDENT_PATH", "?"),
            lock_path: std::path::PathBuf::from(env_or(
                "SPIRA_INCIDENT_LOCK",
                &format!("{spira_run}/incident.lock"),
            )),
            lock_wait_s: env("SPIRA_INCIDENT_LOCK_WAIT")
                .and_then(|v| v.parse().ok())
                .unwrap_or(30),
            retired_keys: spira_home_dir()
                .ok()
                .and_then(|h| spira_config::delta::delta_text(&h).ok().flatten())
                .map(|t| decide::delta_removed_keys(&t))
                .unwrap_or_default(),
            repo_map: env("SPIRA_REPO_MAP").map(std::path::PathBuf::from),
            clear: None,
            spira_run,
        }
    }

    /// The lanes `repo` admits now; `None` when the repository map does not name it.
    pub fn lanes_of(&self, repo: &str) -> Option<String> {
        lanes_in(self.repo_map.as_deref()?, repo)
    }

    pub fn spira_run_path(&self, name: &str) -> std::path::PathBuf {
        std::path::Path::new(&self.spira_run).join(name)
    }

    pub fn provenance(&self) -> String {
        decide::provenance(&self.unit, &hostname(), &self.path)
    }

    pub fn file_config<'a>(&'a self, provenance: &'a str) -> FileConfig<'a> {
        FileConfig {
            db: self.db.as_deref().unwrap_or(""),
            kind: &self.kind,
            priority: &self.priority,
            actor: self.actor.as_deref(),
            cause: &self.cause,
            fenrir_at: self.fenrir_at,
            fenrir_exempt: self.fenrir_exempt,
            watcher_interval_s: self.watcher_interval_s,
            dedup_lookback_days: self.dedup_lookback_days,
            repo_declared: self.repo.as_deref(),
            delivers_pref: self.delivers_pref.as_deref(),
            plan_labels: self.plan_labels.as_deref(),
            sop_ledger: &self.sop_ledger,
            spira_run: &self.spira_run,
            home_repo: &self.home_repo,
            known_repos: &self.known_repos,
            ask_label: &self.ask_label,
            incident_label: &self.incident_label,
            skuld_label: &self.skuld_label,
            roster: &self.roster,
            express: self.express,
            provenance,
            retired_keys: &self.retired_keys,
            clear_label: None,
            owner_label: None,
        }
    }
}

/// `repo_names` (lib.sh): every name in `$SPIRA_REPO_MAP`, a `|`-delimited file whose
/// first column is the name and whose row must carry more than one column. No fallback
/// path: `spira/incident.sh`'s shim sources `lib.sh` before exec'ing this binary, and
/// `conf.sh` guarantees `SPIRA_REPO_MAP` is exported by then — this crate only ever needs
/// to read the variable, never derive the path itself.
pub fn repo_names() -> Vec<String> {
    env("SPIRA_REPO_MAP")
        .map(|p| repo_names_in(std::path::Path::new(&p)))
        .unwrap_or_default()
}

/// [`repo_names`] of the map at `map_path`.
pub fn repo_names_in(map_path: &std::path::Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(map_path) else {
        return Vec::new();
    };
    text.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| {
            let mut cols = l.split('|');
            let name = cols.next()?.trim();
            let has_more = cols.next().is_some();
            if !name.is_empty() && has_more {
                Some(name.to_string())
            } else {
                None
            }
        })
        .collect()
}

/// The lanes `repo` admits in the map at `map_path`, comma-joined in one order, so two
/// readings of an unchanged row compare equal.
pub fn lanes_in(map_path: &std::path::Path, repo: &str) -> Option<String> {
    let text = std::fs::read_to_string(map_path).ok()?;
    let section = bead::repos_by_name(&text).remove(repo)?;
    let mut lanes: Vec<String> = section.lanes.into_iter().map(bead::lane_label).collect();
    lanes.sort();
    lanes.dedup();
    Some(lanes.join(","))
}

pub fn ilog(msg: &str) {
    eprintln!("{} incident: {msg}", now_iso());
}

pub fn now_epoch() -> i64 {
    spira_config::vtime::now_epoch() as i64
}

/// `date -u +%Y-%m-%dT%H:%M:%SZ` — the `ilog` timestamp.
pub fn now_iso() -> String {
    crate::run::iso_now_public(now_epoch())
}

/// How one raised event ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settled {
    Bead(String),
    /// Activation skew: nothing filed.
    Skew,
    /// The row withdrew what was open under its reference.
    Withdrawn,
    /// The owner's label owed under the reference was written.
    Labelled,
}

impl Settled {
    /// The bead; none for a skew.
    pub fn named(self) -> Option<String> {
        match self {
            Settled::Bead(id) => Some(id),
            Settled::Skew | Settled::Withdrawn | Settled::Labelled => None,
        }
    }
}

/// One lock around the alarm note's read-then-write of its state file
/// (`exec 8>>"$lock"; flock -w "$wait" 8`). `None` on a timed-out wait.
pub fn with_incident_lock<R>(
    lock_path: &std::path::Path,
    wait_s: u64,
    f: impl FnOnce() -> R,
) -> Option<R> {
    use std::os::unix::io::AsRawFd;
    extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    const LOCK_EX: i32 = 2;
    const LOCK_NB: i32 = 4;
    if let Some(parent) = lock_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path)
        .ok()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(wait_s);
    loop {
        if unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) } == 0 {
            let r = f();
            // The fd (and its flock) is released when `file` drops at the end of this
            // scope — exactly once, whether `f` returned normally or the lock loop above
            // never ran again, since this is the only path that reaches here.
            return Some(r);
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// How long a filer holds its claim; one that dies is finished by [`file_pending`] after it.
pub const CLAIM_SECS: i64 = 600;
const RETRY_FIRST_SECS: i64 = 60;
const RETRY_MAX_SECS: i64 = 3_600;

/// The delay before the next try of a row that has failed `tries` times to reach the content
/// store: doubling from a minute to an hour.
pub fn retry_delay(tries: u32) -> i64 {
    (RETRY_FIRST_SECS << tries.min(6)).min(RETRY_MAX_SECS)
}

/// The repository `payload` files into, whose lanes decide whether a refusal still stands.
pub fn route_repo(env: &Env, payload: &Payload) -> String {
    let cfg = FileConfig {
        repo_declared: payload.repo.as_deref(),
        ..env.file_config("")
    };
    run::destination(&cfg, &payload.reference, &payload.labels).repo
}

fn payload_of(
    env: &Env,
    reference: &str,
    title: &str,
    body: &[u8],
    unit: &str,
    path: &str,
) -> Payload {
    Payload {
        reference: reference.to_string(),
        title: title.to_string(),
        body: String::from_utf8_lossy(body).into_owned(),
        unit: unit.to_string(),
        path: path.to_string(),
        cause: env.cause.clone(),
        repo: env.repo.clone(),
        kind: env.kind.clone(),
        priority: env.priority.clone(),
        express: env.express,
        actor: env.actor.clone(),
        labels: env.labels.clone(),
        fenrir_exempt: env.fenrir_exempt,
        lookback_days: None,
        clear: env.clear.clone(),
        root_cause: false,
        withdraw: None,
        label_only: false,
    }
}

/// An `incident:` reference files carrying the alarm label too.
fn with_alarm_label(mut payload: Payload) -> Payload {
    let alarm = env_or("SPIRA_ALARM_LABEL", "alarm");
    if payload.reference.starts_with("incident:") && !payload.labels.split(',').any(|l| l == alarm)
    {
        payload.labels = format!("{},{alarm}", payload.labels);
    }
    payload
}

/// Files a claimed row and records how it ended on it. `Err` is why it is still unfiled.
#[allow(clippy::too_many_arguments)]
fn file_claimed(
    env: &Env,
    rows: &dyn Rows,
    bd: &dyn Bd,
    mailer: &dyn Mailer,
    clock: &dyn Clock,
    lanes_now: &dyn Fn(&str) -> Option<String>,
    key: &str,
    row: &Row,
    now: i64,
) -> Result<Settled, String> {
    let p = &row.payload;
    let provenance = decide::provenance(&p.unit, &hostname(), &p.path);
    let cause = decide::sanitize_cause(&p.cause);
    let clear_label = p.clear.as_ref().map(spira_store::incident::Clear::label);
    let cfg = FileConfig {
        kind: &p.kind,
        priority: &p.priority,
        actor: p.actor.as_deref(),
        cause: &cause,
        fenrir_exempt: p.fenrir_exempt,
        repo_declared: p.repo.as_deref(),
        express: p.express,
        dedup_lookback_days: p.lookback_days.unwrap_or(env.dedup_lookback_days),
        clear_label: clear_label.as_deref(),
        owner_label: p.root_cause.then_some(env.root_cause_label.as_str()),
        ..env.file_config(&provenance)
    };
    if let Some(evidence) = &p.withdraw {
        return withdraw_claimed(env, rows, bd, key, row, evidence, now);
    }
    if p.label_only {
        return label_claimed(env, rows, bd, key, row, now);
    }
    let mut body = if p.body.is_empty() {
        format!("The intake gathered NO payload for {}.\nsystemctl produced nothing — suspect the unit name.\n", p.reference)
    } else {
        p.body.clone()
    };
    if row.events > 1 {
        let at = |t: i64| crate::run::iso_now_public(t);
        body = format!(
            "{} events of this reference were raised from {} to {}; this is the newest.\n\n{body}",
            row.events,
            at(row.first_at),
            at(row.last_at)
        );
    }
    let mut log = Vec::new();
    let outcome = run::file_one(
        bd,
        mailer,
        clock,
        &cfg,
        &p.reference,
        &p.title,
        body.as_bytes(),
        &p.labels,
        &mut log,
    );
    for l in &log {
        ilog(l);
    }
    let lanes = || lanes_now(&route_repo(env, p));
    let (recorded, answer) = match outcome {
        FileOutcome::Filed(id) => (
            Recorded::Filed {
                bead: Some(id.clone()),
            },
            Ok(Settled::Bead(id)),
        ),
        FileOutcome::Skew => (Recorded::Filed { bead: None }, Ok(Settled::Skew)),
        FileOutcome::Unowned { id, why } => (
            Recorded::Unowned {
                reason: why,
                retry_at: now + retry_delay(row.tries),
            },
            Ok(Settled::Bead(id)),
        ),
        FileOutcome::LaneRefused(reason) => (
            Recorded::Refused {
                reason: reason.clone(),
                lanes: lanes(),
            },
            Err((State::Refused, reason)),
        ),
        FileOutcome::Refused => {
            let reason = log
                .pop()
                .unwrap_or_else(|| "the filing was refused by its guards".into());
            (
                Recorded::Refused {
                    reason: reason.clone(),
                    lanes: lanes(),
                },
                Err((State::Refused, reason)),
            )
        }
        FileOutcome::Unread(why) => (
            Recorded::Unread {
                reason: why.clone(),
                retry_at: now + retry_delay(row.tries),
            },
            Err((State::Unread, why)),
        ),
    };
    if let Err(e) = rows.record(key, &recorded) {
        ilog(&format!("{}: the filing's end was not recorded on its row ({e}); it is filed again once the claim lapses", p.reference));
    }
    answer.map_err(|(state, why)| {
        format!(
            "{} was not filed; its row is {}: {why}",
            p.reference,
            state.as_str()
        )
    })
}

/// Closes what a claimed row's reference has open. One a session holds keeps the row for a later
/// try, when the session has ended.
fn withdraw_claimed(
    env: &Env,
    rows: &dyn Rows,
    bd: &dyn Bd,
    key: &str,
    row: &Row,
    evidence: &str,
    now: i64,
) -> Result<Settled, String> {
    let reference = &row.payload.reference;
    let db = env.db.as_deref().unwrap_or_default();
    let why = match crate::clear::close_unheld(bd, db, reference, evidence) {
        Ok(done) => {
            for id in &done.closed {
                ilog(&format!("{reference}: withdrawn — closed {id}"));
            }
            (!done.held.is_empty()).then(|| format!("a session holds {}", done.held.join(" ")))
        }
        Err(why) => Some(why),
    };
    let recorded = match &why {
        None => Recorded::Filed { bead: None },
        Some(reason) => Recorded::Unread {
            reason: reason.clone(),
            retry_at: now + retry_delay(row.tries),
        },
    };
    if let Err(e) = rows.record(key, &recorded) {
        ilog(&format!("{reference}: the withdrawal's end was not recorded on its row ({e}); it is taken again once the claim lapses"));
    }
    match why {
        None => Ok(Settled::Withdrawn),
        Some(why) => Err(format!("{reference} was not withdrawn: {why}")),
    }
}

/// Writes the owner's label on what a claimed row's reference has open and lacks it; a refusal
/// keeps the row for the next try.
fn label_claimed(
    env: &Env,
    rows: &dyn Rows,
    bd: &dyn Bd,
    key: &str,
    row: &Row,
    now: i64,
) -> Result<Settled, String> {
    let reference = &row.payload.reference;
    let db = env.db.as_deref().unwrap_or_default();
    let owner = env.root_cause_label.as_str();
    let mut log = Vec::new();
    let mut why = None;
    match bd.list(
        db,
        crate::decide::Scope::Unfinished,
        None,
        None,
        Some(reference),
    ) {
        Ok(open) => {
            for item in open.iter().filter(|i| {
                i.external_ref.as_deref() == Some(reference.as_str())
                    && !i.labels.iter().any(|l| l == owner)
            }) {
                match run::label_owner(bd, db, &item.id, owner, &mut log) {
                    Ok(()) => log.push(format!("{reference}: labelled {} {owner}", item.id)),
                    Err(e) => why = Some(e),
                }
            }
        }
        Err(e) => {
            log.push(format!(
                "warning: {reference}: the owner's label is still owed: {e}"
            ));
            why = Some(e);
        }
    }
    for l in &log {
        ilog(l);
    }
    let recorded = match &why {
        None => Recorded::Filed { bead: None },
        Some(reason) => Recorded::Unowned {
            reason: reason.clone(),
            retry_at: now + retry_delay(row.tries),
        },
    };
    if let Err(e) = rows.record(key, &recorded) {
        ilog(&format!("{reference}: the labelling's end was not recorded on its row ({e}); it is taken again once the claim lapses"));
    }
    match why {
        None => Ok(Settled::Labelled),
        Some(why) => Err(format!("{reference} was not labelled: {why}")),
    }
}

fn claimant() -> String {
    format!("{}:{}", hostname(), std::process::id())
}

/// Raises the payload onto its reference's row, claims the row and settles it. `Err` names the
/// row's state and reason, or the store error when the event could not be raised at all: there
/// is no other place it is kept.
fn raise_and_file(
    env: &Env,
    bd: &dyn Bd,
    mailer: &dyn Mailer,
    clock: &dyn Clock,
    payload: Payload,
) -> Result<Settled, String> {
    let rows = bd.incident_rows();
    let reference = payload.reference.clone();
    let key = rows
        .raise(&payload)
        .map_err(|e| format!("{reference} was not raised: the control store: {e}"))?;
    let row = rows
        .claim(&key, &claimant(), CLAIM_SECS)
        .map_err(|e| format!("{reference} was raised and not filed by this call: {e}"))?;
    file_claimed(
        env,
        &*rows,
        bd,
        mailer,
        clock,
        &|repo| env.lanes_of(repo),
        &key,
        &row,
        clock.now(),
    )
}

/// Whether [`file_pending`] files `row` at `now`: a pending one; a filing one whose claim
/// lapsed; a refused one whose repository admits other lanes than it was refused under; an
/// unread one whose retry time has come.
pub fn eligible(row: &Row, lanes_now: Option<&str>, now: i64) -> bool {
    incident_pure::file::eligible(phase(row), lanes_now, now)
}

/// What `row` waits on.
pub fn phase(row: &Row) -> incident_pure::file::Phase<'_> {
    use incident_pure::file::Phase;
    match row.state {
        State::Pending => Phase::Pending,
        State::Filing => Phase::Filing {
            claim_until: row.claim.as_ref().map(|c| c.until),
        },
        State::Refused => Phase::Refused {
            lanes: row.lanes.as_deref(),
        },
        State::Unread => Phase::Unread {
            retry_at: row.retry_at,
        },
    }
}

pub const BATCH_KEY: &str = "SPIRA_INCIDENT_DRAIN_BATCH";

pub fn parse_batch(raw: &str) -> Result<usize, String> {
    raw.trim()
        .parse::<usize>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| {
            format!("{BATCH_KEY} must be a positive number of references, got {raw:?} — refusing")
        })
}

/// What one pass over the rows did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct FileReport {
    /// Rows whose claimed filing ended well.
    pub filed: usize,
    /// Rows tried and still unfiled, each with why.
    pub failed: Vec<(String, String)>,
    /// Rows this pass claimed.
    pub claimed: usize,
    /// Eligible rows past the pass's batch, left for the next one.
    pub held_back: usize,
    /// Why the rows could not be listed.
    pub unreadable: Option<String>,
}

impl FileReport {
    pub fn line(&self) -> String {
        format!(
            "filed {}, still unfiled {}, held back {}",
            self.filed,
            self.failed.len(),
            self.held_back
        )
    }
}

/// One pass: files up to `batch` [`eligible`] rows, oldest first.
#[allow(clippy::too_many_arguments)]
pub fn file_pending(
    env: &Env,
    rows: &dyn Rows,
    bd: &dyn Bd,
    mailer: &dyn Mailer,
    clock: &dyn Clock,
    lanes_now: &dyn Fn(&str) -> Option<String>,
    now: i64,
    batch: usize,
) -> FileReport {
    let mut report = FileReport::default();
    let listed = match rows.list() {
        Ok(l) => l,
        Err(e) => {
            ilog(&format!("the incident rows cannot be read: {e}"));
            report.unreadable = Some(e);
            return report;
        }
    };
    let due = listed
        .into_iter()
        .filter(|(_, r)| eligible(r, lanes_now(&route_repo(env, &r.payload)).as_deref(), now));
    for (i, (key, listed)) in due.enumerate() {
        if i >= batch {
            report.held_back += 1;
            continue;
        }
        let reference = listed.payload.reference;
        let claimed = match listed.state {
            State::Refused | State::Unread => rows.retry(Some(&key)).map(drop),
            State::Pending | State::Filing => Ok(()),
        }
        .and_then(|()| rows.claim(&key, &claimant(), CLAIM_SECS));
        let row = match claimed {
            Ok(row) => row,
            Err(why) => {
                report.failed.push((reference, why));
                continue;
            }
        };
        report.claimed += 1;
        match file_claimed(env, rows, bd, mailer, clock, lanes_now, &key, &row, now) {
            Ok(_) => report.filed += 1,
            Err(why) => report.failed.push((reference, why)),
        }
    }
    if report.held_back > 0 {
        ilog(&format!(
            "held back {} incident(s) for the next pass",
            report.held_back
        ));
    }
    report
}

pub fn require_db(env: &Env) -> ExitCode {
    eprintln!("incident: refusing to file — SPIRA_DB is not set — refusing to file rather than let bd resolve one on its own");
    let _ = env;
    ExitCode::FAILURE
}

pub fn systemd_payload(unit: &str, host: &str, when: &str, systemctl: &str) -> String {
    format!("unit: {unit}\nhost: {host}\nwhen: {when}\n\n## systemctl\n{systemctl}\nlog: systemctl --user status {unit}\n")
}

pub fn cmd_systemd(
    env: &Env,
    bd: &dyn Bd,
    mailer: &dyn Mailer,
    clock: &dyn Clock,
    unit: &str,
) -> ExitCode {
    let reference = format!("incident:{unit}");
    let when = now_iso();
    // FORK-EDGE: needs Units facts carrying Result, ExecMainStatus/Code, NRestarts, SubState,
    // InvocationID and ExecMainStartTimestamp — the payload quotes systemctl's own properties.
    let systemctl = spira_config::bounded::bounded("systemctl")
        .args([
            "--user",
            "show",
            unit,
            "-p",
            "Result",
            "-p",
            "ExecMainStatus",
            "-p",
            "ExecMainCode",
            "-p",
            "NRestarts",
            "-p",
            "ActiveState",
            "-p",
            "SubState",
            "-p",
            "InvocationID",
            "-p",
            "ExecMainStartTimestamp",
        ])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_else(|| "(no answer from systemctl)\n".to_string());
    let payload = systemd_payload(unit, &hostname(), &when, &systemctl);

    let mut raised = with_alarm_label(payload_of(
        env,
        &reference,
        &format!("incident: {unit} failed"),
        payload.as_bytes(),
        unit,
        unit,
    ));
    raised.clear = Some(Clear::By(UNIT_DETECTOR.into()));
    match raise_and_file(env, bd, mailer, clock, raised) {
        Ok(_) => ExitCode::SUCCESS,
        Err(why) => {
            ilog(&why);
            ExitCode::FAILURE
        }
    }
}

pub fn cmd_file(
    env: &Env,
    bd: &dyn Bd,
    mailer: &dyn Mailer,
    clock: &dyn Clock,
    title: &str,
    src: &str,
) -> ExitCode {
    let mut body = Vec::new();
    if src == "-" {
        let _ = std::io::stdin().read_to_end(&mut body);
    } else {
        match std::fs::read(src) {
            Ok(b) => body = b,
            Err(e) => {
                eprintln!("incident: cannot read {src}: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    match file_body_id(env, bd, mailer, clock, title, body) {
        Ok(settled) => {
            println!("{}", filed_answer(&settled));
            ExitCode::SUCCESS
        }
        Err(()) => ExitCode::FAILURE,
    }
}

/// What `incident file` says on stdout once the event is settled: the bead it filed or bumped,
/// null when nothing was filed (activation skew).
/// Callers deserialise it.
pub fn filed_answer(settled: &Settled) -> String {
    match settled {
        Settled::Bead(id) => serde_json::json!({ "id": id }),
        Settled::Skew | Settled::Withdrawn | Settled::Labelled => serde_json::json!({ "id": null }),
    }
    .to_string()
}

/// `incident file <title>` with its payload in hand: raised, then filed. `false` when it was
/// not filed.
pub fn file_body(
    env: &Env,
    bd: &dyn Bd,
    mailer: &dyn Mailer,
    clock: &dyn Clock,
    title: &str,
    body: Vec<u8>,
) -> bool {
    file_body_id(env, bd, mailer, clock, title, body).is_ok()
}

/// `file_body`, saying where the event settled: `Err` is an event not filed, whose why is on stderr.
#[allow(clippy::result_unit_err)]
pub fn file_body_id(
    env: &Env,
    bd: &dyn Bd,
    mailer: &dyn Mailer,
    clock: &dyn Clock,
    title: &str,
    body: Vec<u8>,
) -> Result<Settled, ()> {
    file_event(env, bd, mailer, clock, title, &body).map_err(|why| ilog(&why))
}

/// [`file_body_id`] with why it was not filed: the row's state and reason, or the store error.
/// The dedup reference is `env.reference`, else the title's slug.
pub fn file_event(
    env: &Env,
    bd: &dyn Bd,
    mailer: &dyn Mailer,
    clock: &dyn Clock,
    title: &str,
    body: &[u8],
) -> Result<Settled, String> {
    let reference = env
        .repo_override_ref()
        .unwrap_or_else(|| title_reference(title));
    let mut payload = with_alarm_label(payload_of(
        env, &reference, title, body, &env.unit, &env.path,
    ));
    payload.clear.get_or_insert(Clear::NoClear);
    raise_and_file(env, bd, mailer, clock, payload)
}

/// The dedup reference of an event filed with no reference of its own: the title's slug.
pub fn title_reference(title: &str) -> String {
    let slug: String = title
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .take(60)
        .collect();
    format!("incident:{slug}")
}

/// What `tune` declares of the filer's condition end on a freshly loaded environment. Nothing is
/// filed from it, so it asks for no label.
pub fn declaration_of(tune: impl FnOnce(&mut Env)) -> Option<Clear> {
    let mut env = Env::with_ask_label(String::new());
    tune(&mut env);
    env.clear
}

/// `incident file <title> -` in-process, with the host's ports: what a Spira caller runs where
/// it used to spawn `incident.sh file`. `Err` names why nothing was filed.
pub fn file_payload(title: &str, body: &[u8]) -> Result<(), String> {
    file_payload_with(title, body, |_| {})
}

/// `file_payload` with the per-call fields (`priority`, `express`, `reference`, ...) set on the
/// loaded environment by `tune`, so a caller never writes them into the process environment.
pub fn file_payload_with(
    title: &str,
    body: &[u8],
    tune: impl FnOnce(&mut Env),
) -> Result<(), String> {
    file_payload_with_id(title, body, tune).map(|_| ())
}

/// `file_payload_with`, saying where the event settled.
pub fn file_payload_with_id(
    title: &str,
    body: &[u8],
    tune: impl FnOnce(&mut Env),
) -> Result<Settled, String> {
    let mut env = Env::load().map_err(|why| format!("incident file {title:?}: {why}"))?;
    tune(&mut env);
    if env.clear.is_none() {
        return Err(format!("incident file {title:?}: the filer declared neither a detector that clears it nor no clear"));
    }
    if env.db.is_none() {
        let _ = require_db(&env);
        return Err("SPIRA_DB is not set".into());
    }
    let bd = crate::real::RealBd::from_env()?;
    file_event(
        &env,
        &bd,
        &crate::real::RealMailer,
        &crate::real::RealClock,
        title,
        body,
    )
    .map_err(|why| format!("incident file {title:?}: {why}"))
}

impl Env {
    pub fn repo_override_ref(&self) -> Option<String> {
        self.reference.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        cmd_systemd, eligible, file_body, file_body_id, file_event, file_payload_with_id,
        file_pending, filed_answer, parse_batch, priority_of, retry_delay, with_incident_lock, Env,
        FileReport, Settled,
    };
    use crate::fake::{FakeBd, FakeMailer, FixedClock};
    use crate::ports::Rows as _;
    use spira_store::incident::{Claim, Clear, Payload, Row, State, BODY_CAP};
    use std::sync::{mpsc, Arc, Mutex};

    const BATCH: usize = 20;
    const NOW: i64 = 1_792_800_000;
    const WALLED: &str = "bead: repo:walled does not admit lane incident — refused by its admitted lanes (plan)\nbead: override";

    // covers: UC-ops-detection-remediation-36
    #[test_id(tjlkart)]
    #[test]
    fn an_incident_defaults_behind_a_reported_bug_and_a_configured_priority_wins() {
        let home = testkit::manifest_dir().join("../spira");
        let reg = spira_config::registry::Registry::load(&home).unwrap();
        let default_of = |k: &str| -> String {
            reg.get(k)
                .and_then(|k| k.default_expr())
                .unwrap()
                .to_string()
        };
        let incident: u32 = default_of("SPIRA_INCIDENT_PRIORITY").parse().unwrap();
        let reported: u32 = default_of("SPIRA_GH_INTAKE_PRIORITY").parse().unwrap();
        assert!(
            incident > reported,
            "incident priority {incident} must sit behind a reported bug's {reported}"
        );
        assert_eq!(priority_of(None), incident.to_string());
        assert_eq!(priority_of(Some("1".into())), "1");
    }

    /// The run directory every path of `env` is under, and what it holds.
    fn written(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn env_in(dir: &std::path::Path) -> Env {
        Env {
            db: Some("db".into()),
            fenrir_at: 5,
            fenrir_exempt: false,
            dedup_lookback_days: 7,
            watcher_interval_s: 1800,
            cause: "unrecorded".into(),
            labels: "spira,mender".into(),
            root_cause_label: "rc-probe".into(),
            plan_labels: None,
            repo: Some("spira".into()),
            kind: "bug".into(),
            priority: "3".into(),
            actor: None,
            delivers_pref: None,
            sop_ledger: format!("{}/sop/applied.jsonl", dir.display()),
            spira_run: dir.to_str().unwrap().into(),
            home_repo: "spira".into(),
            known_repos: vec!["spira".into()],
            ask_label: "needs-operator".into(), // literal-ok: test fixture
            incident_label: "incident".into(),
            skuld_label: "draft".into(),
            roster: crate::fake::takes_all,
            bus: spira_pub::report::Bus::Off,
            express: false,
            reference: None,
            unit: "u.service".into(),
            path: "?".into(),
            lock_path: dir.join("incident.lock"),
            lock_wait_s: 0,
            retired_keys: vec![],
            repo_map: None,
            clear: None,
        }
    }

    fn bd_refusing(error: &str) -> FakeBd {
        FakeBd {
            create_error: Some(error.into()),
            ..FakeBd::new()
        }
    }

    fn payload(reference: &str) -> Payload {
        Payload {
            reference: reference.into(),
            title: "t".into(),
            body: "payload".into(),
            unit: "u".into(),
            path: "p".into(),
            cause: "c".into(),
            repo: Some("spira".into()),
            kind: "bug".into(),
            priority: "3".into(),
            labels: "spira,mender".into(),
            ..Payload::default()
        }
    }

    fn raised(bd: &FakeBd, reference: &str) -> String {
        (&bd.incidents).raise(&payload(reference)).unwrap()
    }

    fn pass(env: &Env, bd: &FakeBd, lanes: &str, now: i64, batch: usize) -> FileReport {
        let lanes = lanes.to_string();
        bd.incidents.now.set(now);
        file_pending(
            env,
            &&bd.incidents,
            bd,
            &FakeMailer::default(),
            &FixedClock(now),
            &move |_| Some(lanes.clone()),
            now,
            batch,
        )
    }

    fn filed_with(clear: Option<Clear>, repo: Option<&str>) -> Vec<String> {
        let dir = testkit::TempDir::new("incident-clear-label");
        let mut env = env_in(&dir);
        env.clear = clear;
        env.repo = repo.map(str::to_string);
        let bd = FakeBd::new();
        let settled = file_event(
            &env,
            &bd,
            &FakeMailer::default(),
            &FixedClock(NOW),
            "t",
            b"p",
        )
        .unwrap();
        assert!(matches!(settled, Settled::Bead(_)), "{settled:?}");
        let labels = bd.create_labels.borrow().values().next().cloned().unwrap();
        labels.split(',').map(str::to_string).collect()
    }

    #[test_id(tq7hw2m)]
    #[test]
    fn a_refused_owner_label_is_said_and_tried_again_without_counting_a_recurrence() {
        use crate::ports::Bd as _;
        use crate::run::{self, FileConfig};
        const WHY: &str = "refused: the store said no";
        let dir = testkit::TempDir::new("incident-owner-refused");
        let env = env_in(&dir);
        let bd = FakeBd::new();
        let reference = "reconciler:disk";
        let owed = Payload {
            root_cause: true,
            ..payload(reference)
        };
        (&bd.incidents).raise(&payload(reference)).unwrap();
        pass(&env, &bd, "incident", NOW, 1);
        let id = bd.rows.borrow()[0].id.clone();
        let owned = || bd.label_list("db", &id).contains(&"rc-probe".to_string());

        *bd.owner_refusal.borrow_mut() = Some(WHY.into());
        (&bd.incidents).raise(&owed).unwrap();
        pass(&env, &bd, "incident", NOW + 1, 1);
        let row = bd.incidents.only();
        assert_eq!(
            (row.state, row.reason.as_deref()),
            (State::Unread, Some(WHY))
        );
        let counted = bd.facts.borrow().len();

        let due = row.retry_at.unwrap();
        pass(&env, &bd, "incident", due, 1);
        assert!(!owned());
        let again = bd.incidents.only();
        assert_eq!(again.reason.as_deref(), Some(WHY));

        *bd.owner_refusal.borrow_mut() = None;
        pass(&env, &bd, "incident", again.retry_at.unwrap(), 1);
        assert!(owned());
        assert!(bd.incidents.held.borrow().is_empty());
        assert_eq!((counted, bd.facts.borrow().len()), (1, 1));

        *bd.owner_refusal.borrow_mut() = Some(WHY.into());
        let mut log = Vec::new();
        let known = vec!["spira".to_string()];
        let cfg = FileConfig {
            owner_label: Some("rc-probe"),
            ..crate::fake::cfg(&known)
        };
        run::file_one(
            &bd,
            &FakeMailer::default(),
            &FixedClock(NOW),
            &cfg,
            reference,
            "t",
            b"p",
            "spira,mender",
            &mut log,
        );
        assert!(
            log.contains(&format!("warning: could not label {id} rc-probe: {WHY}")),
            "{log:?}"
        );
    }

    #[test_id(tditf1y)]
    #[test]
    fn a_filing_carries_its_declaration_as_a_label_in_either_lane() {
        for repo in [None, Some("spira")] {
            let by = filed_with(Some(Clear::By("landing-stall".into())), repo);
            assert_eq!(
                Clear::of_labels(&by),
                Some(Clear::By("landing-stall".into())),
                "{by:?}"
            );
            let none = filed_with(Some(Clear::NoClear), repo);
            assert_eq!(Clear::of_labels(&none), Some(Clear::NoClear), "{none:?}");
        }
        assert_eq!(
            Clear::of_labels(&filed_with(None, None)),
            Some(Clear::NoClear),
            "an event filed by `incident file` has no detector"
        );
    }

    /// A config door over `toml`, for the length of the guard.
    fn configured(toml: &std::path::Path) -> testkit::EnvGuard {
        testkit::env(&[("SPIRA_TOML", toml.to_str())])
    }

    #[test_id(tb4fcit)]
    #[test]
    fn a_config_with_no_ask_label_is_refused_by_name_and_nothing_is_filed() {
        let dir = testkit::TempDir::new("incident-ask-label-missing");
        let run = dir.join("run");
        std::fs::create_dir(&run).unwrap();
        let toml = spira_config::process::fixture_toml_without(
            dir.path(),
            &[("SPIRA_RUN", run.to_str().unwrap())],
            "SPIRA_ASK_LABEL",
        );
        let _env = configured(&toml);
        let why = Env::load().err().expect("the intake must not load");
        assert!(why.contains("SPIRA_ASK_LABEL"), "{why}");
        let why =
            file_payload_with_id("t", b"p", |e| e.clear = crate::clear::no_clear()).unwrap_err();
        assert!(why.contains("SPIRA_ASK_LABEL"), "{why}");
        assert_eq!(written(&run), Vec::<String>::new());
    }

    /// A store that records what the ask path asks of it and answers each call with a bead id.
    #[derive(Default)]
    struct AskStore(std::cell::RefCell<Vec<Vec<String>>>);

    impl mail::bead::Bd for AskStore {
        fn run(&self, args: &[String], _: Option<&str>) -> mail::bead::BdOut {
            self.0.borrow_mut().push(args.to_vec());
            mail::bead::BdOut::ok(if args[0] == "create" { "sp-ask1" } else { "[]" })
        }
        fn close(&self, _: &str, _: &str) -> Result<(), spira_store::lc_call::LcError> {
            Ok(())
        }
        fn ensure_ask(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
    }

    #[test_id(t30n35a)]
    #[test]
    fn the_ask_carries_the_configured_ask_label() {
        let dir = testkit::TempDir::new("incident-ask-label-set");
        let path = |name: &str| dir.join(name).to_str().unwrap().to_string();
        let toml = spira_config::process::fixture_toml(
            dir.path(),
            &[
                ("SPIRA_ASK_LABEL", "waiting-on-someone"),
                ("SPIRA_DB", "db"),
                ("SPIRA_MAIL", &path("mail")),
                ("SPIRA_RUN", &path("run")),
            ],
        );
        let _env = configured(&toml);
        let (env, mut mail_env) = spira_config::process::with_fresh(|| {
            (Env::load().unwrap(), mail::env::Env::load().unwrap())
        })
        .unwrap();
        assert_eq!(env.ask_label, "waiting-on-someone");
        mail_env.lint_considered = Some("the subject is the label, not the letter".into());
        let store = AskStore::default();
        crate::real::send_question(&store, &mail_env, "keep paging?", "mute", "detail").unwrap();
        let calls = store.0.borrow();
        let filed = calls
            .iter()
            .find(|a| a[0] == "create")
            .expect("an ask bead");
        let labels = &filed[filed.iter().position(|a| a == "-l").unwrap() + 1];
        let labels: Vec<&str> = labels.split(',').collect();
        assert_eq!(labels[..2], ["waiting-on-someone", "overseer"]);
    }

    #[test_id(tjf7mn7)]
    #[test]
    fn a_rust_filer_that_declared_nothing_is_refused_before_anything_is_raised() {
        let dir = testkit::TempDir::new("incident-declared-nothing");
        let toml = spira_config::process::fixture_toml(dir.path(), &[]);
        let _env = configured(&toml);
        let why = file_payload_with_id("t", b"p", |_| {}).unwrap_err();
        assert!(why.contains("declared neither"), "{why}");
    }

    // covers: UC-ops-detection-remediation-10
    #[test_id(teqnacw)]
    #[test]
    fn ten_raises_of_a_refused_reference_are_one_row_and_one_create_and_write_no_file() {
        let dir = testkit::TempDir::new("incident-ten-raises");
        let env = env_in(&dir);
        let mut bd = bd_refusing(WALLED);
        let untouched = |step: &str| {
            assert_eq!(
                written(&dir),
                Vec::<String>::new(),
                "{step}: no spool, log, lock or tsd under the run dir"
            )
        };
        for i in 0..10 {
            assert!(!file_body(
                &env,
                &bd,
                &FakeMailer::default(),
                &FixedClock(NOW),
                "walled",
                format!("event {i}").into_bytes()
            ));
            untouched("a raise");
        }
        let row = bd.incidents.only();
        assert_eq!(
            (row.events, row.state, row.payload.body.as_str()),
            (10, State::Refused, "event 9")
        );
        assert!(
            row.reason.as_deref().unwrap().contains("repo:walled"),
            "{row:?}"
        );
        assert_eq!(*bd.create_calls.borrow(), 1);
        let why = file_event(
            &env,
            &bd,
            &FakeMailer::default(),
            &FixedClock(NOW),
            "walled",
            b"again",
        )
        .unwrap_err();
        assert!(
            why.contains("state refused") && why.contains("repo:walled"),
            "{why}"
        );

        bd.create_error = None;
        assert_eq!(pass(&env, &bd, "incident,plan", NOW, BATCH).filed, 1);
        untouched("the filing");
        assert_eq!(bd.created.borrow().len(), 1);
        assert!(bd.incidents.held.borrow().is_empty());
        let body = bd.bodies.borrow().values().next().cloned().unwrap();
        assert!(
            body.starts_with("11 events of this reference were raised from ")
                && body.contains("again"),
            "{body}"
        );
        assert_eq!(
            pass(&env, &bd, "incident,plan", NOW, BATCH),
            FileReport::default()
        );
        assert_eq!(*bd.create_calls.borrow(), 2);
        untouched("an idle pass");
    }

    #[test_id(t5jey5e)]
    #[test]
    fn a_refused_row_waits_until_its_repository_admits_other_lanes() {
        let dir = testkit::TempDir::new("incident-refused-waits");
        let mut env = env_in(&dir);
        let map = dir.join("repos.psv");
        let admits = |lanes: &str| {
            std::fs::write(&map, format!("spira|/src|queue.local|main|||{lanes}\n")).unwrap()
        };
        admits("plan");
        env.repo_map = Some(map.clone());
        let mut bd = bd_refusing(WALLED);
        assert!(!file_body(
            &env,
            &bd,
            &FakeMailer::default(),
            &FixedClock(NOW),
            "walled",
            b"p".to_vec()
        ));
        let before = bd.incidents.only();
        assert_eq!(
            before.lanes,
            env.lanes_of("spira"),
            "the refusal records the lanes it was judged against"
        );
        assert_eq!(before.lanes.as_deref(), Some("plan"));
        bd.create_error = None;
        *bd.create_calls.borrow_mut() = 0;
        for _ in 0..2 {
            assert_eq!(
                pass(&env, &bd, "plan", NOW + 100_000, BATCH),
                FileReport::default()
            );
        }
        assert_eq!(
            (*bd.create_calls.borrow(), bd.incidents.only()),
            (0, before)
        );
        assert_eq!(
            pass(&env, &bd, "incident,plan", NOW + 100_000, BATCH).filed,
            1
        );
        assert_eq!(*bd.create_calls.borrow(), 1);
    }

    // covers: UC-ops-detection-remediation-10
    #[test_id(ta62ak4)]
    #[test]
    fn an_unreadable_content_store_is_retried_on_a_doubling_delay_and_files_once() {
        let dir = testkit::TempDir::new("incident-unread");
        let env = env_in(&dir);
        let down = FakeBd {
            lc_down: true,
            ..FakeBd::new()
        };
        down.incidents.now.set(NOW);
        let why = file_event(
            &env,
            &down,
            &FakeMailer::default(),
            &FixedClock(NOW),
            "blind",
            b"p",
        )
        .unwrap_err();
        assert!(
            why.contains("spira-lc: down") && why.contains("Unfinished label-keyed pass"),
            "{why}"
        );
        assert_eq!(down.incidents.only().retry_at, Some(NOW + 60));
        assert_eq!(
            pass(&env, &down, "", NOW + 59, BATCH),
            FileReport::default()
        );
        assert_eq!(pass(&env, &down, "", NOW + 60, BATCH).failed.len(), 1);
        assert_eq!(down.incidents.only().retry_at, Some(NOW + 60 + 120));

        let up = FakeBd::new();
        up.incidents.held.replace(down.incidents.held.take());
        assert_eq!(pass(&env, &up, "", NOW + 180, BATCH).filed, 1);
        assert_eq!(up.created.borrow().len(), 1);
        assert!(up.incidents.held.borrow().is_empty());
    }

    #[test_id(tpm4qhm)]
    #[test]
    fn the_retry_delay_doubles_from_a_minute_to_an_hour() {
        assert_eq!(
            [0, 1, 2, 5, 6, 7, 40].map(retry_delay),
            [60, 120, 240, 1_920, 3_600, 3_600, 3_600]
        );
    }

    // covers: UC-ops-detection-remediation-02
    #[test_id(t7l8eiw)]
    #[test]
    fn a_claim_that_lapsed_is_filed_and_a_live_one_is_left_alone() {
        let dir = testkit::TempDir::new("incident-lapsed-claim");
        let env = env_in(&dir);
        let bd = FakeBd::new();
        bd.incidents.now.set(NOW);
        for (reference, until) in [
            ("incident:dead-raiser", NOW - 1),
            ("incident:live-raiser", NOW + 100),
        ] {
            let key = raised(&bd, reference);
            let mut held = bd.incidents.held.borrow_mut();
            let row = held.get_mut(&key).unwrap();
            row.state = State::Filing;
            row.claim = Some(Claim {
                by: "gone".into(),
                until,
                events: 1,
            });
        }
        assert_eq!(pass(&env, &bd, "", NOW, BATCH).filed, 1);
        let refs: Vec<String> = bd.created.borrow().iter().map(|c| c.1.clone()).collect();
        assert_eq!(refs, ["incident:dead-raiser"]);
        assert_eq!(bd.incidents.only().claim.unwrap().by, "gone");
    }

    #[test_id(t7bz3qj)]
    #[test]
    fn a_row_is_eligible_only_once_its_cause_has_moved() {
        let row = |state| Row {
            state,
            lanes: Some("plan".into()),
            retry_at: Some(50),
            claim: Some(Claim {
                until: 50,
                ..Claim::default()
            }),
            ..Row::default()
        };
        assert!(eligible(&row(State::Pending), None, 0));
        for state in [State::Filing, State::Unread] {
            assert!(
                !eligible(&row(state), None, 49) && eligible(&row(state), None, 50),
                "{state:?}"
            );
        }
        assert!(
            !eligible(&row(State::Refused), Some("plan"), i64::MAX)
                && eligible(&row(State::Refused), Some("incident,plan"), 0)
        );
    }

    // covers: UC-ops-detection-remediation-01
    #[test_id(ty4fuaq)]
    #[test]
    fn a_raise_after_its_row_was_filed_and_deleted_bumps_the_existing_bead() {
        let dir = testkit::TempDir::new("incident-recur-after-filed");
        let env = env_in(&dir);
        let bd = FakeBd::new();
        let first = file_body_id(
            &env,
            &bd,
            &FakeMailer::default(),
            &FixedClock(NOW),
            "again",
            b"one".to_vec(),
        )
        .unwrap();
        assert!(bd.incidents.held.borrow().is_empty());
        let second = file_body_id(
            &env,
            &bd,
            &FakeMailer::default(),
            &FixedClock(NOW),
            "again",
            b"two".to_vec(),
        )
        .unwrap();
        assert_eq!(first, second);
        assert_eq!((bd.created.borrow().len(), bd.facts.borrow().len()), (1, 1));
        let body = bd.bodies.borrow().values().next().cloned().unwrap();
        assert_eq!(
            body, "one",
            "a single event files its own payload with no preface"
        );
    }

    #[test_id(tepfcaw)]
    #[test]
    fn a_raise_the_store_cannot_take_is_refused_naming_the_store_and_files_nothing() {
        let dir = testkit::TempDir::new("incident-store-down");
        let env = env_in(&dir);
        let bd = FakeBd::new();
        bd.incidents.down.set(true);
        let why = file_event(
            &env,
            &bd,
            &FakeMailer::default(),
            &FixedClock(NOW),
            "t",
            b"p",
        )
        .unwrap_err();
        assert!(
            why.contains("the control store: store not running"),
            "{why}"
        );
        assert_eq!(*bd.create_calls.borrow(), 0);
        assert_eq!(written(&dir), Vec::<String>::new());
    }

    #[test_id(t0gzgxo)]
    #[test]
    fn a_failed_systemd_unit_is_raised_under_its_own_reference_with_the_alarm_label() {
        let dir = testkit::TempDir::new("incident-systemd");
        let env = env_in(&dir);
        let bd = bd_refusing(WALLED);
        let _ = cmd_systemd(
            &env,
            &bd,
            &FakeMailer::default(),
            &FixedClock(NOW),
            "spira-incident-test.service",
        );
        let row = bd.incidents.only();
        assert_eq!(
            (row.payload.reference.as_str(), row.payload.unit.as_str()),
            (
                "incident:spira-incident-test.service",
                "spira-incident-test.service"
            )
        );
        assert!(
            row.payload.labels.split(',').any(|l| l == "alarm"),
            "{}",
            row.payload.labels
        );
        assert_eq!(
            row.payload.clear,
            Some(Clear::By(crate::clear::UNIT_DETECTOR.into())),
            "the settle pass reads this unit's own later run"
        );
    }

    #[test_id(t0yrwqi)]
    #[test]
    fn a_pass_files_at_most_a_batch_of_rows_oldest_first_and_says_what_it_held_back() {
        let dir = testkit::TempDir::new("incident-batch");
        let env = env_in(&dir);
        let bd = FakeBd::new();
        for (i, reference) in ["incident:z-first", "incident:a-second", "incident:m-third"]
            .iter()
            .enumerate()
        {
            bd.incidents.now.set(NOW + i as i64);
            raised(&bd, reference);
        }
        let report = pass(&env, &bd, "", NOW + 10, 2);
        assert_eq!((report.filed, report.held_back), (2, 1));
        let refs: Vec<String> = bd.created.borrow().iter().map(|c| c.1.clone()).collect();
        assert_eq!(refs, ["incident:z-first", "incident:a-second"]);
        assert_eq!(report.line(), "filed 2, still unfiled 0, held back 1");
    }

    #[test_id(tm570cg)]
    #[test]
    fn a_long_payload_is_held_capped_and_files_saying_so() {
        let dir = testkit::TempDir::new("incident-capped");
        let env = env_in(&dir);
        let bd = FakeBd::new();
        file_body(
            &env,
            &bd,
            &FakeMailer::default(),
            &FixedClock(NOW),
            "big",
            vec![b'x'; BODY_CAP * 2],
        );
        let body = bd.bodies.borrow().values().next().cloned().unwrap();
        assert!(
            body.len() <= BODY_CAP && body.contains("body capped at"),
            "{}",
            body.len()
        );
    }

    #[test_id(t34c4aj)]
    #[test]
    fn the_filed_answer_is_one_json_object_naming_the_bead_or_null() {
        assert_eq!(
            filed_answer(&Settled::Bead("sp-abc".into())),
            r#"{"id":"sp-abc"}"#
        );
        assert_eq!(filed_answer(&Settled::Skew), r#"{"id":null}"#);
    }

    #[test_id(tjtd9er)]
    #[test]
    fn a_reference_set_on_the_loaded_env_is_the_filings_dedup_reference() {
        let mut env = env_in(std::path::Path::new("run"));
        env.reference = Some("incident:throughput-stall:alpha:7".into());
        assert_eq!(
            env.repo_override_ref().as_deref(),
            Some("incident:throughput-stall:alpha:7")
        );
    }

    #[test_id(tqa3ntb)]
    #[test]
    fn two_filers_of_one_ref_serialise_into_one_creation_and_one_recurrence() {
        let dir = testkit::TempDir::new("incident-lock-serialise");
        let lock = dir.join("incident.lock");
        let beads: Arc<Mutex<Vec<&'static str>>> = Arc::default();
        let (inside_tx, inside_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let (second_tx, second_rx) = mpsc::channel();
        let first = {
            let (lock, beads) = (lock.clone(), beads.clone());
            std::thread::spawn(move || {
                with_incident_lock(&lock, 30, || {
                    let seen_none = beads.lock().unwrap().is_empty();
                    inside_tx.send(()).unwrap();
                    go_rx.recv().unwrap();
                    beads
                        .lock()
                        .unwrap()
                        .push(if seen_none { "create" } else { "recur" });
                })
            })
        };
        inside_rx.recv().unwrap();
        let second = {
            let (lock, beads) = (lock.clone(), beads.clone());
            std::thread::spawn(move || {
                second_tx.send(()).unwrap();
                with_incident_lock(&lock, 30, || {
                    let seen_none = beads.lock().unwrap().is_empty();
                    beads
                        .lock()
                        .unwrap()
                        .push(if seen_none { "create" } else { "recur" });
                })
            })
        };
        second_rx.recv().unwrap();
        go_tx.send(()).unwrap();
        assert!(first.join().unwrap().is_some());
        assert!(second.join().unwrap().is_some());
        assert_eq!(*beads.lock().unwrap(), vec!["create", "recur"]);
    }

    #[test_id(te9p14f)]
    #[test]
    fn a_batch_that_would_file_nothing_is_refused() {
        assert_eq!(parse_batch("20"), Ok(20));
        for bad in ["0", "", "many"] {
            assert!(
                parse_batch(bad)
                    .unwrap_err()
                    .contains("SPIRA_INCIDENT_DRAIN_BATCH"),
                "{bad:?}"
            );
        }
    }
    const LIVE_MAP: &str = "spira | /r/spira | push | origin/main | | true | plan,spike,incident\ndumpstar | /r/dumpstar | push | origin/main | | true | plan\n";

    /// Raise and file one event through a door that judges as the live one does.
    fn file_one_event(tag: &str, reference: &str, repo: Option<&str>) -> FakeBd {
        file_labelled(tag, reference, repo, "spira,incident")
    }

    /// The caller raises with its own `labels` while the content store is down, then a retry
    /// from a process holding the default labels files the row.
    fn file_labelled(tag: &str, reference: &str, repo: Option<&str>, labels: &str) -> FakeBd {
        let dir = testkit::TempDir::new(tag);
        let routed = || {
            let mut env = env_in(&dir);
            env.known_repos = vec!["spira".into(), "dumpstar".into()];
            env.plan_labels = Some("spira,plan".into());
            env
        };
        let mut caller = routed();
        caller.repo = repo.map(str::to_string);
        caller.reference = Some(reference.into());
        caller.labels = labels.into();
        let mut bd = FakeBd {
            admits: Some(LIVE_MAP.into()),
            create_error: Some("down".into()),
            ..FakeBd::new()
        };
        bd.incidents.now.set(NOW);
        assert!(file_event(
            &caller,
            &bd,
            &FakeMailer::default(),
            &FixedClock(NOW),
            "t",
            b"payload"
        )
        .is_err());
        bd.create_error = None;
        let report = pass(&routed(), &bd, "", NOW + retry_delay(0), BATCH);
        assert_eq!((report.filed, report.failed), (1, vec![]));
        assert!(bd.incidents.held.borrow().is_empty());
        bd
    }

    fn only_create(bd: &FakeBd) -> (Vec<String>, String) {
        let labels = bd
            .create_labels
            .borrow()
            .values()
            .next()
            .expect("one create")
            .split(',')
            .map(str::to_string)
            .collect();
        (labels, bd.bodies.borrow().values().next().cloned().unwrap())
    }

    // covers: UC-ops-detection-remediation-05
    #[test_id(tuk0q4t)]
    #[test]
    fn a_refused_product_red_records_and_waits_on_the_product_repos_lanes() {
        let dir = testkit::TempDir::new("route-product-refused");
        let mut env = env_in(&dir);
        let map = dir.join("repos.psv");
        std::fs::write(
            &map,
            "spira|/s|queue.local|main|||incident\ndumpstar|/d|queue.local|main|||spike\n",
        )
        .unwrap();
        env.repo_map = Some(map);
        env.repo = Some("dumpstar".into());
        env.reference = Some("basefail-local:dumpstar:t:FAIL:1".into());
        env.known_repos = vec!["spira".into(), "dumpstar".into()];
        env.plan_labels = Some("spira,plan".into());
        let bd = bd_refusing("bead: repo:dumpstar does not admit lane plan — does not admit lane");
        assert!(!file_body(
            &env,
            &bd,
            &FakeMailer::default(),
            &FixedClock(NOW),
            "red",
            b"p".to_vec()
        ));
        assert_eq!(bd.incidents.only().lanes.as_deref(), Some("spike"));
    }

    #[test_id(ticbah7)]
    #[test]
    fn a_batch_of_lane_refused_references_does_not_starve_a_newer_one() {
        let dir = testkit::TempDir::new("incident-batch-starve");
        let env = env_in(&dir);
        let bd = bd_refusing(WALLED);
        for (i, reference) in [
            "incident:walled-a",
            "incident:walled-b",
            "incident:admitted",
        ]
        .iter()
        .enumerate()
        {
            bd.incidents.now.set(NOW + i as i64);
            raised(&bd, reference);
        }
        let first = pass(&env, &bd, "plan", NOW + 10, 2);
        assert_eq!((first.failed.len(), first.held_back), (2, 1), "{first:?}");
        let admitting = FakeBd::new();
        admitting.incidents.held.replace(bd.incidents.held.take());
        let second = pass(&env, &admitting, "plan", NOW + 20, 2);
        assert_eq!((second.filed, second.held_back), (1, 0), "{second:?}");
        let created: Vec<String> = admitting
            .created
            .borrow()
            .iter()
            .map(|c| c.1.clone())
            .collect();
        assert_eq!(
            created,
            ["incident:admitted"],
            "the refused rows take no slot while their lanes stand"
        );
    }

    // covers: UC-ops-detection-remediation-05
    #[test_id(tk2fk5l)]
    #[test]
    fn a_retried_filing_that_asked_for_the_plan_lane_keeps_it() {
        let bd = file_labelled(
            "route-retry-plan",
            "incident:base-red:dumpstar:unit-tests",
            Some("dumpstar"),
            "spira,plan",
        );
        let (labels, body) = only_create(&bd);
        assert!(
            labels.contains(&"repo:dumpstar".to_string()) && labels.contains(&"plan".to_string()),
            "{labels:?}"
        );
        assert!(!labels.contains(&"incident".to_string()), "{labels:?}");
        assert!(bead::has_build_spec(&body), "{body}");
    }

    // covers: UC-ops-detection-remediation-05
    #[test_id(t26bog2)]
    #[test]
    fn a_product_repos_landing_ref_red_files_against_that_repo_in_the_plan_lane() {
        let bd = file_one_event(
            "route-product-red",
            "basefail-local:dumpstar:unit-tests:FAIL:1a2b3c4d",
            Some("dumpstar"),
        );
        let (labels, body) = only_create(&bd);
        assert!(
            labels.contains(&"repo:dumpstar".to_string()) && labels.contains(&"plan".to_string()),
            "{labels:?}"
        );
        assert!(
            !labels.iter().any(|l| l == "incident" || l == "alarm"),
            "{labels:?}"
        );
        assert!(bead::has_build_spec(&body), "{body}");
        let filed = bd.rows.borrow()[0].labels.clone();
        assert!(
            !filed.iter().any(|l| l.starts_with("delivers:")),
            "builder work delivers a commit: {filed:?}"
        );
    }

    /// Raises one event of `repo` with `labels` through the same door; the home incident lane
    /// files it as a bead, like any other repository's.
    fn filed_event(tag: &str, reference: &str, repo: Option<&str>, labels: &str) {
        let dir = testkit::TempDir::new(tag);
        let mut env = env_in(&dir);
        env.known_repos = vec!["spira".into(), "dumpstar".into()];
        env.plan_labels = Some("spira,plan".into());
        env.repo = repo.map(str::to_string);
        env.reference = Some(reference.into());
        env.labels = labels.into();
        let bd = FakeBd::new();
        file_event(
            &env,
            &bd,
            &FakeMailer::default(),
            &FixedClock(NOW),
            "t",
            b"payload",
        )
        .unwrap();
        assert_eq!(*bd.create_calls.borrow(), 1, "{reference}");
    }

    // covers: UC-ops-detection-remediation-05
    #[test_id(tgfeo5n)]
    #[test]
    fn a_harness_ref_files_a_bead_whatever_repo_it_declares() {
        for (tag, reference, repo) in [
            ("filed-undeclared", "incident:refused-by-landing-pass", None),
            (
                "filed-concerns",
                "land-deploy-fault:dumpstar:abc123",
                Some("dumpstar"),
            ),
            (
                "filed-stall",
                "incident:throughput-stall:dumpstar:1795797689",
                Some("spira"),
            ),
        ] {
            filed_event(tag, reference, repo, "spira,incident");
        }
    }

    // covers: UC-ops-detection-remediation-05
    #[test_id(t8gzmnl)]
    #[test]
    fn a_plan_request_that_is_not_a_product_red_files_a_bead_on_the_home_lane() {
        for (tag, repo) in [
            ("filed-plan-undeclared", None),
            ("filed-plan-home", Some("spira")),
            ("filed-plan-unmapped", Some("nope")),
        ] {
            filed_event(tag, "incident:base-red:gh-budget", repo, "spira,plan");
        }
    }
}
