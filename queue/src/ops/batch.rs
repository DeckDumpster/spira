//! The queue.forge open batch: eject, abandon, open-batch (DESIGN.md §2.2).

use std::fs;
use std::path::Path;

use lifecycle::reason::ReturnedReason;
use spira_config::fact_kind;
use spira_store::lc_call::REFUSED;

use super::{
    actor, converge_orphans, idents, landing_log, lc_abandon, lc_eject_member, owner_refused,
    read_text, repo_path, require_lc, resolve, statute_gate, take_lock, title_line, Ctx, World,
    FAIL, OK, USAGE,
};
use crate::cli::Text;
use crate::ident::bounded_text;
use crate::model::{EjectCause, LandMode, Member};
use crate::ports::{ref_branch, Arm, RepoCtx};
use crate::records::{self, one_line, write_atomic, Kv};

/// A hand eject's walk on spira-lc: Deliver first when the row is still CERTIFIED or SUBMITTED (a requeue of a member delivered from SUBMITTED lands there; Returned is
/// legal only from IN_DELIVERY), then Returned{batch-ejected} -> REWORK; a row already in REWORK is the target state, not a refusal. The refusal is
/// reported here and handed back: an eject that leaves the row where it was must exit non-zero.
#[allow(clippy::result_unit_err)]
pub fn lc_return(w: &World, id: &str, red: bool) -> Result<(), ()> {
    try_return(w, id, red).map_err(|why| report_unreturned(w, id, &why))
}

fn report_unreturned(w: &World, id: &str, why: &str) {
    w.err(format!(
        "queue eject: spira-lc: {id}: {why} — not returned to REWORK on spira-lc"
    ))
}

/// [`lc_return`] that reports nothing: the refusal, for a caller that will try again.
pub fn try_return(w: &World, id: &str, red: bool) -> Result<(), String> {
    let cause = if red {
        EjectCause::EjectRed
    } else {
        EjectCause::Eject
    };
    return_as(w, id, returned_reason(cause))
}

fn returned_reason(cause: EjectCause) -> ReturnedReason {
    match cause {
        EjectCause::Eject => ReturnedReason::BatchEjected,
        EjectCause::EjectRed => ReturnedReason::BatchEjectedRed,
        EjectCause::Conflict => ReturnedReason::BatchConflict,
    }
}

fn return_as(w: &World, id: &str, reason: ReturnedReason) -> Result<(), String> {
    let Some((mut state, version)) = w.lc.bead_state(id) else {
        return Err("no lifecycle row".into());
    };
    let Ok(mut v) = version.trim().parse::<u64>() else {
        return Err(format!("unreadable version {version:?}"));
    };
    if state == "REWORK" {
        return Ok(());
    }
    let who = "queue";
    if state == "CERTIFIED" || state == "SUBMITTED" {
        if let Err((rc, e)) =
            w.lc.bead_event(id, &state, &v.to_string(), who, "\"Deliver\"")
        {
            return Err(format!("Deliver refused (rc={rc}): {e}"));
        }
        state = "IN_DELIVERY".into();
        v += 1;
    }
    if state != "IN_DELIVERY" {
        return Err(format!(
            "in state {state}, not SUBMITTED, CERTIFIED or IN_DELIVERY"
        ));
    }
    let reason = reason.as_str();
    if let Err((rc, e)) = w.lc.bead_event(
        id,
        &state,
        &v.to_string(),
        who,
        &format!("{{\"Returned\":{{\"reason\":\"{reason}\"}}}}"),
    ) {
        return Err(format!("Returned refused (rc={rc}): {e}"));
    }
    Ok(())
}

/// Records why `tip` does not merge onto the landing ref, before the row moves, so no claim finds
/// it returned and unexplained. Returns the sentence naming the base and the conflicting paths.
/// Err moves nothing: a tip that merges, or one git cannot judge, is not withdrawn.
fn record_conflict(
    w: &World,
    c: &RepoCtx,
    path: &Path,
    id: &str,
    tip: &str,
    reason: &str,
) -> Result<String, String> {
    let landref = c.landref.as_deref().ok_or("no landing ref resolves")?;
    let base = w
        .git
        .rev_parse(path, landref)
        .ok_or_else(|| format!("{landref} cannot be read"))?;
    let paths = w
        .git
        .base_conflict_paths(path, &base, tip)
        .ok_or_else(|| format!("tip {tip} merges onto {landref} ({base}), or git cannot say"))?;
    let what = format!(
        "Tip {tip} does not merge onto {landref} ({base}), in {}. The base moved: rebase onto {landref}.",
        paths.join(", ")
    );
    w.lc.fact(
        id,
        fact_kind::SEND_BACK,
        "queue",
        &spira_config::send_back::encode(tip, &format!("{reason}\n\n{what}")),
    )
    .map_err(|(rc, e)| format!("its send-back fact was not recorded (rc={rc}): {e}"))?;
    Ok(what)
}

