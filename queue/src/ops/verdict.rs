//! `queue verdict <repo>` — settle a CI result (DESIGN-verdict.md). Replaces verdict.sh.
//! queue.local settles the publish PR (§2.1); queue.forge settles the open batch PR (§2.2).

use std::path::{Path, PathBuf};

use spira_config::unit_tier::{nextest_red_in, quoted};

use super::cargo_test::{
    cargo_test_failed_line, outside_libtest_blocks, parse_cargo_job, resolve_cargo_test_file,
    CargoJob,
};
use super::forge_batch::{self, Open};
use super::helpers::report_refused_filing;
use super::{
    claim_binds, landing_log, owner_refused, require_lc, resolve, Ctx, World, FAIL, OK, USAGE,
};
use crate::ident::{self, suite_name};
use crate::lock::{self, Acquire, Guard};
use crate::model::{LandMode, Member};
use crate::ports::{ref_branch, NotFiled, Rerun};
use crate::records::{self, write_atomic, Kv};

/// The publish settle's answer: red is left for the unlocked half (§2.1).
pub const RED: i32 = 3;

/// `queue verdict <repo>`: resolve, require the lifecycle machine, run one pass.
pub fn verdict(w: &World, repo: &str) -> i32 {
    if repo.is_empty() {
        w.err("queue verdict: repo required");
        return USAGE;
    }
    let Ok(c) = resolve(w, "verdict", Some(repo)) else {
        return FAIL;
    };
    if verdict_idents(w, &c, &[("repo", &c.r.name)]).is_err() {
        return FAIL;
    }
    if require_lc(w, "verdict").is_err() {
        return FAIL;
    }
    pass(w, &c)
}

/// The file under `queue/<repo>/` naming what the last pass refused, for the mail that reports it.
const REFUSED_NAME: &str = "refused-name";

/// [`super::idents`] for a verdict pass: a refusal is also left for the mail about the pass.
pub(super) fn verdict_idents(w: &World, c: &Ctx, pairs: &[(&str, &str)]) -> Result<(), i32> {
    for (kind, value) in pairs {
        if let Err(e) = ident::check(kind, value) {
            w.err(format!("queue verdict: {e} — refused"));
            if let Err(why) = write_atomic(&c.queue_file(REFUSED_NAME), &format!("{e}\n")) {
                w.err(format!(
                    "queue verdict: the refusal was not recorded: {why}"
                ));
            }
            return Err(FAIL);
        }
    }
    Ok(())
}

/// One verdict pass for a resolved repository — `queue step` calls this in process.
pub fn pass(w: &World, c: &Ctx) -> i32 {
    let name = c.r.name.as_str();
    let Some(path) = c.r.path.clone() else {
        w.err(format!(
            "verdict {name}: not a registered repository (no checkout path)"
        ));
        return FAIL;
    };
    let _ = std::fs::remove_file(c.queue_file(REFUSED_NAME));
    match c.r.mode {
        LandMode::QueueLocal => {
            let rc = settle_forge_leftovers(w, c, &path);
            let local = local_pass(w, c, &path);
            if local == OK {
                rc
            } else {
                local
            }
        }
        LandMode::Queue => forge_pass(w, c, &path),
        _ => OK,
    }
}

// ------------------------------------------------------------------------ queue.local

/// A forge batch left behind by a mode switch settles whatever the mode: only the reconcile
/// (merged lands, closed abandons) runs, never the CI read or a push, and once the open record
/// is gone the forge-state record goes with it.
pub fn settle_forge_leftovers(w: &World, c: &Ctx, path: &Path) -> i32 {
    let leftovers = [forge_batch::FORGE_STATE];
    let open = match forge_batch::read(w, c) {
        Ok(o) => o,
        Err(e) => {
            w.err(format!(
                "verdict {}: cannot tell whether a forge batch is left open: {e}",
                c.r.name
            ));
            return FAIL;
        }
    };
    if open.is_none() && !leftovers.iter().any(|f| c.queue_file(f).is_file()) {
        return OK;
    }
    let Ok(_g) = lock_waiting(w, c) else {
        w.out(format!(
            "verdict {}: another queue operation holds the lock",
            c.r.name
        ));
        return OK;
    };
    let mut rc = OK;
    // A batch still opening is not reconciled here: the opening-record release settles it, adopting a PR the forge lists.
    if let Some(o) = open.as_ref().filter(|o| !o.is_opening()) {
        if let Some(r) = super::reconcile::step(w, c, path, o, &o.kv) {
            rc = r;
        }
    }
    if matches!(forge_batch::read(w, c), Ok(None)) {
        for f in leftovers {
            let _ = std::fs::remove_file(c.queue_file(f));
        }
    }
    rc
}

/// A stale opening record is adopted when the forge lists its PR (a mode switch can leave one) and
/// released when it lists none; a forge that cannot answer leaves the record.
fn release_stale_opening(w: &World, c: &Ctx, path: &Path) -> i32 {
    if !forge_batch::on_store(w) {
        return OK;
    }
    let live = match forge_batch::live(w, c) {
        Ok(live) => live,
        Err(e) => {
            w.err(format!(
                "verdict {}: cannot tell which batches are open: {e}",
                c.r.name
            ));
            return FAIL;
        }
    };
    if !live
        .iter()
        .any(|b| b.kv.get(forge_batch::PHASE) == Some(forge_batch::OPENING))
    {
        return OK;
    }
    let Ok(ttl) = super::batch::lease_ttl(w, "verdict", "") else {
        return FAIL;
    };
    let now = w.clock.now();
    let aged = |b: &crate::batches::BatchRecord| {
        now.saturating_sub(b.kv.get("opened").and_then(|o| o.parse().ok()).unwrap_or(0)) >= ttl
    };
    if !live
        .iter()
        .any(|b| b.kv.get(forge_batch::PHASE) == Some(forge_batch::OPENING) && aged(b))
    {
        return OK;
    }
    let Some(prs) = w.forge.queue_prs(&c.s.forge, path) else {
        w.err(format!("verdict {}: the forge cannot list its spira/queue/* PRs — opening records left as they are", c.r.name));
        return FAIL;
    };
    super::batch::sweep_opening(w, c, path, ttl, &live, &prs)
}

fn local_pass(w: &World, c: &Ctx, path: &Path) -> i32 {
    let name = c.r.name.as_str();
    let (rc, out) = match lock::try_lock_as(&c.s.queue_dir, name, "verdict") {
        Acquire::Held(g) => {
            let released = release_stale_opening(w, c, path);
            let (rc, out) = settle_locked(w, c, path);
            let r = (rc.max(released), out);
            drop(g);
            r
        }
        Acquire::Busy => {
            w.out(format!(
                "verdict {name}: another queue operation holds the lock"
            ));
            return OK;
        }
        Acquire::Unopenable => {
            w.err(format!("verdict {name}: cannot open lock file"));
            return FAIL;
        }
    };
    match rc {
        RED => settle_publish_red(w, c, path, &out),
        rc => rc,
    }
}

/// `provision_fault` means the branch was never tested: a harness fault, retried rather
/// than judged.
pub fn normalize_status(s: &str) -> &str {
    match s {
        "provision_fault" => "harness_fault",
        s => s,
    }
}

const INFRA_LOG_SIGNATURES: [&str; 11] = [
    "timed out waiting for server startup",
    "sccache: error",
    "tls handshake timeout",
    "i/o timeout",
    "connection timed out",
    "connection reset by peer",
    "could not resolve host",
    "temporary failure in name resolution",
    "no space left on device",
    "toomanyrequests",
    "error response from daemon: get https",
];
const INFRA_STEPS: [&str; 2] = ["set up runner", "set up job"];

/// A red that names no suite and whose failed step or log tail is the CI infrastructure's own,
/// never the members'. Such a red is never pinned on a member's tip.
pub fn infra_red(out: &str) -> bool {
    let step = tagged(out, "failed-step: ")
        .first()
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if INFRA_STEPS.iter().any(|s| step.contains(s)) {
        return true;
    }
    let log = tagged(out, "step-log: ").join("\n").to_ascii_lowercase();
    INFRA_LOG_SIGNATURES.iter().any(|sig| log.contains(sig))
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("").trim_end()
}

/// Every `<prefix>` line's value, in order.
fn tagged<'a>(out: &'a str, prefix: &str) -> Vec<&'a str> {
    out.lines().filter_map(|l| l.strip_prefix(prefix)).collect()
}

const STEP_LOG_UNREAD: &str = "step-log-unread: ";
/// The record key holding when a red's failed-step log was first not read.
const LOG_UNREAD: &str = "log_unread";

fn log_unread_since(kv: &Kv) -> Option<u64> {
    kv.get(LOG_UNREAD).and_then(|t| t.trim().parse().ok())
}

/// True while an unread red is not yet to be judged.
fn within_unread_bound(c: &Ctx, since: u64, now: u64) -> bool {
    now.saturating_sub(since) < c.s.verdict.ci_idle_sec
}

/// An answer that came and carries no unread line ends the wait; no answer says nothing.
fn ends_unread_wait(out: &str) -> bool {
    !out.trim().is_empty() && tagged(out, STEP_LOG_UNREAD).is_empty()
}

/// The red suites of a check-status answer, de-duplicated, as a CSV.
pub fn red_suites_csv(out: &str) -> String {
    let mut seen: Vec<String> = Vec::new();
    for l in tagged(out, "red-suite: ") {
        for s in l.split_whitespace().map(suite_name) {
            if !seen.contains(&s) {
                seen.push(s);
            }
        }
    }
    seen.join(",")
}

/// The `<file>::<test>` id of a pytest `FAILED <id> - <reason>` line.
fn pytest_id(l: &str) -> Option<&str> {
    l.strip_prefix("FAILED ")
        .map(|rest| rest.split_once(" - ").map_or(rest, |(id, _)| id).trim())
        .filter(|id| id.contains("::"))
}

/// `(file, line)` for each pytest `FAILED <file>::<test>` line of the log tail or the failure
/// excerpt, each line once.
fn pytest_failures(out: &str) -> Vec<(String, String)> {
    let mut found: Vec<(String, String)> = Vec::new();
    let mut lines = tagged(out, "step-log: ");
    lines.extend(tagged(out, "fail-evidence: "));
    for l in lines.into_iter().map(str::trim) {
        let Some((file, _)) = pytest_id(l).and_then(|id| id.split_once("::")) else {
            continue;
        };
        if !file.is_empty()
            && !file.contains(char::is_whitespace)
            && !found.iter().any(|(_, seen)| seen == l)
        {
            found.push((file.to_string(), l.to_string()));
        }
    }
    found
}

/// `FAILED` lines cut one by one and in total: they travel as a single argument.
fn capped<'a>(lines: impl ExactSizeIterator<Item = &'a str>) -> Vec<String> {
    let all = lines.len();
    let mut kept: Vec<String> = Vec::new();
    let mut size = 0;
    for l in lines {
        let cut: String = l.chars().take(FLIP_LINE_MAX).collect();
        size += cut.len() + 1;
        if size > SECTION_MAX {
            let dropped = all - kept.len();
            kept.push(format!("... ({dropped} more FAILED lines in the run log)"));
            break;
        }
        kept.push(cut);
    }
    kept
}

/// `(step_log, fail_evidence)` per `failed-step:` block (plus lines before the first when non-empty).
fn job_blocks(out: &str) -> Vec<(Vec<&str>, Vec<&str>)> {
    let mut jobs: Vec<(Vec<&str>, Vec<&str>)> = vec![(Vec::new(), Vec::new())];
    for l in out.lines() {
        if quoted(l.split_once(": ").map_or(l, |(_, line)| line)) {
            continue;
        }
        if l.starts_with("failed-step: ") {
            jobs.push((Vec::new(), Vec::new()));
        } else if let (Some(line), Some((tail, _))) =
            (l.strip_prefix("step-log: "), jobs.last_mut())
        {
            tail.push(line);
        } else if let (Some(line), Some((_, excerpt))) =
            (l.strip_prefix("fail-evidence: "), jobs.last_mut())
        {
            excerpt.push(line);
        }
    }
    if jobs[0].0.is_empty() && jobs[0].1.is_empty() {
        jobs.remove(0);
    }
    jobs
}

fn cargo_jobs(out: &str) -> Vec<CargoJob> {
    job_blocks(out)
        .iter()
        .map(|(tail, excerpt)| parse_cargo_job(tail, excerpt))
        .collect()
}

fn capped_failures(out: &str) -> Vec<String> {
    let mut lines: Vec<String> = pytest_failures(out).into_iter().map(|(_, l)| l).collect();
    for job in cargo_jobs(out) {
        for f in job.failures {
            if !lines.contains(&f.line) {
                lines.push(f.line);
            }
        }
    }
    capped(lines.iter().map(String::as_str))
}

/// Failing tests named in a failed step's log tail or failure excerpt: pytest
/// `FAILED <file>::<test>` files, nextest red binaries, and plain `cargo test` binaries (or
/// `cargo-test` when cargo named tests without a binary), else the repo's own
/// `CI FAILED during step: <tier>`, else a bare `N failed` count as `tests`.
fn test_red_csv(out: &str) -> String {
    let mut seen: Vec<String> = Vec::new();
    let mut tier: Option<String> = None;
    let mut counted = false;
    for l in tagged(out, "step-log: ").into_iter().filter(|l| !quoted(l)) {
        let l = l.trim();
        let pytest = l.strip_prefix("FAILED ").map(|rest| {
            rest.split("::")
                .next()
                .unwrap_or("")
                .split_whitespace()
                .next()
                .unwrap_or("")
        });
        if let Some(suite) = pytest.or_else(|| nextest_red_in(l).map(|(binary, _)| binary)) {
            if !suite.is_empty() && !seen.iter().any(|s| s == suite) {
                seen.push(suite.to_string());
            }
        } else if let Some(t) = l.split("CI FAILED during step:").nth(1) {
            tier = Some(t.trim().replace(char::is_whitespace, "-")).filter(|t| !t.is_empty());
        } else if l.contains(" failed")
            && l.trim_start_matches('=')
                .split_whitespace()
                .next()
                .is_some_and(|n| n.parse::<u32>().is_ok())
        {
            counted = true;
        }
    }
    for (file, _) in pytest_failures(out) {
        if !seen.contains(&file) {
            seen.push(file);
        }
    }
    let mut cargo_without_binary = false;
    for job in cargo_jobs(out) {
        for target in &job.failed_targets {
            if let Some(bin) = target.binary_name() {
                if !seen.contains(&bin) {
                    seen.push(bin);
                }
            }
        }
        if job.failed_targets.is_empty() && job.has_any() {
            cargo_without_binary = true;
        }
    }
    if seen.is_empty() {
        if let Some(t) = tier {
            seen.push(t);
        } else if cargo_without_binary {
            seen.push("cargo-test".into());
        } else if counted {
            seen.push("tests".into());
        }
    }
    let mut names: Vec<String> = Vec::new();
    for name in seen.iter().map(|s| suite_name(s)) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names.join(",")
}

