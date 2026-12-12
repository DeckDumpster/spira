//! `bias set <rule>… --actor A | show | clear`: the operator's order of groups, one row.

use std::collections::{BTreeMap, BTreeSet};

use lifecycle::bead::BeadState;
use spira_claim::groups::Matchable;
use spira_claim::rank::ReadyRow;
use spira_store::bias::{Bias, Standing};
use state_store::{Backend, Request};

use super::{cannot_tell, Call};
use crate::control::claimable::{self, Verdict};
use crate::control::store::Store;
use crate::{flag, CANNOT_TELL, REFUSED};

/// The verbs this module answers.
pub const VERBS: &[&str] = &["bias"];

const USAGE: &str = "usage: bias set <rule>... --actor A | show | groups | clear --actor A";
const KINDS: [&str; 4] = ["issues", "request", "epic", "label"];
const FORMS: &str = "issues:<repo>, request:<id>, epic:<id>, label:<label>";

/// Why `rule` is not a rule, or `None` when it is well formed.
fn malformed(rule: &str) -> Option<String> {
    if rule == "rest" {
        return Some("`rest` is always last and cannot be named".into());
    }
    let Some((kind, value)) = rule.split_once(':') else {
        return Some("it has no `<kind>:<value>` form".into());
    };
    if !KINDS.contains(&kind) {
        return Some(format!("{kind:?} is not a kind"));
    }
    if value.is_empty() {
        return Some("it has no value".into());
    }
    if value.chars().any(char::is_whitespace) {
        return Some("its value holds whitespace".into());
    }
    None
}

fn refusal(why: String) -> (i32, String) {
    (
        REFUSED,
        format!("refused: {why}; valid rules are {FORMS}; nothing was set"),
    )
}

fn check(rules: &[String]) -> Result<(), (i32, String)> {
    if rules.is_empty() {
        return Err((
            REFUSED,
            "refused: no rules given; to remove the bias run: bias clear".into(),
        ));
    }
    for (i, rule) in rules.iter().enumerate() {
        if let Some(why) = malformed(rule) {
            return Err(refusal(format!("bias rule {rule:?}: {why}")));
        }
        if rules[..i].contains(rule) {
            return Err(refusal(format!("bias rule {rule:?} is given twice")));
        }
    }
    Ok(())
}

/// The arguments after `set` that are not `--actor` and its value.
fn rules_of(rest: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut words = rest.iter();
    while let Some(w) = words.next() {
        if w == "--actor" {
            words.next();
        } else {
            out.push(w.clone());
        }
    }
    out
}

/// The states a record holds while its item is not LANDED, SUPERSEDED, DROPPED or DONE.
const LIVE: [BeadState; 7] = [
    BeadState::Open,
    BeadState::Ready,
    BeadState::Working,
    BeadState::Submitted,
    BeadState::Certified,
    BeadState::InDelivery,
    BeadState::Rework,
];

/// What each group of the bias holds, and where the next claim goes: `null` with no bias.
fn groups<B: Backend>(store: &Store<B>, call: &Call) -> Result<Option<Standing>, String> {
    let Some(bias) = store.bias().map_err(|e| format!("bias/current: {e}"))? else {
        return Ok(None);
    };
    let rev = store.contract().head().map_err(|e| e.to_string())?;
    let live: Vec<_> = store
        .records_page(rev, Some(&LIVE), None, None, None, |_| true)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|r| r.value)
        .collect();
    let queued: Vec<_> = live
        .iter()
        .filter(|r| matches!(r.row.state, BeadState::Ready | BeadState::Rework))
        .cloned()
        .collect();
    let (_, views) = claimable::view(store, rev, queued, call.inputs, call.now)?;
    let ids: Vec<String> = live.iter().map(|r| r.row.bead_id.clone()).collect();
    let live_ids: BTreeSet<&String> = ids.iter().collect();
    let (mut rows, mut origins): (BTreeMap<_, _>, BTreeMap<_, _>) = read_items(call, &ids)?
        .into_iter()
        .partition(|(id, _)| live_ids.contains(id));
    let parent_ids: Vec<String> = rows
        .values()
        .filter_map(|r| r.parent.clone())
        .filter(|p| !rows.contains_key(p))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    origins.extend(read_items(call, &parent_ids)?);
    let parents = origins;
    let repair_labels = repair_labels()?;
    let items: Vec<Matchable> = live
        .iter()
        .filter_map(|rec| {
            let mut row = rows.remove(&rec.row.bead_id)?;
            row.express = rec.row.express;
            Some(Matchable {
                claimable: views
                    .get(&rec.row.bead_id)
                    .is_some_and(|v| v.verdict == Verdict::Claimable),
                rework: rec.row.state == BeadState::Rework
                    && rec.row.tip.is_some()
                    && rec.row.holds.is_empty(),
                waiting_since: rec.row.since,
                row,
            })
        })
        .collect();
    Ok(Some(spira_claim::groups::standing(
        &bias.value.rules,
        &parents,
        &repair_labels,
        &items,
        call.now,
    )))
}

/// The labels that mark an item a repair; a key that does not resolve refuses, named.
fn repair_labels() -> Result<Vec<String>, String> {
    [
        "SPIRA_INCIDENT_LABEL",
        "SPIRA_RED_TRACKER_LABEL",
        "SPIRA_MENDER_LABEL",
    ]
    .iter()
    .map(|key| spira_config::process::cfg(key))
    .collect()
}

fn read_items(call: &Call, ids: &[String]) -> Result<BTreeMap<String, ReadyRow>, String> {
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let items = call.inputs.claim_items(ids)?;
    let rows = spira_claim::rank::parse_ready(&serde_json::Value::Array(items).to_string())?;
    Ok(rows.into_iter().map(|r| (r.id.clone(), r)).collect())
}

pub fn run<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let rest = args.get(2..).unwrap_or_default();
    let req = |actor: &str| Request::new(call.request, actor, "lc.bias");
    match args.get(1).map(String::as_str) {
        Some("set") => {
            let Some(actor) = flag(rest, "--actor").filter(|a| !a.trim().is_empty()) else {
                return (CANNOT_TELL, USAGE.into());
            };
            let rules = rules_of(rest);
            if let Err(refused) = check(&rules) {
                return refused;
            }
            let bias = Bias {
                rules,
                set_by: actor.clone(),
                set_at: call.now,
            };
            match store.set_bias(&bias, &req(&actor)) {
                Ok(_) => (0, serde_json::json!(bias).to_string()),
                Err(e) => cannot_tell(e),
            }
        }
        Some("show") => match store.bias() {
            Ok(b) => (0, serde_json::json!(b.map(|b| b.value)).to_string()),
            Err(e) => cannot_tell(e),
        },
        Some("groups") => match groups(store, call) {
            Ok(standing) => (0, serde_json::json!(standing).to_string()),
            Err(e) => (CANNOT_TELL, format!("cannot tell: bias groups: {e}")),
        },
        Some("clear") => {
            let Some(actor) = flag(rest, "--actor").filter(|a| !a.trim().is_empty()) else {
                return (CANNOT_TELL, USAGE.into());
            };
            match store.clear_bias(&req(&actor)) {
                Ok(was) => (0, serde_json::json!(was).to_string()),
                Err(e) => cannot_tell(e),
            }
        }
        _ => (CANNOT_TELL, USAGE.into()),
    }
}

#[cfg(test)]
mod tests;
