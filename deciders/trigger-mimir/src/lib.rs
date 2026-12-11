//! What `trigger.mimir` decides: file the Mimir retrospective bead when the gap since the last
//! pass, the landings since the watermark or an invalid-closed row calls for one. The snapshot is
//! the answer to [`OBSERVE`]; the filing is a request the store worker runs.

use std::collections::{BTreeMap, HashSet};

use decider::{Ask, Asked, Decider, Decision, Event, Input, Outcome, Values};
use serde::{Deserialize, Serialize};

use crate::trigger_groom::{
    dedup_labels, dedup_list, file_request, heard_pass, look_request, open_triggers, pinned_of,
    trigger_asks, Bead, Config, Verdict,
};

pub const NAME: &str = "trigger.mimir";
pub const STREAM: &str = "task.trigger.mimir";
pub const TICK: &str = "trigger.mimir.tick";
pub const STATE: &str = "trigger.mimir.state";

pub const OBSERVE: &str = "trigger.mimir.observe";
pub const FILE: &str = "trigger.mimir.file";
pub const EFFECTS: &[&str] = &[OBSERVE, FILE];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_TRIGGER_MIMIR_SECS";
pub const GAP_KEY: &str = "SPIRA_MIMIR_MAX_GAP_SECONDS";
pub const KEYS: &[&str] = &[
    CADENCE_KEY,
    "SPIRA_RUN",
    "SPIRA_REPO_MAP",
    "SPIRA_PLAN_LABEL",
    "SPIRA_INCIDENT_LABEL",
    "SPIRA_GROOMER_LABEL",
    "SPIRA_MIMIR_LABEL",
    "SPIRA_SPIKE_LABEL",
    "SPIRA_CZAR_LABEL",
    "SPIRA_SCOPE_LABEL",
    GAP_KEY,
    "SPIRA_MIMIR_LANDING_INTERVAL",
    "SPIRA_MIMIR_MAX_BEADS",
    "SPIRA_METRICS_ENDPOINT",
];

/// The topic the Mimir persona says its pass on.
pub const PASS_TOPIC: &str = "persona/mimir/pass";

// literal-ok: an idempotency-key prefix, not the sweep label
const KEY_PREFIX: &str = "mimir-sweep";
pub const DEADLINE_MS: u64 = 120_000;

/// What [`OBSERVE`] answers: what lies outside the store.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reading {
    pub halted: bool,
    pub lane_admitted: bool,
    pub watermark: i64,
    pub landings_since_watermark: u64,
    pub invalid_closed_raw: String,
}

/// What the decision is made from: the reading, and the store rows the scheduler delivered.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub halted: bool,
    pub open_triggers: Result<u64, String>,
    pub lane_admitted: bool,
    pub lastpass: i64,
    pub watermark: i64,
    pub landings_since_watermark: u64,
    pub invalid_closed_raw: String,
}

/// What the decider keeps between turns: when its newest filing succeeded and the last pass it
/// heard finished.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub filed_at: Option<u64>,
    pub lastpass: i64,
}

pub struct TriggerReason {
    pub time: bool,
    pub landing: bool,
    pub invalid_closed: bool,
}

impl TriggerReason {
    pub fn any(&self) -> bool {
        self.time || self.landing || self.invalid_closed
    }
}

/// Fires when `elapsed` seconds have passed since the last completed pass by `threshold`.
pub fn time_trigger(elapsed_secs: i64, threshold_secs: i64) -> bool {
    elapsed_secs >= threshold_secs
}

/// Fires when the landing count since the watermark reaches the interval.
pub fn landing_trigger(count: u64, threshold: u64) -> bool {
    count >= threshold
}

/// `INVALID-CLOSED <id> ...` / `UNFILED-FOLLOW <id> ...` lines from the detector, deduplicated by
/// bead id (first occurrence wins), `ALLOWED-IC` rows excluded.
pub fn invalid_closed_rows(raw: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    for line in raw.lines() {
        if !(line.starts_with("INVALID-CLOSED ") || line.starts_with("UNFILED-FOLLOW ")) {
            continue;
        }
        let rest = line.split_once(' ').map_or("", |x| x.1);
        let bid = rest.split_whitespace().next().unwrap_or("");
        if !bid.is_empty() && seen.insert(bid.to_string()) {
            rows.push(line.to_string());
        }
    }
    rows
}

