//! The threshold escalations over one sweep's data. Each guards on its number being numeric
//! — a `?` means the probe failed, and filing on a failed probe sounds the alarm without
//! evidence (law-absence-needs-a-positive-control).

use super::collect::SweepData;
use super::Cfg;
use crate::incident::{self, Finding};
use crate::log::log;

fn num(env_val: &str) -> Option<i64> {
    if env_val == "?" {
        None
    } else {
        env_val.parse().ok()
    }
}

/// What a threshold escalation does with its finding: a host that acts later (the scheduler's
/// `watch.tower`) collects the alarms to request.
pub type Raise<'a> = &'a mut dyn FnMut(&Finding) -> incident::AlarmOutcome;

/// Whether this sweep positively shows that the condition behind `reference`, one of this
/// module's, has ended. A reading that is missing or `?` ends nothing, nor does another
/// raiser's reference.
pub fn ended(d: &SweepData, cfg: &Cfg, reference: &str) -> bool {
    let below = |key: &str, bar: i64| num(d.env.g(key)).is_some_and(|v| v < bar);
    let Some(name) = reference.strip_prefix("incident:") else {
        return false;
    };
    if let Some(unit) = name.strip_prefix("failed-unit-") {
        return d
            .failed_units
            .as_ref()
            .is_some_and(|units| !units.iter().any(|u| u == unit));
    }
    if let Some(sha) = name.strip_prefix("hotfix-") {
        return d
            .release_status
            .as_deref()
            .is_some_and(|out| hotfix_sha(out).as_deref() != Some(sha));
    }
    if let Some(rune) = name.strip_prefix("idle-while-ready:") {
        return d.idle_read && !d.idle_while_ready.iter().any(|(r, _, _)| r == rune);
    }
    match name {
        "hel-oldest-unsent" => below("SP_UNSENT_OLDEST_H", cfg.unsent_warn_h),
        "hel-unadopted-refs" => below("SP_UNADOPTED", 1),
        "hel-batched-stranded" => below("SP_BATCHED_STRANDED", 1),
        "queue-batched-too-long" => below("SP_BATCHED_TOO_LONG", 1),
        "hel-closed-stranded" => below("SP_CLOSED_STRANDED_OLDEST_H", cfg.closed_stranded_warn_h),
        "dedup-meter-nonzero" => below("SP_DUP_REFS", 1),
        "gate-silent" => d.gate_read && d.gate_silence.is_none(),
        "gate-slow" => d.gate_slow_judged && d.gate_slow.is_none(),
        DRAINING => !matches!(d.drain, super::collect::Drain::Draining { .. }),
        _ => false,
    }
}

/// The drain escalation's title, which is also its reference: it names none.
const DRAINING: &str = "DRAINING: world.sh calls gated";

/// The threshold escalations over one sweep's data, each finding handed to `raise`: every one
/// but the failed-unit escalation, whose first-seen rows are the caller's state.
pub fn thresholds(d: &SweepData, cfg: &Cfg, raise: Raise) {
    drain_escalation(d, cfg, raise);
    hel_oldest_unsent(d, cfg, raise);
    unadopted_refs(d, cfg, raise);
    hotfix(d, cfg, raise);
    batched_stranded(d, cfg, raise);
    batched_too_long(d, cfg, raise);
    closed_stranded(d, cfg, raise);
    dedup_meter(d, cfg, raise);
    gate_silent(d, cfg, raise);
    gate_slow(d, cfg, raise);
    idle_while_ready(d, cfg, raise);
}

/// The failed-unit alarm for `unit`, failing since `first_seen` (epoch seconds) at `now`.
pub fn failed_unit_finding(
    db: &str,
    home_repo: &str,
    unit: &str,
    invocation: &str,
    first_seen: i64,
    now: i64,
) -> Finding {
    let first_disp = crate::log::fmt_iso(first_seen);
    let age_mins = (now - first_seen) / 60;
    let body = format!("{unit} has one failed run (invocation {invocation}) standing for {age_mins}m (it failed at {first_disp}); it has not been re-run since\n\nCheck: systemctl --user status {unit}\n");
    Finding::new(
        db,
        home_repo,
        &format!("FAILED UNIT: {unit} failing for {age_mins}m"),
        &body,
    )
    .priority(1)
    .reference(format!("incident:failed-unit-{unit}"))
    .cause("failed-unit")
}