#[allow(clippy::too_many_arguments)]
pub fn eject(
    w: &World,
    id: &str,
    repo: Option<&str>,
    reason: &Text,
    suites: &str,
    red: bool,
    harness_fault: bool,
    conflict: bool,
    dry_run: bool,
) -> i32 {
    let reason = match read_text(w, reason) {
        Ok(r) => r,
        Err(e) => {
            w.err(format!("queue eject: cannot read the reason: {e}"));
            return USAGE;
        }
    };
    let reason = match statute_gate(w, "eject", &reason) {
        Ok(Some(line)) => format!("{reason}\n\n{line}"),
        Ok(None) => reason,
        Err(rc) => return rc,
    };
    let Ok(c) = resolve(w, "eject", repo) else {
        return FAIL;
    };
    let Ok(path) = repo_path(w, "eject", &c) else {
        return FAIL;
    };
    if idents(w, "eject", &[("bead id", id), ("repo", &c.r.name)]).is_err() {
        return FAIL;
    }
    // --suites is a comma-separated list (queue.sh's contract, and what recertification
    // reads back): each name is an identifier, the commas are not.
    if !suites.is_empty()
        && suites
            .split(',')
            .try_for_each(|s| idents(w, "eject", &[("suite", s)]))
            .is_err()
    {
        return FAIL;
    }
    let actor = actor(w);
    let cause = EjectCause::decide(red, harness_fault, suites);
    if !dry_run && require_lc(w, "eject").is_err() {
        return FAIL;
    }
    let _g = match take_lock(w, "eject", &c, "") {
        Ok(g) => g,
        // A busy lock keeps its own exit (LOCK_BUSY), so a caller retries on the code.
        Err(rc) => return rc,
    };

    let open = match super::forge_batch::read(w, &c) {
        Ok(o) => o,
        Err(e) => {
            w.err(format!("queue eject: cannot tell whether {} has an open batch: {e} — refused, nothing changed", c.r.name));
            return FAIL;
        }
    };
    let kv = open.as_ref().map(|o| o.kv.clone());
    let members = kv.as_ref().map(Kv::members).unwrap_or_default();
    let pr = kv
        .as_ref()
        .and_then(|k| k.get_first("pr"))
        .unwrap_or("")
        .to_string();
    let batch_id = kv
        .as_ref()
        .and_then(|k| k.get_first("batch_id"))
        .unwrap_or("")
        .to_string();
    let hit = members.iter().find(|m| m.id == id).cloned();
    let survivors: Vec<Member> = members.iter().filter(|m| m.id != id).cloned().collect();

    if hit.is_some() {
        let owner = kv.as_ref().and_then(|k| k.get("owner")).unwrap_or("");
        if owner_refused(w, owner, &actor, "queue eject") {
            return FAIL;
        }
    }

    let Some(hit) = hit else {
        match super::round::live_records(w, &c) {
            Ok(rounds) => {
                if let Some(r) = rounds
                    .iter()
                    .find(|r| r.members().iter().any(|m| m.id == id))
                {
                    let held = r.get_first("batch_id").unwrap_or("");
                    w.err(format!("queue eject: {id} is a member of open round {held} for {}; a round member is ejected with: queue round eject {held} {id} {} --by <actor> --reason <text> (add --red --suites <csv> for a judged red) — nothing changed", c.r.name, c.r.name));
                    return FAIL;
                }
            }
            Err(e) => {
                w.err(format!("queue eject: cannot tell whether a round holds {id}: {e} — refused, nothing changed"));
                return FAIL;
            }
        }
        // Not batched: a CERTIFIED or SUBMITTED bead is withdrawn the way a reopen withdraws it.
        let st = w.lc.bead_row(id);
        if !matches!(
            st.as_ref().map(|s| s.state.as_str()),
            Some("CERTIFIED" | "SUBMITTED")
        ) {
            w.err(format!("queue eject: {id} is not a member of the open batch for {} and is not CERTIFIED or SUBMITTED", c.r.name));
            let ids: Vec<&str> = members.iter().map(|m| m.id.as_str()).collect();
            w.err(format!(
                "batch members: {}",
                if ids.is_empty() {
                    "<none>".to_string()
                } else {
                    ids.join(" ")
                }
            ));
            return FAIL;
        }
        // A batch member's conflict is the batch's eject: only this path withdraws as a conflict.
        let cause = if conflict {
            if st.as_ref().map(|s| s.state.as_str()) != Some("CERTIFIED") {
                w.err(format!("queue eject: {id} is not CERTIFIED — only a certified branch is withdrawn as a conflict; nothing changed"));
                return FAIL;
            }
            EjectCause::Conflict
        } else {
            cause
        };
        if dry_run {
            let state = st.as_ref().map(|s| s.state.clone()).unwrap_or_default();
            let tip = st.and_then(|s| s.tip).unwrap_or_default();
            w.out(format!(
                "dry-run: {id} is {state} but not yet batched for {} (tip={tip})",
                c.r.name
            ));
            w.out(format!("dry-run: would reopen bead {id}, return it to REWORK on spira-lc and clear assignee"));
            w.out(format!("dry-run: would record cause {}", cause.as_str()));
            w.out(format!("dry-run: would post comment to {id}"));
            return bead_resolves(w, id);
        }
        let tip = st.as_ref().and_then(|s| s.tip.clone()).unwrap_or_default();
        let forced = gate::forced::forced(
            suites,
            w.git.file_at(&path, &tip, gate::def::PATH).as_deref(),
        );
        let suites = forced.as_str();
        let conflicted = match cause {
            EjectCause::Conflict => match record_conflict(w, &c.r, &path, id, &tip, &reason) {
                Ok(what) => Some(what),
                Err(why) => {
                    w.err(format!("queue eject: {id}: {why} — nothing changed"));
                    return FAIL;
                }
            },
            _ => None,
        };
        let reopened = w.lib.bead_reopen(id, cause.as_str(), suites);
        if !reopened {
            w.err(format!(
                "queue eject: bead_reopen did not complete for {id} (cause {}); deciding on the lifecycle row",
                cause.as_str()
            ));
        }
        let returned = return_as(w, id, returned_reason(cause))
            .map_err(|why| report_unreturned(w, id, &why))
            .is_ok();
        let mut comment = format!(
            "Ejected while certified but not yet batched in {}.",
            c.r.name
        );
        if !reason.is_empty() {
            comment.push_str(&format!("\n\n{reason}"));
        }
        if let Some(what) = &conflicted {
            comment.push_str(&format!("\n\n{what}"));
        }
        comment
            .push_str("\n\nWithdrawn from the queue. Recertify the branch before it can rejoin.");
        if !suites.is_empty() {
            comment.push_str(&format!(
                "\n\nThe resubmit is held to proving these failing checks: {suites}"
            ));
        }
        w.lib.comment(id, &comment);
        if !returned {
            return FAIL;
        }
        w.out(format!(
            "queue eject: ejected {id} (certified, not yet batched) for {} (withdrawn); lifecycle row reads REWORK",
            c.r.name
        ));
        return OK;
    };

    if dry_run {
        w.out(format!(
            "dry-run: {id} is in the open batch for {} (tip={})",
            c.r.name, hit.tip
        ));
        w.out(format!("dry-run: would record cause {}", cause.as_str()));
        w.out(format!(
            "dry-run: would return bead {id} to spira-lc via a Returned event"
        ));
        w.out(format!("dry-run: would post comment to {id}"));
        w.out(format!("dry-run: would close PR {pr}"));
        if !survivors.is_empty() {
            let s: Vec<&str> = survivors.iter().map(|m| m.id.as_str()).collect();
            w.out(format!("dry-run: would requeue survivors: {}", s.join(" ")));
        }
        return bead_resolves(w, id);
    }

    let why = if reason.is_empty() {
        "ejected".to_string()
    } else {
        reason.clone()
    };
    // Asked before any write of this verb's own, so a refusal leaves everything as it was.
    let answer = (!batch_id.is_empty())
        .then(|| lc_eject_member(w, &batch_id, id, "queue", &bounded_text(&why)));
    if let Some(Err((REFUSED, out))) = &answer {
        w.err(format!(
            "queue eject: spira-lc eject-member refused for {id} (rc={REFUSED}): {out}"
        ));
        w.err(format!(
            "queue eject: {id} stays in {} batch {batch_id} — nothing changed",
            c.r.name
        ));
        return FAIL;
    }
    // The cause row spira-claim classifies: eject (harness) or eject-red (judged). §8 D1.
    // `bead_reopen` carries the suites a recertification must force.
    w.lib.cause_event(id, cause.as_str());
    let mut failed = false;
    for m in &survivors {
        let _ = super::round::forget_batch_red(&c, &m.id, &m.tip);
    }
    if cause == EjectCause::EjectRed {
        if let Err(e) = super::round::record_batch_red(&c, &hit.id, &hit.tip) {
            w.err(format!("queue eject: cannot bar {id}'s red tip: {e}"));
        }
    }
    w.lib.release_claim(id);
    match answer {
        Some(Ok(())) => w.out(format!("queue eject: {id} ejected on spira-lc")),
        Some(Err((rc, out))) => {
            failed = true;
            w.err(format!(
                "queue eject: spira-lc eject-member refused for {id} (rc={rc}): {out}"
            ));
        }
        None => {}
    }
    // eject-member requeues the member, so the walk to REWORK must follow it: done
    // first, the requeue would undo it and the next cut would re-batch the bead.
    if !harness_fault || batch_id.is_empty() {
        failed |= lc_return(w, id, cause == EjectCause::EjectRed).is_err();
    }
    let mut comment = format!("Ejected from open batch in {}.", c.r.name);
    if !reason.is_empty() {
        comment.push_str(&format!("\n\n{reason}"));
    }
    comment.push_str("\n\nFix the failing issue and re-certify before rejoining the queue.");
    w.lib.comment(id, &comment);
    if !reason.is_empty() {
        if let Err((rc, e)) = w.lc.fact(
            id,
            fact_kind::SEND_BACK,
            "queue",
            &spira_config::send_back::encode(&hit.tip, &reason),
        ) {
            w.err(format!("queue eject: {id} is ejected, but its send-back fact was not recorded (rc={rc}): {e}"));
        }
    }

    // The PR is closed and no rebuilt one is opened: the batch row must not outlive it, or its
    // members stay IN_DELIVERY behind a PR that is gone, or an emptied batch stays OPEN.
    let mut abandoned = false;
    if !batch_id.is_empty() {
        let r = bounded_text(&format!(
            "{id} ejected; the batch PR is closed and not rebuilt"
        ));
        match lc_abandon(w, &batch_id, "queue", &r) {
            Ok(()) => {
                abandoned = true;
                w.out(format!(
                    "queue eject: {batch_id} abandoned on spira-lc (survivors requeued)"
                ));
                super::round::retire_menders(w, &c, &batch_id, &format!("{id} ejected"));
            }
            Err((rc, out)) => {
                failed = true;
                w.err(format!(
                    "queue eject: spira-lc abandon-batch refused for {batch_id} (rc={rc}): {out}"
                ));
            }
        }
    }
    let requeued: Vec<String> = survivors
        .iter()
        .map(|m| report_requeued(w, "eject", &m.id, "", abandoned))
        .collect();
    if failed {
        converge_orphans(w);
    }
    let branch = kv
        .as_ref()
        .and_then(|k| k.get_first("branch"))
        .unwrap_or("")
        .to_string();
    if !branch.is_empty() && idents(w, "eject", &[("branch", &branch)]).is_ok() {
        w.lib.cancel_runs(&c.s.forge, &path, &branch);
    }
    if !pr.is_empty() && idents(w, "eject", &[("pr", &pr)]).is_ok() {
        w.forge.pr_close(&c.s.forge, &path, &pr);
    }
    if let Some(o) = &open {
        if let Err(e) = o.remove(w, &c, "ejected") {
            failed = true;
            w.err(format!(
                "queue eject: the batch record ({}) could not be closed: {e}",
                o.place()
            ));
        }
    }

    let surv = if requeued.is_empty() {
        "<none>".to_string()
    } else {
        requeued.join(" ")
    };
    let mut body = format!("{id} ejected from PR {pr} by {actor}.");
    if !reason.is_empty() {
        body.push_str(&format!(" Reason: {reason}"));
    }
    let heading = if abandoned || requeued.is_empty() {
        "Survivors requeued to the merge queue"
    } else {
        "Survivors not requeued (abandon-batch did not complete)"
    };
    body.push_str(&format!("\n{heading}: {surv}"));
    w.lib.notify(
        &c.s.mailbox,
        &c.r.name,
        &format!("{id} ejected (queue eject)"),
        &body,
    );
    if failed {
        w.err(format!("queue eject: {id} left the {} batch record but spira-lc did not take every write — see above", c.r.name));
        return FAIL;
    }
    w.out(format!(
        "queue eject: ejected {id} from {} batch {batch_id}; {} member(s) remain",
        c.r.name,
        survivors.len()
    ));
    OK
}

