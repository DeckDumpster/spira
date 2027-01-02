//! `queue round`: the round lifecycle the batcher and the Concierge share, under queue.local.
//! A round is one record (`<queue_dir>/<repo>/round`), one worktree and one spira-lc batch;
//! the verbs differ from a hand's scratch scripts in that spira-lc and loom can
//! all see the round (DESIGN.md §2.2).

use spira_config::round_ended::{HOST_WAIT, HOST_WAIT_SINCE};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use super::batch::lc_return;
use super::helpers::report_refused_filing;
use super::land::land_local_deferring;
use super::round_exec::{self, Plan};
use super::round_files;
use super::round_rerun;
use super::stage;
use super::{
    actor, batch_abandoned, converge_orphans, idents, lc_abandon, lc_abandon_charging, lc_cas,
    lc_eject_member, lc_eject_member_as, lock_held_by_caller, read_text, repo_path, require_lc,
    resolve, round_closed, round_event, statute_gate, take_lock, Ctx, World, FAIL, OK, USAGE,
};
use crate::batches::BatchRecord;
use crate::cli::{Carried, Round, Text};
use crate::ident::bounded_text;
use crate::lock::Guard;
use crate::model::{parse_members, render_members, EjectCause, LandMode, Member};
use crate::ports::{ExecutorContext, ImageCheck, NotFiled};
use crate::records::{self, one_line, write_atomic, Kv};
use spira_config::results_retention::RoundsScope;
use spira_config::scoped_stop;
use spira_config::sendback::failure_excerpt;

pub(super) const DENY_LIST: &str = "deny-list";

const ROUNDS_LANE: &str = "rounds";

/// The round record's `pass-members`: the members and tips the last pass started with.
const PASS_MEMBERS: &str = "pass-members";

pub(crate) const BUILD_RED: &str = "workspace-build";
pub(crate) const LINT_RED: &str = "spira-lint";
const FENCE_RED_PREFIX: &str = "fence-";
pub(crate) const UNIT_RED: &str = "unit-tests";
/// The round VM's two test phases (sp-cddf76), each leaving its red as a record: the unit phase
/// (tests inside src/) before any suite, the integration phase (tests/) beside them.
/// Either is red on the `unit-tests` step, the testenv suite that runs both for a tip.
pub(super) const TEST_PHASES: [(&str, &str); 2] = [
    ("unit.json", "unit-tests"),
    ("integration.json", "integration-tests"),
];

/// The step a named red is charged to: both test phases are red on `unit-tests`, and `lint` is
/// the round step `spira-lint`.
fn test_phase_step(suite: &str) -> &str {
    if TEST_PHASES.iter().any(|(_, stage)| *stage == suite) {
        UNIT_RED
    } else if suite == "lint" {
        LINT_RED
    } else {
        suite
    }
}

/// A test phase the round VM recorded red.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PhaseRed {
    pub stage: String,
    pub before_suites: bool,
    pub failed: Vec<String>,
    pub cause: String,
    pub secs: u64,
    /// `<test> ran over <N> s, then passed|failed` / `did not finish`, per test libtest flagged slow.
    pub long_running: Vec<String>,
}

impl PhaseRed {
    /// The lines certify prints for the red: the failed tests by name, and why.
    pub(super) fn report(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if !self.failed.is_empty() {
            lines.push(format!("unit-tests-failed={}", self.failed.join(",")));
        }
        let when = if self.before_suites {
            "before the suites"
        } else {
            "beside the suites"
        };
        lines.push(format!(
            "unit-tests-cause={}: {} ({when}, after {}s)",
            self.stage, self.cause, self.secs
        ));
        lines
    }
}

/// Each test phase whose record in `results` is red, unit phase first; an absent, unreadable or
/// green record is no red.
pub(super) fn phase_reds(results: &std::path::Path) -> Vec<PhaseRed> {
    TEST_PHASES
        .iter()
        .filter_map(|(file, stage)| {
            let v: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(results.join(file)).ok()?).ok()?;
            (v["stage"] == *stage && v["verdict"] == "red").then(|| PhaseRed {
                stage: stage.to_string(),
                before_suites: v["ran_before_suites"].as_bool().unwrap_or(false),
                failed: v["failed"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|n| n.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default(),
                cause: v["cause"].as_str().unwrap_or("").to_string(),
                secs: v["secs"].as_u64().unwrap_or(0),
                long_running: v["long_running"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|l| {
                        let end = match l["end"].as_str()? {
                            "unfinished" => "did not finish".to_string(),
                            e => format!("then {e}"),
                        };
                        Some(format!(
                            "{} ran over {} s, {end}",
                            l["test"].as_str()?,
                            l["over_secs"].as_u64()?
                        ))
                    })
                    .collect(),
            })
        })
        .collect()
}

/// A round step, or a base fence the round runs before its suites (`fence-<name>`).
pub fn is_round_step(name: &str) -> bool {
    spira_config::round_step::is_step(name)
}

/// Whether a verb meets the round lease guard: on the caller's word, with the token it was
/// given, or `Inside` a verb that has already met it or that cut the round itself.
#[derive(Clone, Copy)]
pub(super) enum LeaseCheck<'a> {
    Check(Option<&'a str>),
    Inside,
}

impl LeaseCheck<'_> {
    fn guard(self, w: &World, label: &str, c: &Ctx, batch: &str) -> Result<(), i32> {
        match self {
            LeaseCheck::Check(token) => {
                super::lease::lease_guard(w, label, &c.r.name, batch, token)
            }
            LeaseCheck::Inside => Ok(()),
        }
    }
}
/// The one red a repository that judges itself reports: its testenv run as a whole.
pub(super) const REPO_TESTENV_RED: &str = "testenv";
pub(crate) const LC_ACTOR: &str = "queue";
/// The actor of a round event the queue writes on its own, under no caller's verb.
const HOUSEKEEPING: &str = "queue";
const PASSING: [&str; 5] = ["ok", "skip", "disabled", "skip-req", "quarantined-red"];
pub const BLOCKING: [&str; 5] = ["red", "timeout", "unreached", "deferred", "fault"];

pub fn run(w: &World, r: &Round) -> i32 {
    match r {
        Round::Open {
            by,
            repo,
            members,
            name,
            worktree,
            carried,
        } => open(
            w,
            by,
            repo.as_deref(),
            members,
            name.as_deref(),
            worktree.as_deref(),
            carried,
        ),
        Round::Certify {
            by,
            batch,
            repo,
            attest,
            ran,
            rehead,
            host_only,
            lease_token,
        } => certify(
            w,
            by,
            batch,
            repo.as_deref(),
            attest.as_deref(),
            ran.as_deref().and_then(|r| r.parse().ok()),
            rehead.as_deref(),
            *host_only,
            LeaseCheck::Check(lease_token.as_deref()),
        ),
        Round::Eject {
            by,
            batch,
            id,
            repo,
            reason,
            suites,
            red,
            harness_fault,
            rebuild,
            with,
            lease_token,
        } => eject(
            w,
            by,
            batch,
            id,
            repo.as_deref(),
            reason,
            suites,
            *red,
            *harness_fault,
            *rebuild,
            with,
            LeaseCheck::Check(lease_token.as_deref()),
        ),
        Round::Land {
            by,
            batch,
            repo,
            lease_token,
        } => land(w, by, batch, repo.as_deref(), lease_token.as_deref()),
        Round::Abandon {
            by,
            batch,
            repo,
            reason,
            lease_token,
            cause,
        } => abandon(
            w,
            by,
            batch,
            repo.as_deref(),
            reason,
            lease_token.as_deref(),
            cause,
        ),
        Round::SweepLocks { repo, all } => sweep_locks(w, repo.as_deref(), *all),
        Round::Stop {
            repo,
            by,
            reason,
            until,
        } => stop(w, repo.as_deref(), by, reason, until),
        Round::Start { repo, by, reason } => start(w, repo.as_deref(), by, reason),
        Round::Status { repo } => status(w, repo.as_deref()),
        Round::PassStart {
            batch,
            repo,
            resume,
        } => pass_start(w, batch, repo.as_deref(), *resume),
        Round::SuitesStarted { batch, repo } => suites_started_verb(w, batch, repo.as_deref()),
        Round::Failed { batch, repo, suite } => failed_verb(w, batch, repo.as_deref(), suite),
        Round::Reask { batch, repo, suite } => reask_verb(w, batch, repo.as_deref(), suite),
        Round::Mend {
            outcome,
            batch,
            suite,
            repo,
            tips,
            checked,
            reason,
            by,
            evidence,
            evidence_tip,
            members,
        } => super::mend::run(
            w,
            outcome,
            batch,
            suite,
            repo.as_deref(),
            tips,
            checked,
            reason,
            members,
            super::mend::HandArgs {
                by: by.clone(),
                evidence: evidence.clone(),
                evidence_tip: evidence_tip.clone(),
            },
        ),
        Round::PassVerdict {
            batch,
            repo,
            verdict,
            red_suites,
            suites_s,
            build_s,
            reason,
        } => pass_verdict(
            w,
            batch,
            repo.as_deref(),
            verdict,
            red_suites,
            Timings {
                suites_s: *suites_s,
                build_s: *build_s,
            },
            reason,
        ),
        Round::Stage {
            by,
            repo,
            members,
            name,
            worktree,
            carried,
        } => stage::stage(
            w,
            by,
            repo.as_deref(),
            members,
            name.as_deref(),
            worktree.as_deref(),
            carried,
        ),
        Round::StageTest { by, repo } => stage::stage_test(w, by, repo.as_deref()),
        Round::Promote { by, repo } => stage::promote(w, by, repo.as_deref()),
        Round::Discard { by, repo, reason } => stage::discard(w, by, repo.as_deref(), reason),
    }
}

#[derive(Clone, Copy)]
struct Timings {
    suites_s: u64,
    build_s: u64,
}

/// Where a pass ran and the decision that put it there, as the round VM recorded it beside
/// `runner.meta`; `changed` is `prev->now` when the round's previous pass ran elsewhere.
struct Runner {
    place: String,
    why: String,
    changed: Option<String>,
}

enum Verdict<'a> {
    Green(Timings, Option<&'a Runner>),
    Red(&'a [String], Timings, Option<&'a Runner>),
    Incomplete(&'a str),
}

/// One batch event chosen from the round's current (state, pass, phase); `None` sends nothing.
fn pass_event<F>(w: &World, batch: &str, kind: F) -> Result<(), (i32, String)>
where
    F: FnOnce(&str, u32, &str) -> Option<String>,
{
    pass_event_with(w, batch, &Ride::none(), kind)
}

/// [`pass_event`], the event carrying `ride`'s fields.
fn pass_event_with<F>(w: &World, batch: &str, ride: &Ride, kind: F) -> Result<(), (i32, String)>
where
    F: FnOnce(&str, u32, &str) -> Option<String>,
{
    lc_cas(w, batch, |s, v| {
        let (n, phase) =
            w.lc.batch_pass(batch)
                .ok_or((1, format!("spira-lc cannot say which pass {batch} is on")))?;
        match kind(s, n, &phase) {
            Some(k) => ride.sent(w.lc.batch_event(batch, s, v, LC_ACTOR, &k, ride.fields())),
            None => Ok(()),
        }
    })
}

/// `strict` is a hand verb: it always sends the event, so the machine refuses a wrong-phase call
/// and names the phase. certify and `pass-start --resume` are not strict: they resume a pass already recorded.
/// A judged round (ATTRIBUTING) starts its next pass directly; PassRebuilt is for a rebuilt head.
fn start_pass(w: &World, batch: &str, head: &str, strict: bool) -> Result<(), (i32, String)> {
    start_pass_with(w, batch, head, strict, &Ride::none())
}

/// [`start_pass`], the event carrying `ride`'s fields.
fn start_pass_with(
    w: &World,
    batch: &str,
    head: &str,
    strict: bool,
    ride: &Ride,
) -> Result<(), (i32, String)> {
    pass_event_with(w, batch, ride, |s, n, _| {
        (strict || matches!(s, "OPEN" | "REBUILDING" | "ATTRIBUTING"))
            .then(|| serde_json::json!({"PassStarted": {"n": n + 1, "head": head}}).to_string())
    })
}

const STALE_TRIES: u32 = 5;

/// The round record's `pass-trees`: `<n>=<tree>` per pass, the tree the pass built from.
pub(super) const PASS_TREES: &str = "pass-trees";

/// The deny list the round's last pass ran with, kept beside its results, which the next pass wipes.
fn passed_deny_path(c: &Ctx, batch: &str) -> PathBuf {
    rounds_dir(c).join(format!("{batch}.passed-deny-list"))
}

/// Writes a pass's deny list, `kept` from the round's last pass or else a fresh snapshot, into
/// `results` and beside it. Returns the file the pass is handed.
pub(super) fn snapshot_deny_list(
    w: &World,
    c: &Ctx,
    batch: &str,
    results: &Path,
    kept: Option<String>,
) -> Result<PathBuf, String> {
    let text = match kept {
        Some(text) => text,
        None => w.scripts.deny_list(w.clock.now())?,
    };
    fs::create_dir_all(results).map_err(|e| format!("{}: {e}", results.display()))?;
    write_atomic(&passed_deny_path(c, batch), &text)?;
    let deny_path = results.join(DENY_LIST);
    write_atomic(&deny_path, &text)?;
    Ok(deny_path)
}

fn record_pass_tree(kv: &mut Kv, tree: &str) {
    let mut entries: Vec<String> = kv
        .get(PASS_TREES)
        .unwrap_or("")
        .split_whitespace()
        .map(String::from)
        .collect();
    entries.push(format!("{}={tree}", entries.len() + 1));
    set(kv, PASS_TREES, &entries.join(" "));
}

fn suites_started(w: &World, batch: &str, strict: bool) -> Result<(), (i32, String)> {
    let send = || {
        pass_event(w, batch, |_, n, phase| {
            (phase == "build" || (strict && phase != "suites"))
                .then(|| serde_json::json!({"SuitesStarted": {"n": n}}).to_string())
        })
    };
    let mut sent = send();
    for attempt in 1..STALE_TRIES {
        match &sent {
            Err((_, e)) if e.contains("StaleVersion") => {
                w.clock.sleep(u64::from(attempt));
                sent = send();
            }
            _ => break,
        }
    }
    sent
}

fn pass_verdict_event(
    w: &World,
    batch: &str,
    verdict: &Verdict,
    strict: bool,
) -> Result<(), (i32, String)> {
    pass_verdict_event_with(w, batch, verdict, strict, &Ride::none())
}

/// [`pass_verdict_event`], the verdict carrying `ride`'s fields.
fn pass_verdict_event_with(
    w: &World,
    batch: &str,
    verdict: &Verdict,
    strict: bool,
    ride: &Ride,
) -> Result<(), (i32, String)> {
    lc_cas(w, batch, |s, v| {
        if !strict && s != "CI_RUNNING" {
            return match (verdict, s) {
                (Verdict::Green(..), "GREEN") | (Verdict::Red(..) | Verdict::Incomplete(_), _) => {
                    Ok(())
                }
                (Verdict::Green(..), other) => {
                    Err((1, format!("the batch is {other}, not CI_RUNNING")))
                }
            };
        }
        let (n, _) =
            w.lc.batch_pass(batch)
                .ok_or((1, format!("spira-lc cannot say which pass {batch} is on")))?;
        let kind = match verdict {
            Verdict::Green(t, r) => {
                let mut body =
                    serde_json::json!({"n": n, "suites_s": t.suites_s, "build_s": t.build_s});
                add_runner(&mut body, *r);
                serde_json::json!({ "PassGreen": body })
            }
            Verdict::Red(red, t, r) => {
                let mut body = serde_json::json!({"n": n, "red_suites": red, "suites_s": t.suites_s, "build_s": t.build_s});
                add_runner(&mut body, *r);
                serde_json::json!({ "PassRed": body })
            }
            Verdict::Incomplete(why) => {
                serde_json::json!({"PassIncomplete": {"n": n, "reason": why}})
            }
        };
        ride.sent(w.lc.batch_event(batch, s, v, LC_ACTOR, &kind.to_string(), ride.fields()))
    })
}

fn add_runner(body: &mut serde_json::Value, runner: Option<&Runner>) {
    let Some(r) = runner else { return };
    body["runner"] = serde_json::json!({"place": r.place, "why": r.why});
    if let Some(c) = &r.changed {
        body["runner_changed"] = serde_json::json!(c);
    }
}

/// The pass a `LateBoundary` refusal names: a boundary for a pass that already has its verdict,
/// which the machine left untouched, so the event is done rather than refused.
fn late_pass(refusal: &str) -> Option<u32> {
    let rest = &refusal[refusal.find("refused: Some(LateBoundary {")?..];
    let digits = rest[rest.rfind("pass: ")? + "pass: ".len()..]
        .split(|c: char| !c.is_ascii_digit())
        .next()?;
    digits.parse().ok()
}

fn pass_verb<F>(w: &World, label: &str, batch: &str, repo: Option<&str>, f: F) -> i32
where
    F: FnOnce(&Ctx, &Kv) -> Result<(), (i32, String)>,
{
    let Ok((c, _)) = local_ctx(w, label, repo) else {
        return FAIL;
    };
    if idents(w, label, &[("batch id", batch)]).is_err() || require_lc(w, label).is_err() {
        return FAIL;
    }
    let _g = match lock(w, label, &c) {
        Ok(g) => g,
        // A busy lock keeps its own exit (LOCK_BUSY), so a caller retries on the code.
        Err(rc) => return rc,
    };
    let Ok(kv) = load(w, label, &c, batch) else {
        return FAIL;
    };
    match f(&c, &kv) {
        Ok(()) => {
            w.out(format!("queue {label}: recorded for {batch}"));
            OK
        }
        Err((_, out)) if late_pass(&out).is_some() => {
            let n = late_pass(&out).unwrap_or_default();
            w.out(format!(
                "queue {label}: ignored: pass {n} already has its verdict"
            ));
            OK
        }
        Err((rc, out)) => {
            w.err(format!(
                "queue {label}: spira-lc refused for {batch} (rc={rc}): {out}"
            ));
            FAIL
        }
    }
}

fn pass_start(w: &World, batch: &str, repo: Option<&str>, resume: bool) -> i32 {
    let label = "round pass-start";
    let Ok((c, path)) = local_ctx(w, label, repo) else {
        return FAIL;
    };
    if idents(w, label, &[("batch id", batch)]).is_err() {
        return FAIL;
    }
    // A resume of a running pass starts none.
    let begins =
        w.lc.batch_state(batch)
            .is_some_and(|(s, _)| matches!(s.as_str(), "OPEN" | "REBUILDING" | "ATTRIBUTING"));
    if let Ok(kv) = load(w, label, &c, batch) {
        let wt = worktree_of(&kv);
        let held = ejected_still_in_tree(w, &path, &wt, &kv);
        if !held.is_empty() {
            return refuse_ejected_in_tree(w, label, batch, &wt, &held);
        }
        if let Some(rc) = begins
            .then(|| held_by_mender(w, label, batch, &kv))
            .flatten()
        {
            return rc;
        }
    }
    pass_verb(w, label, batch, repo, |c, kv| {
        start_pass(w, batch, kv.get("head").unwrap_or(""), !resume)?;
        if begins {
            spira_config::round_ended::take_pass_ejected(&c.s.run, batch);
            let mut kv = kv.clone();
            let members = render_members(&kv.members());
            set(&mut kv, PASS_MEMBERS, &members);
            save(w, label, c, &kv).map_err(|rc| (rc, "the round record was not saved".into()))?;
        }
        Ok(())
    })
}

fn suites_started_verb(w: &World, batch: &str, repo: Option<&str>) -> i32 {
    if w.lc.batch_state(batch).is_some_and(|(s, _)| s == "STAGED") {
        w.out(format!(
            "queue round suites-started: {batch} is staged and has no lifecycle pass; nothing recorded"
        ));
        return OK;
    }
    pass_verb(w, "round suites-started", batch, repo, |_, _| {
        suites_started(w, batch, true)
    })
}

/// A suite went red mid-pass. A result arriving proves the suites phase began, so the phase is
/// advanced first; the event itself is always sent, and one for a pass already judged is ignored.
fn failed_verb(w: &World, batch: &str, repo: Option<&str>, suite: &str) -> i32 {
    if idents(w, "round failed", &[("suite", suite)]).is_err() {
        return FAIL;
    }
    pass_verb(w, "round failed", batch, repo, |c, kv| {
        suites_started(w, batch, false)?;
        let sent = pass_event(w, batch, |_, n, _| {
            Some(serde_json::json!({"Failed": {"suite": suite, "n": n}}).to_string())
        });
        if let Err((rc, out)) = &sent {
            let opened = w.lc.batch_pass(batch).is_some_and(|(pass, _)| {
                mender_marker(&rounds_dir(c), batch, pass, suite).exists()
            });
            if let (Some(n), false, true) = (late_pass(out), opened, suite == BUILD_RED) {
                return Err((*rc, format!("no mender row of {suite} was opened: pass {n} already has its verdict, so its Failed event cannot be taken")));
            }
        }
        sent?;
        call_mender(w, c, kv, batch, suite, "", None);
        Ok(())
    })
}

/// A red whose mender answered `unreached` and whose same-tree rerun was red goes to a mender
/// again: the settled row reopens and a mender item is filed for it afresh.
fn reask_verb(w: &World, batch: &str, repo: Option<&str>, suite: &str) -> i32 {
    if idents(w, "round reask", &[("suite", suite)]).is_err() {
        return FAIL;
    }
    pass_verb(w, "round reask", batch, repo, |c, kv| {
        let Some((pass, _)) = w.lc.batch_pass(batch) else {
            return Err((
                FAIL,
                format!("spira-lc cannot say which pass {batch} is on"),
            ));
        };
        w.lc.mending_event(
            batch,
            pass,
            suite,
            &serde_json::json!({"Reopen": {"at": 0}}).to_string(),
            "batcher",
        )?;
        let marker = mender_marker(&rounds_dir(c), batch, pass, suite);
        let retired = marker.with_file_name(format!(
            "{}.retired",
            marker
                .file_name()
                .map(|n| n.to_string_lossy())
                .unwrap_or_default()
        ));
        for stale in [&marker, &retired] {
            let _ = fs::remove_file(stale);
        }
        call_mender(w, c, kv, batch, suite, "", None);
        Ok(())
    })
}

/// A forge batch's row stays OPEN while its PR's CI runs, and Failed is legal only from a running
/// pass, so the pass is started from the batch's head first; a row already running is left alone.
fn send_failed(w: &World, batch: &str, head: &str, suite: &str) -> Result<(), (i32, String)> {
    pass_event(w, batch, |s, n, _| {
        (s == "OPEN")
            .then(|| serde_json::json!({"PassStarted": {"n": n + 1, "head": head}}).to_string())
    })?;
    suites_started(w, batch, false)?;
    pass_event(w, batch, |_, n, _| {
        Some(serde_json::json!({"Failed": {"suite": suite, "n": n}}).to_string())
    })
}

/// A forge batch's red step enters the mending machine as a Failed event on the batch's current pass.
pub(super) fn forge_failed(w: &World, batch: &str, head: &str, suite: &str) -> Result<(), ()> {
    send_failed(w, batch, head, suite).map_err(|(rc, e)| w.err(format!("queue verdict: WARNING — no mender for {suite} of {batch}: the Failed event was refused (rc={rc}): {e}")))
}

/// A red pass records its verdict whoever cut the round, so every red suite the on-red hook did not
/// report gets its Failed event and mender here, carrying the path attributor's reading as evidence.
fn raise_unreported_reds(w: &World, c: &Ctx, batch: &str, kv: &Kv, reds: &[String]) {
    let Some((pass, _)) = w.lc.batch_pass(batch) else {
        return;
    };
    let rd = rounds_dir(c);
    let unreported: Vec<&String> = reds
        .iter()
        .filter(|s| !mender_marker(&rd, batch, pass, s).exists())
        .collect();
    if unreported.is_empty() {
        return;
    }
    let results = rd.join(format!("{batch}.results"));
    let mut file = String::new();
    for s in reds {
        let out = if s == BUILD_RED {
            suite_output(&results, s, 0)
                .map(|log| build_error_lines(&log))
                .unwrap_or_default()
        } else {
            phase_evidence(&results, s, |o| tail(o, 80))
                .or_else(|| suite_output(&results, s, 0).map(|o| tail(&o, 80)))
                .unwrap_or_default()
        };
        file.push_str(&format!("@@ {s}\n{out}\n"));
    }
    let reds_file = rd.join(format!("{batch}.reds-{pass}"));
    let attribution = match (c.s.batcher_bin.as_ref(), write_atomic(&reds_file, &file)) {
        (Some(bin), Ok(())) => w.scripts.path_attribution(
            bin,
            &c.r.name,
            &csv(&kv.members()),
            kv.get("base").unwrap_or(""),
            &reds_file,
        ),
        _ => String::new(),
    };
    let _ = fs::remove_file(&reds_file);
    for suite in unreported {
        let sent = suites_started(w, batch, false).and_then(|()| {
            pass_event(w, batch, |_, n, _| {
                Some(serde_json::json!({"Failed": {"suite": suite, "n": n}}).to_string())
            })
        });
        match sent {
            Ok(()) => call_mender(w, c, kv, batch, suite, &attribution, None),
            Err((rc, e)) => w.err(format!("queue round certify: WARNING — no mender for {suite} of {batch}: the Failed event was refused (rc={rc}): {e}")),
        }
    }
}

/// File the mender-lane bead for a failure whose MENDING row the event just opened. A marker
/// per (batch, pass, suite) keeps a repeated report from filing twice; a filing that fails is
/// said aloud and leaves no marker, so the next report of the same failure files it.
pub(super) fn call_mender(
    w: &World,
    c: &Ctx,
    kv: &Kv,
    batch: &str,
    suite: &str,
    attribution: &str,
    forge: Option<&super::verdict::ForgeRed>,
) {
    let Some((pass, _)) = w.lc.batch_pass(batch) else {
        w.err(format!("queue round failed: WARNING — no mender bead filed for {suite} of {batch}: spira-lc cannot say which pass it is on"));
        return;
    };
    let missed = |why: String| {
        w.err(format!(
            "queue round failed: WARNING — no mender bead filed for {suite} of {batch}: {why}"
        ));
        note_on_row(w, batch, pass, suite, &why);
    };
    if c.r.name.is_empty() {
        missed("the repo is unnamed, so the bead could not be claimed".into());
        return;
    }
    let marker = mender_marker(&rounds_dir(c), batch, pass, suite);
    sweep_menders(w, c);
    if marker.exists() {
        return;
    }
    let results = rounds_dir(c).join(format!("{batch}.results"));
    let output = forge
        .map(|f| f.output.clone())
        .or_else(|| phase_evidence(&results, suite, failure_excerpt))
        .or_else(|| suite_output(&results, suite, 0).map(|o| failure_excerpt(&o)))
        .unwrap_or_else(|| "(the suite left no output in the round's results)".into());
    // A GitHub log that quotes a refusal is the run's evidence, not this box's refusal.
    if let Some(cause) = repo_config_refusal(&output).filter(|_| forge.is_none()) {
        let why = format!(
            "{} was refused for a repo-config reason ({cause}) that no mend can fix",
            c.r.name
        );
        w.out(format!(
            "queue round failed: no mender bead for {suite} in pass {pass} of {batch}: {why}"
        ));
        settle_without_mender(w, batch, pass, suite, &why);
        return;
    }
    let Some(repo_path) = c.r.path.as_ref() else {
        missed("the repo has no path, so the failure spec cannot name it".into());
        return;
    };
    let members = match spec_members(w, c, batch, &kv.members()) {
        Ok(m) => m,
        Err(e) => {
            missed(format!("the failure spec could not name the tips pass {pass} ran: {e}; report the failure again to retry"));
            return;
        }
    };
    let spec_path = spec_file(&rounds_dir(c), batch, pass, suite);
    let spec = serde_json::json!({
        "batch": batch,
        "pass": pass,
        "suite": suite,
        "repo": repo_path.display().to_string(),
        "base": kv.get("base").unwrap_or(""),
        "output": output,
        "tree": kv.get("worktree").filter(|t| !t.is_empty()),
        "probes": rounds_dir(c).join(format!("{batch}.probes")).display().to_string(),
        "members": members,
        "github": forge.map(|f| serde_json::json!({"tests": f.tests, "sent_back": f.sent_back})),
    });
    if let Err(e) = write_atomic(&spec_path, &spec.to_string()) {
        missed(format!("the failure spec could not be written: {e}"));
        return;
    }
    let body = format!(
        "A suite went red in pass {pass} of round {batch} ({repo}): {suite}.\n\nspec: {spec}\nBatch: {batch}\nPass: {pass}\nSuite: {suite}\nDeadline: the machine stamps it when you claim this failure; list it with `spira-lc mending list --batch {batch} --live`. Record your outcome with `queue round mended|return|environment|flaky|unsure {batch} {suite}` before it passes.\n\nSuite output (tail):\n{output}\n",
        repo = c.r.name,
        spec = spec_path.display(),
    );
    let body = if attribution.trim().is_empty() {
        body
    } else {
        format!("{body}\nPath attribution of the pass's reds (batcher path-attribute):\n{attribution}\n")
    };
    let mut labels = String::new();
    if let Some(scope) = w
        .env
        .config("SPIRA_SCOPE_LABEL")
        .ok()
        .filter(|l| !l.is_empty())
    {
        labels.push_str(&scope);
        labels.push(',');
    }
    labels.push_str(&c.s.verdict.mender_label);
    labels.push_str(&format!(",repo:{}", c.r.name));
    let title = format!("mend {suite} red in pass {pass} of round {batch}");
    match w.lib.create_bug(&actor(w), &title, "1", &labels, &body) {
        Ok(id) => {
            w.lc.create_bead_in(&id, &c.r.name);
            let _ = write_atomic(&marker, &format!("{id}\n"));
            bind_mender(w, batch, pass, suite, &id);
            w.out(format!(
                "queue round failed: mender bead {id} filed for {suite} in pass {pass} of {batch}"
            ));
        }
        Err(not_filed) => {
            if let NotFiled::Refused(why) = &not_filed {
                report_refused_filing(w, c, &title, &labels, why);
            }
            let (NotFiled::Refused(why) | NotFiled::Unknown(why)) = &not_filed;
            missed(format!(
                "its item could not be filed: {why}; report the failure again to retry"
            ));
        }
    }
}

/// Writes on the failure's WAITING row why no mender was filed, for the round that waits on it.
fn note_on_row(w: &World, batch: &str, pass: u32, suite: &str, why: &str) {
    row_event(
        w,
        batch,
        pass,
        suite,
        serde_json::json!({"Diagnosis": {"text": why}}),
    );
}

/// No mender is ever filed for this failure: its row is settled, so the round does not wait.
fn settle_without_mender(w: &World, batch: &str, pass: u32, suite: &str, why: &str) {
    let why = format!("{why}; {}", lifecycle::mending::NO_MENDER);
    note_on_row(w, batch, pass, suite, &why);
    row_event(
        w,
        batch,
        pass,
        suite,
        serde_json::json!({"Unsure": {"at": 0}}),
    );
}

fn row_event(w: &World, batch: &str, pass: u32, suite: &str, kind: serde_json::Value) {
    let actor = lifecycle::mending::QUEUE_ACTOR;
    if let Err((rc, e)) =
        w.lc.mending_event(batch, pass, suite, &kind.to_string(), actor)
    {
        w.err(format!(
            "queue: WARNING — {suite} of {batch} does not say why it has no mender (rc={rc}): {e}"
        ));
    }
}

fn bind_mender(w: &World, batch: &str, pass: u32, suite: &str, bead: &str) {
    if let Err((rc, e)) = w.lc.mending_bind(batch, pass, suite, bead) {
        w.err(format!(
            "queue: WARNING — mender bead {bead} was not bound to {suite} of {batch} (rc={rc}): {e}"
        ));
        let why = format!("mender item {bead} was filed but not bound to the failure: {e}");
        note_on_row(w, batch, pass, suite, &why);
    }
}

/// Opens the member's `merge:<id>` row and files its mender bead, once: the marker is the bead's.
fn hold_merge(w: &World, c: &Ctx, kv: &Kv, batch: &str, p: &Pending) {
    let id = &p.member.id;
    let suite = lifecycle::mending::merge_suite(id);
    let members = match spec_members(w, c, batch, std::slice::from_ref(&p.member)) {
        Ok(m) => m,
        Err(e) => {
            w.err(format!("queue round open: WARNING — no merge row or mender bead for {suite} of {batch}: the spec could not name {id}'s current tip: {e}"));
            return;
        }
    };
    if let Err((rc, out)) = w.lc.hold_merge(batch, id, LC_ACTOR) {
        w.err(format!("queue round open: WARNING — no merge row for {id} in {batch} (rc={rc}): {out}; the round waits on no mender for it"));
        return;
    }
    let (Some(repo_path), false) = (c.r.path.as_ref(), c.r.name.is_empty()) else {
        w.err(format!("queue round open: WARNING — no mender bead filed for {suite} of {batch}: the repo has no path or no name"));
        note_on_row(w, batch, 0, &suite, "the repo has no path or no name");
        return;
    };
    let marker = mender_marker(&rounds_dir(c), batch, 0, &suite);
    if marker.exists() {
        return;
    }
    let landed = landed_beads(w, repo_path, &p.member.tip, &p.onto);
    let hunks: Vec<_> = p
        .files
        .iter()
        .map(|f| serde_json::json!({"path": f.path, "reason": f.reason, "quoted": f.quoted}))
        .collect();
    let note = rebase_stale::merge_into::unresolved_note(id, &p.label, &p.files);
    let spec = serde_json::json!({
        "batch": batch,
        "pass": 0,
        "suite": suite,
        "repo": repo_path.display().to_string(),
        "base": kv.get("base").unwrap_or(""),
        "output": note,
        "members": members,
        "merge": {"bead": id, "onto": p.onto, "onto_label": p.label, "onto_beads": landed, "hunks": hunks},
    });
    let spec_path = spec_file(&rounds_dir(c), batch, 0, &suite);
    if let Err(e) = write_atomic(&spec_path, &spec.to_string()) {
        w.err(format!("queue round open: WARNING — no mender bead filed for {suite} of {batch}: the spec could not be written: {e}"));
        note_on_row(
            w,
            batch,
            0,
            &suite,
            &format!("the spec could not be written: {e}"),
        );
        return;
    }
    let body = format!(
        "{id} conflicts with {label} in round {batch} ({repo}) and no mechanical rule resolves it: resolve it as a merge commit on spira/{id} with {onto} as second parent.\n\nspec: {spec}\nBatch: {batch}\nPass: 0\nSuite: {suite}\nThe round holds its first pass until you settle this row or its deadline passes. Record your outcome with `queue round mended|return|unsure {batch} {suite}`.\n\n{note}\n",
        label = p.label,
        repo = c.r.name,
        onto = p.onto,
        spec = spec_path.display(),
    );
    let mut labels = String::new();
    if let Some(scope) = w
        .env
        .config("SPIRA_SCOPE_LABEL")
        .ok()
        .filter(|l| !l.is_empty())
    {
        labels.push_str(&scope);
        labels.push(',');
    }
    labels.push_str(&c.s.verdict.mender_label);
    labels.push_str(&format!(",repo:{}", c.r.name));
    let title = format!(
        "mend {id}'s merge conflict with {} in round {batch}",
        p.label
    );
    match w.lib.create_bug(&actor(w), &title, "1", &labels, &body) {
        Ok(bead) => {
            if let Err(why) = w.lib.record_origin(&actor(w), &bead, id) {
                w.err(format!("queue round open: WARNING — {bead} was filed but not recorded as coming from {id}: {why:?}"));
            }
            w.lc.create_bead_in(&bead, &c.r.name);
            let _ = write_atomic(&marker, &format!("{bead}\n"));
            bind_mender(w, batch, 0, &suite, &bead);
            w.out(format!(
                "queue round open: mender bead {bead} filed for {suite} of {batch}"
            ));
        }
        Err(not_filed) => {
            if let NotFiled::Refused(why) = &not_filed {
                report_refused_filing(w, c, &title, &labels, why);
            }
            w.err(format!("queue round open: WARNING — the mender bead for {suite} of {batch} could not be filed; the row waits out its deadline"));
            let (NotFiled::Refused(why) | NotFiled::Unknown(why)) = &not_filed;
            note_on_row(
                w,
                batch,
                0,
                &suite,
                &format!("its item could not be filed: {why}"),
            );
        }
    }
}

/// The spec's member list: each member at the tip the lifecycle's mending records say it stands
/// at, with the cut tip and the mend that moved it when it moved. `Err` when the lifecycle cannot
/// answer, so a spec never names a cut tip in place of a moved one.
fn spec_members(
    w: &World,
    c: &Ctx,
    batch: &str,
    members: &[Member],
) -> Result<Vec<serde_json::Value>, String> {
    let ids: Vec<String> = members.iter().map(|m| m.id.clone()).collect();
    let moves = w.lc.mend_moves(batch, &ids)?;
    Ok(members
        .iter()
        .map(|m| {
            let stack =
                w.lc.bead_row(&m.id)
                    .map(|r| r.stack.keys().cloned().collect::<Vec<_>>())
                    .unwrap_or_default();
            let mut v = serde_json::json!({"bead": m.id, "tip": m.tip, "stack": stack});
            if let Some(mv) = moves.get(&m.id).filter(|mv| mv.tip != mv.cut) {
                let mender =
                    fs::read_to_string(mender_marker(&rounds_dir(c), batch, mv.pass, &mv.suite))
                        .ok()
                        .map(|b| b.trim().to_string())
                        .filter(|b| !b.is_empty());
                v["tip"] = mv.tip.clone().into();
                v["cut_tip"] = mv.cut.clone().into();
                v["moved_by"] =
                    serde_json::json!({"pass": mv.pass, "suite": mv.suite, "mender": mender});
            }
            v
        })
        .collect())
}

/// The beads whose commits `onto` carries beyond `tip`: each subject word the lifecycle knows as a bead.
fn landed_beads(w: &World, repo: &Path, tip: &str, onto: &str) -> Vec<String> {
    let Some(fork) = w.git.merge_base(repo, tip, onto) else {
        return vec![];
    };
    let mut found: Vec<String> = Vec::new();
    for commit in w
        .git
        .log_range(repo, &format!("{fork}..{onto}"))
        .unwrap_or_default()
        .iter()
        .take(50)
    {
        for word in commit
            .subject
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-'))
        {
            if word.contains('-')
                && word.len() <= 40
                && !found.iter().any(|f| f == word)
                && w.lc.bead_state(word).is_some()
            {
                found.push(word.to_string());
            }
        }
    }
    found
}

const REPO_CONFIG_REFUSALS: [&str; 2] = ["declares no ci_entry", "IMAGE-ABSENT"];

fn repo_config_refusal(output: &str) -> Option<&'static str> {
    REPO_CONFIG_REFUSALS
        .into_iter()
        .find(|m| output.contains(m))
}

