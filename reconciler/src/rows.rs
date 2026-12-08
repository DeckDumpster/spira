//! Where each structural row's desired side lives. A row's desired value is a read of the store
//! (a prefix its watch names, or a view the projection serves) or an operator's config key,
//! never a literal in the check and never a second document.

use std::sync::Arc;

pub mod duties;
pub mod transitions;
pub mod world;

use reconciler_engine::table::{Awaiting, Judgement, Observation, Parts, Reads, Stepped, Wake};
use serde_json::json;
use store_view::{Polled, Projection};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Desired {
    /// Store keys under these prefixes; a change under one wakes the row.
    Prefixes(&'static [&'static str]),
    /// A view the projection serves, by the name of its read.
    View(&'static str),
    /// Operator config keys, read at start with no fallback.
    Config(&'static [&'static str]),
}

pub struct Declared {
    pub row: &'static str,
    pub desired: &'static [Desired],
}

/// The duties that are rows of the engine.
pub const DUTY_ROWS: [&str; 16] = [
    "units",
    "fleet",
    "lc-orphans",
    "batch-landed",
    "queue-mergeable",
    "queue-stranded-runs",
    "junk-row",
    "disk",
    "hold-lift",
    "cockpit",
    "release",
    "untagged-images",
    "queue-lock-age",
    "epic-edges",
    "main-health",
    transitions::NAME,
];

/// One entry per row.
pub const DECLARED: [Declared; 16] = [
    Declared {
        row: "units",
        desired: &[Desired::Config(&["SPIRA_RELEASES"])],
    },
    Declared {
        row: "fleet",
        desired: &[
            Desired::Prefixes(&["lifecycle/", "readiness/"]),
            Desired::View("ready_counts"),
            Desired::Config(&["SPIRA_MAX_LIVE_DWARVES", "SPIRA_MAX_DWARVES"]),
        ],
    },
    Declared {
        row: "cockpit",
        desired: &[Desired::Config(&["COCKPIT_DASHBOARDS", "COCKPIT_SESSIONS"])],
    },
    Declared {
        row: "release",
        desired: &[Desired::Config(&["SPIRA_RELEASES"])],
    },
    Declared {
        row: "disk",
        desired: &[Desired::Config(&[
            "SPIRA_DISK_PATHS",
            "SPIRA_DISK_FLOOR_PCT",
        ])],
    },
    Declared {
        row: "untagged-images",
        desired: &[Desired::Config(&["SPIRA_UNTAGGED_IMAGES_MAX"])],
    },
    Declared {
        row: "queue-mergeable",
        desired: &[
            Desired::Prefixes(&["batches/"]),
            Desired::View("batch_view"),
            Desired::Config(&["SPIRA_REPO_MAP"]),
        ],
    },
    Declared {
        row: "queue-lock-age",
        desired: &[Desired::Config(&["SPIRA_PREFLIGHT_WALL_SECS"])],
    },
    Declared {
        row: "queue-stranded-runs",
        desired: &[Desired::Config(&[
            "SPIRA_STRANDED_RUNNER_MIN_AGE",
            "SPIRA_RECONCILER_CANCEL_WAIT_SECS",
        ])],
    },
    Declared {
        row: "lc-orphans",
        desired: &[
            Desired::Prefixes(&["lifecycle/", "batches/"]),
            Desired::View("round_view"),
        ],
    },
    Declared {
        row: "batch-landed",
        desired: &[
            Desired::Prefixes(&["batches/"]),
            Desired::View("batch_view_ended"),
        ],
    },
    Declared {
        row: "junk-row",
        desired: &[Desired::Prefixes(&["lifecycle/"])],
    },
    Declared {
        row: transitions::NAME,
        desired: &[Desired::Prefixes(&["lifecycle/"])],
    },
    Declared {
        row: "epic-edges",
        desired: &[Desired::Prefixes(&["planning/"])],
    },
    Declared {
        row: "hold-lift",
        desired: &[Desired::Prefixes(&["lifecycle/"])],
    },
    Declared {
        row: "main-health",
        desired: &[Desired::Config(&[
            "SPIRA_MAIN_HEALTH_ACTIVATION_GRACE_SECS",
            "SPIRA_MAIN_HEALTH_FENCE_DEADLINE_SECS",
        ])],
    },
];

