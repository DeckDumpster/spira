//! The two entry points that touch the world: gathering a classification from the live
//! store (or a saved TSV), `report`, and `check` with its mechanical fixes and escalations.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::Path;

use spira_pub::report::Reporter;
use spira_pub::{topics, Ended};

use crate::classify::{Facts, Partition, Store};
use crate::config::Config;
use crate::model::{AgedRow, Disposition, PartRow, ReportJson, ReportStrand, Row};
use crate::probe;
use crate::state;
use crate::timefmt;

pub fn log(msg: &str) {
    println!("{}", stamped(msg));
}
fn stamped(msg: &str) -> String {
    format!("{} spira: {}", timefmt::utc_stamp(timefmt::now()), msg)
}
pub fn warn(msg: &str) {
    eprintln!("{} spira: {}", timefmt::utc_stamp(timefmt::now()), msg);
}

/// What a run classified, and which partitions it looked at.
pub struct Classified {
    pub rows: Vec<PartRow>,
    pub watching: Vec<String>,
    pub live: Vec<String>,
    /// Whether this run looked for unrostered beads: where it did not, an absent row ends nothing.
    pub unrostered_judged: bool,
    /// This pass's one `scheduler status` reply; `None` when there was none.
    pub scheduler: Option<String>,
    /// When the first capacity pause that starves a partition ends, epoch seconds.
    pub pause_end: Option<i64>,
}

fn world_state(run_dir: &std::path::Path) -> Option<&'static str> {
    [("world.halted", "halted"), ("world.draining", "draining")]
        .into_iter()
        .find(|(stamp, _)| run_dir.join(stamp).exists())
        .map(|(_, state)| state)
}

/// The beads with a gate job queued, claimed by a worker, or filed and awaiting the pass.
/// None when the host has no gate-worker queue: its SUBMITTED beads are gated inline.
fn gate_queued(run_dir: &Path) -> Option<std::collections::HashSet<String>> {
    let root = run_dir.join("gate-worker");
    if !root.is_dir() {
        return None;
    }
    let mut dirs = vec![root.join("inbox"), root.join("done")];
    if let Ok(rd) = fs::read_dir(root.join("claimed")) {
        dirs.extend(rd.flatten().map(|e| e.path()));
    }
    let mut beads = std::collections::HashSet::new();
    for d in dirs {
        let Ok(rd) = fs::read_dir(d) else { continue };
        for e in rd.flatten() {
            let job: Option<serde_json::Value> = fs::read_to_string(e.path())
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok());
            let job = job.as_ref();
            let done = job.and_then(|j| j.get("job"));
            if let Some(b) = done
                .or(job)
                .and_then(|j| j.get("bead"))
                .and_then(|b| b.as_str())
            {
                beads.insert(b.to_string());
            }
        }
    }
    Some(beads)
}

/// The landing pass is deliberately holding this bead's gate back until a time it wrote down.
fn backing_off(run_dir: &Path, bead_id: &str, now: i64) -> bool {
    let Ok(t) = fs::read_to_string(
        run_dir
            .join("gate-backoff")
            .join(format!("spira-{bead_id}")),
    ) else {
        return false;
    };
    t.lines()
        .nth(1)
        .and_then(|n| n.parse::<i64>().ok())
        .is_some_and(|until| until > now)
}

/// Beads of a repo that lands by pull request: nothing gates them, the landing task opens their pull request.
fn pr_mode_beads(
    reg: &spira_config::repos::Registry,
    store: &Store,
) -> std::collections::HashSet<String> {
    store
        .beads
        .iter()
        .filter(|b| {
            b.labels
                .iter()
                .find_map(|l| l.strip_prefix("repo:"))
                .is_some_and(|r| reg.land(r) == "pr")
        })
        .map(|b| b.id.clone())
        .collect()
}

/// SUBMITTED beads nothing will gate: no job queued, no backoff, no hold, and not a pull-request repo's.
fn ungated_submitted(
    run_dir: &Path,
    rows: &[spira_store::lc_state::Row],
    pr_mode: &std::collections::HashSet<String>,
    now: i64,
) -> std::collections::HashSet<String> {
    let Some(queued) = gate_queued(run_dir) else {
        return Default::default();
    };
    rows.iter()
        .filter(|r| r.state == "SUBMITTED" && !queued.contains(&r.bead_id))
        .filter(|r| r.holds.is_empty() || expired_wait_alone(r, now))
        .filter(|r| !pr_mode.contains(&r.bead_id))
        .filter(|r| !backing_off(run_dir, &r.bead_id, now))
        .map(|r| r.bead_id.clone())
        .collect()
}

fn expired_wait_alone(r: &spira_store::lc_state::Row, now: i64) -> bool {
    r.holds.iter().all(|h| h == "wait")
        && r.reason
            .as_deref()
            .is_some_and(|reason| spira_store::lc_state::wait_expired(reason, now))
}

pub const TASK_SILENT_S: u64 = 120;

/// A row when `waiting` work is parked on `task` and it has not observed for `TASK_SILENT_S`.
/// A task the scheduler has no observe for, or a scheduler that gave no reply, is silent too.
fn task_silent(pulse: &Pulse, task: &str, waiting: usize, what: &str) -> Option<PartRow> {
    task_silent_past(pulse, task, TASK_SILENT_S, waiting, what)
}

/// The task that decides whether the scheduler owes lifecycle work; the runtime is asked, not its observe age.
pub const SCHEDULER_TASK: &str = "watch.transitions";

fn scheduler_silent(pulse: &Pulse, bound_s: u64) -> Option<PartRow> {
    let detail = match pulse.status {
        None => format!("{SCHEDULER_TASK} cannot be asked: no scheduler answered"),
        Some(s) => {
            let overdue = spira_config::ticked::overdue_secs(s, SCHEDULER_TASK, pulse.now_ms);
            if overdue.is_none() {
                format!("the scheduler runs no {SCHEDULER_TASK}")
            } else if let Some(why) = spira_config::ticked::refused(s, SCHEDULER_TASK) {
                format!("{SCHEDULER_TASK} refuses its config: {why}")
            } else {
                let late = overdue.unwrap_or(0);
                if late <= bound_s {
                    return None;
                }
                format!("{SCHEDULER_TASK} owes a wake {}m overdue", late / 60)
            }
        }
    };
    let part = SCHEDULER_TASK.replace('.', "-");
    Some(PartRow {
        part: part.clone(),
        row: Row::new(
            &format!("{part}-silent"),
            SCHEDULER_TASK,
            Disposition::Escalate,
            detail,
            format!("check the runtime: scheduler status for {SCHEDULER_TASK}"),
        ),
    })
}