/// Close every mender bead filed for a batch that is closing: the failure it was filed for ends
/// with the batch. Idempotent; a close that fails says why and is retried by the next call, and
/// every call also retires the menders of any other batch the lifecycle already holds terminal.
fn mender_marker(dir: &Path, batch: &str, pass: impl std::fmt::Display, suite: &str) -> PathBuf {
    dir.join(format!(
        "{}.mender-{pass}-{}",
        batch.replace('/', "%2F"),
        suite.replace('/', "%2F")
    ))
}

pub(super) fn spec_file(
    dir: &Path,
    batch: &str,
    pass: impl std::fmt::Display,
    suite: &str,
) -> PathBuf {
    dir.join(format!(
        "{}.spec-{pass}-{}.json",
        batch.replace('/', "%2F"),
        suite.replace('/', "%2F")
    ))
}

pub(super) fn retire_menders(w: &World, c: &Ctx, batch: &str, why: &str) {
    retire_marked(w, c, |b| b == batch, why);
    sweep_menders(w, c);
}

/// Sweeps `rounds` for every repository, before the certified round's results are recreated.
fn prune_round_results(w: &World, c: &Ctx, batch: &str) {
    let mut scope = RoundsScope::read(&w.lib.registry(), &mut |repo| {
        Ok(w.lc.open_batches(repo)?.into_iter().map(|b| b.id).collect())
    });
    scope.writing.push(batch.to_string());
    c.s.results_retention.prune_rounds(
        "queue",
        &rounds_dir(c),
        &scope,
        spira_config::vtime::now_epoch(),
    );
}

pub(super) fn sweep_menders(w: &World, c: &Ctx) {
    if let Err((rc, e)) = w.lc.mending_close_ended("concierge") {
        w.err(format!(
            "queue: WARNING — MENDING rows of closed batches were not ended (rc={rc}): {e}"
        ));
    }
    retire_marked(
        w,
        c,
        |b| matches!(w.lc.batch_state(b), Some((s, _)) if super::reconcile::terminal(&s)),
        "batch already closed",
    );
}

fn retire_marked(w: &World, c: &Ctx, ended: impl Fn(&str) -> bool, why: &str) {
    let Ok(rd) = fs::read_dir(rounds_dir(c)) else {
        return;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some((batch, _)) = name.split_once(".mender-") else {
            continue;
        };
        let batch = batch.replace("%2F", "/");
        let batch = batch.as_str();
        let done = e.path().with_file_name(format!("{name}.retired"));
        if name.ends_with(".retired") || done.exists() || !ended(batch) {
            continue;
        }
        let Ok(id) = fs::read_to_string(e.path()) else {
            continue;
        };
        let id = id.trim();
        if id.is_empty() {
            continue;
        }
        retire_filed_mender(w, id, batch, &format!("Batch {batch} closed ({why}); the failure this mender bead was filed for ended with it."), &done);
    }
}

/// Retire one mender bead unless a session holds it or it carries work; `done` marks it retired.
pub(super) fn retire_filed_mender(w: &World, id: &str, batch: &str, reason: &str, done: &Path) {
    if w.lc.bead_row(id).is_some_and(|r| {
        r.holds.iter().any(|h| h == "ask")
            || r.tip.is_some()
            || matches!(r.state.as_str(), "SUBMITTED" | "CERTIFIED")
    }) {
        return;
    }
    match w.lib.bead_retire(id, reason) {
        Ok(()) => {
            let _ = write_atomic(done, "");
            w.out(format!("queue: mender bead {id} retired — {batch}"));
        }
        Err(e) => w.err(format!(
            "queue: WARNING — mender bead {id} of {batch} could not be closed: {e}"
        )),
    }
}

/// A failure settled by hand ends its mender bead without waiting for the batch to close.
pub(super) fn retire_failure_mender(
    w: &World,
    c: &Ctx,
    batch: &str,
    pass: u32,
    suite: &str,
    reason: &str,
) {
    let marker = mender_marker(&rounds_dir(c), batch, pass, suite);
    let done = marker.with_file_name(format!(
        "{}.retired",
        marker.file_name().unwrap_or_default().to_string_lossy()
    ));
    let Ok(id) = fs::read_to_string(&marker) else {
        return;
    };
    let id = id.trim();
    if !id.is_empty() && !done.exists() {
        retire_filed_mender(w, id, batch, reason, &done);
    }
}

/// The note's account of the commits made for `member`, whose red tip is `tip`, by the menders
/// that returned it; `None` when no mender did. A refused `mender move` leaves them on the mender's
/// own branch, so that is read too.
pub(super) fn mender_commits(
    w: &World,
    c: &Ctx,
    path: &Path,
    batch: &str,
    member: &str,
    tip: &str,
) -> Option<String> {
    let rows = match w.lc.mendings(batch) {
        Ok(r) => r,
        Err(e) => {
            w.err(format!(
                "queue: the mender rows of {batch} cannot be read, so {member}'s note lists no mender commit: {e}"
            ));
            return None;
        }
    };
    let returned: Vec<_> = rows
        .iter()
        .filter(|r| {
            r.state == lifecycle::mending::MendingState::Returned
                && r.returned.iter().any(|id| id == member)
        })
        .collect();
    if returned.is_empty() {
        return None;
    }
    let menders = returned.iter().filter_map(|r| {
        let marker = mender_marker(&rounds_dir(c), batch, r.pass, &r.suite);
        let id = fs::read_to_string(marker).ok()?;
        Some(id.trim().to_string()).filter(|id| !id.is_empty())
    });
    let mut lines: Vec<String> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for owner in std::iter::once(member.to_string()).chain(menders) {
        let branch = format!("refs/heads/spira/{owner}");
        if w.git.rev_parse(path, &branch).is_none() {
            continue;
        }
        match w.git.log_range(path, &format!("{tip}..{branch}")) {
            Ok(log) => {
                for commit in log {
                    // A mender's own branch can carry the round's tree: only its mends count there.
                    let mend = owner == member
                        || (commit.subject.contains(batch)
                            && commit.subject.split([':', ' ']).any(|t| t == member));
                    if mend && !seen.contains(&commit.sha) {
                        lines.push(format!("{} (spira/{owner}) {}", commit.sha, commit.subject));
                        seen.push(commit.sha);
                    }
                }
            }
            Err(e) => lines.push(format!("spira/{owner} cannot be read: {e}")),
        }
    }
    Some(if lines.is_empty() {
        "The mender made no commit.".into()
    } else {
        format!("The mender's commits:\n{}", lines.join("\n"))
    })
}

/// Keeps the red evidence of an eject (the failing tests' names, each red suite's first FAIL line,
/// the mender's excerpt) and each red suite's whole `.out` beside it, under the send-back store,
/// which the next pass's wipe of the round's results does not reach, and names where it is kept
/// after the reason's first line.
fn with_kept_evidence(
    w: &World,
    c: &Ctx,
    batch: &str,
    reason: &str,
    suites: &str,
) -> (String, Option<String>) {
    let results = rounds_dir(c).join(format!("{batch}.results"));
    let mut text = format!("{reason}\n");
    let mut outs: Vec<(String, Vec<u8>)> = Vec::new();
    for s in suites.split(',').filter(|s| !s.is_empty()) {
        let fail = suite_output(&results, s, 0)
            .or_else(|| phase_evidence(&results, s, |o| o.to_string()))
            .and_then(|o| {
                if spira_config::ejection::is_fence_red(s) {
                    return Some(spira_config::ejection::fence_failure(&o));
                }
                o.lines()
                    .find(|l| l.contains("FAIL") || l.trim_start().starts_with("not ok"))
                    .map(|l| l.trim().to_string())
            })
            .unwrap_or_else(|| "(no FAIL line in its output)".into());
        text.push_str(&format!("{s}: {fail}\n"));
        if let Some(e) = phase_evidence(&results, s, failure_excerpt) {
            text.push_str(&format!("{e}\n"));
        }
        let stages: Vec<String> = if s == UNIT_RED {
            phase_reds(&results).into_iter().map(|p| p.stage).collect()
        } else {
            vec![s.to_string()]
        };
        for stage in stages {
            if let Some(full) = suite_output(&results, &stage, 0) {
                let name = format!("{stage}.out");
                text.push_str(&format!("{stage}: full output kept as {name}\n"));
                outs.push((name, full.into_bytes()));
            }
        }
    }
    outs.insert(0, ("red-evidence".to_string(), text.into_bytes()));
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let kept = w
        .env
        .config("SPIRA_SENDBACK_KEEP_DAYS")
        .and_then(|d| d.trim().parse::<u32>().map_err(|e| e.to_string()))
        .and_then(|days| {
            spira_config::sendback::keep(&c.s.run, "eject", &outs, days, now, &|| {
                spira_config::sendback::held_by_open_items(&spira_config::ejection::cli)
            })
        })
        .map(|id| {
            let file = spira_config::sendback::root(&c.s.run)
                .join(&id)
                .join("red-evidence");
            (id, file)
        });
    let (line, entry) = match kept {
        Ok((id, p)) => (format!("Red evidence kept at {}.", p.display()), Some(id)),
        Err(e) => (format!("Red evidence not kept: {e}."), None),
    };
    let text = match reason.split_once('\n') {
        Some((first, rest)) => format!("{first}\n{line}\n{rest}"),
        None => format!("{reason}\n{line}"),
    };
    (text, entry)
}

/// For the `unit-tests` step, each red test phase's own output (`<stage>.out`) behind the names
/// of its failed tests; `None` when no phase record in `results` is red.
fn phase_evidence(results: &Path, suite: &str, excerpt: impl Fn(&str) -> String) -> Option<String> {
    if suite != UNIT_RED {
        return None;
    }
    let parts: Vec<String> = phase_reds(results)
        .iter()
        .map(|p| {
            let mut part = String::new();
            for l in &p.long_running {
                part.push_str(&format!("{l}\n"));
            }
            if !p.failed.is_empty() {
                part.push_str(&format!("{} failed: {}\n", p.stage, p.failed.join(", ")));
            }
            if let Some(o) = suite_output(results, &p.stage, 0) {
                part.push_str(&excerpt(&o));
            }
            part
        })
        .filter(|p| !p.trim().is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

fn suite_output(dir: &Path, suite: &str, depth: u32) -> Option<String> {
    let want = format!("{suite}.out");
    for e in fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if p.is_dir() && depth < 2 {
            if let Some(o) = suite_output(&p, suite, depth + 1) {
                return Some(o);
            }
        } else if p.file_name().and_then(|n| n.to_str()) == Some(want.as_str()) {
            return fs::read_to_string(&p).ok();
        }
    }
    None
}

fn pass_verdict(
    w: &World,
    batch: &str,
    repo: Option<&str>,
    verdict: &str,
    red_suites: &str,
    t: Timings,
    reason: &Text,
) -> i32 {
    let why = read_text(w, reason).unwrap_or_default();
    let red: Vec<String> = red_suites
        .split(',')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    if verdict == "incomplete" && why.trim().is_empty() {
        w.err("queue round pass-verdict: --reason is required for an incomplete pass");
        return USAGE;
    }
    if verdict == "red" && red.is_empty() {
        w.err("queue round pass-verdict: --red-suites is required for a red pass");
        return USAGE;
    }
    if red
        .iter()
        .try_for_each(|s| idents(w, "round pass-verdict", &[("suite", s)]))
        .is_err()
    {
        return FAIL;
    }
    let bounded = bounded_text(&why);
    let v = match verdict {
        "green" => Verdict::Green(t, None),
        "red" => Verdict::Red(&red, t, None),
        _ => Verdict::Incomplete(&bounded),
    };
    pass_verb(w, "round pass-verdict", batch, repo, |_, _| {
        pass_verdict_event(w, batch, &v, true)
    })
}

fn warn_unrecorded(w: &World, label: &str, batch: &str, what: &str, r: Result<(), (i32, String)>) {
    if let Err((rc, out)) = r {
        w.err(format!("queue {label}: WARNING — {what} of round {batch} was not recorded on spira-lc (rc={rc}): {out}"));
    }
}

/// The build's seconds as the VM's runner reported them; the rest of the wall is the suites.
fn pass_timings(results: &Path, wall_s: u64) -> Timings {
    let build_s = fs::read_to_string(results.join("runner.meta"))
        .ok()
        .and_then(|t| {
            t.lines().find_map(|l| {
                l.strip_prefix("build_wall_s=")
                    .and_then(|v| v.trim().parse::<u64>().ok())
            })
        })
        .unwrap_or(0);
    Timings {
        build_s,
        suites_s: wall_s.saturating_sub(build_s),
    }
}

const UNRECORDED: &str = "unrecorded";

/// The runner a pass's results name in `runner.place`; a results dir without it reads as
/// `unrecorded`, never as absent.
fn pass_runner(results: &Path) -> Runner {
    let text = fs::read_to_string(results.join("runner.place")).unwrap_or_default();
    let get = |k: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(k)?.strip_prefix('='))
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    match get("place") {
        Some(place) => Runner {
            place,
            why: get("why").unwrap_or_else(|| "the pass recorded no placement decision".into()),
            changed: None,
        },
        None => Runner {
            place: UNRECORDED.into(),
            why: "the pass left no runner.place".into(),
            changed: None,
        },
    }
}

/// [`pass_runner`], naming the move when the round's previous pass ran on another runner.
fn pass_runner_in_round(w: &World, batch: &str, results: &Path) -> Runner {
    let mut r = pass_runner(results);
    let now = w.lc.batch_pass(batch).map(|(n, _)| n);
    let prev = now.and_then(|now| {
        w.lc.batch_passes(batch)
            .into_iter()
            .filter(|p| p["n"].as_u64().is_some_and(|n| (n as u32) < now))
            .max_by_key(|p| p["n"].as_u64())
            .and_then(|p| p["runner"]["place"].as_str().map(str::to_string))
    });
    r.changed = prev
        .filter(|p| *p != r.place && p != UNRECORDED && r.place != UNRECORDED)
        .map(|p| format!("{p}->{}", r.place));
    r
}

fn runner_words(r: &Runner) -> String {
    let moved = r
        .changed
        .as_ref()
        .map(|c| format!(" runner_changed={c}"))
        .unwrap_or_default();
    format!(" runner={} ({}){moved}", r.place, r.why)
}

pub(super) fn local_ctx(w: &World, label: &str, repo: Option<&str>) -> Result<(Ctx, PathBuf), i32> {
    let c = resolve(w, label, repo)?;
    let path = repo_path(w, label, &c)?;
    if c.r.mode != LandMode::QueueLocal {
        w.err(format!(
            "queue {label}: repo is not in queue.local mode (mode={}) — a queue.forge round is a batch PR (open-batch, verdict)",
            c.r.mode.as_str()
        ));
        return Err(FAIL);
    }
    Ok((c, path))
}

/// The queue lock, with every record of an ended round swept away under it.
pub(super) fn lock(w: &World, label: &str, c: &Ctx) -> Result<Option<Guard>, i32> {
    lock_sparing(w, label, c, None)
}

/// [`lock`], leaving the record of `spare` in place even if its round has ended.
fn lock_sparing(
    w: &World,
    label: &str,
    c: &Ctx,
    spare: Option<&str>,
) -> Result<Option<Guard>, i32> {
    let g = if lock_held_by_caller(w) {
        None
    } else {
        take_lock(w, label, c, "")?
    };
    sweep(w, c, spare);
    if c.r.mode == LandMode::QueueLocal {
        if let Err(e) = remove_ended_certify_locks(w, c) {
            w.err(format!(
                "queue {label}: cannot tell which certify locks are of ended rounds: {e} — the rest are kept"
            ));
        }
    }
    Ok(g)
}

/// The record of the batch a mender reports on: the open round of a queue.local repo, or the open
/// batch PR of a queue.forge one.
pub(super) fn load_failed_batch(w: &World, label: &str, c: &Ctx, batch: &str) -> Result<Kv, i32> {
    if c.r.mode == LandMode::QueueLocal {
        return load(w, label, c, batch);
    }
    match super::forge_batch::read(w, c) {
        Ok(Some(o)) if o.kv.get("batch_id") == Some(batch) => Ok(o.kv),
        Ok(_) => load(w, label, c, batch),
        Err(e) => {
            w.err(format!("queue {label}: cannot tell whether {batch} is {}'s open batch: {e} — refused, nothing changed", c.r.name));
            Err(FAIL)
        }
    }
}

/// A queue.forge batch's red suites get the Failed event and mender bead a queue.local round's do.
/// The mender beads of the red suites, named by their markers; empty when any suite has none.
pub(super) fn raise_forge_reds(
    w: &World,
    c: &Ctx,
    kv: &Kv,
    suites_csv: &str,
    red: &super::verdict::ForgeRed,
) -> Vec<String> {
    let Some(batch) = kv.get("batch_id").filter(|b| !b.is_empty()) else {
        return Vec::new();
    };
    let mut beads = Vec::new();
    for suite in suites_csv.split(',').filter(|s| !s.is_empty()) {
        if super::verdict::verdict_idents(w, c, &[("suite", suite)]).is_err() {
            return Vec::new();
        }
        let marker = || {
            let pass = w.lc.batch_pass(batch).map_or(0, |p| p.0);
            mender_marker(&rounds_dir(c), batch, pass, suite)
        };
        if !marker().exists() {
            let sent = send_failed(w, batch, kv.get("head").unwrap_or(""), suite);
            match sent {
                Ok(()) => call_mender(w, c, kv, batch, suite, "", Some(red)),
                Err((rc, e)) => w.err(format!("verdict {}: WARNING — no mender for {suite} of {batch}: the Failed event was refused (rc={rc}): {e}", c.r.name)),
            }
        }
        match std::fs::read_to_string(marker()) {
            Ok(id) if !id.trim().is_empty() => beads.push(id.trim().to_string()),
            _ => return Vec::new(),
        }
    }
    beads
}

/// The open rounds of the repo, oldest first: the control store's when the batch machine is on
/// it, the round files' until then. Err: the store could not say.
pub(crate) fn live_records(w: &World, c: &Ctx) -> Result<Vec<Kv>, String> {
    if w.lc.rounds_door().is_none() {
        return Ok(round_files::live_records(w, c, round_files::keep)
            .into_iter()
            .map(|(_, kv)| kv)
            .collect());
    }
    // A queue.forge repo's batches are batch PRs, not rounds.
    if c.r.mode != LandMode::QueueLocal {
        return Ok(Vec::new());
    }
    Ok(w.lc
        .open_batches(&c.r.name)?
        .into_iter()
        .filter(|b| ended(&b.kv).is_none())
        .map(|b| b.kv)
        .collect())
}

/// Why the queue ended round `kv` while the lifecycle had not (its abandon or its landing
/// record was refused); `None` while the queue holds it open. Such a round is no reader's open
/// round: it counts toward no limit and is no round's parent.
fn ended(kv: &Kv) -> Option<&str> {
    kv.get(ENDED).filter(|e| !e.is_empty())
}

const ENDED: &str = "ended";

/// The rounds of the repo the queue has ended and the lifecycle has not, oldest first; none
/// with the round files, which the queue removes.
fn ended_rounds(w: &World, c: &Ctx) -> Result<Vec<BatchRecord>, String> {
    if w.lc.rounds_door().is_none() || c.r.mode != LandMode::QueueLocal {
        return Ok(Vec::new());
    }
    Ok(w.lc
        .open_batches(&c.r.name)?
        .into_iter()
        .filter(|b| ended(&b.kv).is_some())
        .collect())
}

/// Names each round the queue ended that the lifecycle still holds, so it is never silently
/// open on one side and gone on the other.
fn report_ended(w: &World, label: &str, c: &Ctx) {
    match ended_rounds(w, c) {
        Ok(all) => {
            for b in all {
                w.err(format!("queue {label}: round {} ended ({}) but spira-lc holds it {} — it is not open; round open and round land retry recording its end", b.id, ended(&b.kv).unwrap_or(""), b.state));
            }
        }
        Err(e) => w.err(format!(
            "queue {label}: cannot tell which ended rounds spira-lc still holds for {}: {e}",
            c.r.name
        )),
    }
}

/// Retries the lifecycle end of each round the queue ended without one: an abandon refused for
/// an emptied round is asked again. A landing is recorded by [`reconcile_unrecorded`].
fn reconcile_ended(w: &World, c: &Ctx) {
    let all = match ended_rounds(w, c) {
        Ok(all) => all,
        Err(e) => {
            w.err(format!(
                "queue: cannot tell which ended rounds spira-lc still holds for {}: {e}",
                c.r.name
            ));
            return;
        }
    };
    for b in all.iter().filter(|b| ended(&b.kv) != Some(END_LANDED)) {
        let cause = ended(&b.kv).unwrap_or("");
        match lc_abandon(
            w,
            &b.id,
            LC_ACTOR,
            &bounded_text(&format!("round ended: {cause}")),
        ) {
            Ok(()) => {
                crate::lock::remove_certify_lock(&c.s.queue_dir, &c.r.name, &b.id);
                w.out(format!(
                    "queue: round {} ended ({cause}) with its abandon refused — abandoned now",
                    b.id
                ));
            }
            Err((rc, out)) => w.err(format!(
                "queue: WARNING — the abandon of the ended round {} is still refused (rc={rc}): {}",
                b.id,
                one_line(&out)
            )),
        }
    }
}

const END_LANDED: &str = "landed";

/// Round `batch`'s record while it is open; `Ok(None)` once it has ended or never was.
pub(super) fn record_of(w: &World, c: &Ctx, batch: &str) -> Result<Option<Kv>, String> {
    if w.lc.rounds_door().is_none() {
        return Ok(round_files::record_of(w, c, batch).map(|(_, kv)| kv));
    }
    Ok(w.lc
        .batch(&c.r.name, batch)?
        .filter(|b| !b.is_terminal() && ended(&b.kv).is_none())
        .map(|b| b.kv))
}

/// The record of a round the lifecycle has already abandoned, for the verb that finishes
/// closing it. Err: the store could not say.
fn abandoned_record(w: &World, c: &Ctx, batch: &str) -> Result<Option<Kv>, String> {
    if !batch_abandoned(w, batch) {
        return Ok(None);
    }
    if w.lc.rounds_door().is_none() {
        return Ok(round_files::ended_record(w, c, batch));
    }
    Ok(w.lc.batch(&c.r.name, batch)?.map(|b| b.kv))
}

pub(super) fn save_record(w: &World, c: &Ctx, kv: &Kv) -> Result<(), String> {
    if w.lc.rounds_door().is_none() {
        return round_files::save_record(w, c, kv);
    }
    w.lc.save_batch(&c.r.name, kv)
}

/// Round `batch` answers no reader from here on, ended for `cause`. On the store the machine's
/// terminal state says so; when the lifecycle refused that end, the record says it instead
/// ([`ended`]) until a retry records it. The round files are removed. The caller holds the
/// queue lock. Err: the end could not be written, and the round still reads as open.
pub(super) fn drop_record(w: &World, c: &Ctx, batch: &str, cause: &str) -> Result<(), String> {
    if w.lc.rounds_door().is_none() {
        round_files::drop_record(w, c, batch);
        return Ok(());
    }
    // A queue.forge repo's batches are batch PRs, not rounds.
    if c.r.mode != LandMode::QueueLocal {
        return Ok(());
    }
    let Some(b) = w.lc.batch(&c.r.name, batch)? else {
        return Ok(());
    };
    // The first end recorded stands: a landed round is never re-marked abandoned.
    if b.is_terminal() || ended(&b.kv).is_some() {
        return Ok(());
    }
    let mut kv = b.kv;
    set(&mut kv, ENDED, cause);
    set(&mut kv, "ended_at", &w.clock.now().to_string());
    w.lc.save_batch(&c.r.name, &kv)
}

/// [`drop_record`], its failure named on stderr.
fn drop_or_warn(w: &World, label: &str, c: &Ctx, batch: &str, cause: &str) {
    if let Err(e) = drop_record(w, c, batch, cause) {
        w.err(format!("queue {label}: ALARM: round {batch} ended ({cause}) but its end could not be recorded: {e} — it still reads as open"));
    }
}

/// Closes out the rounds that ended without a verb closing them (worktree, running marker), but
/// `spare`'s. The caller holds the queue lock.
fn sweep(w: &World, c: &Ctx, spare: Option<&str>) {
    if w.lc.rounds_door().is_none() {
        return round_files::sweep(w, c, spare);
    }
    let Ok(open) = w.lc.open_batches(&c.r.name) else {
        return;
    };
    let mut kept: Vec<&BatchRecord> = open.iter().collect();
    let spared;
    if let Some(id) = spare.filter(|id| !open.iter().any(|b| b.id == *id)) {
        let Ok(found) = w.lc.batch(&c.r.name, id) else {
            return;
        };
        spared = found;
        kept.extend(spared.iter());
    }
    let held: Vec<PathBuf> = kept.iter().map(|b| worktree_of(&b.kv)).collect();
    let mut marked: Vec<String> = fs::read_dir(rounds_dir(c))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            name.strip_suffix(".running").map(str::to_string)
        })
        .filter(|id| Some(id.as_str()) != spare && !open.iter().any(|b| b.id == *id))
        .collect();
    marked.sort();
    for id in &marked {
        let Ok(found) = w.lc.batch(&c.r.name, id) else {
            return;
        };
        let Some(b) = found.filter(|b| b.is_terminal()) else {
            continue;
        };
        let wt = worktree_of(&b.kv);
        let has_tree = !wt.as_os_str().is_empty() && wt.exists();
        let own_tree = has_tree && !held.contains(&wt);
        if let Err(e) = w.scripts.stop_round_legs(&c.r.name, &b.id) {
            w.err(format!(
                "queue sweep: round {} ended but a leg still runs ({e}) — its tree is kept",
                b.id
            ));
            continue;
        }
        if let (Some(repo), true) = (&c.r.path, own_tree) {
            w.git.worktree_remove(repo, &wt);
        }
        finish(
            w,
            c,
            &b.id,
            End::Abandoned("swept"),
            &format!("ended: {} on the lifecycle; record swept", b.state),
        );
        let kind = if b.state == "LANDED" {
            "land"
        } else {
            "abandon"
        };
        round_closed(
            w,
            &c.s.run,
            kind,
            &c.r.name,
            &b.id,
            HOUSEKEEPING,
            &format!("swept: {} on the lifecycle", b.state),
        );
    }
    let Some(repo) = &c.r.path else {
        return;
    };
    for b in open
        .iter()
        .filter(|b| ended(&b.kv).is_none() && Some(b.id.as_str()) != spare)
    {
        let wt = worktree_of(&b.kv);
        if wt.as_os_str().is_empty() || running_marker(c, &b.id).exists() || wt.exists() {
            continue;
        }
        close_abandoned(
            w,
            HOUSEKEEPING,
            "sweep",
            c,
            repo,
            &b.kv,
            "the round's worktree is missing, so it cannot certify",
            "worktree-missing",
        );
    }
}

pub(super) fn load(w: &World, label: &str, c: &Ctx, batch: &str) -> Result<Kv, i32> {
    let live = live_records(w, c).map_err(|e| {
        w.err(format!(
            "queue {label}: cannot tell which rounds are open for {}: {e}",
            c.r.name
        ));
        FAIL
    })?;
    if let Some(kv) = live.iter().find(|kv| kv.get("batch_id") == Some(batch)) {
        return Ok(kv.clone());
    }
    let open: Vec<String> = live
        .iter()
        .map(|kv| kv.get("batch_id").unwrap_or("?").to_string())
        .collect();
    match open.as_slice() {
        [] => w.err(format!("queue {label}: no open round for {}", c.r.name)),
        [one] => w.err(format!(
            "queue {label}: the open round for {} is {one}, not {batch}",
            c.r.name
        )),
        many => w.err(format!(
            "queue {label}: the open rounds for {} are {}, not {batch}",
            c.r.name,
            many.join(" ")
        )),
    }
    Err(FAIL)
}

/// The queue's fields of a round on their way to the store with the lifecycle step they
/// accompany, so they commit in that step's txn. With the round files, or when no step carried
/// them (it was refused, or none was sent), [`Ride::save_rest`] writes them on their own.
pub(super) struct Ride<'a> {
    kv: Option<&'a Kv>,
    carried: Cell<bool>,
}

impl<'a> Ride<'a> {
    /// No fields: the step carries what the round already holds.
    pub(super) fn none() -> Self {
        Ride {
            kv: None,
            carried: Cell::new(false),
        }
    }

    pub(super) fn with(w: &World, kv: &'a Kv) -> Self {
        Ride {
            kv: w.lc.rounds_door().is_some().then_some(kv),
            carried: Cell::new(false),
        }
    }

    /// What a step is sent with: `--round` on the store, nothing with the round files.
    pub(super) fn fields(&self) -> Option<&'a Kv> {
        self.kv
    }

    /// `sent`, the answer to a step sent with [`Ride::fields`], recorded.
    pub(super) fn sent<T, E>(&self, sent: Result<T, E>) -> Result<T, E> {
        if sent.is_ok() && self.kv.is_some() {
            self.carried.set(true);
        }
        sent
    }

    /// Writes `kv`'s fields unless a step already committed them.
    pub(super) fn save_rest(&self, w: &World, label: &str, c: &Ctx, kv: &Kv) -> Result<(), i32> {
        if self.carried.get() {
            return Ok(());
        }
        save(w, label, c, kv)
    }
}

fn save(w: &World, label: &str, c: &Ctx, kv: &Kv) -> Result<(), i32> {
    save_record(w, c, kv).map_err(|e| {
        w.err(format!("queue {label}: cannot write the round record: {e}"));
        FAIL
    })
}

pub(super) fn set(kv: &mut Kv, k: &str, v: &str) {
    kv.remove(k);
    kv.push(k, v);
}

pub(super) fn phase_of(w: &World, batch: &str) -> String {
    match w.lc.batch_state(batch) {
        Some((s, _)) => match s.as_str() {
            "OPEN" => "opened".into(),
            "CI_RUNNING" => "certifying".into(),
            other => other.to_lowercase(),
        },
        None => "?".into(),
    }
}

pub(super) fn rounds_dir(c: &Ctx) -> PathBuf {
    c.s.run.join("rounds")
}

pub(super) fn handle_of(c: &Ctx, batch: &str) -> PathBuf {
    rounds_dir(c).join(format!("{batch}.pass"))
}

fn running_marker(c: &Ctx, batch: &str) -> PathBuf {
    rounds_dir(c).join(format!("{batch}.running"))
}

pub(super) fn mark_running(c: &Ctx, batch: &str) {
    let _ = fs::create_dir_all(rounds_dir(c));
    let _ = fs::write(running_marker(c, batch), "");
}

/// Why a round ended: the cause of its `.result` line. The kinds are a closed set; a word a
/// kind carries is reduced to one token, so the line's second field always parses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End<'a> {
    Landed,
    DeployFault,
    Red(&'a str),
    Fault(&'a str),
    Held(&'a str),
    Abandoned(&'a str),
}

/// The cause kinds, each as it opens the cause field.
pub const END_KINDS: [&str; 6] = [
    "landed",
    "deploy-fault",
    "red:",
    "fault:",
    "held:",
    "abandoned:",
];

/// A word reduced to one lower-case token of `[a-z0-9._-]`; empty becomes `unspecified`.
pub fn cause_word(w: &str) -> String {
    let t: String = w
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '-'
            }
        })
        .take(40)
        .collect();
    let t = t.trim_matches('-').to_string();
    if t.is_empty() {
        "unspecified".into()
    } else {
        t
    }
}

impl End<'_> {
    pub fn cause(&self) -> String {
        let with = |kind: &str, w: &str| format!("{kind}:{}", cause_word(w));
        match self {
            End::Landed => "landed".into(),
            End::DeployFault => "deploy-fault".into(),
            End::Red(step) => with("red", step),
            End::Fault(why) => with("fault", why),
            End::Held(by) => with("held", by),
            End::Abandoned(why) => with("abandoned", why),
        }
    }
}

/// Appends `<UTC ISO-8601> <cause> <detail>` to `rounds/<batch>.result`, the stamp from the world's clock.
pub(super) fn finish(w: &World, c: &Ctx, batch: &str, end: End, detail: &str) {
    use std::io::Write;
    let dir = rounds_dir(c);
    let _ = fs::create_dir_all(&dir);
    if let Ok(mut f) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(format!("{batch}.result")))
    {
        let _ = writeln!(
            f,
            "{} {} {}",
            tsd::iso_utc(w.clock.now()),
            end.cause(),
            one_line(detail)
        );
    }
    let _ = fs::remove_file(running_marker(c, batch));
}

/// Removes each unheld certify lock whose batch spira-lc reports terminal or has no record of,
/// answering (removed, kept). The flock is probed only for such a batch: a probe holds the lock
/// for an instant, and a live round's certify would read that as busy.
fn remove_ended_certify_locks(w: &World, c: &Ctx) -> Result<(usize, usize), String> {
    let (dir, repo) = (&c.s.queue_dir, &c.r.name);
    let (mut removed, mut kept) = (0, 0);
    for batch in crate::lock::certify_lock_batches(dir, repo) {
        let ended =
            w.lc.batch_state_checked(&batch)?
                .is_none_or(|s| super::reconcile::terminal(&s));
        if ended
            && !crate::lock::certify_held(dir, repo, &batch)
            && crate::lock::remove_certify_lock(dir, repo, &batch)
        {
            removed += 1;
        } else {
            kept += 1;
        }
    }
    Ok((removed, kept))
}

/// `round sweep-locks`: [`remove_ended_certify_locks`] for one repository or all of them.
fn sweep_locks(w: &World, repo: Option<&str>, all: bool) -> i32 {
    let label = "round sweep-locks";
    let names = if all {
        match w.lib.repos() {
            Ok(n) => n,
            Err(e) => {
                w.err(format!(
                    "queue {label}: cannot list the registered repositories: {e}"
                ));
                return FAIL;
            }
        }
    } else {
        vec![repo.map(str::to_string).unwrap_or_default()]
    };
    if require_lc(w, label).is_err() {
        return FAIL;
    }
    let mut rc = OK;
    for name in names {
        let repo = Some(name.as_str()).filter(|n| !n.is_empty());
        if all && resolve(w, label, repo).is_ok_and(|c| c.r.mode != LandMode::QueueLocal) {
            continue;
        }
        let Ok((c, _)) = local_ctx(w, label, repo) else {
            rc = FAIL;
            continue;
        };
        let (removed, kept) = match remove_ended_certify_locks(w, &c) {
            Ok(n) => n,
            Err(e) => {
                w.err(format!(
                    "queue {label}: {}: cannot tell which certify locks are of ended rounds: {e} — the rest are kept",
                    c.r.name
                ));
                rc = FAIL;
                continue;
            }
        };
        w.out(format!(
            "queue {label}: {}: removed {removed} certify lock(s) of ended rounds, kept {kept}",
            c.r.name
        ));
    }
    rc
}