pub fn declared(row: &str) -> Option<&'static Declared> {
    DECLARED.iter().find(|d| d.row == row)
}

/// Every config key some row's desired side reads.
pub fn config_keys() -> Vec<&'static str> {
    let mut keys: Vec<&'static str> = DECLARED
        .iter()
        .flat_map(|d| d.desired.iter())
        .filter_map(|d| {
            if let Desired::Config(k) = d {
                Some(*k)
            } else {
                None
            }
        })
        .flatten()
        .copied()
        .collect();
    keys.sort_unstable();
    keys.dedup();
    keys
}

/// What wakes a row: the store prefixes its desired side lives under.
pub fn reads_of(row: &str) -> Reads {
    let prefixes = declared(row)
        .into_iter()
        .flat_map(|d| d.desired.iter())
        .filter_map(|d| {
            if let Desired::Prefixes(p) = d {
                Some(*p)
            } else {
                None
            }
        })
        .flatten()
        .map(|p| p.to_string())
        .collect();
    Reads {
        prefixes,
        ..Reads::default()
    }
}

/// The fleet row: what should be live is what is live plus the work the claim view judged claimable,
/// bounded by the ceiling's headroom. A projection that cannot vouch for its picture leaves the desired side unreadable,
/// which the engine takes as unknown and takes no step on.
pub fn fleet_row(
    projection: Arc<Projection>,
    ceiling: i64,
    live: impl Fn() -> Result<i64, String> + Send + 'static,
    start: impl FnMut(i64) + Send + 'static,
    judge_after_ms: u64,
) -> Parts {
    fleet_row_over(
        move || Some(projection.clone()),
        ceiling,
        live,
        start,
        judge_after_ms,
    )
}

/// The fleet row over a projection found each time it looks, for a process that installs its own after the rows are described.
pub fn fleet_row_over(
    projection: impl Fn() -> Option<Arc<Projection>> + Send + 'static,
    ceiling: i64,
    live: impl Fn() -> Result<i64, String> + Send + 'static,
    mut start: impl FnMut(i64) + Send + 'static,
    judge_after_ms: u64,
) -> Parts {
    let live = Arc::new(std::sync::Mutex::new(live));
    let live_for_desired = live.clone();
    let stepped_on = Arc::new(std::sync::Mutex::new(String::new()));
    let said = stepped_on.clone();
    Parts::named("fleet")
        .desired(move || {
            let counts = projection()?.ready_counts().ok()?.value;
            let live = (live_for_desired.lock().unwrap_or_else(|p| p.into_inner()))().ok()?;
            let headroom = (ceiling - live).max(0);
            let startable = i64::try_from(counts.judged_claimable).ok()?.min(headroom);
            *said.lock().unwrap_or_else(|p| p.into_inner()) = format!(
                "claimable {}, judged {}, headroom {headroom}",
                counts.claimable, counts.judged_claimable
            );
            Some(json!(live + startable))
        })
        .observe(
            move || match (live.lock().unwrap_or_else(|p| p.into_inner()))() {
                Ok(n) => Observation::Known(json!(n)),
                Err(why) => Observation::Unknown(why),
            },
        )
        .gap(|desired, observed| {
            (desired.as_i64().unwrap_or(0) - observed.as_i64().unwrap_or(0)).max(0) as f64
        })
        .step("fleet", move |gap| {
            start(gap as i64);
            let why = stepped_on.lock().unwrap_or_else(|p| p.into_inner()).clone();
            Stepped {
                label: format!("call ({why})"),
                expected_gap: 0.0,
                horizon_ms: judge_after_ms,
            }
        })
        .judge(|awaiting: &Awaiting, now| {
            if now <= awaiting.expected_gap {
                Judgement::Effective
            } else {
                Judgement::Ineffectual
            }
        })
        .reads(reads_of("fleet"))
}

/// What one poll of the projection wakes: each key an applied watch named wakes the rows that read
/// it; a reload may have moved anything, so it wakes every row.
pub fn wakes(polled: &Polled) -> Vec<Wake> {
    match polled {
        Polled::Quiet { .. } => Vec::new(),
        Polled::Applied { keys, .. } => keys.iter().cloned().map(Wake::Store).collect(),
        Polled::Reloaded { .. } => vec![Wake::Backstop],
    }
}

#[cfg(test)]
mod tests;
