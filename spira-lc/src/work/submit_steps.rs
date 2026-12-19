//! A submit as three typed steps. `prepare` judges the branch and stack of a tip and binds the
//! result to what it saw; check evidence is bound to the tree it inspected; `apply` re-reads what
//! it can and hands the store the prepared submit, answering exactly one [`Outcome`].

use std::collections::BTreeMap;

use lifecycle::bead::Rejection;
use serde::{Deserialize, Serialize};
use state_store::Rev;

use super::{branch_refusal, held_stack, stack_evidence, BranchStack, SubmitCheckout, SubmitPorts};
use crate::control::store::{Kept, Observation, Observed, Reason, Receipt, Settled};
use crate::{CANNOT_TELL, INVALIDATED, REFUSED};

/// What `prepare` saw: the tip, its tree, the landing base commit, and the store's claim fence,
/// record revision and kept prerequisites.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preparation {
    pub bead_id: String,
    pub tip: String,
    pub tree: String,
    pub base: String,
    pub observed: Observed,
}

/// The result of one check, bound to the tree the runner inspected.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    pub check: String,
    pub tree: String,
    pub exit: i32,
    pub summary: String,
    #[serde(default)]
    pub output_ref: Option<String>,
}

/// What a rejection tells the session that corrects it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub check: String,
    pub summary: String,
    #[serde(default)]
    pub output_ref: Option<String>,
}

/// The four answers a submit step gives.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    Applied {
        receipt: Box<Receipt>,
    },
    Rejected {
        message: String,
        diagnostics: Vec<Diagnostic>,
    },
    Invalidated {
        moved: String,
        message: String,
    },
    Unavailable {
        message: String,
    },
    AlreadySubmitted {
        message: String,
    },
}

impl Outcome {
    pub fn rejected(message: impl Into<String>) -> Outcome {
        Outcome::Rejected {
            message: message.into(),
            diagnostics: Vec::new(),
        }
    }

    pub fn unavailable(message: impl Into<String>) -> Outcome {
        Outcome::Unavailable {
            message: message.into(),
        }
    }

    pub fn invalidated(moved: impl Into<String>, message: impl Into<String>) -> Outcome {
        Outcome::Invalidated {
            moved: moved.into(),
            message: message.into(),
        }
    }

    /// A refusal as `work submit` has always given it: `REFUSED` is a rejection, anything else
    /// could not be told.
    pub fn of_refusal((code, message): (i32, String)) -> Outcome {
        if code == REFUSED {
            Outcome::rejected(message)
        } else {
            Outcome::unavailable(message)
        }
    }

    /// The exit code and the answer as JSON, for the verbs.
    pub fn verb_answer(&self) -> (i32, String) {
        let code = match self {
            Outcome::Applied { .. } | Outcome::AlreadySubmitted { .. } => 0,
            Outcome::Rejected { .. } => REFUSED,
            Outcome::Invalidated { .. } => INVALIDATED,
            Outcome::Unavailable { .. } => CANNOT_TELL,
        };
        (code, serde_json::to_string(self).unwrap_or_default())
    }

    /// The exit code and text `work submit` answers with: a success says nothing more, a
    /// rejection or unavailability says what it always said, and a moved observation is a
    /// refusal whose fix is to submit again.
    pub fn work_answer(&self) -> (i32, String) {
        match self {
            Outcome::Applied { .. } => (0, String::new()),
            Outcome::AlreadySubmitted { message } => (0, message.clone()),
            Outcome::Rejected { message, .. } => (REFUSED, message.clone()),
            Outcome::Invalidated { moved, message } => (
                REFUSED,
                format!("refused: {moved} moved since this submit was judged: {message}; run `work submit` again"),
            ),
            Outcome::Unavailable { message } => (CANNOT_TELL, message.clone()),
        }
    }
}

