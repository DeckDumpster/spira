//! The sweep's report — one field per pipeline vital sign, in the bash's own section order.
//! Every number here was gathered in `collect.rs`; this function is pure text assembly so
//! it can be unit-tested against a hand-built `SweepData` fixture, the same reason the bash
//! hoisted its own renderers above `main()`.

use crate::data::{Drain, SweepData};
use crate::time::fmt_iso;

fn secs(v: &str) -> String {
    if v == "?" {
        "?".to_string()
    } else {
        format!("{v}s")
    }
}

fn halt_section(d: &SweepData) -> String {
    match &d.halt {
        None => String::new(),
        Some(h) => {
            let mut s = format!("!! HALTED since {}", h.since);
            if let Some(why) = &h.why {
                s.push_str(&format!("\n   why: {why}"));
            }
            s.push_str("\n   No incidents are filed while the halt is in force.\n");
            s
        }
    }
}

fn slow_section(d: &SweepData) -> String {
    if d.slow_probes.is_empty() {
        return String::new();
    }
    format!(
        "!! SLOW PROBES (rendered `?`, deadline hit): {}\n",
        d.slow_probes.join("; ")
    )
}

fn drain_section(d: &SweepData) -> String {
    match &d.drain {
        Drain::NotDraining => String::new(),
        Drain::Draining { since, mins } => {
            let mins_disp = mins.map(|m| m.to_string()).unwrap_or_else(|| "?".into());
            format!("!! DRAINING since {since} ({mins_disp}m)\n   Calls gated; loop, landing and reaping continue. Lift with: world.sh resume\n")
        }
    }
}

fn throttle_section(d: &SweepData) -> String {
    if let Some(since) = &d.throttle.since {
        format!(
            "!! THROTTLED since {since}\n   Builder admission held (depth={}, drain was {} ago). Lifts automatically.\n   Override: SPIRA_QUEUE_THROTTLE_OVERRIDE=off in {toml}\n",
            d.throttle.depth.as_deref().unwrap_or("?"),
            d.throttle.drain.as_deref().unwrap_or("?"),
            toml = d.config_file
        )
    } else if d.throttle.override_off {
        "   throttle: OVERRIDE OFF (SPIRA_QUEUE_THROTTLE_OVERRIDE=off)\n".to_string()
    } else {
        String::new()
    }
}