/// A cut that answered "cannot tell" may have written the batch row: look before retrying, so a
/// deadline neither strands BATCHED members behind no PR nor cuts the same batch twice.
#[allow(clippy::too_many_arguments)]
pub(super) fn cut_settled(
    w: &World,
    id: &str,
    repo: &str,
    head: &str,
    base: &str,
    members: &str,
    actor: &str,
    round: Option<&Kv>,
) -> Result<String, (i32, String)> {
    let mut last = Err((2, "no attempt".to_string()));
    for attempt in 0..3u32 {
        if attempt > 0 {
            w.clock.sleep(u64::from(attempt));
            if let Some((_, version)) = w.lc.batch_state(id) {
                return Ok(version);
            }
        }
        last = w.lc.cut(id, repo, head, base, members, actor, round);
        if !matches!(&last, Err((2, _))) {
            return last;
        }
    }
    if let Some((_, version)) = w.lc.batch_state(id) {
        return Ok(version);
    }
    last
}

fn bead_resolves(w: &World, id: &str) -> i32 {
    match w.bd.show(&[id.to_string()]) {
        Ok(rows) if !rows.is_empty() => OK,
        _ => {
            w.err(format!("dry-run: ERROR: cannot resolve bead {id}"));
            FAIL
        }
    }
}

pub fn abandon(w: &World, repo: Option<&str>, reason: &Text, dry_run: bool) -> i32 {
    let reason = read_text(w, reason).unwrap_or_default();
    if reason.is_empty() {
        w.err("queue abandon: --reason is required — pass --reason \"<why>\" so the abandon is auditable");
        return USAGE;
    }
    let actor = actor(w);
    let Ok(c) = resolve(w, "abandon", repo) else {
        return FAIL;
    };
    let Ok(path) = repo_path(w, "abandon", &c) else {
        return FAIL;
    };
    if !dry_run && require_lc(w, "abandon").is_err() {
        return FAIL;
    }
    let _g = match take_lock(w, "abandon", &c, "") {
        Ok(g) => g,
        // A busy lock keeps its own exit (LOCK_BUSY), so a caller retries on the code.
        Err(rc) => return rc,
    };
    abandon_locked(w, &c, &path, &reason, &actor, dry_run, "abandon")
}

/// Reports where a member's row stands now that its batch let it go, and returns its
/// `id:STATE` token. The state is read, never assumed: a requeue has more than one target.
/// Only an `applied` abandon may be said to have moved the row.
fn report_requeued(w: &World, verb: &str, id: &str, colon: &str, applied: bool) -> String {
    match w.lc.bead_row(id) {
        Some(r) => {
            w.out(if applied {
                format!("queue {verb}: {id}{colon} returned to {}", r.state)
            } else {
                format!(
                    "queue {verb}: {id}{colon} reads {} (abandon-batch did not complete)",
                    r.state
                )
            });
            format!("{id}:{}", r.state)
        }
        None => {
            w.out(format!(
                "queue {verb}: {id}: state unknown (spira-lc could not say)"
            ));
            format!("{id}:UNKNOWN")
        }
    }
}

/// The abandon itself, with the repo's queue lock already held by the caller.
fn abandon_locked(
    w: &World,
    c: &super::Ctx,
    path: &std::path::Path,
    reason: &str,
    actor: &str,
    dry_run: bool,
    label: &str,
) -> i32 {
    let open = match super::forge_batch::read(w, c) {
        Ok(Some(o)) => o,
        Ok(None) => {
            w.err(format!("queue {label}: no open batch for {}", c.r.name));
            return FAIL;
        }
        Err(e) => {
            w.err(format!("queue {label}: cannot tell whether {} has an open batch: {e} — refused, nothing changed", c.r.name));
            return FAIL;
        }
    };
    let kv = open.kv.clone();
    if owner_refused(
        w,
        kv.get("owner").unwrap_or(""),
        actor,
        &format!("queue {label}"),
    ) {
        return FAIL;
    }
    let pr = kv.get_first("pr").unwrap_or("").to_string();
    let branch = kv.get_first("branch").unwrap_or("").to_string();
    let batch_id = kv.get_first("batch_id").unwrap_or("").to_string();
    if !pr.is_empty()
        && idents(w, label, &[("pr", &pr)]).is_ok()
        && w.forge
            .pr_state(&c.s.forge, path, &pr)
            .as_deref()
            .map(str::trim)
            == Some("merged")
    {
        w.err(format!("queue {label}: refused — PR {pr} is already merged; its batch lands through verdict, not abandon"));
        return FAIL;
    }
    let members = kv.members();
    for m in &members {
        let _ = super::round::forget_batch_red(c, &m.id, &m.tip);
    }
    let stamp = w.clock.stamp();
    let archive = format!("closed-pr{pr}-{stamp}");
    let reason_clean = one_line(reason);

    // A member already returned to REWORK is a verdict an abandon never overturns.
    let kept = |id: &str| -> Option<String> {
        w.lc.bead_row(id).map(|r| r.state).filter(|s| s == "REWORK")
    };

    if dry_run {
        w.out(format!("dry-run: would close PR {pr} for {}", c.r.name));
        let mut audit = Vec::new();
        for m in &members {
            match kept(&m.id) {
                Some(st) => {
                    w.out(format!("dry-run: {}: leave alone ({st})", m.id));
                    audit.push(format!("{}:{st}", m.id));
                }
                None => {
                    w.out(format!("dry-run: {}: requeue at {}", m.id, m.tip));
                    audit.push(format!("{}:REQUEUED", m.id));
                }
            }
        }
        let audit = if audit.is_empty() {
            "<none>".to_string()
        } else {
            audit.join(",")
        };
        w.out(format!(
            "dry-run: would cancel non-completed Gate run(s) for branch {branch}"
        ));
        match &open.at {
            super::forge_batch::At::File(_) => w.out(format!(
                "dry-run: archive path: {}",
                c.queue_file(&archive).display()
            )),
            super::forge_batch::At::Store(id) => {
                w.out(format!("dry-run: would end batch record {id}"))
            }
        }
        w.out(format!(
            "dry-run: audit line (landing.log): QUEUE ABANDON {} repo={} pr={pr} actor={actor} members={audit} reason={reason_clean}",
            w.clock.now(),
            c.r.name
        ));
        return OK;
    }

    // Read before the abandon: afterwards a REWORK may be the requeue's own doing.
    let left: Vec<Option<String>> = members.iter().map(|m| kept(&m.id)).collect();

    let mut abandoned = false;
    if !batch_id.is_empty() {
        let r = bounded_text(reason);
        match lc_abandon(w, &batch_id, "queue", &r) {
            Ok(()) => {
                abandoned = true;
                w.out(format!("queue {label}: {batch_id} abandoned on spira-lc"));
                super::round::retire_menders(w, c, &batch_id, &r);
            }
            Err((rc, out)) => w.err(format!(
                "queue {label}: spira-lc abandon-batch refused for {batch_id} (rc={rc}): {out}"
            )),
        }
    }
    if !branch.is_empty() && idents(w, label, &[("branch", &branch)]).is_ok() {
        w.lib.cancel_runs(&c.s.forge, path, &branch);
    }
    if !pr.is_empty() && idents(w, label, &[("pr", &pr)]).is_ok() {
        w.forge.pr_comment(
            &c.s.forge,
            path,
            &pr,
            &bounded_text(&format!("Batch abandoned. Reason: {reason}")),
        );
        w.forge.pr_close(&c.s.forge, path, &pr);
    }
    let mut audit = Vec::new();
    for (m, left) in members.iter().zip(left) {
        match left {
            Some(st) => {
                w.out(format!("queue {label}: {}: left as {st}", m.id));
                audit.push(format!("{}:{st}", m.id));
            }
            None => audit.push(report_requeued(w, label, &m.id, ":", abandoned)),
        }
    }
    let audit = if audit.is_empty() {
        "<none>".to_string()
    } else {
        audit.join(",")
    };

    // The archive keeps who and why, in the file itself.
    let mut archived = kv.clone();
    archived.push("reason", &reason_clean);
    archived.push("actor", actor);
    if let Err(e) = open.archive(w, c, &archived, &archive, "abandoned") {
        w.err(format!("queue {label}: failed to archive open record: {e}"));
        return FAIL;
    }
    landing_log(
        &c.s.run,
        &format!(
            "QUEUE ABANDON {} repo={} pr={pr} actor={actor} members={audit} reason={reason_clean}",
            w.clock.now(),
            c.r.name
        ),
    );
    w.lib.event(
        "queue.abandoned",
        &format!("abandoned PR {pr} for {} (actor={actor})", c.r.name),
        &format!("members={audit} reason={reason_clean}"),
    );
    w.lib.notify(
        &c.s.mailbox,
        &c.r.name,
        "batch abandoned (queue abandon)",
        &format!("PR {pr} abandoned by {actor}. Reason: {reason_clean}\nMembers: {audit}"),
    );
    w.out(format!(
        "queue {label}: PR {pr} closed, batch abandoned for {}",
        c.r.name
    ));
    OK
}