/// One pass's `scheduler status` reply, `None` when there was none, and when it is judged.
struct Pulse<'a> {
    status: Option<&'a str>,
    now_ms: u64,
}

fn task_silent_past(
    pulse: &Pulse,
    task: &str,
    silent_s: u64,
    waiting: usize,
    what: &str,
) -> Option<PartRow> {
    if waiting == 0 {
        return None;
    }
    let quiet = pulse
        .status
        .and_then(|s| spira_config::ticked::quiet_secs(s, task, pulse.now_ms));
    if quiet.is_some_and(|s| s <= silent_s) {
        return None;
    }
    let since = quiet.map_or("never".to_string(), |s| format!("{}m ago", s / 60));
    let part = task.replace('.', "-");
    Some(PartRow {
        part: part.clone(),
        row: Row::new(
            &format!("{part}-silent"),
            task,
            Disposition::Escalate,
            format!("{waiting} {what} and {task} last ticked {since}"),
            format!("check the runtime: its {task} task is not ticking"),
        ),
    })
}

/// A partition's claimable ids from its labels and excluded labels; `Err` is a refused read.
pub type ReadyReader<'a> = dyn Fn(&str, &[String]) -> Result<HashSet<String>, String> + 'a;

/// Classify every partition against the live store. Err means an input could not be read,
/// and the caller must neither report "nothing stranded" nor rewrite the episode state (R7).
pub fn classify_live(cfg: &Config, ready_of: &ReadyReader) -> Result<Classified, String> {
    let specs = probe::roster(cfg, cfg.labels.as_deref())?;
    if specs.is_empty() {
        warn("WARN no persona in the runes declares a partition — no work is being watched for strands");
        return Ok(Classified {
            rows: Vec::new(),
            watching: Vec::new(),
            live: Vec::new(),
            unrostered_judged: false,
            scheduler: spira_config::ticked::status().ok(),
            pause_end: None,
        });
    }
    let read = Read {
        store: Store::new(probe::load_store(
            &spira_store::lc_call::LcClient::configured()?,
        )?),
        live: probe::live_units(cfg)?,
        throttle: probe::throttle(cfg),
        uncalled: probe::scheduler_uncalled(),
        lc_rows: spira_store::lc_state::list_live().map_err(|e| e.to_string()),
        status: spira_config::ticked::status().ok(),
        transitions_bound: spira_config::process::cfg_parse("SPIRA_TRANSITIONS_TASK_BOUND")?,
        personas: cfg
            .labels
            .is_none()
            .then(|| crate::unrostered::personas(cfg)),
    };
    classify(cfg, specs, read, timefmt::now(), ready_of)
}

/// What a live classification reads from the store, the unit manager and the scheduler.
pub struct Read {
    pub store: Store,
    pub live: Vec<String>,
    pub throttle: crate::classify::Throttle,
    pub uncalled: Result<BTreeMap<String, String>, String>,
    /// The live lifecycle rows, or why they could not be read.
    pub lc_rows: Result<Vec<spira_store::lc_state::Row>, String>,
    /// The scheduler's `status` reply; `None` when there was none.
    pub status: Option<String>,
    pub transitions_bound: u64,
    /// The personas' runes, for the unrostered check; `None` for a run narrowed to one partition.
    pub personas: Option<Result<Vec<crate::unrostered::Persona>, String>>,
}

/// Classify every partition of `specs` over what `read` holds, at `now`.
pub fn classify(
    cfg: &Config,
    specs: Vec<probe::PartitionSpec>,
    read: Read,
    now: i64,
    ready_of: &ReadyReader,
) -> Result<Classified, String> {
    let parts: Vec<(String, Vec<String>, Vec<String>)> = specs
        .into_iter()
        .map(|s| {
            let exclude = cfg
                .exclude_labels
                .clone()
                .or_else(|| {
                    (!s.exclude.is_empty() && cfg.labels.is_none()).then(|| s.exclude.clone())
                })
                .unwrap_or_else(|| cfg.exclude_default());
            let mut excl: Vec<String> = exclude
                .split(',')
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(str::to_string)
                .collect();
            excl.extend(cfg.shared_exclude());
            (s.labels, excl, s.runes)
        })
        .collect();
    let Read {
        store,
        live,
        throttle,
        uncalled,
        lc_rows,
        status,
        transitions_bound,
        personas,
    } = read;
    let run_dir = cfg
        .run
        .clone()
        .ok_or("SPIRA_RUN is unknown (not in the environment, no [spira].run)")?;
    let total_live = live.len() as u32;
    let lc_read = lc_rows.is_ok();
    let lc_rows = lc_rows.unwrap_or_else(|e| {
        warn(&format!("WARN the lifecycle rows could not be read ({e}) — no bead is counted as moving by WORKING, parked or poisoned"));
        Vec::new()
    });
    let ids =
        |f: &dyn Fn(&spira_store::lc_state::Row) -> bool| -> std::collections::HashSet<String> {
            lc_rows
                .iter()
                .filter(|r| f(r))
                .map(|r| r.bead_id.clone())
                .collect()
        };
    let working = ids(&|r| r.working());
    let held_ask = ids(&|r| r.held("ask"));
    let held_poison = ids(&|r| r.held("poison"));
    let ungated = ungated_submitted(
        &run_dir,
        &lc_rows,
        &pr_mode_beads(
            &spira_config::repos::Registry::from_env(
                std::env::vars().collect(),
                &cfg.home.clone().unwrap_or_default(),
            ),
            &store,
        ),
        now,
    );
    let stacked_on: std::collections::HashMap<String, Vec<String>> = lc_rows
        .iter()
        .filter(|r| !r.terminal() && !r.stack.is_empty())
        .map(|r| (r.bead_id.clone(), r.stack.clone()))
        .collect();
    let mut rows = Vec::new();
    let mut watching = Vec::new();
    let mut pause_end: Option<i64> = None;
    for (labels, excl, runes) in parts {
        watching.push(labels.clone());
        let need: Vec<&str> = labels
            .split(',')
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .collect();
        let ready = ready_of(&labels, &excl)?;
        pause_end = [
            pause_end,
            probe::partition_capacity_end(cfg, now, &runes, &probe::own_dirs),
        ]
        .into_iter()
        .flatten()
        .min();
        let facts = Facts {
            now,
            live: runes
                .iter()
                .map(|f| {
                    live.iter()
                        .filter(|u| runtime::units::is_dwarf_of(u, f, f))
                        .count() as u32
                })
                .sum(),
            total_live,
            max_dwarves: cfg.max_live_dwarves,
            capacity_paused: probe::partition_capacity(cfg, now, &runes, &probe::own_dirs),
            pool_paused: cfg.max_dwarves == Some(0),
            world: world_state(&run_dir),
            throttle: throttle.clone(),
            scheduler_reason: Some(probe::scheduler_reason(&uncalled, &runes)),
        };
        let p = Partition {
            store: &store,
            labels: need.iter().map(|s| s.to_string()).collect(),
            ready,
            working: working.clone(),
            held_ask: held_ask.clone(),
            held_poison: held_poison.clone(),
            ungated: ungated.clone(),
            stacked_on: stacked_on.clone(),
            vocab: &cfg.vocab,
            facts: &facts,
        };
        rows.extend(p.classify().into_iter().map(|row| PartRow {
            part: labels.clone(),
            row,
        }));
    }
    let certified = lc_rows
        .iter()
        .filter(|r| r.state == "CERTIFIED" && !r.terminal())
        .count();
    let pulse = Pulse {
        status: status.as_deref(),
        now_ms: now.max(0) as u64 * 1000,
    };
    rows.extend(task_silent(
        &pulse,
        "gate.worker",
        ungated.len(),
        "SUBMITTED bead(s) ungated",
    ));
    rows.extend(task_silent(
        &pulse,
        "batcher.local",
        certified,
        "CERTIFIED bead(s) waiting for a round",
    ));
    rows.extend(scheduler_silent(&pulse, transitions_bound));
    let mut unrostered_judged = false;
    if let Some(personas) = personas {
        let claimable: std::collections::HashSet<String> = lc_rows
            .iter()
            .filter(|r| r.claimable() && !r.held("ask") && !r.held("poison"))
            .map(|r| r.bead_id.clone())
            .collect();
        match personas {
            Ok(ps) => {
                unrostered_judged = lc_read;
                rows.extend(
                    crate::unrostered::rows(&claimable, &store, &ps, &cfg.shared_exclude())
                        .into_iter()
                        .map(|row| PartRow { part: crate::unrostered::PART.to_string(), row }),
                )
            }
            Err(e) => warn(&format!("WARN the persona runes could not be read ({e}) — unrostered READY beads are not checked")),
        }
    }
    Ok(Classified {
        rows,
        watching,
        live,
        unrostered_judged,
        scheduler: status,
        pause_end,
    })
}