/// The failed test a step-log line names: a pytest `FAILED <id>::<test>` or a nextest red.
fn named_test(l: &str) -> Option<String> {
    let pytest = pytest_id(l).map(str::to_string);
    let test =
        pytest.or_else(|| nextest_red_in(l).map(|(binary, test)| format!("{binary} {test}")))?;
    // `flip_tests` is a CSV.
    Some(test.replace(',', ";"))
}

/// How many failures a summary line counts (`2 failed, 1 error`, `1 timed out`).
fn counted_failures(l: &str) -> usize {
    let words: Vec<&str> = l.trim_start_matches('=').split_whitespace().collect();
    words
        .windows(2)
        .filter(|w| {
            ["failed", "error", "timed", "exec"]
                .iter()
                .any(|s| w[1].starts_with(s))
        })
        .filter_map(|w| w[0].parse::<usize>().ok())
        .sum()
}

/// A test runner's own summary line.
fn is_test_summary(l: &str) -> bool {
    let mut words = l.trim_start_matches('=').split_whitespace();
    l.contains("tests run:")
        || l.starts_with("test result:")
        || (words.next().is_some_and(|n| n.parse::<u32>().is_ok())
            && words
                .next()
                .is_some_and(|w| w.starts_with("failed") || w.starts_with("passed")))
}

/// `(test, its line)` for each failing test of the red, from the log tail and the failure
/// excerpt. None when any failed job names no test or counts more failures than it names: a
/// rerun would leave some without a fix bead.
fn named_failures(out: &str) -> Option<Vec<(String, String)>> {
    let mut named: Vec<(String, String)> = Vec::new();
    for (tail, excerpt) in job_blocks(out) {
        let cargo = parse_cargo_job(&tail, &excerpt);
        if cargo.unnamed_target_failure {
            return None;
        }
        let mut lines: Vec<String> = outside_libtest_blocks(&tail)
            .into_iter()
            .map(|l| l.trim().to_string())
            .collect();
        for l in &excerpt {
            // The excerpt's context is arbitrary job output, whose numbers count no tests.
            let line = l.trim();
            if named_test(line).is_some() || is_test_summary(line) {
                lines.push(line.to_string());
            }
        }
        let mut here: Vec<(String, String)> = Vec::new();
        for l in &lines {
            if let Some(test) = named_test(l) {
                if !here.iter().any(|(t, _)| *t == test) {
                    here.push((test, l.clone()));
                }
            }
        }
        for f in cargo.failures {
            let test = f.display_name().replace(',', ";");
            if !here.iter().any(|(t, _)| *t == test) {
                here.push((test, f.line));
            }
        }
        let non_cargo_counted = lines
            .iter()
            .filter(|l| !l.starts_with("test result:"))
            .map(|l| counted_failures(l))
            .max()
            .unwrap_or(0);
        let counted = non_cargo_counted.max(cargo.counted);
        if here.is_empty() || counted > here.len() {
            return None;
        }
        for (test, line) in here {
            if !named.iter().any(|(t, _)| *t == test) {
                named.push((test, line));
            }
        }
    }
    Some(named)
}

/// The failures of a red the flip rerun takes: named tests only, no more than the flip cap.
pub fn flip_candidate(out: &str) -> Option<Vec<(String, String)>> {
    if !red_suites_csv(out).is_empty() {
        return None;
    }
    named_failures(out).filter(|f| (1..=gate::engine::MAX_GATE_FLIPS).contains(&f.len()))
}

fn publish_status(w: &World, c: &Ctx, path: &Path, kv: &Kv) -> String {
    let pr = kv.get("pr").unwrap_or("");
    let branch = kv.get("branch").unwrap_or("");
    w.forge
        .check_status(&c.s.forge, path, pr, branch)
        .unwrap_or_default()
}

/// The fields [`settle_publish`] refuses a publish record without.
pub const PUBLISH_RECORD_FIELDS: &[&str] = &["pr", "branch", "remote", "forge_branch", "head"];

/// The first of [`PUBLISH_RECORD_FIELDS`] absent or empty in `kv`; None when the record is whole.
pub fn publish_record_missing(kv: &Kv) -> Option<&'static str> {
    PUBLISH_RECORD_FIELDS
        .iter()
        .copied()
        .find(|k| kv.get(k).unwrap_or("").is_empty())
}

/// The locked half: 0 settled or waiting, 1 a fault left for a hand look, 3 red (the
/// caller holds the queue lock; `to-forge` polls this while it holds it for the move).
pub fn settle_publish(w: &World, c: &Ctx, path: &Path) -> i32 {
    settle_locked(w, c, path).0
}

/// [`settle_publish`] plus the check-status answer it judged, which the red half reads.
fn settle_locked(w: &World, c: &Ctx, path: &Path) -> (i32, String) {
    let name = c.r.name.as_str();
    let pfile = c.queue_file("publish");
    let Ok(Some(kv)) = records::read_kv(&pfile) else {
        return (OK, String::new());
    };
    let field = |k: &str| kv.get(k).unwrap_or("").to_string();
    let (pr, remote, forge_branch, head) = (
        field("pr"),
        field("remote"),
        field("forge_branch"),
        field("head"),
    );
    if publish_record_missing(&kv).is_some() {
        w.err(format!(
            "verdict {name}: publish record is missing a field — leaving it for a hand look: {}",
            pfile.display()
        ));
        return (FAIL, String::new());
    }
    // A closed PR's retriggered Gate run can conclude green with its required jobs skipped,
    // so CI's word is not read until the PR itself is known open.
    match w
        .forge
        .pr_state(&c.s.forge, path, &pr)
        .as_deref()
        .map(str::trim)
    {
        Some("open") => {}
        Some(s @ ("closed" | "merged")) => {
            let _ = std::fs::remove_file(&pfile);
            landing_log(
                &c.s.run,
                &format!(
                    "QUEUE PUBLISH_ABANDONED {} repo={name} pr={pr} state={s}",
                    w.clock.now()
                ),
            );
            w.lib.notify(
                &c.s.mailbox,
                name,
                &format!("publish PR {pr} abandoned ({s})"),
                &format!("PR {pr} for {name} is {s}, not open — retiring the publish record without moving {remote}/{forge_branch}. A closed-unmerged PR is never green regardless of what its CI says; the next publish carries anything since."),
            );
            w.out(format!("verdict {name}: publish PR {pr} is {s}, not open — abandoned, {remote}/{forge_branch} untouched"));
            return (OK, String::new());
        }
        s => {
            w.out(format!(
                "verdict {name}: publish PR {pr}: cannot read PR state ({}) — waiting",
                s.filter(|v| !v.is_empty()).unwrap_or("unknown")
            ));
            return (OK, String::new());
        }
    }
    let out = publish_status(w, c, path, &kv);
    if ends_unread_wait(&out) && kv.get(LOG_UNREAD).is_some() {
        let mut cleared = kv.clone();
        cleared.remove(LOG_UNREAD);
        if let Err(e) = write_atomic(&pfile, &cleared.render()) {
            w.err(format!(
                "verdict {name}: publish PR {pr}: cannot clear the unread log's clock: {e}"
            ));
            return (FAIL, out);
        }
    }
    let rc = match normalize_status(first_line(&out)) {
        "green" => {
            if !super::push(
                w,
                name,
                path,
                &remote,
                &format!("{head}:refs/heads/{forge_branch}"),
            ) {
                w.err(format!(
                    "verdict {name}: publish PR {pr} green but {remote}/{forge_branch} would not fast-forward — something moved it; leaving the record for a hand look"
                ));
                w.lib.notify(
                    &c.s.mailbox,
                    name,
                    &format!("publish PR {pr} green but fast-forward refused"),
                    &format!("{remote}/{forge_branch} did not fast-forward to {head} for PR {pr} — something else moved it. Left open for a hand look."),
                );
                return (FAIL, out);
            }
            w.forge.pr_close(&c.s.forge, path, &pr);
            let _ = std::fs::remove_file(&pfile);
            let _ = std::fs::remove_file(c.queue_file("publish-red-streak"));
            let _ = std::fs::remove_file(c.queue_file("publish-fault-retries"));
            let _ = std::fs::remove_file(c.queue_file("publish-redrive"));
            landing_log(
                &c.s.run,
                &format!(
                    "QUEUE PUBLISH_GREEN {} repo={name} pr={pr} head={head}",
                    w.clock.now()
                ),
            );
            w.out(format!("verdict {name}: publish PR {pr} green — {remote}/{forge_branch} fast-forwarded to {head}"));
            OK
        }
        "red" if red_suites_csv(&out).is_empty() && test_red_csv(&out).is_empty() => {
            match publish_unread_wait(w, c, &kv, &pr, &out) {
                Some(rc) => rc,
                None => publish_fault(w, c, path, &kv, &pr, &out),
            }
        }
        "red" => RED,
        "harness_fault" if tagged(&out, "missing-workflow: ").is_empty() => {
            publish_fault(w, c, path, &kv, &pr, &out)
        }
        s => {
            if let Some(&missing) = tagged(&out, "missing-workflow: ").first() {
                let what = format!("publish PR {pr}");
                report_missing_workflow(w, c, "publish-missing-workflow", &head, &what, missing);
                return (OK, out);
            }
            if s == "pending" {
                let marker = c.queue_file("publish-redrive");
                let redriven =
                    std::fs::read_to_string(&marker).ok().as_deref() == Some(head.as_str());
                match checks_drive(
                    w.forge.pr_checks(&c.s.forge, path, &pr).as_deref(),
                    redriven,
                ) {
                    Drive::Wait => {}
                    Drive::Redrive => {
                        match rerun_gate(w, c, path, &field("branch")) {
                            Ok(()) => {
                                let _ = std::fs::write(&marker, &head);
                                w.out(format!("verdict {name}: publish PR {pr}: every check completed with one cancelled and none running — re-driven once"));
                            }
                            Err(why) => rerun_could_not_start(
                                w,
                                c,
                                "publish-rerun-refused",
                                &head,
                                &format!("PR {pr}"),
                                &why,
                            ),
                        }
                        return (OK, out);
                    }
                    Drive::Red => {
                        let _ = std::fs::remove_file(&marker);
                        let out = "red\nfailed-step: checks / cancelled again after a re-drive\n"
                            .to_string();
                        return (RED, out);
                    }
                }
            }
            w.out(format!("verdict {name}: publish PR {pr}: {s} — waiting"));
            OK
        }
    };
    (rc, out)
}

/// The repository has no workflow of the name its check is read by: said, mailed once per head.
fn report_missing_workflow(
    w: &World,
    c: &Ctx,
    marker: &str,
    head: &str,
    what: &str,
    missing: &str,
) {
    let name = c.r.name.as_str();
    let marker = c.queue_file(marker);
    if std::fs::read_to_string(&marker).ok().as_deref() != Some(head) {
        let _ = std::fs::write(&marker, head);
        w.lib.notify(
            &c.s.mailbox,
            name,
            &format!("{what}: {name} has no workflow {missing}"),
            &format!("{what}: {name} has no workflow named {missing}, the name spira.forge_workflows resolves for it — a mapping fault, not a pending run. Add {name}=<workflow name> to spira.forge_workflows."),
        );
    }
    w.out(format!(
        "verdict {name}: {what}: {name} has no workflow {missing} — configuration fault, waiting"
    ));
}

/// `Some`: the red's failed-step log is unread and still inside its bound, so it is not judged.
fn publish_unread_wait(w: &World, c: &Ctx, kv: &Kv, pr: &str, out: &str) -> Option<i32> {
    let name = c.r.name.as_str();
    let line = *tagged(out, STEP_LOG_UNREAD).first()?;
    let now = w.clock.now();
    match log_unread_since(kv) {
        Some(since) if !within_unread_bound(c, since, now) => return None,
        Some(_) => {}
        None => {
            let mut first = kv.clone();
            first.remove(LOG_UNREAD);
            first.push(LOG_UNREAD, &now.to_string());
            if let Err(e) = write_atomic(&c.queue_file("publish"), &first.render()) {
                w.err(format!(
                    "verdict {name}: publish PR {pr}: cannot record the unread log: {e}"
                ));
                return Some(FAIL);
            }
        }
    }
    w.out(format!(
        "verdict {name}: publish PR {pr} red — failed-step log unread ({line}); reading again next pass"
    ));
    Some(OK)
}

/// What a pending publish PR's checks say to do.
#[derive(Debug, PartialEq, Eq)]
pub enum Drive {
    Wait,
    Redrive,
    Red,
}

/// A PR whose checks have all completed with at least one cancelled has nothing running to
/// wait for: re-drive it once, and call a second cancelled result red.
pub fn checks_drive(checks: Option<&[(String, String)]>, redriven: bool) -> Drive {
    let Some(checks) = checks else {
        return Drive::Wait;
    };
    let settled = !checks.is_empty() && checks.iter().all(|(status, _)| status == "COMPLETED");
    if !settled
        || !checks
            .iter()
            .any(|(_, conclusion)| conclusion == "CANCELLED")
    {
        Drive::Wait
    } else if redriven {
        Drive::Red
    } else {
        Drive::Redrive
    }
}

/// Why a re-run did not start.
enum NoRerun {
    /// The run is decided on an unchanged tree: the forge's reason.
    Decided(String),
    Other(String),
}

impl std::fmt::Display for NoRerun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NoRerun::Decided(why) | NoRerun::Other(why) => f.write_str(why),
        }
    }
}

/// Re-run the branch's gate run; Err is why the forge was not asked or refused.
fn rerun_gate(w: &World, c: &Ctx, path: &Path, branch: &str) -> Result<(), NoRerun> {
    let Some(run) = w.forge.run_id(&c.s.forge, path, branch) else {
        return Err(NoRerun::Other(format!("no gate run found for {branch}")));
    };
    match w.forge.workflow_rerun(&c.s.forge, path, &run, false) {
        Rerun::Started => Ok(()),
        Rerun::Decided(why) => Err(NoRerun::Decided(why)),
        Rerun::Failed => Err(NoRerun::Other(format!(
            "the forge refused to re-run run {run} (its reason is in the forge line logged above)"
        ))),
    }
}

/// A re-run that did not start is not an attempt: say why, and mail the operator once per head.
fn rerun_could_not_start(w: &World, c: &Ctx, marker: &str, head: &str, what: &str, why: &NoRerun) {
    let name = c.r.name.as_str();
    w.err(format!(
        "verdict {name}: {what}: re-run of the gate run could not start: {why}"
    ));
    let marker = c.queue_file(marker);
    if std::fs::read_to_string(&marker).ok().as_deref() == Some(head) {
        return;
    }
    let _ = std::fs::write(&marker, head);
    w.lib.notify(
        &c.s.mailbox,
        name,
        &format!("re-run of {what}'s gate run could not start: {why}"),
        &format!("Re-run of {what}'s gate run could not start: {why}. The attempt was not counted; the record is left open."),
    );
}