/// The first unfinished prerequisite in `row`'s recorded stack, transitively, that is held,
/// ejected or batch-red at its current tip, or whose row cannot be read; its dependent would carry
/// that prerequisite's commits into a batch.
fn barred_prereq(w: &World, c: &Ctx, row: &crate::model::LcBeadRow) -> Option<String> {
    let mut seen = std::collections::HashSet::new();
    let mut todo: Vec<String> = row.stack.keys().cloned().collect();
    while let Some(p) = todo.pop() {
        if !seen.insert(p.clone()) {
            continue;
        }
        let Some(pr) = w.lc.bead_row(&p) else {
            return Some(p);
        };
        let state = lifecycle::bead::BeadState::from_str(&pr.state);
        if spira_config::edges::blocker_finished(state, None) {
            continue;
        }
        let tip = pr.tip.as_deref().filter(|t| !t.is_empty());
        if !pr.holds.is_empty()
            || (pr.ejected_red_tip.is_some() && pr.ejected_red_tip == pr.tip)
            || tip.is_some_and(|t| super::round::batch_red_at(c, &p, t))
        {
            return Some(p);
        }
        todo.extend(pr.stack.into_keys());
    }
    None
}

fn row_certifies_nothing(row: &crate::model::LcBeadRow) -> bool {
    lifecycle::bead::BeadState::from_str(&row.state)
        .is_some_and(|s| lifecycle::bead::certifies_nothing(s, row.reason.as_deref()))
}

/// What `batch open` (and its alias `open-batch`) is asked to open.
#[derive(Debug, Clone, Copy)]
pub struct OpenArgs<'a> {
    pub repo: Option<&'a str>,
    /// `id`, `id:tip` or `id@tip`, comma- or space-separated; empty: the ranked pool.
    pub members: &'a Text,
    pub skip_pregate: bool,
    pub dry_run: bool,
    /// `--replace`, with its reason.
    pub replace: Option<&'a Text>,
    /// A head the caller already assembled and proved from exactly these members; the queue
    /// assembles one itself when it is absent.
    pub head: Option<&'a str>,
    /// The PR body; the queue writes its own when it is `Text::None`.
    pub body: &'a Text,
    /// The batch id; `<repo>-<stamp>` when absent.
    pub name: Option<&'a str>,
    /// The holder's token on `locks/round/<repo>/<name>`.
    pub lease_token: Option<&'a str>,
    /// Who the batch belongs to (its `owner`): `batcher` when the batcher opens it; the acting
    /// identity when absent.
    pub owner: Option<&'a str>,
}