/// The outcome the store's record of an attempt stands for.
pub fn outcome_of_settled(s: &Settled) -> Outcome {
    match s {
        Settled::Applied { receipt } => Outcome::Applied {
            receipt: Box::new(receipt.clone()),
        },
        Settled::Refused { reason } => match reason {
            Reason::Holder => Outcome::invalidated(
                "holder",
                "the claim this was prepared under is no longer held by the preparer; claim and prepare again",
            ),
            Reason::Record { fields } => Outcome::invalidated(
                "record",
                format!(
                    "the lifecycle record changed after preparation ({}); prepare again and apply the same evidence",
                    fields.join(", ")
                ),
            ),
            Reason::Prerequisite { id } => Outcome::invalidated(
                format!("prerequisite {id}"),
                format!("{id} is no longer at the tip and revision preparation kept; prepare again"),
            ),
            Reason::Machine { refusal } => Outcome::rejected(format!(
                "refused: the lifecycle machine refused the submit ({refusal}); read `work show`, correct the branch and submit again"
            )),
        },
        Settled::Rejected { rejection, .. } => rejected_for(rejection),
    }
}

fn rejected_for(r: &Rejection) -> Outcome {
    let summary = r.message.clone().unwrap_or_default();
    Outcome::Rejected {
        message: format!(
            "refused: {} failed at {}: {summary}; fix it, commit, and submit again",
            r.check, r.tip
        ),
        diagnostics: vec![Diagnostic {
            check: r.check.clone(),
            summary,
            output_ref: r.output_ref.clone(),
        }],
    }
}

type Call<'a> = &'a dyn Fn(&[String]) -> (i32, String);

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| p.to_string()).collect()
}

fn rev_parse(c: &SubmitCheckout, what: &str) -> Result<String, String> {
    match (c.git)(&["rev-parse", "--verify", "--end-of-options", what]) {
        (0, out) if !out.trim().is_empty() => Ok(out.trim().to_string()),
        (code, out) => Err(format!(
            "git rev-parse {what} exited {code}: {}",
            out.trim_end()
        )),
    }
}

fn tree_of(c: &SubmitCheckout, tip: &str) -> Result<String, String> {
    rev_parse(c, &format!("{tip}^{{tree}}"))
}

/// The landing base commit as the checkout holds it now, fetching a remote landing ref first.
fn base_of(c: &SubmitCheckout) -> Result<String, String> {
    if let Some(remote) = c.remote.as_deref() {
        let branch = spira_config::repos::ref_branch(&c.landref);
        let (code, err) = (c.fetch)(remote, &branch);
        if code != 0 {
            return Err(format!(
                "could not fetch {remote} {branch}: {}",
                err.trim_end()
            ));
        }
    }
    rev_parse(c, &c.base_fq)
}

/// The seq and time of the newest applied Submit of `tip` in the bead's history.
fn applied_submit(call: Call<'_>, id: &str, tip: &str) -> Option<(u64, i64)> {
    let (0, out) = call(&argv(&["history", id, "--machine", "bead"])) else {
        return None;
    };
    let found: Vec<serde_json::Value> = serde_json::from_str(&out).ok()?;
    found
        .iter()
        .filter(|r| {
            r["applied"].as_bool() == Some(true)
                && r["event"].as_str() == Some("Submit")
                && [&r["evidence"]["Submit"]["tip"], &r["evidence"]["tip"]]
                    .iter()
                    .any(|t| t.as_str() == Some(tip))
        })
        .filter_map(|r| Some((r["seq"].as_u64()?, r["at"].as_i64()?)))
        .max()
}

/// A submit of the tip the row already holds as SUBMITTED, answered as applied.
pub(super) fn already_submitted(
    call: Call<'_>,
    row: &lifecycle::bead::LifecycleRow,
    tip: &str,
) -> Option<Outcome> {
    if row.state != lifecycle::bead::BeadState::Submitted || row.tip.as_deref() != Some(tip) {
        return None;
    }
    let id = &row.bead_id;
    let Some((seq, at)) = applied_submit(call, id, tip) else {
        return Some(Outcome::unavailable(format!(
            "cannot tell: {id} reads SUBMITTED at {tip}, but its Submit could not be read from the history"
        )));
    };
    let message =
        format!("{id} is already SUBMITTED at {tip} (Submit seq {seq}, at unix time {at})");
    Some(Outcome::AlreadySubmitted { message })
}