/// The forge says the run is decided on an unchanged tree, so it will not run again: record the
/// cause on each member and hand the PR to the red settlement, which closes it and files the
/// fix-forward bead. Left open it would block every later publish.
fn decided_red_note(what: &str, out: &str, reason: &str, closed: &str) -> String {
    let evidence = failure_evidence(out).trim().replace('\n', " | ");
    let cause = if evidence.is_empty() {
        String::new()
    } else {
        format!(" Cause: {evidence}.")
    };
    crate::ident::bounded_text(&format!(
        "{what} red, rerun refused (no input changed).{cause} {closed} Forge: {reason}"
    ))
}

fn publish_decided_red(w: &World, c: &Ctx, kv: &Kv, pr: &str, out: &str, reason: &str) -> i32 {
    let name = c.r.name.as_str();
    let note = decided_red_note(
        &format!("Publish PR {pr}"),
        out,
        reason,
        "Closed; fix-forward bead follows.",
    );
    for m in kv.members().into_iter().filter(|m| !m.id.is_empty()) {
        w.lib.comment(&m.id, &note);
    }
    w.out(format!(
        "verdict {name}: publish PR {pr} gate run is red on an unchanged tree ({reason}) — settling as red"
    ));
    RED
}

/// A publish run the gate says never tested the branch: re-run it within the infra budget.
/// No fix-forward bead is filed for a fault; past the budget the operator is mailed once.
fn publish_fault(w: &World, c: &Ctx, path: &Path, kv: &Kv, pr: &str, out: &str) -> i32 {
    let name = c.r.name.as_str();
    let file = c.queue_file("publish-fault-retries");
    let tries: u64 = std::fs::read_to_string(&file)
        .ok()
        .and_then(|t| t.trim().parse().ok())
        .unwrap_or(0);
    let max = c.s.verdict.infra_retries;
    if crate::telemetry::provision_failed(out) {
        let marker = c.queue_file("publish-provision-counted");
        let attempt = format!("{}/{}", kv.get("head").unwrap_or(""), tries.min(max));
        if std::fs::read_to_string(&marker).ok().as_deref() != Some(attempt.as_str()) {
            count_provision_failure(w, name, out);
            if let Err(e) = write_atomic(&marker, &attempt) {
                w.err(format!(
                    "verdict {name}: cannot record that the provision failure was counted: {e}"
                ));
            }
        }
    }
    if classify_fault_rerun(tries, max) {
        if let Err(why) = rerun_gate(w, c, path, kv.get("branch").unwrap_or("")) {
            if let NoRerun::Decided(reason) = &why {
                return publish_decided_red(w, c, kv, pr, out, reason);
            }
            rerun_could_not_start(
                w,
                c,
                "publish-rerun-refused",
                kv.get("head").unwrap_or(""),
                &format!("PR {pr}"),
                &why,
            );
            return OK;
        }
        let _ = write_atomic(&file, &format!("{}\n", tries + 1));
        w.out(format!(
            "verdict {name}: publish PR {pr} harness fault — re-running (attempt {}/{max})",
            tries + 1
        ));
        return OK;
    }
    if tries == max {
        let _ = write_atomic(&file, &format!("{}\n", tries + 1));
        w.lib.notify(
            &c.s.mailbox,
            name,
            &format!("publish PR {pr}: CI harness fault after {max} re-runs"),
            &format!("PR {pr} for {name} ended in a harness fault (the branch was not tested) on every one of {max} re-runs. No fix-forward bead was filed: this is not a code failure. The record is left open."),
        );
    }
    w.out(format!(
        "verdict {name}: publish PR {pr} harness fault — retries exhausted, waiting"
    ));
    OK
}

fn short(s: &str) -> String {
    s.chars().take(12).collect()
}

/// The `## Build` section a builder needs to claim a fix-forward bead: the deliverable, the
/// failing check and run, and the first failing test or error lines from the log.
#[allow(clippy::too_many_arguments)]
fn build_section(
    name: &str,
    pr: &str,
    head: &str,
    run_url: &str,
    suites: &str,
    failed_steps: &[&str],
    step_log: &[&str],
    fail_lines: &str,
) -> String {
    let mut s = format!(
        "## Build\n\nMake {name}'s CI green at publish PR {pr}'s head ({}).\n\n",
        short(head)
    );
    let check = if !suites.is_empty() {
        suites.replace(',', ", ")
    } else if !failed_steps.is_empty() {
        failed_steps.join("; ")
    } else {
        "<not named by the forge>".to_string()
    };
    s.push_str(&format!("Failing check: {check}\n"));
    s.push_str(&format!(
        "Run: {}\n\n",
        if run_url.is_empty() {
            "<run link unavailable>"
        } else {
            run_url
        }
    ));
    let tests: Vec<&str> = step_log
        .iter()
        .copied()
        .filter(|l| l.trim().starts_with("FAILED ") || cargo_test_failed_line(l).is_some())
        .map(str::trim)
        .collect();
    let first: Vec<String> = if !tests.is_empty() {
        tests.iter().take(10).map(|l| l.to_string()).collect()
    } else if !fail_lines.is_empty() {
        fail_lines.lines().take(10).map(str::to_string).collect()
    } else {
        step_log.iter().take(10).map(|l| l.to_string()).collect()
    };
    if first.is_empty() {
        s.push_str(
            "First failing lines: <none captured — read the run log (gh run view --log-failed)>\n",
        );
    } else {
        s.push_str("First failing lines:\n");
        for l in first {
            s.push_str(&format!("{l}\n"));
        }
    }
    s
}

/// The unlocked half of a red publish: attribute locally, file ONE fix-forward bead, retire
/// the record, mark the head so `publish` waits for a change (§2.1).
pub fn settle_publish_red(w: &World, c: &Ctx, path: &Path, out: &str) -> i32 {
    let name = c.r.name.as_str();
    let pfile = c.queue_file("publish");
    let Ok(Some(kv)) = records::read_kv(&pfile) else {
        return OK;
    };
    let field = |k: &str| kv.get(k).unwrap_or("").to_string();
    let (pr, forge_sha, head) = (field("pr"), field("base"), field("head"));
    let suites = red_suites_csv(out);
    let run_url = tagged(out, "run-url: ")
        .last()
        .map(|s| s.to_string())
        .unwrap_or_default();
    let run_id = tagged(out, "run-id: ")
        .last()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.chars().all(|ch| ch.is_ascii_digit()))
        .unwrap_or_default();
    let failed_steps = tagged(out, "failed-step: ");
    let step_log = tagged(out, "step-log: ");
    let ids: Vec<String> = kv
        .members()
        .into_iter()
        .map(|m| m.id)
        .filter(|i| !i.is_empty())
        .collect();
    let member_ids = ids.join(",");

    // Local attribution (attribute.sh, a per-suite without-member rebuild against this
    // published range) is retired with attribute.sh, sp-uwhx0 — not ported: it bisects a
    // one-off range, not a round, and the batcher's own attribution (attrib.rs, sp-hvtgs)
    // has no seam for that shape. The fix-forward bead still files either way; it just
    // names red suites and members instead of a local reproduction.
    let fail_lines = if suites.is_empty() {
        String::new()
    } else {
        w.forge
            .run_id(&c.s.forge, path, &field("branch"))
            .map(|run| {
                w.forge
                    .fail_lines(&c.s.forge, path, &run, &suites.replace(',', " "))
            })
            .unwrap_or_default()
    };
    let mut fail_lines = fail_lines.trim_end().to_string();
    if fail_lines.is_empty() {
        fail_lines = capped_failures(out).join("\n");
    }
    w.lib.cancel_runs(&c.s.forge, path, &field("branch"));
    w.forge.pr_close(&c.s.forge, path, &pr);

    let filed_marker = c.queue_file(&format!("publish-red-run-{run_id}"));
    if !run_id.is_empty() {
        if let Ok(Some(prior)) = records::read_kv(&filed_marker) {
            let _ = std::fs::remove_file(&pfile);
            let _ = write_atomic(
                &c.queue_file("publish-red"),
                &format!(
                    "head={head}\nfix_forward={}\nsuites={suites}\n",
                    prior.get("fix_forward").unwrap_or("<create-failed>")
                ),
            );
            w.out(format!("verdict {name}: publish PR {pr} red — run {run_id} already has tracker {}; not filing another", prior.get("fix_forward").unwrap_or("?")));
            return OK;
        }
    }

    let mut body = format!(
        "Publish PR {pr} red for {name} ({}).\n\n",
        if run_url.is_empty() {
            "run link unavailable"
        } else {
            &run_url
        }
    );
    body.push_str(&format!(
        "Published range: {}..{}\n",
        short(&forge_sha),
        short(&head)
    ));
    body.push_str(&format!(
        "Red suites: {}\n\n",
        if suites.is_empty() {
            "<none named>"
        } else {
            &suites
        }
    ));
    if !fail_lines.is_empty() {
        body.push_str(&format!("Failing lines:\n{fail_lines}\n\n"));
    }
    if !failed_steps.is_empty() {
        body.push_str("Failed steps:\n");
        for f in &failed_steps {
            body.push_str(&format!("- {f}\n"));
        }
        if !step_log.is_empty() {
            body.push_str(&format!(
                "\nLog tail of the failed step:\n{}\n",
                step_log.join("\n")
            ));
        }
        body.push('\n');
    }
    body.push_str(&format!(
        "Members in this publish: {}\n\n",
        if member_ids.is_empty() {
            "<none>"
        } else {
            &member_ids
        }
    ));
    body.push_str("Fix forward on local/main — the next publish carries the fix. Production was never rolled back and no member bead was reopened.\n\n");
    body.push_str(&build_section(
        name,
        &pr,
        &head,
        &run_url,
        &suites,
        &failed_steps,
        &step_log,
        &fail_lines,
    ));
    let title = if suites.is_empty() {
        format!("publish PR {pr} red for {name}")
    } else {
        format!("publish PR {pr} red for {name}: {suites}")
    };
    let actor = w.var("SPIRA_QUEUE_ACTOR").unwrap_or_else(|| "queue".into());
    let prior = records::read_kv(&c.queue_file("publish-red"))
        .ok()
        .flatten()
        .filter(|k| !suites.is_empty() && k.get("suites") == Some(suites.as_str()));
    let mut labels = format!("spira,plan,repo:{name}");
    if !c.s.verdict.red_tracker_label.is_empty() {
        labels.push(',');
        labels.push_str(&c.s.verdict.red_tracker_label);
    }
    let amended = prior.as_ref().and_then(|k| k.get("fix_forward")).filter(|id| id.starts_with(|ch: char| ch.is_ascii_alphanumeric()) && !id.starts_with('<')).map(str::to_string).filter(|id| {
        let noted = w.lib.amend_bug(&actor, id, &format!("Publish PR {pr} red again for the same suites ({suites}); {}. Range {}..{}; members: {}.{}", if run_url.is_empty() { "run link unavailable" } else { &run_url }, short(&forge_sha), short(&head), if member_ids.is_empty() { "<none>" } else { &member_ids }, if fail_lines.is_empty() { String::new() } else { format!("\nFailing lines:\n{fail_lines}") }));
        if let Err(NotFiled::Refused(why)) = &noted {
            report_refused_filing(w, c, &format!("note on {id}: {title}"), &labels, why);
        }
        noted == Ok(true)
    });
    let mut not_filed = None;
    let fid = amended.clone().or_else(|| {
        match w
            .lib
            .create_bug(&actor, &title, &c.s.publish_red_priority, &labels, &body)
        {
            Ok(id) => {
                w.lc.create_bead_in(&id, &c.r.name);
                Some(id)
            }
            Err(NotFiled::Refused(why)) => {
                report_refused_filing(w, c, &title, &labels, &why);
                not_filed = Some(format!("not filed, the content door refused it: {why}"));
                None
            }
            Err(NotFiled::Unknown(why)) => {
                not_filed = Some(format!(
                    "unknown whether {title:?} was filed, look it up by that title: {why}"
                ));
                None
            }
        }
    });
    let fid_s = fid.clone().unwrap_or_else(|| "<create-failed>".into());

    let _ = std::fs::remove_file(&pfile);
    if !run_id.is_empty() && fid.is_some() {
        let _ = write_atomic(&filed_marker, &format!("fix_forward={fid_s}\n"));
    }
    let _ = std::fs::remove_file(c.queue_file("publish-fault-retries"));
    // Read by `publish`: holds off the next publish of this same head.
    let _ = write_atomic(
        &c.queue_file("publish-red"),
        &format!("head={head}\nfix_forward={fid_s}\nsuites={suites}\n"),
    );
    let suites_s = if !suites.is_empty() {
        suites.clone()
    } else {
        Some(test_red_csv(out))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "none".to_string())
    };
    landing_log(
        &c.s.run,
        &format!(
            "QUEUE PUBLISH_RED {} repo={name} pr={pr} suites={suites_s} fix_forward={fid_s}",
            w.clock.now()
        ),
    );
    w.lib.notify(
        &c.s.mailbox,
        name,
        &format!("publish PR {pr} red"),
        &format!(
            "PR {pr} red (suites: {suites_s}). Fix-forward bead: {}.",
            fid.clone().or(not_filed).unwrap_or_default()
        ),
    );
    w.out(format!(
        "verdict {name}: publish PR {pr} red — {} fix-forward {fid_s}",
        if amended.is_some() {
            "amended open"
        } else {
            "filed"
        }
    ));
    escalate_red_streak(w, c, path, &pr, &forge_sha, fid.as_deref(), ids.len());
    // A red publish with no fix-forward bead is a fault the operator must see.
    if fid.is_none() {
        FAIL
    } else {
        OK
    }
}