/// `batch open`. With the batch machine on the control store, in four steps, each leaving the
/// record in the phase it reached, so a crash never leaves a PR the store has no record of:
/// the batch record is written with `forge.phase = opening` and its branch; the branch is pushed
/// and the PR created; the record moves to `open` with the PR's number, compared on `opening`;
/// auto-merge is armed and the record moves to `armed`. A record left `opening` is `batch
/// sweep`'s to adopt or release.
pub fn open_batch(w: &World, a: &OpenArgs) -> i32 {
    let OpenArgs {
        repo,
        members: members_arg,
        dry_run,
        replace,
        ..
    } = *a;
    let replace_reason = match replace {
        None => None,
        Some(t) => {
            let r = read_text(w, t).unwrap_or_default();
            if r.trim().is_empty() {
                w.err("queue open-batch: --replace requires --reason \"<why>\" so the abandon is auditable");
                return USAGE;
            }
            Some(r)
        }
    };
    let members_arg = match read_text(w, members_arg) {
        Ok(m) => m,
        Err(e) => {
            w.err(format!("queue open-batch: cannot read the members: {e}"));
            return USAGE;
        }
    };
    let actor = a
        .owner
        .map(str::to_string)
        .or_else(|| w.var("SPIRA_QUEUE_ACTOR"))
        .unwrap_or_else(|| "operator".into());
    let Ok(c) = resolve(w, "open-batch", repo) else {
        return FAIL;
    };
    let Ok(path) = repo_path(w, "open-batch", &c) else {
        return FAIL;
    };
    let name = c.r.name.clone();
    if c.r.mode != LandMode::Queue {
        w.err(format!(
            "queue open-batch: repo is not in queue mode (mode={})",
            c.r.mode.as_str()
        ));
        return FAIL;
    }
    if !dry_run && require_lc(w, "open-batch").is_err() {
        return FAIL;
    }
    // The batcher holds the repo's lock for its whole cut and says so.
    let lock = match super::lock_held_by_caller(w) {
        true => Ok(None),
        false => take_lock(w, "open-batch", &c, ""),
    };
    let _g = match lock {
        Ok(g) => g,
        Err(rc) => return rc,
    };
    let store = super::forge_batch::on_store(w);
    if a.lease_token.is_some() && !store {
        w.err("queue open-batch: --lease-token names a lease on the control store, and the batch machine is not on it — refused, nothing changed");
        return FAIL;
    }
    if let (true, Some(id)) = (store, a.name) {
        if super::lease::lease_guard(w, "open-batch", &name, id, a.lease_token).is_err() {
            return FAIL;
        }
    }
    let read_open = || match super::forge_batch::read(w, &c) {
        Ok(o) => Ok(o),
        Err(e) => {
            w.err(format!("queue open-batch: cannot tell whether {name} has an open batch: {e} — refused, nothing changed"));
            Err(FAIL)
        }
    };
    let Ok(mut open) = read_open() else {
        return FAIL;
    };
    if open.is_some() && replace_reason.is_some() && !dry_run {
        let r = replace_reason.as_deref().unwrap_or_default();
        if abandon_locked(w, &c, &path, r, &actor, false, "open-batch --replace") != OK {
            return FAIL;
        }
        let Ok(now) = read_open() else {
            return FAIL;
        };
        open = now;
    }
    if open.is_some() && !(dry_run && replace_reason.is_some()) {
        let owner = open
            .as_ref()
            .and_then(|o| o.kv.get("owner").map(String::from))
            .unwrap_or_default();
        let owner = if owner.is_empty() {
            "batcher".into()
        } else {
            owner
        };
        w.err(format!("queue open-batch: a batch is already open for {name} (owner={owner}) — abandon it first (queue abandon) or pass --replace --reason"));
        return FAIL;
    }
    if !(dry_run && replace_reason.is_some()) {
        if let Some((pr, br)) = w
            .forge
            .queue_prs(&c.s.forge, &path)
            .and_then(|v| v.into_iter().next())
        {
            w.err(format!("queue open-batch: {name} already has open batch PR {pr} ({br}) on the forge — nothing cut; abandon it first (queue abandon) or pass --replace --reason"));
            return FAIL;
        }
    }
    if let Some(until) = records::read_kv(&c.queue_file("capacity-backoff"))
        .ok()
        .flatten()
        .and_then(|k| k.get("until").and_then(|u| u.trim().parse::<u64>().ok()))
    {
        let now = w.clock.now();
        if until > now && !dry_run {
            w.out(format!("queue open-batch: no cut — {name} is waiting on capacity (a capacity failure closed its last batch); {}s of backoff remain", until - now));
            return FAIL;
        }
    }
    let Some(base) = c.r.landref.clone() else {
        w.err(format!(
            "queue open-batch: cannot resolve landing ref for {name}"
        ));
        return FAIL;
    };
    let Some(base_sha) = w.git.rev_parse(&path, &base) else {
        w.err(format!("queue open-batch: cannot resolve {base}"));
        return FAIL;
    };
    let branches = w.git.branches(&path, "refs/heads/spira/");
    let certs = super::helpers::certified_rows(w.lc, &branches);
    let submitted_rows = w.lc.polled_rows("SUBMITTED").unwrap_or_default();
    let submitted = super::helpers::rows_with_branch(&submitted_rows, &branches);
    let mut skips: Vec<String> = Vec::new();
    let mut cands: Vec<(String, String)> = Vec::new();
    if !members_arg.trim().is_empty() {
        for spec in members_arg
            .split(|ch: char| ch == ',' || ch.is_whitespace())
            .filter(|s| !s.is_empty())
        {
            let (mid, pin) = match spec.split_once(['@', ':']) {
                Some((m, t)) => (m, Some(t)),
                None => (spec, None),
            };
            match certs
                .iter()
                .chain(submitted.iter())
                .find(|(i, _, _)| i == mid)
            {
                Some((_, t, _)) if pin.is_some_and(|p| p != t) => skips.push(format!(
                    "{mid}: named at {}, but its tip is {t} — not admitted",
                    pin.unwrap_or_default()
                )),
                Some((i, t, _)) => cands.push((i.clone(), t.clone())),
                None => skips.push(format!("{mid}: not CERTIFIED")),
            }
        }
    } else {
        let express: std::collections::HashSet<String> = match w.lc.express_ids() {
            Ok(ids) => ids.into_iter().collect(),
            Err(e) => {
                eprintln!("queue: express set unreadable ({e}) -- ranking without it");
                Default::default()
            }
        };
        // Provisional members rank after every certified one, so the cap drops them first.
        let marked: Vec<_> = submitted_rows
            .iter()
            .filter(|r| row_certifies_nothing(r))
            .cloned()
            .collect();
        let unjudged = super::helpers::rows_with_branch(&marked, &branches);
        for group in [&certs, &unjudged] {
            if group.is_empty() {
                continue;
            }
            let ids: Vec<String> = group.iter().map(|(i, _, _)| i.clone()).collect();
            let prio =
                w.bd.show(&ids)
                    .ok()
                    .map(|rows| rows_json(&rows))
                    .unwrap_or_else(|| "[]".into());
            let rows: String = group.iter().fold(String::new(), |mut acc, (i, t, e)| {
                acc.push_str(&format!("{i} {t} {e}\n"));
                acc
            });
            cands.extend(w.lib.sort_rows(&express, &prio, &rows));
        }
    }

    // Admission: the member's lifecycle row, read fresh, is CERTIFIED — its own gate has passed — or
    // SUBMITTED and marked as certifying nothing at this tip, which the batch PR's CI judges. Any
    // other SUBMITTED member waits for its gate. Never bd's status (design §3.4, sp-mve9i: bd status is inert for work beads, and
    // the work verbs never move it). A row the machine cannot read is not admitted
    // (DESIGN.md §8 D8).
    let mut admitted = Vec::new();
    let mut provisional_ids: Vec<String> = Vec::new();
    for (id, tip) in cands {
        let Some(r) = w.lc.bead_row(&id) else {
            skips.push(format!(
                "{id}: no lifecycle row (spira-lc could not say) — not admitted"
            ));
            continue;
        };
        let provisional = row_certifies_nothing(&r) && r.tip.as_deref() == Some(tip.as_str());
        if r.state == "SUBMITTED" && !provisional {
            skips.push(format!(
                "{id}: SUBMITTED — its gate has not passed at {tip}; not admitted"
            ));
        } else if r.state != "CERTIFIED" && !provisional {
            skips.push(format!(
                "{id}: lifecycle state={} (no longer CERTIFIED) — not admitted",
                r.state
            ));
        } else if super::round::batch_red_at(&c, &id, &tip) {
            skips.push(format!(
                "{id}: {tip} already went red in a batch — not admitted until the tip changes"
            ));
        } else if !r.holds.is_empty() {
            skips.push(format!("{id}: held ({}) — not admitted", r.holds.join(",")));
        } else if let Some(p) = barred_prereq(w, &c, &r) {
            skips.push(format!("{id}: stacked on held {p} — not admitted"));
        } else if let Some(why) = super::review_gate::why(&c, &path, &id, &tip) {
            skips.push(why);
        } else {
            if provisional {
                provisional_ids.push(id.clone());
            }
            admitted.push((id, tip));
        }
    }
    super::stage::refuse_over_cap(&mut admitted, &mut skips, |(id, _)| id);

    if let Some(given) = a.head {
        // The caller's head carries every member it names: one left out is a head that is not
        // the batch's, so nothing is cut.
        // With the `no cut` line, so the reasons reach the log it does.
        for s in &skips {
            w.err(format!("queue open-batch: skip — {s}"));
        }
        if !skips.is_empty() || admitted.is_empty() {
            w.err(format!("queue open-batch: no cut — {given} is the head of every member named, and {} of them {} not admitted for {name}", skips.len().max(1), if skips.len() > 1 { "were" } else { "was" }));
            return FAIL;
        }
        let Some(head) = w.git.rev_parse(&path, given) else {
            w.err(format!(
                "queue open-batch: cannot resolve the head {given} — nothing cut"
            ));
            return FAIL;
        };
        let members: Vec<Member> = admitted
            .into_iter()
            .map(|(id, tip)| Member { id, tip })
            .collect();
        return publish(
            w,
            &c,
            &path,
            a,
            &members,
            &provisional_ids,
            &head,
            None,
            &base_sha,
            &actor,
            &[],
        );
    }
    let wt =
        c.s.run
            .join("worktree")
            .join(format!(".open-batch-{name}-{}", w.env.pid()));
    w.git.worktree_prune(&path);
    if let Some(p) = wt.parent() {
        let _ = fs::create_dir_all(p);
    }
    if let Err(why) = w.git.worktree_add_detached(&path, &wt, &base_sha) {
        w.err(format!(
            "queue open-batch: cannot create assembly worktree: {why}"
        ));
        return FAIL;
    }
    let mut members: Vec<Member> = Vec::new();
    let mut resolutions: Vec<super::round::Resolved> = Vec::new();
    for (id, tip) in admitted {
        if crate::ident::check("member", &id).is_err() || crate::ident::check("tip", &tip).is_err()
        {
            skips.push(format!("{id}: not a valid id:tip"));
            continue;
        }
        if !super::simple::lint_passed(w, "open-batch", &path, &tip, false) {
            skips.push(format!(
                "{id}: {tip} fails its compile-and-lint check — not admitted"
            ));
            continue;
        }
        if super::round::merge_member(w, &c, &wt, &id, &tip) {
            members.push(Member { id, tip });
        } else {
            w.git.merge_abort(&wt);
            let base_paths = w.git.base_conflict_paths(&path, &base_sha, &tip);
            let (onto, onto_label) = match base_paths {
                Some(_) => (base_sha.clone(), base.clone()),
                None => (
                    w.git
                        .rev_parse(&wt, "HEAD")
                        .unwrap_or_else(|| base_sha.clone()),
                    "the batch".to_string(),
                ),
            };
            let m = Member {
                id: id.clone(),
                tip: tip.clone(),
            };
            let resolution =
                super::round::resolve_member(w, &c, &path, &m, &onto, &onto_label, &name);
            match resolution {
                super::round::Resolution::Resolved {
                    tip: resolved,
                    files,
                } if super::round::merge_member(w, &c, &wt, &id, &resolved) => {
                    resolutions.push(super::round::Resolved {
                        id: id.clone(),
                        from: tip.clone(),
                        tip: resolved,
                        label: onto_label,
                        files,
                    });
                    members.push(m);
                }
                super::round::Resolution::Resolved { .. } => {
                    w.git.merge_abort(&wt);
                    skips.push(format!(
                        "{id}: conflicts with batch — its resolution does not merge into the batch"
                    ));
                }
                super::round::Resolution::Unresolved(files) => {
                    w.lib.comment(
                        &id,
                        &rebase_stale::merge_into::unresolved_note(&id, &onto_label, &files),
                    );
                    let why = match base_paths {
                        Some(paths) if paths.is_empty() => {
                            "conflicts with base — paths: unknown".to_string()
                        }
                        Some(paths) => format!("conflicts with base — paths: {}", paths.join(" ")),
                        None => "conflicts with batch".to_string(),
                    };
                    skips.push(format!("{id}: {why}"));
                }
            }
        }
    }
    for s in &skips {
        w.out(format!("queue open-batch: skip — {s}"));
    }
    if members.is_empty() {
        w.out(format!(
            "queue open-batch: no cut — nothing admissible for {name}"
        ));
        w.git.worktree_remove(&path, &wt);
        return FAIL;
    }
    provisional_ids.retain(|id| members.iter().any(|m| &m.id == id));
    w.lib.format_batch(&wt, &base_sha, &name);
    let head = w.git.rev_parse(&wt, "HEAD").unwrap_or_default();
    publish(
        w,
        &c,
        &path,
        a,
        &members,
        &provisional_ids,
        &head,
        Some(&wt),
        &base_sha,
        &actor,
        &resolutions,
    )
}