pub(super) fn csv(ms: &[Member]) -> String {
    ms.iter().map(Member::render).collect::<Vec<_>>().join(",")
}

pub(super) fn worktree_of(kv: &Kv) -> PathBuf {
    PathBuf::from(kv.get("worktree").unwrap_or(""))
}

/// Removes `ending`'s worktree `wt` unless a round still open on the repo records the same path:
/// rounds share a path (`.round-<repo>` by default, the batcher's one tree), and an ended round's
/// tree is then the live round's. When the open rounds cannot be read the tree stays.
fn remove_unheld_tree(w: &World, c: &Ctx, path: &Path, wt: &Path, ending: &str) {
    let held = live_records(w, c).map(|open| {
        open.iter()
            .filter(|kv| kv.get("batch_id") != Some(ending))
            .map(worktree_of)
            .collect::<Vec<_>>()
    });
    match held {
        Ok(held) if !held.iter().any(|h| h == wt) => match w.scripts.stop_round_legs(&c.r.name, ending) {
            Ok(stopped) => {
                if !stopped.is_empty() {
                    w.out(format!("queue: round {ending} ended; stopped {} still working in {}", stopped.join(", "), wt.display()));
                }
                w.git.worktree_remove(path, wt)
            }
            Err(e) => w.err(format!(
                "queue: round {ending} ended; its worktree {} is kept — {e}",
                wt.display()
            )),
        },
        Ok(_) => w.out(format!(
            "queue: round {ending} ended; its worktree {} is kept — an open round stands in it",
            wt.display()
        )),
        Err(e) => w.err(format!(
            "queue: round {ending} ended; its worktree {} is kept — the open rounds cannot be read: {e}",
            wt.display()
        )),
    }
}

/// The round's tree rebuilt from `base_sha` with `members` merged in order, in `wt`. A
/// member that no longer merges leaves `wt` as it was (at `fallback`) and is the Err.
pub(super) fn merge_member(w: &World, c: &Ctx, wt: &Path, id: &str, tip: &str) -> bool {
    w.git.merge_no_ff(
        wt,
        &w.lib.land_subject(id),
        tip,
        &c.s.git_name,
        &c.s.git_email,
    )
}

pub(super) enum Resolution {
    Resolved {
        tip: String,
        files: Vec<rebase_stale::merge_into::FileProof>,
    },
    Unresolved(Vec<rebase_stale::resolve::ConflictFile>),
}

/// Merges `onto` into `m`'s certified tip by the mechanical rules, in a scratch worktree: no
/// branch moves and nothing is said on the bead until [`settle_resolution`].
pub(super) fn resolve_member(
    w: &World,
    c: &Ctx,
    path: &Path,
    m: &Member,
    onto: &str,
    onto_label: &str,
    batch: &str,
) -> Resolution {
    let scratch =
        c.s.run
            .join("worktree")
            .join(format!(".resolve-{}", c.r.name));
    let job = crate::ports::ResolveJob {
        id: m.id.clone(),
        certified_tip: m.tip.clone(),
        onto: onto.to_string(),
        onto_label: onto_label.to_string(),
        batch: batch.to_string(),
    };
    match w
        .git
        .resolve_into(path, &scratch, &job, &c.s.git_name, &c.s.git_email)
    {
        rebase_stale::merge_into::Outcome::Unresolved(files) => Resolution::Unresolved(files),
        rebase_stale::merge_into::Outcome::Resolved(r) => Resolution::Resolved {
            tip: r.tip,
            files: r.files,
        },
    }
}

/// A resolution the round is going to keep: the member's branch follows to it and the bead
/// carries the proof, one note per file.
pub(super) struct Resolved {
    pub id: String,
    pub from: String,
    pub tip: String,
    pub label: String,
    pub files: Vec<rebase_stale::merge_into::FileProof>,
}

/// A member whose conflict the rules left: it stays in the round at its certified tip, out of the
/// tree, until the `merge:<id>` row's mender settles.
pub(super) struct Pending {
    pub member: Member,
    pub onto: String,
    pub label: String,
    pub files: Vec<rebase_stale::resolve::ConflictFile>,
}

pub(super) fn settle_resolution(
    w: &World,
    c: &Ctx,
    path: &Path,
    r: &Resolved,
) -> Result<(), String> {
    let status = |b: &str| match w.lc.bead_state(b) {
        Some((s, _)) => rebase_stale::seam::BeadStatus::Known(s),
        None => rebase_stale::seam::BeadStatus::Unreachable,
    };
    super::saying(
        w,
        &c.r.name,
        path,
        &format!("refs/heads/spira/{}", r.id),
        || {
            w.git
                .move_branch(path, &c.s.run, &r.id, &r.from, &r.tip, "", &status)
        },
    )?;
    for f in &r.files {
        w.lib.comment(
            &r.id,
            &rebase_stale::merge_into::proof_note(&r.id, &r.label, f),
        );
    }
    Ok(())
}

pub(super) fn assemble(
    w: &World,
    c: &Ctx,
    path: &Path,
    wt: &Path,
    base_sha: &str,
    members: &[Member],
    fallback: &str,
) -> Result<String, String> {
    if let Err(e) = w.git.worktree_reset(path, wt, base_sha) {
        let _ = w.git.worktree_reset(path, wt, fallback);
        return Err(format!("cannot create the round worktree: {e}"));
    }
    for m in members {
        if !merge_member(w, c, wt, &m.id, &m.tip) {
            w.git.merge_abort(wt);
            let onto = w
                .git
                .rev_parse(wt, "HEAD")
                .unwrap_or_else(|| base_sha.to_string());
            let resolved = matches!(
                resolve_member(w, c, path, m, &onto, "the round", "reassembly"),
                Resolution::Resolved { tip, .. } if merge_member(w, c, wt, &m.id, &tip)
            );
            if !resolved {
                w.git.merge_abort(wt);
                let _ = w.git.worktree_reset(path, wt, fallback);
                return Err(format!("{} no longer merges onto the round", m.id));
            }
        }
    }
    w.git
        .rev_parse(wt, "HEAD")
        .ok_or_else(|| "the round worktree has no HEAD".to_string())
}

const RED_TIPS: &str = spira_config::red_tip_record::BATCH_RED_FILE;

/// Whether `id` at exactly `tip` was already ejected red from a batch: only a new tip may rejoin.
pub(super) fn batch_red_at(c: &Ctx, id: &str, tip: &str) -> bool {
    spira_config::red_tip_record::batch_red_at(&c.s.queue_dir, &c.r.name, id, tip)
}

pub(super) fn record_batch_red(c: &Ctx, id: &str, tip: &str) -> std::io::Result<()> {
    let path = c.queue_file(RED_TIPS);
    let mut text = fs::read_to_string(&path).unwrap_or_default();
    text.push_str(&format!("{id} {tip}\n"));
    records::write_atomic(&path, &text).map_err(std::io::Error::other)
}

pub(super) fn forget_batch_red(c: &Ctx, id: &str, tip: &str) -> std::io::Result<()> {
    let path = c.queue_file(RED_TIPS);
    let Ok(text) = fs::read_to_string(&path) else {
        return Ok(());
    };
    let kept: String = text
        .lines()
        .filter(|l| {
            !l.split_once(' ').is_some_and(|(i, t)| {
                i == id && !t.is_empty() && (tip.starts_with(t) || t.starts_with(tip))
            })
        })
        .map(|l| format!("{l}\n"))
        .collect();
    records::write_atomic(&path, &kept).map_err(std::io::Error::other)
}

/// The testenv tag inputs `tip` changes against `base`.
fn tag_inputs_touched(w: &World, repo: &Path, base: &str, tip: &str) -> Vec<String> {
    let from = w
        .git
        .merge_base(repo, base, tip)
        .unwrap_or_else(|| base.to_string());
    w.git
        .numstat(repo, &from, tip)
        .unwrap_or_default()
        .into_iter()
        .map(|(p, ..)| p)
        .filter(|p| spira_config::recipe::touches_tag_input(std::slice::from_ref(p)))
        .collect()
}

/// The image `head`, the round as assembled, needs when a member of it changes a tag input and
/// nothing holds it: every such member is skipped with the tag, `head` to build it from, and
/// `of`, the unlanded members whose changes make that image up. No round builds one. An image
/// that cannot be named leaves members out of this cut ([`image_unknown`]).
fn image_absent(
    w: &World,
    at: (&str, &Path),
    base: &str,
    head: &str,
    changers: &[&Member],
    of: &[String],
) -> Vec<Skip> {
    let (tag, executor) = match image_at(w, at, head, true) {
        Ok(None) => return Vec::new(),
        Ok(Some(absent)) => absent,
        Err(e) => return image_unknown(w, at, base, (head, &e), changers, of),
    };
    let with = if of.len() > 1 {
        format!(" for {} together", of.join(", "))
    } else {
        String::new()
    };
    changers
        .iter()
        .map(|m| {
            let id = &m.id;
            let why = match &executor {
                Some(ex) => format!(
                    "{id}: the round's head {head} needs testenv image localhost/spira-testenv:{tag}{with}, which round executor {ex} does not hold, and no round builds one — not admitted; it is readmitted once the executor holds the image"
                ),
                None => format!(
                    "{id}: the round's head {head} needs testenv image localhost/spira-testenv:{tag}{with}, which this host's container store does not hold, and no round builds one — not admitted; build it from a checkout of {head}, the merged tree, with `{}`",
                    spira_config::recipe::HAND_BUILD
                ),
            };
            Skip {
                image: Some(ImageNeed {
                    tag: tag.clone(),
                    rev: head.to_string(),
                    of: of.to_vec(),
                }),
                executor: executor.clone(),
                ..skip(id, "image-absent", why)
            }
        })
        .collect()
}

/// Who is left out of this cut when `head`'s image cannot be named: the members whose own image,
/// merged onto `base`, cannot be either; when each can and only their joint one cannot, all but
/// the first, which is then tried alone.
fn image_unknown(
    w: &World,
    at: (&str, &Path),
    base: &str,
    (head, joint): (&str, &str),
    changers: &[&Member],
    of: &[String],
) -> Vec<Skip> {
    let left = |id: &str, rev: &str, e: &str| {
        Skip {
        again: true,
        ..skip(
            id,
            "image-unknown",
            format!(
                "{id}: which testenv image {rev} needs cannot be found out ({}) — left out of this cut; the next one asks again",
                e.lines().collect::<Vec<_>>().join(" | ")
            ),
        )
    }
    };
    if of.len() > 1 {
        let own: Vec<Skip> = changers
            .iter()
            .filter_map(|m| {
                let rev = merged_onto(w, at.1, base, &m.tip);
                let e = image_at(w, at, &rev, true).err()?;
                Some(left(&m.id, &rev, &e))
            })
            .collect();
        if !own.is_empty() {
            return own;
        }
    }
    let kept = usize::from(of.len() > 1 && of.len() == changers.len());
    changers
        .iter()
        .skip(kept)
        .map(|m| left(&m.id, head, joint))
        .collect()
}

/// `tip` merged onto `base`, or `tip` itself when it already holds `base` or cannot be merged.
fn merged_onto(w: &World, repo: &Path, base: &str, tip: &str) -> String {
    let merged = if w.git.is_ancestor(repo, base, tip) {
        None
    } else {
        w.git.merged_tree(repo, base, tip)
    };
    merged.unwrap_or_else(|| tip.to_string())
}

/// The tag of the testenv image `tip`, merged onto `base`, needs when it changes a tag input and
/// the place `name`'s rounds run lacks it, as [`image_at`] answers; an unreadable check is
/// reported under `verb` and answers `None`.
pub(super) fn absent_image_tag(
    w: &World,
    (name, repo): (&str, &Path),
    base: &str,
    id: &str,
    tip: &str,
    verb: &str,
    unreadable_rule: &str,
) -> Option<(String, Option<String>)> {
    if tag_inputs_touched(w, repo, base, tip).is_empty() {
        return None;
    }
    let rev = merged_onto(w, repo, base, tip);
    image_at(w, (name, repo), &rev, false).unwrap_or_else(|e| {
        w.err(format!(
            "{verb}: cannot check {id}'s testenv image ({e}) — {unreadable_rule}"
        ));
        None
    })
}

/// The tag of the testenv image `rev` needs when the place `name`'s rounds run lacks it, and the
/// round executor that lacks it when the repository names one; `Err` is why nobody can say.
/// `build` lets the check compile the `testenv` that names it, which takes minutes.
fn image_at(
    w: &World,
    (name, repo): (&str, &Path),
    rev: &str,
    build: bool,
) -> Result<Option<(String, Option<String>)>, String> {
    match w.scripts.image_check(name, repo, rev, build) {
        ImageCheck::Present => Ok(None),
        ImageCheck::Absent(tag) => Ok(Some((tag, None))),
        ImageCheck::ExecutorAbsent { tag, executor } => Ok(Some((tag, Some(executor)))),
        ImageCheck::Unreadable(e) => Err(e),
    }
}

/// The image an `image-absent` skip needs: its tag, the commit to build it from, and the unlanded
/// members whose changes make it up.
pub struct ImageNeed {
    pub tag: String,
    pub rev: String,
    pub of: Vec<String>,
}

/// One named member `round open` did not admit: its id, the kind of refusal (a word a caller
/// acts on, law-a-matcher-reads-code-not-prose) and the operator's line.
pub struct Skip {
    pub id: String,
    pub kind: &'static str,
    pub image: Option<ImageNeed>,
    /// The round executor that lacks the image, when the repository names one.
    pub executor: Option<String>,
    /// Out of this cut only: what refused it may pass with its tip and the base unchanged.
    pub again: bool,
    pub why: String,
}

fn skip(id: &str, kind: &'static str, why: String) -> Skip {
    Skip {
        id: id.to_string(),
        kind,
        image: None,
        executor: None,
        again: false,
        why,
    }
}

/// The typed record a refused open prints on stdout for each member it did not admit, one per
/// line: `refused=<id> kind=<kind> [image=<tag> rev=<sha> of=<ids>] [executor=<adapter>] [again=next-cut] why=<line>`. A caller re-cuts without these members.
pub fn refused_record(s: &Skip) -> String {
    let image = s
        .image
        .as_ref()
        .map(|i| format!(" image={} rev={} of={}", i.tag, i.rev, i.of.join(",")))
        .unwrap_or_default();
    let executor = s
        .executor
        .as_ref()
        .map(|ex| format!(" executor={ex}"))
        .unwrap_or_default();
    let again = if s.again { " again=next-cut" } else { "" };
    format!(
        "refused={} kind={}{image}{executor}{again} why={}",
        s.id, s.kind, s.why
    )
}

fn refuse_open(w: &World, label: &str, repo: &str, named: usize, skips: &[Skip]) -> i32 {
    w.err(format!(
        "queue {label}: refused — {} of {named} named members cannot be admitted to a round for {repo}; no round opened (members already returned to rework, and integrations already filed, stay so):",
        skips.len()
    ));
    for s in skips {
        w.err(format!("queue {label}:   {}", s.why));
        w.out(refused_record(s));
    }
    FAIL
}

/// Milliseconds each step of an open took, read off the world's clock.
struct Steps<'a> {
    w: &'a World<'a>,
    last: std::cell::Cell<u64>,
    done: std::cell::RefCell<Vec<String>>,
}

impl<'a> Steps<'a> {
    fn new(w: &'a World<'a>) -> Self {
        Steps {
            w,
            last: w.clock.now_ms().into(),
            done: Default::default(),
        }
    }
    fn lap(&self, step: &str) {
        let at = self.w.clock.now_ms();
        let took = at.saturating_sub(self.last.replace(at));
        self.done.borrow_mut().push(format!("{step}:{took}"));
    }
    fn field(&self) -> String {
        self.done.borrow().join(",")
    }
}

fn open(
    w: &World,
    by: &str,
    repo: Option<&str>,
    members_arg: &Text,
    name: Option<&str>,
    worktree: Option<&Path>,
    claims: &[Carried],
) -> i32 {
    let steps = Steps::new(w);
    let rc = open_with_steps(w, by, repo, members_arg, name, worktree, claims, &steps);
    if rc != OK && !steps.done.borrow().is_empty() {
        w.err(format!("steps={}", steps.field()));
    }
    rc
}

#[allow(clippy::too_many_arguments)]
fn open_with_steps(
    w: &World,
    by: &str,
    repo: Option<&str>,
    members_arg: &Text,
    name: Option<&str>,
    worktree: Option<&Path>,
    claims: &[Carried],
    steps: &Steps,
) -> i32 {
    let label = "round open";
    let text = match read_text(w, members_arg) {
        Ok(t) => t,
        Err(e) => {
            w.err(format!("queue {label}: cannot read the members: {e}"));
            return USAGE;
        }
    };
    if let Text::Arg(a) = members_arg {
        if a.trim().contains(char::is_whitespace) {
            w.err(format!("queue {label}: --members takes one comma-separated value, but {a:?} holds whitespace — a space-separated list names one member, not several; refused, nothing changed"));
            return USAGE;
        }
    }
    let mut wanted: Vec<Member> = Vec::new();
    let named = parse_members(&text);
    if let Some(bad) = named.iter().find(|m| m.tip.contains(':')) {
        w.err(format!("queue {label}: {}:{} holds a second colon — one id:tip per member, separated by commas; refused, nothing changed", bad.id, bad.tip));
        return USAGE;
    }
    for m in named {
        match wanted.iter_mut().find(|h| h.id == m.id) {
            Some(h) if h.tip.starts_with(&m.tip) => {}
            Some(h) if m.tip.starts_with(&h.tip) => h.tip = m.tip,
            Some(h) => {
                w.err(format!(
                    "queue {label}: {} is named at two tips ({} and {}) — a round holds one version of a bead; refused",
                    m.id,
                    h.tip, m.tip
                ));
                return USAGE;
            }
            None => wanted.push(m),
        }
    }
    if wanted.is_empty() {
        w.err(format!("queue {label}: --members names no bead"));
        return USAGE;
    }
    let Ok((c, path)) = local_ctx(w, label, repo) else {
        return FAIL;
    };
    if let Some(why) = cannot_be_driven(w, &c) {
        w.err(format!(
            "queue {label}: the round could not be driven: {why} — refused, nothing changed"
        ));
        return FAIL;
    }
    steps.last.set(w.clock.now_ms());
    reconcile_unrecorded(w, &c, &path);
    reconcile_ended(w, &c);
    steps.lap("reconcile");
    let repo_name = c.r.name.clone();
    if let Some(n) = name {
        if idents(w, label, &[("name", n)]).is_err() {
            return FAIL;
        }
    }
    if let Some(wt) = worktree {
        if let Err(e) = crate::ident::check_path("worktree", &wt.display().to_string()) {
            w.err(format!("queue {label}: {e} — refused"));
            return FAIL;
        }
    }
    for m in &wanted {
        if idents(w, label, &[("member id", &m.id)]).is_err()
            || (!m.tip.is_empty() && idents(w, label, &[("member tip", &m.tip)]).is_err())
        {
            return FAIL;
        }
    }
    if require_lc(w, label).is_err() {
        return FAIL;
    }
    let locked = lock(w, label, &c);
    steps.lap("lock");
    let _g = match locked {
        Ok(g) => g,
        // A busy lock keeps its own exit (LOCK_BUSY), so a caller retries on the code.
        Err(rc) => return rc,
    };
    let open_now = match live_records(w, &c) {
        Ok(open) => open,
        Err(e) => {
            w.err(format!("queue {label}: cannot tell which rounds are open for {repo_name}: {e} — refused, nothing cut"));
            return FAIL;
        }
    };
    let limit = c.s.rounds_max.max(1);
    if open_now.len() >= limit {
        let held: Vec<String> = open_now
            .iter()
            .map(|kv| {
                format!(
                    "{} (phase {})",
                    kv.get("batch_id").unwrap_or("?"),
                    phase_of(w, kv.get("batch_id").unwrap_or(""))
                )
            })
            .collect();
        w.err(if limit == 1 {
            format!("queue {label}: a round is already open for {repo_name} ({}) — land or abandon it first", held.join(", "))
        } else {
            format!("queue {label}: {} rounds are already open for {repo_name} (limit {limit}): {} — land or abandon one first", open_now.len(), held.join(", "))
        });
        return FAIL;
    }
    for m in &wanted {
        if let Some(kv) = open_now
            .iter()
            .find(|kv| kv.members().iter().any(|h| h.id == m.id))
        {
            w.err(format!("queue {label}: {} is already a member of open round {} — rounds hold disjoint members; refused", m.id, kv.get("batch_id").unwrap_or("?")));
            return FAIL;
        }
    }
    let Some(base) = c.r.landref.clone() else {
        w.err(format!(
            "queue {label}: cannot resolve landing ref for {repo_name}"
        ));
        return FAIL;
    };
    let Some(landed_sha) = w.git.rev_parse(&path, &base) else {
        w.err(format!("queue {label}: cannot resolve {base}"));
        return FAIL;
    };
    let parent = open_now
        .iter()
        .filter_map(|kv| {
            Some((
                kv.get("batch_id")?.to_string(),
                kv.get("head")?.to_string(),
                kv.get("opened")?.parse::<u64>().unwrap_or(0),
            ))
        })
        .max_by_key(|(_, _, at)| *at)
        .filter(|(_, head, _)| !head.is_empty());
    let mut below = parent.as_ref().map(|(p, _, _)| p.clone());
    let mut seen: Vec<String> = Vec::new();
    while let Some(p) = below.take().filter(|p| !seen.contains(p)) {
        let Some(kv) = open_now
            .iter()
            .find(|kv| kv.get("batch_id") == Some(p.as_str()))
        else {
            break;
        };
        if let Some(why) = unstackable(w, kv) {
            let newest = parent.as_ref().map_or("", |(n, _, _)| n.as_str());
            let via = if p == newest {
                String::new()
            } else {
                format!(", under the newest open round {newest},")
            };
            w.err(format!("queue {label}: open round {p}{via} is {why} — a round is cut only on {base} or on a live round still certifying; refused, nothing changed"));
            return FAIL;
        }
        below = kv
            .get("parent")
            .filter(|q| !q.is_empty())
            .map(str::to_string);
        seen.push(p);
    }
    let base_sha = parent
        .as_ref()
        .map_or_else(|| landed_sha.clone(), |(_, head, _)| head.clone());
    if let Ok(Some(orphan)) = records::read_kv(&c.queue_file(stage::STAGED)) {
        let parent = orphan.get("parent").unwrap_or("?").to_string();
        if open_now
            .iter()
            .all(|kv| kv.get("batch_id") != Some(parent.as_str()))
        {
            stage::discard_behind(
                w,
                by,
                &c,
                &path,
                &parent,
                "round open cut a round of its own: the round it followed is gone",
            );
        }
    }

    let named_count = wanted.len();
    let mut skips: Vec<Skip> = Vec::new();
    let mut admitted: Vec<Member> = Vec::new();
    let named: Vec<String> = wanted.iter().map(|m| m.id.clone()).collect();
    let mut blockers: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut provisional: Vec<String> = Vec::new();
    let in_force = super::in_force::InForce::new(w, &c, &path, &landed_sha, claims);
    let own_gate = super::own_gate::OwnGate::new(w, &c, &path, &landed_sha);
    in_force.settle_raised();
    let mut used: Vec<Carried> = Vec::new();
    let riding: Vec<(String, String)> = named
        .iter()
        .filter_map(|id| {
            w.lc.bead_row(id)
                .filter(|r| r.state == "CERTIFIED" || r.state == "SUBMITTED")
                .and_then(|r| Some((id.clone(), r.tip?)))
        })
        .collect();
    for m in wanted {
        if let Some(by) = super::integrate::carried_by(w, &c, &m.id) {
            skips.push(skip(
                &m.id,
                "integration",
                format!(
                    "{}: carried by integration {by} — lands with it, not admitted",
                    m.id
                ),
            ));
            continue;
        }
        match w.lc.bead_row(&m.id) {
            None => skips.push(skip(&m.id, "no-row", format!("{}: no lifecycle row (spira-lc could not say) — not admitted", m.id))),
            // SUBMITTED or CERTIFIED (law-a-round-is-feature-first-then-catch-all): the round's own
            // full suite is the certification, so a submitted tip need not pass a per-bead gate first.
            Some(r) if r.state != "CERTIFIED" && r.state != "SUBMITTED" => {
                skips.push(skip(&m.id, "state", format!("{}: lifecycle state={} (not SUBMITTED or CERTIFIED) — not admitted", m.id, r.state)))
            }
            Some(r) if r.state == "SUBMITTED" && submitted_hold(&r, &m.id, by).is_some() => {
                skips.push(skip(&m.id, "held", submitted_hold(&r, &m.id, by).unwrap_or_default()))
            }
            Some(r) => match r.tip.clone().filter(|t| !t.is_empty()) {
                Some(tip) if r.ejected_red_tip.as_deref() == Some(tip.as_str()) => {
                    skips.push(skip(&m.id, "ejected-red", format!("{}: {tip} is a recorded ejected-red tip — not admitted until the tip changes or `queue absolve {} --evidence-tip {tip}` withdraws a red that was not the tree's fault", m.id, m.id)))
                }
                Some(tip) if r.round_red_tip.as_deref() == Some(tip.as_str()) => {
                    skips.push(skip(&m.id, "round-red", format!("{}: {tip} carries a red from {} — not admitted until the tip changes or `queue absolve {} --evidence-tip {tip}` withdraws a red that was not the tree's fault", m.id, r.round_red_cause.as_deref().unwrap_or("a round"), m.id)))
                }
                Some(tip) if tip.starts_with(&m.tip) && batch_red_at(&c, &m.id, &tip) => {
                    skips.push(skip(&m.id, "batch-red", format!("{}: {tip} already went red in a batch — not admitted until the tip changes", m.id)))
                }
                Some(tip) if tip.starts_with(&m.tip) => match in_force.judge(&m.id, &riding) {
                    Err(held) => {
                        let (class, why) = super::in_force::refusal(&m.id, &held, "admitted");
                        skips.push(skip(&m.id, class, why))
                    }
                    Ok(claimed) => match r.blocked_by.iter().find(|d| !named.contains(d)) {
                        Some(dep) => {
                            let state = w.lc.bead_row(dep).map(|d| d.state).unwrap_or_else(|| "unknown".into());
                            skips.push(skip(&m.id, "blocked", format!("{}: depends on {dep} ({state}) — not admitted until it lands", m.id)))
                        }
                        None => match super::review_gate::refusal(&c, &path, &m.id, &tip)
                            .or_else(|| (r.state == "SUBMITTED").then(|| own_gate.refusal(&m.id, &tip)).flatten()) {
                            Some(refused) => skips.push(refused),
                            None if super::simple::lands_by_lint(w, &c, &path, &base, &tip) => {
                                skips.push(skip(&m.id, "text-only", crate::text_only::skip_line(&m.id)))
                            }
                            None => {
                                if r.state == "SUBMITTED" {
                                    provisional.push(m.id.clone());
                                }
                                used.extend(claimed);
                                blockers.insert(m.id.clone(), r.blocked_by.clone());
                                admitted.push(Member { id: m.id, tip })
                            }
                        },
                    },
                },
                Some(tip) => skips.push(skip(&m.id, "tip-moved", format!("{}: {} is not its row's tip {tip} — not admitted", m.id, m.tip))),
                None => skips.push(skip(&m.id, "no-tip", format!("{}: no submitted tip — not admitted", m.id))),
            },
        }
    }

    steps.lap("admit");
    if !skips.is_empty() {
        return refuse_open(w, label, &repo_name, named_count, &skips);
    }
    admitted = blocker_first(admitted, &blockers);

    let batch = name
        .map(str::to_string)
        .unwrap_or_else(|| format!("{repo_name}-{}", w.clock.stamp()));
    let wt = worktree.map(Path::to_path_buf).unwrap_or_else(|| {
        let leaf = if open_now.is_empty() {
            format!(".round-{repo_name}")
        } else {
            format!(".round-{batch}")
        };
        c.s.run.join("worktree").join(leaf)
    });
    w.git.worktree_prune(&path);
    w.git.worktree_remove(&path, &wt);
    if let Some(p) = wt.parent() {
        let _ = fs::create_dir_all(p);
    }
    if let Err(why) = w.git.worktree_add_detached(&path, &wt, &base_sha) {
        steps.lap("worktree");
        w.err(format!(
            "queue {label}: cannot create the round worktree {}: {why}",
            wt.display()
        ));
        return FAIL;
    }
    steps.lap("worktree");
    let certified: BTreeMap<String, String> = admitted
        .iter()
        .map(|m| (m.id.clone(), m.tip.clone()))
        .collect();
    let mut merged: Vec<Member> = Vec::new();
    let mut resolutions: Vec<Resolved> = Vec::new();
    let mut collided: Vec<(Member, String)> = Vec::new();
    let mut pending: Vec<Pending> = Vec::new();
    for m in admitted {
        if !super::simple::lint_passed(w, label, &path, &m.tip, false) {
            skips.push(skip(
                &m.id,
                "lint",
                format!(
                    "{}: {} fails its compile-and-lint check — not admitted",
                    m.id, m.tip
                ),
            ));
            steps.lap(&format!("merge.{}", m.id));
            continue;
        }
        let member = m.id.clone();
        if merge_member(w, &c, &wt, &m.id, &m.tip) {
            merged.push(m);
        } else {
            w.git.merge_abort(&wt);
            let base_paths = w.git.base_conflict_paths(&path, &landed_sha, &m.tip);
            let (onto, onto_label) = match base_paths {
                Some(_) => (landed_sha.clone(), base.clone()),
                None => (
                    w.git
                        .rev_parse(&wt, "HEAD")
                        .unwrap_or_else(|| base_sha.clone()),
                    format!("the round {batch}"),
                ),
            };
            let resolution = resolve_member(w, &c, &path, &m, &onto, &onto_label, &batch);
            match resolution {
                Resolution::Resolved { tip, files } if merge_member(w, &c, &wt, &m.id, &tip) => {
                    resolutions.push(Resolved {
                        id: m.id.clone(),
                        from: m.tip.clone(),
                        tip: tip.clone(),
                        label: onto_label,
                        files,
                    });
                    merged.push(Member { id: m.id, tip });
                }
                Resolution::Resolved { .. } => {
                    w.git.merge_abort(&wt);
                    let why = format!("{}: conflicts with the round, and its resolution does not merge into the round's head", m.id);
                    skips.push(skip(&m.id, "round-conflict", why.clone()));
                    collided.push((m, why));
                }
                Resolution::Unresolved(files) => {
                    w.lib.comment(
                        &m.id,
                        &rebase_stale::merge_into::unresolved_note(&m.id, &onto_label, &files),
                    );
                    pending.push(Pending {
                        member: m.clone(),
                        onto,
                        label: onto_label,
                        files,
                    });
                    merged.push(m);
                }
            }
        }
        steps.lap(&format!("merge.{member}"));
    }
    if let Some((blocked, _)) = collided.first() {
        let mut involved = super::integrate::colliding(w, &path, &base_sha, blocked, &merged);
        involved.push(blocked.clone());
        let source = format!(
            "Round open could not merge {} with the round that holds the others.",
            blocked.id
        );
        let evidence = collided
            .iter()
            .map(|(_, y)| y.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        super::integrate::file(
            w, label, &c, &path, &base_sha, &involved, &source, &evidence,
        );
    }
    steps.lap("collide");
    let changes_image = |id: &str, tip: &str| {
        !tag_inputs_touched(w, &path, &landed_sha, tip).is_empty()
            && !pending.iter().any(|p| p.member.id == id)
    };
    let changers: Vec<&Member> = merged
        .iter()
        .filter(|m| changes_image(&m.id, &m.tip))
        .collect();
    if !changers.is_empty() {
        let mut of: Vec<String> = seen
            .iter()
            .rev()
            .filter_map(|p| {
                open_now
                    .iter()
                    .find(|kv| kv.get("batch_id") == Some(p.as_str()))
            })
            .flat_map(|kv| kv.members())
            .filter(|m| changes_image(&m.id, &m.tip))
            .map(|m| m.id)
            .collect();
        of.extend(changers.iter().map(|m| m.id.clone()));
        let head = w.git.rev_parse(&wt, "HEAD").unwrap_or_default();
        skips.extend(image_absent(
            w,
            (&repo_name, &path),
            &landed_sha,
            &head,
            &changers,
            &of,
        ));
        steps.lap("image");
    }
    if !skips.is_empty() {
        w.git.worktree_remove(&path, &wt);
        return refuse_open(w, label, &repo_name, named_count, &skips);
    }
    for r in &resolutions {
        if let Err(e) = settle_resolution(w, &c, &path, r) {
            w.err(format!("queue {label}: cannot move {}'s branch to its conflict resolution {}: {e} — nothing cut", r.id, r.tip));
            w.git.worktree_remove(&path, &wt);
            return FAIL;
        }
    }
    let head = w.git.rev_parse(&wt, "HEAD").unwrap_or_default();
    let now = w.clock.now().to_string();
    let record = |head: &str, merged: &[Member]| {
        let mut kv = Kv::default();
        kv.push("batch_id", &batch);
        kv.push("repo", &repo_name);
        kv.push("head", head);
        kv.push("base", &base_sha);
        if let Some((p, _, _)) = &parent {
            kv.push("parent", p);
        }
        kv.push("members", &render_members(merged));
        let provisional: Vec<&str> = merged
            .iter()
            .map(|m| m.id.as_str())
            .filter(|id| provisional.iter().any(|p| p == id))
            .collect();
        if !provisional.is_empty() {
            kv.push("provisional", &provisional.join(" "));
        }
        kv.push("worktree", &wt.display().to_string());
        kv.push("actor", &actor(w));
        kv.push("opened", &now);
        super::in_force::record_claims(w, &mut kv, by, &used);
        kv
    };
    let kv;
    let carried;
    let cut = {
        let cut_members: Vec<Member> = merged
            .iter()
            .map(|m| Member {
                id: m.id.clone(),
                tip: certified
                    .get(&m.id)
                    .cloned()
                    .unwrap_or_else(|| m.tip.clone()),
            })
            .collect();
        kv = record(&head, &merged);
        let ride = Ride::with(w, &kv);
        let cut = ride.sent(super::batch::cut_settled(
            w,
            &batch,
            &repo_name,
            &head,
            &base_sha,
            &csv(&cut_members),
            LC_ACTOR,
            ride.fields(),
        ));
        carried = ride.carried.get();
        cut
    };
    let mut carried = carried;
    if let Err((rc, out)) = cut {
        let outcome = match cut_outcome(w, &c, &batch) {
            CutOutcome::Absent if rc == 2 && w.lc.rounds_door().is_some() => {
                CutOutcome::Unknown("the store does not show it yet".into())
            }
            seen => seen,
        };
        match outcome {
            CutOutcome::Exists(stored) => carried = stored,
            CutOutcome::Absent => {
                w.err(format!(
                    "queue {label}: spira-lc cut refused for {batch} (rc={rc}): {out}"
                ));
                converge_orphans(w);
                w.git.worktree_remove(&path, &wt);
                return FAIL;
            }
            CutOutcome::Unknown(e) => {
                w.err(format!(
                    "queue {label}: cannot tell whether round {batch} was cut (rc={rc}): {out}; nor read it back: {e} — its worktree {} is kept; `queue round status` says whether it exists",
                    wt.display()
                ));
                return FAIL;
            }
        }
    }

    if !carried && save(w, label, &c, &kv).is_err() {
        let why = "round open could not record the round it cut";
        if let Err((rc, out)) = lc_cas(w, &batch, |s, v| {
            w.lc.abandon_batch(&batch, s, v, LC_ACTOR, why)
        }) {
            w.err(format!("queue {label}: spira-lc abandon-batch refused for the unrecorded round {batch} (rc={rc}): {out} — its members stay BATCHED until requeue-orphans"));
        }
        converge_orphans(w);
        w.git.worktree_remove(&path, &wt);
        return FAIL;
    }
    for r in &resolutions {
        if let Err((rc, out)) =
            w.lc.record_resolution(&batch, &r.id, &r.from, &r.tip, LC_ACTOR)
        {
            w.err(format!("queue {label}: spira-lc did not record {}'s resolution {} in {batch} (rc={rc}): {out}", r.id, r.tip));
        }
    }
    for p in &pending {
        hold_merge(w, &c, &kv, &batch, p);
    }
    mark_running(&c, &batch);
    steps.lap("record");
    super::in_force::say_unused(w, label, claims, &used);
    let fields = super::in_force::with_claims(
        vec![
            ("head", head.to_string()),
            ("members", csv(&merged)),
            ("steps", steps.field()),
        ],
        &kv,
    );
    round_event(w, &c.s.run, "open", &repo_name, &batch, by, &fields);
    say_unfilled(w, &c, label, &wt);
    w.out(format!("steps={}", steps.field()));
    w.out(format!("batch={batch}"));
    w.out(format!("head={head}"));
    w.out(format!("members={}", render_members(&merged)));
    w.out(format!("base={base_sha}"));
    w.out(format!(
        "base_of={}",
        parent
            .as_ref()
            .map_or_else(|| base.clone(), |(p, _, _)| format!("round {p}"))
    ));
    w.out(format!(
        "base_chain={}",
        first_parent_chain(w, &path, &base_sha, &landed_sha)
    ));
    OK
}

/// What keeps every driver off a round of this repo: one opened now would sit untested.
fn cannot_be_driven(w: &World, c: &Ctx) -> Option<String> {
    let repo = &c.r.name;
    if c.s.run.join("world.halted").exists() {
        return Some("the world is stopped; start it with: world start".into());
    }
    if let Some(s) = scoped_stop::stop_for(&c.s.run, repo, ROUNDS_LANE) {
        return Some(format!(
            "the rounds of {repo} are stopped by {} until {} — {}; lift with: queue round start {repo} --by <owner> --reason <why>",
            s.owner,
            one_line(&s.until),
            one_line(&s.reason)
        ));
    }
    spira_config::cut_hold::held(&c.s.queue_dir, repo, w.clock.now()).map(|h| {
        format!(
            "the cuts of {repo} are held by {} — {}",
            h.owner,
            one_line(&h.reason)
        )
    })
}

enum CutOutcome {
    /// The round is on the store; `true` when it holds the queue's fields too.
    Exists(bool),
    Absent,
    Unknown(String),
}

/// A cut that returned an error may still have written the round: ask the store, a few times, so
/// the caller is never told "refused" for a round that exists.
fn cut_outcome(w: &World, c: &Ctx, batch: &str) -> CutOutcome {
    if w.lc.rounds_door().is_none() {
        return CutOutcome::Absent;
    }
    let mut last = String::new();
    for attempt in 0..super::DEADLINE_TRIES {
        if attempt > 0 {
            w.clock.sleep(u64::from(attempt));
        }
        match w.lc.batch(&c.r.name, batch) {
            Ok(Some(b)) => return CutOutcome::Exists(!worktree_of(&b.kv).as_os_str().is_empty()),
            Ok(None) => return CutOutcome::Absent,
            Err(e) => last = e,
        }
    }
    CutOutcome::Unknown(last)
}

/// Why a round cannot be stacked on, or `None` when it is live and still certifying: a red one
/// is about to lose members, so a tree cut on its head holds code that will not land.
fn unstackable(w: &World, kv: &Kv) -> Option<String> {
    if let Some(red) = kv.get("red").filter(|r| !r.is_empty()) {
        return Some(format!("red ({red})"));
    }
    match w.lc.batch_state(kv.get("batch_id").unwrap_or("")) {
        Some((s, _)) if matches!(s.as_str(), "OPEN" | "CI_RUNNING" | "REBUILDING" | "GREEN") => {
            None
        }
        Some((s, _)) => Some(s),
        None => Some("of a state spira-lc could not say".into()),
    }
}

/// `base` and its first parents, newest first, down to the first commit `landed` already holds.
fn first_parent_chain(w: &World, path: &Path, base: &str, landed: &str) -> String {
    let range: BTreeMap<String, String> = match w.git.log_range(path, &format!("{landed}..{base}"))
    {
        Ok(v) => v
            .into_iter()
            .map(|c| (c.sha, c.parents.into_iter().next().unwrap_or_default()))
            .collect(),
        Err(e) => return format!("{base} (cannot read the chain: {})", one_line(&e)),
    };
    let mut chain = vec![base.to_string()];
    while let Some(next) = range.get(chain.last().map_or("", String::as_str)) {
        if next.is_empty() || chain.len() > range.len() {
            break;
        }
        chain.push(next.clone());
    }
    chain.join(" ")
}

fn stop(w: &World, repo: Option<&str>, by: &str, reason: &Text, until: &str) -> i32 {
    let label = "round stop";
    let Ok(c) = resolve(w, label, repo) else {
        return FAIL;
    };
    let reason = match read_text(w, reason) {
        Ok(r) => one_line(&r),
        Err(e) => {
            w.err(format!("queue {label}: {e}"));
            return FAIL;
        }
    };
    let lanes = [ROUNDS_LANE.to_string()];
    let stopped = scoped_stop::pause_repo_typed(
        &c.s.run,
        &c.r.name,
        &lanes,
        by,
        &reason,
        until,
        w.clock.now(),
        tsd::stop::Reason::Operator,
        None,
    );
    w.rounds.stop(&c.s.run, &c.r.name);
    match stopped {
        Ok(s) => {
            w.out(format!(
                "queue {label}: {} rounds stopped by {} until {} — {}; an open round is not touched, a landing does not lift this; lift with: queue round start {} --by <owner> --reason <why>",
                s.repo, s.owner, s.until, s.reason, s.repo
            ));
            OK
        }
        Err(e) => {
            w.err(format!("queue {label}: {e}"));
            FAIL
        }
    }
}

fn start(w: &World, repo: Option<&str>, by: &str, reason: &Text) -> i32 {
    let label = "round start";
    let Ok(c) = resolve(w, label, repo) else {
        return FAIL;
    };
    let reason = match read_text(w, reason) {
        Ok(r) => one_line(&r),
        Err(e) => {
            w.err(format!("queue {label}: {e}"));
            return FAIL;
        }
    };
    let Some(held) = scoped_stop::stop_for(&c.s.run, &c.r.name, ROUNDS_LANE) else {
        w.out(format!(
            "queue {label}: {} has no stop of its rounds in force",
            c.r.name
        ));
        return OK;
    };
    let lifted = scoped_stop::unpause_repo(&c.s.run, &c.r.name, &[ROUNDS_LANE.to_string()]);
    w.rounds.stop(&c.s.run, &c.r.name);
    match lifted {
        Ok(_) => {
            let lift = tsd::stop::StopRecord {
                kind: tsd::stop::Kind::Release,
                reason: tsd::stop::Reason::Operator,
                actor: by.into(),
                repo: Some(c.r.name.clone()),
                bead: None,
                detail: reason.clone(),
            };
            let now = w.clock.now();
            if let Err(e) = lift.write(&c.s.run, &tsd::default_host(), &tsd::iso_utc(now)) {
                w.err(format!(
                    "queue {label}: the stop is lifted but its record failed: {e}"
                ));
            }
            w.out(format!(
                "queue {label}: {} rounds started by {by} ({reason}); the stop was set by {} until {} — {}",
                c.r.name, held.owner, held.until, held.reason
            ));
            OK
        }
        Err(e) => {
            w.err(format!("queue {label}: {e}"));
            FAIL
        }
    }
}

/// Why a SUBMITTED member with a hold is not admitted: held ask, wait or poison always, and held
/// manual when the batcher names it; a person's hand cut is the way past a manual hold.
pub(super) fn submitted_hold(r: &crate::model::LcBeadRow, id: &str, by: &str) -> Option<String> {
    let kind = r
        .holds
        .iter()
        .find(|h| h.as_str() != "manual" || by == "batcher")?;
    Some(format!(
        "{id}: SUBMITTED and held {kind} — not admitted until it is unheld"
    ))
}

/// `admitted` with each member after the members of the same list that block it, the rest in
/// the order given.
pub(super) fn blocker_first(
    admitted: Vec<Member>,
    blockers: &BTreeMap<String, Vec<String>>,
) -> Vec<Member> {
    let mut rest = admitted;
    let mut out: Vec<Member> = Vec::with_capacity(rest.len());
    while !rest.is_empty() {
        let ready = rest
            .iter()
            .position(|m| {
                blockers
                    .get(&m.id)
                    .into_iter()
                    .flatten()
                    .all(|b| !rest.iter().any(|r| &r.id == b) || out.iter().any(|o| &o.id == b))
            })
            .unwrap_or(0);
        out.push(rest.remove(ready));
    }
    out
}

fn attribution_lines(w: &World, batch: &str, phase: &str, prefix: &str) {
    if phase != "attributing" {
        return;
    }
    let Some(a) =
        w.lc.batch_progress(batch)
            .and_then(|p| p.get("attribution").cloned())
    else {
        w.out(format!("{prefix}attribution_probes=0"));
        return;
    };
    let text = |v: &serde_json::Value, k: &str| {
        v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
    };
    let ids = |v: &serde_json::Value, k: &str| {
        v.get(k)
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|i| i.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default()
    };
    let probes = a.get("probes").and_then(|x| x.as_u64()).unwrap_or(0);
    w.out(format!("{prefix}attribution_target={}", text(&a, "target")));
    match a.get("ceiling").and_then(|x| x.as_u64()) {
        Some(c) => w.out(format!("{prefix}attribution_probes={probes}/{c}")),
        None => w.out(format!("{prefix}attribution_probes={probes}")),
    }
    w.out(format!(
        "{prefix}attribution_suspects={}",
        ids(&a, "suspects")
    ));
    if let Some(l) = a.get("last").filter(|l| l.is_object()) {
        let why = text(l, "why");
        let why = if why.is_empty() {
            String::new()
        } else {
            format!(": {}", one_line(&why))
        };
        w.out(format!(
            "{prefix}attribution_last={} {} on {} → {}{why}",
            text(l, "job"),
            text(l, "build"),
            ids(l, "members"),
            text(l, "verdict")
        ));
    }
}

fn status(w: &World, repo: Option<&str>) -> i32 {
    let label = "round status";
    let Ok(c) = resolve(w, label, repo) else {
        return FAIL;
    };
    let open = match live_records(w, &c) {
        Ok(open) => open,
        Err(e) => {
            w.err(format!(
                "queue {label}: cannot tell which rounds are open for {}: {e}",
                c.r.name
            ));
            return FAIL;
        }
    };
    report_ended(w, label, &c);
    if let Some(s) = scoped_stop::stop_for(&c.s.run, &c.r.name, ROUNDS_LANE) {
        w.out(format!(
            "stop=in-force\nstop_owner={}\nstop_reason={}\nstop_until={}",
            s.owner,
            one_line(&s.reason),
            one_line(&s.until)
        ));
    }
    let Some(kv) = open.first() else {
        w.out(format!(
            "round=none\nrepo={}\nrounds=0\nopen_batches=",
            c.r.name
        ));
        return OK;
    };
    let since = |kv: &Kv, k: &str| {
        kv.get(k)
            .and_then(|v| v.parse::<u64>().ok())
            .map_or(0, |t| w.clock.now().saturating_sub(t))
    };
    let batches: Vec<&str> = open
        .iter()
        .map(|kv| kv.get("batch_id").unwrap_or(""))
        .collect();
    w.out(format!(
        "rounds={}\nopen_batches={}",
        open.len(),
        batches.join(" ")
    ));
    w.out("round=open");
    let phase = phase_of(w, kv.get("batch_id").unwrap_or(""));
    w.out(format!("phase={phase}"));
    attribution_lines(w, kv.get("batch_id").unwrap_or(""), &phase, "");
    for k in ["batch_id", "repo", "head", "base", "members", "worktree"] {
        w.out(format!("{k}={}", kv.get(k).unwrap_or("")));
    }
    if let Some(p) = kv.get("provisional").filter(|p| !p.is_empty()) {
        w.out(format!("provisional={p}"));
    }
    if let Some(red) = kv.get("red").filter(|r| !r.is_empty()) {
        w.out(format!("red={red}"));
    }
    for k in [HOST_WAIT, HOST_WAIT_SINCE] {
        if let Some(v) = kv.get(k) {
            w.out(format!("{k}={v}"));
        }
    }
    w.out(format!("wall_secs={}", since(kv, "opened")));
    runner_lines(w, kv.get("batch_id").unwrap_or(""), "");
    for (i, kv) in open.iter().enumerate().skip(1) {
        let n = i + 1;
        let phase = phase_of(w, kv.get("batch_id").unwrap_or(""));
        w.out(format!("round{n}=open\nround{n}_phase={phase}"));
        attribution_lines(
            w,
            kv.get("batch_id").unwrap_or(""),
            &phase,
            &format!("round{n}_"),
        );
        for k in ["batch_id", "repo", "head", "base", "members", "worktree"] {
            w.out(format!("round{n}_{k}={}", kv.get(k).unwrap_or("")));
        }
        if let Some(p) = kv.get("provisional").filter(|p| !p.is_empty()) {
            w.out(format!("round{n}_provisional={p}"));
        }
        if let Some(red) = kv.get("red").filter(|r| !r.is_empty()) {
            w.out(format!("round{n}_red={red}"));
        }
        for k in [HOST_WAIT, HOST_WAIT_SINCE] {
            if let Some(v) = kv.get(k) {
                w.out(format!("round{n}_{k}={v}"));
            }
        }
        w.out(format!("round{n}_wall_secs={}", since(kv, "opened")));
        runner_lines(w, kv.get("batch_id").unwrap_or(""), &format!("round{n}_"));
    }
    if let Ok(Some(st)) = records::read_kv(&c.queue_file(stage::STAGED)) {
        for (k, v) in [
            ("staged_batch", "batch_id"),
            ("staged_phase", "phase"),
            ("staged_head", "head"),
            ("staged_members", "members"),
        ] {
            w.out(format!("{k}={}", st.get(v).unwrap_or("")));
        }
    }
    OK
}

/// `pass<n>_runner` and `pass<n>_runner_why` for each pass of the round that recorded a runner.
fn runner_lines(w: &World, batch: &str, prefix: &str) {
    for p in w.lc.batch_passes(batch) {
        let (Some(n), Some(place)) = (p["n"].as_u64(), p["runner"]["place"].as_str()) else {
            continue;
        };
        w.out(format!("{prefix}pass{n}_runner={place}"));
        if let Some(why) = p["runner"]["why"].as_str() {
            w.out(format!("{prefix}pass{n}_runner_why={}", one_line(why)));
        }
    }
}

/// Each `<suite>.result` under `dir` (two levels deep) with its first word, the status.
/// Public so the sim's stub round-vm is tested against this exact reader.
pub fn suite_statuses(dir: &Path, found: &mut Vec<(String, String)>, depth: u32) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() && depth < 2 {
            suite_statuses(&p, found, depth + 1);
        } else if let Some(suite) = p
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_suffix(".result"))
        {
            let status = fs::read_to_string(&p)
                .ok()
                .and_then(|t| t.split_whitespace().next().map(String::from))
                .unwrap_or_default();
            found.push((suite.to_string(), status));
        }
    }
}

