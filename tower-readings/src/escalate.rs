//! The threshold escalations over one sweep's data, each as the findings it raises. Each guards
//! on its number being numeric: a `?` means the probe failed, and filing on a failed probe sounds
//! the alarm without evidence.

use crate::data::{Drain, SweepData};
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

/// The drain escalation's title, which is also its reference: it names none.
pub const DRAINING: &str = "DRAINING: world.sh calls gated";

pub const FAILED_UNIT_PREFIX: &str = "incident:failed-unit-";
pub const UNSENT: &str = "incident:hel-oldest-unsent";
pub const UNADOPTED: &str = "incident:hel-unadopted-refs";
pub const BATCHED_STRANDED: &str = "incident:hel-batched-stranded";
pub const BATCHED_TOO_LONG: &str = "incident:queue-batched-too-long";
pub const CLOSED_STRANDED: &str = "incident:hel-closed-stranded";
pub const DEDUP: &str = "incident:dedup-meter-nonzero";
pub const GATE_SILENT: &str = "incident:gate-silent";
pub const GATE_SLOW: &str = "incident:gate-slow";
pub const HOTFIX_PREFIX: &str = "incident:hotfix-";
pub const IDLE_PREFIX: &str = "incident:idle-while-ready:";

fn below(d: &SweepData, key: &str, bar: i64) -> bool {
    num(d.env.g(key)).is_some_and(|v| v < bar)
}

pub fn drain_ended(d: &SweepData, reference: &str) -> bool {
    reference.strip_prefix("incident:") == Some(DRAINING) && !d.draining()
}

pub fn unsent_ended(d: &SweepData, reference: &str) -> bool {
    reference == UNSENT && below(d, "SP_UNSENT_OLDEST_H", d.limits.unsent_warn_h)
}

pub fn unadopted_ended(d: &SweepData, reference: &str) -> bool {
    reference == UNADOPTED && below(d, "SP_UNADOPTED", 1)
}

pub fn batched_stranded_ended(d: &SweepData, reference: &str) -> bool {
    reference == BATCHED_STRANDED && below(d, "SP_BATCHED_STRANDED", 1)
}

pub fn batched_too_long_ended(d: &SweepData, reference: &str) -> bool {
    reference == BATCHED_TOO_LONG && below(d, "SP_BATCHED_TOO_LONG", 1)
}

pub fn closed_stranded_ended(d: &SweepData, reference: &str) -> bool {
    reference == CLOSED_STRANDED
        && below(
            d,
            "SP_CLOSED_STRANDED_OLDEST_H",
            d.limits.closed_stranded_warn_h,
        )
}

pub fn dedup_ended(d: &SweepData, reference: &str) -> bool {
    reference == DEDUP && below(d, "SP_DUP_REFS", 1)
}

pub fn gate_silent_ended(d: &SweepData, reference: &str) -> bool {
    reference == GATE_SILENT && d.gate_read && d.gate_silence.is_none()
}

pub fn gate_slow_ended(d: &SweepData, reference: &str) -> bool {
    reference == GATE_SLOW && d.gate_slow_judged && d.gate_slow.is_none()
}

pub fn hotfix_ended(d: &SweepData, reference: &str) -> bool {
    let Some(sha) = reference.strip_prefix(HOTFIX_PREFIX) else {
        return false;
    };
    d.release_status
        .as_deref()
        .is_some_and(|out| hotfix_sha(out).as_deref() != Some(sha))
}