/// Counts this red in the repo's run of consecutive red publish PRs and mails the operator
/// once, when the run reaches `publish_red_escalate_after`; a green publish ends the run.
fn escalate_red_streak(
    w: &World,
    c: &Ctx,
    path: &Path,
    pr: &str,
    forge_sha: &str,
    tracker: Option<&str>,
    pr_members: usize,
) {
    let name = c.r.name.as_str();
    let file = c.queue_file("publish-red-streak");
    let prior = records::read_kv(&file).ok().flatten();
    let list = |k: &str| -> Vec<String> {
        prior
            .as_ref()
            .and_then(|kv| kv.get(k))
            .unwrap_or("")
            .split(',')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    };
    let mut prs = list("prs");
    let mut trackers = list("trackers");
    let mut escalated = prior.as_ref().and_then(|kv| kv.get("escalated")) == Some("1");
    if !prs.iter().any(|p| p == pr) {
        prs.push(pr.to_string());
    }
    if let Some(t) = tracker.filter(|t| !trackers.iter().any(|x| x == t)) {
        trackers.push(t.to_string());
    }
    let threshold = c.s.publish_red_escalate_after;
    if threshold > 0 && prs.len() >= threshold && !escalated {
        let waiting =
            c.r.landref
                .as_deref()
                .and_then(|l| super::publish::range_members(w, path, forge_sha, l).ok())
                .map_or(pr_members, |m| m.len());
        w.scripts.mail_operator(
            &format!("{name}: {} consecutive publishes red", prs.len()),
            &format!(
                "Publish PRs {} for {name} all went red; no publish has landed since the first.\n\n\
                 Open tracker beads: {}.\n\
                 Landed beads waiting to publish: {waiting}.\n\n\
                 Every deploy of {name} is blocked until a publish goes green.\n\
                 Default: leave the trackers to the loop; a fix landing on local/main is carried by the next publish.\n",
                prs.join(", "),
                if trackers.is_empty() { "none".into() } else { trackers.join(", ") },
            ),
        );
        escalated = true;
    }
    let _ = write_atomic(
        &file,
        &format!(
            "prs={}\ntrackers={}\nescalated={}\n",
            prs.join(","),
            trackers.join(","),
            u8::from(escalated)
        ),
    );
}

// ------------------------------------------------------------------------ queue.forge

/// Take the queue lock, waiting up to `lock_wait` seconds (flock -w), polling each second.
fn lock_waiting(w: &World, c: &Ctx) -> Result<Guard, bool> {
    let mut waited = 0;
    loop {
        match lock::try_lock_as(&c.s.queue_dir, &c.r.name, "verdict") {
            Acquire::Held(g) => return Ok(g),
            Acquire::Unopenable => return Err(false),
            Acquire::Busy if waited >= c.s.verdict.lock_wait => return Err(true),
            Acquire::Busy => {
                w.clock.sleep(1);
                waited += 1;
            }
        }
    }
}

fn forge_pass(w: &World, c: &Ctx, path: &Path) -> i32 {
    let name = c.r.name.as_str();
    let skips_file = c.queue_file("lock-skips");
    let guard = match lock_waiting(w, c) {
        Ok(g) => g,
        Err(false) => {
            w.err(format!("verdict {name}: cannot open lock file"));
            return FAIL;
        }
        Err(true) => {
            let skips = std::fs::read_to_string(&skips_file)
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .unwrap_or(0)
                + 1;
            let _ = std::fs::write(&skips_file, format!("{skips}\n"));
            if skips == c.s.verdict.lock_starve_max {
                w.out(format!("verdict {name}: queue lock starvation — skipped {skips} consecutive ticks waiting for lock"));
            } else {
                w.out(format!(
                    "verdict {name}: another queue operation holds the lock"
                ));
            }
            return OK;
        }
    };
    let _ = std::fs::remove_file(&skips_file);
    let open = forge_batch::read(w, c);
    let mut rc = match &open {
        Err(e) => {
            w.err(format!(
                "verdict {name}: cannot tell whether {name} has an open batch: {e}"
            ));
            FAIL
        }
        Ok(Some(o)) if o.is_opening() => {
            w.out(format!("verdict {name}: {} is still opening — `queue batch sweep` adopts its PR or releases it", o.place()));
            OK
        }
        Ok(Some(o)) => process(w, c, path, o),
        Ok(None) => OK,
    };
    let file_era = matches!(&open, Ok(Some(o)) if matches!(o.at, forge_batch::At::File(_)));
    if forge_batch::on_store(w) && !file_era {
        let swept = super::batch::sweep_locked(w, c, path);
        if rc == OK {
            rc = swept;
        }
    } else {
        close_stray_queue_prs(w, c, path);
    }
    drop(guard);
    // D2: the express-takeover stash had one writer (batch.sh, retired). Never silently skip one.
    let stashed = stashed_attributions(&c.s.queue_dir.join(name));
    if !stashed.is_empty() {
        for f in &stashed {
            w.err(format!(
                "verdict {name}: {} is an express-takeover stash — its attribution is retired (DESIGN-verdict.md D2); settle it by hand (queue abandon) and remove it",
                f.display()
            ));
        }
        return FAIL;
    }
    rc
}

/// A queue PR whose branch is not the recorded batch is a duplicate cut: close it and cancel
/// its runs. A record that exists but names no branch is unreadable, so nothing is closed.
fn close_stray_queue_prs(w: &World, c: &Ctx, path: &Path) {
    let recorded = match forge_batch::read(w, c) {
        Ok(None) => String::new(),
        Ok(Some(o)) => match o.kv.get("branch").filter(|b| !b.is_empty()) {
            Some(b) => b.to_string(),
            None => return,
        },
        Err(_) => return,
    };
    let Some(prs) = w.forge.queue_prs(&c.s.forge, path) else {
        return;
    };
    for (pr, branch) in prs.into_iter().filter(|(_, b)| *b != recorded) {
        w.out(format!(
            "verdict {}: closing stray queue PR {pr} ({branch}) — not the recorded batch",
            c.r.name
        ));
        w.forge.pr_close(&c.s.forge, path, &pr);
        w.lib.cancel_runs(&c.s.forge, path, &branch);
    }
}

fn stashed_attributions(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    n.starts_with("attributing-") && !n.ends_with(".lock") && p.is_file()
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// The pending branch's decision (verdict.sh `verdict_action pending`). `run_age`/`idle`
/// are seconds already elapsed, None when unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pending {
    WaitUnknown,
    WaitRunning,
    WaitProgressing,
    Cancel,
}

pub fn classify_pending(
    run_age: Option<u64>,
    idle: Option<u64>,
    maxsec: u64,
    idle_max: u64,
) -> Pending {
    let Some(age) = run_age else {
        return Pending::WaitUnknown;
    };
    if age < maxsec {
        return Pending::WaitRunning;
    }
    match idle {
        Some(i) if i < idle_max => Pending::WaitProgressing,
        _ => Pending::Cancel,
    }
}

/// The harness-fault branch's decision: re-run while the budget lasts.
pub fn classify_fault_rerun(retries: u64, max_retries: u64) -> bool {
    retries < max_retries
}

/// `run-metadata`'s start time and the LATEST last-activity (a step's own timestamp lags
/// the job's). Unparseable values are unknown.
pub fn parse_run_metadata(meta: &str) -> (Option<u64>, Option<u64>) {
    let mut started = None;
    let mut last: Option<u64> = None;
    for l in meta.lines() {
        if let Some(v) = l.strip_prefix("started-at: ") {
            started = v.trim().parse().ok();
        } else if let Some(v) = l.strip_prefix("last-activity: ") {
            if let Ok(t) = v.trim().parse::<u64>() {
                last = Some(last.map_or(t, |m| m.max(t)));
            }
        }
    }
    (started, last)
}

/// The run's declared job timeout in seconds, which the stuck-run cap may never undercut.
pub fn parse_declared_timeout(meta: &str) -> Option<u64> {
    meta.lines()
        .filter_map(|l| l.strip_prefix("timeout-sec: ")?.trim().parse().ok())
        .max()
}

struct Batch<'a> {
    name: &'a str,
    path: &'a Path,
    rec: &'a Open,
    kv: Kv,
    pr: String,
    head: String,
    base_sha: String,
    branch: String,
    members: Vec<Member>,
    pr_state: String,
}

impl Batch<'_> {
    fn members_str(&self) -> String {
        self.kv.get("members").unwrap_or("").to_string()
    }
}

fn process(w: &World, c: &Ctx, path: &Path, rec: &Open) -> i32 {
    let name = c.r.name.as_str();
    let kv = rec.kv.clone();
    let g = |k: &str| kv.get(k).unwrap_or("").to_string();
    // ONE WRITER PER OPEN BATCH (sp-91hb5): a concierge claim refuses the whole pass.
    let actor = w
        .var("SPIRA_QUEUE_ACTOR")
        .unwrap_or_else(|| "verdict".into());
    let owner = kv.get("owner").unwrap_or("");
    if claim_binds(w, owner, &actor) {
        if let Some(rc) = super::reconcile::ended(w, c, path, rec, &kv) {
            return rc;
        }
        owner_refused(w, owner, &actor, &format!("verdict {name}"));
        return OK;
    }
    if let Some(rc) = super::reconcile::step(w, c, path, rec, &kv) {
        return rc;
    }
    let (pr, head, base_sha) = (g("pr"), g("head"), g("base"));
    if pr.is_empty() || head.is_empty() || base_sha.is_empty() {
        w.err(format!("verdict {name}: malformed batch record"));
        return FAIL;
    }
    let Some(base) = c.r.landref.clone() else {
        w.err(format!("verdict {name}: cannot resolve base ref"));
        return FAIL;
    };
    let members: Vec<Member> = kv
        .get("members")
        .unwrap_or("")
        .split_whitespace()
        .map(Member::parse_record)
        .collect();
    let pr_state = w
        .forge
        .pr_state(&c.s.forge, path, &pr)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".into());
    let b = Batch {
        name,
        path,
        rec,
        pr,
        head,
        base_sha,
        branch: g("branch"),
        members,
        kv,
        pr_state,
    };

    let answer = w.forge.check_status(&c.s.forge, path, &b.pr, &b.branch);
    let answered = answer.is_some();
    let out = answer.unwrap_or_else(|| "pending".into());
    if answered && ends_unread_wait(&out) && b.kv.get(LOG_UNREAD).is_some() {
        if let Err(e) = rewrite(w, c, &b, &[LOG_UNREAD], &[]) {
            w.err(format!(
                "verdict {name}: PR {} cannot clear the unread log's clock: {e}",
                b.pr
            ));
            return FAIL;
        }
    }
    let raw = first_line(&out);
    let status = normalize_status(if raw.is_empty() { "pending" } else { raw }).to_string();
    if let Some(&missing) = tagged(&out, "missing-workflow: ").first() {
        record_forge_state(w, c, &b, &status, "", "");
        let what = format!("PR {}", b.pr);
        report_missing_workflow(w, c, "batch-missing-workflow", &b.head, &what, missing);
        return OK;
    }
    if status != "pending" {
        record_forge_state(w, c, &b, &status, "", "");
        // An unread red has not judged anything yet, so it is no certification pass.
        let unjudged = status == "red"
            && !tagged(&out, STEP_LOG_UNREAD).is_empty()
            && log_unread_since(&b.kv)
                .is_none_or(|since| within_unread_bound(c, since, w.clock.now()));
        if !unjudged {
            record_pass(w, c, &b, &status, &out);
        }
    }
    match status.as_str() {
        "pending" => pending(w, c, &b),
        "harness_fault" => harness_fault(w, c, &b, &out),
        "green" => green(w, c, &b, &base, &out),
        "red" => red(w, c, &b, &out),
        s => {
            w.err(format!(
                "verdict {name}: PR {} unknown check status: {s}",
                b.pr
            ));
            FAIL
        }
    }
}

/// What the verdict last saw of the forge for this batch, left where the ops pane reads it so
/// the pane never polls the forge itself.
fn record_forge_state(w: &World, c: &Ctx, b: &Batch, ci: &str, run: &str, meta: &str) {
    let (started, last) = parse_run_metadata(meta);
    let step = meta
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("running-step: "))
        .unwrap_or("")
        .trim();
    let mut kv = Kv::default();
    kv.push("batch_id", b.kv.get("batch_id").unwrap_or(""));
    kv.push("pr", &b.pr);
    kv.push("pr_state", &b.pr_state);
    kv.push("ci", ci);
    kv.push("run", run);
    kv.push(
        "run_started",
        &started.map(|t| t.to_string()).unwrap_or_default(),
    );
    kv.push(
        "last_activity",
        &last.map(|t| t.to_string()).unwrap_or_default(),
    );
    kv.push("step", &records::one_line(step));
    kv.push("wall", &c.s.verdict.ci_maxsec.to_string());
    kv.push("observed", &w.clock.now().to_string());
    // On the store the batch's own record carries it, as `forge.<field>`.
    let written = match &b.rec.at {
        forge_batch::At::Store(_) => {
            let fields: Vec<(String, String)> = kv
                .lines
                .iter()
                .filter(|(k, _)| k != "batch_id" && k != "pr")
                .map(|(k, v)| (format!("forge.{k}"), v.clone()))
                .collect();
            let drop: Vec<&str> = fields.iter().map(|(k, _)| k.as_str()).collect();
            let add: Vec<(&str, &str)> = fields
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            rewrite(w, c, b, &drop, &add)
        }
        forge_batch::At::File(_) => {
            write_atomic(&c.queue_file(forge_batch::FORGE_STATE), &kv.render())
        }
    };
    if let Err(e) = written {
        w.err(format!(
            "verdict {}: cannot record the forge state: {e}",
            b.name
        ));
    }
}

/// One `cert-pass` row per judged CI run of the batch, so readers of the family see forge
/// batches as they see rounds. The batch record keeps what was recorded, so a verdict pass that
/// re-reads the same settled run (a failed push, a held PR) writes no second row.
fn record_pass(w: &World, c: &Ctx, b: &Batch, status: &str, out: &str) {
    use tsd::pass::{Cause, PassRecord, Place};
    let retries = b.kv.get("retries").unwrap_or("0");
    let flip = b.kv.get("flip_rerun").map_or("", |_| "+flip");
    let key = format!("{}/{retries}/{status}{flip}", b.head);
    if b.kv.get("pass_recorded") == Some(key.as_str()) {
        return;
    }
    let batch = [
        b.kv.get("batch_id"),
        Some(b.branch.as_str()),
        Some(b.pr.as_str()),
    ]
    .into_iter()
    .flatten()
    .find(|v| !v.is_empty())
    .unwrap_or("")
    .to_string();
    let passes: u64 =
        b.kv.get("passes")
            .and_then(|p| p.trim().parse().ok())
            .unwrap_or(0);
    let now = w.clock.now();
    let started = w
        .forge
        .run_id(&c.s.forge, b.path, &b.branch)
        .and_then(|r| parse_run_metadata(&w.forge.run_metadata(&c.s.forge, b.path, &r)).0);
    let cause = match status {
        "green" if tagged(out, "head-sha: ").last().map(|h| h.trim()) == Some(b.head.as_str()) => {
            Cause::Green
        }
        "red" => Cause::RedAttributed,
        _ => Cause::Infra,
    };
    let rec = PassRecord {
        repo: b.name.to_string(),
        batch,
        pass: (passes + 1).to_string(),
        members: b.members.iter().map(|m| m.id.clone()).collect(),
        instance_type: String::new(),
        vcpus: None,
        place: Place::Local,
        capacity_wait_s: 0,
        boot_s: 0,
        build_s: 0,
        suites_s: started.map_or(0, |s| now.saturating_sub(s)),
        attribution_s: 0,
        cause,
        detail: format!("PR {}", b.pr),
        fences: Vec::new(),
        unit_build_secs: 0,
        unit_run_secs: 0,
        unit_tests: 0,
        unit_slowest: String::new(),
        disk_peak_b: None,
    };
    let written = rec.write(&c.s.run, &tsd::default_host(), &tsd::iso_utc(now));
    let marked = written.and_then(|()| {
        rewrite(
            w,
            c,
            b,
            &["pass_recorded", "passes"],
            &[
                ("pass_recorded", &key),
                ("passes", &(passes + 1).to_string()),
            ],
        )
    });
    if let Err(e) = marked {
        w.err(format!(
            "verdict {}: cannot record the certification pass: {e}",
            b.name
        ));
    }
}