/// Whether the entry itself wrote an `ok` verdict to `ci.result`: it finished green, so a fault in
/// the run around it is the machinery's, not the candidate's.
fn ci_result_ok(results: &Path) -> bool {
    ci_result_says(results, "ok")
}

/// Whether the entry itself wrote a `red` verdict: without one, a failing run never judged the candidate.
fn ci_result_red(results: &Path) -> bool {
    ci_result_says(results, "red")
}

fn ci_result_says(results: &Path, status: &str) -> bool {
    fs::read_to_string(results.join("ci.result"))
        .is_ok_and(|t| t.split_whitespace().next() == Some(status))
}

/// Names the suites whose verdict cannot be read: a word that is neither a non-blocking status
/// testenv writes (`ok`, `skip`, `disabled`, `skip-req`, `quarantined-red`) nor blocking
/// (an empty file included), or a corpus suite with no result at all. A red lint or fence ends the
/// pass before any suite runs, so it is the verdict and the missing suites are not a fault.
pub(crate) fn unjudgeable(wt: &Path, found: &[(String, String)]) -> Option<String> {
    let mut bad: Vec<String> = found
        .iter()
        .filter(|(_, s)| !PASSING.contains(&s.as_str()) && !BLOCKING.contains(&s.as_str()))
        .map(|(n, s)| format!("{n} (verdict {s:?})"))
        .collect();
    let ended_early = found
        .iter()
        .any(|(n, s)| s == "red" && (n == LINT_RED || n.starts_with(FENCE_RED_PREFIX)));
    if let (Ok(rd), false) = (fs::read_dir(wt.join("spira")), ended_early) {
        for name in rd
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
        {
            if name.starts_with("test-")
                && name.ends_with(".sh")
                && !found.iter().any(|(n, _)| *n == name)
            {
                bad.push(format!("{name} (no result)"));
            }
        }
    }
    bad.sort();
    if bad.is_empty() {
        None
    } else {
        Some(format!(
            "round-vm left no readable verdict for: {}",
            bad.join(", ")
        ))
    }
}

/// The wall bounds the tests, not the landing: a run the wall killed after every suite reported
/// and the unit tests passed is judged on its results.
fn wall_complete(wt: &Path, found: &[(String, String)], err: &str) -> bool {
    // Both test phases (sp-cddf76): the unit phase passed before the suites, the integration phase beside them.
    !found.is_empty()
        && unjudgeable(wt, found).is_none()
        && err.contains("UNIT-TESTS: PASS")
        && err.contains("INTEGRATION-TESTS: PASS")
}

const FAULT_KIND_FILE: &str = "round-fault-kind";

/// The detail of an `over-cap` fault kind round-vm recorded in `results`: a pass cut off by a
/// cap is named by that file, never by what round-vm printed.
fn over_cap_detail(results: &Path) -> Option<String> {
    let text = fs::read_to_string(results.join(FAULT_KIND_FILE)).ok()?;
    Some(
        text.lines()
            .next()?
            .strip_prefix("over-cap")?
            .trim()
            .to_string(),
    )
}

fn over_cap_why(detail: &str, cap: u64) -> String {
    let line = detail.trim();
    if line.is_empty() {
        format!("the suites exceeded the {cap}s cap")
    } else {
        format!("INCOMPLETE, cut off by {line}")
    }
}

fn result_dirs(dir: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![dir.to_path_buf()];
    if let Ok(rd) = fs::read_dir(dir) {
        let mut subs: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        subs.sort();
        dirs.extend(subs);
    }
    dirs
}

/// A pass cut off by a cap holds no verdict: testenv's own suite cap ends the batch
/// `verdict FAULT over-cap`, whatever exit round-vm reports, and round-vm's guard exits 124/137.
/// The last `verdict` line of the pass's `run.events`, if round-vm wrote one.
fn run_events_verdict(results: &Path) -> Option<String> {
    result_dirs(results)
        .iter()
        .find_map(|d| fs::read_to_string(d.join("run.events")).ok())
        .and_then(|t| {
            t.lines()
                .filter_map(|l| {
                    l.split_once(' ')
                        .and_then(|(_, r)| r.strip_prefix("verdict "))
                })
                .next_back()
                .map(|v| v.trim().to_string())
        })
}

fn batch_over_cap(results: &Path, rc: i32) -> bool {
    let verdict = run_events_verdict(results);
    verdict.as_deref() == Some("FAULT over-cap")
        || (matches!(rc, 124 | 137) && over_cap_detail(results).is_some())
}

/// Why a `ci_entry` pass was cut: the kind its VM recorded, else the outer guard, named with the
/// last phase the VM stamped. A foreign round has no `run.events` to name its own cut.
pub(crate) fn ci_entry_cut(
    results: &Path,
    rc: i32,
    elapsed: u64,
    cap: u64,
    preflight_limit: u64,
) -> Option<String> {
    if rc == 0 {
        return None;
    }
    if let Some(detail) = over_cap_detail(results) {
        return Some(format!("FAULT over-cap {detail}"));
    }
    if !matches!(rc, 124 | 137) && !batch_over_cap(results, rc) {
        return None;
    }
    let stamps = fs::read_to_string(results.join("round-phases")).unwrap_or_default();
    let phase = stamps
        .lines()
        .rev()
        .find_map(|l| l.split_whitespace().next())
        .unwrap_or("lease");
    let guard = crate::real::hang_guard_secs(cap, preflight_limit);
    Some(format!(
        "FAULT over-cap guard=hang-guard phase={phase} elapsed={elapsed}s guard={guard}s cap={cap}s"
    ))
}

/// The one stdout line by which a caller learns why a `ci_entry` pass was not green.
fn say_fault(w: &World, why: &str) {
    let why = one_line(why);
    match why.starts_with("FAULT") {
        true => w.out(format!("fault={why}")),
        false => w.out(format!("fault=FAULT {why}")),
    }
}

fn suite_cap_s(results: &Path) -> Option<String> {
    result_dirs(results).iter().find_map(|d| {
        let t = fs::read_to_string(d.join("runner.meta")).ok()?;
        t.lines()
            .find_map(|l| l.strip_prefix("suite_cap_s=").map(|v| v.trim().to_string()))
    })
}

/// Every compiler error in a failed build's output with the `file:line:col` that follows it.
fn build_errors(err: &str) -> Vec<(&str, Option<&str>)> {
    let mut lines = err.lines().peekable();
    let mut found = Vec::new();
    while let Some(head) = lines.next() {
        if !head.starts_with("error")
            || head.starts_with("error: could not compile")
            || head.starts_with("error: aborting")
        {
            continue;
        }
        let at = lines
            .peek()
            .map(|l| l.trim())
            .filter(|l| l.starts_with("-->"))
            .map(|l| l.trim_start_matches("-->").trim());
        found.push((head, at));
    }
    found
}

/// The first compiler error in a failed build's output, with the `file:line` that follows it.
fn first_build_error(err: &str) -> Option<String> {
    let (head, at) = *build_errors(err).first()?;
    Some(match at {
        Some(a) => format!("{head} at {a}"),
        None => head.to_string(),
    })
}

/// The red's evidence for the path attributor: each compiler error line with its location.
fn build_error_lines(log: &str) -> String {
    build_errors(log)
        .into_iter()
        .map(|(head, at)| match at {
            Some(a) => format!("{head}\n  --> {a}\n"),
            None => format!("{head}\n"),
        })
        .collect()
}

/// The phase the round's `round-phase` marker names, with the marker's line.
fn round_phase_line(results: &Path) -> Option<(String, String)> {
    let text = fs::read_to_string(results.join("round-phase")).ok()?;
    let line = text.lines().next()?.trim().to_string();
    let phase = line
        .split_whitespace()
        .find_map(|w| w.strip_prefix("phase="))?;
    Some((phase.to_string(), line))
}

/// The first red in pass order after the workspace build (which prints its own): lint and
/// fences, then the test phases, then suites. `(phase, "<step>: <first failing line>")`, the
/// phase being the failing test phase's own stage when the step is `unit-tests`.
fn first_red(results: &Path, reds: &[String], phases: &[PhaseRed]) -> Option<(String, String)> {
    if reds.iter().any(|r| r == BUILD_RED) {
        return None;
    }
    let early = |r: &&String| *r == LINT_RED || r.starts_with(FENCE_RED_PREFIX);
    let mut order: Vec<&String> = reds.iter().filter(early).collect();
    order.sort_by_key(|r| (r.as_str() != LINT_RED, r.as_str()));
    let phase_names: Vec<&str> = phases.iter().map(|p| p.stage.as_str()).collect();
    let rest = reds.iter().filter(|r| !early(r));
    order.extend(rest.clone().filter(|r| r.as_str() == UNIT_RED));
    order.extend(rest.filter(|r| r.as_str() != UNIT_RED));
    let first = order.first()?;
    let out = suite_output(results, first, 0).or_else(|| {
        let stage = phase_names
            .iter()
            .find(|s| test_phase_step(s) == first.as_str())?;
        suite_output(results, stage, 0)
    });
    let of_step = || {
        phases
            .iter()
            .filter(|p| test_phase_step(&p.stage) == first.as_str())
    };
    let phrase = of_step().find_map(|p| p.long_running.first());
    let line = match out {
        _ if phrase.is_some() => phrase?.clone(),
        Some(o) if early(first) => spira_config::ejection::fence_failure(&o),
        Some(o) => failure_excerpt(&o)
            .lines()
            .find(|l| !l.trim().is_empty() && *l != spira_config::sendback::NO_FAILURE_FOUND)?
            .to_string(),
        None => of_step().next().map_or_else(
            || round_phase_line(results).map_or_else(|| "red".to_string(), |(_, l)| l),
            |p| p.cause.clone(),
        ),
    };
    let phase = of_step()
        .find(|p| !p.long_running.is_empty())
        .or_else(|| of_step().next())
        .map_or_else(|| first.to_string(), |p| p.stage.clone());
    Some((phase, format!("{first}: {}", bounded_text(&line))))
}

fn first_red_reason(results: &Path, reds: &[String], phases: &[PhaseRed]) -> Option<String> {
    first_red(results, reds, phases).map(|(_, reason)| reason)
}

/// `error[E0425]: message at file:line` as `error[E0425] at file:line`.
fn reason_form(e: &str) -> String {
    let (head, at) = e.split_once(" at ").unwrap_or((e, ""));
    let code = head.split(':').next().unwrap_or(head);
    if at.is_empty() {
        code.to_string()
    } else {
        format!("{code} at {at}")
    }
}

/// Every rustc `error` diagnostic in `err`, whole: from its `error...` line to the blank line
/// that ends it, so no block is cut to a head or a tail.
fn error_blocks(err: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for l in err.lines() {
        let starts = l.starts_with("error")
            && !l.starts_with("error: could not compile")
            && !l.starts_with("error: aborting");
        if starts {
            inside = true;
        } else if l.trim().is_empty() || l.starts_with("warning") || l.starts_with("round-vm:") {
            inside = false;
        }
        if inside {
            out.push_str(l);
            out.push('\n');
        }
    }
    out
}

/// A workspace build that failed with no compiler diagnostic and a known machine fault in its
/// output is the environment's failure, not the members'.
pub(crate) fn build_environment_cause(err: &str) -> Option<&'static str> {
    if err.contains("error[") || err.lines().any(|l| l.trim_start().starts_with("-->")) {
        return None;
    }
    const MARKERS: [(&str, &str); 9] = [
        ("No space left on device", "out of disk"),
        ("out of memory", "out of memory"),
        ("signal: 9", "killed (out of memory)"),
        ("Killed", "killed (out of memory)"),
        ("sccache is missing", "sccache missing from the image"),
        ("no cache home", "image records no cache home"),
        ("can't find crate for `std`", "toolchain component missing"),
        ("is not installed", "toolchain or component not installed"),
        ("command not found", "tool missing from the image"),
    ];
    MARKERS
        .iter()
        .find(|(m, _)| err.contains(m))
        .map(|(_, w)| *w)
}

/// What a failed workspace build leaves to read: the invocation, how it ended, how long it took,
/// and every compiler error whole (the output's tail when it carried none).
fn build_log(err: &str, rc: i32, wall: u64) -> String {
    let blocks = error_blocks(err);
    let body = if blocks.is_empty() {
        tail(err, 200)
    } else {
        blocks
    };
    format!(
        "command: cargo build -q --profile release --workspace --config profile.release.incremental=false\nexit: {rc}\nwall_secs: {wall}\n\n{body}\n"
    )
}

const FIXTURE_FAULT_TAIL: usize = 8;

/// The fixture step's own failure, as testenv recorded it in the pulled results.
fn fixture_fault_cause(results: &Path) -> Option<String> {
    let text = fs::read_to_string(results.join("fixture-fault.out")).ok()?;
    let head = text.lines().next()?.strip_prefix("FIXTURE-FAULT: ")?;
    let body: Vec<&str> = text
        .lines()
        .skip(2)
        .filter(|l| !l.trim().is_empty())
        .collect();
    let tail = body[body.len().saturating_sub(FIXTURE_FAULT_TAIL)..].join(" | ");
    Some(if tail.is_empty() {
        head.to_string()
    } else {
        format!("{head} [{tail}]")
    })
}

/// What round-vm names a pass that ended with no verdict from, in `round-fault.out`: the
/// fault, the config key a settings refusal names, and the tail of the VM script's log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RoundFault {
    pub cause: String,
    pub settings_key: Option<String>,
    pub tail: String,
}

pub(super) const ROUND_FAULT_FILE: &str = "round-fault.out";

pub(super) fn round_fault(results: &Path) -> Option<RoundFault> {
    let text = fs::read_to_string(results.join(ROUND_FAULT_FILE)).ok()?;
    let mut lines = text.lines();
    let cause = lines
        .next()?
        .strip_prefix("ROUND-FAULT: ")?
        .trim()
        .to_string();
    let rest: Vec<&str> = lines.collect();
    let settings_key = rest
        .first()
        .and_then(|l| l.strip_prefix("settings-key: "))
        .map(|k| k.trim().to_string());
    let tail = rest
        .iter()
        .skip_while(|l| !l.starts_with("--- "))
        .skip(1)
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    Some(RoundFault {
        cause,
        settings_key,
        tail,
    })
}

/// A setting the round VM refused is the fault of the member whose diff adds its key: present
/// at the member's tip and absent at the landing ref. Each such member is ejected with the
/// fault; when none is, the harness is named and no member is counted against.
#[allow(clippy::too_many_arguments)]
fn settings_refused(
    w: &World,
    by: &str,
    label: &str,
    c: &Ctx,
    path: &Path,
    batch: &str,
    f: &RoundFault,
    key: &str,
) -> i32 {
    let Some(base) = c.r.landref.as_deref() else {
        w.err(format!("queue {label}: cannot resolve the landing ref of {} to attribute {key} — the fault is counted against no member", c.r.name));
        return FAULT;
    };
    let members = match record_of(w, c, batch) {
        Ok(Some(kv)) => kv.members(),
        Ok(None) => Vec::new(),
        Err(e) => {
            w.err(format!("queue {label}: cannot read the members of {batch} to attribute {key}: {e} — the fault is counted against no member"));
            return FAULT;
        }
    };
    let has = |rev: &str| {
        w.git
            .grep_files(path, rev, key, "**")
            .unwrap_or_default()
            .iter()
            .any(|f| {
                w.git
                    .file_at(path, rev, f)
                    .is_some_and(|t| names_key(&t, key))
            })
    };
    let holders: Vec<Member> = if has(base) {
        Vec::new()
    } else {
        members.into_iter().filter(|m| has(&m.tip)).collect()
    };
    // A member stacked on another carries that one's key at its tip without adding it.
    let adders: Vec<Member> = holders
        .iter()
        .filter(|m| {
            !holders
                .iter()
                .any(|o| o.id != m.id && o.tip != m.tip && w.git.is_ancestor(path, &o.tip, &m.tip))
        })
        .cloned()
        .collect();
    if adders.is_empty() {
        w.err(format!("queue {label}: {key} was refused on the round VM and no member's diff adds it: the harness is the cause (the round VM's script or config does not provide it); no member is counted against"));
        w.out("fault-owner=harness");
        return infra_pass(
            w,
            label,
            c,
            batch,
            &format!("{key} was refused on the round VM: {}", f.cause),
        );
    }
    for m in adders {
        let reason = format!("{}'s diff adds {key}, which the round VM refused: {}\nThe VM script's log, last lines:\n{}", m.id, f.cause, f.tail);
        let rc = eject(
            w,
            by,
            batch,
            &m.id,
            Some(&c.r.name),
            &Text::Arg(reason),
            UNIT_RED,
            true,
            false,
            true,
            "",
            LeaseCheck::Inside,
        );
        if rc == OK {
            note_pass_end(c, std::slice::from_ref(&m.id), PassEnd::Ejected);
            w.out(format!("fault-owner={}", m.id));
        } else {
            w.err(format!(
                "queue {label}: could not eject {}, whose diff adds the refused {key} (rc={rc})",
                m.id
            ));
        }
    }
    FAULT
}

/// The members a CI entry's failure itself shows to be its cause, each with the words for its
/// red: the failure names the image or command the member's declaration changes, or a compile
/// error in a file only that member changes. A round VM that refused to start shows neither.
fn named_by_failure(
    w: &World,
    path: &Path,
    base: &str,
    members: &[Member],
    cause: &str,
    output: &str,
) -> Vec<(String, String)> {
    if base.is_empty() || cause.contains(VM_REFUSED_PREFIX) {
        return Vec::new();
    }
    let entry_at = |rev: &str| {
        w.git
            .file_at(path, rev, gate::own::DECL)
            .and_then(|t| gate::own::parse_ci_entry(&t))
    };
    let landed = entry_at(base);
    let mut named = Vec::new();
    let mut changed = |key: &str, of: fn(&gate::own::CiEntry) -> Option<&str>| {
        let was = landed.as_ref().and_then(of);
        let changers: Vec<(&Member, String)> = members
            .iter()
            .filter_map(|m| {
                let value = entry_at(&m.tip).as_ref().and_then(of)?.to_string();
                (Some(value.as_str()) != was && cause.contains(&value)).then_some((m, value))
            })
            .collect();
        // A member stacked on another carries that one's change without making it.
        for (m, value) in &changers {
            let carried = changers.iter().any(|(o, v)| {
                o.id != m.id
                    && v == value
                    && o.tip != m.tip
                    && w.git.is_ancestor(path, &o.tip, &m.tip)
            });
            if !carried {
                named.push((
                    m.id.clone(),
                    format!(
                        "{}'s diff changes {key} in {} to {value}, which the failure names: {cause}",
                        m.id,
                        gate::own::DECL
                    ),
                ));
            }
        }
    };
    changed("image", |e| e.image.as_deref());
    changed("ci_entry", |e| Some(&e.command));
    for (error, at) in build_errors(output) {
        let Some(file) = at.and_then(|a| a.split(':').next()) else {
            continue;
        };
        let changers: Vec<&Member> = members
            .iter()
            .filter(|m| {
                member_changes(w, path, base, &m.tip).is_some_and(|c| c.iter().any(|p| p == file))
            })
            .collect();
        if let [m] = changers[..] {
            named.push((
                m.id.clone(),
                format!(
                    "{}'s diff changes {file}, where the build failed: {error}",
                    m.id
                ),
            ));
        }
    }
    named.sort();
    named.dedup_by(|a, b| a.0 == b.0);
    named
}

/// Ejects the members `named` by the failure of a round in which no test ran.
fn eject_named(
    w: &World,
    by: &str,
    label: &str,
    c: &Ctx,
    batch: &str,
    why: &str,
    named: Vec<(String, String)>,
) -> i32 {
    for (id, evidence) in named {
        let rc = eject(
            w,
            by,
            batch,
            &id,
            Some(&c.r.name),
            &Text::Arg(format!("{evidence}\n{why}")),
            UNIT_RED,
            true,
            false,
            true,
            "",
            LeaseCheck::Inside,
        );
        if rc == OK {
            note_pass_end(c, std::slice::from_ref(&id), PassEnd::Ejected);
            w.out(format!("fault-owner={id}"));
        } else {
            w.err(format!(
                "queue {label}: could not eject {id}, which the failure names (rc={rc})"
            ));
        }
    }
    FAULT
}

/// Whether `text` holds `key` as a whole word: `FOO_X` is not named by `FOO_X_ROOT`.
fn names_key(text: &str, key: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    text.match_indices(key).any(|(i, _)| {
        !text[..i].chars().next_back().is_some_and(word)
            && !text[i + key.len()..].chars().next().is_some_and(word)
    })
}

/// The VM script's own reason outranks round-vm's refusal, which only reports the script's exit.
fn vm_fault_cause(err: &str) -> Option<String> {
    let last = |wanted: &[&str]| {
        err.lines()
            .rev()
            .map(str::trim)
            .find(|l| wanted.iter().any(|p| l.starts_with(p)))
    };
    last(&["round-vm: IMAGE-BUILD-FAILED", "round-vm: cannot"])
        .or_else(|| last(&[VM_REFUSED_PREFIX]))
        .map(str::to_string)
}

/// round-vm's `REFUSED_PREFIX`: the line naming why it exited 2.
const VM_REFUSED_PREFIX: &str = "round-vm: REFUSED: ";

/// `round-vm exited <rc>`, with the cause round-vm's stderr names.
pub(super) fn vm_exit_cause(rc: i32, err: &str) -> String {
    match vm_fault_cause(err) {
        Some(c) => format!("round-vm exited {rc}: {c}"),
        None => format!("round-vm exited {rc}"),
    }
}

const VM_STDERR_FILE: &str = "round-vm.stderr";