/// What a submit answers when the row has no claim to prepare under: the row's state and tip,
/// and the exit.
pub(super) fn no_claim_answer(
    call: Call<'_>,
    row: &lifecycle::bead::LifecycleRow,
    tip: &str,
) -> Outcome {
    use lifecycle::bead::BeadState;
    if let Some(done) = already_submitted(call, row, tip) {
        return done;
    }
    let id = &row.bead_id;
    let state = row.state.as_str();
    let at = row
        .tip
        .as_deref()
        .map_or(String::new(), |t| format!(" at {t}"));
    match row.state {
        BeadState::Ready | BeadState::Rework => Outcome::rejected(format!(
            "refused: {id} is {state}{at}, with no live claim to submit {tip} under — claim it first"
        )),
        BeadState::Working => Outcome::unavailable(format!(
            "cannot tell: {id} is WORKING{at} but holds no live claim to prepare a submit of {tip} under; read `work show`"
        )),
        _ => Outcome::rejected(format!(
            "refused: {id} is {state}{at}, not WORKING, so a submit of {tip} has no claim to prepare under — {state} is not the holder's to move"
        )),
    }
}

/// Judges the branch rules and stack of `tip` and binds the result to the store's observation.
pub(super) fn prepare(
    ports: &mut SubmitPorts<'_>,
    bead_id: &str,
    tip: &str,
) -> Result<Preparation, Outcome> {
    let (code, out) = (ports.call)(&argv(&["submit-observe", bead_id]));
    if code != 0 {
        return Err(Outcome::unavailable(format!("cannot tell: {out}")));
    }
    let observed: Observation = serde_json::from_str(&out)
        .map_err(|e| Outcome::unavailable(format!("cannot tell: submit-observe: {e}")))?;
    let row = &observed.row;
    let git = ports.checkout.as_ref().map(|c| c.git.as_ref());
    let landref = ports.checkout.as_ref().map_or("", |c| c.base_fq.as_str());
    let judged = held_stack(row, tip, git, landref, ports.read).map_err(Outcome::of_refusal)?;
    let tips = stack_evidence(bead_id, &judged, ports.read).map_err(Outcome::of_refusal)?;
    if let Some(refusal) = ports.checkout.as_ref().and_then(|c| {
        let ids: Vec<String> = judged.stack.keys().cloned().collect();
        let stack = BranchStack {
            ids: &ids,
            tips: &tips,
            read: ports.read,
        };
        branch_refusal(
            c,
            bead_id,
            tip,
            &stack,
            ports.in_flight,
            &mut *ports.known,
            ports.reverts,
        )
    }) {
        return Err(Outcome::of_refusal(refusal));
    }
    let Some(fence) = observed.fence else {
        return Err(no_claim_answer(ports.call, row, tip));
    };
    let mut kept = BTreeMap::new();
    for (id, recorded) in &judged.stack {
        match observed.prereqs.get(id) {
            Some(k) if &k.tip == recorded => {
                kept.insert(
                    id.clone(),
                    Kept {
                        tip: k.tip.clone(),
                        rev: k.rev,
                    },
                );
            }
            _ => {
                return Err(Outcome::unavailable(format!(
                    "cannot tell: prerequisite {id} has no record at {recorded} to bind to"
                )))
            }
        }
    }
    let (tree, base) = match &ports.checkout {
        Some(c) => (
            tree_of(c, tip).map_err(|e| Outcome::unavailable(format!("cannot tell: {e}")))?,
            base_of(c).map_err(|e| Outcome::unavailable(format!("cannot tell: {e}")))?,
        ),
        None => (String::new(), String::new()),
    };
    Ok(Preparation {
        bead_id: bead_id.to_string(),
        tip: tip.to_string(),
        tree,
        base,
        observed: Observed {
            fence,
            record_rev: observed.record_rev,
            stack_depth: judged.stack_depth,
            kept,
        },
    })
}

/// What an apply carries besides the preparation and its evidence.
pub struct ApplyAsk<'a> {
    pub attempt: &'a str,
    pub actor: &'a str,
    pub end_on_reject: bool,
}

fn rev_text(r: Rev) -> String {
    format!("{}.{}", r.main, r.sub)
}