// ------------------------------------------------------------------------------------------
// report
// ------------------------------------------------------------------------------------------

pub fn render_text(live: &[String], age: i64, rows: &[AgedRow], watching: &[String]) -> String {
    let pass = if age < 0 {
        "never".to_string()
    } else {
        format!("{age}s ago")
    };
    let mut out = format!(
        "scheduler last pass: {pass}\nlive dwarves: {}\n",
        live.len()
    );
    for u in live {
        out.push_str(&format!("  {u}\n"));
    }
    out.push('\n');
    if rows.is_empty() {
        out.push_str(&format!("no stranded work in [{}]\n", watching.join(" ")));
        return out;
    }
    out.push_str(&format!(
        "{:<16} {:<20} {:<16} {:<9} {:>6}  {}\n",
        "PARTITION", "KIND", "ID", "DISPOSITION", "AGE", "DETAIL"
    ));
    for r in rows {
        out.push_str(&format!(
            "{:<16} {:<20} {:<16} {:<9} {:>5}m  {}\n",
            r.part,
            r.row.kind,
            r.row.id,
            r.row.disp.as_str(),
            r.age / 60,
            r.row.detail
        ));
        out.push_str(&format!("{:71}→ {}\n", "", r.row.action));
    }
    out
}

/// One branch's `landing.deferred` record (key=value lines, written by landing-pass).
#[derive(Debug, PartialEq, Eq)]
pub struct Deferred {
    pub branch: String,
    pub repo: String,
    pub count: u32,
    pub since: i64,
}

pub fn parse_deferred(text: &str) -> Option<Deferred> {
    let mut d = Deferred {
        branch: String::new(),
        repo: String::new(),
        count: 0,
        since: 0,
    };
    for l in text.lines() {
        match l.split_once('=')? {
            ("branch", v) => d.branch = v.into(),
            ("repo", v) => d.repo = v.into(),
            ("count", v) => d.count = v.parse().ok()?,
            ("since", v) => d.since = v.parse().ok()?,
            _ => {}
        }
    }
    (d.count > 0 && !d.branch.is_empty()).then_some(d)
}

/// Branches the landing pass is deferring, oldest first. A stranded BRANCH has no bead row.
pub fn deferred_branches(cfg: &Config) -> Vec<Deferred> {
    let Some(dir) = cfg.run.as_ref().map(|r| r.join("landing.deferred")) else {
        return Vec::new();
    };
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut v: Vec<Deferred> = rd
        .flatten()
        .filter_map(|e| parse_deferred(&fs::read_to_string(e.path()).ok()?))
        .collect();
    v.sort_by(|a, b| (a.since, &a.branch).cmp(&(b.since, &b.branch)));
    v
}

pub fn render_deferred(rows: &[Deferred], now: i64) -> String {
    if rows.is_empty() {
        return String::new();
    }
    let mut out = format!(
        "\n{} deferred branch(es) — landing has not reached them:\n",
        rows.len()
    );
    for d in rows {
        out.push_str(&format!(
            "  {:<28} {:<10} {:>3} consecutive passes, {}m since first deferral\n",
            d.branch,
            d.repo,
            d.count,
            (now - d.since).max(0) / 60
        ));
    }
    out
}

pub fn render_json(live: &[String], age: i64, rows: &[AgedRow]) -> String {
    let doc = ReportJson {
        live_dwarves: live.to_vec(),
        last_pass_seconds: age,
        strands: rows
            .iter()
            .map(|r| ReportStrand {
                partition: r.part.clone(),
                kind: r.row.kind.clone(),
                id: r.row.id.clone(),
                disposition: r.row.disp.as_str().into(),
                age_seconds: r.age,
                acted_at: r.acted,
                escalated_at: r.escalated,
                detail: r.row.detail.clone(),
                action: r.row.action.clone(),
            })
            .collect(),
    };
    serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".into()) + "\n"
}

pub fn report(cfg: &Config, c: &Classified, json: bool) {
    let st = cfg
        .state_path()
        .map(|p| state::load(&p))
        .unwrap_or_default();
    let (aged, _) = state::apply(&st, &c.rows, timefmt::now());
    let age = probe::last_pass_age(c.scheduler.as_deref(), timefmt::now().max(0) as u64 * 1000);
    if json {
        print!("{}", render_json(&c.live, age, &aged));
    } else {
        print!("{}", render_text(&c.live, age, &aged, &c.watching));
        print!(
            "{}",
            render_deferred(&deferred_branches(cfg), timefmt::now())
        );
    }
}

