//! `revert`: a LANDED item's landing undone in one act. The revert commit is built on the landing
//! ref with no checkout, landed and activated as `hand-land` lands, and the item returns to
//! REWORK on a branch that re-applies its change on top of the revert.

use std::path::Path;

use super::hand_land::{
    self, build_tip, consequence, hold_cut, last_build, needs_release_build, open_rounds,
    record_full_suite, release_in_force_name, subvert, verify_release, wait_out, Policy,
};
use super::land::UngatedOverride;
use super::{
    idents, landing_log, read_text, repo_path, require_lc, resolve, simple, Ctx, World,
    DEPLOY_FAULT, FAIL, OK, USAGE,
};
use crate::cli::Text;
use crate::model::LandMode;
use crate::records::one_line;
use spira_config::fact_kind;

const BYS: [&str; 3] = ["batcher", "concierge", "operator"];

pub struct Args<'a> {
    pub id: &'a str,
    pub repo: Option<&'a str>,
    pub by: &'a str,
    pub reason: &'a Text,
    pub round: Option<Policy>,
    pub tip: Option<&'a str>,
    pub dry_run: bool,
}

struct Built {
    landing: Option<String>,
    revert: String,
    subject: String,
}

#[allow(clippy::too_many_arguments)]
fn log(
    w: &World,
    c: &Ctx,
    a: &Args,
    built: &Built,
    policy: Policy,
    voided: &str,
    verify: &str,
    reason: &str,
) {
    landing_log(
        &c.s.run,
        &format!(
            "QUEUE REVERT {} repo={} bead={} landing={} revert={} by={} round={} voided={voided} verify={} reason={}",
            w.clock.now(),
            c.r.name,
            a.id,
            built.landing.as_deref().unwrap_or("-"),
            built.revert,
            a.by,
            policy.word(),
            one_line(verify),
            one_line(reason)
        ),
    );
}

fn unwrapped(subject: &str) -> &str {
    subject
        .strip_prefix("Revert \"")
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(subject)
}

/// The revert of `tip`'s landing onto `base_sha`, or the revert handed in with `--tip`.
fn build(
    w: &World,
    c: &Ctx,
    path: &Path,
    a: &Args,
    reason: &str,
    tip: &str,
    base_sha: &str,
) -> Result<Built, String> {
    let range = w
        .git
        .log_range(path, &format!("{tip}..{base_sha}"))
        .map_err(|e| format!("cannot read {tip}..{base_sha}: {e}"))?;
    let landing = range
        .iter()
        .find(|m| m.parents.get(1).map(String::as_str) == Some(tip));
    if let Some(given) = a.tip {
        let given_commit = w
            .git
            .log_range(path, &format!("{base_sha}..{given}"))
            .map_err(|e| format!("cannot read {base_sha}..{given}: {e}"))?;
        let ok = given_commit
            .first()
            .is_some_and(|m| m.sha == given && m.parents.len() == 1 && m.parents[0] == base_sha);
        if !ok {
            return Err(format!(
                "--tip {given} is not a commit whose parent is {base_sha}"
            ));
        }
        let subject = landing
            .map(|l| l.subject.clone())
            .unwrap_or_else(|| unwrapped(&given_commit[0].subject).to_string());
        return Ok(Built {
            landing: landing.map(|l| l.sha.clone()),
            revert: given.to_string(),
            subject,
        });
    }
    let Some(l) = landing else {
        return Err(format!(
            "{} landed by fast-forward at {tip}, or its landing is not on the first-parent line of {}; build its revert by hand and pass --tip <sha>",
            a.id,
            c.r.landref.as_deref().unwrap_or("the landing ref")
        ));
    };
    let Some(parent) = l.parents.first() else {
        return Err(format!("{} has no parent", l.sha));
    };
    let message = format!(
        "Revert \"{}\"\n\nThis reverts commit {}.\n\nqueue revert {} by {}: {}\n",
        l.subject,
        l.sha,
        a.id,
        a.by,
        reason.lines().next().unwrap_or("")
    );
    match w.git.revert_onto(path, base_sha, &l.sha, parent, &message, &c.s.git_name, &c.s.git_email) {
        Ok(r) => Ok(Built { landing: Some(l.sha.clone()), revert: r, subject: l.subject.clone() }),
        Err(paths) if paths.is_empty() => Err(format!("git could not build the revert of {}; build it by hand and pass --tip <sha>", l.sha)),
        Err(paths) => Err(format!(
            "reverting {} onto {base_sha} conflicts in {}; build the revert by hand and pass --tip <sha>",
            l.sha,
            paths.join(", ")
        )),
    }
}