fn pending(w: &World, c: &Ctx, b: &Batch) -> i32 {
    let (name, pr) = (b.name, &b.pr);
    let now = w.clock.now();
    let run = w.forge.run_id(&c.s.forge, b.path, &b.branch);
    let meta = run
        .as_ref()
        .map(|r| w.forge.run_metadata(&c.s.forge, b.path, r))
        .unwrap_or_default();
    let (started, last) = parse_run_metadata(&meta);
    record_forge_state(w, c, b, "pending", run.as_deref().unwrap_or(""), &meta);
    let maxsec =
        c.s.verdict
            .ci_maxsec
            .max(parse_declared_timeout(&meta).unwrap_or(0));
    let run_age = match (started, &run) {
        (Some(s), _) => Some(now.saturating_sub(s)),
        (None, None) => Some(
            now.saturating_sub(
                b.kv.get("opened")
                    .and_then(|o| o.trim().parse().ok())
                    .unwrap_or(0),
            ),
        ),
        (None, Some(_)) => None,
    };
    let idle = last.map(|l| now.saturating_sub(l));
    let run_s = run.clone().unwrap_or_default();
    match classify_pending(run_age, idle, maxsec, c.s.verdict.ci_idle_sec) {
        Pending::WaitUnknown => w.out(format!(
            "verdict {name}: PR {pr} pending (run {run_s} age unknown)"
        )),
        Pending::WaitRunning => w.out(format!(
            "verdict {name}: PR {pr} pending (run age {}s)",
            run_age.unwrap_or(0)
        )),
        Pending::WaitProgressing => w.out(format!(
            "verdict {name}: PR {pr} run {} progressing (last activity {}s ago)",
            run.as_deref().unwrap_or("?"),
            idle.unwrap_or(0)
        )),
        Pending::Cancel => {
            // Cancel explicitly so the shutdown is logged; the next pass sees harness_fault.
            if let Some(r) = &run {
                w.forge.run_cancel(&c.s.forge, b.path, r);
            }
            w.out(format!(
                "verdict {name}: PR {pr} run stuck ({}s, idle {}s) — cancelled; will retry on next pass",
                run_age.unwrap_or(0),
                idle.unwrap_or(0)
            ));
        }
    }
    OK
}

fn rewrite(
    w: &World,
    c: &Ctx,
    b: &Batch,
    drop: &[&str],
    add: &[(&str, &str)],
) -> Result<(), String> {
    b.rec.rewrite(w, c, drop, add)
}

/// The batch is settled: its record answers as open no longer.
fn drop_record(w: &World, c: &Ctx, b: &Batch) {
    if let Err(e) = b.rec.remove(w, c, "settled") {
        w.err(format!(
            "verdict {}: ALARM: PR {}'s batch is settled but its record ({}) could not be closed: {e} — it still reads as open",
            b.name,
            b.pr,
            b.rec.place()
        ));
    }
}

/// Abandon the batch on spira-lc, which requeues every member: CERTIFIED if certified at an
/// unchanged tip, otherwise SUBMITTED. Reported, never fatal: the PR and the record are going
/// either way. False when the machine refused, for the caller that keeps the record.
fn lc_requeue(w: &World, c: &Ctx, b: &Batch, reason: &str) -> bool {
    let Some(id) = b.kv.get("batch_id") else {
        return true;
    };
    let r = crate::ident::bounded_text(reason);
    let abandoned = super::lc_abandon(w, id, "verdict.sh", &r);
    if let Err((rc, e)) = &abandoned {
        w.err(format!(
            "verdict: spira-lc abandon-batch refused for {id} (rc={rc}): {e}"
        ));
    }
    super::round::retire_menders(w, c, id, reason);
    abandoned.is_ok()
}

/// Close the PR and requeue every member (CERTIFIED if certified at an unchanged tip,
/// otherwise SUBMITTED); the record goes.
fn close_and_certify(w: &World, c: &Ctx, b: &Batch) {
    w.lib.cancel_runs(&c.s.forge, b.path, &b.branch);
    w.forge.pr_close(&c.s.forge, b.path, &b.pr);
    lc_requeue(w, c, b, "batch closed");
    drop_record(w, c, b);
}

/// A capacity failure changes nothing on a re-run or a re-cut: close the batch, hold the repo
/// off for an exponentially growing, bounded interval, and say so once (the first failure).
fn capacity_fault(w: &World, c: &Ctx, b: &Batch, marker: &str) -> i32 {
    let (name, pr) = (b.name, &b.pr);
    let file = c.queue_file("capacity-backoff");
    let failures = records::read_kv(&file)
        .ok()
        .flatten()
        .and_then(|k| k.get("failures").and_then(|f| f.trim().parse::<u32>().ok()))
        .unwrap_or(0)
        + 1;
    let (min, max) = (
        c.s.verdict.capacity_backoff_min,
        c.s.verdict
            .capacity_backoff_max
            .max(c.s.verdict.capacity_backoff_min),
    );
    let wait = min.saturating_mul(1u64 << (failures - 1).min(20)).min(max);
    let until = w.clock.now() + wait;
    if let Err(e) = write_atomic(
        &file,
        &format!(
            "failures={failures}\nuntil={until}\nreason={}\n",
            records::one_line(marker)
        ),
    ) {
        w.err(format!(
            "verdict {name}: cannot record the capacity backoff: {e}"
        ));
    }
    w.out(format!("verdict {name}: PR {pr} provision failed on capacity ({marker}) — closing batch; no re-cut for {wait}s (failure {failures})"));
    close_and_certify(w, c, b);
    if failures == 1 {
        w.scripts.mail_operator(
            &format!("Merge queue: {name} waiting on capacity"),
            &format!("## Note\nMerge queue batch for {name} failed in provision on capacity ({marker}). PR {pr} closed, members requeued.\n\nThe repo is not re-cut until capacity changes: backing off {wait}s, doubling per consecutive capacity failure up to {max}s. Reported once; further failures are silent.\n"),
        );
    }
    OK
}

/// The forge will not re-run a batch run that is decided on an unchanged tree: record the cause
/// on each member and close the PR, requeuing them. Left open
/// it would be re-attempted every pass.
fn batch_decided_red(w: &World, c: &Ctx, b: &Batch, out: &str, reason: &str) -> i32 {
    let (name, pr) = (b.name, &b.pr);
    let note = decided_red_note(&format!("Batch PR {pr}"), out, reason, "Closed; requeued.");
    for m in &b.members {
        w.lib.comment(&m.id, &note);
    }
    w.out(format!(
        "verdict {name}: PR {pr} gate run is red on an unchanged tree ({reason}) — closing batch; members requeued"
    ));
    close_and_certify(w, c, b);
    OK
}

/// The record key holding which attempt's provision failure has been counted.
const PROVISION_COUNTED: &str = "provision_counted";

fn count_provision_failure(w: &World, repo: &str, out: &str) {
    let endpoint = w.env.config("SPIRA_METRICS_ENDPOINT").ok();
    crate::telemetry::push_provision_failed(
        &spira_otel::metrics::sink_for(endpoint.as_deref(), crate::telemetry::COMPONENT),
        repo,
        crate::telemetry::provision_reason(out),
    );
}

/// A record left open is judged again every pass, so each attempt is counted once.
fn count_batch_provision_failure(w: &World, c: &Ctx, b: &Batch, out: &str) {
    if !crate::telemetry::provision_failed(out) {
        return;
    }
    // The head too: a rebuild starts the retries again.
    let retries = b.kv.get("retries").unwrap_or("0").trim();
    let attempt = format!("{}/{retries}", b.head);
    if b.kv.get(PROVISION_COUNTED) == Some(attempt.as_str()) {
        return;
    }
    count_provision_failure(w, b.name, out);
    if let Err(e) = rewrite(
        w,
        c,
        b,
        &[PROVISION_COUNTED],
        &[(PROVISION_COUNTED, &attempt)],
    ) {
        w.err(format!(
            "verdict {}: cannot record that the provision failure was counted: {e}",
            b.name
        ));
    }
}

fn harness_fault(w: &World, c: &Ctx, b: &Batch, out: &str) -> i32 {
    let (name, pr) = (b.name, &b.pr);
    count_batch_provision_failure(w, c, b, out);
    if let Some(marker) = tagged(out, "capacity: ").last() {
        return capacity_fault(w, c, b, marker.trim());
    }
    let retries: u64 =
        b.kv.get("retries")
            .and_then(|r| r.trim().parse().ok())
            .unwrap_or(0);
    let mut max = c.s.verdict.infra_retries;
    let lost = tagged(out, "runner-lost: ").last().map(|l| l.trim());
    if let Some(lost) = lost {
        max = max.min(1);
        let market = tagged(out, "runner-market: ")
            .last()
            .map_or("unknown", |m| m.trim());
        crate::telemetry::sink().push(
            &[spira_otel::metrics::Point::Count {
                name: "spira_queue_runner_lost",
                value: 1,
            }],
            &[("repo", name), ("market", market)],
        );
        w.out(format!("verdict {name}: PR {pr} runner lost ({lost}, market {market}) — environment fault, no member charged"));
    }
    if classify_fault_rerun(retries, max) {
        if let Err(why) = rerun_gate(w, c, b.path, &b.branch) {
            if let NoRerun::Decided(reason) = &why {
                return batch_decided_red(w, c, b, out, reason);
            }
            rerun_could_not_start(
                w,
                c,
                "batch-rerun-refused",
                b.kv.get("head").unwrap_or(""),
                &format!("PR {pr}"),
                &why,
            );
            return OK;
        }
        w.out(format!(
            "verdict {name}: PR {pr} harness fault — re-running (attempt {}/{max})",
            retries + 1
        ));
        if let Err(e) = rewrite(
            w,
            c,
            b,
            &["retries"],
            &[("retries", &(retries + 1).to_string())],
        ) {
            w.err(format!("verdict {name}: cannot record the retry: {e}"));
            return FAIL;
        }
        return OK;
    }
    w.out(format!(
        "verdict {name}: PR {pr} harness fault — retries exhausted; closing batch"
    ));
    close_and_certify(w, c, b);
    if lost.is_some() {
        w.scripts.mail_operator(
            &format!("Merge queue: {name} runner lost twice on one tip (environment fault)"),
            &format!("## Environment fault\nMerge queue batch for {name}: the CI runner vanished on {} consecutive runs of PR {pr} (head {}). No test failed and no member was ejected. Members requeued.\n", retries + 1, b.head),
        );
        return OK;
    }
    w.scripts.mail_operator(
        &format!("Merge queue: {name} CI fault after {} attempts", retries + 1),
        &format!(
            "## Note\nMerge queue batch for {name} closed after {} failed CI run attempts.\n\nPR {pr} (head {}) has been closed. Members requeued.\n",
            retries + 1,
            b.head
        ),
    );
    OK
}

fn land_member(w: &World, c: &Ctx, path: &Path, m: &Member, sha: &str) {
    w.lib.gh_issue_closeout(&m.id, sha, path);
    super::helpers::close_on_land(w, &c.s.submitted_label, &m.id, sha);
}

fn green(w: &World, c: &Ctx, b: &Batch, base: &str, out: &str) -> i32 {
    let (name, pr) = (b.name, &b.pr);
    let ci_head = tagged(out, "head-sha: ")
        .last()
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if ci_head.is_empty() || ci_head != b.head {
        // An unverifiable head is refused exactly like a mismatched one
        // (law-fail-closed-at-the-source): "unverifiable" is not "clean".
        close_and_certify(w, c, b);
        if ci_head.is_empty() {
            w.out(format!("verdict {name}: PR {pr} green but head-sha missing — cannot verify sealed head; harness fault; PR closed, members requeued"));
            w.scripts.mail_operator(
                &format!("Merge queue: {name} CI head unverifiable (missing head-sha)"),
                &format!(
                    "## Note\nMerge queue batch for {name}: CI reported green but named no head-sha, so its result cannot be tied to the sealed batch head.\n\nSealed batch head: {}\n\nTreated the same as a head mismatch. Members requeued.\n",
                    b.head
                ),
            );
        } else {
            w.out(format!("verdict {name}: PR {pr} CI head mismatch (ci={ci_head} sealed={}) — harness fault; PR closed, members requeued", b.head));
            w.scripts.mail_operator(
                &format!("Merge queue: {name} CI head mismatch"),
                &format!(
                    "## Note\nMerge queue batch for {name}: CI result belongs to a different commit.\n\nCI-reported PR head: {ci_head}\nSealed batch head: {}\n\nSomething pushed to the batch branch after sealing. Members requeued.\n",
                    b.head
                ),
            );
        }
        return OK;
    }
    let mut second = format!("green on the same run, head {ci_head}");
    if let Some(u) = tagged(out, "run-url: ").last() {
        second.push_str(&format!(" — {u}"));
    }
    if let Err(e) = file_flips(w, c, b.rec, &b.kv, pr, &second) {
        w.err(format!(
            "verdict {name}: PR {pr} green after a flip rerun, not landed: {e}"
        ));
        return FAIL;
    }
    let remote = c.r.ref_remote(base).unwrap_or_default();
    let base_branch = ref_branch(base).to_string();
    let current = w.git.rev_parse(b.path, &c.r.read_ref(base));
    if current.as_deref() == Some(b.base_sha.as_str()) {
        return fast_forward(w, c, b, base, &remote, &base_branch);
    }
    base_moved(w, c, b, &remote, current)
}

#[allow(clippy::too_many_arguments)]
fn fast_forward(w: &World, c: &Ctx, b: &Batch, base: &str, remote: &str, base_branch: &str) -> i32 {
    let (name, pr) = (b.name, &b.pr);
    if !w
        .lib
        .push(b.path, remote, &format!("{}:{base_branch}", b.head))
    {
        w.err(format!("verdict {name}: PR {pr} fast-forward push failed"));
        return FAIL;
    }
    let _ = std::fs::remove_file(c.queue_file("capacity-backoff"));
    w.out(format!(
        "verdict {name}: PR {pr} landed by fast-forward ({})",
        b.head
    ));
    if let Some(id) = b.kv.get("batch_id") {
        super::round::retire_menders(w, c, id, "batch landed");
    }
    if !lc_land(w, b) {
        // The base has moved but the lifecycle did not take the land: keep the record so the
        // reconciler lands it once the PR reads merged.
        return FAIL;
    }
    for m in &b.members {
        land_member(w, c, b.path, m, &b.head);
    }
    drop_record(w, c, b);
    if !b.branch.is_empty() {
        super::delete_remote(w, name, b.path, remote, &b.branch);
        if super::deleting(w, name, &b.branch, || {
            w.git.branch_delete_sanctioned(b.path, &b.branch)
        }) {
            w.out(format!("verdict {name}: deleted batch branch {}", b.branch));
        } else {
            w.err(format!(
                "verdict {name}: local delete of {} failed",
                b.branch
            ));
        }
    }
    reap_stale_queue_refs(w, c, b.path, base);
    OK
}