/// The rest of `batch open` once its members and head are settled: the dry run, the forge's
/// preflight and the pre-flight gate, then the batch's record, branch and PR.
#[allow(clippy::too_many_arguments)]
fn publish(
    w: &World,
    c: &super::Ctx,
    path: &std::path::Path,
    a: &OpenArgs,
    members: &[Member],
    provisional: &[String],
    head: &str,
    wt: Option<&std::path::Path>,
    base_sha: &str,
    actor: &str,
    resolutions: &[super::round::Resolved],
) -> i32 {
    let name = c.r.name.as_str();
    let drop_wt = || {
        if let Some(wt) = wt {
            w.git.worktree_remove(path, wt);
        }
    };
    let base = c.r.landref.clone().unwrap_or_default();
    let remote = c.r.ref_remote(&base).unwrap_or_else(|| "origin".into());
    let base_branch = ref_branch(&base).to_string();
    let stamp = w.clock.stamp();
    let batch_br = format!("spira/queue/{stamp}");
    let rendered = crate::model::render_members(members);
    // A member that certifies nothing leaves the local gate no verdict to give, and a batch of
    // lint-certified text leaves it nothing to judge.
    let by_lint: Vec<&str> = members
        .iter()
        .filter(|m| {
            !provisional.contains(&m.id) && super::simple::lint_certified(w, c, path, &m.tip)
        })
        .map(|m| m.id.as_str())
        .collect();
    let skip_pf = !a.skip_pregate && (!provisional.is_empty() || by_lint.len() == members.len());
    let skip_for_provisional = skip_pf && !provisional.is_empty();
    let by_lint = by_lint.join(" ");
    let certifies = if provisional.len() == 1 {
        "certifies"
    } else {
        "certify"
    };
    let provisional = provisional.join(" ");

    if a.dry_run {
        w.out(format!("queue open-batch: dry-run for {name}"));
        w.out("members:");
        for m in members {
            w.out(format!("  {}", m.render()));
        }
        w.out(format!("merge head: {head}"));
        w.out("would write open record:");
        w.out("  pr=<pending>");
        w.out(format!("  head={head}"));
        w.out(format!("  base={base_sha}"));
        w.out(format!("  members={rendered}"));
        if !provisional.is_empty() {
            w.out(format!("  provisional={provisional}"));
        }
        w.out("  opened=<pending>");
        w.out(format!("  branch={batch_br}"));
        w.out(format!("  owner={actor}"));
        drop_wt();
        return OK;
    }

    if let Err(e) = w.forge.pr_preflight(&c.s.forge, path, &batch_br) {
        w.err("queue open-batch: nothing pushed");
        say_refused(w, &e);
        drop_wt();
        // Ends by itself, when the other PR closes or the listing reads again.
        return FAIL;
    }
    super::saying(w, name, path, &format!("refs/heads/{batch_br}"), || {
        w.git.branch_set(path, &batch_br, head, true)
    });
    drop_wt();

    if a.skip_pregate {
        w.out("queue open-batch: pre-flight gate skipped (--skip-pregate) — CI is the authority");
    } else if skip_pf {
        if skip_for_provisional {
            w.out(format!("queue open-batch: pre-flight gate not run — {provisional} {certifies} nothing at their tips; the batch PR's CI is their check"));
        }
        if !by_lint.is_empty() {
            w.out(format!("queue open-batch: pre-flight gate not run — {by_lint} certified by lint (text-only); the batch PR's CI is their check"));
        }
    } else {
        let (mut rc, out) = w
            .lib
            .pf_gate(&batch_br, name, &stamp, c.s.preflight_wall_secs);
        if rc == 124 {
            w.out("queue open-batch: pre-flight hit its wall — opening the PR, CI decides");
            rc = 0;
        }
        if rc != 0 {
            w.err(format!("queue open-batch: local pre-flight gate failed for {batch_br} — not opening a batch"));
            w.err(out.trim_end_matches('\n'));
            w.err("queue open-batch: retry with --skip-pregate to let CI be the gate");
            super::deleting(w, name, &batch_br, || w.git.branch_delete(path, &batch_br));
            return FAIL;
        }
    }
    let body = match a.body {
        Text::None => {
            let ids: Vec<String> = members.iter().map(|m| m.id.clone()).collect();
            let titles = w.bd.show(&ids).unwrap_or_default();
            let mut body = format!(
                "Merge-queue batch: {} beads for {name}, onto {base_branch}.\n\n",
                members.len()
            );
            if a.skip_pregate {
                body.push_str("Opened with --skip-pregate: the local pre-flight gate was not run for this batch; CI is the gate.\n\n");
            }
            if skip_for_provisional {
                body.push_str(&format!("Opened without the local pre-flight gate: {provisional} {certifies} nothing at their tips; CI is their check.\n\n"));
            }
            if skip_pf && !by_lint.is_empty() {
                body.push_str(&format!("Opened without the local pre-flight gate: {by_lint} certified by lint (text-only); CI is their check.\n\n"));
            }
            for id in &ids {
                body.push_str(&format!("- {id} — {}\n", title_line(&titles, id)));
            }
            body
        }
        given => match read_text(w, given) {
            Ok(b) => b,
            Err(e) => {
                w.err(format!(
                    "queue open-batch: cannot read the PR body: {e} — nothing pushed"
                ));
                super::deleting(w, name, &batch_br, || w.git.branch_delete(path, &batch_br));
                return FAIL;
            }
        },
    };
    if let Err(e) = twice(w, c, path, || write_deny_list_variable(w, c, path, head)) {
        w.err(format!("queue open-batch: {e} — nothing pushed"));
        super::deleting(w, name, &batch_br, || w.git.branch_delete(path, &batch_br));
        return forge_failed(w, c, path, &batch_br);
    }
    let lc_id = a
        .name
        .map_or_else(|| format!("{name}-{stamp}"), str::to_string);
    let csv = members
        .iter()
        .map(Member::render)
        .collect::<Vec<_>>()
        .join(",");
    for m in members {
        w.lc.create_bead(&m.id);
    }
    let opened = w.clock.now();
    let mut rec = Kv::default();
    for (k, v) in [
        ("head", head),
        ("base", base_sha),
        ("members", rendered.as_str()),
        ("opened", &opened.to_string()),
        ("branch", batch_br.as_str()),
        ("owner", actor),
    ] {
        rec.push(k, v);
        if k == "members" && !provisional.is_empty() {
            rec.push("provisional", &provisional);
        }
    }
    let title = format!("queue: {} beads for {name}", members.len());
    let pr_req = PrRequest {
        path,
        remote: &remote,
        head,
        branch: &batch_br,
        base_branch: &base_branch,
        title: &title,
        body: body.trim_end_matches('\n'),
    };
    let opened_pr = if super::forge_batch::on_store(w) {
        open_on_store(w, c, &pr_req, &lc_id, &csv, base_sha, rec)
    } else {
        open_with_file(w, c, &pr_req, &lc_id, &csv, base_sha, rec)
    };
    let (pr, arm) = match opened_pr {
        Ok(opened) => opened,
        Err(rc) => return rc,
    };
    for r in resolutions {
        match super::round::settle_resolution(w, c, path, r) {
            Ok(()) => {
                if let Err((rc, out)) = w.lc.record_resolution(&lc_id, &r.id, &r.from, &r.tip, super::round::LC_ACTOR) {
                    w.err(format!("queue open-batch: spira-lc did not record {}'s resolution {} in {lc_id} (rc={rc}): {out}", r.id, r.tip));
                }
            }
            Err(e) => w.err(format!("queue open-batch: {}'s branch stays at {} — its resolution {} is in the batch head only: {e}", r.id, r.from, r.tip)),
        }
    }
    let _ = fs::remove_file(c.s.run.join(format!("queue-stuck-{name}")));
    landing_log(&c.s.run, &format!("QUEUE BATCH {opened} repo={name} members={} gate_seconds=0 verdict=green source=open-batch", members.len()));
    super::record_stat(
        w,
        &crate::stats::Event::Batch {
            members: members.len() as u64,
            verdict: Some("green".into()),
            cost_seconds: 0,
        },
    );
    w.out(format!(
        "queue open-batch: PR {pr} opened — {} branches ({batch_br})",
        members.len()
    ));
    // For a caller that records them: never read off the line above.
    w.out(format!("batch_id={lc_id}"));
    w.out(format!("pr={pr}"));
    // An unprotected base leaves the PR unarmed on purpose: the verdict lands it on its own green.
    match arm {
        Arm::Armed | Arm::Unprotected(_) => OK,
        Arm::Failed => FAIL,
    }
}

/// Run before any push of a batch head: when `head`'s workflows read the deny list, the
/// repository variable they read is set to the snapshot as of now. Err: nothing may be pushed.
/// DESIGN.md "The deny-list variable".
pub(super) fn write_deny_list_variable(
    w: &World,
    c: &super::Ctx,
    path: &std::path::Path,
    head: &str,
) -> Result<(), String> {
    crate::direct::write_deny_list_variable(
        &super::publish::OnWorld {
            w,
            c,
            label: "queue",
        },
        &c.r.name,
        path,
        head,
    )
    .map(|_| ())
}

/// `step`, tried a second time when it fails at a forge that answers: a momentary fault is not a
/// refusal.
fn twice<T>(
    w: &World,
    c: &super::Ctx,
    path: &std::path::Path,
    step: impl Fn() -> Result<T, String>,
) -> Result<T, String> {
    step().or_else(|e| {
        if w.forge.queue_prs(&c.s.forge, path).is_none() {
            return Err(e);
        }
        w.clock.sleep(OPEN_RETRY_SECS);
        step()
    })
}

const OPEN_RETRY_SECS: u64 = 5;

/// The last line of a preflight refusal. No branch name: the batcher says a repeated one once, by
/// this line.
fn say_refused(w: &World, why: &str) {
    w.err(format!("queue open-batch: forge refuses a batch: {why}"));
}

/// A forge that does not answer, or whose preflight now refuses, may yet; one that answers has
/// refused this batch.
fn forge_failed(w: &World, c: &super::Ctx, path: &std::path::Path, branch: &str) -> i32 {
    if w.forge.queue_prs(&c.s.forge, path).is_none() {
        return FAIL;
    }
    match w.forge.pr_preflight(&c.s.forge, path, branch) {
        Ok(()) => super::OPEN_REFUSED,
        Err(e) => {
            say_refused(w, &e);
            FAIL
        }
    }
}

