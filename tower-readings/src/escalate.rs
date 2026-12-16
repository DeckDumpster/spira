//! The threshold escalations over one sweep's data, each as the findings it raises. Each guards
//! on its number being numeric: a `?` means the probe failed, and filing on a failed probe sounds
//! the alarm without evidence.

use crate::data::SweepData;
use crate::finding::Finding;
use crate::time::fmt_iso;

/// Where a finding is filed.
pub struct Who<'a> {
    pub db: &'a str,
    pub repo: &'a str,
}

fn num(env_val: &str) -> Option<i64> {
    if env_val == "?" {
        None
    } else {
        env_val.parse().ok()
    }
}

pub const FAILED_UNIT_PREFIX: &str = "incident:failed-unit-";
pub const BATCHED_TOO_LONG: &str = "incident:queue-batched-too-long";
pub const GATE_SILENT: &str = "incident:gate-silent";
pub const HOTFIX_PREFIX: &str = "incident:hotfix-";

fn below(d: &SweepData, key: &str, bar: i64) -> bool {
    num(d.env.g(key)).is_some_and(|v| v < bar)
}

pub fn batched_too_long_ended(d: &SweepData, reference: &str) -> bool {
    reference == BATCHED_TOO_LONG && below(d, "SP_BATCHED_TOO_LONG", 1)
}

pub fn gate_silent_ended(d: &SweepData, reference: &str) -> bool {
    reference == GATE_SILENT && d.gate_read && d.gate_silence.is_none()
}

pub fn hotfix_ended(d: &SweepData, reference: &str) -> bool {
    let Some(sha) = reference.strip_prefix(HOTFIX_PREFIX) else {
        return false;
    };
    d.release_status
        .as_deref()
        .is_some_and(|out| hotfix_sha(out).as_deref() != Some(sha))
}

pub fn failed_unit_ended(d: &SweepData, reference: &str) -> bool {
    let Some(unit) = reference.strip_prefix(FAILED_UNIT_PREFIX) else {
        return false;
    };
    d.failed_units
        .as_ref()
        .is_some_and(|units| !units.iter().any(|u| u == unit))
}

/// The failed-unit alarm for `unit`, failing since `first_seen` (epoch seconds) at `now`.
pub fn failed_unit_finding(
    who: &Who,
    unit: &str,
    invocation: &str,
    first_seen: i64,
    now: i64,
) -> Finding {
    let first_disp = fmt_iso(first_seen);
    let age_mins = (now - first_seen) / 60;
    let body = format!("{unit} has one failed run (invocation {invocation}) standing for {age_mins}m (it failed at {first_disp}); it has not been re-run since\n\nCheck: systemctl --user status {unit}\n");
    Finding::new(
        who.db,
        who.repo,
        &format!("FAILED UNIT: {unit} failing for {age_mins}m"),
        &body,
    )
    .priority(1)
    .reference(format!("{FAILED_UNIT_PREFIX}{unit}"))
    .cause("failed-unit")
}

/// The commit a release status says is running unlanded past its threshold: exactly 40
/// lowercase hex digits and a colon after `RUNNING UNLANDED `, beside an `ALERT ` line.
pub fn hotfix_sha(status: &str) -> Option<String> {
    status.lines().find(|l| l.starts_with("ALERT "))?;
    let rest = status
        .lines()
        .find(|l| l.starts_with("RUNNING UNLANDED "))?
        .trim_start_matches("RUNNING UNLANDED ");
    let sha: String = rest
        .chars()
        .take_while(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        .collect();
    (sha.len() == 40 && rest.as_bytes().get(40) == Some(&b':')).then_some(sha)
}

pub fn hotfix(d: &SweepData, who: &Who) -> Vec<Finding> {
    let Some(out) = &d.release_status else {
        return vec![];
    };
    let Some(sha) = hotfix_sha(out) else {
        return vec![];
    };
    let line = |prefix: &str| {
        out.lines()
            .find(|l| l.starts_with(prefix))
            .unwrap_or_default()
    };
    let (alert, running_line) = (line("ALERT "), line("RUNNING UNLANDED "));
    let body = format!(
        "{running_line}\n\n{alert}\n\nThe running system is on a commit that has not landed. It will be superseded\nautomatically once that commit is an ancestor of local/main; until then land the fix\nor `release rollback`.\n"
    );
    vec![Finding::new(
        who.db,
        who.repo,
        &format!("HOTFIX: RUNNING UNLANDED {} past threshold", &sha[..12]),
        &body,
    )
    .priority(1)
    .reference(format!("{HOTFIX_PREFIX}{sha}"))
    .cause("hotfix-standing")]
}

pub fn batched_too_long(d: &SweepData, who: &Who) -> Vec<Finding> {
    let Some(n) = num(d.env.g("SP_BATCHED_TOO_LONG")) else {
        return vec![];
    };
    if n <= 0 {
        return vec![];
    }
    let names = d
        .env
        .raw("SP_BATCHED_TOO_LONG_NAMES")
        .unwrap_or("(unavailable)");
    let body = format!(
        "BATCHED branches not resolved after one batch interval: {n}\n\nThe branch(es) below have been in BATCHED state longer than expected:\n\n{names}\n\nCheck: is the open batch PR mergeable? Run: gh pr view <pr-number> --json mergeable,mergeStateStatus.\nFix: if DIRTY, abandon the batch: queue abandon <repo> --reason \"conflict\".\n"
    );
    vec![Finding::new(
        who.db,
        who.repo,
        "QUEUE: BATCHED branch not resolved (too long)",
        &body,
    )
    .priority(1)
    .reference(BATCHED_TOO_LONG)
    .cause("batched-too-long")]
}

pub fn gate_silent(d: &SweepData, who: &Who) -> Vec<Finding> {
    let Some(s) = &d.gate_silence else {
        return vec![];
    };
    let newest = s.last_gate.as_deref().unwrap_or("none");
    let waiting: Vec<String> = s
        .waiting
        .iter()
        .map(|(bead, repo, w)| format!("{bead} ({repo}, queued {w}s ago)"))
        .collect();
    let slot = if s.host_round_open { "held" } else { "free" };
    let body = format!(
        "{} gate job(s) the gate worker could start have waited in the gate queue's inbox for over {}m: {}\n\nLast claim: none in the window.\nLast finished gate: none in the window (newest gate.log row: {newest}).\nHost round slot: {slot}.\n",
        s.waiting.len(),
        d.limits.gate_silence_window_s / 60,
        waiting.join(", ")
    );
    vec![Finding::new(
        who.db,
        who.repo,
        "GATE SILENT: gate jobs unclaimed in the queue",
        &body,
    )
    .priority(1)
    .reference(GATE_SILENT)
    .cause("gate-silent")]
}
