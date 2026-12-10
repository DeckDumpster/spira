//! `dwell --window <w> [--landed-after <t>]`: each live item's state and entry time, the newest
//! Claim, Submit, Deliver and Delivered of each repo inside the window, and the landings after `t`.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::storefacts::{flag, Asked};
use lifecycle::bead::BeadState;

pub(crate) fn answer(at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["dwell", args @ ..] = argv else {
        return None;
    };
    Some(dwell(at, args))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Claim,
    Submit,
    Deliver,
    Delivered,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Claim => "Claim",
            Kind::Submit => "Submit",
            Kind::Deliver => "Deliver",
            Kind::Delivered => "Delivered",
        }
    }

    /// The event a move between two states is the world's record of.
    fn of(from: &str, to: &str) -> Option<Kind> {
        match (BeadState::from_str(from), BeadState::from_str(to)?) {
            (_, BeadState::Landed) => Some(Kind::Delivered),
            (_, BeadState::InDelivery) => Some(Kind::Deliver),
            (_, BeadState::Submitted) => Some(Kind::Submit),
            (Some(BeadState::Ready | BeadState::Rework), BeadState::Working) => Some(Kind::Claim),
            _ => None,
        }
    }
}

fn waiting(state: BeadState) -> bool {
    matches!(
        state,
        BeadState::Ready
            | BeadState::Working
            | BeadState::Submitted
            | BeadState::Certified
            | BeadState::InDelivery
            | BeadState::Rework
    )
}

fn dwell(at: &Asked, args: &[&str]) -> Result<String, String> {
    let number = |name: &str| -> Result<Option<u64>, String> {
        flag(args, name)
            .map(|v| v.parse().map_err(|e| format!("dwell {name} {v:?}: {e}")))
            .transpose()
    };
    let window = number("--window")?.unwrap_or(21_600);
    let landed_after = number("--landed-after")?;
    let (now_s, lc) = (at.world.now() / 1000, at.world.lc());
    let horizon = now_s.saturating_sub(window);
    let beads: Vec<Value> = lc
        .rows
        .values()
        .filter(|r| waiting(r.state))
        .map(|r| {
            json!({
                "id": r.bead_id,
                "repo": lc.repo_of(&r.bead_id),
                "state": r.state.as_str(),
                "since": r.since.unwrap_or(0),
                "ask_held": false,
                "held": !r.holds.is_empty(),
                "tip": r.tip,
            })
        })
        .collect();
    let mut last: BTreeMap<&str, BTreeMap<&'static str, u64>> = BTreeMap::new();
    let mut landed: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
    for (at_ms, id, from, to) in &lc.history {
        let (when, repo) = (at_ms / 1000, lc.repo_of(id));
        let Some(kind) = Kind::of(from, to) else {
            continue;
        };
        if when >= horizon {
            let newest = last.entry(repo).or_default().entry(kind.name()).or_default();
            *newest = (*newest).max(when);
        }
        if kind == Kind::Delivered && landed_after.is_some_and(|t| when > t) {
            landed
                .entry(repo)
                .or_default()
                .push(json!({ "at": when, "commit": "" }));
        }
    }
    Ok(json!({
        "now": now_s,
        "window_s": window,
        "horizon": horizon,
        "complete": true,
        "beads": beads,
        "last": last,
        "landed_after": landed,
    })
    .to_string())
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(tgi5rqu)]
    #[test]
    fn a_window_that_is_not_a_number_is_refused() {
        assert!(told(&["dwell", "--window", "soon"]).is_err_and(|why| why.contains("dwell --window")));
    }
}