/// Delete local `spira/queue/*` refs already on the base, except the open batch's own.
fn reap_stale_queue_refs(w: &World, c: &Ctx, path: &Path, base: &str) {
    let name = c.r.name.as_str();
    // A record that cannot be read may name any of them: none is reaped.
    let Ok(open) = forge_batch::read(w, c) else {
        return;
    };
    let open_br = open.and_then(|o| o.kv.get("branch").map(String::from));
    for (br, _) in w.git.branches(path, "refs/heads/spira/queue/") {
        if br.is_empty() || Some(&br) == open_br.as_ref() {
            continue;
        }
        if w.git.is_ancestor(path, &br, &c.r.read_ref(base))
            && super::deleting(w, name, &br, || w.git.branch_delete_sanctioned(path, &br))
        {
            w.out(format!("verdict {name}: reaped stale queue ref {br}"));
        }
    }
}

/// Walks the batch's lifecycle row from wherever it stands to GREEN, recording every transition it
/// passes through: a forge batch's row stays OPEN while its PR's CI runs, so landing is the first
/// time CI_RUNNING and Green are written, and a row a red already started is only missing Green.
/// Returns the row's version at GREEN.
pub(super) fn walk_to_green(
    w: &World,
    id: &str,
    pr: &str,
    actor: &str,
) -> Result<u64, (String, String)> {
    let Some((mut s, v)) = w.lc.batch_state(id) else {
        return Err((
            String::new(),
            format!("spira-lc has no readable row for batch {id}"),
        ));
    };
    let Ok(mut v) = v.trim().parse::<u64>() else {
        return Err((s, format!("batch {id}: unreadable version {v:?}")));
    };
    let run = format!("{{\"CiStarted\":{{\"run\":\"{pr}\"}}}}");
    for (from, kind, to) in [
        ("OPEN", run.as_str(), "CI_RUNNING"),
        ("CI_RUNNING", "\"Green\"", "GREEN"),
    ] {
        if s == from {
            if let Err((rc, e)) = w.lc.batch_event(id, &s, &v.to_string(), actor, kind, None) {
                return Err((
                    s,
                    format!("spira-lc refused {kind} for batch {id} (rc={rc}): {e}"),
                ));
            }
            s = to.to_string();
            v += 1;
        }
    }
    if s != "GREEN" {
        return Err((
            s.clone(),
            format!("batch {id} is {s} on spira-lc, not a state a merged PR can land from"),
        ));
    }
    Ok(v)
}

/// The lifecycle's GREEN → LANDED walk (D3); best-effort, never blocks.
fn lc_land(w: &World, b: &Batch) -> bool {
    let Some(id) = b.kv.get("batch_id") else {
        return true;
    };
    let v = match walk_to_green(w, id, &b.pr, "verdict.sh") {
        Ok(v) => v,
        Err((_, e)) => {
            w.err(format!("verdict: spira-lc event batch {id} refused: {e}"));
            return false;
        }
    };
    match w.lc.land_batch(id, &v.to_string(), "verdict.sh", &b.head) {
        Ok(()) => {
            w.out(format!("verdict: {id} landed on spira-lc (sha={})", b.head));
            true
        }
        Err((rc, e)) => {
            w.err(format!(
                "verdict: spira-lc land refused for {id} (rc={rc}): {e}"
            ));
            false
        }
    }
}

/// The base whose rebuild the deny-list variable last stopped: the operator is mailed once per base.
const DENY_ALERT: &str = "deny_variable_alerted";

fn rebuild_refused(w: &World, c: &Ctx, b: &Batch, base: &str, why: &str) -> i32 {
    let (name, pr) = (b.name, &b.pr);
    w.err(format!("verdict {name}: PR {pr} not rebuilt on {base}: {why} — nothing pushed; the next pass retries"));
    if b.kv.get(DENY_ALERT) != Some(base)
        && rewrite(w, c, b, &[DENY_ALERT], &[(DENY_ALERT, base)]).is_ok()
    {
        w.lib.notify(
            &c.s.mailbox,
            name,
            &format!("PR {pr} cannot be rebuilt: deny-list variable not written"),
            &format!("PR {pr} for {name} is green on a base that moved to {base}, and was not rebuilt: {why}\nNothing was pushed; the batch stays open and each verdict pass retries, so no other batch can be cut. Fix the cause (the App's write access to repository variables, the registry, or the list's size), or release the repository with `queue abandon {name} --reason \"<why>\"`. This mail is sent once per moved base."),
        );
    }
    FAIL
}

fn base_moved(w: &World, c: &Ctx, b: &Batch, remote: &str, current: Option<String>) -> i32 {
    let (name, pr) = (b.name, &b.pr);
    // A tip already in the new base means the batch merged some other way: no rebuild.
    let any_in_base = current.as_ref().is_some_and(|cur| {
        b.members
            .iter()
            .any(|m| w.git.is_ancestor(b.path, &m.tip, cur))
    });
    if let (false, false, Some(cur)) = (any_in_base, b.branch.is_empty(), current.as_ref()) {
        let wt = c.s.run.join("worktree").join(format!(
            ".batch-{}-mov{}",
            b.path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("repo"),
            w.env.pid()
        ));
        w.git.worktree_remove(b.path, &wt);
        let added = w.git.worktree_add_detached(b.path, &wt, cur);
        if let Err(why) = &added {
            w.err(format!(
                "verdict {name}: PR {pr} cannot be rebuilt on {cur}: {why}"
            ));
        }
        if added.is_ok() {
            let mut conflict = None;
            for m in &b.members {
                if !super::round::merge_member(w, c, &wt, &m.id, &m.tip) {
                    w.git.merge_abort(&wt);
                    conflict = Some(m.id.clone());
                    break;
                }
            }
            let new_head = if conflict.is_none() {
                w.git.rev_parse(&wt, "HEAD")
            } else {
                None
            };
            w.git.worktree_remove(b.path, &wt);
            if let Some(h) = new_head {
                if let Err(e) = super::batch::write_deny_list_variable(w, c, b.path, &h) {
                    return rebuild_refused(w, c, b, cur, &e);
                }
                if w.lib
                    .push(b.path, remote, &format!("+{h}:refs/heads/{}", b.branch))
                {
                    let members = b.members_str();
                    if let Err(e) = rewrite(
                        w,
                        c,
                        b,
                        &[
                            "head", DENY_ALERT, "members", "retries", "base", FLIP_RERUN,
                            FLIP_TESTS, FLIP_FIRST,
                        ],
                        &[
                            ("head", &h),
                            ("retries", "0"),
                            ("members", &members),
                            ("base", cur),
                        ],
                    ) {
                        w.err(format!("verdict {name}: PR {pr} rebuilt but the record could not be resealed: {e}"));
                        return FAIL;
                    }
                    w.out(format!("verdict {name}: PR {pr} rebuilt on moved base ({cur}) — re-pushed (head {h})"));
                    w.lib.notify(
                        &c.s.mailbox,
                        name,
                        &format!("PR {pr} rebuilt (base moved)"),
                        &format!(
                            "PR {pr} rebuilt onto moved base {cur} and force-pushed (head {h})."
                        ),
                    );
                    return OK;
                }
            } else if let Some(id) = conflict {
                w.out(format!(
                    "verdict {name}: PR {pr} base moved — conflict in {id}; closing and requeuing"
                ));
            }
        }
    }
    w.lib.cancel_runs(&c.s.forge, b.path, &b.branch);
    w.forge.pr_close(&c.s.forge, b.path, pr);
    w.out(format!(
        "verdict {name}: PR {pr} base moved ({}) — closed, members requeued",
        current.as_deref().unwrap_or("unknown")
    ));
    lc_requeue(w, c, b, "base moved");
    for m in &b.members {
        if let Some(cur) = current
            .as_ref()
            .filter(|cur| w.git.is_ancestor(b.path, &m.tip, cur))
        {
            super::land::lc_deliver(w, b.path, cur, m, None);
            land_member(w, c, b.path, m, cur);
            w.out(format!(
                "verdict {name}: {} already in moved base — LANDED",
                m.id
            ));
        }
    }
    drop_record(w, c, b);
    OK
}

/// Whether the batch's latest run is queued or in progress, as the forge itself says.
fn run_active(w: &World, c: &Ctx, b: &Batch) -> bool {
    let Some(run) = w.forge.run_id(&c.s.forge, b.path, &b.branch) else {
        return false;
    };
    let meta = w.forge.run_metadata(&c.s.forge, b.path, &run);
    meta.lines()
        .filter_map(|l| l.strip_prefix("run-status: "))
        .any(|s| {
            matches!(
                s.trim(),
                "queued" | "in_progress" | "waiting" | "pending" | "requested"
            )
        })
}

/// `(path, line)` for every `path:line[:col]` the failed step's log tail names.
fn located_lines(out: &str) -> Vec<(String, String)> {
    let mut hits = Vec::new();
    for l in tagged(out, "step-log: ") {
        for tok in l.split_whitespace() {
            let mut parts = tok.trim_start_matches("-->").split(':');
            let (Some(path), Some(line)) = (parts.next(), parts.next()) else {
                continue;
            };
            let path = path.trim_start_matches("./");
            if path.contains('.')
                && !path.contains("//")
                && !path.is_empty()
                && !line.is_empty()
                && line.chars().all(|ch| ch.is_ascii_digit())
            {
                hits.push((path.to_string(), l.trim().to_string()));
            }
        }
    }
    hits
}

/// Members whose own changed files a failed step's log names with a file:line, with those lines.
fn member_lint_reds(w: &World, b: &Batch, out: &str) -> Vec<(Member, Vec<String>)> {
    members_changing(w, b, &located_lines(out))
}

/// Members whose own changed files hold a failed pytest or plain `cargo test` test, with the
/// lines naming each test (and, for cargo, that test's own failure block).
fn member_test_reds(w: &World, b: &Batch, out: &str) -> Vec<(Member, Vec<String>)> {
    let mut hits = pytest_failures(out);
    for job in cargo_jobs(out) {
        for f in job.failures {
            let Some(file) =
                resolve_cargo_test_file(w.git, b.path, &b.head, &f.test, f.target.as_ref())
            else {
                continue;
            };
            for line in f.own_lines {
                hits.push((file.clone(), line));
            }
        }
    }
    let mut faulty = members_changing(w, b, &hits);
    for (_, lines) in &mut faulty {
        *lines = capped(lines.iter().map(String::as_str));
    }
    faulty
}

/// Each member whose own diff changed the path of any `(path, line)` hit, with those lines.
fn members_changing(w: &World, b: &Batch, hits: &[(String, String)]) -> Vec<(Member, Vec<String>)> {
    if hits.is_empty() {
        return Vec::new();
    }
    let mut faulty = Vec::new();
    for m in &b.members {
        let from = w
            .git
            .merge_base(b.path, &b.base_sha, &m.tip)
            .unwrap_or_else(|| b.base_sha.clone());
        let Ok(changed) = w.git.numstat(b.path, &from, &m.tip) else {
            continue;
        };
        let mut lines: Vec<String> = Vec::new();
        for (path, line) in hits {
            if changed.iter().any(|(f, _, _)| f == path) && !lines.contains(line) {
                lines.push(line.clone());
            }
        }
        if !lines.is_empty() {
            faulty.push((m.clone(), lines));
        }
    }
    faulty
}

/// What a mender of a GitHub batch is given: there is no round to read results from or to rerun in.
pub(super) struct ForgeRed {
    pub output: String,
    pub tests: Vec<String>,
    /// The members the red names were sent back already, so this mender's answer starts no run.
    pub sent_back: bool,
}

/// Keeps the spec and the mender's item, which carry the output, to one argument's size.
const REPORT_MAX: usize = 40_000;

/// The end of `text` within `max` bytes, saying so when the start was cut.
fn last_part(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut from = text.len() - max;
    while !text.is_char_boundary(from) {
        from += 1;
    }
    format!("... (the start is in the run log)\n{}", &text[from..])
}

#[derive(Default)]
struct Step<'a> {
    head: String,
    tail: Vec<&'a str>,
    excerpt: Vec<&'a str>,
}

/// Each failed step of a check-status answer with its output, or why its log was not read, then
/// `evidence` and the tests the run named. Every step keeps its name.
fn forge_red(out: &str, evidence: &str) -> ForgeRed {
    let mut tests: Vec<String> = Vec::new();
    let mut steps: Vec<Step> = Vec::new();
    for l in out.lines() {
        if let Some(name) = l.strip_prefix("failed-step: ") {
            steps.push(Step {
                head: format!("Failed step: {name}\n"),
                ..Step::default()
            });
            continue;
        }
        if let Some(why) = l.strip_prefix(STEP_LOG_UNREAD) {
            if let Some(s) = steps.last_mut() {
                s.head
                    .push_str(&format!("The log of this step could not be read: {why}\n"));
            }
            continue;
        }
        let (line, excerpt) = match (
            l.strip_prefix("step-log: "),
            l.strip_prefix("fail-evidence: "),
        ) {
            (Some(line), _) => (line, false),
            (_, Some(line)) => (line, true),
            _ => continue,
        };
        if let Some(s) = steps.last_mut() {
            if excerpt { &mut s.excerpt } else { &mut s.tail }.push(line);
        }
        let t = line.trim();
        let named = pytest_id(t)
            .map(str::to_string)
            .or_else(|| nextest_red_in(line).map(|(binary, test)| format!("{binary} {test}")));
        if let Some(test) = named.filter(|n| !tests.contains(n)) {
            tests.push(test);
        }
    }
    for job in cargo_jobs(out) {
        for f in job.failures {
            let name = f.display_name();
            if !tests.contains(&name) {
                tests.push(name);
            }
        }
    }
    let mut text = String::new();
    if steps.is_empty() {
        text.push_str("The forge named no failed step.\n");
    }
    let share = REPORT_MAX / steps.len().max(1);
    let cut = |l: &&str| l.chars().take(FLIP_LINE_MAX).collect::<String>() + "\n";
    for s in &steps {
        // The excerpt picks lines by pattern, so the step's last words may be in the tail alone.
        let unsaid: String = s
            .tail
            .iter()
            .filter(|l| !s.excerpt.contains(l))
            .map(cut)
            .collect();
        let mut body: String = s.excerpt.iter().map(cut).collect();
        if !unsaid.is_empty() {
            if !body.is_empty() {
                body.push_str("Also in the log's last lines:\n");
            }
            body.push_str(&unsaid);
        }
        text.push_str(&s.head);
        text.push_str(&last_part(&body, share));
    }
    if !evidence.is_empty() {
        text.push_str(&format!("\n{}\n", last_part(evidence, SECTION_MAX)));
    }
    if tests.is_empty() {
        text.push_str("\nNo failing test was named by the run.");
    } else {
        let listed = capped(tests.iter().map(String::as_str));
        text.push_str(&format!(
            "\nFailing tests of the run:\n{}",
            listed.join("\n")
        ));
    }
    ForgeRed {
        output: text,
        tests,
        sent_back: false,
    }
}