/// The batch PR `batch open` asks the forge for.
struct PrRequest<'a> {
    path: &'a std::path::Path,
    remote: &'a str,
    head: &'a str,
    branch: &'a str,
    base_branch: &'a str,
    title: &'a str,
    body: &'a str,
}

impl PrRequest<'_> {
    /// Pushes the branch and creates its PR: the PR's number, or why there is none. A create the
    /// forge reports failed while a PR is open on the branch is that PR.
    fn push_and_create(&self, w: &World, c: &super::Ctx) -> Result<String, String> {
        let spec = format!("{}:refs/heads/{}", self.head, self.branch);
        if !super::push(w, &c.r.name, self.path, self.remote, &spec) {
            return Err(format!("could not push {}", self.branch));
        }
        let pr = match w.forge.pr_create(
            &c.s.forge,
            self.path,
            self.branch,
            self.base_branch,
            self.title,
            self.body,
        ) {
            Ok(pr) => pr,
            Err(e) => {
                let on_branch = w.forge.queue_prs(&c.s.forge, self.path).and_then(|prs| {
                    prs.into_iter()
                        .find(|(_, b)| b == self.branch)
                        .map(|(n, _)| n)
                });
                match on_branch {
                    Some(n) => {
                        w.err(format!("queue open-batch: forge pr-create reported failure for {} ({e}) but PR {n} is open on it — adopting it", self.branch));
                        n
                    }
                    None => return Err(format!("forge pr-create failed for {}: {e}", self.branch)),
                }
            }
        };
        if pr.is_empty() {
            return Err(format!("forge returned no PR number for {}", self.branch));
        }
        Ok(pr)
    }

    fn arm(&self, w: &World, c: &super::Ctx, pr: &str) -> Arm {
        let arm = w.forge.pr_automerge(&c.s.forge, self.path, pr);
        match &arm {
            Arm::Armed => {}
            Arm::Unprotected(line) => w.err(format!("queue open-batch: PR {pr}: {line}")),
            Arm::Failed => w.err(format!("queue open-batch: PR {pr} for {} is open but auto-merge could not be armed — the reconciler arms it on the next pass", c.r.name)),
        }
        arm
    }
}

/// A cut that answered "cannot tell" may yet apply, and the branch is the batch's head: only a
/// definite refusal deletes it.
fn cut_failed(w: &World, repo: &str, p: &PrRequest, lc_id: &str, rc: i32, out: &str) -> i32 {
    if rc == 2 {
        w.err(format!(
            "queue open-batch: cannot tell whether {lc_id} was cut (rc={rc}): {out} — no PR opened; branch {} is kept",
            p.branch
        ));
        return FAIL;
    }
    w.err(format!(
        "queue open-batch: spira-lc cut refused for {lc_id} (rc={rc}): {out} — no PR opened"
    ));
    super::deleting(w, repo, p.branch, || w.git.branch_delete(p.path, p.branch));
    super::OPEN_REFUSED
}

/// `batch open` with the batch machine on the control store: the record first, then the PR, so
/// no step leaves a PR the store holds no record of. Ok((PR, arm)).
fn open_on_store(
    w: &World,
    c: &super::Ctx,
    p: &PrRequest,
    lc_id: &str,
    csv: &str,
    base_sha: &str,
    mut rec: Kv,
) -> Result<(String, Arm), i32> {
    use super::forge_batch::{ARMED, OPEN, OPENING, PHASE};
    let name = c.r.name.as_str();
    rec.push(PHASE, OPENING);
    if let Err((rc, out)) = cut_settled(w, lc_id, name, p.head, base_sha, csv, "queue", Some(&rec))
    {
        return Err(cut_failed(w, &c.r.name, p, lc_id, rc, &out));
    }
    w.out(format!(
        "queue open-batch: {lc_id} recorded on the control store (forge.phase=opening)"
    ));
    let left_opening = |why: &str| {
        w.err(format!("queue open-batch: {why} — batch {lc_id} stays forge.phase=opening; `queue batch sweep --repo {name}` adopts its PR or releases it once its lease TTL has passed"));
    };
    let pr = match twice(w, c, p.path, || p.push_and_create(w, c)) {
        Ok(pr) => pr,
        Err(e) => {
            left_opening(&e);
            return Err(forge_failed(w, c, p.path, p.branch));
        }
    };
    let mut kv = rec;
    kv.lines.insert(0, ("batch_id".into(), lc_id.into()));
    kv.lines.insert(1, ("pr".into(), pr.clone()));
    let mut step = |from: &str, to: &str| -> Result<(), String> {
        kv.remove(PHASE);
        kv.push(PHASE, to);
        match w.lc.save_batch_if(name, &kv, PHASE, from) {
            Ok(true) => Ok(()),
            Ok(false) => Err(format!("batch {lc_id} left forge.phase={from} before this open moved it to {to} (a sweep took it on)")),
            Err(e) => Err(format!("the move of batch {lc_id} to forge.phase={to} could not be written: {e}")),
        }
    };
    if let Err(e) = step(OPENING, OPEN) {
        left_opening(&format!("PR {pr} is open but {e}"));
        return Err(FAIL);
    }
    let arm = p.arm(w, c, &pr);
    if arm == Arm::Armed {
        if let Err(e) = step(OPEN, ARMED) {
            w.err(format!("queue open-batch: PR {pr} is armed but {e}"));
        }
    }
    Ok((pr, arm))
}

/// `batch open` while the open batch is the `open` file: the batch is cut, its PR opened and armed,
/// then the file written.
fn open_with_file(
    w: &World,
    c: &super::Ctx,
    p: &PrRequest,
    lc_id: &str,
    csv: &str,
    base_sha: &str,
    rec: Kv,
) -> Result<(String, Arm), i32> {
    let open = c.queue_file("open");
    let version = match cut_settled(w, lc_id, &c.r.name, p.head, base_sha, csv, "queue", None) {
        Ok(v) => v,
        Err((rc, out)) => {
            return Err(cut_failed(w, &c.r.name, p, lc_id, rc, &out));
        }
    };
    let undo = |why: &str| {
        let _ = lc_abandon(w, lc_id, "queue", why);
        super::deleting(w, &c.r.name, p.branch, || {
            w.git.branch_delete(p.path, p.branch)
        });
    };
    let pr = match twice(w, c, p.path, || p.push_and_create(w, c)) {
        Ok(pr) => pr,
        Err(e) => {
            w.err(format!("queue open-batch: {e}"));
            undo("open-batch could not open the batch PR");
            return Err(forge_failed(w, c, p.path, p.branch));
        }
    };
    let arm = p.arm(w, c, &pr);
    let mut rec = rec;
    rec.lines.insert(0, ("pr".into(), pr.clone()));
    if let Err(e) = write_atomic(&open, &rec.render()) {
        w.err(format!("queue open-batch: {e}"));
        undo("open-batch could not write the open record");
        return Err(FAIL);
    }
    // The cut took, so the record names the batch; its version is read back when the machine
    // answers show-batch, and every later CAS re-reads it anyway.
    rec.push("batch_id", lc_id);
    if !version.is_empty() {
        rec.push("version", &version);
    }
    if let Err(e) = write_atomic(&open, &rec.render()) {
        w.err(format!("queue open-batch: {e}"));
        undo("open-batch could not record the batch it cut");
        return Err(FAIL);
    }
    w.out(format!(
        "queue open-batch: {lc_id} cut on spira-lc (version={version})"
    ));
    Ok((pr, arm))
}

/// `batch show`: the open batch's record as `key=value` lines, whatever its phase, and nothing when
/// the repo has none. Exit 1 when the record cannot be read: no answer is never "none open".
pub fn batch_show(w: &World, repo: Option<&str>) -> i32 {
    let Ok(c) = resolve(w, "batch show", repo) else {
        return FAIL;
    };
    match super::forge_batch::read(w, &c)
        .and_then(|o| o.map(|o| super::forge_batch::shown(&c, &o)).transpose())
    {
        Ok(Some(kv)) => {
            w.io.out(&kv.render());
            OK
        }
        Ok(None) => OK,
        Err(e) => {
            w.err(format!(
                "queue batch show: cannot tell whether {} has an open batch: {e}",
                c.r.name
            ));
            FAIL
        }
    }
}

/// `batch show --ended <n>`: the repo's newest `n` ended forge batches, newest first, each record's
/// `key=value` lines followed by a blank line. Exit 1 when they cannot be read.
pub fn batch_show_ended(w: &World, repo: Option<&str>, n: usize) -> i32 {
    let Ok(c) = resolve(w, "batch show", repo) else {
        return FAIL;
    };
    match super::forge_batch::ended(w, &c, n) {
        Ok(records) => {
            w.io.out(
                &records
                    .iter()
                    .map(|kv| format!("{}\n", kv.render()))
                    .collect::<String>(),
            );
            OK
        }
        Err(e) => {
            w.err(format!(
                "queue batch show: cannot read {}'s ended batches: {e}",
                c.r.name
            ));
            FAIL
        }
    }
}