/// The round's results keep what round-vm said, whatever the pass came to.
pub(super) fn keep_vm_stderr(results: &Path, err: &str) {
    if let Err(e) =
        fs::create_dir_all(results).and_then(|()| fs::write(results.join(VM_STDERR_FILE), err))
    {
        eprintln!(
            "queue: {VM_STDERR_FILE} not kept in {}: {e}",
            results.display()
        );
    }
}

/// Consecutive passes that ran tests and ended without a verdict, with a member in common, that
/// make the member the cause.
const FAULTED_PASSES_RED: usize = 2;

/// The same machine's fault this many times in a row stops the repository's rounds.
const MACHINE_FAULTS_STOP: usize = 2;

fn machine_fault_of(c: &Ctx) -> PathBuf {
    rounds_dir(c).join(format!("machine-fault-{}", c.r.name))
}

/// The fault's first line without the words that differ between two runs of one failure.
fn fault_signature(why: &str) -> String {
    why.lines()
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .map(|t| match t.contains(|c: char| c.is_ascii_digit()) {
            true => "#",
            false => t,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Records a round in which no test ran and no member is at fault. The same fault twice in a row
/// stops the repository's rounds and tells the operator once; only a person starts them again.
fn note_machine_fault(w: &World, c: &Ctx, batch: &str, why: &str) {
    if scoped_stop::stop_for(&c.s.run, &c.r.name, ROUNDS_LANE).is_some() {
        return;
    }
    let file = machine_fault_of(c);
    let signature = fault_signature(why);
    let seen = fs::read_to_string(&file)
        .ok()
        .and_then(|t| {
            let (n, s) = t.split_once(' ')?;
            (s == signature).then(|| n.parse::<usize>().ok())?
        })
        .unwrap_or(0)
        + 1;
    if seen < MACHINE_FAULTS_STOP {
        if let Err(e) = write_atomic(&file, &format!("{seen} {signature}")) {
            w.err(format!(
                "queue: the machine fault of {batch} is not recorded: {e}"
            ));
        }
        return;
    }
    let refusal = why.lines().next().unwrap_or_default();
    let restart = format!("queue round start {} --by <owner> --reason <why>", c.r.name);
    let stopped = scoped_stop::pause_repo_typed(
        &c.s.run,
        &c.r.name,
        &[ROUNDS_LANE.to_string()],
        LC_ACTOR,
        &format!(
            "the same machine fault twice in a row: {}",
            one_line(refusal)
        ),
        "the cause is fixed and a person starts them",
        w.clock.now(),
        tsd::stop::Reason::Incident,
        None,
    );
    w.rounds.stop(&c.s.run, &c.r.name);
    if let Err(e) = stopped {
        w.err(format!(
            "queue: the rounds of {} could not be stopped: {e}",
            c.r.name
        ));
        return;
    }
    let _ = fs::remove_file(&file);
    w.err(format!(
        "queue: the rounds of {} are stopped: the same machine fault twice in a row; once the cause is fixed: {restart}",
        c.r.name
    ));
    w.lib.notify(
        &c.s.mailbox,
        &c.r.name,
        &format!(
            "Rounds of {} stopped, the same machine fault twice: {}",
            c.r.name,
            one_line(&bounded_text(refusal))
        ),
        &format!(
            "Round {batch} of {} is the second in a row in which no test ran, for the same reason. No member is implicated and nobody was ejected. No new round is cut and nothing retries on a timer. Once the cause is fixed, start them again with:\n\n  {restart}\n\nWhat the round said:\n{}",
            c.r.name,
            bounded_text(why)
        ),
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PassEnd {
    Faulted,
    Judged,
    Ejected,
}

impl PassEnd {
    fn word(self) -> &'static str {
        match self {
            PassEnd::Faulted => "fault",
            PassEnd::Judged => "judged",
            PassEnd::Ejected => "ejected",
        }
    }
}

fn ledger_of(c: &Ctx) -> PathBuf {
    rounds_dir(c).join(format!("pass-ledger-{}", c.r.name))
}

fn note_pass_end(c: &Ctx, ids: &[String], end: PassEnd) {
    use std::io::Write;
    if end != PassEnd::Faulted {
        let _ = fs::remove_file(machine_fault_of(c));
    }
    if ids.is_empty() {
        return;
    }
    if end != PassEnd::Faulted {
        for id in ids {
            if let Err(e) = spira_config::kept_suspects::settle(&c.s.run, &c.r.name, id) {
                eprintln!("queue: kept-suspect set of {id} not lifted: {e}");
            }
        }
    }
    let _ = fs::create_dir_all(rounds_dir(c));
    if let Ok(mut f) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(ledger_of(c))
    {
        let _ = writeln!(f, "{} {}", end.word(), ids.join(","));
    }
}

/// Passes in a row, newest first, that ended without a verdict with `id` aboard. A pass that
/// reached a verdict without `id` proves the machinery works and is skipped; a faulted pass
/// without it makes the fault the host's, so the run stops there.
fn faulted_run(c: &Ctx, id: &str) -> usize {
    let text = fs::read_to_string(ledger_of(c)).unwrap_or_default();
    let mut n = 0;
    for line in text.lines().rev() {
        let (end, ids) = line.split_once(' ').unwrap_or((line, ""));
        let aboard = ids.split(',').any(|m| m == id);
        match (aboard, end) {
            (true, "fault") => n += 1,
            (true, _) => break,
            (false, "fault") => break,
            (false, _) => {}
        }
    }
    n
}

/// The members of open round `batch`'s pass; none once it has ended. Err: the store could not say.
#[cfg(test)]
pub(crate) fn pass_members(w: &World, c: &Ctx, batch: &str) -> Result<Vec<String>, String> {
    Ok(record_of(w, c, batch)?.map_or_else(Vec::new, |kv| ids_of(&kv)))
}

fn ids_of(kv: &Kv) -> Vec<String> {
    kv.members().into_iter().map(|m| m.id).collect()
}

fn lost_vm_pass(w: &World, label: &str, batch: &str, err: &str) -> i32 {
    let why = "vm-lost: the round VM died under the pass";
    warn_unrecorded(
        w,
        label,
        batch,
        "the incomplete pass",
        pass_verdict_event(w, batch, &Verdict::Incomplete(why), false),
    );
    w.err(format!(
        "queue {label}: certify rc={VM_LOST}: INCOMPLETE reason={why}; the round is not judged\n{}",
        tail(err, 20)
    ));
    VM_LOST
}

/// The head's release was refused only by executables the worker has and a clean worker of its
/// executor lacks: no verdict, no member charged, and the next certify places the head again.
fn release_host_conflict_pass(w: &World, label: &str, c: &Ctx, batch: &str, err: &str) -> i32 {
    let why = "release-host-conflict: the head's release was refused by executables this worker has and a clean worker of its executor lacks";
    warn_unrecorded(
        w,
        label,
        batch,
        "the incomplete pass",
        pass_verdict_event(w, batch, &Verdict::Incomplete(why), false),
    );
    let shown = tail(err, 20);
    w.err(format!(
        "queue {label}: {why}; the round is not judged and no member is implicated\n{shown}"
    ));
    infra_pass(w, label, c, batch, &format!("{why}\n{shown}"))
}

const NO_OUTPUT_KEY: &str = "vm-no-output";

/// Whether the round's latest pass ended on a VM that never started it: the fault is the VM's, so
/// the round holds no red to weigh against its members.
fn vm_never_started(kv: &Kv) -> bool {
    kv.get(NO_OUTPUT_KEY)
        .and_then(|v| v.split_once(':'))
        .is_some_and(|(head, _)| Some(head) == kv.get("head"))
}

/// A pass whose VM produced no output is counted on the round, per head, and held against no
/// member. The second on one head is paged: a fresh VM did the same.
fn no_output_pass(w: &World, label: &str, c: &Ctx, batch: &str, err: &str) -> i32 {
    let why = format!("{NO_OUTPUT_KEY}: VM produced no output");
    warn_unrecorded(
        w,
        label,
        batch,
        "the incomplete pass",
        pass_verdict_event(w, batch, &Verdict::Incomplete(&why), false),
    );
    w.err(format!("queue {label}: certify rc={VM_NO_OUTPUT}: INCOMPLETE reason={why}; the round is not judged, no member is implicated\n{}", tail(err, 20)));
    w.out(format!("fault={NO_OUTPUT_KEY}"));
    let _g = match lock(w, label, c) {
        Ok(g) => g,
        Err(_) => return VM_NO_OUTPUT,
    };
    let Ok(mut kv) = load(w, label, c, batch) else {
        return VM_NO_OUTPUT;
    };
    let head = kv.get("head").unwrap_or("").to_string();
    let n = kv
        .get(NO_OUTPUT_KEY)
        .and_then(|v| v.split_once(':'))
        .filter(|(h, _)| *h == head)
        .and_then(|(_, n)| n.parse::<u32>().ok())
        .unwrap_or(0)
        + 1;
    set(&mut kv, NO_OUTPUT_KEY, &format!("{head}:{n}"));
    if save(w, label, c, &kv).is_err() {
        return VM_NO_OUTPUT;
    }
    note_machine_fault(w, c, batch, &why);
    VM_NO_OUTPUT
}

/// The `ROUND-FAULT:` line of a pass that faulted in its own setup: it names a setup phase and the
/// pass left no suite or test phase result. `None` for any pass that ran something.
fn setup_fault(results: &Path, ran_suites: bool) -> Option<String> {
    if ran_suites
        || round_codes::RAN_PAST_SETUP
            .iter()
            .any(|f| results.join(f).exists())
    {
        return None;
    }
    let text = fs::read_to_string(results.join(ROUND_FAULT_FILE)).ok()?;
    round_codes::setup_fault_line(&text).map(str::to_string)
}

/// A pass that faulted in its own setup holds no verdict and implicates no member: it is not
/// counted toward any ejection and its identity is not remembered. certify exits [`SETUP_FAULT`],
/// and the round is certified again by its driver.
fn setup_fault_pass(w: &World, label: &str, c: &Ctx, batch: &str, line: &str, err: &str) -> i32 {
    warn_unrecorded(
        w,
        label,
        batch,
        "the incomplete pass",
        pass_verdict_event(w, batch, &Verdict::Incomplete(&bounded_text(line)), false),
    );
    w.err(format!("queue {label}: certify rc={SETUP_FAULT}: INCOMPLETE {line}; the pass faulted in its setup before any suite or test phase ran, so the round is not judged and no member is implicated\n{}", tail(err, 20)));
    w.out(format!("fault={SETUP_FAULT_KEY}"));
    w.out(line);
    if let Ok(_g) = lock(w, label, c) {
        note_machine_fault(w, c, batch, line);
    }
    SETUP_FAULT
}

const SETUP_FAULT_KEY: &str = "setup-fault";

const EXECUTOR_UNAVAILABLE: &str = "runner.unavailable";

fn executor_unavailable(results: &Path) -> bool {
    results.join(EXECUTOR_UNAVAILABLE).exists()
}

/// The round executor could not be reached: no verdict, no member charged, and the pass is
/// still open there under its identifier, which the next certify asks for again.
fn unavailable_pass(w: &World, label: &str, c: &Ctx, batch: &str, pass: &str) -> i32 {
    let why = format!(
        "the round executor is unreachable; pass {pass} stays open there and the next certify asks for it again"
    );
    w.err(format!("queue {label}: {why}; the round is not judged"));
    infra_pass(w, label, c, batch, &why)
}

/// The line by which the round's driver learns that the machine, not a member, left no verdict.
const INFRA_FAULT: &str = "fault=infra-fault";

/// The probe's line from a pass refused because its test daemon was not ready.
fn test_daemon_unready(results: &Path) -> Option<String> {
    let text = fs::read_to_string(results.join(round_codes::TEST_DAEMON_UNREADY_FILE)).ok()?;
    Some(one_line(text.trim()))
}

/// A daemon no bead's change can restore is the infrastructure's fault, never a member's.
fn test_daemon_pass(w: &World, label: &str, c: &Ctx, batch: &str, line: &str, err: &str) -> i32 {
    let why = format!("the test daemon was not ready: {line}");
    warn_unrecorded(
        w,
        label,
        batch,
        "the incomplete pass",
        pass_verdict_event(w, batch, &Verdict::Incomplete(&bounded_text(&why)), false),
    );
    w.err(format!(
        "queue {label}: {why}; the round is not judged and no member is implicated\n{}",
        tail(err, 20)
    ));
    w.out(&why);
    infra_pass(w, label, c, batch, &why)
}

/// A pass the infrastructure left unjudged (no VM, boot, checkout, image or test daemon) holds no
/// verdict, so it touches no member and no pass ledger.
fn infra_pass(w: &World, label: &str, c: &Ctx, batch: &str, why: &str) -> i32 {
    w.out(INFRA_FAULT);
    if let Ok(_g) = lock(w, label, c) {
        note_machine_fault(w, c, batch, why);
    }
    FAULT
}

/// No pass may take a VM without the round's deny list.
fn deny_list_unresolved(w: &World, by: &str, label: &str, c: &Ctx, batch: &str, e: &str) -> i32 {
    let why = format!("the deny list could not be resolved: {e}");
    warn_unrecorded(
        w,
        label,
        batch,
        "the incomplete pass",
        pass_verdict_event(w, batch, &Verdict::Incomplete(&bounded_text(&why)), false),
    );
    w.err(format!("queue {label}: {why}; the round is not judged"));
    faulted_pass(w, by, label, c, batch, &why, None, UNIT_RED, false)
}

/// round-vm judged the pass but the queue cannot read it: the reader is at fault, so no member is
/// counted, ejected or ledgered, and the operator is told.
fn unread_verdict_pass(
    w: &World,
    label: &str,
    c: &Ctx,
    batch: &str,
    verdict: &str,
    why: &str,
    results: &Path,
) -> i32 {
    w.out("fault=unread-verdict");
    w.err(format!(
        "queue {label}: round-vm judged the pass {verdict}; no member is counted"
    ));
    w.lib.notify(
        &c.s.mailbox,
        &c.r.name,
        &format!(
            "Round {batch}: round-vm judged the pass {verdict} and the queue could not read it"
        ),
        &format!(
            "{why}\nresults: {}\nNo member was ejected and nothing was written to the pass ledger.",
            results.display()
        ),
    );
    FAULT
}

pub(super) const STEP_INPUTS_RECORD: &str = "step-inputs.jsonl";

/// What one step that ended a pass without a verdict judges: the paths of its inputs, its own
/// program among them.
#[derive(serde::Deserialize)]
struct StepInputs {
    step: String,
    inputs: Vec<String>,
}

fn step_inputs(results: &Path) -> Result<Vec<StepInputs>, String> {
    let Ok(text) = fs::read_to_string(results.join(STEP_INPUTS_RECORD)) else {
        return Ok(Vec::new());
    };
    let mut steps = Vec::new();
    for l in text.lines() {
        let step: StepInputs = serde_json::from_str(l).map_err(|e| {
            format!("{STEP_INPUTS_RECORD} holds a line that is not a step's inputs ({e}): {l}")
        })?;
        if !step.inputs.is_empty() {
            steps.push(step);
        }
    }
    Ok(steps)
}

fn reaches(input: &str, path: &str) -> bool {
    let dir = input.trim_end_matches('/');
    path == dir || path.strip_prefix(dir).is_some_and(|r| r.starts_with('/'))
}

/// The step, input and changed path through which `changed` reaches a reported input.
fn first_reach<'a>(
    steps: &'a [StepInputs],
    changed: &'a [String],
) -> Option<(&'a str, &'a str, &'a str)> {
    steps.iter().find_map(|s| {
        s.inputs.iter().find_map(|i| {
            changed
                .iter()
                .find(|p| reaches(i, p))
                .map(|p| (s.step.as_str(), i.as_str(), p.as_str()))
        })
    })
}

/// The paths `tip` changes against the round's base; None when git cannot say.
fn member_changes(w: &World, path: &Path, base: &str, tip: &str) -> Option<Vec<String>> {
    let from = w
        .git
        .merge_base(path, base, tip)
        .unwrap_or_else(|| base.to_string());
    w.git
        .numstat(path, &from, tip)
        .ok()
        .map(|v| v.into_iter().map(|(p, ..)| p).collect())
}

fn inputs_shown(steps: &[StepInputs]) -> String {
    steps
        .iter()
        .map(|s| format!("{}: {}", s.step, s.inputs.join(" ")))
        .collect::<Vec<_>>()
        .join("; ")
}

/// The pass of `batch` ended without a verdict. When tests ran, each member that has now been
/// aboard for [`FAULTED_PASSES_RED`] such passes is ejected, unless that is every member of a
/// multi-member pass. When `results` reports the inputs of the steps that faulted, only a suspect
/// whose diff reaches one is ejected. When no test ran, those inputs are the only ground for an
/// eject, and a pass that charges nobody is the machine's fault.
#[allow(clippy::too_many_arguments)]
fn faulted_pass(
    w: &World,
    by: &str,
    label: &str,
    c: &Ctx,
    batch: &str,
    why: &str,
    results: Option<&Path>,
    suite: &str,
    tests_ran: bool,
) -> i32 {
    let steps = match results.map(step_inputs).transpose() {
        Ok(steps) => steps.unwrap_or_default(),
        Err(e) => {
            w.err(format!(
                "queue {label}: {e} — the fault is counted against no member"
            ));
            return match tests_ran {
                true => FAULT,
                false => infra_pass(w, label, c, batch, why),
            };
        }
    };
    if !tests_ran && steps.is_empty() {
        return infra_pass(w, label, c, batch, why);
    }
    if tests_ran {
        let _ = fs::remove_file(machine_fault_of(c));
    }
    let members = match record_of(w, c, batch) {
        Ok(kv) => kv.map_or_else(Vec::new, |kv| kv.members()),
        Err(e) => {
            w.err(format!("queue {label}: cannot tell which members rode the faulted pass of {batch}: {e} — the fault is counted against no member"));
            return FAULT;
        }
    };
    let ids: Vec<String> = members.iter().map(|m| m.id.clone()).collect();
    note_pass_end(c, &ids, PassEnd::Faulted);
    let suspects: Vec<(&Member, usize)> = members
        .iter()
        .map(|m| (m, faulted_run(c, &m.id)))
        .filter(|(_, n)| *n >= FAULTED_PASSES_RED)
        .collect();
    let mut evidence: BTreeMap<String, String> = BTreeMap::new();
    let mut charged: Vec<(&Member, usize)> = suspects.clone();
    if !steps.is_empty() {
        let base = record_of(w, c, batch)
            .ok()
            .flatten()
            .and_then(|kv| kv.get("base").map(str::to_string))
            .filter(|b| !b.is_empty())
            .or_else(|| c.r.landref.clone());
        let (Some(base), Some(path)) = (base, c.r.path.as_deref()) else {
            w.err(format!("queue {label}: cannot resolve the round's base or the repository of {} to attribute the fault — the fault is counted against no member", c.r.name));
            return FAULT;
        };
        let mut reaching = 0;
        charged.clear();
        let mut kept = Vec::new();
        for m in &members {
            let Some(changed) = member_changes(w, path, &base, &m.tip) else {
                w.err(format!("queue {label}: cannot read what {} changes against {base} to attribute the fault — it is counted against no member", m.id));
                return FAULT;
            };
            let reach = first_reach(&steps, &changed);
            reaching += usize::from(reach.is_some());
            let Some(n) = suspects.iter().find(|(s, _)| s.id == m.id).map(|(_, n)| *n) else {
                continue;
            };
            match reach {
                Some((step, input, p)) => {
                    evidence.insert(
                        m.id.clone(),
                        format!("{}'s diff changes {p}, which reaches {input}, an input of {step}, the step that left the pass without a verdict.", m.id),
                    );
                    charged.push((m, n));
                }
                None => kept.push(m),
            }
        }
        for m in kept {
            w.lib.comment(
                &m.id,
                &format!(
                    "{} kept in the queue: a pass of {} ended without a verdict with it aboard, and its diff reaches none of the inputs the faulting step reports ({}), so the fault is not its evidence.\nThe latest pass: {why}",
                    m.id,
                    c.r.name,
                    inputs_shown(&steps)
                ),
            );
        }
        if reaching == 0 {
            let named: Vec<&str> = steps.iter().map(|s| s.step.as_str()).collect();
            let host = format!(
                "{} [{}: no member's diff reaches its inputs ({}); the fault is the host's]\n{why}",
                why.lines().next().unwrap_or_default(),
                named.join(", "),
                inputs_shown(&steps)
            );
            return infra_pass(w, label, c, batch, &host);
        }
    }
    let every_member = charged.len() == ids.len() && ids.len() > 1;
    if every_member || (!steps.is_empty() && charged.len() > 1) {
        let why_inseparable = if steps.is_empty() {
            "the fault reports no inputs and every member is a suspect".to_string()
        } else {
            format!("each diff reaches {}", inputs_shown(&steps))
        };
        keep_suspects(w, c, batch, why, &why_inseparable, &charged);
        return match tests_ran {
            true => FAULT,
            false => infra_pass(w, label, c, batch, why),
        };
    }
    if !tests_ran && charged.is_empty() {
        return infra_pass(w, label, c, batch, why);
    }
    for (m, n) in charged {
        let id = &m.id;
        let reason = match evidence.get(id) {
            Some(e) => format!("{e}\nIt was aboard {n} consecutive passes of {} that ended without a verdict, and no pass without it faulted.\nThe latest pass: {why}", c.r.name),
            None => format!(
                "{id} was aboard {n} consecutive passes of {} that ended without a verdict, and no pass without it faulted: the member is the cause, not the infrastructure.\nThe latest pass: {why}",
                c.r.name
            ),
        };
        let rc = eject(
            w,
            by,
            batch,
            id,
            Some(&c.r.name),
            &Text::Arg(reason),
            suite,
            true,
            false,
            true,
            "",
            LeaseCheck::Inside,
        );
        if rc == OK {
            note_pass_end(c, std::slice::from_ref(id), PassEnd::Ejected);
        } else {
            w.err(format!(
                "queue {label}: could not eject {id}, {n} faulted passes running (rc={rc})"
            ));
        }
    }
    FAULT
}

/// Keeps every suspect the evidence does not separate: each gets a note, and the set is recorded
/// for the cut, which takes no two of them into one round until one is settled.
fn keep_suspects(
    w: &World,
    c: &Ctx,
    batch: &str,
    why: &str,
    inseparable_because: &str,
    suspects: &[(&Member, usize)],
) {
    let members: Vec<String> = suspects.iter().map(|(m, _)| m.id.clone()).collect();
    if let Err(e) = spira_config::kept_suspects::keep(
        &c.s.run,
        &c.r.name,
        spira_config::kept_suspects::KeptSet {
            round: batch.to_string(),
            members: members.clone(),
        },
    ) {
        w.err(format!(
            "queue: cannot record the kept suspects of {batch}: {e}"
        ));
    }
    for id in &members {
        let others: Vec<&str> = members
            .iter()
            .filter(|m| *m != id)
            .map(String::as_str)
            .collect();
        w.lib.comment(
            id,
            &format!(
                "{id} kept in the queue: a pass of {} ended without a verdict with it aboard, as it did with {}, and nothing separates them: {inseparable_because}. No later round of {} carries two of them together until one is ejected, lands, or rides a pass that ends with a verdict.\nThe latest pass: {why}",
                c.r.name,
                others.join(", "),
                c.r.name
            ),
        );
    }
}

/// Why a pass whose tree was refused did not build the tree the round was cut for, when the
/// landing ref moved off the round's head: the old base, the new one and the landing between.
fn base_moved_cause(w: &World, c: &Ctx, path: &Path, head: &str, err: &str) -> Option<String> {
    if !err.contains(spira_config::cut_hold::TREE_MISMATCH) {
        return None;
    }
    let new = w.git.rev_parse(path, c.r.landref.as_deref()?)?;
    if w.git.is_ancestor(path, &new, head) {
        return None;
    }
    let old = w.git.merge_base(path, &new, head)?;
    let landing = w
        .git
        .log_range(path, &format!("{old}..{new}"))
        .ok()
        .and_then(|l| l.into_iter().next())
        .map(|l| {
            format!(
                "{} {}",
                l.sha.chars().take(7).collect::<String>(),
                l.subject
            )
        })
        .unwrap_or_else(|| "a landing no log names".into());
    Some(format!("base moved from {old} to {new} by {landing}"))
}

/// The base moved under a round whose pass found its tree not the expected one: rebuild the
/// round on the new base once, to be certified again. No member is charged with the pass.
fn rebuild_on_moved_base(
    w: &World,
    by: &str,
    label: &str,
    c: &Ctx,
    path: &Path,
    batch: &str,
    why: &str,
) -> i32 {
    w.err(format!("queue {label}: {why}; the round is not judged"));
    let _g = match lock(w, label, c) {
        Ok(g) => g,
        Err(rc) => return rc,
    };
    let Ok(mut kv) = load(w, label, c, batch) else {
        return FAIL;
    };
    match remerge_if_moved(w, by, label, c, path, batch, &mut kv) {
        Some((_, rc)) if rc == FAIL => super::LAND_BASE_MOVED,
        Some((_, rc)) => rc,
        None => FAIL,
    }
}

pub(super) use spira_config::sendback::tail;

/// A pass a cap cut off, for the handler that certifies it once more.
struct Cut {
    unreached: usize,
    /// A `ci_entry` round's own account of the cut; a harness round's is its suite counts.
    why: Option<String>,
    tests_ran: bool,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn certify(
    w: &World,
    by: &str,
    batch: &str,
    repo: Option<&str>,
    attest: Option<&str>,
    attested_ran: Option<usize>,
    rehead: Option<&str>,
    host_only: bool,
    lease: LeaseCheck,
) -> i32 {
    let label = "round certify";
    let Ok((c, path)) = local_ctx(w, label, repo) else {
        return FAIL;
    };
    if idents(w, label, &[("batch id", batch)]).is_err() || require_lc(w, label).is_err() {
        return FAIL;
    }
    if let Err(rc) = lease.guard(w, label, &c, batch) {
        return rc;
    }
    let _certify = match crate::lock::try_certify_lock(&c.s.queue_dir, &c.r.name, batch) {
        crate::lock::Acquire::Held(g) => g,
        crate::lock::Acquire::Busy => {
            let held = crate::lock::certify_holder(&c.s.queue_dir, &c.r.name, batch);
            w.err(format!(
                "queue {label}: round {batch} is already being certified ({held}) — refused"
            ));
            return CERTIFY_BUSY;
        }
        crate::lock::Acquire::Unopenable => {
            w.err(format!(
                "queue {label}: cannot open the certify lock of round {batch} — refused"
            ));
            return FAIL;
        }
    };
    prune_round_results(w, &c, batch);
    let mut over = None;
    let mut rc = certify_pass(
        w,
        by,
        label,
        &c,
        &path,
        batch,
        attest,
        attested_ran,
        rehead,
        host_only,
        &mut over,
    );
    while let Some(Cut {
        unreached,
        why,
        tests_ran,
    }) = over.take()
    {
        let _g = match lock(w, label, &c) {
            Ok(g) => g,
            // A busy lock keeps its own exit (LOCK_BUSY), so a caller retries on the code.
            Err(rc) => return rc,
        };
        let Ok(mut kv) = load(w, label, &c, batch) else {
            return FAIL;
        };
        let head = kv.get("head").unwrap_or("").to_string();
        let first = kv
            .get("over-cap")
            .and_then(|v| v.split_once(':'))
            .filter(|(h, _)| *h == head)
            .and_then(|(_, n)| n.parse::<usize>().ok());
        let Some(first) = first else {
            set(&mut kv, "over-cap", &format!("{head}:{unreached}"));
            if save(w, label, &c, &kv).is_err() {
                return FAIL;
            }
            w.err(format!("queue {label}: FAULT over-cap round={batch} head={head} unreached={unreached} — no member is implicated; re-certifying once"));
            w.out(format!("fault=over-cap unreached={unreached}"));
            drop(_g);
            rc = certify_pass(
                w,
                by,
                label,
                &c,
                &path,
                batch,
                None,
                attested_ran,
                None,
                host_only,
                &mut over,
            );
            continue;
        };
        w.err(format!("queue {label}: CAPACITY FAULT over-cap twice round={batch} head={head} unreached={first},{unreached} — no member is implicated, nobody is ejected; the round stays open"));
        w.out(format!("fault=capacity unreached={first},{unreached}"));
        if !tests_ran {
            let cut = why.as_deref().unwrap_or("over-cap before any suite ran");
            note_machine_fault(w, &c, batch, cut);
        }
        if kv.get("capacity-paged") != Some(head.as_str()) {
            let pass = w.lc.batch_pass(batch).map_or(0, |(n, _)| n);
            let results = rounds_dir(&c).join(format!("{batch}.results"));
            let cut = match &why {
                Some(why) => format!("was cut on both passes of {head}, the last by: {why}"),
                None => format!(
                    "hit testenv's suite cap on both passes of {head}: unreached {first} then {unreached}, suite_cap_s={}",
                    suite_cap_s(&results).unwrap_or_else(|| "?".into())
                ),
            };
            w.lib.notify(
                &c.s.mailbox,
                &c.r.name,
                &format!("Round {batch} over-cap twice on {head}"),
                &format!(
                    "Round {batch} of {} {cut}; passes {} and {pass}. No member is implicated and nobody was ejected; the round stays open. Capacity or the cap is the Concierge's to tune. Results: {}",
                    c.r.name,
                    pass.saturating_sub(1),
                    results.display()
                ),
            );
            set(&mut kv, "capacity-paged", &head);
            let _ = save(w, label, &c, &kv);
        }
        return FAULT;
    }
    rc
}

/// A pass on the tips of the last one, while its red's mender works, would only repeat the red.
fn held_by_mender(w: &World, label: &str, batch: &str, kv: &Kv) -> Option<i32> {
    let moved = kv
        .get(PASS_MEMBERS)
        .is_some_and(|m| m != render_members(&kv.members()));
    if moved {
        return None;
    }
    let live = match w.lc.live_mends(batch) {
        Ok(live) => live,
        Err(e) => {
            w.err(format!(
                "queue {label}: cannot read the menders of {batch}: {e} — no pass was started"
            ));
            return Some(FAIL);
        }
    };
    if live.is_empty() {
        return None;
    }
    let Some((pass, _)) = w.lc.batch_pass(batch) else {
        w.err(format!(
            "queue {label}: cannot read which pass {batch} is on — no pass was started"
        ));
        return Some(FAIL);
    };
    let reds: Vec<&str> = live
        .iter()
        .filter(|(p, _)| pass > 0 && *p == pass)
        .map(|(_, suite)| suite.as_str())
        .collect();
    if reds.is_empty() {
        return None;
    }
    w.err(format!(
        "queue {label}: the mender of {} is still working on pass {pass} of {batch} — no pass was started on the same tips",
        reds.join(", ")
    ));
    Some(MENDER_LIVE)
}

/// Whether `head` is the recorded base with the recorded members merged in and nothing else:
/// every member tip is under it, and each commit it adds over the base that is not a merge belongs
/// to a member.
fn members_merged_on_base(w: &World, path: &Path, kv: &Kv, head: &str) -> bool {
    let base = kv.get("base").unwrap_or("");
    let members = kv.members();
    if base.is_empty()
        || members.is_empty()
        || !w.git.is_ancestor(path, base, head)
        || !members
            .iter()
            .all(|m| w.git.is_ancestor(path, &m.tip, head))
    {
        return false;
    }
    let Ok(added) = w.git.log_range(path, &format!("{base}..{head}")) else {
        return false;
    };
    added.iter().all(|c| {
        c.parents.len() > 1
            || members
                .iter()
                .any(|m| w.git.is_ancestor(path, &c.sha, &m.tip))
    })
}

const EJECTED_TIPS: &str = "ejected-tips";

/// Set by an eject that stopped a running pass: the tree still holds the ejected members, and the
/// next certify rebuilds it from the recorded members once the stopped pass no longer uses it.
const REBUILD_OWED: &str = "rebuild-owed";

/// The ejected members whose recorded tip is in the round worktree's `HEAD` and not in the base.
fn ejected_still_in_tree(w: &World, path: &Path, wt: &Path, kv: &Kv) -> Vec<(String, String)> {
    let Some(head) = w.git.rev_parse(wt, "HEAD") else {
        return Vec::new();
    };
    let base = kv.get("base").unwrap_or("");
    kv.get(EJECTED_TIPS)
        .unwrap_or("")
        .split_whitespace()
        .filter_map(|p| p.split_once(':'))
        .filter(|(_, tip)| {
            w.git.is_ancestor(path, tip, &head)
                && (base.is_empty() || !w.git.is_ancestor(path, tip, base))
        })
        .map(|(id, tip)| (id.to_string(), tip.to_string()))
        .collect()
}

fn refuse_ejected_in_tree(
    w: &World,
    label: &str,
    batch: &str,
    wt: &Path,
    held: &[(String, String)],
) -> i32 {
    let named: Vec<String> = held
        .iter()
        .map(|(id, tip)| format!("{id} ({tip})"))
        .collect();
    w.err(format!(
        "queue {label}: refused — the round worktree {} still holds ejected member(s) of {batch}: {}; no pass ran. Rebuild the worktree from the recorded members (the next certify adopts it), or `queue round abandon {batch}`",
        wt.display(),
        named.join(", ")
    ));
    FAIL
}

/// Each registered round check's own result in `results`: the names that went red, and those
/// that left no verdict (a missing or unreadable result is no verdict).
fn check_verdicts(
    results: &Path,
    p: &spira_config::check_policy::CheckPolicy,
) -> (Vec<String>, Vec<String>) {
    let (mut reds, mut unjudged) = (Vec::new(), Vec::new());
    for check in &p.round_check {
        let status = fs::read_to_string(results.join(
            spira_config::check_policy::RoundRun::result_file(&check.name),
        ))
        .ok()
        .and_then(|t| t.split_whitespace().next().map(str::to_string));
        match status.as_deref() {
            Some("ok") => {}
            Some("red") => reds.push(check.name.clone()),
            _ => unjudged.push(check.name.clone()),
        }
    }
    (reds, unjudged)
}

/// What a run of the registered round checks did: the round VM's own account, the checks that
/// went red and those that left no verdict.
pub(super) struct Ran {
    pub(super) out: crate::ports::RunOut,
    pub(super) reds: Vec<String>,
    pub(super) unjudged: Vec<String>,
    pub(super) wall: u64,
}

/// Runs every registered round check on `wt` on a round VM and reads each one's own result from
/// `results`; the one run both a round's pass and a staged round's pass make.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_round_checks(
    w: &World,
    c: &Ctx,
    batch: &str,
    wt: &Path,
    p: &spira_config::check_policy::CheckPolicy,
    results: &Path,
    deny_path: &Path,
    pass: Option<&str>,
) -> Ran {
    let began = w.clock.now();
    let out = w.scripts.policy_round_vm(
        wt,
        results,
        &p.round_run(),
        (batch, &c.r.name),
        c.s.round_wall_secs,
        &handle_of(c, batch),
        deny_path,
        pass,
    );
    let _ = fs::remove_file(handle_of(c, batch));
    keep_vm_stderr(results, &out.err);
    let wall = w.clock.now().saturating_sub(began);
    let (reds, unjudged) = check_verdicts(results, p);
    Ran {
        out,
        reds,
        unjudged,
        wall,
    }
}

/// What a pass of the registered round checks was earned under, read when the pass started.
pub(super) struct PolicyPass {
    pub(super) identity: String,
    pub(super) record: Vec<String>,
    pub(super) fixtures: Vec<(String, String)>,
}

/// The registered round checks of the repository, or why they cannot be read; a repository
/// with no policy has neither.
pub(super) type PolicyRead = Result<Option<spira_config::check_policy::CheckPolicy>, String>;

/// What a native pass of the registered round checks decided before the common ending.
struct Native {
    reds: Vec<String>,
    ran: usize,
    timings: Timings,
    earned: Option<PolicyPass>,
}

/// The refusal to treat `head`'s tree as certified under `policy`, or `None` when a recorded
/// pass of the registered round checks for that tree is in force.
fn round_evidence_gap(
    w: &World,
    c: &Ctx,
    policy: &spira_config::check_policy::CheckPolicy,
    tree: Option<&str>,
) -> Option<String> {
    let Some(tree) = tree else {
        return Some("the round head's tree cannot be read".into());
    };
    match super::land::round_cert(w, &c.r.name, &c.s, tree) {
        Some(cert) if cert.source == gate::cert::Source::Round => {
            gate::cert::round_evidence_gap(policy, &cert)
        }
        _ => Some(format!(
            "no pass of the registered round checks is recorded for tree {tree} under round identity {}; run `queue round certify <batch>` to earn it",
            policy.round_identity()
        )),
    }
}

/// Why the pass ran no check where it ran, if it said so.
fn refused_where_it_ran(results: &Path) -> Option<String> {
    use spira_config::check_policy::{FIXTURES_REFUSED, ISOLATION_REFUSED};
    [FIXTURES_REFUSED, ISOLATION_REFUSED]
        .iter()
        .find_map(|f| fs::read_to_string(results.join(f)).ok())
        .map(|why| why.trim().to_string())
}

/// A pass that has no verdict because the registered policy, a fixture or the place it ran cannot
/// be trusted: the operator's to repair, so no member is counted against it.
fn no_verdict_pass(w: &World, label: &str, c: &Ctx, batch: &str, why: &str) -> i32 {
    warn_unrecorded(
        w,
        label,
        batch,
        "the incomplete pass",
        pass_verdict_event(w, batch, &Verdict::Incomplete(&bounded_text(why)), false),
    );
    say_fault(w, why);
    w.err(format!(
        "queue {label}: {why}; the round is not judged, no check ran and no member is implicated"
    ));
    infra_pass(w, label, c, batch, why)
}

/// Runs the registered round checks on the round's head, once each, on a round VM. The tree's
/// own declaration is never consulted.
#[allow(clippy::too_many_arguments)]
fn native_round_pass(
    w: &World,
    by: &str,
    label: &str,
    c: &Ctx,
    batch: &str,
    wt: &Path,
    policy: &PolicyRead,
    reuse: bool,
    over: &mut Option<Cut>,
    sent: &mut Sent,
) -> Result<Native, i32> {
    let p = match policy {
        Ok(Some(p)) => p,
        Ok(None) => unreachable!("a native pass is of a repository with a policy"),
        Err(e) => {
            return Err(no_verdict_pass(
                w,
                label,
                c,
                batch,
                &format!("the registered check policy of {} cannot be read: {e}; the tree's own declaration is never run in its place", c.r.name),
            ))
        }
    };
    let identity = p.round_identity();
    if reuse {
        return Ok(Native {
            reds: vec![],
            ran: p.round_check.len(),
            timings: Timings {
                suites_s: 0,
                build_s: 0,
            },
            earned: None,
        });
    }
    let fixtures = p.verify_round_fixtures().map_err(|e| {
        no_verdict_pass(
            w,
            label,
            c,
            batch,
            &format!("{e}; the fixture is the host's, so no check started and nothing is charged to a member"),
        )
    })?;
    let results = rounds_dir(c).join(format!("{batch}.results"));
    spira_config::red_pass::keep(
        &results,
        &spira_config::red_pass::dir(&rounds_dir(c), batch),
    );
    let _ = fs::remove_dir_all(&results);
    let _ = fs::create_dir_all(&results);
    let deny_path = results.join(DENY_LIST);
    if let Err(e) = w
        .scripts
        .deny_list(w.clock.now())
        .and_then(|text| write_atomic(&deny_path, &text))
    {
        say_fault(w, &format!("the deny list could not be resolved: {e}"));
        return Err(deny_list_unresolved(w, by, label, c, batch, &e));
    }
    let Ran {
        out,
        reds,
        unjudged,
        wall,
    } = run_round_checks(
        w,
        c,
        batch,
        wt,
        p,
        &results,
        &deny_path,
        sent.pass.as_deref(),
    );
    if let Some(pass) = sent
        .pass
        .as_deref()
        .filter(|_| executor_unavailable(&results))
    {
        sent.unavailable = true;
        return Err(unavailable_pass(w, label, c, batch, pass));
    }
    if let Some(why) = refused_where_it_ran(&results) {
        return Err(no_verdict_pass(w, label, c, batch, &why));
    }
    if let Some(why) = ci_entry_cut(
        &results,
        out.rc,
        wall,
        c.s.round_wall_secs,
        c.s.preflight_limit_secs,
    ) {
        warn_unrecorded(
            w,
            label,
            batch,
            "the incomplete pass",
            pass_verdict_event(w, batch, &Verdict::Incomplete(&bounded_text(&why)), false),
        );
        say_fault(w, &why);
        w.err(format!(
            "queue {label}: {why}; the round is not judged\n{}",
            tail(&format!("{}{}", out.out, out.err), 40)
        ));
        *over = Some(Cut {
            unreached: 0,
            why: Some(why),
            tests_ran: true,
        });
        return Err(FAULT);
    }
    if out.rc == VM_LOST {
        say_fault(w, "vm-lost: the round VM died under the pass");
        return Err(lost_vm_pass(w, label, batch, &out.err));
    }
    if !unjudged.is_empty() {
        let why = format!(
            "round check {} left no verdict ({})",
            unjudged.join(","),
            round_fault(&results).map_or_else(
                || vm_exit_cause(out.rc, &out.err),
                |f| format!("round-vm exited {}: {}", out.rc, f.cause)
            )
        );
        warn_unrecorded(
            w,
            label,
            batch,
            "the incomplete pass",
            pass_verdict_event(w, batch, &Verdict::Incomplete(&bounded_text(&why)), false),
        );
        let shown = tail(&format!("{}{}", out.out, out.err), 40);
        w.err(format!(
            "queue {label}: {why}; the round is not judged\n{shown}"
        ));
        say_fault(w, &why);
        return Err(faulted_pass(
            w,
            by,
            label,
            c,
            batch,
            &format!("{why}\n{shown}"),
            Some(&results),
            &unjudged[0],
            unjudged.len() < p.round_check.len(),
        ));
    }
    let record = p.round_check_record();
    Ok(Native {
        earned: reds.is_empty().then_some(PolicyPass {
            identity,
            record,
            fixtures,
        }),
        reds,
        ran: p.round_check.len(),
        timings: Timings {
            suites_s: wall,
            build_s: 0,
        },
    })
}

/// The pass a certify sent to the repository's round executor: acknowledged once its verdict is
/// on the record, never while the executor could not be reached.
#[derive(Default)]
struct Sent {
    pass: Option<String>,
    /// The executor `pass` was sent to.
    executor: Option<String>,
    unavailable: bool,
}

#[allow(clippy::too_many_arguments)]
fn certify_pass(
    w: &World,
    by: &str,
    label: &str,
    c: &Ctx,
    path: &Path,
    batch: &str,
    attest: Option<&str>,
    attested_ran: Option<usize>,
    rehead: Option<&str>,
    host_only: bool,
    over: &mut Option<Cut>,
) -> i32 {
    let mut sent = Sent::default();
    let rc = certify_pass_run(
        w,
        by,
        label,
        c,
        path,
        batch,
        attest,
        attested_ran,
        rehead,
        host_only,
        over,
        &mut sent,
    );
    if let Some(pass) = sent.pass.as_deref().filter(|_| !sent.unavailable) {
        acknowledge_pass(w, label, c, batch, pass, sent.executor.as_deref());
    }
    rc
}

/// Releases what the executor kept of `pass` once the round holds a verdict of it. A pass still
/// open is left, so the next certify collects it again.
fn acknowledge_pass(
    w: &World,
    label: &str,
    c: &Ctx,
    batch: &str,
    pass: &str,
    executor: Option<&str>,
) {
    if phase_of(w, batch) == "certifying" {
        return;
    }
    if let Err(e) = w.scripts.end_executor_pass(&c.r.name, pass, executor, true) {
        w.err(format!(
            "queue {label}: pass {pass} of {batch} is judged but the executor was not told: {e}; it is released when the round next ends a pass"
        ));
        return;
    }
    let Ok(_g) = lock(w, label, c) else { return };
    let Ok(mut kv) = load(w, label, c, batch) else {
        return;
    };
    if round_exec::recorded_pass(&kv) == Some(pass) {
        round_exec::acknowledged(&mut kv);
        let _ = save(w, label, c, &kv);
    }
}

/// Says why `ended` no longer counts and stops it on the executor that holds it.
fn supersede(w: &World, label: &str, c: &Ctx, ended: &round_exec::Ended, next: &str) {
    if let Some(why) = round_exec::refusal(ended, next) {
        w.out(format!("queue {label}: {why}"));
    }
    if !ended.held {
        return;
    }
    let executor = ended.executor.as_deref();
    if let Err(e) = w
        .scripts
        .end_executor_pass(&c.r.name, &ended.id, executor, false)
    {
        w.err(format!(
            "queue {label}: pass {} could not be ended on the executor: {e}",
            ended.id
        ));
    }
}

/// What a certify finds the pass of a round on a named executor to be: the inputs it is tied to.
#[allow(clippy::too_many_arguments)]
fn executor_inputs(
    w: &World,
    c: &Ctx,
    kv: &Kv,
    batch: &str,
    head: &str,
    context: &ExecutorContext,
    host_only: bool,
    only: Option<&str>,
    ci: Option<&gate::own::CiEntry>,
    round_checks: Option<&round_exec::RoundChecks>,
) -> (round_exec::Inputs, String) {
    let results = rounds_dir(c).join(format!("{batch}.results"));
    let kept = ci
        .is_none()
        .then(|| fs::read_to_string(results.join(DENY_LIST)).ok())
        .flatten();
    let deny = kept
        .or_else(|| w.scripts.deny_list(w.clock.now()).ok())
        .unwrap_or_default();
    let ci = ci.map(|e| {
        (
            e.command.as_str(),
            e.image.as_deref().unwrap_or(""),
            e.workdir.as_str(),
        )
    });
    let inputs = round_exec::Inputs::of(
        kv.get("base").unwrap_or(""),
        head,
        &kv.members(),
        context,
        &round_exec::Selection {
            host_only,
            only,
            deny_list: &deny,
            ci,
            round_checks,
        },
    );
    (inputs, deny)
}

#[allow(clippy::too_many_arguments)]
fn certify_pass_run(
    w: &World,
    by: &str,
    label: &str,
    c: &Ctx,
    path: &Path,
    batch: &str,
    attest: Option<&str>,
    attested_ran: Option<usize>,
    rehead: Option<&str>,
    host_only: bool,
    over: &mut Option<Cut>,
    sent: &mut Sent,
) -> i32 {
    let who = actor(w);
    if attest.is_some() && attested_ran.unwrap_or(0) == 0 {
        w.err(format!("queue {label}: --attest needs --ran <n> with n > 0 — nothing ran; a vacuous pass is not a certificate"));
        return FAIL;
    }
    let policy: PolicyRead = super::land::round_policy(w, &c.r.name);
    let native = !matches!(policy, Ok(None));

    let (head, wt, run_id, pass, rerun, base, reuse, exec, unregistered) = {
        let _g = match lock(w, label, c) {
            Ok(g) => g,
            // A busy lock keeps its own exit (LOCK_BUSY), so a caller retries on the code.
            Err(rc) => return rc,
        };
        let Ok(mut kv) = load(w, label, c, batch) else {
            return FAIL;
        };
        let wt = worktree_of(&kv);
        let mut head = kv.get("head").unwrap_or("").to_string();
        if let Some(a) = attest {
            let at = w.git.rev_parse(path, a);
            let at_wt = w.git.rev_parse(&wt, "HEAD");
            if at.is_none() || at != at_wt {
                w.err(format!(
                    "queue {label}: --attest {a} is not the round worktree's head ({}) — refused",
                    at_wt.unwrap_or_else(|| "<none>".into())
                ));
                return FAIL;
            }
            head = at.unwrap_or_default();
            set(&mut kv, "head", &head);
        } else if let Some(r) = rehead {
            let at = w.git.rev_parse(path, r);
            let at_wt = w.git.rev_parse(&wt, "HEAD");
            if at.is_none() || at != at_wt {
                w.err(format!(
                    "queue {label}: --rehead {r} is not the round worktree's head ({}) — refused",
                    at_wt.unwrap_or_else(|| "<none>".into())
                ));
                return FAIL;
            }
            head = at.unwrap_or_default();
            set(&mut kv, "head", &head);
        } else {
            if kv.get(REBUILD_OWED).is_some() {
                match rebuild_after_stopped_pass(w, by, label, c, path, &wt, batch, &mut kv) {
                    Ok(h) => head = h,
                    Err(rc) => return rc,
                }
            }
            match carry_mends(w, label, c, path, &wt, batch, &mut kv) {
                Ok(Some(h)) => head = h,
                Ok(None) => {}
                Err(()) => return FAIL,
            }
            let at_wt = w.git.rev_parse(&wt, "HEAD");
            if at_wt.as_deref() != Some(head.as_str()) {
                match at_wt {
                    Some(at) if members_merged_on_base(w, path, &kv, &at) => {
                        w.out(format!("queue {label}: the round worktree is at {at}, the recorded members merged on the recorded base; adopted as the round's head (was {head})"));
                        head = at;
                        set(&mut kv, "head", &head);
                    }
                    _ => {
                        w.err(format!("queue {label}: the round worktree {} is not at the round's head {head} — refused", wt.display()));
                        return FAIL;
                    }
                }
            }
        }
        let head_tree = w.git.rev_parse(&wt, "HEAD^{tree}");
        let mut stale_green = false;
        let mut reuse = false;
        if native {
            match &policy {
                Err(e) if attest.is_some() || phase_of(w, batch) == "green" => {
                    w.err(format!("queue {label}: {e} — refused, nothing changed"));
                    return FAIL;
                }
                Err(_) | Ok(None) => {}
                Ok(Some(p)) => {
                    let gap = round_evidence_gap(w, c, p, head_tree.as_deref());
                    if let (Some(a), Some(gap)) = (attest, &gap) {
                        w.err(format!(
                            "queue {label}: --attest {a} --ran {} is refused: {} has registered round checks, and --ran alone is no evidence of them: {gap}. `queue round certify {batch}` (without --attest) runs the registered round checks and records the pass",
                            attested_ran.unwrap_or(0),
                            c.r.name
                        ));
                        return FAIL;
                    }
                    if attest.is_none() && phase_of(w, batch) == "green" {
                        if let Some(gap) = &gap {
                            stale_green = true;
                            w.err(format!("queue {label}: round {batch} is green, but its evidence is not in force: {gap}; running the current round checks on it"));
                        }
                    }
                    reuse = attest.is_none() && gap.is_none();
                }
            }
        }
        // A round the lifecycle already holds GREEN was certified; what is missing (the
        // certificate, after a lost reply) is completed without running the pass again: a
        // verified result is never redone (law-a-lost-verified-result-is-data-loss; r-auto-22).
        let round_checks = match &policy {
            Ok(Some(p)) if attest.is_none() && !reuse => Some(round_exec::RoundChecks {
                identity: p.round_identity(),
                fixtures: p
                    .round_run()
                    .fixtures
                    .into_iter()
                    .map(|f| (f.name, f.sha256))
                    .collect(),
            }),
            _ => None,
        };
        let judged_here = attest.is_none() && !reuse && (!native || round_checks.is_some());
        let context = match judged_here.then(|| w.scripts.executor_context(&c.r.name)) {
            None => None,
            Some(Ok(context)) => context,
            Some(Err(e)) => {
                w.err(format!(
                    "queue {label}: cannot tell which round executor {} names: {e} — refused, nothing changed",
                    c.r.name
                ));
                return FAIL;
            }
        };
        let unregistered = (judged_here && context.is_none())
            .then(|| round_exec::unregistered(&kv))
            .flatten();
        if phase_of(w, batch) == "green" && !stale_green {
            if let Some(d) = unregistered.as_ref().and_then(|e| e.differs.as_ref()) {
                w.err(format!(
                    "queue {label}: the recorded pass ran with other inputs: {d}; its evidence is refused for this state of the round — refused"
                ));
                return FAIL;
            }
            if let (Some(context), Some(_)) = (&context, round_exec::recorded_pass(&kv)) {
                let ci = gate::own::declares_own_testenv(&wt)
                    .then(|| gate::own::ci_entry(&wt))
                    .flatten();
                let (now, _) = executor_inputs(
                    w,
                    c,
                    &kv,
                    batch,
                    &head,
                    context,
                    host_only,
                    None,
                    ci.as_ref(),
                    round_checks.as_ref(),
                );
                if let Some(why) = round_exec::stale_evidence(&kv, &now) {
                    w.err(format!("queue {label}: {why} — refused"));
                    return FAIL;
                }
            }
            if save(w, label, c, &kv).is_err() {
                return FAIL;
            }
            let ran = kv.get("ran").and_then(|r| r.parse().ok()).unwrap_or(0);
            return finish_green(
                w,
                by,
                label,
                c,
                path,
                batch,
                &head,
                &who,
                "re-certify of a GREEN round",
                (ran, 0),
                &pass_runner_in_round(w, batch, &rounds_dir(c).join(format!("{batch}.results"))),
                None,
                &policy,
                None,
            );
        }
        let held = ejected_still_in_tree(w, path, &wt, &kv);
        if !held.is_empty() {
            return refuse_ejected_in_tree(w, label, batch, &wt, &held);
        }
        let run_id = format!("{batch}-{}", w.clock.now());
        let live = fs::read_to_string(handle_of(c, batch))
            .ok()
            .and_then(|t| t.trim().parse::<u32>().ok())
            .is_some_and(|p| w.scripts.pass_alive(p));
        let ci_decl = (attest.is_none() && gate::own::declares_own_testenv(&wt))
            .then(|| gate::own::ci_entry(&wt))
            .flatten();
        let exec_plan = context.as_ref().map(|context| {
            let (inputs, deny) = executor_inputs(
                w,
                c,
                &kv,
                batch,
                &head,
                context,
                host_only,
                None,
                ci_decl.as_ref(),
                round_checks.as_ref(),
            );
            let open = phase_of(w, batch) == "certifying" && !live;
            (round_exec::plan(&kv, batch, open, &inputs), deny)
        });
        let recovering = matches!(exec_plan, Some((Plan::Recover { .. }, _)));
        if phase_of(w, batch) == "certifying" && !live && !recovering {
            let left = Verdict::Incomplete("the pass was left open: no run holds it");
            warn_unrecorded(
                w,
                label,
                batch,
                "the abandoned pass",
                pass_verdict_event(w, batch, &left, true),
            );
        }
        if attest.is_none() {
            if let Some(rc) = held_by_mender(w, label, batch, &kv) {
                return rc;
            }
        }
        let members = render_members(&kv.members());
        set(&mut kv, PASS_MEMBERS, &members);
        let rerun = (attest.is_none() && !native && !gate::own::declares_own_testenv(&wt))
            .then(|| {
                round_rerun::step_to_rerun(&round_rerun::Prior {
                    trees: kv.get(PASS_TREES).unwrap_or(""),
                    head_tree: head_tree.as_deref(),
                    red: kv.get("red").unwrap_or(""),
                    results: &rounds_dir(c).join(format!("{batch}.results")),
                    passed_deny: &passed_deny_path(c, batch),
                    wt: &wt,
                })
            })
            .flatten()
            .map(|step| {
                (
                    step,
                    kv.get(PASS_TREES).unwrap_or("").split_whitespace().count(),
                )
            });
        let trees = kv.get(PASS_TREES).unwrap_or("").split_whitespace().count();
        let rerun = match &exec_plan {
            Some((Plan::Recover { only, .. }, _)) => only.clone().map(|step| (step, trees)),
            _ => rerun,
        };
        let mut exec = None;
        if recovering {
            if let Some((Plan::Recover { id, .. }, deny)) = exec_plan {
                w.out(format!(
                    "queue {label}: pass {id} of {batch} is on the round executor with these inputs; it is attached to or collected, not started again"
                ));
                sent.executor = context.as_ref().map(|c| c.executor.clone());
                exec = Some((id, None, Some(deny)));
            }
        } else {
            kv.remove("red");
            match head_tree {
                Some(tree) => record_pass_tree(&mut kv, &tree),
                None => w.err(format!("queue {label}: WARNING — the tree of this pass of {batch} could not be read; the round record does not name it")),
            }
            if let (Some(context), Some((Plan::Fresh { id, ends }, deny))) = (&context, exec_plan) {
                let only = rerun.as_ref().map(|(step, _)| step.as_str());
                let (inputs, _) = executor_inputs(
                    w,
                    c,
                    &kv,
                    batch,
                    &head,
                    context,
                    host_only,
                    only,
                    ci_decl.as_ref(),
                    round_checks.as_ref(),
                );
                round_exec::record(&mut kv, &id, &inputs, ends.is_some());
                sent.executor = Some(context.executor.clone());
                exec = Some((id, ends, Some(deny)));
            }
            if unregistered.is_some() {
                round_exec::retire(&mut kv);
            }
            spira_config::round_ended::take_pass_ejected(&c.s.run, batch);
            let ride = Ride::with(w, &kv);
            let started = start_pass_with(w, batch, &head, stale_green, &ride);
            if let Err((rc, out)) = started {
                w.err(format!(
                    "queue {label}: spira-lc refused to start the round {batch} (rc={rc}): {out}"
                ));
                return FAIL;
            }
            if ride.save_rest(w, label, c, &kv).is_err() {
                return FAIL;
            }
        }
        mark_running(c, batch);
        let pass = w.lc.batch_pass(batch).map(|(n, _)| n);
        let base = kv.get("base").unwrap_or("").to_string();
        (
            head,
            wt,
            run_id,
            pass,
            rerun,
            base,
            reuse,
            exec,
            unregistered,
        )
    };
    if let Some(ended) = unregistered {
        supersede(w, label, c, &ended, "the round is run without it");
    }
    let (exec_pass, exec_deny) = match exec {
        Some((id, ends, deny)) => {
            if let Some(ended) = ends {
                supersede(w, label, c, &ended, &format!("pass {id} is started"));
            }
            sent.pass = Some(id.clone());
            (Some(id), deny)
        }
        None => (None, None),
    };

    let mut reds: Vec<String> = Vec::new();
    let mut ran = attested_ran.unwrap_or(0);
    let mut timings = Timings {
        suites_s: 0,
        build_s: 0,
    };
    let mut earned = None;
    if attest.is_none() && native {
        let n = match native_round_pass(w, by, label, c, batch, &wt, &policy, reuse, over, sent) {
            Ok(n) => n,
            Err(rc) => return rc,
        };
        (reds, ran, timings, earned) = (n.reds, n.ran, n.timings, n.earned);
        if !reds.is_empty() {
            let results = rounds_dir(c).join(format!("{batch}.results"));
            for r in &reds {
                let out = results.join(spira_config::check_policy::RoundRun::output_file(r));
                if out.exists() {
                    w.out(format!("red-output={}", out.display()));
                }
            }
        }
    } else if attest.is_none() && gate::own::declares_own_testenv(&wt) {
        let results = rounds_dir(c).join(format!("{batch}.results"));
        spira_config::red_pass::keep(
            &results,
            &spira_config::red_pass::dir(&rounds_dir(c), batch),
        );
        let _ = fs::remove_dir_all(&results);
        let _ = fs::create_dir_all(&results);
        let declared = gate::own::ci_entry(&wt);
        let Some(entry) = declared.clone().filter(|e| e.image.is_some()) else {
            let why = match declared {
                Some(_) => format!("{} declares a ci_entry but no image — a round runs the repository's CI entry point in its declared image", gate::own::DECL),
                None => format!("{} declares no ci_entry — a round runs the repository's own CI entry point on a round VM", gate::own::DECL),
            };
            warn_unrecorded(
                w,
                label,
                batch,
                "the incomplete pass",
                pass_verdict_event(w, batch, &Verdict::Incomplete(&bounded_text(&why)), false),
            );
            w.err(format!("queue {label}: {why}; the round is not judged"));
            say_fault(w, &why);
            return faulted_pass(w, by, label, c, batch, &why, None, UNIT_RED, false);
        };
        let deny_path = results.join(DENY_LIST);
        if let Err(e) = w
            .scripts
            .deny_list(w.clock.now())
            .and_then(|text| write_atomic(&deny_path, &text))
        {
            say_fault(w, &format!("the deny list could not be resolved: {e}"));
            return deny_list_unresolved(w, by, label, c, batch, &e);
        }
        let began = w.clock.now();
        let out = w.scripts.repo_round_vm(
            &wt,
            &results,
            &entry,
            (batch, &c.r.name),
            c.s.round_wall_secs,
            &handle_of(c, batch),
            &deny_path,
            exec_pass.as_deref(),
        );
        let _ = fs::remove_file(handle_of(c, batch));
        keep_vm_stderr(&results, &out.err);
        if let Some(pass) = exec_pass
            .as_deref()
            .filter(|_| executor_unavailable(&results))
        {
            sent.unavailable = true;
            return unavailable_pass(w, label, c, batch, pass);
        }
        let wall = w.clock.now().saturating_sub(began);
        ran = 1;
        timings = Timings {
            suites_s: wall,
            build_s: 0,
        };
        let mut out = out;
        if ci_result_ok(&results) && out.rc == 2 {
            out.rc = 0;
        }
        let shown_by_failure = |cause: &str| {
            let members = match record_of(w, c, batch) {
                Ok(kv) => kv.map_or_else(Vec::new, |kv| kv.members()),
                Err(e) => {
                    w.err(format!("queue {label}: cannot read the members of {batch}: {e} — the fault is counted against no member"));
                    Vec::new()
                }
            };
            let output = format!("{}{}", out.out, out.err);
            named_by_failure(w, path, &base, &members, cause, &output)
        };
        if let Some(why) = ci_entry_cut(
            &results,
            out.rc,
            wall,
            c.s.round_wall_secs,
            c.s.preflight_limit_secs,
        ) {
            warn_unrecorded(
                w,
                label,
                batch,
                "the incomplete pass",
                pass_verdict_event(w, batch, &Verdict::Incomplete(&bounded_text(&why)), false),
            );
            say_fault(w, &why);
            w.err(format!(
                "queue {label}: {why}; the round is not judged\n{}",
                tail(&format!("{}{}", out.out, out.err), 40)
            ));
            // A foreign round has no suites to leave unreached.
            *over = Some(Cut {
                unreached: 0,
                why: Some(why),
                tests_ran: results.join("ci.started").exists(),
            });
            return FAULT;
        } else if out.rc == 1 && ci_result_red(&results) {
            let _ = fs::write(
                results.join(format!("{REPO_TESTENV_RED}.out")),
                format!("{}{}", out.out, out.err),
            );
            reds.push(REPO_TESTENV_RED.into());
        } else if out.rc == VM_LOST {
            say_fault(w, "vm-lost: the round VM died under the pass");
            return lost_vm_pass(w, label, batch, &out.err);
        } else if let Some(line) = setup_fault(&results, false).filter(|_| out.rc != 0) {
            let named = shown_by_failure(&line);
            return match named.is_empty() {
                true => setup_fault_pass(w, label, c, batch, &line, &out.err),
                false => {
                    let v = Verdict::Incomplete(&bounded_text(&line));
                    let ended = pass_verdict_event(w, batch, &v, false);
                    warn_unrecorded(w, label, batch, "the incomplete pass", ended);
                    eject_named(w, by, label, c, batch, &line, named)
                }
            };
        } else if out.rc != 0 {
            let why = round_fault(&results).map_or_else(
                || {
                    let exited = format!("the repository's CI entry exited {}", out.rc);
                    match vm_fault_cause(&out.err) {
                        Some(c) => format!("{exited}: {c}"),
                        None => exited,
                    }
                },
                |f| f.cause,
            );
            warn_unrecorded(
                w,
                label,
                batch,
                "the incomplete pass",
                pass_verdict_event(w, batch, &Verdict::Incomplete(&bounded_text(&why)), false),
            );
            let shown = tail(&format!("{}{}", out.out, out.err), 40);
            w.err(format!(
                "queue {label}: {why}; the round is not judged\n{shown}"
            ));
            say_fault(w, &why);
            let why_shown = format!("{why}\n{shown}");
            if !results.join("ci.result").exists() {
                let named = shown_by_failure(&why);
                return match named.is_empty() {
                    true => infra_pass(w, label, c, batch, &why_shown),
                    false => eject_named(w, by, label, c, batch, &why_shown, named),
                };
            }
            return faulted_pass(w, by, label, c, batch, &why_shown, None, UNIT_RED, true);
        }
    } else if attest.is_none() {
        let results = rounds_dir(c).join(format!("{batch}.results"));
        spira_config::red_pass::keep(
            &results,
            &spira_config::red_pass::dir(&rounds_dir(c), batch),
        );
        let kept_deny = fs::read_to_string(results.join(DENY_LIST))
            .ok()
            .or(exec_deny);
        let only_dir = rounds_dir(c).join(format!("{batch}.only"));
        if rerun.is_some() {
            let _ = fs::remove_dir_all(&only_dir);
            let _ = fs::create_dir_all(&only_dir);
        } else {
            let _ = fs::remove_dir_all(&results);
        }
        let Some(base) = c.r.landref.clone() else {
            w.err(format!("queue {label}: cannot resolve the landing ref of {} — the round's lint has nothing to judge against", c.r.name));
            return FAIL;
        };
        let began = w.clock.now();
        let _ = fs::create_dir_all(rounds_dir(c));
        let deny_path = match snapshot_deny_list(w, c, batch, &results, kept_deny) {
            Ok(path) => path,
            Err(e) => return deny_list_unresolved(w, by, label, c, batch, &e),
        };
        let out = w.scripts.round_vm(
            &wt,
            if rerun.is_some() { &only_dir } else { &results },
            &base,
            (batch, &c.r.name),
            c.s.round_wall_secs,
            &handle_of(c, batch),
            Some(&deny_path),
            host_only,
            rerun.as_ref().map(|(step, _)| step.as_str()),
            None,
            exec_pass.as_deref(),
        );
        let ran_in = if rerun.is_some() { &only_dir } else { &results };
        keep_vm_stderr(&results, &out.err);
        if let Some(pass) = exec_pass
            .as_deref()
            .filter(|_| executor_unavailable(ran_in))
        {
            sent.unavailable = true;
            let _ = fs::remove_dir_all(&only_dir);
            return unavailable_pass(w, label, c, batch, pass);
        }
        // Read before a rerun's scratch results are folded away, so no earlier record is seen.
        let daemon_unready = test_daemon_unready(ran_in);
        if let Some((step, _)) = &rerun {
            round_rerun::replace_step_results(&results, &only_dir, step);
            let _ = fs::remove_dir_all(&only_dir);
        }
        let template_vm = fs::read_to_string(handle_of(c, batch))
            .map(|h| h.trim().to_string())
            .unwrap_or_default();
        let _ = fs::remove_file(handle_of(c, batch));
        let build_env = if out.rc == 4 {
            build_environment_cause(&out.err)
        } else {
            None
        };
        if out.rc == 4 {
            let wall = w.clock.now().saturating_sub(began);
            let _ = fs::create_dir_all(&results);
            let _ = fs::write(
                results.join("workspace-build.out"),
                build_log(&out.err, out.rc, wall),
            );
        }
        timings = pass_timings(&results, w.clock.now().saturating_sub(began));
        let mut found = Vec::new();
        suite_statuses(&results, &mut found, 0);
        ran = found.len();
        let capped = over_cap_detail(&results);
        if batch_over_cap(&results, out.rc) {
            let unreached = found.iter().filter(|(_, s)| s == "unreached").count();
            let cut = match &capped {
                Some(d) => format!(" ({})", over_cap_why(d, c.s.round_wall_secs)),
                None => String::new(),
            };
            let why = format!("over-cap: FAULT over-cap unreached={unreached}{cut}");
            warn_unrecorded(
                w,
                label,
                batch,
                "the incomplete pass",
                pass_verdict_event(w, batch, &Verdict::Incomplete(&bounded_text(&why)), false),
            );
            if !cut.is_empty() {
                w.err(format!("queue {label}: {why}"));
            }
            *over = Some(Cut {
                unreached,
                why: None,
                tests_ran: found.iter().any(|(_, s)| s != "unreached"),
            });
            return FAULT;
        }
        if out.rc == VM_LOST {
            return lost_vm_pass(w, label, batch, &out.err);
        }
        if out.rc == round_codes::RELEASE_HOST_CONFLICT {
            return release_host_conflict_pass(w, label, c, batch, &out.err);
        }
        if out.rc == VM_NO_OUTPUT {
            return no_output_pass(w, label, c, batch, &out.err);
        }
        if let Some(line) = setup_fault(&results, !found.is_empty()) {
            return setup_fault_pass(w, label, c, batch, &line, &out.err);
        }
        if let Some(line) = daemon_unready.filter(|_| !matches!(out.rc, 0 | 1)) {
            return test_daemon_pass(w, label, c, batch, &line, &out.err);
        }
        // UNIT FIRST (sp-cddf76): each test phase's red is a record, not an exit code. A unit red
        // ends the pass before any suite, so a pass with no suite results is judged red on it,
        // not as a machinery fault; an integration red is one more red beside the suites'.
        let phase_red = phase_reds(&results);
        let ended_by_unit = out.rc == 1 && phase_red.iter().any(|p| p.before_suites);
        let vm_named = round_fault(&results);
        for p in &phase_red {
            reds.push(UNIT_RED.into());
            for line in p.report() {
                w.out(line);
            }
        }
        let moved = base_moved_cause(w, c, path, &head, &out.err);
        let fault = match out.rc {
            _ if moved.is_some() => moved.clone(),
            1 if ended_by_unit => None,
            0 | 1 if found.is_empty() => Some(vm_named.as_ref().map_or_else(
                || "round-vm ran and left no verdicts — a fault of the round machinery, not of the candidates".to_string(),
                |f| f.cause.clone(),
            )),
            0 | 1 => unjudgeable(&wt, &found),
            124 | 137 if capped.is_none() && wall_complete(&wt, &found, &out.err) => None,
            4 if build_env.is_some() => Some(format!(
                "workspace-build environment failure: {} (template VM {}, recipe_sha {})",
                build_env.unwrap_or_default(),
                if template_vm.is_empty() { "unknown" } else { &template_vm },
                w.scripts.recipe_sha(Some(&wt)).unwrap_or_else(|| "unknown".into())
            )),
            4 => {
                reds.push(BUILD_RED.into());
                if let Some(e) = first_build_error(&out.err) {
                    w.out(format!("build-error={e}"));
                    w.out(format!("red-reason=workspace-build: {}", reason_form(&e)));
                }
                None
            }
            124 | 137 if capped.is_some() => Some(over_cap_why(capped.as_deref().unwrap_or_default(), c.s.round_wall_secs)),
            124 | 137 => Some(format!(
                "round-vm hung past its guard (guard=hang-guard elapsed={}s cap {}s)",
                w.clock.now().saturating_sub(began),
                c.s.round_wall_secs
            )),
            rc => Some(match (fixture_fault_cause(&results), &vm_named) {
                (Some(c), _) => format!("round-vm exited {rc}: {c}"),
                (None, Some(f)) => f.cause.clone(),
                (None, None) => vm_exit_cause(rc, &out.err),
            }),
        };
        let tests_ran = !found.is_empty() || !phase_red.is_empty();
        if let Some(why) = fault {
            warn_unrecorded(
                w,
                label,
                batch,
                "the incomplete pass",
                pass_verdict_event(w, batch, &Verdict::Incomplete(&bounded_text(&why)), false),
            );
            if moved.is_some() {
                return rebuild_on_moved_base(w, by, label, c, path, batch, &why);
            }
            let shown = tail(&out.err, 20);
            w.err(format!(
                "queue {label}: {why}; the round is not judged\n{shown}"
            ));
            if let Some(v) = run_events_verdict(&results)
                .filter(|v| v.starts_with("GREEN") || v.starts_with("RED"))
            {
                return unread_verdict_pass(w, label, c, batch, &v, &why, &results);
            }
            let reached_no_suite = found.is_empty()
                && vm_named.is_none()
                && fixture_fault_cause(&results).is_none()
                && !matches!(out.rc, 0 | 1 | 4 | 124 | 137);
            if reached_no_suite {
                return infra_pass(w, label, c, batch, &format!("{why}\n{shown}"));
            }
            if let Some(f) = vm_named.as_ref().filter(|f| f.cause == why) {
                w.out(format!("fault={}", one_line(&f.cause)));
                w.err(format!(
                    "queue {label}: the VM script's log, last lines:\n{}",
                    f.tail
                ));
                if let Some(key) = &f.settings_key {
                    return settings_refused(w, by, label, c, path, batch, f, key);
                }
                return faulted_pass(
                    w,
                    by,
                    label,
                    c,
                    batch,
                    &format!("{why}\n{}", f.tail),
                    Some(&results),
                    UNIT_RED,
                    tests_ran,
                );
            }
            return faulted_pass(
                w,
                by,
                label,
                c,
                batch,
                &format!("{why}\n{shown}"),
                Some(&results),
                UNIT_RED,
                tests_ran,
            );
        }
        reds.extend(
            found
                .iter()
                .filter(|(_, s)| BLOCKING.contains(&s.as_str()))
                .map(|(n, _)| n.clone()),
        );
        if out.rc == 1 && reds.is_empty() {
            reds.push(
                round_phase_line(&results)
                    .map(|(phase, _)| phase)
                    .filter(|p| p != BUILD_RED && p != LINT_RED && !p.starts_with(FENCE_RED_PREFIX))
                    .unwrap_or_else(|| UNIT_RED.to_string()),
            );
            let failed = fs::read_to_string(results.join("unit-tests.out")).unwrap_or_default();
            let names: Vec<&str> = failed
                .lines()
                .filter_map(|l| l.strip_prefix("test ")?.strip_suffix(" ... FAILED"))
                .collect();
            if !names.is_empty() {
                w.out(format!("unit-tests-failed={}", names.join(",")));
            }
            if let Some(cause) = failed
                .lines()
                .find_map(|l| l.strip_prefix("UNIT-TESTS-CAUSE: "))
            {
                w.out(format!("unit-tests-cause={cause}"));
            }
        }
        if let Some(line) = first_red_reason(&results, &reds, &phase_red) {
            w.out(format!("red-reason={line}"));
        }
        reds.sort();
        reds.dedup();
    }

    let _g = match lock(w, label, c) {
        Ok(g) => g,
        // A busy lock keeps its own exit (LOCK_BUSY), so a caller retries on the code.
        Err(rc) => return rc,
    };
    let Ok(kv) = load(w, label, c, batch) else {
        return FAIL;
    };
    let already_green = reds.is_empty() && phase_of(w, batch) == "green";
    // round-vm records a red that ended the pass before its suites (lint, a fence) itself.
    let judged_red = !reds.is_empty()
        && reds
            .iter()
            .all(|r| r == LINT_RED || r.starts_with(FENCE_RED_PREFIX))
        && phase_of(w, batch) == "attributing"
        && pass.is_some()
        && w.lc.batch_pass(batch).map(|(n, _)| n) == pass;
    if !(phase_of(w, batch) == "certifying" || already_green || judged_red)
        || kv.get("head") != Some(head.as_str())
    {
        w.err(format!("queue {label}: the round {batch} changed while it was being certified — the result is discarded; certify again"));
        return FAIL;
    }
    if !reds.is_empty() {
        raise_unreported_reds(w, c, batch, &kv, &reds);
        let runner =
            pass_runner_in_round(w, batch, &rounds_dir(c).join(format!("{batch}.results")));
        let mut judged = kv.clone();
        judged.remove("over-cap");
        judged.remove(NO_OUTPUT_KEY);
        set(&mut judged, "red", &reds.join(","));
        let ride = Ride::with(w, &judged);
        let recorded = (if reds != [BUILD_RED] {
            suites_started(w, batch, false)
        } else {
            Ok(())
        })
        .and_then(|()| {
            pass_verdict_event_with(
                w,
                batch,
                &Verdict::Red(&reds, timings, Some(&runner)),
                false,
                &ride,
            )
        });
        if let Err((rc, e)) = recorded {
            w.err(format!("queue {label}: REFUSED — the red pass of round {batch} was not recorded on spira-lc (rc={rc}): {e}"));
            return FAULT;
        }
        note_pass_end(c, &ids_of(&judged), PassEnd::Judged);
        if ride.save_rest(w, label, c, &judged).is_err() {
            return FAIL;
        }
        mark_running(c, batch);
        stage::discard_behind(
            w,
            by,
            c,
            path,
            batch,
            &format!("round {batch} went red: {}", reds.join(",")),
        );
        let mut fields = vec![
            ("red", reds.join(",")),
            ("runner", runner.place.clone()),
            ("runner_why", runner.why.clone()),
        ];
        if let Some(ch) = &runner.changed {
            fields.push(("runner_changed", ch.clone()));
        }
        let results = rounds_dir(c).join(format!("{batch}.results"));
        let (phase, reason) = first_red(&results, &reds, &phase_reds(&results))
            .unwrap_or_else(|| (reds[0].clone(), format!("{}: red", reds[0])));
        fields.push(("phase", phase));
        fields.push(("reason", one_line(&reason)));
        round_event(w, &c.s.run, "red", &c.r.name, batch, by, &fields);
        let verdict = format!(
            "queue {label}: round {batch} is RED at {head}: {}{}",
            reds.join(","),
            runner_words(&runner)
        );
        w.out(verdict.clone());
        w.err(verdict);
        w.out(format!("red={}", reds.join(",")));
        if reds.iter().any(|r| r == REPO_TESTENV_RED) {
            let output = rounds_dir(c)
                .join(format!("{batch}.results"))
                .join(format!("{REPO_TESTENV_RED}.out"));
            w.out(format!("red-output={}", output.display()));
        }
        return FAIL;
    }

    // The pass is the evidence: its certificate is written before the lifecycle is asked, so no
    // lost or refused reply can discard what the corpus proved.
    if let Err(rc) = write_round_certificate(
        w,
        label,
        c,
        path,
        batch,
        &head,
        &who,
        &policy,
        earned.as_ref(),
    ) {
        return rc;
    }
    let mut judged = kv.clone();
    judged.remove("over-cap");
    judged.remove(NO_OUTPUT_KEY);
    set(&mut judged, "ran", &ran.to_string());
    let runner = pass_runner_in_round(w, batch, &rounds_dir(c).join(format!("{batch}.results")));
    let ride = Ride::with(w, &judged);
    let greened = suites_started(w, batch, false).and_then(|()| {
        pass_verdict_event_with(
            w,
            batch,
            &Verdict::Green(timings, Some(&runner)),
            false,
            &ride,
        )
    });
    // A write that timed out may have applied: the batch row is the arbiter, not the reply.
    let applied = greened.is_err() && phase_of(w, batch) == "green";
    if let (Err((rc, out)), false) = (greened, applied) {
        w.err(format!("queue {label}: spira-lc refused the GREEN for {batch} (rc={rc}): {out} — the round certificate for {head} is kept; certify again to finish without re-running"));
        return FAIL;
    }
    note_pass_end(c, &ids_of(&judged), PassEnd::Judged);
    if ride.save_rest(w, label, c, &judged).is_err() {
        return FAIL;
    }
    let wall = timings.suites_s + timings.build_s;
    finish_green(
        w,
        by,
        label,
        c,
        path,
        batch,
        &head,
        &who,
        &run_id,
        (ran, wall),
        &runner,
        rerun.as_ref().map(|(step, of)| (step.as_str(), *of)),
        &policy,
        earned.as_ref(),
    )
}

/// The (repo, tree) certificate a green full-corpus pass earns. Rewriting it is harmless.
#[allow(clippy::too_many_arguments)]
pub(super) fn write_round_certificate(
    w: &World,
    label: &str,
    c: &Ctx,
    path: &Path,
    batch: &str,
    head: &str,
    who: &str,
    policy: &PolicyRead,
    earned: Option<&PolicyPass>,
) -> Result<String, i32> {
    let Some(tree) = w.git.rev_parse(path, &format!("{head}^{{tree}}")) else {
        w.err(format!(
            "queue {label}: cannot resolve {head}^{{tree}} — nothing can say what was judged"
        ));
        return Err(FAIL);
    };
    let (suites, identity, fixtures) = match (policy, earned) {
        (Ok(None), _) => ("full-corpus".to_string(), "-".to_string(), vec![]),
        (Ok(Some(_)), Some(e)) => (e.record.join(","), e.identity.clone(), e.fixtures.clone()),
        (Ok(Some(p)), None) => {
            return match round_evidence_gap(w, c, p, Some(&tree)) {
                None => Ok(tree),
                Some(gap) => {
                    w.err(format!("queue {label}: no pass of the registered round checks stands for {head}'s tree {tree}: {gap} — no certificate written"));
                    Err(FAIL)
                }
            }
        }
        (Err(e), _) => {
            w.err(format!("queue {label}: {e} — no certificate written"));
            return Err(FAIL);
        }
    };
    let cert = gate::cert::Cert {
        source: gate::cert::Source::Round,
        tree: tree.clone(),
        repo: c.r.name.clone(),
        rev: head.to_string(),
        branch: format!("round/{batch}"),
        by: who.to_string(),
        when: w.clock.stamp(),
        at: w.clock.now(),
        harness: "-".into(),
        suites,
        policy: identity,
        fixtures,
    };
    let verdicts = super::land::verdicts_dir(w, &c.s);
    if let Err(e) = gate::cert::write(&verdicts, &cert) {
        w.err(format!(
            "queue {label}: cannot record the round certificate for {head}: {e}"
        ));
        return Err(FAIL);
    }
    Ok(tree)
}

/// Everything after a GREEN the lifecycle holds, shared by a fresh certify and a re-certify so
/// both end in the same state.
#[allow(clippy::too_many_arguments)]
fn finish_green(
    w: &World,
    by: &str,
    label: &str,
    c: &Ctx,
    path: &Path,
    batch: &str,
    head: &str,
    who: &str,
    run_id: &str,
    (ran, wall): (usize, u64),
    runner: &Runner,
    rerun: Option<(&str, usize)>,
    policy: &PolicyRead,
    earned: Option<&PolicyPass>,
) -> i32 {
    let tree = match write_round_certificate(w, label, c, path, batch, head, who, policy, earned) {
        Ok(t) => t,
        Err(rc) => return rc,
    };
    // A green round IS the full-suite pass on its head (sp-x334k): publish refuses a head with no
    // full-suite local-pass record, and the round's full corpus is the run that earns it.
    if let Err(e) = spira_config::local_pass::record(
        &c.s.run,
        spira_config::local_pass::Kind::FullSuite,
        head,
        &format!("round {batch}"),
        &w.clock.now().to_string(),
    ) {
        // Not a reason to discard a green round: publish fails closed on the missing record and
        // names it, so the gap is loud at the one place it matters.
        w.err(format!("queue {label}: WARNING — round {batch} is green but its full-suite local pass for {head} was not recorded ({e}); publish will refuse this head until it is"));
    }
    if let Ok(kv) = load(w, label, c, batch) {
        for m in kv.members() {
            for step in spira_config::round_step::names() {
                let _ = spira_config::proof::record_run(
                    &c.s.run,
                    &m.id,
                    &m.tip,
                    step,
                    0,
                    &format!("round {batch} green at {head}"),
                );
            }
        }
    }
    mark_running(c, batch);
    round_event(
        w,
        &c.s.run,
        "green",
        &c.r.name,
        batch,
        by,
        &[
            ("head", head.to_string()),
            ("tree", tree.to_string()),
            ("run", run_id.to_string()),
            ("ran", ran.to_string()),
            ("wall", format!("{wall}s")),
            ("runner", runner.place.clone()),
            ("runner_why", runner.why.clone()),
        ]
        .into_iter()
        .chain(runner.changed.iter().map(|c| ("runner_changed", c.clone())))
        .chain(
            rerun
                .into_iter()
                .flat_map(|(step, of)| [("only", step.to_string()), ("of_pass", of.to_string())]),
        )
        .collect::<Vec<_>>(),
    );
    w.out(format!(
        "queue {label}: round {batch} is GREEN at {head} (tree {tree}) ran={ran} wall={wall}s{}{}",
        runner_words(runner),
        rerun
            .map(|(step, of)| format!(" only={step} of_pass={of}"))
            .unwrap_or_default()
    ));
    OK
}

/// The round's whole ci_entry run is a result, not a suite: a tree that declares its own testenv
/// is recertified on that declaration's default tiers instead.
fn ci_entry_red_as_default_tiers(wt: &Path, suites: &str) -> Result<String, String> {
    let named: Vec<&str> = suites.split(',').filter(|s| !s.is_empty()).collect();
    if !named.contains(&REPO_TESTENV_RED) || !gate::own::declares_own_testenv(wt) {
        return Ok(suites.to_string());
    }
    let tiers = gate::own::default_tiers(wt)
        .map_err(|e| format!("cannot read the default tiers for the round tree: {e}"))?;
    if tiers.is_empty() {
        return Err(format!("--suites names {REPO_TESTENV_RED} but the round tree's testenv declares no default tier to run in its place"));
    }
    let mut out: Vec<String> = Vec::new();
    for n in named {
        let each = if n == REPO_TESTENV_RED {
            tiers.clone()
        } else {
            vec![n.to_string()]
        };
        for t in each {
            if !out.contains(&t) {
                out.push(t);
            }
        }
    }
    Ok(out.join(","))
}

/// The suites an eject forces on the ejected member's next gate under a check policy: the gate
/// checks among those named. A round check is a known name that no gate is made to run.
fn gate_suites_of(
    policy: &spira_config::check_policy::CheckPolicy,
    suites: &str,
) -> Result<String, String> {
    let named: Vec<&str> = suites.split(',').filter(|s| !s.is_empty()).collect();
    let (gate, round) = (policy.check_names(), policy.round_check_names());
    let unknown: Vec<&str> = named
        .iter()
        .copied()
        .filter(|n| !gate.iter().chain(&round).any(|k| k == n))
        .collect();
    if !unknown.is_empty() {
        return Err(format!(
            "--suites names {} which the registered check policy does not know; gate checks: {}; round checks: {}",
            unknown.join(","),
            gate.join(" "),
            round.join(" ")
        ));
    }
    Ok(named
        .into_iter()
        .filter(|n| gate.iter().any(|g| g == n))
        .collect::<Vec<_>>()
        .join(","))
}

/// Suites an eject forces on the recertification must be ones testenv runs for the round's tree;
/// a name nothing can satisfy would block the bead's resubmit for good.
fn known_forced_suites(w: &World, label: &str, wt: &Path, suites: &str) -> Result<(), i32> {
    let named: Vec<&str> = suites.split(',').filter(|s| !s.is_empty()).collect();
    if named.is_empty() {
        return Ok(());
    }
    let known = match gate::own::known_suites(wt) {
        Ok(k) => k,
        Err(e) => {
            w.err(format!("queue {label}: cannot read the suites testenv knows for the round tree: {e} — nothing changed"));
            return Err(FAIL);
        }
    };
    let unknown: Vec<&str> = named
        .iter()
        .copied()
        .filter(|n| !is_round_step(n) && !known.iter().any(|k| k == n))
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    w.err(format!("queue {label}: --suites names {} which testenv does not know — nothing changed; known suites: {}; round steps: {}", unknown.join(","), known.join(" "), spira_config::round_step::names().join(" ")));
    Err(FAIL)
}

#[allow(clippy::too_many_arguments)]
fn eject(
    w: &World,
    by: &str,
    batch: &str,
    id: &str,
    repo: Option<&str>,
    reason: &Text,
    suites: &str,
    red: bool,
    harness_fault: bool,
    rebuild: bool,
    with: &str,
    lease: LeaseCheck,
) -> i32 {
    let label = "round eject";
    let mut named: Vec<&str> = Vec::new();
    for s in suites.split(',').map(test_phase_step) {
        if !named.contains(&s) {
            named.push(s);
        }
    }
    let suites = named.join(",");
    let suites = suites.as_str();
    if red && !harness_fault && suites.trim().is_empty() {
        w.err(format!("queue {label}: --red names no failing check — pass --suites <csv> naming the suite or step that failed, so the resubmit can be held to proving it"));
        return USAGE;
    }
    let reason = match read_text(w, reason) {
        Ok(r) if !r.trim().is_empty() => r,
        Ok(_) => {
            w.err(format!(
                "queue {label}: --reason is required — the bead carries it back to its builder"
            ));
            return USAGE;
        }
        Err(e) => {
            w.err(format!("queue {label}: cannot read the reason: {e}"));
            return USAGE;
        }
    };
    let reason = match statute_gate(w, label, &reason) {
        Ok(Some(line)) => format!("{reason}\n\n{line}"),
        Ok(None) => reason,
        Err(rc) => return rc,
    };
    let Ok((c, path)) = local_ctx(w, label, repo) else {
        return FAIL;
    };
    if idents(w, label, &[("batch id", batch), ("bead id", id)]).is_err() {
        return FAIL;
    }
    if !suites.is_empty()
        && suites
            .split(',')
            .try_for_each(|s| idents(w, label, &[("suite", s)]))
            .is_err()
    {
        return FAIL;
    }
    if require_lc(w, label).is_err() {
        return FAIL;
    }
    let beside_pass = red
        && matches!(by, "concierge" | "operator")
        && w.lc
            .batch_state(batch)
            .is_some_and(|(state, _)| state == "CI_RUNNING");
    let rebuild = rebuild && !beside_pass;
    if !beside_pass {
        if let Err(rc) = lease.guard(w, label, &c, batch) {
            return rc;
        }
    }
    match w.lc.batch_state(batch) {
        Some((state, _)) if state == "CI_RUNNING" && !beside_pass => {
            let (n, phase) = w.lc.batch_pass(batch).unwrap_or((0, String::new()));
            w.err(format!(
                "queue {label}: pass {n} (phase {phase}) of round {batch} is running; {} — nothing changed",
                lifecycle::batch::PASS_RUNNING_EXIT
            ));
            return PASS_RUNNING;
        }
        Some(_) => {}
        None => {
            w.err(format!("queue {label}: cannot tell whether a pass of round {batch} is running — nothing changed"));
            return FAIL;
        }
    }
    let _g = match lock(w, label, &c) {
        Ok(g) => g,
        // A busy lock keeps its own exit (LOCK_BUSY), so a caller retries on the code.
        Err(rc) => return rc,
    };
    let Ok(mut kv) = load(w, label, &c, batch) else {
        return FAIL;
    };
    let members = kv.members();
    if !members.iter().any(|m| m.id == id) {
        let ids: Vec<&str> = members.iter().map(|m| m.id.as_str()).collect();
        w.err(format!(
            "queue {label}: {id} is not a member of round {batch} (members: {})",
            ids.join(" ")
        ));
        return FAIL;
    }
    let wt = worktree_of(&kv);
    let policy = match super::land::round_policy(w, &c.r.name) {
        Ok(p) => p,
        Err(e) => {
            w.err(format!("queue {label}: {e} — nothing changed"));
            return FAIL;
        }
    };
    let mapped = match &policy {
        Some(p) => match gate_suites_of(p, suites) {
            Ok(m) => m,
            Err(e) => {
                w.err(format!("queue {label}: {e} — nothing changed"));
                return FAIL;
            }
        },
        None => match ci_entry_red_as_default_tiers(&wt, suites) {
            Ok(m) => m,
            Err(e) => {
                w.err(format!("queue {label}: {e} — nothing changed"));
                return FAIL;
            }
        },
    };
    let suites = mapped.as_str();
    if policy.is_none() {
        if let Err(rc) = known_forced_suites(w, label, &wt, suites) {
            return rc;
        }
    }
    let old_head = kv.get("head").unwrap_or("").to_string();
    let base_sha = kv.get("base").unwrap_or("").to_string();
    let ejected_tip = members
        .iter()
        .find(|m| m.id == id)
        .map(|m| m.tip.clone())
        .unwrap_or_default();
    let withs: Vec<&str> = with
        .split(',')
        .filter(|s| !s.is_empty() && *s != id)
        .collect();
    if let Some(bad) = withs.iter().find(|i| !members.iter().any(|m| m.id == **i)) {
        w.err(format!(
            "queue {label}: --with names {bad}, which is not a member of round {batch}"
        ));
        return FAIL;
    }
    let prerequisite_of = |m: &Member, taken: &[(String, String)]| -> Option<String> {
        let row = w.lc.bead_row(&m.id);
        if let Some(b) = row.as_ref().and_then(|r| {
            r.blocked_by
                .iter()
                .find(|b| taken.iter().any(|(t, _)| t == *b))
        }) {
            return Some(format!("blocked on {b}"));
        }
        taken.iter().find_map(|(x, xtip)| {
            let shares = w
                .git
                .merge_base(&path, xtip, &m.tip)
                .is_some_and(|mb| !w.git.is_ancestor(&path, &mb, &base_sha));
            let directed = w.git.is_ancestor(&path, xtip, &m.tip)
                || row.as_ref().is_some_and(|r| r.stack.contains_key(x));
            (shares && directed).then(|| format!("stacked on {x}"))
        })
    };
    let mut taken: Vec<(String, String)> = vec![(id.to_string(), ejected_tip.clone())];
    let mut dependant_reasons: Vec<(String, String)> = Vec::new();
    while let Some((m, why)) = members
        .iter()
        .filter(|m| !taken.iter().any(|(t, _)| *t == m.id))
        .find_map(|m| prerequisite_of(m, &taken).map(|why| (m, why)))
    {
        taken.push((m.id.clone(), m.tip.clone()));
        dependant_reasons.push((m.id.clone(), why));
    }
    let dependant_reason = |bead: &str| {
        dependant_reasons
            .iter()
            .find(|(d, _)| d == bead)
            .map(|(_, r)| r.clone())
    };
    let stacked: Vec<Member> = members
        .iter()
        .filter(|m| {
            m.id != id && (withs.contains(&m.id.as_str()) || dependant_reason(&m.id).is_some())
        })
        .cloned()
        .collect();
    let survivors: Vec<Member> = members
        .iter()
        .filter(|m| m.id != id && !stacked.iter().any(|s| s.id == m.id))
        .cloned()
        .collect();

    let mut new_head = old_head.clone();
    if rebuild && !survivors.is_empty() {
        match assemble(w, &c, &path, &wt, &base_sha, &survivors, &old_head) {
            Ok(h) => new_head = h,
            Err(why) => {
                let intact = w.git.rev_parse(&wt, "HEAD").as_deref() == Some(old_head.as_str());
                let left = if intact {
                    "nothing changed".to_string()
                } else {
                    format!("the round worktree {} was removed and is not at the round's head {old_head}", wt.display())
                };
                w.err(format!(
                    "queue {label}: cannot rebuild the round without {id}: {why} — {left}"
                ));
                return FAIL;
            }
        }
    }

    let (reason, kept_entry) = with_kept_evidence(w, &c, batch, &reason, suites);
    let why = bounded_text(&reason);
    if let Err((rc, out)) = lc_eject_member_as(w, batch, id, LC_ACTOR, &why, beside_pass) {
        if new_head != old_head {
            let _ = w.git.worktree_reset(&path, &wt, &old_head);
        }
        if !beside_pass
            && w.lc
                .batch_state(batch)
                .is_some_and(|(state, _)| state == "CI_RUNNING")
        {
            let (n, phase) = w.lc.batch_pass(batch).unwrap_or((0, String::new()));
            w.err(format!(
                "queue {label}: pass {n} (phase {phase}) of round {batch} is running; {} — nothing changed",
                lifecycle::batch::PASS_RUNNING_EXIT
            ));
            return PASS_RUNNING;
        }
        w.err(format!("queue {label}: spira-lc eject-member refused for {id} (rc={rc}): {out} — nothing changed"));
        return FAIL;
    }
    if let Some(entry) = &kept_entry {
        if let Err((rc, out)) =
            w.lc.fact(id, spira_config::fact_kind::SEND_BACK_LOGS, "round", entry)
        {
            w.err(format!(
                "queue {label}: {id} send-back logs not referenced: kept entry {entry} was not named on {id} (rc={rc}): {out}"
            ));
        }
    }
    let cause = EjectCause::decide(red, harness_fault, suites);
    if red && suites.split(',').any(|s| s == UNIT_RED) {
        crate::telemetry::sink().push(
            &[spira_otel::metrics::Point::Count {
                name: "habit_unit_tests_red_in_round",
                value: 1,
            }],
            &[("repo", c.r.name.as_str()), ("bead", id)],
        );
    }
    // Read before the loop, which can move the member's branch.
    let tip_of = |bead: &str| {
        members
            .iter()
            .find(|m| m.id == bead)
            .map_or("", |m| m.tip.as_str())
    };
    let commits = mender_commits(w, &c, &path, batch, id, tip_of(id));
    let mut unreturned: Vec<&str> = Vec::new();
    for (bead, why_text, own_cause) in
        std::iter::once((id, reason.clone(), cause)).chain(stacked.iter().map(|m| {
            let why = if withs.contains(&m.id.as_str()) {
                format!("red only in combination with {id}; integrated with it")
            } else {
                dependant_reason(&m.id).unwrap_or_default()
            };
            (m.id.as_str(), why, cause)
        }))
    {
        restore_own_branch(w, label, &c, &path, bead, batch);
        let forced = gate::forced::forced(
            suites,
            w.git
                .file_at(&path, tip_of(bead), gate::def::PATH)
                .as_deref(),
        );
        let forced = forced.as_str();
        if !w.lib.bead_reopen(bead, own_cause.as_str(), forced) {
            w.err(format!(
                "queue {label}: bead_reopen did not complete for {bead} (cause {}); deciding on the lifecycle row",
                own_cause.as_str()
            ));
        }
        if lc_return(w, bead, bead == id && own_cause == EjectCause::EjectRed).is_err() {
            unreturned.push(bead);
        }
        w.lib.release_claim(bead);
        if bead != id {
            let why = bounded_text(&why_text);
            if let Err((rc, out)) = lc_eject_member(w, batch, bead, LC_ACTOR, &why) {
                w.err(format!(
                    "queue {label}: spira-lc eject-member refused for {bead} (rc={rc}): {out}"
                ));
            }
        }
        let mut comment = format!("Ejected from round {batch} in {}.\n\n{why_text}", c.r.name);
        if let Some(commits) = commits.as_ref().filter(|_| bead == id) {
            comment.push_str(&format!("\n\n{commits}"));
        }
        comment.push_str("\n\nFix the failing issue and re-certify before rejoining the queue.");
        if !forced.is_empty() {
            comment.push_str(&format!(
                "\n\nThe resubmit is held to proving these failing checks: {forced}"
            ));
        }
        w.lib.comment(bead, &comment);
        round_event(
            w,
            &c.s.run,
            "eject",
            &c.r.name,
            batch,
            by,
            &[
                ("id", bead.to_string()),
                ("cause", own_cause.as_str().to_string()),
                ("reason", one_line(&why_text)),
            ],
        );
        if bead != id {
            w.out(format!(
                "queue {label}: ejected {bead} from round {batch} ({})",
                dependant_reason(bead).unwrap_or_else(|| format!("stacked on {id}"))
            ));
        }
    }

    if !withs.is_empty() {
        let mut involved: Vec<Member> = members.iter().filter(|m| m.id == id).cloned().collect();
        involved.extend(
            members
                .iter()
                .filter(|m| withs.contains(&m.id.as_str()))
                .cloned(),
        );
        let source = format!(
            "Round {batch} went red only on the combination of {id} with {}.",
            withs.join(", ")
        );
        super::integrate::file(w, label, &c, &path, &base_sha, &involved, &source, &reason);
    }

    let mut unstopped = None;
    if beside_pass {
        let gone: Vec<String> = std::iter::once(id)
            .chain(stacked.iter().map(|m| m.id.as_str()))
            .map(str::to_string)
            .collect();
        if let Err(e) = spira_config::round_ended::mark_pass_ejected(&c.s.run, batch, &gone) {
            w.err(format!("queue {label}: cannot tell the batcher {id} left beside its pass: {e}; it reads the stopped pass as a fault"));
        }
        match w.scripts.stop_round_legs(&c.r.name, batch) {
            Ok(units) if !units.is_empty() => w.out(format!(
                "queue {label}: stopped {} of round {batch}",
                units.join(" ")
            )),
            Ok(_) => {}
            Err(e) => unstopped = Some(e),
        }
        if end_kept_pass(w, label, &c, &kv) {
            round_exec::acknowledged(&mut kv);
        }
    }
    if !survivors.is_empty() {
        // The round goes on, so every other failure still waits on its own mender.
        for gone in std::iter::once(id).chain(stacked.iter().map(|m| m.id.as_str())) {
            let suite = lifecycle::mending::merge_suite(gone);
            let why = format!("{gone} was ejected from {batch}; its conflict left with it.");
            retire_failure_mender(w, &c, batch, 0, &suite, &why);
        }
        sweep_menders(w, &c);
    }
    if survivors.is_empty() {
        retire_menders(w, &c, batch, &format!("{id} ejected"));
        let emptied = bounded_text(&format!("round emptied: {id} ejected — {reason}"));
        match lc_abandon(w, batch, LC_ACTOR, &emptied) {
            Ok(()) => {
                crate::lock::remove_certify_lock(&c.s.queue_dir, &c.r.name, batch);
            }
            Err((rc, out)) => w.err(format!("queue {label}: spira-lc abandon-batch refused for the emptied round {batch} (rc={rc}): {out} — the round is recorded ended; round open retries the abandon")),
        }
        drop_or_warn(w, label, &c, batch, "emptied");
        remove_unheld_tree(w, &c, &path, &wt, batch);
        finish(
            w,
            &c,
            batch,
            End::Abandoned("emptied"),
            &format!("{id} ejected, no member remains"),
        );
        round_closed(
            w,
            &c.s.run,
            "abandon",
            &c.r.name,
            batch,
            by,
            &format!("round emptied: {id} ejected"),
        );
        stage::discard_behind(
            w,
            by,
            &c,
            &path,
            batch,
            &format!("round {batch} was emptied"),
        );
        w.out(format!(
            "queue {label}: ejected {id}; the round {batch} has no member left and is closed"
        ));
        let voided = void_stacked(w, by, label, &c, &path, batch);
        if let Some(e) = &unstopped {
            w.err(format!(
                "queue {label}: round {batch} still has a leg running ({e}) — stop it by hand"
            ));
            return FAIL;
        }
        if !unreturned.is_empty() {
            w.err(format!(
                "queue {label}: {} left round {batch} but did not return to REWORK: {} — see above",
                id,
                unreturned.join(" ")
            ));
            return FAIL;
        }
        return voided.map_or_else(|rc| rc, |()| OK);
    }

    set(&mut kv, "members", &render_members(&survivors));
    let provisional: Vec<String> = kv
        .get("provisional")
        .unwrap_or("")
        .split_whitespace()
        .map(str::to_string)
        .filter(|p| survivors.iter().any(|m| &m.id == p))
        .collect();
    if provisional.is_empty() {
        kv.remove("provisional");
    } else {
        set(&mut kv, "provisional", &provisional.join(" "));
    }
    set(&mut kv, "head", &new_head);
    kv.remove("red");
    let ejected = stacked.iter().fold(
        format!("{}{id} ", kv.get("ejected").unwrap_or("")),
        |acc, m| format!("{acc}{} ", m.id),
    );
    set(&mut kv, "ejected", &ejected);
    let fresh = 1 + stacked.len();
    let unrecorded = ejected.split_whitespace().count()
        - fresh
        - kv.get("ejected_by")
            .unwrap_or("")
            .split_whitespace()
            .count();
    let ejected_by = format!(
        "{}{}{}",
        kv.get("ejected_by").unwrap_or(""),
        "- ".repeat(unrecorded),
        format!("{by} ").repeat(fresh)
    );
    set(&mut kv, "ejected_by", &ejected_by);
    if beside_pass {
        set(&mut kv, REBUILD_OWED, "1");
    } else if rebuild {
        kv.remove(REBUILD_OWED);
    }
    if !rebuild {
        let tips = stacked.iter().fold(
            format!("{}{id}:{ejected_tip} ", kv.get(EJECTED_TIPS).unwrap_or("")),
            |acc, m| format!("{acc}{}:{} ", m.id, m.tip),
        );
        set(&mut kv, EJECTED_TIPS, &tips);
    }
    let rebuilt = serde_json::json!({"PassRebuilt": {"head": new_head}}).to_string();
    let ride = Ride::with(w, &kv);
    warn_unrecorded(
        w,
        label,
        batch,
        "the rebuilt head",
        pass_event_with(w, batch, &ride, |s, _, _| {
            (s == "ATTRIBUTING").then_some(rebuilt)
        }),
    );
    if ride.save_rest(w, label, &c, &kv).is_err() {
        return FAIL;
    }
    mark_running(&c, batch);
    w.out(format!(
        "queue {label}: ejected {id} from round {batch}; {} member(s) remain",
        survivors.len()
    ));
    w.out(format!("head={new_head}"));
    w.out(format!("members={}", render_members(&survivors)));
    if let Some(e) = &unstopped {
        w.err(format!(
            "queue {label}: round {batch} still has a leg running ({e}) — stop it by hand"
        ));
        return FAIL;
    }
    if !unreturned.is_empty() {
        w.err(format!(
            "queue {label}: {} left round {batch} but did not return to REWORK: {} — see above",
            id,
            unreturned.join(" ")
        ));
        return FAIL;
    }
    OK
}

/// An eject beside a running pass left the ejected members in the round's tree. Once that pass
/// no longer uses it, the tree is rebuilt on the recorded base from the members that remain; when
/// they do not merge without the ejected ones the round ends with a cause naming the conflict.
#[allow(clippy::too_many_arguments)]
fn rebuild_after_stopped_pass(
    w: &World,
    by: &str,
    label: &str,
    c: &Ctx,
    path: &Path,
    wt: &Path,
    batch: &str,
    kv: &mut Kv,
) -> Result<String, i32> {
    let using = fs::read_to_string(handle_of(c, batch))
        .ok()
        .and_then(|t| t.trim().parse::<u32>().ok())
        .filter(|p| w.scripts.pass_alive(*p));
    if let Some(pid) = using {
        w.err(format!(
            "queue {label}: the stopped pass of round {batch} (pid {pid}) still uses the round worktree {}; nothing rebuilt; certify again once it has ended",
            wt.display()
        ));
        return Err(CERTIFY_BUSY);
    }
    let members = kv.members();
    let old_head = kv.get("head").unwrap_or("").to_string();
    let base = kv.get("base").unwrap_or("").to_string();
    let gone: Vec<String> = kv
        .get(EJECTED_TIPS)
        .unwrap_or("")
        .split_whitespace()
        .filter_map(|p| p.split_once(':').map(|(id, _)| id.to_string()))
        .collect();
    match assemble(w, c, path, wt, &base, &members, &old_head) {
        Ok(head) => {
            set(kv, "head", &head);
            kv.remove(REBUILD_OWED);
            if save(w, label, c, kv).is_err() {
                return Err(FAIL);
            }
            w.out(format!(
                "queue {label}: round {batch} rebuilt at {head} without {}",
                gone.join(" ")
            ));
            Ok(head)
        }
        Err(why) => {
            let remaining: Vec<&str> = members.iter().map(|m| m.id.as_str()).collect();
            let reason = format!(
                "{} cannot be merged without {} (ejected beside a running pass): {why}",
                remaining.join(" "),
                gone.join(" ")
            );
            w.err(format!("queue {label}: {reason}"));
            let closed = close_abandoned(w, by, label, c, path, kv, &reason, ROUND_UNJUDGED);
            Err(if closed == OK {
                round_codes::FAULT
            } else {
                closed
            })
        }
    }
}

/// A recorded mend moves a member's tip, not the round's head: before a pass starts, the head is
/// rebuilt from the base with every member at its mended tip. `Ok(None)` when nothing was mended.
fn carry_mends(
    w: &World,
    label: &str,
    c: &Ctx,
    path: &Path,
    wt: &Path,
    batch: &str,
    kv: &mut crate::records::Kv,
) -> Result<Option<String>, ()> {
    let members = kv.members();
    let beads: Vec<String> = members.iter().map(|m| m.id.clone()).collect();
    let recorded = w.lc.mend_tips(batch, &beads).map_err(|e| {
        w.err(format!(
            "queue {label}: cannot read the recorded mends: {e}"
        ));
    })?;
    for m in &members {
        if let Some(tip) = recorded.get(&m.id).filter(|t| **t != m.tip) {
            if !w.git.is_ancestor(path, &m.tip, tip) {
                w.err(format!(
                    "queue {label}: {} would be tested at {tip}, which is not built on its round tip {} in round {batch} — nothing run",
                    m.id, m.tip
                ));
                return Err(());
            }
        }
    }
    let carried: Vec<Member> = members
        .iter()
        .map(|m| Member {
            tip: recorded
                .get(&m.id)
                .cloned()
                .unwrap_or_else(|| m.tip.clone()),
            ..m.clone()
        })
        .collect();
    if carried.iter().zip(&members).all(|(a, b)| a.tip == b.tip) {
        return Ok(None);
    }
    let old_head = kv.get("head").unwrap_or("").to_string();
    let base = kv.get("base").unwrap_or("").to_string();
    let new_head = assemble(w, c, path, wt, &base, &carried, &old_head).map_err(|why| {
        w.err(format!(
            "queue {label}: cannot rebuild the round with its mended tips: {why} — refused"
        ));
    })?;
    set(kv, "members", &render_members(&carried));
    set(kv, "head", &new_head);
    let rebuilt = serde_json::json!({"PassRebuilt": {"head": new_head}}).to_string();
    let ride = Ride::with(w, kv);
    warn_unrecorded(
        w,
        label,
        batch,
        "the rebuilt head",
        pass_event_with(w, batch, &ride, |s, _, _| {
            (s == "ATTRIBUTING").then_some(rebuilt)
        }),
    );
    w.out(format!(
        "queue {label}: round {batch} rebuilt at {new_head} with its mended tips"
    ));
    Ok(Some(new_head))
}

/// Activation restarts the store's server; a refusal (rc 3) is final, anything else is retried
/// until the store answers or the deadline passes.
const RECORD_DEADLINE_SECS: u64 = 60;

fn record_landing(w: &World, batch: &str, head: &str) -> Result<(), (i32, String)> {
    let deadline = w.clock.now() + RECORD_DEADLINE_SECS;
    loop {
        match lc_cas(w, batch, |_, v| w.lc.land_batch(batch, v, LC_ACTOR, head)) {
            Err((rc, out)) if rc != 3 => {
                if w.clock.now() >= deadline {
                    return Err((rc, out));
                }
                w.clock.sleep(1);
                while w.lc.probe().is_err() && w.clock.now() < deadline {
                    w.clock.sleep(1);
                }
            }
            done => return done,
        }
    }
}

/// A refused record (rc 3) whose row another landing already moved to LANDED, with the head on
/// the landing ref, is a round recorded, not a record lost.
fn landed_elsewhere(w: &World, batch: &str, path: &Path, head: &str, base: &str) -> bool {
    matches!(w.lc.batch_state(batch), Some((s, _)) if s == "LANDED")
        && w.git.is_ancestor(path, head, base)
}

fn unrecorded_marker(c: &Ctx, batch: &str) -> PathBuf {
    rounds_dir(c).join(format!("{batch}.unrecorded"))
}

/// A round that landed on the ref but whose landing record was refused left a marker holding its
/// head; record it now if the row is still GREEN and the head is on the landing ref.
pub(super) fn reconcile_unrecorded(w: &World, c: &Ctx, path: &Path) {
    let Ok(rd) = fs::read_dir(rounds_dir(c)) else {
        return;
    };
    let base = c.r.landref.clone().unwrap_or_default();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(batch) = name.strip_suffix(".unrecorded") else {
            continue;
        };
        match w.lc.batch_state(batch) {
            Some((s, _)) if super::reconcile::terminal(&s) => {
                let _ = fs::remove_file(e.path());
            }
            Some((s, _)) if s == "GREEN" => {
                let head = fs::read_to_string(e.path()).unwrap_or_default();
                let head = head.trim();
                if head.is_empty() || !w.git.is_ancestor(path, head, &base) {
                    continue;
                }
                match record_landing(w, batch, head) {
                    Ok(()) => {
                        let _ = fs::remove_file(e.path());
                        w.out(format!("queue: round {batch} was landed at {head} with no landing record — recorded now"));
                    }
                    Err((3, _)) if landed_elsewhere(w, batch, path, head, &base) => {
                        let _ = fs::remove_file(e.path());
                    }
                    Err((rc, out)) => w.err(format!(
                        "queue: WARNING — landing record for {batch} still refused (rc={rc}): {}",
                        out.trim()
                    )),
                }
            }
            _ => {}
        }
    }
}

/// Says at once which settings this host leaves unfilled for the release the round at `wt` will
/// build. It neither holds nor refuses the round: a round is never held back once its members
/// are ready.
fn say_unfilled(w: &World, c: &Ctx, label: &str, wt: &Path) {
    if c.r.name != c.s.home_repo || c.s.home_ships_release == Some(false) {
        return;
    }
    let Some(releases) =
        c.s.releases
            .as_deref()
            .filter(|r| super::deploy::release_in_force(r))
    else {
        return;
    };
    let args = [
        "host-settings".to_string(),
        wt.display().to_string(),
        "--releases".to_string(),
        releases.display().to_string(),
    ];
    let said = w.scripts.release_tool().and_then(|bin| {
        let r = w.scripts.release(&bin, &args, &c.s.db);
        if r.rc == 0 {
            Ok(r.out)
        } else {
            Err(super::deploy::step_failure("host-settings", r.rc, &r.err))
        }
    });
    match said {
        Ok(out) if out.trim().is_empty() => {}
        Ok(out) => w.err(format!(
            "queue {label}: WARNING — this round runs, but its landing will be refused until these REQUIRED settings are filled on this host (set each in the config):\n  {}",
            out.trim().lines().collect::<Vec<_>>().join("\n  ")
        )),
        Err(why) => w.err(format!(
            "queue {label}: WARNING — this host's settings were not checked for the round: {why}"
        )),
    }
}

/// Why `round land` landed nothing: its exit ([`LandRefusal::exit`]) is what a lander acts on;
/// the word that starts its stderr is for the operator (law-a-matcher-reads-code-not-prose).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LandRefusal {
    /// Stacked on a round that has not landed: it waits for it.
    Stacked,
    /// The base it was certified on can no longer become the landing ref: it is cut again.
    BaseMoved,
    /// Anything else: it is held as it is.
    Refused,
}

impl LandRefusal {
    /// The exit a lander classifies the refusal by: stacked and base-moved have their own, a
    /// plain refusal keeps the exit the refusing step gave (law-lifecycle-state-is-not-text).
    pub fn exit(self, rc: i32) -> i32 {
        match self {
            LandRefusal::Stacked => super::LAND_STACKED,
            LandRefusal::BaseMoved => super::LAND_BASE_MOVED,
            LandRefusal::Refused => rc,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            LandRefusal::Stacked => "stacked",
            LandRefusal::BaseMoved => "base-moved",
            LandRefusal::Refused => "refused",
        }
    }
}

/// `round land`'s stderr, held until the verb knows whether it refused, so that a refusal's
/// word is the first thing it writes.
struct HeldErr<'a> {
    io: &'a dyn crate::ports::Emit,
    err: std::cell::RefCell<String>,
}