/// A red forge-batch step is judged like a red VM-round suite: the Failed event opens the
/// mending row and a mender bead names the member and the step. The member's red tip stays
/// barred, so the next batch carries only a mended tip.
fn call_forge_mender(
    w: &World,
    c: &Ctx,
    b: &Batch,
    faulty: &[(Member, Vec<String>)],
    step: &str,
    out: &str,
) {
    let batch_id = b.kv.get("batch_id").unwrap_or("");
    if batch_id.is_empty() {
        return;
    }
    let suite = step
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .to_ascii_lowercase();
    let suite = if suite.is_empty() {
        "forge-step".to_string()
    } else {
        suite_name(&suite)
    };
    if super::round::forge_failed(w, batch_id, &b.head, &suite).is_err() {
        return;
    }
    let evidence: String = faulty
        .iter()
        .map(|(m, lines)| format!("Member {} (tip {}):\n{}", m.id, m.tip, lines.join("\n")))
        .collect::<Vec<_>>()
        .join("\n\n");
    let members = faulty
        .iter()
        .map(|(m, _)| m.id.as_str())
        .collect::<Vec<_>>()
        .join(",");
    super::round::call_mender(
        w,
        c,
        &b.kv,
        batch_id,
        &suite,
        &format!(
            "Forge batch PR {} step {suite} is red in member code: {members}",
            b.pr
        ),
        Some(&ForgeRed {
            sent_back: true,
            ..forge_red(out, &evidence)
        }),
    );
}

/// Eject the members the red names (with the lines), record their tips so no re-cut re-admits
/// them, and abandon the batch so the survivors are requeued: CERTIFIED if certified at an
/// unchanged tip, otherwise SUBMITTED.
fn eject_red_members(
    w: &World,
    c: &Ctx,
    b: &Batch,
    faulty: &[(Member, Vec<String>)],
    out: &str,
    bo: &str,
) -> i32 {
    let (name, pr) = (b.name, &b.pr);
    let step = first_failed_step(out);
    let batch_id = b.kv.get("batch_id").unwrap_or("").to_string();
    let mut failed = false;
    for (m, lines) in faulty {
        let why = format!("batch PR {pr} red at {}: {}", m.tip, lines.join(" | "));
        if let Err(e) = super::round::record_batch_red(c, &m.id, &m.tip) {
            w.err(format!(
                "verdict {name}: cannot record {}'s red tip: {e}",
                m.id
            ));
            failed = true;
        }
        w.lib.cause_event(&m.id, "eject-red");
        w.lib.release_claim(&m.id);
        if !batch_id.is_empty() {
            if let Err((rc, e)) = super::lc_eject_member(
                w,
                &batch_id,
                &m.id,
                "verdict.sh",
                &crate::ident::bounded_text(&why),
            ) {
                w.err(format!(
                    "verdict {name}: spira-lc eject-member refused for {} (rc={rc}): {e}",
                    m.id
                ));
                failed = true;
            }
        }
        let _ = super::batch::try_return(w, &m.id, true);
    }
    // After the ejects: its Failed event leaves a forge row running, where Eject is refused.
    call_forge_mender(w, c, b, faulty, &step, out);
    lc_requeue(
        w,
        c,
        b,
        &format!(
            "member red: {}",
            faulty
                .iter()
                .map(|(m, _)| m.id.as_str())
                .collect::<Vec<_>>()
                .join(",")
        ),
    );
    // The abandon requeues a member still IN_DELIVERY, so a refused return is made again here.
    for (m, lines) in faulty {
        if super::batch::lc_return(w, &m.id, true).is_err() {
            w.err(format!(
                "verdict {name}: {} is not in REWORK, so it is not ejected",
                m.id
            ));
            failed = true;
            continue;
        }
        w.lib.comment(&m.id, &format!("Ejected from batch PR {pr}: its own files failed CI.\n\n{}\n\nFix the failing issue and re-certify before rejoining the queue.", lines.join("\n")));
        w.out(format!(
            "verdict {name}: PR {pr} red — {bo}{} ejected: {}",
            m.id,
            lines.join(" | ")
        ));
    }
    w.lib.cancel_runs(&c.s.forge, b.path, &b.branch);
    w.forge.pr_close(&c.s.forge, b.path, pr);
    drop_record(w, c, b);
    if failed {
        FAIL
    } else {
        OK
    }
}

fn first_failed_step(out: &str) -> String {
    tagged(out, "failed-step: ")
        .first()
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// A red with no suite annotations is a setup red: re-run it once in full, then abandon the
/// batch with the evidence if it is still red. The re-run may be refused (no input changed),
/// so the grace is a clock, not a verdict; the next batch is what changes the input.
fn setup_red(w: &World, c: &Ctx, b: &Batch, out: &str, bo: &str) -> i32 {
    let (name, pr) = (b.name, &b.pr);
    let now = w.clock.now();
    let step = first_failed_step(out);
    let rerun_at: Option<u64> = b.kv.get("setup_rerun").and_then(|t| t.trim().parse().ok());
    let mut refused: Option<String> = None;
    if let Some(t) = rerun_at {
        if b.kv.get("setup_incident").is_none()
            && now.saturating_sub(t) < c.s.verdict.ci_idle_sec
            && run_active(w, c, b)
        {
            w.out(format!(
                "verdict {name}: PR {pr} red — {bo}setup red, re-run in flight"
            ));
            return OK;
        }
    } else if let Some(run) = w.forge.run_id(&c.s.forge, b.path, &b.branch) {
        match w.forge.workflow_rerun(&c.s.forge, b.path, &run, false) {
            Rerun::Started => {
                w.out(format!("verdict {name}: PR {pr} red — {bo}no suite annotations (step: {}); re-running run {run} once", if step.is_empty() { "unknown" } else { &step }));
                return match rewrite(
                    w,
                    c,
                    b,
                    &["setup_rerun", "setup_step"],
                    &[("setup_rerun", &now.to_string()), ("setup_step", &step)],
                ) {
                    Ok(()) => OK,
                    Err(e) => {
                        w.err(format!(
                            "verdict {name}: PR {pr} re-run started but not recorded: {e}"
                        ));
                        FAIL
                    }
                };
            }
            Rerun::Decided(why) => refused = Some(why),
            Rerun::Failed => {
                rerun_could_not_start(
                    w,
                    c,
                    "setup-rerun-refused",
                    &b.head,
                    &format!("PR {pr}"),
                    &NoRerun::Other(format!(
                        "the forge refused to re-run run {run} (its reason is in the forge line logged above)"
                    )),
                );
                return OK;
            }
        }
    }
    let first = b.kv.get("setup_step").unwrap_or("").to_string();
    let log = tagged(out, "step-log: ").join("\n");
    let shown = if step.is_empty() {
        "unknown"
    } else {
        step.as_str()
    };
    let same = if let Some(why) = &refused {
        format!("re-run refused: {why}")
    } else if rerun_at.is_none() {
        "no run id to re-run".to_string()
    } else if first == step {
        "same failing step on the re-run".to_string()
    } else {
        "a different failing step on the re-run".to_string()
    };
    let spent_same = rerun_at.is_some() && first == step;
    // `unread_wait` let this through only past its bound, so the clock is recorded.
    let unread: String = log_unread_since(&b.kv).map_or_else(String::new, |since| {
        tagged(out, STEP_LOG_UNREAD)
            .iter()
            .map(|l| {
                format!(
                    "Failed-step log unread since {}: {l}\n",
                    tsd::iso_utc(since)
                )
            })
            .collect()
    });
    if (refused.is_some() || spent_same) && b.members.len() == 1 && !infra_red(out) {
        let mut lines: Vec<String> = log.lines().rev().take(5).map(str::to_string).collect();
        lines.reverse();
        lines.insert(0, format!("failed step: {shown}"));
        lines.extend(unread.lines().map(str::to_string));
        return eject_red_members(w, c, b, &[(b.members[0].clone(), lines)], out, bo);
    }
    let failing = if tagged(out, "fail-evidence: ").is_empty() {
        String::new()
    } else {
        format!("Failing lines:\n{}\n", failure_evidence(out).trim())
    };
    let evidence =
        format!("no suite annotations ({same}); failed step: {shown}; {unread}log tail:\n{log}");
    let mut comment = crate::ident::bounded_text(&format!("Batch abandoned: {evidence}"));
    if !failing.is_empty() {
        // The argv-text cap would cut the lines the section exists to carry.
        comment.push_str("\n\n");
        comment.extend(failing.chars().take(SECTION_MAX));
        if failing.chars().count() > SECTION_MAX {
            comment.push_str("\n... (cut; the queue mail holds the whole section)");
        }
    }
    w.forge.pr_comment(&c.s.forge, b.path, &b.pr, &comment);
    w.scripts.mail_operator(
        &format!("Merge queue: {name} PR {pr} red in setup, abandoned"),
        &format!(
            "## Batch abandoned\nBatch PR {pr} for {name} (head {}) is red with no suite annotations ({same}); members are requeued and the next batch is cut.\n\nFailed step: {shown}\nFirst failed step: {}\n{unread}\n{failing}\nLog tail:\n{log}\n",
            b.head,
            if first.is_empty() { "unknown" } else { &first }
        ),
    );
    w.lib.cancel_runs(&c.s.forge, b.path, &b.branch);
    w.forge.pr_close(&c.s.forge, b.path, &b.pr);
    lc_requeue(
        w,
        c,
        b,
        &format!(
            "setup red, {same}: {shown}: {}",
            log.lines().last().unwrap_or("")
        ),
    );
    if b.members.len() > 1 && !infra_red(out) {
        let set: Vec<(String, String)> = b
            .members
            .iter()
            .map(|m| (m.id.clone(), m.tip.clone()))
            .collect();
        if let Err(e) = spira_config::red_set_record::write(&c.s.run, name, pr, &set) {
            w.err(format!("verdict {name}: PR {pr} red set not recorded: {e}"));
        }
    }
    drop_record(w, c, b);
    w.out(format!("verdict {name}: PR {pr} red — {bo}no suite annotations, {same}; batch abandoned, members requeued"));
    OK
}

/// The failing log lines themselves, per failed step, as the forge reported them.
fn failure_evidence(out: &str) -> String {
    const MAX_LINES: usize = 60;
    let mut text = String::new();
    let mut shown = 0;
    let mut dropped = 0;
    for l in out.lines() {
        if let Some(step) = l.strip_prefix("failed-step: ") {
            text.push_str(&format!("\nFailed step: {step}\n"));
        } else if let Some(e) = l.strip_prefix("fail-evidence: ") {
            if shown < MAX_LINES {
                text.push_str(e);
                text.push('\n');
                shown += 1;
            } else {
                dropped += 1;
            }
        }
    }
    if dropped > 0 {
        text.push_str(&format!("... ({dropped} more lines in the run log)\n"));
    }
    text
}

/// A builder has no forge read path, so a member sent back by a red batch carries the failing
/// lines in its own bead. Once per run: the verdict pass re-reads a settled red.
fn note_red_evidence(w: &World, c: &Ctx, b: &Batch, out: &str) {
    let mut evidence = failure_evidence(out);
    let run = tagged(out, "run-id: ")
        .last()
        .map(|r| r.trim().to_string())
        .unwrap_or_default();
    let twice = b.kv.get(FLIP_RERUN);
    let again = twice.map_or("", |_| "+twice");
    let key = format!("{run}/{}{again}", b.head);
    if b.kv.get("evidence_noted") == Some(key.as_str()) {
        return;
    }
    if tagged(out, "fail-evidence: ").is_empty() {
        if run.is_empty() && twice.is_none() {
            return;
        }
        let tail: Vec<&str> = tagged(out, "step-log: ");
        evidence = if tail.is_empty() {
            "No failing lines could be extracted and the forge returned no failed-step log; read the run at the link above.\n".into()
        } else {
            format!(
                "No failing lines could be extracted; log tail:\n{}\n",
                tail.join("\n")
            )
        };
    }
    let url = tagged(out, "run-url: ")
        .last()
        .map(|u| u.trim().to_string())
        .unwrap_or_default();
    let went = twice.map_or_else(
        || format!("went red at run {run}"),
        |first| format!("went red twice on the same run {first}"),
    );
    let note = format!("Batch PR {} for {} {went} {url}. The failing lines, so you need no forge access:\n{evidence}", b.pr, b.name);
    for m in &b.members {
        w.lib.comment(&m.id, &note);
    }
    if let Err(e) = rewrite(w, c, b, &["evidence_noted"], &[("evidence_noted", &key)]) {
        w.err(format!(
            "verdict {}: cannot record the evidence note: {e}",
            b.name
        ));
    }
}

const FLIP_RERUN: &str = "flip_rerun";
const FLIP_TESTS: &str = "flip_tests";
const FLIP_FIRST: &str = "flip_first";
const FLIP_LINE_MAX: usize = 300;
/// Keeps one argument's failing lines well under the kernel's limit on it.
const SECTION_MAX: usize = 8000;

/// The one discriminating rerun of a red that names only tests
/// (law-a-flipping-test-is-disabled-by-a-registry-row). `None`: no rerun, judge the red.
fn flip_rerun(w: &World, c: &Ctx, b: &Batch, out: &str, bo: &str) -> Option<i32> {
    let (name, pr) = (b.name, &b.pr);
    if b.kv.get(FLIP_RERUN).is_some() {
        // Red on both runs is a real defect, not a flip: no test is owed a flip bead.
        if b.kv.get(FLIP_TESTS).is_some() {
            if let Err(e) = rewrite(w, c, b, &[FLIP_TESTS], &[]) {
                w.err(format!(
                    "verdict {name}: PR {pr} cannot strike the tests that were red twice: {e}"
                ));
                return Some(FAIL);
            }
        }
        return None;
    }
    let failures = flip_candidate(out)?;
    let run = w.forge.run_id(&c.s.forge, b.path, &b.branch)?;
    let tests: Vec<&str> = failures.iter().map(|(t, _)| t.as_str()).collect();
    let tests = tests.join(",");
    let mut first: Vec<String> = failures
        .iter()
        .map(|(_, l)| l.chars().take(FLIP_LINE_MAX).collect())
        .collect();
    if let Some(u) = tagged(out, "run-url: ").last() {
        first.push(u.trim().to_string());
    }
    let first = records::one_line(&first.join(" | "));
    let keys = [FLIP_RERUN, FLIP_TESTS, FLIP_FIRST];
    // Recorded before the forge is asked: a rerun with no record could land its flip unfiled.
    let add = [
        (FLIP_RERUN, run.as_str()),
        (FLIP_TESTS, tests.as_str()),
        (FLIP_FIRST, first.as_str()),
    ];
    if let Err(e) = rewrite(w, c, b, &keys, &add) {
        w.err(format!(
            "verdict {name}: PR {pr} cannot record the flip rerun, not asked: {e}"
        ));
        return Some(FAIL);
    }
    if w.forge.workflow_rerun(&c.s.forge, b.path, &run, true) == Rerun::Started {
        w.out(format!(
            "verdict {name}: PR {pr} red — {bo}only named tests ({tests}); re-running run {run} once"
        ));
        return Some(OK);
    }
    if let Err(e) = rewrite(w, c, b, &keys, &[]) {
        w.err(format!(
            "verdict {name}: PR {pr} the flip rerun did not start but is still recorded: {e}"
        ));
        return Some(FAIL);
    }
    None
}

/// One fix bead per test still in `flip_tests` (its open one, else a new one), each struck from
/// the record once it has one. Err: a flip is never landed without its record.
pub(super) fn file_flips(
    w: &World,
    c: &Ctx,
    rec: &Open,
    kv: &Kv,
    pr: &str,
    second: &str,
) -> Result<(), String> {
    let name = c.r.name.as_str();
    let tests: Vec<&str> = kv
        .get(FLIP_TESTS)
        .unwrap_or("")
        .split(',')
        .filter(|t| !t.is_empty())
        .collect();
    let run = kv.get(FLIP_RERUN).unwrap_or("");
    let first = kv.get(FLIP_FIRST).unwrap_or("");
    for (i, test) in tests.iter().enumerate() {
        let title = format!("{name}: {test} flipped on batch PR {pr} and was rerun — fix it or replace it with a deterministic test");
        let body = format!(
            "{test} was red on batch PR {pr} and run {run} was rerun once on the same tree (law-a-flipping-test-is-disabled-by-a-registry-row). No registry row was written, so it can flip again on a later batch.\n\nFirst run: {first}\nRerun:     {second}\n\n## Build\n\nFind the nondeterminism in {test} in {name}, then fix the test or replace it with a deterministic one.\n"
        );
        let key = gate::flip::pr_test_key(name == c.s.home_repo, test);
        let records = w.lib.fix_records();
        let id = gate::flip::fix_item(&*records, name, &key, &mut || {
            w.lib.file_flip_fix(&c.s.run, name, &title, &body, &key)
        })
        .map_err(|e| format!("the fix bead of flipped test {test} could not be filed: {e}"))?;
        let rest = tests[i + 1..].join(",");
        let add: Vec<(&str, &str)> = (!rest.is_empty())
            .then_some((FLIP_TESTS, rest.as_str()))
            .into_iter()
            .collect();
        rec.rewrite(w, c, &[FLIP_TESTS], &add)
            .map_err(|e| format!("fix bead {id} of {test} filed but not recorded: {e}"))?;
        w.out(format!(
            "verdict {name}: PR {pr} flipped — {test}, fix bead {id}"
        ));
    }
    Ok(())
}

/// `Some`: the red's failed-step log is unread and still inside its bound, so it is not judged.
fn unread_wait(w: &World, c: &Ctx, b: &Batch, out: &str, bo: &str) -> Option<i32> {
    let (name, pr) = (b.name, &b.pr);
    let line = *tagged(out, STEP_LOG_UNREAD).first()?;
    let now = w.clock.now();
    match log_unread_since(&b.kv) {
        Some(since) if !within_unread_bound(c, since, now) => return None,
        Some(_) => {}
        None => {
            if let Err(e) = rewrite(w, c, b, &[LOG_UNREAD], &[(LOG_UNREAD, &now.to_string())]) {
                w.err(format!(
                    "verdict {name}: PR {pr} cannot record the unread log: {e}"
                ));
                return Some(FAIL);
            }
        }
    }
    w.out(format!(
        "verdict {name}: PR {pr} red — {bo}failed-step log unread ({line}); reading again next pass"
    ));
    Some(OK)
}

/// Every mender bead the record names (comma-separated) has a terminal lifecycle row. An
/// unreadable row is not: the batch stays held.
pub fn mender_ended(lc: &dyn crate::ports::Lc, ids: &str) -> bool {
    ids.split(',').filter(|i| !i.is_empty()).all(|id| {
        lc.bead_row(id)
            .and_then(|r| lifecycle::bead::BeadState::from_str(&r.state))
            .is_some_and(|s| s.is_terminal())
    })
}

/// A member's branch head when it is not the tip the batch recorded.
fn moved_head(w: &World, path: &Path, m: &Member) -> Option<String> {
    let head = w
        .git
        .rev_parse(path, &format!("refs/heads/spira/{}", m.id))?;
    let same = !m.tip.is_empty() && (head.starts_with(&m.tip) || m.tip.starts_with(&head));
    (!same).then_some(head)
}

/// What the verdict leg of an ended mender reads of `members`, and the program that runs it: a
/// leg that failed is driven again only once one of these has moved.
pub fn mended_inputs(
    lc: &dyn crate::ports::Lc,
    members: &[String],
    head_of: impl Fn(&str) -> Option<String>,
    program: &str,
) -> String {
    let mut s = program.to_string();
    for id in members {
        let head = head_of(id).unwrap_or_default();
        let (state, version) = lc.bead_state(id).unwrap_or_default();
        s.push_str(&format!(";{id}={head}@{state}:{version}"));
    }
    s
}

/// The members the batch's mender rows of its newest pass returned, with each diagnosis. Err:
/// the rows cannot be read, or one has not settled.
fn returned_by_menders<'a>(w: &World, b: &'a Batch) -> Result<Vec<(&'a Member, String)>, String> {
    // `b.name` is the repository; mender rows are kept under the batch.
    let Some(batch) = b.kv.get("batch_id") else {
        return Ok(Vec::new());
    };
    let rows = w.lc.mendings(batch)?;
    let pass = rows.iter().map(|r| r.pass).max().unwrap_or(0);
    let rows: Vec<_> = rows.into_iter().filter(|r| r.pass == pass).collect();
    if rows.iter().any(|r| !r.state.is_terminal()) {
        return Err("a mender row of the pass is still live".into());
    }
    Ok(b.members
        .iter()
        .filter_map(|m| {
            let why: Vec<&str> = rows
                .iter()
                .filter(|r| {
                    r.state == lifecycle::mending::MendingState::Returned
                        && r.returned.contains(&m.id)
                })
                .map(|r| r.diagnosis.as_deref().unwrap_or(""))
                .collect();
            (!why.is_empty()).then(|| (m, why.join("\n---\n")))
        })
        .collect())
}

