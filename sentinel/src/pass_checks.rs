//! Pure checks over one pass's snapshot that stay in `sentinel-pass`: stale ask holds (CHECK 2d),
//! landed red trackers (CHECK 3c) and the rows a pass must read. Nothing here does IO: what a
//! check needs from outside the snapshot is an argument.

use std::collections::{BTreeSet, HashMap, HashSet};

use spira_config::nonwork::{self, Kind};
use spira_store::lc_state;

use crate::model::{Bead, LcRow};

/// The beads and the lifecycle rows of one pass, indexed: what every check below reads.
pub struct View<'a> {
    pub beads: &'a [Bead],
    pub rows: &'a [LcRow],
    by_id: HashMap<&'a str, &'a Bead>,
    state: HashMap<&'a str, &'a str>,
    own_work: HashSet<String>,
}

impl<'a> View<'a> {
    pub fn new(beads: &'a [Bead], rows: &'a [LcRow]) -> View<'a> {
        // `store.rs` `set_lc`: a bead with a recorded tip, or one a live row's stack names.
        let own_work = rows
            .iter()
            .flat_map(|r| {
                let own = r.tip.iter().map(|_| r.bead_id.clone());
                let prereqs = (!lc_state::is_terminal(&r.state)).then(|| r.stack.iter().cloned());
                own.chain(prereqs.into_iter().flatten()).collect::<Vec<_>>()
            })
            .collect();
        View {
            beads,
            rows,
            by_id: beads.iter().map(|b| (b.id.as_str(), b)).collect(),
            state: rows
                .iter()
                .map(|r| (r.bead_id.as_str(), r.state.as_str()))
                .collect(),
            own_work,
        }
    }

    pub fn get(&self, id: &str) -> Option<&'a Bead> {
        self.by_id.get(id).copied()
    }

    /// The bead's lifecycle state; `None` when the machine has no row for it.
    pub fn lc_state(&self, id: &str) -> Option<&'a str> {
        self.state.get(id).copied()
    }

    pub fn has_own_work(&self, id: &str) -> bool {
        self.own_work.contains(id)
    }
}

/// The `blocks` targets of the beads carrying `label` that `has_row` does not know.
pub fn unread_blockers(beads: &[Bead], label: &str, has_row: &dyn Fn(&str) -> bool) -> Vec<String> {
    let mut ids: Vec<String> = beads
        .iter()
        .filter(|b| b.has(label))
        .flat_map(|b| {
            b.dependencies
                .iter()
                .filter(|d| d.r#type.as_deref() == Some("blocks"))
                .filter_map(|d| d.target().map(str::to_string))
        })
        .filter(|id| !has_row(id))
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

// ---------------------------------------------------------------------------------------------
// CHECK 2d (`holds.rs`).

pub const WORK_BEAD_LABEL: &str = "work-bead:";
const RAPID_RECUR: &str = "rapid-recur:";

/// The machine condition an ask hold's reason states, in its producer's wording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Condition {
    Unmapped(String),
    RapidRecur,
}

pub fn condition(reason: &str) -> Option<Condition> {
    if reason.starts_with(RAPID_RECUR) {
        return Some(Condition::RapidRecur);
    }
    let (name, rest) = reason.strip_prefix("repo:")?.split_once(" has no ")?;
    (!name.is_empty() && !name.contains(char::is_whitespace) && rest.ends_with(" entry"))
        .then(|| Condition::Unmapped(name.to_string()))
}

/// The repository names the unmapped-repo holds among `rows` wait on: what the caller resolves.
pub fn unmapped_repos(rows: &[LcRow]) -> BTreeSet<String> {
    rows.iter()
        .filter(|r| r.holds.iter().any(|h| h == "ask"))
        .filter_map(|r| match r.reason.as_deref().and_then(condition) {
            Some(Condition::Unmapped(n)) => Some(n),
            _ => None,
        })
        .collect()
}

fn ask_open(v: &View, id: &str, ask_label: &str) -> bool {
    let tag = format!("{WORK_BEAD_LABEL}{id}");
    let open = |status: &str| !nonwork::is_closed(Kind::Ask, status);
    let Some(b) = v.get(id) else { return true };
    if b.has(ask_label) {
        return true;
    }
    if v.beads.iter().any(|a| open(&a.status) && a.has(&tag)) {
        return true;
    }
    b.dependencies.iter().filter_map(|d| d.target()).any(|t| {
        v.get(t)
            .is_some_and(|a| open(&a.status) && a.has(ask_label))
    })
}

/// `holds.rs` `stale_ask_holds`: `(bead, why)` for every ask hold to withdraw.
pub fn stale_ask_holds(
    v: &View,
    ask_label: &str,
    now: i64,
    grace: i64,
    repo_resolves: &dyn Fn(&str) -> bool,
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for r in v.rows.iter().filter(|r| r.holds.iter().any(|h| h == "ask")) {
        let aged = r.updated_at.is_some_and(|t| now - t >= grace);
        let why = match r.reason.as_deref().and_then(condition) {
            Some(Condition::Unmapped(name)) if repo_resolves(&name) => {
                Some(format!("repo:{name} now resolves in the map"))
            }
            Some(Condition::RapidRecur) if aged => {
                Some(format!("rapid-recur hold is {grace}s old — retried"))
            }
            _ if aged && !ask_open(v, &r.bead_id, ask_label) => {
                Some("no open ask remains".to_string())
            }
            _ => None,
        };
        if let Some(w) = why {
            out.push((r.bead_id.clone(), w));
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// CHECK 3 (`pass.rs` `check3`).

// ---------------------------------------------------------------------------------------------
// CHECK 3c (`open_children.rs`, `red_trackers.rs`).

/// `red_trackers.rs` `decide`: trackers whose every `blocks` dependency is LANDED, with those.
pub fn landed_red_trackers(v: &View, label: &str) -> Vec<(String, Vec<String>)> {
    if label.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for b in v.beads.iter().filter(|b| b.has(label)) {
        if v.lc_state(&b.id).is_none_or(lc_state::is_terminal) {
            continue;
        }
        let fixes: Vec<String> = b
            .dependencies
            .iter()
            .filter(|d| d.r#type.as_deref() == Some("blocks"))
            .filter_map(|d| d.target().map(str::to_string))
            .collect();
        if !fixes.is_empty() && fixes.iter().all(|f| v.lc_state(f) == Some("LANDED")) {
            out.push((b.id.clone(), fixes));
        }
    }
    out
}

/// The close reason `close_landed_red_trackers` writes.
pub fn red_tracker_reason(fixes: &[String]) -> String {
    format!(
        "No code change: every failure this tracker names is fixed by a landed bead ({}).",
        fixes.join(", ")
    )
}

// ---------------------------------------------------------------------------------------------
// CHECK 8 (`judge.rs`).