fn drain_finding(cfg: &Cfg, since: &str, mins: i64) -> Finding {
    let body = format!(
        "DRAINING for {mins}m — calls gated since {since}\n\nNew dwarves cannot be called while world.draining exists. Loop, landing and reaping continue.\n\nLift with: world.sh resume\n"
    );
    Finding::new(&cfg.db, &cfg.home_repo, DRAINING, &body).priority(1)
}

fn drain_escalation(d: &SweepData, cfg: &Cfg, raise: Raise) {
    let super::collect::Drain::Draining { since, mins } = &d.drain else {
        return;
    };
    let Some(mins) = mins else { return };
    if *mins < cfg.drain_warn_mins {
        return;
    }
    raise(&drain_finding(cfg, since, *mins));
    log(&format!(
        "watchtower: drain escalation filed ({mins}m >= {}m threshold)",
        cfg.drain_warn_mins
    ));
}

fn hel_oldest_unsent(d: &SweepData, cfg: &Cfg, raise: Raise) {
    let Some(oldest) = num(d.env.g("SP_UNSENT_OLDEST_H")) else {
        return;
    };
    if oldest < cfg.unsent_warn_h {
        return;
    }
    let (branch, repo) = (
        d.env.g("SP_UNSENT_OLDEST_BRANCH"),
        d.env.g("SP_UNSENT_OLDEST_REPO"),
    );
    let counts_from = match num(d.env.g("SP_UNSENT_OLDEST_AT")) {
        Some(at) => crate::log::fmt_iso(at),
        None => crate::log::fmt_iso(d.now - oldest * 3600),
    };
    let body = format!(
        "Oldest unsent branch: {branch} in {repo}, {oldest}h old (counted from its tip's commit time, {counts_from}) — threshold is {}h\n\nA branch this old without a landing means the Hel rite has not run or cannot delete it.\nBranches owned by live in_progress beads are work in flight; confirm the branch has no holder before acting.\n\nCheck the hel binary (`hel --dry-run`) and the rite logs. Reap manually if the owning bead is already closed.\n",
        cfg.unsent_warn_h
    );
    let f = Finding::new(
        &cfg.db,
        &cfg.home_repo,
        "HEL: oldest unsent branch above threshold",
        &body,
    )
    .priority(1)
    .reference("incident:hel-oldest-unsent")
    .cause("oldest-unsent");
    raise(&f);
    log(&format!(
        "watchtower: sending escalation filed (oldest unsent {oldest}h >= {}h threshold)",
        cfg.unsent_warn_h
    ));
}

fn unadopted_refs(d: &SweepData, cfg: &Cfg, raise: Raise) {
    let Some(n) = num(d.env.g("SP_UNADOPTED")) else {
        return;
    };
    if n <= 0 {
        return;
    }
    let names = d.env.raw("SP_UNADOPTED_NAMES").unwrap_or("(unavailable)");
    let body = format!(
        "Unadopted refs: {n}\n\nA spira/* branch whose suffix resolves to no bead can never be reaped by any rite.\nEach one is a permanent +1 on SP_UNADOPTED until removed by hand.\n\nBranches (spira/ prefix omitted): {names}\nDelete safely: git -C {} branch -D spira/<id> (no bead, no dwarf holds it)\n",
        cfg.spira_run.display()
    );
    let f = Finding::new(
        &cfg.db,
        &cfg.home_repo,
        "HEL: unadopted refs cannot be reaped",
        &body,
    )
    .priority(2)
    .reference("incident:hel-unadopted-refs")
    .cause("unadopted-refs")
    .delivers_action();
    raise(&f);
    log(&format!(
        "watchtower: unadopted escalation filed ({n} unadopted refs)"
    ));
}