/// The red batch's menders have ended: close the PR and free the lane. The members the menders
/// returned go to REWORK with the diagnosis and the red's lines, moved or not. Another whose branch
/// a mender moved is requeued at the head, and any other at its tip with its bar lifted: no builder
/// claims a SUBMITTED item, so a barred one would never get a new tip.
///
/// The batch ends last: the machine lists no ended batch, so one ended over a refused member is
/// never driven again.
fn mended_red(w: &World, c: &Ctx, b: &Batch, mender: &str, out: &str, bo: &str) -> i32 {
    let (name, pr) = (b.name, &b.pr);
    let lines = capped_failures(out);
    let actor = super::actor(w);
    let mut failed = false;
    let status = |id: &str| match w.lc.bead_state(id) {
        Some((s, _)) => rebase_stale::seam::BeadStatus::Known(s),
        None => rebase_stale::seam::BeadStatus::Unreachable,
    };
    w.git.prune_superseded(b.path, &status);
    let heads: Vec<Option<String>> = b.members.iter().map(|m| moved_head(w, b.path, m)).collect();
    let returned = match returned_by_menders(w, b) {
        Ok(r) => r,
        Err(e) => {
            w.err(format!(
                "verdict {name}: PR {pr} red — {bo}mender {mender} ended but its verdict cannot be read: {e}"
            ));
            return FAIL;
        }
    };
    // Read before the batch closes, which retires its menders.
    let batch_id = b.kv.get("batch_id").unwrap_or("");
    let commits: Vec<String> = returned
        .iter()
        .map(|(m, _)| {
            super::round::mender_commits(w, c, b.path, batch_id, &m.id, &m.tip).unwrap_or_default()
        })
        .collect();
    let mut requeued = Vec::new();
    for (m, head) in b.members.iter().zip(heads) {
        if returned.iter().any(|(r, _)| r.id == m.id) {
            failed |= super::batch::lc_return(w, &m.id, true).is_err();
        } else if let Some(head) = head {
            // Submit is illegal from delivery.
            if super::round::requeue_stranded(w, name, &m.id, &head).is_none() {
                failed = true;
                continue;
            }
            if let Err((rc, e)) = w.lc.submit_only(&m.id, &head, &actor) {
                w.err(format!(
                    "verdict {name}: spira-lc refused {} at {head} (rc={rc}): {e}",
                    m.id
                ));
                failed = true;
                continue;
            }
            let moved = super::saying(
                w,
                name,
                b.path,
                &format!("refs/heads/spira/{}", m.id),
                || {
                    w.git
                        .move_branch(b.path, &c.s.run, &m.id, &head, &head, &m.tip, &status)
                },
            );
            if let Err(e) = moved {
                w.err(format!(
                    "verdict {name}: {}'s worktree is not at {head}: {e}",
                    m.id
                ));
            }
            w.out(format!(
                "verdict {name}: {} requeued SUBMITTED at {head}; mender {mender} moved its branch",
                m.id
            ));
        } else if let Err(e) = super::round::forget_batch_red(c, &m.id, &m.tip) {
            w.err(format!(
                "verdict {name}: cannot lift {}'s red-tip bar: {e}",
                m.id
            ));
            failed = true;
        } else {
            requeued.push(m);
        }
    }
    if failed {
        return FAIL;
    }
    // Abandon first: a closed PR over an open batch is reconciled, never judged again.
    if !lc_requeue(w, c, b, &format!("mender {mender} ended")) {
        return FAIL;
    }
    for ((m, diagnosis), commits) in returned.iter().zip(commits) {
        w.lib.comment(
            &m.id,
            &format!(
                "Returned from batch PR {pr}: mender {mender} returned it at {}.\n\n{diagnosis}\n\n{commits}\n\n{}",
                m.tip,
                lines.join("\n")
            ),
        );
        w.out(format!(
            "verdict {name}: {} REWORK; mender {mender} returned it at {}",
            m.id, m.tip
        ));
    }
    for m in requeued {
        w.out(format!(
            "verdict {name}: {} requeued at {}, bar lifted; mender {mender} left its branch unmoved",
            m.id, m.tip
        ));
    }
    w.lib.cancel_runs(&c.s.forge, b.path, &b.branch);
    w.forge.pr_close(&c.s.forge, b.path, pr);
    w.out(format!(
        "verdict {name}: PR {pr} red — {bo}mender {mender} ended; batch closed"
    ));
    drop_record(w, c, b);
    OK
}

/// A red naming a test in a member's own file ejects that member. Any other test red goes to
/// the mender, one bead per red suite: the PR and its members stay exactly as they are until
/// the menders have ended.
fn red(w: &World, c: &Ctx, b: &Batch, out: &str) -> i32 {
    let (name, pr) = (b.name, &b.pr);
    // verdict.sh's lines named the batcher's own batches "batcher-owned"; kept byte-identical
    // for them, and simply absent for a hand-cut batch (D1).
    let bo = if b.kv.get("owner") == Some("batcher") {
        "batcher-owned, "
    } else {
        ""
    };
    if let Some(j) = b.kv.get(MENDER).filter(|j| !j.is_empty()) {
        if mender_ended(w.lc, j) {
            return mended_red(w, c, b, j, out, bo);
        }
        w.out(format!(
            "verdict {name}: PR {pr} red — {bo}mender already called ({j})"
        ));
        return OK;
    }
    if let Some(rc) = unread_wait(w, c, b, out, bo) {
        return rc;
    }
    note_red_evidence(w, c, b, out);
    let mut suites = red_suites_csv(out);
    if suites.is_empty() {
        suites = test_red_csv(out);
    }
    if suites.is_empty() {
        if infra_red(out) {
            return setup_red(w, c, b, out, bo);
        }
        let faulty = member_lint_reds(w, b, out);
        if !faulty.is_empty() {
            return eject_red_members(w, c, b, &faulty, out, bo);
        }
        return setup_red(w, c, b, out, bo);
    }
    if let Some(rc) = flip_rerun(w, c, b, out, bo) {
        return rc;
    }
    let faulty = member_test_reds(w, b, out);
    if !faulty.is_empty() {
        return eject_red_members(w, c, b, &faulty, out, bo);
    }
    let menders = super::round::raise_forge_reds(w, c, &b.kv, &suites, &forge_red(out, ""));
    for m in &b.members {
        if let Err(e) = super::round::record_batch_red(c, &m.id, &m.tip) {
            w.err(format!(
                "verdict {name}: cannot bar {}'s red tip: {e}",
                m.id
            ));
        }
    }
    if menders.is_empty() {
        w.err(format!(
            "verdict {name}: PR {pr} red ({suites}) — {bo}no mender bead could be named for it"
        ));
        return FAIL;
    }
    let id = menders.join(",");
    if let Err(e) = rewrite(w, c, b, &[MENDER], &[(MENDER, &id)]) {
        w.err(format!(
            "verdict {name}: PR {pr} mender {id} filed but not recorded: {e}"
        ));
        return FAIL;
    }
    w.out(format!(
        "verdict {name}: PR {pr} red ({suites}) — {bo}called mender ({id})"
    ));
    OK
}

const MENDER: &str = "mender";

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tapgi7x)]
    #[test]
    fn a_log_quoted_in_a_jobs_step_log_names_no_red_suite_and_no_failed_test() {
        let out = "failed-step: unit\nstep-log:         FAIL [   0.010s] (1/1) bin/x t::outer\nstep-log:          TIMEOUT [   2.000s] (1/1) tiny t::hangs\nstep-log:          Summary [   2.000s] 9 tests run: 0 passed, 9 failed\nfail-evidence:          TIMEOUT [   2.000s] (1/1) tiny t::hangs\n";
        assert_eq!(test_red_csv(out), "bin/x");
        assert_eq!(
            named_failures(out)
                .unwrap()
                .into_iter()
                .map(|(t, _)| t)
                .collect::<Vec<_>>(),
            ["bin/x t::outer"]
        );
    }
}