pub fn revert(w: &World, a: &Args) -> i32 {
    let label = "revert";
    let reason = match read_text(w, a.reason) {
        Ok(r) => r,
        Err(e) => {
            w.err(format!("queue {label}: cannot read the reason: {e}"));
            return USAGE;
        }
    };
    if reason.trim().is_empty() {
        w.err(format!("queue {label}: --reason is required — give the evidence the landing is unfit; nothing changed"));
        return USAGE;
    }
    if !BYS.contains(&a.by) {
        w.err(format!(
            "queue {label}: refused — only {} may revert a landing (--by {}); nothing changed",
            BYS.join(", "),
            a.by
        ));
        return FAIL;
    }
    if a.round.is_none() && !a.dry_run {
        w.err(format!("queue {label}: --round wait|subvert is required — `wait` lands after an open round ends, `subvert` voids it; --dry-run shows the cost of each; nothing changed"));
        return USAGE;
    }
    let reason = match super::statute_gate(w, label, &reason) {
        Ok(Some(line)) => format!("{reason}\n\n{line}"),
        Ok(None) => reason,
        Err(rc) => return rc,
    };
    let Ok(c) = resolve(w, label, a.repo) else {
        return FAIL;
    };
    if super::land::refuses_unregistered_ships_key(w, label, &c) {
        return FAIL;
    }
    let Ok(path) = repo_path(w, label, &c) else {
        return FAIL;
    };
    if idents(
        w,
        label,
        &[("bead id", a.id), ("repo", &c.r.name), ("by", a.by)],
    )
    .is_err()
        || require_lc(w, label).is_err()
    {
        return FAIL;
    }
    if let Some(t) = a.tip {
        if !simple::is_full_sha(t) {
            w.err(format!("queue {label}: --tip {t}: not a full 40-hex commit name — refused, nothing changed"));
            return FAIL;
        }
    }
    let (Some(base), LandMode::QueueLocal) = (c.r.landref.clone(), c.r.mode) else {
        w.err(format!("queue {label}: {} is not a queue.local repository — revert on the forge with a revert PR; nothing changed", c.r.name));
        return FAIL;
    };
    let Some(base_sha) = w.git.rev_parse(&path, &base) else {
        w.err(format!(
            "queue {label}: cannot resolve {base} — refused, nothing changed"
        ));
        return FAIL;
    };
    let Some(row) = w.lc.bead_row(a.id) else {
        w.err(format!(
            "queue {label}: {}: no lifecycle row — refused, nothing changed",
            a.id
        ));
        return FAIL;
    };
    if row.state != "LANDED" {
        let hint = if matches!(row.state.as_str(), "SUBMITTED" | "CERTIFIED") {
            "; send it back with `queue rework`"
        } else {
            ""
        };
        w.err(format!(
            "queue {label}: {} is {}, not LANDED{hint} — refused, nothing changed",
            a.id, row.state
        ));
        return FAIL;
    }
    let Some(tip) = row.tip.filter(|t| simple::is_full_sha(t)) else {
        w.err(format!(
            "queue {label}: {} has no full-sha tip on its row — refused, nothing changed",
            a.id
        ));
        return FAIL;
    };
    let rounds = match open_rounds(w, &c, &path) {
        Ok(r) => r,
        Err(e) => {
            w.err(format!("queue {label}: cannot tell which rounds are open for {}: {e} — refused, nothing changed", c.r.name));
            return FAIL;
        }
    };
    let mut built = match build(w, &c, &path, a, &reason, &tip, &base_sha) {
        Ok(b) => b,
        Err(why) => {
            w.err(format!("queue {label}: {why} — refused, nothing changed"));
            return FAIL;
        }
    };
    for r in &rounds {
        w.out(format!(
            "queue {label}: round {} phase {}, {} min in, members {}, {} green pass(es), cut on {}",
            r.batch,
            r.phase,
            r.minutes,
            hand_land::ids(&r.members),
            r.greens,
            r.base
        ));
    }
    w.out(format!(
        "queue {label}: {} landed at {tip} by {}; revert {} onto {base} ({base_sha})",
        a.id,
        built.landing.as_deref().unwrap_or("a landing not found"),
        built.revert
    ));
    w.out(format!("queue {label}: {}", consequence(&rounds, a.round)));
    let needs_build = super::land::ships_release(&c.s, &c.r.name)
        && needs_release_build(w, &c, &path, &built.revert);
    if needs_build {
        w.out(format!(
            "queue {label}: will build the release from the revert before landing ({})",
            last_build(w, &c)
        ));
    } else if super::land::ships_release(&c.s, &c.r.name) {
        w.out(format!(
            "queue {label}: the release reuses an existing release's binaries; nothing to build"
        ));
    }
    if a.dry_run {
        return OK;
    }
    let policy = a.round.unwrap_or(Policy::Subvert);
    let tree_of = |sha: &str| w.git.rev_parse(&path, &format!("{sha}^{{tree}}"));
    let held_tree = tree_of(&built.revert);
    let tip_build = if needs_build {
        w.out(format!(
            "queue {label}: building the release from {} for {}",
            built.revert, a.id
        ));
        match build_tip(w, &c, &path, a.id, &built.revert) {
            Ok(b) => Some(b),
            Err(e) => {
                w.err(format!(
                    "queue {label}: the release build failed: {e} — nothing landed"
                ));
                log(w, &c, a, &built, policy, "-", "refused: build", &reason);
                return FAIL;
            }
        }
    } else {
        None
    };
    let wait_bound = c.s.round_wall_secs;
    let _hold = match hold_cut(
        w,
        &c,
        format!("revert {} by {}", a.id, a.by),
        &reason,
        label,
    ) {
        Ok(g) => g,
        Err(rc) => return rc,
    };
    let rounds = match open_rounds(w, &c, &path) {
        Ok(r) => r,
        Err(e) => {
            w.err(format!("queue {label}: cannot tell which rounds are open for {}: {e} — refused, nothing changed", c.r.name));
            return FAIL;
        }
    };
    let voided = match policy {
        Policy::Subvert => match subvert(w, &c, a.by, a.id, &reason, &rounds) {
            Ok(v) => v,
            Err(rc) => return rc,
        },
        Policy::Wait => {
            if let Err(rc) = wait_out(w, &c, &path, &rounds, wait_bound) {
                return rc;
            }
            "-".to_string()
        }
    };
    let head = w.git.rev_parse(&path, &base).unwrap_or_default();
    if head != base_sha {
        let again = build(w, &c, &path, a, &reason, &tip, &head);
        match again {
            Ok(b) if tip_build.is_none() || tree_of(&b.revert) == held_tree => built = b,
            Ok(_) => {
                w.err(format!("queue {label}: {base} moved to {head} while this waited and the revert's tree changed with it, so the release built for it no longer fits — run again; nothing landed, the cut hold is lifted"));
                log(
                    w,
                    &c,
                    a,
                    &built,
                    policy,
                    &voided,
                    "refused: base moved",
                    &reason,
                );
                return FAIL;
            }
            Err(why) => {
                w.err(format!("queue {label}: {base} moved to {head} while this waited: {why} — nothing landed, the cut hold is lifted"));
                log(
                    w,
                    &c,
                    a,
                    &built,
                    policy,
                    &voided,
                    "refused: base moved",
                    &reason,
                );
                return FAIL;
            }
        }
    }
    let ungated = UngatedOverride {
        reason: format!("revert {}: {}", a.id, one_line(&reason)),
        by: a.by.to_string(),
        evidence: built.revert.clone(),
        reverts: Some(format!("{}:{tip}", a.id)),
    };
    let previous = release_in_force_name(&c);
    let (rc, pending) = super::land::land_local_deferring(
        w,
        Some(&c.r.name),
        &built.revert,
        &Text::Arg("-".into()),
        tip_build.as_ref().map(|b| b.wt.as_path()),
        false,
        true,
        Some(&ungated),
    );
    let landed = w.git.is_ancestor(
        &path,
        &built.revert,
        &w.git.rev_parse(&path, &base).unwrap_or_default(),
    );
    if rc != OK && !landed {
        if let Some(p) = pending {
            p.discard(w);
        }
        w.err(format!(
            "queue {label}: {} did not land; {base} is unchanged",
            built.revert
        ));
        log(
            w,
            &c,
            a,
            &built,
            policy,
            &voided,
            "refused: landing",
            &reason,
        );
        return rc;
    }
    let rollback = pending.as_ref().map(|p| p.rollback_plan());
    let outcome = pending.map(|p| p.activate(w));
    let verify = verify_release(w, a.id, &outcome, rollback.as_ref(), previous.as_deref());
    if verify.ok {
        super::land::activate_landed(w, Some(&c.r.name));
    }
    let publishable = record_full_suite(w, &c, &path, &built.revert, false, a.id, a.by);
    log(w, &c, a, &built, policy, &voided, &verify.line, &reason);
    w.out(format!(
        "queue {label}: {base} is at {} (revert of {}); verify: {}",
        built.revert,
        built.landing.as_deref().unwrap_or("-"),
        verify.line
    ));
    if !publishable {
        w.out(format!("queue {label}: no full-suite pass is recorded for {}; `queue publish` will refuse this head until one is", built.revert));
    }
    let rc = send_back(w, &c, &path, a, &built, &base_sha, &reason, &verify.line);
    if rc != OK {
        return rc;
    }
    if verify.ok {
        return OK;
    }
    w.err(format!(
        "queue {label}: {base} stays at {} — the previous release was re-activated if one could be",
        built.revert
    ));
    DEPLOY_FAULT
}