/// The config key whose value is one lease's TTL: a `batch open` that has held its record at
/// `opening` for longer has crashed or been abandoned.
const LEASE_TTL_KEY: &str = "SPIRA_ROUND_LEASE_TTL_SECS";

/// `batch sweep`: settles what a crashed `batch open` left behind. A `spira/queue/*` PR no batch
/// record names is closed and its branch deleted; a record still `opening` past one lease TTL, with
/// no live lease, is adopted (moved to `open`) when its PR exists and released (its batch abandoned)
/// when it does not. It never merges anything.
pub fn batch_sweep(w: &World, repo: Option<&str>) -> i32 {
    const LABEL: &str = "batch sweep";
    let Ok(c) = resolve(w, LABEL, repo) else {
        return FAIL;
    };
    let Ok(path) = repo_path(w, LABEL, &c) else {
        return FAIL;
    };
    if c.r.mode != LandMode::Queue {
        w.err(format!(
            "queue {LABEL}: repo is not in queue mode (mode={}) — nothing swept",
            c.r.mode.as_str()
        ));
        return FAIL;
    }
    if !super::forge_batch::on_store(w) {
        w.err(format!("queue {LABEL}: the sweep reads the batch records on the control store, and the batch machine is not on it (SPIRA_LC_LIFECYCLE_ON_STORE=0) — nothing swept"));
        return FAIL;
    }
    if require_lc(w, LABEL).is_err() {
        return FAIL;
    }
    let _g = match take_lock(w, LABEL, &c, "") {
        Ok(g) => g,
        // A busy lock keeps its own exit (LOCK_BUSY), so a caller retries on the code.
        Err(rc) => return rc,
    };
    sweep_locked(w, &c, &path)
}

/// The sweep itself, with the repo's queue lock held by the caller.
pub(super) fn sweep_locked(w: &World, c: &super::Ctx, path: &std::path::Path) -> i32 {
    const LABEL: &str = "batch sweep";
    let name = c.r.name.as_str();
    // The batch the queue kept before the store is no record the sweep reads: its PR would be
    // closed as one no record names.
    let legacy = c.queue_file("open");
    if legacy.is_file() {
        w.err(format!("queue {LABEL}: {} still holds a batch recorded before the batch machine moved to the control store — nothing swept; it is settled through it (`queue verdict {name}`, or `queue abandon {name}`), which removes it", legacy.display()));
        return FAIL;
    }
    let Ok(ttl) = lease_ttl(w, LABEL, " — nothing swept") else {
        return FAIL;
    };
    let live = match super::forge_batch::live(w, c) {
        Ok(l) => l,
        Err(e) => {
            w.err(format!(
                "queue {LABEL}: cannot tell which batches {name} has open: {e} — nothing swept"
            ));
            return FAIL;
        }
    };
    let Some(prs) = w.forge.queue_prs(&c.s.forge, path) else {
        w.err(format!(
            "queue {LABEL}: the forge cannot list {name}'s spira/queue/* PRs — nothing swept"
        ));
        return FAIL;
    };
    let mut rc = OK;
    for (pr, branch) in &prs {
        if live
            .iter()
            .any(|b| b.kv.get("branch") == Some(branch.as_str()))
        {
            continue;
        }
        if idents(w, LABEL, &[("pr", pr), ("branch", branch)]).is_err() {
            rc = FAIL;
            continue;
        }
        w.out(format!("queue {LABEL}: closing PR {pr} ({branch}) — no batch record of {name} names it; it is never merged"));
        w.forge.pr_close(&c.s.forge, path, pr);
        w.lib.cancel_runs(&c.s.forge, path, branch);
        delete_branch(w, c, path, branch);
    }
    rc.max(sweep_opening(w, c, path, ttl, &live, &prs))
}

/// `SPIRA_ROUND_LEASE_TTL_SECS` as seconds; the refusal is already said.
pub(super) fn lease_ttl(w: &World, label: &str, outcome: &str) -> Result<u64, ()> {
    match w.env.config(LEASE_TTL_KEY).map(|v| v.trim().parse::<u64>()) {
        Ok(Ok(t)) => Ok(t),
        Ok(Err(e)) => {
            w.err(format!(
                "queue {label}: {LEASE_TTL_KEY} does not parse as seconds ({e}){outcome}"
            ));
            Err(())
        }
        Err(e) => {
            w.err(format!(
                "queue {label}: {LEASE_TTL_KEY} does not resolve ({e}){outcome}"
            ));
            Err(())
        }
    }
}

/// A record left `opening` past `ttl` with no live lease is adopted when its PR is in `prs`, and
/// released otherwise; `prs` is what the forge lists, so the caller must have read it.
pub(super) fn sweep_opening(
    w: &World,
    c: &super::Ctx,
    path: &std::path::Path,
    ttl: u64,
    live: &[crate::batches::BatchRecord],
    prs: &[(String, String)],
) -> i32 {
    use super::forge_batch::{OPEN, OPENING, PHASE};
    const LABEL: &str = "batch sweep";
    let name = c.r.name.as_str();
    let mut rc = OK;
    let now = w.clock.now();
    for b in live.iter().filter(|b| b.kv.get(PHASE) == Some(OPENING)) {
        let age = now.saturating_sub(b.kv.get("opened").and_then(|o| o.parse().ok()).unwrap_or(0));
        if age < ttl {
            w.out(format!("queue {LABEL}: batch {} has been opening for {age}s, inside one lease TTL ({ttl}s) — left to its opener", b.id));
            continue;
        }
        match w.lc.round_lease(name, &b.id) {
            Err(e) => {
                w.err(format!(
                    "queue {LABEL}: cannot tell whether batch {} is leased: {e} — left as it is",
                    b.id
                ));
                rc = FAIL;
                continue;
            }
            Ok(Some(l)) => {
                let holder = l.holder.as_deref().unwrap_or("a holder no record names");
                w.out(format!("queue {LABEL}: batch {} is opening under {holder}'s live lease (token {}) — left to its holder", b.id, l.token));
                continue;
            }
            Ok(None) => {}
        }
        let branch = b.kv.get("branch").unwrap_or("");
        match prs.iter().find(|(_, br)| br == branch) {
            Some((pr, _)) => {
                let mut kv = b.kv.clone();
                kv.remove("pr");
                kv.push("pr", pr);
                kv.remove(PHASE);
                kv.push(PHASE, OPEN);
                match w.lc.save_batch_if(name, &kv, PHASE, OPENING) {
                    Ok(true) => w.out(format!("queue {LABEL}: adopted batch {} — its PR {pr} ({branch}) exists, forge.phase=open", b.id)),
                    Ok(false) => w.out(format!("queue {LABEL}: batch {} left forge.phase=opening while the sweep read it — left as it is", b.id)),
                    Err(e) => {
                        w.err(format!("queue {LABEL}: batch {}'s adoption of PR {pr} could not be written: {e}", b.id));
                        rc = FAIL;
                    }
                }
            }
            None => {
                let why = bounded_text(&format!(
                    "batch open left {} opening for {age}s with no PR on {branch}",
                    b.id
                ));
                match lc_abandon(w, &b.id, "queue", &why) {
                    Ok(()) => {
                        w.out(format!("queue {LABEL}: released batch {} — no PR exists on {branch}; its members go back to the pool", b.id));
                        if !branch.is_empty() && idents(w, LABEL, &[("branch", branch)]).is_ok() {
                            super::deleting(w, &c.r.name, branch, || {
                                w.git.branch_delete_sanctioned(path, branch)
                            });
                        }
                    }
                    Err((code, out)) => {
                        w.err(format!(
                            "queue {LABEL}: the release of batch {} was refused (rc={code}): {out}",
                            b.id
                        ));
                        rc = FAIL;
                    }
                }
            }
        }
    }
    rc
}

/// Deletes a batch branch on the landing remote and here.
fn delete_branch(w: &World, c: &super::Ctx, path: &std::path::Path, branch: &str) {
    if let Some(remote) = c.r.landref.as_deref().and_then(|b| c.r.ref_remote(b)) {
        super::delete_remote(w, &c.r.name, path, &remote, branch);
    }
    super::deleting(w, &c.r.name, branch, || {
        w.git.branch_delete_sanctioned(path, branch)
    });
}

/// The bd rows as the JSON array `queue_sort_rows` reads through PRIO_JSON.
fn rows_json(rows: &[crate::model::BeadRow]) -> String {
    let v: Vec<serde_json::Value> = rows
        .iter()
        .map(|r| serde_json::json!({"id": r.id, "title": r.title, "status": r.status, "labels": r.labels, "priority": r.priority}))
        .collect();
    serde_json::Value::Array(v).to_string()
}
