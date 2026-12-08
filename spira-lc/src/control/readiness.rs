//! The readiness verbs on the control store: `publish-readiness`, the dispatcher's pass for
//! every live record, and `mark-rejudge`.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::json;
use spira_config::edges::Gate;
use state_store::{Backend, Request};

use super::state::Call;
use super::store::{Judged, Pass, Store};
use crate::{flag, CANNOT_TELL, REFUSED};

/// The verbs this module answers.
pub const VERBS: &[&str] = &["publish-readiness", "mark-rejudge"];

pub fn run<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let rest = &args[1..];
    let answer = match args.first().map(String::as_str) {
        Some("publish-readiness") => publish(store, rest, call),
        Some("mark-rejudge") => mark_rejudge(store, rest, call),
        other => {
            return (
                CANNOT_TELL,
                format!("{other:?} is not a control-store verb"),
            )
        }
    };
    match answer {
        Ok(out) => (0, out),
        Err((code, e)) => (code, e),
    }
}

type Answer = Result<String, (i32, String)>;

fn cannot_tell(e: impl std::fmt::Display) -> (i32, String) {
    (CANNOT_TELL, format!("cannot tell: {e}"))
}

fn ids(args: &[String], name: &str) -> Vec<String> {
    flag(args, name)
        .map(|s| {
            s.split(',')
                .filter(|x| !x.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Deserialize)]
struct Payload {
    computed_at: String,
    #[serde(default)]
    planning_watermark: Option<String>,
    #[serde(default)]
    judged_at_rev: Option<u64>,
    entries: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    id: String,
    #[serde(default)]
    claimable: bool,
    #[serde(default)]
    blocked_by: Vec<String>,
    #[serde(default)]
    verdict: Option<String>,
    #[serde(default)]
    gates: BTreeMap<String, Option<Gate>>,
}

/// `publish-readiness --json <payload>`: `{computed_at, planning_watermark?, judged_at_rev?,
/// entries: [{id, claimable, blocked_by, gates}]}`, one entry per
/// live record the pass judged, whatever its state.
fn publish<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> Answer {
    let body = flag(args, "--json").ok_or_else(|| {
        (
            CANNOT_TELL,
            "publish-readiness: the payload is missing".into(),
        )
    })?;
    let p: Payload =
        serde_json::from_str(&body).map_err(|e| (REFUSED, format!("publish-readiness: {e}")))?;
    let judged: Vec<Judged> = p
        .entries
        .into_iter()
        .map(|e| Judged {
            id: e.id,
            claimable: e.claimable,
            blocked_by: e.blocked_by,
            verdict: e.verdict,
            gates: e.gates,
        })
        .collect();
    let pass = Pass {
        judged_at: p.computed_at,
        planning_watermark: p.planning_watermark,
        judged_at_rev: p.judged_at_rev,
    };
    let req = Request::new(call.request, "spira-claim", "lc.publish-readiness");
    let rev = store
        .publish_readiness(&judged, &pass, &req)
        .map_err(cannot_tell)?;
    Ok(json!({ "rev": rev }).to_string())
}

/// `mark-rejudge <id> [--blocked-by a,b]`: a planning write changed what the bead's claim reads.
fn mark_rejudge<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> Answer {
    let id = args
        .first()
        .filter(|a| !a.starts_with('-'))
        .ok_or_else(|| (CANNOT_TELL, "mark-rejudge: the bead id is missing".into()))?;
    let req = Request::new(call.request, "spira-lc", "lc.mark-rejudge");
    let rev = store
        .mark_rejudge(id, &ids(args, "--blocked-by"), &req)
        .map_err(cannot_tell)?;
    Ok(json!({ "rev": rev }).to_string())
}

#[cfg(test)]
mod tests;