#[allow(clippy::too_many_arguments)]
fn send_back(
    w: &World,
    c: &Ctx,
    path: &Path,
    a: &Args,
    built: &Built,
    before: &str,
    reason: &str,
    verify: &str,
) -> i32 {
    let label = "revert";
    let message = format!(
        "Reapply \"{}\"\n\nThis reverts commit {}.\n",
        unwrapped(&built.subject),
        built.revert
    );
    let again = match w.git.revert_onto(
        path,
        &built.revert,
        &built.revert,
        before,
        &message,
        &c.s.git_name,
        &c.s.git_email,
    ) {
        Ok(sha) => sha,
        Err(_) => {
            w.err(format!("queue {label}: {} is reverted, but its re-application could not be built; {} is not sent back — build a commit on {} that restores {before}'s tree, then send Reverted by hand", a.id, a.id, built.revert));
            return FAIL;
        }
    };
    let branch = format!("refs/heads/spira/{}", a.id);
    if !super::move_ref(w, &c.r.name, path, &branch, &again, None) {
        w.err(format!(
            "queue {label}: {} is reverted, but {branch} could not be set to {again}",
            a.id
        ));
        return FAIL;
    }
    let Some((state, version)) = w.lc.bead_state(a.id) else {
        w.err(format!("queue {label}: {} is reverted and {branch} is {again}, but its lifecycle row cannot be read — send Reverted by hand", a.id));
        return FAIL;
    };
    let base = c.r.landref.as_deref().unwrap_or("the landing ref");
    let kind = serde_json::json!({"Reverted": {
        "revert_sha": built.revert,
        "tip": again,
        "break_glass": {
            "reason": one_line(reason),
            "evidence": format!("landed {} onto {base}; verify: {}", built.revert, one_line(verify)),
            "evidence_tip": built.revert,
        }
    }})
    .to_string();
    if let Err((rc, e)) = w.lc.bead_event(a.id, &state, version.trim(), a.by, &kind) {
        w.err(format!(
            "queue {label}: {} is reverted at {} but spira-lc refused Reverted (rc={rc}): {e}; finish it with: spira-lc event bead {} --expect {state} --version {} --actor {} --kind '{}'",
            a.id,
            built.revert,
            a.id,
            version.trim(),
            a.by,
            kind.replace('\'', "'\\''")
        ));
        return FAIL;
    }
    if let Err((rc, e)) = w.lc.fact(
        a.id,
        fact_kind::SEND_BACK,
        a.by,
        &spira_config::send_back::encode(&again, reason),
    ) {
        w.err(format!("queue {label}: {} is sent back, but its send-back fact was not recorded (rc={rc}): {e}", a.id));
    }
    w.lib.comment(
        a.id,
        &format!("Landing reverted by {} as {}; returned to rework on {again}, which re-applies the change.\n\n{reason}", a.by, built.revert),
    );
    w.out(format!(
        "queue {label}: {} {state} -> REWORK on {again}; a builder fixes forward from {branch}",
        a.id
    ));
    OK
}