impl crate::ports::Emit for HeldErr<'_> {
    fn out(&self, s: &str) {
        self.io.out(s);
    }
    fn err(&self, s: &str) {
        self.err.borrow_mut().push_str(s);
    }
}

fn land(w: &World, by: &str, batch: &str, repo: Option<&str>, token: Option<&str>) -> i32 {
    let held = HeldErr {
        io: w.io,
        err: Default::default(),
    };
    let r = land_round(&World { io: &held, ..*w }, by, batch, repo, token);
    let text = held.err.into_inner();
    match r {
        Ok(rc) => {
            if !text.is_empty() {
                w.io.err(&text);
            }
            rc
        }
        Err((why, rc)) if text.is_empty() => {
            w.io.err(&format!(
                "{}: queue round land: {batch} not landed\n",
                why.word()
            ));
            why.exit(rc)
        }
        Err((why, rc)) => {
            w.io.err(&format!("{}: {text}", why.word()));
            why.exit(rc)
        }
    }
}

/// The sha the round's record says it landed at, when that is on the landing ref: a land driven
/// again after it ran (its outcome unread) is answered, not refused for a round that ended by landing.
fn landed_head(w: &World, c: &Ctx, path: &Path, batch: &str) -> Option<String> {
    if unrecorded_marker(c, batch).exists() {
        return None;
    }
    let head = w.lc.batch(&c.r.name, batch).ok()??.landed_sha()?;
    let base = c.r.landref.clone()?;
    w.git.is_ancestor(path, &head, &base).then_some(head)
}