pub fn render(d: &SweepData) -> String {
    let nv_worst_key = d.nv_worst_key.as_deref().unwrap_or("none");
    let last_land_disp = d.last_land_id.as_deref().unwrap_or("none recorded");
    let throttle_since_disp = d.throttle.since.as_deref().unwrap_or("clear");
    let throttle_depth_disp = d.throttle.depth.as_deref().unwrap_or("\u{2014}");
    let drain_mins_disp = match &d.drain {
        Drain::NotDraining => "0".to_string(),
        Drain::Draining { mins, .. } => mins.map(|m| m.to_string()).unwrap_or_else(|| "?".into()),
    };

    format!(
        r#"## Spira pipeline, {now}
{halt}{drain}{throttle}{slow}
N workers pull from a DAG into a merge queue. These are that queue's vital signs. A field
reading `?` is one this pass COULD NOT READ — never treat it as a zero.

### The far end — is anything coming out?

  minutes since the last landing      {since_land}      (last: {last_land})
  branches finished but not landed    {sp_unlanded}
  branches done and waiting           {sp_branch_done}
  {gate_wait_label:<36}{gate_wait_disp}   {oldest_br}
  gate build time, p90 last 24h       {gate_build_disp}
  {nv_label:<36}{nv_worst}       {nv_worst_key}

### The Hel — are finished branches leaving?

  SP_UNSENT is the total; the two rows below break it into work in flight (open bead,
  may still land) vs stranded (closed bead, hel.sh has not reaped it yet).
  A no-bead branch splits into two kinds: one whose commits are already on the base
  (SP_UNADOPTED — safe to delete) and one whose commits are absent (SP_ORPHAN_WORK —
  unlanded work; deletion would destroy commits). Only SP_UNADOPTED triggers the reap
  escalation.

  unsent branches (total)             {sp_unsent}
    in-flight (open bead)             {unsent_inflight}
      held by a manual hold           {sp_unsent_held}  {sp_unsent_held_names}
    stranded (closed bead)            {sp_closed_stranded}
  oldest in-flight (hours)            {sp_unsent_oldest_h}
  oldest stranded (hours)             {sp_closed_stranded_oldest_h}
  BATCHED with no open batch          {sp_batched_stranded}
  BATCHED longer than one batch pass  {sp_batched_too_long}
  strays (no bead, commits on base)   {sp_unadopted}
  orphan work (no bead, has commits)  {sp_orphan_work}
  fiends (FAILED deletes, came back)  {sp_sent_failed}

### The gate — is it buying anything?

  UNKNOWN is never folded into either column. A run of them means this measurement has
  itself stopped working, which is the one thing a yield figure must not hide.

  {gate_reds_label:<36}{yield_reds}{yield_note}
  {defect_label:<36}{yield_defect}      ({yield_defect_inferred} inferred from a later pass, not stated)
  {fault_label:<36}{yield_fault}      worst: {yield_top_fault}
  {unk_label:<36}{yield_unknown}
  {solo_label:<36}{solo_med} median, {solo_max} worst (n={solo_n})
  {conc_label:<36}{conc_med} median, {conc_max} worst (n={conc_n})

### The workers

  /tmp used (? = cannot read)         {tmp_pct}
  / used (? = cannot read)            {disk_disp}
  memory available (? = cannot read)  {mem_disp}
  CPU quota throttling                {cpu_throttle_disp}   (share of periods throttled since last pass, per unit; FAULT = over the warn share under load)
  throttle                            {throttle_since}      (stamp: queue-throttled; depth at engage: {throttle_depth})
  draining since (? = cannot read)    {drain_mins}      minutes   (stamp: world.draining)
  dwarves alive                         {dwarves_live}      (counted now, not from the snapshot)
  FAILED UNITS                        {sp_failed_units}      {fu_names}   (>{fu_warn_mins}m failing escalates; ? = systemctl unreachable)
  beads in progress                   {sp_inprog}
  ready to claim                      {sp_ready}
  poisoned                            {sp_poison}
  stranded (claimed, nobody home)     {sp_strand_ghost}
  strand ledger, other classes        {sp_strand_other}
  account capacity paused             {sp_capacity_paused}

### The czar — trigger outcome

  A `?` means this probe could not read the store. A `no` means the condition
  returned after the czar closed its bead — file an investigation bead.

{czar_block}

### Lapsed dwarves — killed by the liveness lease since the previous sweep

  A dwarf whose trace was silent for the full lease is killed and its work preserved.
  Classify each into one of four outcomes (sop-lapsed-dwarf-postmortem) — a lapse is
  never closed as "noted". ? = directory could not be read, not zero lapses.

{lapsed_section}

### The graph

  open {sp_open} {sp_mid} closed {sp_closed} {sp_mid} landed {sp_landed} {sp_mid} {ask_label} {sp_needsop}
  repo: unmapped {sp_repo_unmapped} {sp_mid} absent {sp_repo_absent}
  parked on CI {sp_awaiting_n}, oldest {sp_awaiting_age}, stuck {sp_awaiting_stuck}
  duplicate incident refs             {sp_dup_refs}      (surplus beads: {sp_dup_beads})

### The shared checkout — are base branches clean?

  A dwarf commit on a base branch bypasses the gate and every landing instrument. A checkout
  ahead of its remote means subsequent worktrees base on a ref nobody else has seen.

{guard_block}

### Can this snapshot be believed?

  collector snapshot age              {snap_age_disp}
  dead-holder-reclaim task            {sentinel_armed} / last fired {sp_sentinel_age}s ago

## Your task

Read the vital signs above and decide whether anything needs attention.

Whatever you find, your last command before exiting is `work pass-done`: it records that this
sweep finished.

If the pipeline is nominal: print one line saying so and exit. No bead is needed. Silence is
not acceptable — a session that found nothing must still say so, because silence and a greeting
are indistinguishable in the log.

If something needs attention, name what is wrong, the number that was anomalous, and what it
means. A '?' field means this sweep could not read it — investigate why before filing on the
absence alone. File through `work`, in this order, for each finding:

1. `work search "<two or three words naming the component and the symptom>"`, for example
   `work search "hel stranded"`. Every word must appear; order does not matter. If an open bead
   already carries the finding, run `work note-on <id> -` with this sweep's numbers on stdin, and
   file nothing. If the hit is a bead whose fix is in flight under another title, note on that
   bead (`work note-on <id> -`) and file nothing.
2. Otherwise `work file "<title>" --for builder --repo <name> --body-file -`, with the evidence
   on stdin.
3. File at most three beads per sweep. Name any further findings in your final line as
   "held back: ...".
4. Never use `bd`, `bdq` or `BEADS_DIR`. If `work` refuses, put the refusal in your final line.
"#,
        sp_mid = '\u{b7}',
        now = fmt_iso(d.now),
        halt = halt_section(d),
        slow = slow_section(d),
        drain = drain_section(d),
        throttle = throttle_section(d),
        since_land = d.since_land_disp,
        last_land = last_land_disp,
        sp_unlanded = d.env.g("SP_UNLANDED_N"),
        sp_branch_done = d.env.g("SP_BRANCH_DONE"),
        gate_wait_label = format!("longest gate wait, {}", d.gate_win_label),
        gate_wait_disp = gate_wait_disp(d),
        oldest_br = d.gate_wait.oldest_branch,
        gate_build_disp = disp(d.gate_build_p90),
        nv_label = format!("worst no-verdict streak, {}", d.nv_win_label),
        nv_worst = d.nv_worst,
        nv_worst_key = nv_worst_key,
        sp_unsent = d.env.g("SP_UNSENT"),
        unsent_inflight = d.unsent_inflight_disp,
        sp_unsent_held = d.env.g("SP_UNSENT_HELD"),
        sp_unsent_held_names = d.env.raw("SP_UNSENT_HELD_NAMES").unwrap_or("?"),
        sp_closed_stranded = d.env.g("SP_CLOSED_STRANDED"),
        sp_unsent_oldest_h = d.env.g("SP_UNSENT_OLDEST_H"),
        sp_closed_stranded_oldest_h = d.env.g("SP_CLOSED_STRANDED_OLDEST_H"),
        sp_batched_stranded = d.env.g("SP_BATCHED_STRANDED"),
        sp_batched_too_long = d.env.g("SP_BATCHED_TOO_LONG"),
        sp_unadopted = d.env.g("SP_UNADOPTED"),
        sp_orphan_work = d.env.g("SP_ORPHAN_WORK"),
        sp_sent_failed = d.env.g("SP_SENT_FAILED"),
        gate_reds_label = format!("gate reds, {}", d.yield_win_label),
        yield_reds = d.env.g("YIELD_REDS"),
        yield_note = d.yield_note,
        defect_label = "  the branch really was wrong".to_string(),
        yield_defect = d.env.g("YIELD_DEFECT"),
        yield_defect_inferred = d.env.g("YIELD_DEFECT_INFERRED"),
        fault_label = "  the gate's own fault".to_string(),
        yield_fault = d.env.g("YIELD_FAULT"),
        yield_top_fault = d.env.g("YIELD_TOP_FAULT"),
        unk_label = "  never classified".to_string(),
        yield_unknown = d.env.g("YIELD_UNKNOWN"),
        solo_label = "gate cost, solo".to_string(),
        solo_med = secs(d.env.g("YIELD_SOLO_MED")),
        solo_max = secs(d.env.g("YIELD_SOLO_MAX")),
        solo_n = d.env.g("YIELD_SOLO_N"),
        conc_label = "gate cost, another gate overlapping".to_string(),
        conc_med = secs(d.env.g("YIELD_CONC_MED")),
        conc_max = secs(d.env.g("YIELD_CONC_MAX")),
        conc_n = d.env.g("YIELD_CONC_N"),
        tmp_pct = d.tmp_pct,
        disk_disp = d.disk.disk_disp,
        mem_disp = d.disk.mem_disp,
        cpu_throttle_disp = d.cpu_throttle_disp,
        throttle_since = throttle_since_disp,
        throttle_depth = throttle_depth_disp,
        drain_mins = drain_mins_disp,
        dwarves_live = d.dwarves_live_disp,
        sp_failed_units = failed_units_disp(d),
        fu_names = d.failed_unit_names,
        fu_warn_mins = d.failed_units_warn_mins,
        sp_inprog = d.env.g("SP_INPROG"),
        sp_ready = d.env.g("SP_READY"),
        sp_poison = d.env.g("SP_POISON"),
        sp_strand_ghost = d.env.g("SP_STRAND_GHOST"),
        sp_strand_other = d.env.g("SP_STRAND_OTHER"),
        sp_capacity_paused = d.env.g("SP_CAPACITY_PAUSED"),
        czar_block = d.czar_block.trim_end(),
        lapsed_section = d.lapsed.section,
        sp_open = d.env.g("SP_OPEN"),
        sp_closed = d.env.g("SP_CLOSED"),
        sp_landed = d.env.g("SP_LANDED"),
        ask_label = d.ask_label,
        sp_needsop = d.env.g("SP_NEEDSOP"),
        sp_repo_unmapped = d.env.g("SP_REPO_UNMAPPED"),
        sp_repo_absent = d.env.g("SP_REPO_ABSENT"),
        sp_awaiting_n = d.env.g("SP_AWAITING_N"),
        sp_awaiting_age = d.env.g("SP_AWAITING_AGE"),
        sp_awaiting_stuck = d.env.g("SP_AWAITING_STUCK"),
        sp_dup_refs = d.env.g("SP_DUP_REFS"),
        sp_dup_beads = d.env.g("SP_DUP_BEADS"),
        guard_block = d.guard_block.trim_end(),
        snap_age_disp = d.snap_age_disp,
        sentinel_armed = match d.env.g("SP_SENTINEL_TIMER") {
            "1" => "armed",
            "0" => "not armed",
            _ => "?",
        },
        sp_sentinel_age = d.env.g("SP_SENTINEL_AGE"),
    )
}

fn gate_wait_disp(d: &SweepData) -> String {
    disp(d.gate_wait.oldest_wait)
}

fn failed_units_disp(d: &SweepData) -> String {
    match &d.failed_units {
        Some(v) => v.len().to_string(),
        None => "?".to_string(),
    }
}

fn disp(oldest_wait: Option<i64>) -> String {
    match oldest_wait {
        Some(w) => format!("{w}s"),
        None => "?".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::readings;

    #[test_id(tdhxst6)]
    #[test]
    fn the_hel_shows_how_many_unsent_branches_are_manually_held_and_names_them() {
        let mut d = readings(1_000_000);
        d.env.set("SP_UNSENT_HELD", "1");
        d.env.set("SP_UNSENT_HELD_NAMES", "sp-g7807c");
        let report = render(&d);
        let hel = report.split("### The Hel").nth(1).unwrap();
        let hel = hel.split("### The gate").next().unwrap();
        let row = hel.lines().find(|l| l.contains("held by a manual hold"));
        assert_eq!(
            row.map(|r| r.split_whitespace().skip(5).collect::<Vec<_>>()),
            Some(vec!["1", "sp-g7807c"])
        );
    }
}
