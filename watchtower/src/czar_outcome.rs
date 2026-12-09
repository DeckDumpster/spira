//! `--czar-outcome-check` — verifies czar-trigger beads are handled and that the condition
//! they fired for actually cleared after closure (law-measure-the-outcome: the czar closing
//! a bead is evidence the czar ran, not evidence the condition cleared).
//!
//! `classify` is `watchtower-czar-outcome.py` inlined (DESIGN.md §4) — the classifier had
//! exactly one caller, so the extra process fork per sentinel pass bought nothing once the
//! caller itself moved to Rust. The logic is unchanged line-for-line from the python.

use crate::incident::{self, Finding};
use crate::log::{log, parse_iso_utc};
use serde::Deserialize;
use spira_store::lc_call::LcClient;
use spira_store::lc_state;
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone, Deserialize)]
pub struct TriggerBead {
    pub id: String,
    /// The bead's lifecycle state (`spira-lc list`), joined in after the bd read: a czar
    /// trigger is work the czar persona claims, so its state is the machine's, never bd's
    /// `status` (design §3.4, sp-mve9i). Empty when the machine has no row for it.
    #[serde(skip)]
    pub state: String,
    #[serde(default)]
    pub external_ref: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub closed_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Unclaimed { id: String, external_ref: String },
    NotCleared { id: String, external_ref: String },
}

/// The pure classifier: `now_s`/`outcome_mins`/`unclaimed_mins` and the full czar-trigger
/// bead list in, zero or more findings out, one per `incident:queue-*`-refed group.
pub fn classify(
    now_s: i64,
    outcome_mins: i64,
    unclaimed_mins: i64,
    beads: &[TriggerBead],
) -> Vec<Outcome> {
    let out_secs = outcome_mins * 60;
    let unc_secs = unclaimed_mins * 60;

    type Timestamped<'a> = (&'a TriggerBead, Option<i64>, Option<i64>);
    let mut by_ref: std::collections::BTreeMap<String, Vec<Timestamped>> = Default::default();
    for b in beads {
        if !b.external_ref.starts_with("incident:queue-") {
            continue;
        }
        let ct = parse_iso_utc(&b.created_at);
        let cla = parse_iso_utc(&b.closed_at);
        by_ref
            .entry(b.external_ref.clone())
            .or_default()
            .push((b, ct, cla));
    }

    let mut findings = Vec::new();
    for (reference, mut group) in by_ref {
        group.sort_by_key(|(_, ct, _)| ct.unwrap_or(0));
        let (newest, newest_ct, _) = group.last().cloned().unwrap();
        // Not yet handed on by the czar (READY/REWORK/WORKING): the old open/in_progress.
        if !newest.state.is_empty() && !lc_state::past_builder(&newest.state) {
            if let Some(ct) = newest_ct {
                if now_s - ct >= unc_secs {
                    findings.push(Outcome::Unclaimed {
                        id: newest.id.clone(),
                        external_ref: reference.clone(),
                    });
                }
            }
            continue;
        }

        for i in 0..group.len() {
            let (bead, _, cla) = &group[i];
            // The czar handed it on: the old `closed`. No row is no state, never "closed".
            if !lc_state::past_builder(&bead.state) {
                continue;
            }
            let cla = match cla {
                Some(c) => *c,
                None => continue,
            };
            if now_s - cla < out_secs {
                continue;
            }
            let recurred = group[i + 1..]
                .iter()
                .any(|(_, ct, _)| ct.map(|c| c > cla).unwrap_or(false));
            if recurred {
                findings.push(Outcome::NotCleared {
                    id: bead.id.clone(),
                    external_ref: reference.clone(),
                });
                break;
            }
        }
    }
    findings
}

pub struct Cfg {
    pub outcome_mins: i64,
    pub unclaimed_mins: i64,
    pub label: String,
    pub lookback_hours: i64,
}

impl Default for Cfg {
    fn default() -> Self {
        Cfg {
            outcome_mins: 30,
            unclaimed_mins: 10,
            label: "czar-trigger".to_string(),
            lookback_hours: 24,
        }
    }
}

/// The label's open beads and those closed within `lookback_hours`, joined to their lifecycle
/// states. A read that fails is an `Err` carrying the store's text, never an empty list.
pub fn query_beads(
    lc: &LcClient,
    label: &str,
    now: i64,
    lookback_hours: i64,
) -> Result<Vec<TriggerBead>, String> {
    let beads = query_bd(lc, label, now, lookback_hours)?;
    let ids: Vec<String> = beads.iter().map(|b| b.id.clone()).collect();
    let rows = lc_state::list_ids_on(lc, &ids)
        .map_err(|e| format!("cannot read lifecycle state ({e})"))?;
    Ok(join_states(beads, &lc_state::index(rows)))
}