// ------------------------------------------------------------------------------------------
// the runners of the strand-check decider's requests
// ------------------------------------------------------------------------------------------

/// One row to escalate, as the strand-check decider asks for it.
pub struct Escalation<'a> {
    pub part: &'a str,
    pub kind: &'a str,
    pub id: &'a str,
    pub title: &'a str,
    pub detail: &'a str,
    pub action: &'a str,
    /// When the episode was first seen.
    pub first: i64,
}

/// What an escalation did: it reached someone, saying this, or it is withheld for now, and why.
#[derive(Debug, PartialEq, Eq)]
pub enum Raised {
    Escalated(String),
    Withheld(String),
}

/// Live dwarves of the partition's personas, read now rather than from the classification's
/// snapshot. None when the roster cannot be read.
fn lane_live_now(cfg: &Config, specs: Result<Vec<probe::PartitionSpec>, String>) -> Option<u32> {
    let specs = specs.ok()?;
    let live = probe::live_units(cfg).ok()?;
    Some(
        specs
            .iter()
            .flat_map(|s| s.runes.iter())
            .map(|f| {
                live.iter()
                    .filter(|u| runtime::units::is_dwarf_of(u, f, f))
                    .count() as u32
            })
            .sum(),
    )
}

/// Only a lane read as live withholds the ask; a failed probe must not suppress it silently.
fn starved_stands(live: Option<u32>) -> bool {
    !matches!(live, Some(n) if n > 0)
}

/// Escalates one row: a `starved` lane live again by now withholds it; a row naming a bead is
/// diagnosed first; otherwise, or when no verdict will come and the fallback allows, the operator
/// is alerted.
pub fn escalate(
    cfg: &Config,
    door: &Result<spira_store::lc_call::LcClient, String>,
    e: &Escalation,
) -> Raised {
    if e.kind == "starved" {
        let live = lane_live_now(cfg, probe::roster(cfg, Some(e.part)));
        if !starved_stands(live) {
            return Raised::Withheld(format!("[{}] starved cleared at raise time", e.part));
        }
        if live.is_none() {
            warn(&format!("check: [{}] lane liveness unreadable at raise time — escalating on the classification", e.part));
        }
    }
    let episode = crate::diagnose::Episode {
        part: e.part,
        kind: e.kind,
        bead: e.id,
        detail: e.detail,
        action: e.action,
        first: e.first,
    };
    let mut no_verdict = None;
    if crate::diagnose::names_a_bead(&cfg.id_prefix, e.id) {
        match crate::diagnose::look(cfg, door, &episode, timefmt::now().max(0) as u64) {
            crate::diagnose::Outcome::Acted => {
                return Raised::Escalated(format!(
                    "[{}] {} ({}) diagnosed and its verdict acted on",
                    e.part, e.id, e.kind
                ))
            }
            crate::diagnose::Outcome::Pending => {
                return Raised::Withheld(format!("{}: its diagnosis is pending", e.id))
            }
            crate::diagnose::Outcome::Missing(reason) if cfg.diagnosis_fallback => {
                no_verdict = Some(reason)
            }
            crate::diagnose::Outcome::Missing(reason) => {
                return Raised::Withheld(format!("[{}] {} ({}) has no diagnosis and the alert is not allowed to stand in: {reason}", e.part, e.id, e.kind));
            }
        }
    }
    let bead = match door {
        _ if e.id.is_empty() || e.id == "-" => None,
        Ok(lc) => probe::show(lc, e.id),
        Err(err) => {
            warn(&format!(
                "WARN the escalation for {} carries no bead context: {err}",
                e.id
            ));
            None
        }
    };
    let ctx = format!(
        "{}\n\nWHY THIS IS ESCALATED\n{}",
        bead_context(bead.as_ref(), e.id, timefmt::now()),
        e.detail
    );
    let missing = no_verdict
        .as_ref()
        .map(|r| format!("\n\nNo diagnosis: {r}"))
        .unwrap_or_default();
    let why = format!(
        "{} — nothing in the plan below it can move until this clears{missing}",
        e.detail
    );
    let body = escalation_body(e.title, e.action, &why, &ctx);
    let condition = condition_key(e.part, e.kind, e.id);
    let sent = probe::run(
        &cfg.mail_bin,
        &operator_send_args(e.title, &condition),
        Some(body.as_bytes()),
        &[OPERATOR_CONSIDERED],
    );
    if !sent.ok {
        let status = sent
            .code
            .map_or_else(|| "no exit code".to_string(), |c| format!("exit {c}"));
        return Raised::Withheld(format!(
            "[{}] escalation mail failed: {} ({status})",
            e.part,
            sent.stderr.trim()
        ));
    }
    if no_verdict.is_some() {
        crate::diagnose::close(cfg, &episode);
    }
    Raised::Escalated(format!("STRANDED {} {} — {}", e.kind, e.id, e.detail))
}

fn publisher(reporter: &Reporter) -> Result<spira_pub::Publisher, spira_pub::PubError> {
    reporter.publisher_ended(Ended::Clears, topics::ALARMS)
}

fn retain(
    reporter: &Reporter,
    topic: &str,
    value: Option<&serde_json::Value>,
) -> Result<(), spira_pub::PubError> {
    publisher(reporter).and_then(|p| spira_pub::report::retain_on(&p, topic, value))
}

fn alarm_topic(episode: &str) -> String {
    format!(
        "alarm/strand/{}",
        spira_pub::segment(&format!("{CONDITION_PREFIX}{episode}"))
    )
}

/// Raises, or says again, the retained alarm of the unrostered episode `key`.
pub fn hold_alarm(reporter: &Reporter, key: &str, line: &str, since: i64) -> Result<(), String> {
    let value = serde_json::json!({ "text": line, "since": since, "at": since });
    retain(reporter, &alarm_topic(key), Some(&value))
        .map_err(|e| format!("the alarm of {key} reached no one: {e}"))
}

/// Clears the retained alarm of the ended episode `key`.
pub fn clear_alarm(reporter: &Reporter, key: &str) -> Result<(), String> {
    retain(reporter, &alarm_topic(key), None)
        .map_err(|e| format!("the alarm of ended {key} not cleared: {e}"))
}