/// Applies a preparation with the evidence gathered for it. An attempt already settled answers as
/// it did; evidence from another tree or an observation that moved is invalidated before
/// anything is written; a failing check is rejected, and with `end_on_reject` the claim ends in
/// the same call.
pub(super) fn apply(
    checkout: Option<&SubmitCheckout>,
    call: Call<'_>,
    prep: &Preparation,
    evidence: &[Evidence],
    ask: &ApplyAsk<'_>,
) -> Outcome {
    match call(&argv(&["submit-attempt", ask.attempt])) {
        (0, out) => match serde_json::from_str::<Settled>(&out) {
            Ok(settled) => return outcome_of_settled(&settled),
            Err(_) if out.contains("not_applied") => {}
            Err(e) => return Outcome::unavailable(format!("cannot tell: submit-attempt: {e}")),
        },
        (_, out) => return Outcome::unavailable(out),
    }
    if checkout.is_none() && !(prep.tree.is_empty() && prep.base.is_empty()) {
        return Outcome::unavailable(
            "cannot tell: this repository names no checkout or landing ref to read the tip's tree and the base from",
        );
    }
    if let Some(c) = checkout {
        match tree_of(c, &prep.tip) {
            Ok(tree) if tree == prep.tree => {}
            Ok(tree) => {
                return Outcome::invalidated(
                    "tip",
                    format!(
                        "{} has tree {tree}, not the {} preparation was judged at; prepare again",
                        prep.tip, prep.tree
                    ),
                )
            }
            Err(e) => return Outcome::unavailable(format!("cannot tell: {e}")),
        }
    }
    if let Some(e) = evidence.iter().find(|e| e.tree != prep.tree) {
        return Outcome::invalidated(
            format!("evidence {}", e.check),
            format!(
                "the evidence for {} inspected tree {}, but {} has tree {}; run {} at {} and apply again",
                e.check, e.tree, prep.tip, prep.tree, e.check, prep.tip
            ),
        );
    }
    if let Some(failed) = evidence.iter().find(|e| e.exit != 0) {
        let rejection = Rejection {
            tip: prep.tip.clone(),
            check: failed.check.clone(),
            message: Some(failed.summary.clone()),
            output_ref: failed.output_ref.clone(),
        };
        return reject(call, prep, ask, &rejection, evidence);
    }
    if let Some(c) = checkout {
        match base_of(c) {
            Ok(base) if base == prep.base => {}
            Ok(base) => {
                return Outcome::invalidated(
                    "base",
                    format!(
                    "the landing ref {} is at {base}, not the {} preparation judged; prepare again",
                    c.landref, prep.base
                ),
                )
            }
            Err(e) => return Outcome::unavailable(format!("cannot tell: {e}")),
        }
    }
    let observed = serde_json::to_string(&prep.observed).unwrap_or_default();
    let (code, out) = call(&argv(&[
        "submit-prepared",
        &prep.bead_id,
        "--attempt",
        ask.attempt,
        "--tip",
        &prep.tip,
        "--observed",
        &observed,
        "--actor",
        ask.actor,
    ]));
    match (code, serde_json::from_str::<Settled>(&out)) {
        (0 | REFUSED, Ok(settled)) => outcome_of_settled(&settled),
        _ => Outcome::unavailable(out),
    }
}

fn reject(
    call: Call<'_>,
    prep: &Preparation,
    ask: &ApplyAsk<'_>,
    rejection: &Rejection,
    evidence: &[Evidence],
) -> Outcome {
    let mut out = rejected_for(rejection);
    if let Outcome::Rejected { diagnostics, .. } = &mut out {
        *diagnostics = evidence
            .iter()
            .filter(|e| e.exit != 0)
            .map(|e| Diagnostic {
                check: e.check.clone(),
                summary: e.summary.clone(),
                output_ref: e.output_ref.clone(),
            })
            .collect();
    }
    if !ask.end_on_reject {
        return out;
    }
    let fence = rev_text(prep.observed.fence);
    let mut parts = vec![
        "reject-attempt",
        &prep.bead_id,
        "--attempt",
        ask.attempt,
        "--fence",
        &fence,
        "--tip",
        &prep.tip,
        "--check",
        &rejection.check,
        "--actor",
        ask.actor,
    ];
    if let Some(m) = &rejection.message {
        parts.extend(["--message", m]);
    }
    if let Some(r) = &rejection.output_ref {
        parts.extend(["--output-ref", r]);
    }
    match call(&argv(&parts)) {
        (0, _) => out,
        (REFUSED, why) => Outcome::invalidated("holder", why),
        (_, why) => Outcome::unavailable(why),
    }
}