/// The comma-joined reason clause for the bead title and description: elapsed, then landings,
/// then invalid-closed rows.
pub fn reason_text(
    r: &TriggerReason,
    elapsed: i64,
    landing_count: u64,
    invalid_closed_n: usize,
) -> String {
    let mut parts = Vec::new();
    if r.time {
        parts.push(format!("{elapsed}s elapsed"));
    }
    if r.landing {
        parts.push(format!("{landing_count} landings"));
    }
    if r.invalid_closed {
        parts.push(format!("{invalid_closed_n} invalid-closed row(s)"));
    }
    parts.join(", ")
}

/// The trigger bead's description.
pub fn description(
    max_beads: u64,
    reason: &str,
    lastpass_ts: i64,
    watermark_ts: i64,
    invalid_closed_rows_text: Option<&str>,
) -> String {
    let mut d = format!(
        "Scheduled trigger: the Mimir persona will claim this bead, run a retrospective pass over the failure distribution, identify recurring failure classes, and cut at most {max_beads} remedy beads. Trigger: {reason} (lastpass ts={lastpass_ts}, watermark ts={watermark_ts}). See spira/runes/mimir.md for the pass procedure."
    );
    if let Some(rows) = invalid_closed_rows_text {
        d.push_str("\n\nClosed-record rows (detect_invalid_closed output):\n");
        d.push_str(rows);
    }
    d
}

/// The decision over one snapshot taken at `now_s` epoch seconds, with `config` the pinned [`KEYS`].
pub fn judge(snap: &Snapshot, config: &BTreeMap<String, String>, now_s: i64) -> Verdict {
    if snap.halted {
        return Verdict::Skip("halted".into());
    }
    match snap.open_triggers {
        Err(_) => return Verdict::Skip("unreadable".into()),
        Ok(n) if n > 0 => return Verdict::Skip("open".into()),
        Ok(_) => {}
    }
    if !snap.lane_admitted {
        return Verdict::Skip("lane".into());
    }
    let num = |k: &str| config.get(k).and_then(|v| v.trim().parse::<i64>().ok());
    let (Some(max_gap), Some(interval), Some(max_beads)) = (
        num(GAP_KEY),
        num("SPIRA_MIMIR_LANDING_INTERVAL"),
        num("SPIRA_MIMIR_MAX_BEADS"),
    ) else {
        return Verdict::Skip("unreadable".into());
    };
    let elapsed = now_s - snap.lastpass;
    let rows = invalid_closed_rows(&snap.invalid_closed_raw);
    let reason = TriggerReason {
        time: time_trigger(elapsed, max_gap),
        landing: landing_trigger(snap.landings_since_watermark, interval.max(0) as u64),
        invalid_closed: !rows.is_empty(),
    };
    if !reason.any() {
        return Verdict::Skip("no-trigger".into());
    }
    let text = reason_text(&reason, elapsed, snap.landings_since_watermark, rows.len());
    let joined = rows.join("\n");
    let body = description(
        max_beads.max(0) as u64,
        &text,
        snap.lastpass,
        snap.watermark,
        reason.invalid_closed.then_some(joined.as_str()),
    );
    let run = config.get("SPIRA_RUN").cloned().unwrap_or_default();
    let mut labels = dedup_list(config, "SPIRA_MIMIR_LABEL");
    labels.push(format!("delivers:note:{run}/mimir.log"));
    Verdict::File(Bead {
        title: format!("Mimir pass — {text}"),
        kind: "task".into(),
        priority: 3,
        labels,
        body,
        persona: None,
        repo: None,
    })
}

/// The idempotency key of a filing made from the pass that ended at `lastpass`.
pub fn filing_key(lastpass: i64) -> String {
    format!("{KEY_PREFIX}/{lastpass}")
}

fn gap_ms(config: &BTreeMap<String, String>) -> Option<u64> {
    config
        .get(GAP_KEY)
        .and_then(|g| g.trim().parse::<u64>().ok())
        .map(|s| s * 1000)
}

/// Whether a filing made at `filed_at` still covers `now` (both ms): at most one Mimir pass is
/// filed per gap. The open-trigger count is the dedupe once the store shows the bead; this covers
/// the bead the store does not show yet, or one closed before its pass ran.
pub fn recently_filed(filed_at: Option<u64>, now: u64, config: &BTreeMap<String, String>) -> bool {
    let gap_ms = gap_ms(config).unwrap_or(0);
    filed_at.is_some_and(|at| now.saturating_sub(at) < gap_ms)
}