/// Records the standing episodes where `condition` and `report` read them.
pub fn record(cfg: &Config, episodes: &state::State) -> Result<(), String> {
    let path = cfg
        .state_path()
        .ok_or("SPIRA_RUN is unknown — the episodes cannot be recorded")?;
    state::save(&path, episodes).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// The sentinel's incident writer: one line in `$SPIRA_RUN/events.log`. No cooldown, because
/// a check asks once per finding and one here could only drop lines;
/// `bead::event::emit` stays the cooled-down writer. `Err` lets the check ask again.
pub fn spira_event(
    cfg: &Config,
    kind: &str,
    target: &str,
    title: &str,
    detail: &str,
) -> Result<(), String> {
    let Some(run_dir) = cfg.run.as_ref() else {
        return Err("cannot write $SPIRA_RUN/events.log: SPIRA_RUN is empty".into());
    };
    let target = if target.is_empty() { "-" } else { target };
    let mut line = format!(
        "{}\tkind: {kind}\ttarget: {target}\t{title}",
        timefmt::utc_stamp(wall_clock_now())
    );
    if !detail.is_empty() {
        line.push('\t');
        line.push_str(detail);
    }
    line.push('\n');
    let path = run_dir.join("events.log");
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .and_then(|mut fh| fh.write_all(line.as_bytes()))
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// The real wall clock, never `$SPIRA_NOW`: a logged line says when it was really written.
fn wall_clock_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// lib.sh bead_context: the bead itself, not just its id.
pub fn bead_context(bead: Option<&crate::model::Bead>, id: &str, now: i64) -> String {
    if id.is_empty() || id == "-" {
        return "(no single bead — this is about the plan as a whole)".into();
    }
    let Some(b) = bead else {
        return "(could not read the bead — say so rather than pretend)".into();
    };
    let age = b
        .created_at
        .as_deref()
        .and_then(timefmt::parse_rfc3339)
        .map(|t| {
            let h = (now - t) / 3600;
            if h < 48 {
                format!("{h}h")
            } else {
                format!("{}d", h / 24)
            }
        })
        .unwrap_or_else(|| "?".into());
    let mut out = format!(
        "BEAD    {}  [{}, P{}, open {}]\n",
        b.id,
        b.status.as_str(),
        b.priority
            .map(|p| p.to_string())
            .unwrap_or_else(|| "?".into()),
        age
    );
    out.push_str(&format!(
        "TITLE   {}\n",
        b.title
            .as_deref()
            .filter(|t| !t.is_empty())
            .unwrap_or("(none)")
    ));
    let labs = if b.labels.is_empty() {
        "(none)".to_string()
    } else {
        b.labels.join(", ")
    };
    out.push_str(&format!("LABELS  {labs}\n\nWHAT THIS BEAD IS FOR\n"));
    let desc = b
        .description
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty());
    out.push_str(desc.unwrap_or("(no description — that is itself the problem)"));
    if let Some(notes) = b.notes.as_ref().filter(|n| !n.0.is_empty()) {
        out.push_str("\n\nMOST RECENT NOTES");
        let start = notes.0.len().saturating_sub(3);
        for n in &notes.0[start..] {
            let n: String = n.trim().chars().take(400).collect();
            out.push_str(&format!("\n  - {n}"));
        }
    }
    out
}

pub fn escalation_body(title: &str, action: &str, why: &str, ctx: &str) -> String {
    format!("## Alert\n{title}\n\nAction: {action}\n\n{why}\n\n{ctx}\n")
}

/// A stranded-work alert is about the very mailboxes a dead reader leaves unread; it is an alert
/// to the operator with the bypass, without which it is rerouted to the concierge.
pub fn operator_send_args<'a>(title: &'a str, condition: &'a str) -> Vec<&'a str> {
    vec![
        "send",
        "operator",
        "--from",
        "Strand check <strand@spira>",
        "--subject",
        title,
        "--kind",
        "alert",
        "--condition",
        condition,
    ]
}

/// The `X-Spira-Condition` of a stranded-work alarm: the owner `mail.tidy` asks, and the episode
/// key in `strands.json`.
pub fn condition_key(part: &str, kind: &str, id: &str) -> String {
    format!("{CONDITION_PREFIX}{}", state::key(part, kind, id))
}

const CONDITION_PREFIX: &str = "strand:";

/// `strand condition <part:kind:id>`: exit [`CONDITION_ENDED`] once the episode is gone from the
/// state, 0 while it stands, 1 when that cannot be told.
pub const CONDITION_ENDED: i32 = 10;
pub fn condition_exit(cfg: &Config, episode: &str) -> i32 {
    match cfg
        .state_path()
        .and_then(|p| state::episode_stands(&p, episode))
    {
        Some(true) => 0,
        Some(false) => CONDITION_ENDED,
        None => 1,
    }
}

pub const OPERATOR_CONSIDERED: (&str, &str) = (
    "SPIRA_MAIL_OPERATOR_CONSIDERED",
    "strand-check alerts the operator about stranded work whoever reads the concierge",
);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Row;

    #[test_id(t9q8yye)]
    #[test]
    fn an_incident_line_with_no_run_directory_is_an_error() {
        let said = spira_event(&Config::test_fixture(), "queue.starved", "-", "held", "");
        assert!(
            said.as_ref().is_err_and(|e| e.contains("events.log")),
            "{said:?}"
        );
    }

    fn no_door() -> Result<spira_store::lc_call::LcClient, String> {
        Err("no door in this test".into())
    }

    // covers: UC-ops-detection-remediation-21
    #[test_id(tzo74cq)]
    #[test]
    // Runs a mail script (§1.29): the program's exit status and stderr are the behaviour under test.
    fn an_escalation_mail_that_fails_is_withheld_saying_why_and_one_that_is_taken_is_escalated() {
        let run = testkit::TempDir::new("strand-check-mail");
        let mail = run.join("mail");
        testkit::write_exe(
            &mail,
            "#!/bin/sh\ncat >/dev/null\necho 'mailbox is full' >&2\nexit 3\n",
        );
        let cfg = Config {
            run: Some(run.to_path_buf()),
            mail_bin: mail.to_string_lossy().into_owned(),
            ..Config::test_fixture()
        };
        let row = Escalation {
            part: "spira,plan",
            kind: "stuck",
            id: "-",
            title: "Spira: the [spira,plan] queue is stranded (stuck)",
            detail: "d",
            action: "a",
            first: 100,
        };
        let Raised::Withheld(why) = escalate(&cfg, &no_door(), &row) else {
            panic!("an escalation that reached no one is not escalated")
        };
        assert!(
            why.contains("[spira,plan] escalation mail failed: mailbox is full")
                && why.contains("exit 3"),
            "{why}"
        );
        testkit::write_exe(&mail, "#!/bin/sh\ncat >/dev/null\n");
        assert_eq!(
            escalate(&cfg, &no_door(), &row),
            Raised::Escalated("STRANDED stuck - — d".into())
        );
    }

    #[test_id(twmcflu)]
    #[test]
    fn a_stranded_alert_is_an_alert_to_the_operator_with_the_bypass_and_no_question() {
        let a = operator_send_args("t", "strand:p:k:i");
        assert_eq!(a[1], "operator");
        assert!(a.windows(2).any(|w| w == ["--kind", "alert"]), "{a:?}");
        assert!(
            !a.contains(&"--default") && !a.contains(&"question"),
            "{a:?}"
        );
        assert!(
            a.windows(2).any(|w| w == ["--condition", "strand:p:k:i"]),
            "{a:?}"
        );
        assert_eq!(OPERATOR_CONSIDERED.0, "SPIRA_MAIL_OPERATOR_CONSIDERED");
        let b = escalation_body("T", "do x", "why", "ctx");
        assert!(b.starts_with("## Alert\n") && b.contains("do x"), "{b}");
    }

    #[test_id(txfb4en)]
    #[test]
    fn a_stranded_alarms_condition_stands_while_its_episode_is_in_the_state_and_ends_when_it_leaves(
    ) {
        let run = testkit::TempDir::new("strand-condition");
        let cfg = Config {
            run: Some(run.to_path_buf()),
            ..Config::test_fixture()
        };
        let key = state::key("spira,plan", "starved", "-");
        assert_eq!(
            condition_key("spira,plan", "starved", "-"),
            format!("strand:{key}")
        );
        assert_eq!(
            condition_exit(&cfg, &key),
            CONDITION_ENDED,
            "no state file holds no episode"
        );
        let st = state::State::from([(
            key.clone(),
            crate::model::StateEntry {
                first: 1,
                acted: 0,
                escalated: 5,
            },
        )]);
        record(&cfg, &st).unwrap();
        assert_eq!(
            condition_exit(&cfg, &key),
            0,
            "positive control: the episode stands"
        );
        assert_eq!(
            condition_exit(&cfg, "spira,plan:stuck:sp-x"),
            CONDITION_ENDED
        );
        fs::write(cfg.state_path().unwrap(), "{not json").unwrap();
        assert_eq!(
            condition_exit(&cfg, &key),
            1,
            "a corrupt state is not an ended episode"
        );
    }

    #[test_id(t1lxolo)]
    #[test]
    fn the_raise_time_lane_count_reads_units_whatever_the_call_mode_and_none_when_unreadable() {
        let t = testkit::TempDir::new("strand-lane-live");
        let spec = || {
            vec![probe::PartitionSpec {
                labels: "spira,plan".into(),
                exclude: String::new(),
                runes: vec!["builder".into()],
            }]
        };
        let sc = t.join("systemctl");
        testkit::write_exe(&sc, "#!/bin/sh\ncase \"$*\" in *spira-run-sentinel*) printf 'Id=spira-run-sentinel_2dcall-builder_2d1_2d0.service\\nLoadState=loaded\\nActiveState=active\\nSubState=running\\n\\n';; esac\n");
        let cfg = Config {
            call: "runtime".into(),
            systemctl: sc.to_string_lossy().into_owned(),
            ..Config::test_fixture()
        };
        assert_eq!(lane_live_now(&cfg, Ok(spec())), Some(1));
        testkit::write_exe(&sc, "#!/bin/sh\nexit 1\n");
        assert_eq!(lane_live_now(&cfg, Ok(spec())), None);
    }

    #[test_id(twy1nfa)]
    #[test]
    fn report_shapes() {
        let rows = vec![AgedRow {
            part: "spira,plan".into(),
            row: Row::new(
                "stuck",
                "sp-x",
                Disposition::Escalate,
                "d".into(),
                "a".into(),
            ),
            age: 180,
            acted: 0,
            escalated: 0,
        }];
        let t = render_text(
            &["spira-dwarf-builder-1.service".into()],
            42,
            &rows,
            &["spira,plan".into()],
        );
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(lines[0], "scheduler last pass: 42s ago");
        assert_eq!(lines[1], "live dwarves: 1");
        assert_eq!(lines[2], "  spira-dwarf-builder-1.service");
        assert_eq!(
            lines[4],
            "PARTITION        KIND                 ID               DISPOSITION    AGE  DETAIL"
        );
        assert_eq!(
            lines[5],
            "spira,plan       stuck                sp-x             escalate      3m  d"
        );
        assert_eq!(lines[6], format!("{}→ a", " ".repeat(71)));
        let empty = render_text(
            &[],
            -1,
            &[],
            &["spira,plan".into(), "spira,incident".into()],
        );
        assert!(empty.ends_with("no stranded work in [spira,plan spira,incident]\n"));
        let j: serde_json::Value =
            serde_json::from_str(&render_json(&["u.service".into()], 42, &rows)).unwrap();
        assert_eq!(j["live_dwarves"][0], "u.service");
        assert_eq!(j["last_pass_seconds"], 42);
        assert_eq!(j["strands"][0]["partition"], "spira,plan");
        assert_eq!(j["strands"][0]["age_seconds"], 180);
        assert_eq!(j["strands"][0]["escalated_at"], 0);
    }

    // ---- the lifecycle switch (DESIGN.md §9) -------------------------------------------
}