/// Each bead's lifecycle state, by id.
pub fn join_states(
    mut beads: Vec<TriggerBead>,
    lc: &HashMap<String, lc_state::Row>,
) -> Vec<TriggerBead> {
    for b in &mut beads {
        b.state = lc.get(&b.id).map(|r| r.state.clone()).unwrap_or_default();
    }
    beads
}

/// The label's open beads, and its beads closed since `now − lookback`, merged by id. The store
/// refuses a label as a bound on the whole history, so the closed read carries a time window.
fn query_bd(
    lc: &LcClient,
    label: &str,
    now: i64,
    lookback_hours: i64,
) -> Result<Vec<TriggerBead>, String> {
    let since = crate::log::fmt_iso(crate::lc::held_bound(now - lookback_hours * 3600));
    let reads: [&[&str]; 2] = [
        &["--label", label, "--limit", "0", "--json", "--brief"],
        &[
            "--label",
            label,
            "--all",
            "--limit",
            "0",
            "--closed-after",
            &since,
            "--json",
            "--brief",
        ],
    ];
    let mut merged: Vec<TriggerBead> = Vec::new();
    for args in reads {
        let text = crate::lc::content_list_read(lc, args)?;
        let rows: Vec<TriggerBead> =
            serde_json::from_str(&text).map_err(|e| format!("unreadable rows ({e})"))?;
        for r in rows {
            if !merged.iter().any(|m| m.id == r.id) {
                merged.push(r);
            }
        }
    }
    Ok(merged)
}

pub fn run(now: i64, lc: &LcClient, run_dir: &Path, db: &str, home_repo: &str, cfg: &Cfg) {
    let standing = check(now, lc, db, home_repo, cfg, &mut |f| {
        incident::alarm(f);
    });
    if let Some(standing) = standing {
        incident::clear_ended(run_dir, |r| {
            (r.starts_with("incident:czar-unclaimed-")
                || r.starts_with("incident:czar-not-cleared-"))
                && !standing.iter().any(|s| s == r)
        });
    }
}

/// The check with its raise handed in: each finding the classifier returns, as the alarm it
/// files. The references raised are what stands; `None` when the beads could not be read.
fn check(
    now: i64,
    lc: &LcClient,
    db: &str,
    home_repo: &str,
    cfg: &Cfg,
    raise: &mut dyn FnMut(&Finding),
) -> Option<Vec<String>> {
    let mut standing = Vec::new();
    let beads = match query_beads(lc, &cfg.label, now, cfg.lookback_hours) {
        Ok(b) => b,
        Err(e) => {
            log(&format!(
                "watchtower: czar-outcome-check cannot read the trigger beads ({e}) — skipped"
            ));
            return None;
        }
    };
    for finding in classify(now, cfg.outcome_mins, cfg.unclaimed_mins, &beads) {
        match finding {
            Outcome::Unclaimed { id, external_ref } => {
                let body = format!(
                    "Czar-trigger bead {id} (class: {external_ref}) has been open for more than {} minutes without being claimed or closed.\n\nThe czar's calling budget is 5 minutes. If the czar is not running, check: SPIRA_RUNES, the czar rune's RUNE_REACTIVE, and the spira-dwarf-czar unit.\n\nBead: {id}\nClass: {external_ref}\n",
                    cfg.unclaimed_mins
                );
                let f = Finding::new(
                    db,
                    home_repo,
                    &format!("CZAR: trigger bead {id} unclaimed ({external_ref})"),
                    &body,
                )
                .priority(1)
                .reference(format!("incident:czar-unclaimed-{id}"))
                .cause("czar-unclaimed");
                standing.extend(f.reference.clone());
                raise(&f);
                log(&format!(
                    "watchtower: czar-outcome-check filed unclaimed escalation for {id}"
                ));
            }
            Outcome::NotCleared { id, external_ref } => {
                let body = format!(
                    "Czar closed trigger bead {id} (class: {external_ref}) but the condition returned: a newer bead with the same class was filed after the closure, and the outcome window ({}m) has elapsed.\n\nThe czar's action did not hold. Investigate: was the batch actually fixed, or did the same fault recur?\n\nBead: {id}\nClass: {external_ref}\n",
                    cfg.outcome_mins
                );
                let f = Finding::new(
                    db,
                    home_repo,
                    &format!("CZAR: outcome not cleared — condition returned after {id} closed ({external_ref})"),
                    &body,
                )
                .priority(1)
                .reference(format!("incident:czar-not-cleared-{id}"))
                .cause("czar-not-cleared");
                standing.extend(f.reference.clone());
                raise(&f);
                log(&format!(
                    "watchtower: czar-outcome-check filed not-cleared escalation for {id}"
                ));
            }
        }
    }
    if !standing.is_empty() {
        log("watchtower: czar-outcome-check complete");
    }
    Some(standing)
}