/// `Err` is a refusal that landed nothing; `Ok` is the exit of a land that ran.
fn land_round(
    w: &World,
    by: &str,
    batch: &str,
    repo: Option<&str>,
    token: Option<&str>,
) -> Result<i32, (LandRefusal, i32)> {
    let label = "round land";
    let refused = |rc: i32| (LandRefusal::Refused, rc);
    let (c, path) = local_ctx(w, label, repo).map_err(refused)?;
    reconcile_unrecorded(w, &c, &path);
    reconcile_ended(w, &c);
    if idents(w, label, &[("batch id", batch)]).is_err() || require_lc(w, label).is_err() {
        return Err(refused(FAIL));
    }
    if let Some(head) = landed_head(w, &c, &path, batch) {
        w.out(format!(
            "queue {label}: round {batch} already landed at {head}"
        ));
        return Ok(OK);
    }
    LeaseCheck::Check(token)
        .guard(w, label, &c, batch)
        .map_err(refused)?;
    let g = lock(w, label, &c).map_err(refused)?;
    if let Some(head) = landed_head(w, &c, &path, batch) {
        w.out(format!(
            "queue {label}: round {batch} already landed at {head}"
        ));
        return Ok(OK);
    }
    let mut kv = load(w, label, &c, batch).map_err(refused)?;
    let phase = phase_of(w, batch);
    if phase != "green" {
        w.err(format!(
            "queue {label}: round {batch} is {phase}, not green — certify it first"
        ));
        return Err(refused(FAIL));
    }
    let open = live_records(w, &c).map_err(|e| {
        w.err(format!(
            "queue {label}: cannot tell which rounds are open: {e}"
        ));
        refused(FAIL)
    })?;
    if let Some((ahead, why)) = open
        .iter()
        .filter(|o| o.get("batch_id") != Some(batch))
        .filter(|o| phase_of(w, o.get("batch_id").unwrap_or("")) == "green")
        .find_map(|o| Some((o.get("batch_id")?, o.get(HOST_WAIT)?)))
    {
        w.err(format!("queue {label}: round {batch} waits: round {ahead} passed and is waiting on this host, and lands first ({why})"));
        return Err((LandRefusal::Stacked, FAIL));
    }
    // Off the record for the attempt: whatever ends it other than the host again is not a wait.
    let waited_since = kv.get(HOST_WAIT_SINCE).map(str::to_string);
    let waited = waited_since.is_some();
    kv.remove(HOST_WAIT);
    kv.remove(HOST_WAIT_SINCE);
    if let Some(r) = remerge_if_moved(w, by, label, &c, &path, batch, &mut kv) {
        return Err(r);
    }
    let head = kv.get("head").unwrap_or("").to_string();
    let members = kv.members();
    let wt = worktree_of(&kv);
    let bins = wt
        .join("target")
        .join("release")
        .is_dir()
        .then_some(wt.as_path());
    let said = HeldErr {
        io: w.io,
        err: Default::default(),
    };
    let (rc, pending) = land_local_deferring(
        &World { io: &said, ..*w },
        Some(&c.r.name),
        &head,
        &Text::Arg(csv(&members)),
        bins,
        true,
        true,
        None,
    );
    let said = said.err.into_inner();
    if !said.is_empty() {
        w.io.err(&said);
    }
    let base = c.r.landref.clone().unwrap_or_default();
    if rc != OK && !w.git.is_ancestor(&path, &head, &base) {
        let host = rc == super::LAND_RELEASE_UNANSWERED;
        if host {
            let why = said.lines().rev().find(|l| !l.trim().is_empty());
            let since = waited_since.unwrap_or_else(|| w.clock.now().to_string());
            set(&mut kv, HOST_WAIT, &one_line(why.unwrap_or("(no stderr)")));
            set(&mut kv, HOST_WAIT_SINCE, &since);
        }
        if host || waited {
            save(w, label, &c, &kv).map_err(refused)?;
        }
        if let Some(p) = pending {
            p.discard(w);
        }
        return Err(refused(rc));
    }

    let recorded = match record_landing(w, batch, &head) {
        Ok(()) => true,
        Err((3, _)) if landed_elsewhere(w, batch, &path, &head, &base) => {
            w.out(format!("queue {label}: round {batch} was recorded LANDED by another landing; {head} is on {base}"));
            true
        }
        Err((rc, out)) => {
            let why = if out.trim().is_empty() {
                "spira-lc gave no reason on stderr or stdout"
            } else {
                out.trim()
            };
            w.err(format!("queue {label}: ALARM: {head} is landed and live but spira-lc refused the batch landing record for {batch} (rc={rc}): {why}"));
            let _ = fs::create_dir_all(rounds_dir(&c));
            let _ = write_atomic(&unrecorded_marker(&c, batch), &head);
            w.scripts.mail_operator(
                &format!("Round {batch} landed but has no batch landing record"),
                &format!("{head} is landed and live, but spira-lc refused the batch landing record for {batch} (rc={rc}): {why}\n\nThe batch stays GREEN on the lifecycle until recorded. The next round open or land records it once the head is on the landing ref; no action is needed unless that does not happen.\n"),
            );
            false
        }
    };
    retire_menders(w, &c, batch, "round landed");
    drop_or_warn(w, label, &c, batch, END_LANDED);
    remove_unheld_tree(w, &c, &path, &wt, batch);
    if recorded {
        crate::lock::remove_certify_lock(&c.s.queue_dir, &c.r.name, batch);
    }
    round_event(
        w,
        &c.s.run,
        "land",
        &c.r.name,
        batch,
        by,
        &[("head", head.to_string()), ("members", csv(&members))],
    );
    w.out(format!(
        "queue {label}: round {batch} landed at {head} — {} member(s)",
        members.len()
    ));
    // Activation is the last step: the new release may retire keys the steps above still need.
    // The landing is recorded, so the queue lock goes first (over-broad-scopes #3).
    drop(g);
    let (rc, end) = match pending.map(|p| p.activate(w)) {
        Some(super::deploy::Outcome::Fault(_)) => (super::DEPLOY_FAULT, End::DeployFault),
        _ => (rc, End::Landed),
    };
    finish(
        w,
        &c,
        batch,
        end,
        &format!("{head} members={}", csv(&members)),
    );
    super::land::activate_landed(w, Some(&c.r.name));
    if !recorded {
        w.err(format!("queue {label}: round {batch} has NO batch landing record; the release is live — exiting non-zero"));
        return Ok(if rc == OK { FAIL } else { rc });
    }
    Ok(rc)
}