#[cfg(test)]
mod classify_tests {
    use super::*;

    /// A classification of the one partition `spira,plan`, whose ready bead is `sp-x1` and which no
    /// dwarf works, over the lifecycle rows `lc_rows`; `labels` narrows the run.
    fn classified(
        lc_rows: Result<Vec<spira_store::lc_state::Row>, String>,
        labels: Option<&str>,
    ) -> Classified {
        classified_paused(lc_rows, labels, None)
    }

    /// As [`classified`], with the account paused until `pause_until` (epoch seconds) when given.
    fn classified_paused(
        lc_rows: Result<Vec<spira_store::lc_state::Row>, String>,
        labels: Option<&str>,
        pause_until: Option<i64>,
    ) -> Classified {
        let t = testkit::TempDir::new("strand-classify");
        if let Some(at) = pause_until {
            std::fs::write(t.join("capacity-pause"), format!("{at} iso why\n")).unwrap();
        }
        std::fs::write(
            t.join("sentinel.log"),
            "t: state: open=1\nCHECK7 builder: not evaluated (pass budget exhausted)\n",
        )
        .unwrap();
        let cfg = Config {
            run: Some(t.path().to_path_buf()),
            home: Some(t.path().to_path_buf()),
            labels: labels.map(str::to_string),
            capacity_pause: Some(t.join("capacity-pause")),
            ..Config::test_fixture()
        };
        let read = Read {
            store: Store::new(Vec::new()),
            live: Vec::new(),
            throttle: crate::classify::Throttle::Open,
            uncalled: Ok(BTreeMap::new()),
            lc_rows,
            status: None,
            transitions_bound: 600,
            personas: labels.is_none().then(|| Ok(Vec::new())),
        };
        let specs = vec![probe::PartitionSpec {
            labels: "spira,plan".into(),
            exclude: String::new(),
            runes: vec!["builder".into()],
        }];
        let ready_of = |part: &str, _: &[String]| {
            Ok((part == "spira,plan")
                .then(|| "sp-x1".to_string())
                .into_iter()
                .collect())
        };
        classify(&cfg, specs, read, 1_000_000, &ready_of).unwrap()
    }