/// The commit a release status says is running unlanded past its threshold: exactly 40
/// lowercase hex digits and a colon after `RUNNING UNLANDED `, beside an `ALERT ` line.
fn hotfix_sha(status: &str) -> Option<String> {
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

fn hotfix(d: &SweepData, cfg: &Cfg, raise: Raise) {
    let Some(out) = &d.release_status else { return };
    let Some(sha) = hotfix_sha(out) else { return };
    let line = |prefix: &str| {
        out.lines()
            .find(|l| l.starts_with(prefix))
            .unwrap_or_default()
    };
    let (alert, running_line) = (line("ALERT "), line("RUNNING UNLANDED "));
    let body = format!(
        "{running_line}\n\n{alert}\n\nThe running system is on a commit that has not landed. It will be superseded\nautomatically once that commit is an ancestor of local/main; until then land the fix\nor `release rollback`.\n"
    );
    let f = Finding::new(
        &cfg.db,
        &cfg.home_repo,
        &format!("HOTFIX: RUNNING UNLANDED {} past threshold", &sha[..12]),
        &body,
    )
    .priority(1)
    .reference(format!("incident:hotfix-{sha}"))
    .cause("hotfix-standing");
    raise(&f);
    log(&format!(
        "watchtower: hotfix escalation filed ({sha} past threshold)"
    ));
}

fn batched_stranded(d: &SweepData, cfg: &Cfg, raise: Raise) {
    let Some(n) = num(d.env.g("SP_BATCHED_STRANDED")) else {
        return;
    };
    if n <= 0 {
        return;
    }
    let candidates: Vec<&str> = d
        .env
        .raw("SP_BATCHED_STRANDED_NAMES")
        .unwrap_or("")
        .split_whitespace()
        .collect();
    let Some(held) = crate::lc::beads_in_on(&cfg.lc, "IN_DELIVERY") else {
        log(&format!(
            "watchtower: batched-stranded — lifecycle did not answer; {} candidate(s) not re-confirmed, not filed",
            candidates.len()
        ));
        return;
    };
    let held: std::collections::HashSet<&str> = held.iter().map(|b| b.id.as_str()).collect();
    let (alive, gone): (Vec<&str>, Vec<&str>) =
        candidates.iter().partition(|id| held.contains(**id));
    if alive.is_empty() {
        log(&format!("watchtower: batched-stranded — no candidate still IN_DELIVERY, not filed (dropped: {})", gone.join(" ")));
        return;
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
    let f = Finding::new(&cfg.db, &cfg.home_repo, &title, &body)
        .priority(1)
        .reference("incident:hel-batched-stranded")
        .cause("batched-stranded");
    let outcome = match raise(&f) {
        incident::AlarmOutcome::Noted => "raised as an alarm",
        incident::AlarmOutcome::Deduped => "deduped (already raised within the reminder interval)",
        incident::AlarmOutcome::Failed => "NOT filed (incident alarm failed)",
    };
    log(&format!(
        "watchtower: batched-stranded escalation {outcome} ({n} stranded: {names})"
    ));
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

fn batched_too_long(d: &SweepData, cfg: &Cfg, raise: Raise) {
    let Some(n) = num(d.env.g("SP_BATCHED_TOO_LONG")) else {
        return;
    };
    if n <= 0 {
        return;
    }
    let names = d
        .env
        .raw("SP_BATCHED_TOO_LONG_NAMES")
        .unwrap_or("(unavailable)");
    let body = format!(
        "BATCHED branches not resolved after one batch interval: {n}\n\nThe branch(es) below have been in BATCHED state longer than expected:\n\n{names}\n\nCheck: is the open batch PR mergeable? Run: gh pr view <pr-number> --json mergeable,mergeStateStatus.\nFix: if DIRTY, abandon the batch: queue abandon <repo> --reason \"conflict\".\n"
    );
    let f = Finding::new(
        &cfg.db,
        &cfg.home_repo,
        "QUEUE: BATCHED branch not resolved (too long)",
        &body,
    )
    .priority(1)
    .reference("incident:queue-batched-too-long")
    .cause("batched-too-long");
    raise(&f);
    log(&format!(
        "watchtower: batched-too-long escalation filed ({n} branches)"
    ));
}

fn closed_stranded(d: &SweepData, cfg: &Cfg, raise: Raise) {
    let Some(oldest) = num(d.env.g("SP_CLOSED_STRANDED_OLDEST_H")) else {
        return;
    };
    if oldest < cfg.closed_stranded_warn_h {
        return;
    }
    let names = d
        .env
        .raw("SP_CLOSED_STRANDED_NAMES")
        .unwrap_or("(unavailable)");
    let body = format!(
        "Closed-bead branches not reaped: oldest terminal for {oldest}h (threshold {}h)\n\nBranches counted (spira/ prefix omitted), each belonging to a bead the lifecycle record has past the builder:\n\n{names}\n\nRun: hel --dry-run <bead-id>  to judge one branch and see the rule it failed. A full `hel --dry-run` resumes from its cursor and does not judge every branch.\n\nCommon causes:\n  - work landed via a batch PR whose commit names the bead (check: git log --grep=<id> origin/main)\n  - a superseded bead with an empty branch (check n>0 guard)\n  - a non-code deliverable bead with no delivers: label\n\nReap by hand if confirmed safe: spira_destroy_branch / spira_destroy_worktree via `hel <bead-id>` (one bead). A manual hold on a live lifecycle row still refuses it; a terminal row's manual hold no longer does.\n",
        cfg.closed_stranded_warn_h
    );
    let f = Finding::new(
        &cfg.db,
        &cfg.home_repo,
        "HEL: closed-bead branch not reaped above threshold",
        &body,
    )
    .priority(2)
    .reference("incident:hel-closed-stranded")
    .cause("closed-stranded")
    .delivers_action();
    raise(&f);
    log(&format!(
        "watchtower: closed-stranded escalation filed (oldest {oldest}h >= {}h)",
        cfg.closed_stranded_warn_h
    ));
}

fn dedup_meter(d: &SweepData, cfg: &Cfg, raise: Raise) {
    let Some(refs) = num(d.env.g("SP_DUP_REFS")) else {
        return;
    };
    if refs <= 0 {
        return;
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
    let f = Finding::new(
        &cfg.db,
        &cfg.home_repo,
        &format!("DEDUP: duplicate incident refs detected ({refs} refs, {beads} surplus)"),
        &body,
    )
    .priority(1)
    .reference("incident:dedup-meter-nonzero")
    .cause("dedup-meter");
    raise(&f);
    log(&format!(
        "watchtower: dedup escalation filed ({refs} dup refs, {beads} surplus beads)"
    ));
}

fn gate_silent(d: &SweepData, cfg: &Cfg, raise: Raise) {
    let Some(s) = &d.gate_silence else { return };
    let last = s
        .last_gate
        .as_deref()
        .unwrap_or("none (gate.log has no timestamped line)");
    let waiting: Vec<String> = s
        .waiting
        .iter()
        .map(|(bead, repo, w)| format!("{bead} ({repo}, {w}s)"))
        .collect();
    let body = format!(
        "{} gate job(s) have waited unclaimed in the gate queue for over {}m: {}\n\nLast gate.log timestamp: {last}\n\nNothing is claiming them. Check that gate.worker is claiming: the run/gate-admission slots and the spira-run-gate.worker-* units.\n",
        s.waiting.len(),
        cfg.gate_silence_window_s / 60,
        waiting.join(", ")
    );
    let f = Finding::new(
        &cfg.db,
        &cfg.home_repo,
        "GATE SILENT: gate jobs unclaimed in the queue",
        &body,
    )
    .priority(1)
    .reference("incident:gate-silent")
    .cause("gate-silent");
    raise(&f);
    log(&format!(
        "watchtower: gate-silent escalation filed (last gate {last})"
    ));
}

fn gate_slow(d: &SweepData, cfg: &Cfg, raise: Raise) {
    let Some(s) = &d.gate_slow else { return };
    let body = format!(
        "The gate's p90 test_clock (gate.log, the seconds charged to SPIRA_GATE_DEADLINE) over the last 24h is {}s across {} gates; the deadline is {}s. Build time is not counted.\n\nSee the phases= field of the slowest gate.log rows for the test phase that overruns; per-phase caps are in gate/DESIGN.md.\n",
        s.p90, s.rows, cfg.gate_deadline_s
    );
    let f = Finding::new(
        &cfg.db,
        &cfg.home_repo,
        "GATE SLOW: p90 gate test clock at the deadline",
        &body,
    )
    .priority(1)
    .reference("incident:gate-slow")
    .cause("gate-slow");
    raise(&f);
    log(&format!(
        "watchtower: gate-slow escalation filed (p90 {}s)",
        s.p90
    ));
}

fn idle_while_ready(d: &SweepData, cfg: &Cfg, raise: Raise) {
    if d.idle_while_ready.is_empty() {
        return;
    }
    for (rune, ready, reason) in &d.idle_while_ready {
        let body = format!(
            "{rune} has {ready} ready bead(s), but its last {} calls all came back idle.\n\nLast idle reason: {reason}\n\nA rank/lookup failure (epic_parent_lookup/epic_rank_rows in lib.sh) can render exactly this way: an empty ranked list reads as \"nothing ready to claim\" even though bd ready is non-empty. Check the ledger for claim-error lines before assuming the queue really is empty.\n",
            cfg.idle_while_ready_n
        );
        let f = Finding::new(
            &cfg.db,
            &cfg.home_repo,
            &format!("IDLE-WHILE-READY: {rune} has ready work but keeps reporting idle"),
            &body,
        )
        .priority(1)
        .reference(format!("incident:idle-while-ready:{rune}"))
        .cause("idle-while-ready");
        raise(&f);
        log(&format!(
            "watchtower: idle-while-ready escalation filed for {rune} (ready={ready}, last {} calls idle)",
            cfg.idle_while_ready_n
        ));
    }
}