/// The parent a stacked round waited on has ended: its certify lock goes once spira-lc says so.
fn settled_parent(w: &World, c: &Ctx, parent: &str) {
    if w.lc
        .batch_state(parent)
        .is_some_and(|(s, _)| super::reconcile::terminal(&s))
    {
        crate::lock::remove_certify_lock(&c.s.queue_dir, &c.r.name, parent);
    }
}

/// A round stacked on an open round lands only after that round has: it holds while the parent is
/// open, is re-cut on the parent's head when that changed, and is rebuilt on the landing ref
/// (to certify again) when the parent ended without landing. `None` means no stacking obstacle.
#[allow(clippy::too_many_arguments)]
fn settle_parent(
    w: &World,
    by: &str,
    label: &str,
    c: &Ctx,
    path: &Path,
    batch: &str,
    kv: &mut Kv,
    base_now: &str,
) -> Option<(LandRefusal, i32)> {
    let parent = kv.get("parent").filter(|p| !p.is_empty())?.to_string();
    let stacked_on = kv.get("base").unwrap_or("").to_string();
    let onto = match record_of(w, c, &parent) {
        Err(e) => {
            w.err(format!("queue {label}: cannot tell whether round {parent}, which {batch} is stacked on, is still open: {e} — nothing changed"));
            return Some((LandRefusal::Refused, FAIL));
        }
        Ok(Some(pkv)) => {
            let phead = pkv.get("head").unwrap_or("").to_string();
            if phead == stacked_on {
                w.err(format!("queue {label}: round {batch} is stacked on round {parent}, which has not landed — land {parent} first; nothing changed"));
                return Some((LandRefusal::Stacked, FAIL));
            }
            phead
        }
        Ok(None) if w.git.is_ancestor(path, &stacked_on, base_now) => {
            settled_parent(w, c, &parent);
            kv.remove("parent");
            return None;
        }
        Ok(None) => {
            settled_parent(w, c, &parent);
            kv.remove("parent");
            base_now.to_string()
        }
    };
    let members = kv.members();
    let wt = worktree_of(kv);
    let fallback = kv.get("head").unwrap_or("").to_string();
    let new_head = match assemble(w, c, path, &wt, &onto, &members, &fallback) {
        Ok(h) => h,
        Err(why) => {
            w.err(format!("queue {label}: round {batch} no longer merges onto {onto}: {why} — nothing changed; eject the member and certify again"));
            return Some((LandRefusal::BaseMoved, FAIL));
        }
    };
    set(kv, "head", &new_head);
    set(kv, "base", &onto);
    kv.remove("red");
    let ride = Ride::with(w, kv);
    let moved = lc_cas(w, batch, |s, v| {
        ride.sent(w.lc.batch_event(batch, s, v, LC_ACTOR, "\"BaseMoved\"", ride.fields()))
    });
    if let Err((rc, out)) = moved {
        w.err(format!("queue {label}: spira-lc refused BaseMoved for {batch} (rc={rc}): {out} — the round worktree was rebuilt at {new_head}; certify it again"));
    }
    if ride.save_rest(w, label, c, kv).is_err() {
        return Some((LandRefusal::Refused, FAIL));
    }
    mark_running(c, batch);
    round_event(
        w,
        &c.s.run,
        "restack",
        &c.r.name,
        batch,
        by,
        &[("head", new_head.to_string()), ("base", onto.to_string())],
    );
    w.err(format!("queue {label}: round {batch} was stacked on round {parent}, which changed or ended without landing — rebuilt at {new_head} on {onto}; run `queue round certify {batch}`, it is not landed"));
    Some((LandRefusal::BaseMoved, FAIL))
}

/// A round is cut from the landing ref and lands only on top of it. When an earlier round has
/// landed since, this one is re-merged onto the new ref and goes back to certify on the merged
/// tree, whatever files it shares with what landed: disjoint files can still conflict in meaning.
/// `None` means the round may land now (its kv holds the head to land).
fn remerge_if_moved(
    w: &World,
    by: &str,
    label: &str,
    c: &Ctx,
    path: &Path,
    batch: &str,
    kv: &mut Kv,
) -> Option<(LandRefusal, i32)> {
    let base = c.r.landref.clone().unwrap_or_default();
    let base_now = w.git.rev_parse(path, &base)?;
    if let Some(r) = settle_parent(w, by, label, c, path, batch, kv, &base_now) {
        return Some(r);
    }
    let head = kv.get("head").unwrap_or("").to_string();
    if w.git.is_ancestor(path, &base_now, &head) {
        return None;
    }
    let old_base = kv.get("base").unwrap_or("").to_string();
    let wt = worktree_of(kv);
    let members = kv.members();
    let files = |a: &str, b: &str| {
        w.git.numstat(path, a, b).map(|v| {
            v.into_iter()
                .map(|(f, _, _)| f)
                .collect::<std::collections::BTreeSet<String>>()
        })
    };
    let (Ok(landed), Ok(mine)) = (files(&old_base, &base_now), files(&old_base, &head)) else {
        w.err(format!("queue {label}: cannot list the files of round {batch} or of what landed since it was cut — refused, nothing changed"));
        return Some((LandRefusal::Refused, FAIL));
    };
    let shared: Vec<&String> = landed.intersection(&mine).collect();
    let new_head = match assemble(w, c, path, &wt, &base_now, &members, &head) {
        Ok(h) => h,
        Err(why) => {
            w.err(format!("queue {label}: round {batch} no longer merges onto {base} ({base_now}): {why} — nothing changed; eject the member and certify again"));
            return Some((LandRefusal::BaseMoved, FAIL));
        }
    };
    set(kv, "head", &new_head);
    set(kv, "base", &base_now);
    kv.remove("red");
    let ride = Ride::with(w, kv);
    let moved = lc_cas(w, batch, |s, v| {
        ride.sent(w.lc.batch_event(batch, s, v, LC_ACTOR, "\"BaseMoved\"", ride.fields()))
    });
    if let Err((rc, out)) = moved {
        w.err(format!("queue {label}: spira-lc refused BaseMoved for {batch} (rc={rc}): {out} — the round worktree was rebuilt at {new_head}; certify it again"));
    }
    if ride.save_rest(w, label, c, kv).is_err() {
        return Some((LandRefusal::Refused, FAIL));
    }
    mark_running(c, batch);
    round_event(
        w,
        &c.s.run,
        "remerge",
        &c.r.name,
        batch,
        by,
        &[
            ("head", new_head.to_string()),
            ("base", base_now.to_string()),
            (
                "shared",
                shared
                    .iter()
                    .map(|f| f.as_str())
                    .collect::<Vec<_>>()
                    .join(","),
            ),
        ],
    );
    w.err(format!(
        "queue {label}: round {batch} was cut before {base} moved to {base_now} (files in common with what landed: {}) — re-merged to {new_head}; run `queue round certify {batch}`, it is not landed",
        if shared.is_empty() { "none".to_string() } else { shared.iter().take(5).map(|f| f.as_str()).collect::<Vec<_>>().join(" ") }
    ));
    Some((LandRefusal::BaseMoved, FAIL))
}

pub(super) fn requeue_stranded(w: &World, label: &str, id: &str, tip: &str) -> Option<String> {
    let kind = serde_json::json!({"Requeued": {"tip": tip}}).to_string();
    let (mut state, mut version) = w.lc.bead_state(id)?;
    for attempt in 0..2 {
        if state != "IN_DELIVERY" {
            return Some(state);
        }
        let Err((rc, e)) = w.lc.bead_event(id, &state, &version, LC_ACTOR, &kind) else {
            return w.lc.bead_state(id).map(|(s, _)| s);
        };
        let reread = w.lc.bead_state(id);
        match reread {
            Some((s, v)) if attempt == 0 && (s != state || v != version) => {
                (state, version) = (s, v)
            }
            _ => {
                w.err(format!("queue {label}: {id} is still IN_DELIVERY and the requeue was refused (rc={rc}): {e}"));
                return None;
            }
        }
    }
    None
}

/// A round's conflict resolution is the round's, not the member's: when the member leaves
/// without landing, its branch goes back to the commit the resolution merged into, and the
/// resolution is kept at `refs/spira/resolved/<id>` where no gate or builder reads it.
fn restore_own_branch(w: &World, label: &str, c: &Ctx, path: &Path, id: &str, batch: &str) {
    let status = |b: &str| match w.lc.bead_state(b) {
        Some((s, _)) => rebase_stale::seam::BeadStatus::Known(s),
        None => rebase_stale::seam::BeadStatus::Unreachable,
    };
    let branch = format!("refs/heads/spira/{id}");
    while let Some(head) = w.git.rev_parse(path, &branch) {
        let Ok(log) = w.git.log_range(path, &format!("{head}^!")) else {
            return;
        };
        let Some(own) = log
            .first()
            .filter(|k| {
                k.sha == head
                    && k.parents.len() == 2
                    && rebase_stale::merge_into::is_resolution_subject(&k.subject, id, batch)
            })
            .map(|k| k.parents[0].clone())
        else {
            return;
        };
        let kept = format!("{}{id}", rebase_stale::merge_into::RESOLVED_PREFIX);
        if !w.git.update_ref(path, &kept, &head, None) {
            w.err(format!("queue {label}: {id}'s resolution {head} could not be kept at {kept}; its branch keeps it"));
            return;
        }
        if let Err(e) = w
            .git
            .move_branch(path, &c.s.run, id, &head, &own, "", &status)
        {
            w.err(format!(
                "queue {label}: spira/{id} keeps the round's resolution {head}: {e}"
            ));
            return;
        }
        if w.git.rev_parse(path, &branch).as_deref() != Some(own.as_str()) {
            return;
        }
    }
}

/// A member released from a round returns at its branch tip when a mender moved it past the tip
/// the round recorded: `Submit` voids a certification at the old tip and the gate judges the
/// new one. Returns the tip it resubmitted at.
fn resubmit_moved_branch(
    w: &World,
    label: &str,
    path: &Path,
    id: &str,
    recorded: &str,
) -> Option<String> {
    let Some(branch) = w.git.rev_parse(path, &format!("refs/heads/spira/{id}")) else {
        w.err(format!("queue {label}: cannot read spira/{id}: it is released at {recorded} without knowing whether its branch moved"));
        return None;
    };
    if branch == recorded {
        return None;
    }
    let kind = serde_json::json!({"Submit": {"tip": branch}}).to_string();
    for _ in 0..2 {
        let Some(row) = w.lc.bead_row(id) else {
            w.err(format!("queue {label}: cannot read {id}'s row: its branch is at {branch}, released at {recorded}"));
            return None;
        };
        if row.tip.as_deref() != Some(recorded) {
            return None;
        }
        let (state, version) = w.lc.bead_state(id)?;
        if !matches!(state.as_str(), "CERTIFIED" | "SUBMITTED") {
            return None;
        }
        match w.lc.bead_event(id, &state, &version, LC_ACTOR, &kind) {
            Ok(()) => return Some(branch),
            Err((rc, e)) => {
                if w.lc
                    .bead_state(id)
                    .is_some_and(|(s, v)| s == state && v == version)
                {
                    w.err(format!("queue {label}: {id} was released at {recorded} but its branch is at {branch}, and the resubmit was refused (rc={rc}): {e}"));
                    return None;
                }
            }
        }
    }
    None
}

fn abandon(
    w: &World,
    by: &str,
    batch: &str,
    repo: Option<&str>,
    reason: &Text,
    token: Option<&str>,
    cause: &str,
) -> i32 {
    abandon_with(w, by, batch, repo, reason, token, cause, true)
}

/// A hand landing's void of the open round: the round's red is no reason to keep it, and a
/// leased round is taken under its holder's own token.
pub(super) fn abandon_for_landing(
    w: &World,
    by: &str,
    batch: &str,
    repo: &str,
    reason: &str,
    token: Option<&str>,
) -> i32 {
    abandon_with(
        w,
        by,
        batch,
        Some(repo),
        &Text::Arg(reason.to_string()),
        token,
        "hand-landing",
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn abandon_with(
    w: &World,
    by: &str,
    batch: &str,
    repo: Option<&str>,
    reason: &Text,
    token: Option<&str>,
    cause: &str,
    considered: bool,
) -> i32 {
    let label = "round abandon";
    let reason = read_text(w, reason).unwrap_or_default();
    if reason.trim().is_empty() {
        w.err(format!("queue {label}: --reason is required — pass --reason \"<why>\" so the abandon is auditable"));
        return USAGE;
    }
    let Ok((c, path)) = local_ctx(w, label, repo) else {
        return FAIL;
    };
    if idents(w, label, &[("batch id", batch)]).is_err() || require_lc(w, label).is_err() {
        return FAIL;
    }
    if let Err(rc) = LeaseCheck::Check(token).guard(w, label, &c, batch) {
        return rc;
    }
    let _g = match lock_sparing(w, label, &c, Some(batch)) {
        Ok(g) => g,
        Err(rc) => return rc,
    };
    let abandoned = match abandoned_record(w, &c, batch) {
        Ok(a) => a,
        Err(e) => {
            w.err(format!("queue {label}: cannot tell whether round {batch} is recorded: {e} — refused, nothing changed"));
            return FAIL;
        }
    };
    let (kv, reason) = match abandoned {
        Some(_) if rounds_dir(&c).join(format!("{batch}.result")).exists() => {
            w.out(format!(
                "queue {label}: round {batch} is already abandoned and closed — nothing written"
            ));
            return OK;
        }
        Some(kv) => (kv, reason),
        None => match load(w, label, &c, batch) {
            Ok(kv) if !considered => (kv, reason),
            Ok(kv) => match considered_abandon(w, label, &kv, reason) {
                Ok(reason) => (kv, reason),
                Err(rc) => return rc,
            },
            Err(rc) => {
                drop_or_warn(w, label, &c, batch, "abandoned");
                return rc;
            }
        },
    };
    close_abandoned(w, by, label, &c, &path, &kv, &reason, cause)
}

pub use round_codes::{
    CERTIFY_BUSY, FAULT, MENDER_LIVE, PASS_RUNNING, ROUND_FLIP_LIMIT, ROUND_UNJUDGED, SETUP_FAULT,
    VM_LOST, VM_NO_OUTPUT,
};
pub const UNCHARGED_ABANDON_CAUSES: [&str; 2] = [ROUND_FLIP_LIMIT, ROUND_UNJUDGED];

const ABANDON_CONSIDERED_ENV: &str = "QUEUE_ABANDON_CONSIDERED";

/// A red round of more than one member is ejected, not abandoned: an abandon throws away the
/// members the red does not implicate, and they pay a whole pass to certify again. An eject
/// clears the round's `red`, so a round red with no eject since refuses unless the caller sets
/// [`ABANDON_CONSIDERED_ENV`]; its why leads the reason, so a bounded reason never cuts it, and
/// the lifecycle records it on the round's abandon event. Returns the reason to record.
fn considered_abandon(w: &World, label: &str, kv: &Kv, reason: String) -> Result<String, i32> {
    let members = kv.members();
    let Some(red) = kv
        .get("red")
        .filter(|r| !r.is_empty() && members.len() > 1 && !vm_never_started(kv))
    else {
        return Ok(reason);
    };
    if let Some(why) = w.var(ABANDON_CONSIDERED_ENV) {
        return Ok(format!(
            "{ABANDON_CONSIDERED_ENV}: {} — {reason}",
            one_line(&why)
        ));
    }
    let batch = kv.get("batch_id").unwrap_or("");
    let ids: Vec<&str> = members.iter().map(|m| m.id.as_str()).collect();
    if w.lc
        .batch_state(batch)
        .is_some_and(|(s, _)| s == "CI_RUNNING")
    {
        w.err(format!(
            "queue {label}: refused — round {batch} is red ({red}) with {} members ({}) and a pass is running, so eject is refused until the pass reports its verdict and the round is OPEN, ATTRIBUTING or GREEN; wait for that, or set {ABANDON_CONSIDERED_ENV}=\"<why>\" to abandon it whole, recorded on the round's events. Nothing changed",
            ids.len(),
            ids.join(" ")
        ));
        return Err(FAIL);
    }
    w.err(format!(
        "queue {label}: refused — round {batch} is red ({red}) with {} members ({}) and nothing ejected since; an abandon discards the members the red does not implicate. Eject the culprit and let the rest certify: `queue round eject {batch} <id> --reason <why> --suites <csv> --red`; or set {ABANDON_CONSIDERED_ENV}=\"<why>\" to abandon it whole, recorded on the round's events. Nothing changed",
        ids.len(),
        ids.join(" ")
    ));
    Err(FAIL)
}

/// Every live round cut on `parent`'s head is abandoned with it: its tree holds the parent's
/// members, so a verdict on it judges code that will not land. Each is named. A child's lease
/// does not shield it: a pass its holder runs on that tree is void whoever holds it. The caller
/// holds the queue lock; `Err` when any could not be voided.
fn void_stacked(
    w: &World,
    by: &str,
    label: &str,
    c: &Ctx,
    path: &Path,
    parent: &str,
) -> Result<(), i32> {
    let children: Vec<Kv> = match live_records(w, c) {
        Ok(open) => open
            .into_iter()
            .filter(|kv| kv.get("parent") == Some(parent))
            .collect(),
        Err(e) => {
            w.err(format!("queue {label}: cannot tell which rounds are stacked on the closed round {parent}: {e} — void them by hand"));
            return Err(FAIL);
        }
    };
    let mut rc = Ok(());
    for kv in children {
        let child = kv.get("batch_id").unwrap_or("?").to_string();
        w.out(format!("queue {label}: voiding round {child}: it is stacked on round {parent}, which closed without landing"));
        let reason = format!("voided: stacked on round {parent}, which closed without landing");
        if close_abandoned(w, by, label, c, path, &kv, &reason, "voided") != OK {
            w.err(format!("queue {label}: round {child} is stacked on the closed round {parent} and could not be voided — abandon it by hand"));
            rc = Err(FAIL);
        }
    }
    rc
}

/// A driver still holding the round's certify lock was not stopped by the abandon; it ends at its
/// next poll, when it reads the abandon marker.
fn name_surviving_driver(w: &World, label: &str, c: &Ctx, batch: &str) {
    if crate::lock::certify_held(&c.s.queue_dir, &c.r.name, batch) {
        let holder = crate::lock::certify_holder(&c.s.queue_dir, &c.r.name, batch);
        w.err(format!(
            "queue {label}: WARNING — a driver of round {batch} could not be stopped ({}); it ends at its next poll",
            if holder.is_empty() { "holder unrecorded" } else { &holder }
        ));
    }
}

/// A pass the executor still keeps for a round that is ending, or whose pass is superseded:
/// stopped there, with what it kept released. An executor that cannot be reached is asked again
/// when it next answers.
fn end_kept_pass(w: &World, label: &str, c: &Ctx, kv: &Kv) -> bool {
    let Some(pass) = round_exec::recorded_pass(kv).filter(|_| round_exec::kept(kv)) else {
        return true;
    };
    let executor = round_exec::recorded_executor(kv);
    match w
        .scripts
        .end_executor_pass(&c.r.name, pass, executor, false)
    {
        Ok(()) => true,
        Err(e) => {
            w.err(format!(
                "queue {label}: pass {pass} could not be ended on the executor: {e}"
            ));
            false
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn close_abandoned(
    w: &World,
    by: &str,
    label: &str,
    c: &Ctx,
    path: &Path,
    kv: &Kv,
    reason: &str,
    cause: &str,
) -> i32 {
    let batch = kv.get("batch_id").unwrap_or("");
    let members = kv.members();
    spira_config::round_ended::mark_abandoned(&c.s.run, batch);
    let stopped = match w.scripts.stop_round_legs(&c.r.name, batch) {
        Ok(units) => units,
        Err(e) => {
            spira_config::round_ended::clear_abandoned(&c.s.run, batch);
            w.err(format!("queue {label}: round {batch} still has a leg running ({e}) — the round stays open and its tree is kept"));
            return FAIL;
        }
    };
    let reason = &match stopped.is_empty() {
        true => reason.to_string(),
        false => {
            w.out(format!(
                "queue {label}: stopped {} of round {batch}",
                stopped.join(" ")
            ));
            format!("{reason} — stopped {}", stopped.join(" "))
        }
    };
    let why = bounded_text(reason);
    match lc_abandon_charging(
        w,
        batch,
        LC_ACTOR,
        &why,
        !UNCHARGED_ABANDON_CAUSES.contains(&cause),
    ) {
        Ok(()) => {
            w.out(format!("queue {label}: {batch} abandoned on spira-lc"));
            name_surviving_driver(w, label, c, batch);
            crate::lock::remove_certify_lock(&c.s.queue_dir, &c.r.name, batch);
        }
        Err((1, out)) if out.is_empty() => w.err(format!(
            "queue {label}: spira-lc has no batch row for {batch}"
        )),
        Err((rc, out)) => {
            spira_config::round_ended::clear_abandoned(&c.s.run, batch);
            w.err(format!("queue {label}: spira-lc abandon-batch refused for {batch} (rc={rc}): {out} — the round stays open"));
            return FAIL;
        }
    }
    for m in &members {
        restore_own_branch(w, label, c, path, &m.id, batch);
        let mut state =
            w.lc.bead_row(&m.id)
                .map(|r| r.state)
                .unwrap_or_else(|| "unknown".into());
        if state == "IN_DELIVERY" {
            state = requeue_stranded(w, label, &m.id, &m.tip).unwrap_or(state);
        }
        if matches!(state.as_str(), "CERTIFIED" | "SUBMITTED") {
            if let Some(tip) = resubmit_moved_branch(w, label, path, &m.id, &m.tip) {
                state = "SUBMITTED".into();
                w.out(format!(
                    "queue {label}: {}: branch moved past {} during the round — resubmitted at {tip}",
                    m.id, m.tip
                ));
            }
        }
        w.out(format!("queue {label}: {}: {state}", m.id));
    }
    let _ = end_kept_pass(w, label, c, kv);
    retire_menders(w, c, batch, "round abandoned");
    drop_or_warn(w, label, c, batch, "abandoned");
    remove_unheld_tree(w, c, path, &worktree_of(kv), batch);
    finish(w, c, batch, End::Abandoned(cause), reason);
    stage::discard_behind(
        w,
        by,
        c,
        path,
        batch,
        &format!("round {batch} was abandoned: {}", one_line(reason)),
    );
    round_event(
        w,
        &c.s.run,
        "abandon",
        &c.r.name,
        batch,
        by,
        &[("reason", one_line(reason))],
    );
    w.out(format!(
        "queue {label}: round {batch} abandoned for {}",
        c.r.name
    ));
    match void_stacked(w, by, label, c, path, batch) {
        Ok(()) => OK,
        Err(rc) => rc,
    }
}

#[cfg(test)]
mod over_cap_text {
    use super::over_cap_why;

    #[test_id(t7lbxyg)]
    #[test]
    fn an_over_cap_with_no_detail_speaks_of_the_suites_alone() {
        assert_eq!(over_cap_why("", 900), "the suites exceeded the 900s cap");
    }
}