    #[test_id(tu7pw45)]
    #[test]
    fn unrostered_beads_count_as_looked_for_only_when_the_lifecycle_rows_were_read() {
        assert!(
            classified(Ok(Vec::new()), None).unrostered_judged,
            "positive control"
        );
        assert!(!classified(Err("refused".into()), None).unrostered_judged);
    }

    #[test_id(tfw7ek8)]
    #[test]
    fn a_run_narrowed_to_one_partition_did_not_look_for_unrostered_beads() {
        let narrowed = classified(Ok(Vec::new()), Some("spira,plan"));
        assert_eq!(
            narrowed.watching,
            ["spira,plan"],
            "positive control: the narrowed partition was classified"
        );
        assert!(!narrowed.unrostered_judged);
    }

    #[test_id(t8q50j3)]
    #[test]
    fn the_classification_carries_the_end_of_a_pause_in_force_and_none_once_it_has_ended() {
        let paused = classified_paused(Ok(Vec::new()), None, Some(1_000_600));
        assert!(
            paused.rows.iter().any(|r| r.row.kind == "capacity-paused"),
            "positive control: the pause starves the partition"
        );
        assert_eq!(paused.pause_end, Some(1_000_600));
        assert_eq!(
            classified_paused(Ok(Vec::new()), None, Some(1_000_000)).pause_end,
            None
        );
        assert_eq!(classified(Ok(Vec::new()), None).pause_end, None);
    }

    #[test_id(t3edvqo)]
    #[test]
    fn a_pass_budget_line_left_in_the_retired_log_does_not_hide_starved_work() {
        let c = classified(Ok(Vec::new()), None);
        let kinds: Vec<&str> = c.rows.iter().map(|r| r.row.kind.as_str()).collect();
        assert!(
            !kinds.contains(&"pass-truncated"),
            "the retired log was read: {kinds:?}"
        );
        assert!(
            c.rows
                .iter()
                .any(|r| r.row.kind == "starved" && r.row.detail.contains("sp-x1")),
            "positive control: the partition was judged: {kinds:?}"
        );
    }
}

#[cfg(test)]
mod ungated_submitted_tests {
    use super::*;

    #[test_id(tqqki7j)]
    #[test]
    fn a_held_submitted_bead_is_not_ungated() {
        let run = testkit::TempDir::new("strand-ungated");
        fs::create_dir_all(run.join("gate-worker/inbox")).unwrap();
        let row = |id: &str| spira_store::lc_state::Row {
            bead_id: id.into(),
            state: "SUBMITTED".into(),
            ..Default::default()
        };
        let held = spira_store::lc_state::Row {
            holds: vec!["wait".into()],
            ..row("sp-b")
        };
        let rows = [row("sp-a"), held];
        let unheld = [row("sp-a"), row("sp-b")];
        assert_eq!(
            ungated_submitted(&run, &unheld, &Default::default(), 1000).len(),
            2,
            "the matcher must be able to find an ungated bead"
        );
        assert_eq!(
            ungated_submitted(&run, &rows, &Default::default(), 1000),
            ["sp-a".to_string()].into_iter().collect()
        );
    }

    #[test_id(tqgwrbp)]
    #[test]
    fn a_submitted_bead_whose_timed_wait_expired_is_ungated_and_any_other_hold_is_not() {
        let run = testkit::TempDir::new("strand-expired-wait");
        fs::create_dir_all(run.join("gate-worker/inbox")).unwrap();
        let row = |id: &str, holds: &[&str], reason: &str| spira_store::lc_state::Row {
            bead_id: id.into(),
            state: "SUBMITTED".into(),
            holds: holds.iter().map(|h| h.to_string()).collect(),
            reason: Some(reason.into()),
            ..Default::default()
        };
        let rows = [
            row("sp-expired", &["wait"], "snooze-until:900"),
            row("sp-live", &["wait"], "snooze-until:1100"),
            row("sp-untimed", &["wait"], "sp-blocker"),
            row("sp-ask", &["wait", "ask"], "snooze-until:900"),
        ];
        assert_eq!(
            ungated_submitted(&run, &rows, &Default::default(), 1000),
            ["sp-expired".to_string()].into_iter().collect()
        );
    }

    #[test_id(th6awlv)]
    #[test]
    fn a_submitted_bead_of_a_pull_request_repo_is_not_ungated() {
        let run = testkit::TempDir::new("strand-pr-mode");
        fs::create_dir_all(run.join("gate-worker/inbox")).unwrap();
        let row = |id: &str| spira_store::lc_state::Row {
            bead_id: id.into(),
            state: "SUBMITTED".into(),
            ..Default::default()
        };
        let rows = [row("sp-a"), row("sp-b")];
        assert_eq!(
            ungated_submitted(&run, &rows, &Default::default(), 1000).len(),
            2,
            "the matcher must be able to find an ungated bead"
        );
        let pr_mode = ["sp-b".to_string()].into_iter().collect();
        assert_eq!(
            ungated_submitted(&run, &rows, &pr_mode, 1000),
            ["sp-a".to_string()].into_iter().collect()
        );
    }

    #[test_id(t8bbxy2)]
    #[test]
    fn pr_mode_beads_are_the_beads_labelled_with_a_repo_that_lands_by_pull_request() {
        let reg = spira_config::repos::Registry::new(
            Some("prrepo|/x|pr\ngaterepo|/y|push\n"),
            &Default::default(),
            Path::new("nonexistent"),
        );
        let bead = |id: &str, repo: &str| crate::model::Bead {
            id: id.into(),
            labels: vec![format!("repo:{repo}")],
            ..Default::default()
        };
        let store = Store::new(vec![
            bead("sp-a", "prrepo"),
            bead("sp-b", "gaterepo"),
            crate::model::Bead {
                id: "sp-c".into(),
                ..Default::default()
            },
        ]);
        assert_eq!(
            pr_mode_beads(&reg, &store),
            ["sp-a".to_string()].into_iter().collect()
        );
    }