/// When the time condition next holds, on the clock `now_ms` reads: the last pass plus the gap
/// while commits wait past the watermark, and the end of the window a recent filing covers while
/// a filing is what the snapshot asks for.
pub fn due(
    snap: &Snapshot,
    config: &BTreeMap<String, String>,
    filed_at: Option<u64>,
    now_ms: u64,
) -> Option<u64> {
    let gap_s = config
        .get(GAP_KEY)
        .and_then(|g| g.trim().parse::<i64>().ok())?;
    let now_s = (now_ms / 1000) as i64;
    let left_s = snap.lastpass + gap_s - now_s;
    let by_time =
        (snap.landings_since_watermark > 0 && left_s > 0).then(|| now_ms + left_s as u64 * 1000);
    let by_filing = filed_at
        .filter(|_| {
            recently_filed(filed_at, now_ms, config)
                && matches!(judge(snap, config, now_s), Verdict::File(_))
        })
        .map(|at| at + gap_s.max(0) as u64 * 1000);
    by_time.into_iter().chain(by_filing).min()
}

#[derive(Default)]
pub struct Decide;

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const ROWS: &'static [decider::Row] = &[
        decider::Row::Field("filed_at"),
        decider::Row::Field("lastpass"),
    ];
    const WATCHES: &'static [decider::Watch] = &[
        decider::Watch::File(decider::Root::Run, "mimir.watermark"),
        decider::Watch::RepoMap,
    ];
    const TOPICS: &'static [&'static str] = &["ref/@land", "world/state", PASS_TOPIC];

    fn min_gap_ms(config: &Config) -> u64 {
        config.cadence_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            cadence_ms: values.positive::<u64>(CADENCE_KEY)? * 1000,
            pinned: pinned_of(values, KEYS)?,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn declares_for(&self, config: &Config) -> Vec<Ask> {
        trigger_asks(&config.pinned, "SPIRA_MIMIR_LABEL")
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried.clone();
        let config = &input.config.pinned;
        let nothing = |carry: Carry| Decision {
            effects: vec![],
            carry,
            next_wake_ms: None,
        };
        match input.event {
            Event::Woke => {
                let lastpass = heard_pass(carry.lastpass, PASS_TOPIC, input.delivered);
                Decision {
                    effects: vec![look_request(OBSERVE, config, lastpass, DEADLINE_MS)],
                    carry: Carry { lastpass, ..carry },
                    next_wake_ms: Some(input.now_ms + input.config.cadence_ms),
                }
            }
            Event::Answered {
                asked: Asked { name, .. },
                outcome: Outcome::Succeeded(_),
            } if name == FILE => Decision {
                effects: vec![],
                carry: Carry {
                    filed_at: Some(input.now_ms),
                    ..carry
                },
                next_wake_ms: gap_ms(config).map(|gap| input.now_ms + gap),
            },
            Event::Answered {
                asked: Asked { name, .. },
                outcome: Outcome::Succeeded(body),
            } if name == OBSERVE => {
                let Ok(reading) = serde_json::from_str::<Reading>(body) else {
                    return nothing(carry);
                };
                let snap = Snapshot {
                    halted: reading.halted,
                    open_triggers: open_triggers(input.facts),
                    lane_admitted: reading.lane_admitted,
                    lastpass: carry.lastpass,
                    watermark: reading.watermark,
                    landings_since_watermark: reading.landings_since_watermark,
                    invalid_closed_raw: reading.invalid_closed_raw,
                };
                let effects = match judge(&snap, config, (input.now_ms / 1000) as i64) {
                    Verdict::Skip(_) => vec![],
                    Verdict::File(_) if recently_filed(carry.filed_at, input.now_ms, config) => {
                        vec![]
                    }
                    Verdict::File(bead) => vec![file_request(
                        FILE,
                        filing_key(snap.lastpass),
                        bead,
                        dedup_labels(config, "SPIRA_MIMIR_LABEL"),
                        DEADLINE_MS,
                    )],
                };
                Decision {
                    effects,
                    next_wake_ms: due(&snap, config, carry.filed_at, input.now_ms),
                    carry,
                }
            }
            Event::Answered { .. } | Event::Heard { .. } => nothing(carry),
        }
    }
}

#[cfg(test)]
mod tests;