pub fn idle_ended(d: &SweepData, reference: &str) -> bool {
    let Some(rune) = reference.strip_prefix(IDLE_PREFIX) else {
        return false;
    };
    d.idle_read && !d.idle_while_ready.iter().any(|(r, _, _)| r == rune)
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

pub fn drain(d: &SweepData, who: &Who) -> Vec<Finding> {
    let Drain::Draining { since, mins } = &d.drain else {
        return vec![];
    };
    let Some(mins) = mins else { return vec![] };
    if *mins < d.limits.drain_warn_mins {
        return vec![];
    }
    let body = format!(
        "DRAINING for {mins}m — calls gated since {since}\n\nNew dwarves cannot be called while world.draining exists. Loop, landing and reaping continue.\n\nLift with: world.sh resume\n"
    );
    vec![Finding::new(who.db, who.repo, DRAINING, &body).priority(1)]
}

pub fn hel_oldest_unsent(d: &SweepData, who: &Who) -> Vec<Finding> {
    let Some(oldest) = num(d.env.g("SP_UNSENT_OLDEST_H")) else {
        return vec![];
    };
    if oldest < d.limits.unsent_warn_h {
        return vec![];
    }
    let (branch, repo) = (
        d.env.g("SP_UNSENT_OLDEST_BRANCH"),
        d.env.g("SP_UNSENT_OLDEST_REPO"),
    );
    let counts_from = match num(d.env.g("SP_UNSENT_OLDEST_AT")) {
        Some(at) => fmt_iso(at),
        None => fmt_iso(d.now - oldest * 3600),
    };
    let body = format!(
        "Oldest unsent branch: {branch} in {repo}, {oldest}h old (counted from its tip's commit time, {counts_from}) — threshold is {}h\n\nA branch this old without a landing means the Hel rite has not run or cannot delete it.\nBranches owned by live in_progress beads are work in flight; confirm the branch has no holder before acting.\n\nCheck the hel binary (`hel --dry-run`) and the rite logs. Reap manually if the owning bead is already closed.\n",
        d.limits.unsent_warn_h
    );
    vec![Finding::new(
        who.db,
        who.repo,
        "HEL: oldest unsent branch above threshold",
        &body,
    )
    .priority(1)
    .reference(UNSENT)
    .cause("oldest-unsent")]
}

pub fn unadopted_refs(d: &SweepData, who: &Who) -> Vec<Finding> {
    let Some(n) = num(d.env.g("SP_UNADOPTED")) else {
        return vec![];
    };
    if n <= 0 {
        return vec![];
    }
    let names = d.env.raw("SP_UNADOPTED_NAMES").unwrap_or("(unavailable)");
    let body = format!(
        "Unadopted refs: {n}\n\nA spira/* branch whose suffix resolves to no bead can never be reaped by any rite.\nEach one is a permanent +1 on SP_UNADOPTED until removed by hand.\n\nBranches (spira/ prefix omitted): {names}\nDelete safely: git -C {} branch -D spira/<id> (no bead, no dwarf holds it)\n",
        d.limits.spira_run
    );
    vec![Finding::new(
        who.db,
        who.repo,
        "HEL: unadopted refs cannot be reaped",
        &body,
    )
    .priority(2)
    .reference(UNADOPTED)
    .cause("unadopted-refs")
    .delivers_action()]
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

pub fn batched_stranded(d: &SweepData, who: &Who) -> Vec<Finding> {
    let Some(n) = num(d.env.g("SP_BATCHED_STRANDED")) else {
        return vec![];
    };
    if n <= 0 {
        return vec![];
    }
    let candidates: Vec<&str> = d
        .env
        .raw("SP_BATCHED_STRANDED_NAMES")
        .unwrap_or("")
        .split_whitespace()
        .collect();
    let Some(held) = &d.in_delivery else {
        return vec![];
    };
    let alive: Vec<&str> = candidates
        .iter()
        .copied()
        .filter(|id| held.iter().any(|h| h == id))
        .collect();
    if alive.is_empty() {
        return vec![];
    }
    let n = alive.len();
    let names = alive.join(" ");
    let ages = stranded_ages(
        &kept_ages(d.env.raw("SP_BATCHED_STRANDED_AGES").unwrap_or(""), &alive),
        &names,
    );
    let body = format!(
        "Stranded IN_DELIVERY branches: {n}\n\nThe branch(es) below are IN_DELIVERY on the lifecycle record but their ID is absent from every open batch members= line. The Hel refuses to reap in-delivery branches, so these are permanently stuck until the record is corrected.\n\nBranch IDs (spira/ prefix omitted), with how long each has been outside every open batch:\n{ages}\n\nCheck: for each id, `spira-lc state <id>` (IN_DELIVERY) and confirm the id does not appear in $SPIRA_QUEUE_DIR/*/open members= lines.\nFix: settle or abandon the batch the row names on the lifecycle record (`spira-lc show <id>`). If the tip moved, escalate — the branch has diverged from what was batched.\n"
    );
    let title = format!("HEL: BATCHED branch absent from open batch: {names}");
    vec![Finding::new(who.db, who.repo, &title, &body)
        .priority(1)
        .reference(BATCHED_STRANDED)
        .cause("batched-stranded")]
}

fn kept_ages(raw: &str, ids: &[&str]) -> String {
    raw.split_whitespace()
        .filter(|p| p.split_once('=').is_some_and(|(id, _)| ids.contains(&id)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// `id=secs` pairs as one line per bead: `id — 6m10s`.
fn stranded_ages(raw: &str, names: &str) -> String {
    if raw.trim().is_empty() {
        return names
            .split_whitespace()
            .map(|id| format!("  {id} — (age unknown)"))
            .collect::<Vec<_>>()
            .join("\n");
    }
    raw.split_whitespace()
        .filter_map(|p| p.split_once('='))
        .map(|(id, s)| match s.parse::<i64>() {
            Ok(s) => format!("  {id} — {}m{:02}s", s / 60, s % 60),
            Err(_) => format!("  {id} — (age unknown)"),
        })
        .collect::<Vec<_>>()
        .join("\n")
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

pub fn closed_stranded(d: &SweepData, who: &Who) -> Vec<Finding> {
    let Some(oldest) = num(d.env.g("SP_CLOSED_STRANDED_OLDEST_H")) else {
        return vec![];
    };
    if oldest < d.limits.closed_stranded_warn_h {
        return vec![];
    }
    let names = d
        .env
        .raw("SP_CLOSED_STRANDED_NAMES")
        .unwrap_or("(unavailable)");
    let body = format!(
        "Closed-bead branches not reaped: oldest terminal for {oldest}h (threshold {}h)\n\nBranches counted (spira/ prefix omitted), each belonging to a bead the lifecycle record has past the builder:\n\n{names}\n\nRun: hel --dry-run <bead-id>  to judge one branch and see the rule it failed. A full `hel --dry-run` resumes from its cursor and does not judge every branch.\n\nCommon causes:\n  - work landed via a batch PR whose commit names the bead (check: git log --grep=<id> origin/main)\n  - a superseded bead with an empty branch (check n>0 guard)\n  - a non-code deliverable bead with no delivers: label\n\nReap by hand if confirmed safe: spira_destroy_branch / spira_destroy_worktree via `hel <bead-id>` (one bead). A manual hold on a live lifecycle row still refuses it; a terminal row's manual hold no longer does.\n",
        d.limits.closed_stranded_warn_h
    );
    vec![Finding::new(
        who.db,
        who.repo,
        "HEL: closed-bead branch not reaped above threshold",
        &body,
    )
    .priority(2)
    .reference(CLOSED_STRANDED)
    .cause("closed-stranded")
    .delivers_action()]
}

pub fn dedup_meter(d: &SweepData, who: &Who) -> Vec<Finding> {
    let Some(refs) = num(d.env.g("SP_DUP_REFS")) else {
        return vec![];
    };
    if refs <= 0 {
        return vec![];
    }
    let beads = d.env.g("SP_DUP_BEADS");
    let mut body = format!(
        "Duplicate incident refs: {refs} refs, {beads} surplus beads\n\nThe incident.sh dedup path is not deduplicating within its lookback window. Multiple beads exist for the same external_ref, which means each pass filed a fresh bead instead of bumping a recurrence. Collapse the surplus beads and investigate why open_incident() or recent_closed_incident() missed the existing one.\n\nWorst offenders:\n"
    );
    for i in 0..5 {
        if let Some(row) = d.env.raw(&format!("SP_DUP_ROW{i}")) {
            if !row.is_empty() {
                body.push_str(&format!("  {row}\n"));
            }
        }
    }
    vec![Finding::new(
        who.db,
        who.repo,
        &format!("DEDUP: duplicate incident refs detected ({refs} refs, {beads} surplus)"),
        &body,
    )
    .priority(1)
    .reference(DEDUP)
    .cause("dedup-meter")]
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

pub fn gate_slow(d: &SweepData, who: &Who) -> Vec<Finding> {
    let Some(s) = &d.gate_slow else {
        return vec![];
    };
    let body = format!(
        "The gate's p90 test_clock (gate.log, the seconds charged to SPIRA_GATE_DEADLINE) over the last 24h is {}s across {} gates; the deadline is {}s. Build time is not counted.\n\nSee the phases= field of the slowest gate.log rows for the test phase that overruns; per-phase caps are in gate/DESIGN.md.\n",
        s.p90, s.rows, d.limits.gate_deadline_s
    );
    vec![Finding::new(
        who.db,
        who.repo,
        "GATE SLOW: p90 gate test clock at the deadline",
        &body,
    )
    .priority(1)
    .reference(GATE_SLOW)
    .cause("gate-slow")]
}

pub fn idle_while_ready(d: &SweepData, who: &Who) -> Vec<Finding> {
    d.idle_while_ready
        .iter()
        .map(|(rune, ready, reason)| {
            let body = format!(
                "{rune} has {ready} ready bead(s), but its last {} calls all came back idle.\n\nLast idle reason: {reason}\n\nA rank/lookup failure (epic_parent_lookup/epic_rank_rows in lib.sh) can render exactly this way: an empty ranked list reads as \"nothing ready to claim\" even though bd ready is non-empty. Check the ledger for claim-error lines before assuming the queue really is empty.\n",
                d.limits.idle_while_ready_n
            );
            Finding::new(
                who.db,
                who.repo,
                &format!("IDLE-WHILE-READY: {rune} has ready work but keeps reporting idle"),
                &body,
            )
            .priority(1)
            .reference(format!("{IDLE_PREFIX}{rune}"))
            .cause("idle-while-ready")
        })
        .collect()
}

/// Every threshold escalation the readings raise but the failed-unit one: how many a report counts.
pub fn thresholds(d: &SweepData, who: &Who) -> Vec<Finding> {
    [
        drain,
        hel_oldest_unsent,
        unadopted_refs,
        hotfix,
        batched_stranded,
        batched_too_long,
        closed_stranded,
        dedup_meter,
        gate_silent,
        gate_slow,
        idle_while_ready,
    ]
    .iter()
    .flat_map(|rule| rule(d, who))
    .collect()
}