    #[test_id(tzevssy)]
    #[test]
    fn a_submitted_bead_whose_gate_is_backing_off_is_not_ungated() {
        let run = testkit::TempDir::new("strand-backoff");
        fs::create_dir_all(run.join("gate-worker/inbox")).unwrap();
        fs::create_dir_all(run.join("gate-backoff")).unwrap();
        let row = |id: &str| spira_store::lc_state::Row {
            bead_id: id.into(),
            state: "SUBMITTED".into(),
            ..Default::default()
        };
        let rows = [row("sp-a"), row("sp-b")];
        let now = 1000;
        assert_eq!(
            ungated_submitted(&run, &rows, &Default::default(), now).len(),
            2,
            "the matcher must be able to find an ungated bead"
        );
        fs::write(
            run.join("gate-backoff/spira-sp-b"),
            format!("t1\n{}\n", now + 60),
        )
        .unwrap();
        assert_eq!(
            ungated_submitted(&run, &rows, &Default::default(), now),
            ["sp-a".to_string()].into_iter().collect()
        );
        fs::write(
            run.join("gate-backoff/spira-sp-b"),
            format!("t1\n{}\n", now - 1),
        )
        .unwrap();
        assert_eq!(
            ungated_submitted(&run, &rows, &Default::default(), now).len(),
            2,
            "an ended backoff is a stranding again"
        );
    }

    const NOW_MS: u64 = 100_000_000;

    fn observed_ago(task: &str, secs: u64) -> String {
        serde_json::json!({ "at": NOW_MS, "tasks": [{ "name": task, "observed_at": NOW_MS - secs * 1000 }] }).to_string()
    }

    fn pulse(status: Option<&str>) -> Pulse<'_> {
        Pulse {
            status,
            now_ms: NOW_MS,
        }
    }

    #[test_id(t351c7y)]
    #[test]
    fn work_waiting_on_a_task_the_scheduler_has_not_seen_observe_lately_is_reported_and_a_fresh_one_is_not(
    ) {
        for task in ["gate.worker", "batcher.local"] {
            let never = serde_json::json!({ "at": NOW_MS, "tasks": [{ "name": task, "observed_at": null }] }).to_string();
            assert!(
                task_silent(&pulse(Some(&never)), task, 0, "waiting").is_none(),
                "no work waiting, nothing to report"
            );
            let silent =
                task_silent(&pulse(Some(&never)), task, 1, "waiting").expect("never observed");
            assert_eq!(
                silent.row.kind,
                format!("{}-silent", task.replace('.', "-"))
            );
            assert!(
                task_silent(&pulse(Some(&observed_ago(task, 0))), task, 1, "waiting").is_none(),
                "observed just now"
            );
            assert!(
                task_silent(
                    &pulse(Some(&observed_ago(task, TASK_SILENT_S + 60))),
                    task,
                    1,
                    "waiting"
                )
                .is_some(),
                "observed over two minutes ago"
            );
            assert!(
                task_silent(&pulse(None), task, 1, "waiting").is_some(),
                "no scheduler to ask"
            );
        }
    }

    const REFUSAL: &str =
        "the SUBMITTED→IN_DELIVERY bound 300s must exceed SPIRA_TRANSITIONS_TASK_BOUND 600s";

    fn transitions_row(fields: serde_json::Value) -> String {
        let mut row = serde_json::json!({ "name": SCHEDULER_TASK });
        row.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        serde_json::json!({ "at": NOW_MS, "tasks": [row] }).to_string()
    }

    fn judged(reply: Option<&str>) -> Option<PartRow> {
        scheduler_silent(&pulse(reply), 600)
    }

    fn assert_row(row: Option<PartRow>, words: &str) {
        let row = row.expect("a row").row;
        assert_eq!(row.kind, "watch-transitions-silent");
        assert!(row.detail.contains(words), "{}", row.detail);
        assert!(
            !row.detail.contains("lifecycle wait(s) unwatched"),
            "{}",
            row.detail
        );
    }

    #[test_id(t7naby3)]
    #[test]
    fn no_scheduler_reply_raises_the_transitions_row() {
        assert_row(judged(None), "no scheduler answered");
    }

    #[test_id(tvgoc9f)]
    #[test]
    fn a_scheduler_that_runs_no_transitions_task_raises_the_row() {
        assert_row(
            judged(Some(&observed_ago("gate.worker", 0))),
            "runs no watch.transitions",
        );
    }

    #[test_id(t8lyadn)]
    #[test]
    fn a_refused_transitions_config_raises_the_row_with_the_refusal_though_fresh_and_owed_nothing()
    {
        let reply = transitions_row(
            serde_json::json!({ "observed_at": NOW_MS, "next_due_at": null, "refused": REFUSAL }),
        );
        assert_row(judged(Some(&reply)), REFUSAL);
    }

    #[test_id(tuy2qsv)]
    #[test]
    fn a_wake_owed_past_the_bound_raises_the_row_as_overdue() {
        let reply = transitions_row(serde_json::json!({ "next_due_at": NOW_MS - 601_000 }));
        assert_row(judged(Some(&reply)), "overdue");
    }

    #[test_id(tmh8zxz)]
    #[test]
    fn a_transitions_task_with_nothing_to_wake_it_raises_nothing_however_long_ago_it_observed() {
        let reply = transitions_row(
            serde_json::json!({ "observed_at": NOW_MS - 4 * 3600 * 1000, "next_due_at": null }),
        );
        assert!(judged(Some(&reply)).is_none());
    }

    #[test_id(tyxa0p3)]
    #[test]
    fn a_wake_owed_inside_the_bound_raises_nothing() {
        let reply = transitions_row(serde_json::json!({ "next_due_at": NOW_MS - 540_000 }));
        assert!(judged(Some(&reply)).is_none());
    }
}

#[cfg(test)]
mod declared {
    use super::*;

    #[test_id(txgzsx9)]
    #[test]
    fn strand_declares_alarms_cleared() {
        let reporter = Reporter {
            bus: spira_pub::report::Bus::At(std::path::PathBuf::new()),
            name: "strand".into(),
        };
        let publisher = publisher(&reporter).unwrap();
        assert_eq!(
            publisher.up_record()["ended"],
            serde_json::json!({"alarm/#": "clears"}),
        );
    }
}
