//! What `trigger.groom` decides: file the groomer's hygiene bead when the score over the open
//! work and the landings since the last pass is at its bound, outside the cooldown and with no
//! trigger already open. The snapshot is the answer to [`OBSERVE`]; the filing is a request the
//! store worker runs. The bead, the filing and the labels are shared with the other two triggers.

use std::collections::BTreeMap;

use decider::{Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Values};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "trigger.groom";
pub const STREAM: &str = "task.trigger.groom";
pub const TICK: &str = "trigger.groom.tick";
pub const STATE: &str = "trigger.groom.state";

pub const OBSERVE: &str = "trigger.groom.observe";
pub const FILE: &str = "trigger.groom.file";
pub const EFFECTS: &[&str] = &[OBSERVE, FILE];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_TRIGGER_GROOM_SECS";
pub const THRESHOLD_KEY: &str = "SPIRA_GROOM_THRESHOLD";
/// The lane check expands every repo's lanes column, so it reads all six lane labels.
pub const KEYS: &[&str] = &[
    CADENCE_KEY,
    "SPIRA_SCOPE_LABEL",
    "SPIRA_GROOMER_LABEL",
    THRESHOLD_KEY,
    "SPIRA_RUN",
    "SPIRA_DB",
    "SPIRA_HOME_REPO",
    "SPIRA_REPO_MAP",
    "SPIRA_PLAN_LABEL",
    "SPIRA_INCIDENT_LABEL",
    "SPIRA_MIMIR_LABEL",
    "SPIRA_SPIKE_LABEL",
    "SPIRA_CZAR_LABEL",
];

/// The topic the groomer says its pass on.
pub const PASS_TOPIC: &str = "persona/groom/pass";

pub const TITLE: &str = "Groomer pass — scheduled graph hygiene";
pub const BODY: &str = "Scheduled trigger: the groomer persona will claim this bead, run a hygiene pass over the open bead graph (splitting unsplittable beads, merging duplicates, closing stale premises, correcting mislabelled lanes), and close this bead when finished. See spira/runes/groomer.md for the pass procedure.";

pub const DEADLINE_MS: u64 = 60_000;

/// A bead a trigger files: the fields `bead.sh file` / `bdq create` write today.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bead {
    pub title: String,
    pub kind: String,
    pub priority: u8,
    pub labels: Vec<String>,
    pub body: String,
    pub persona: Option<String>,
    pub repo: Option<String>,
}

/// A trigger's decision over one snapshot: skip with a reason, or file one bead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Skip(String),
    File(Bead),
}

/// What a trigger's file request is handed: the bead, and the labels its guard re-counts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filing {
    pub bead: Bead,
    pub dedup: String,
}

/// The request a trigger makes when it files.
pub fn file_request(name: &str, key: String, bead: Bead, dedup: String, deadline_ms: u64) -> Effect {
    Effect::Request(Request {
        name: name.into(),
        key,
        input: serde_json::to_string(&Filing { bead, dedup }).unwrap_or_default(),
        deadline_ms,
    })
}

/// `<scope>,<label>`, or `<label>` with no scope: the labels a trigger is deduplicated on.
pub fn dedup_labels(config: &BTreeMap<String, String>, label_key: &str) -> String {
    let get = |k: &str| config.get(k).cloned().unwrap_or_default();
    let (scope, label) = (get("SPIRA_SCOPE_LABEL"), get(label_key));
    if scope.is_empty() {
        label
    } else {
        format!("{scope},{label}")
    }
}

/// [`dedup_labels`] as a list, without the empty ones.
pub fn dedup_list(config: &BTreeMap<String, String>, label_key: &str) -> Vec<String> {
    dedup_labels(config, label_key)
        .split(',')
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// What the observe is asked with: the pinned config and the last pass the decider holds.
#[derive(Serialize, Deserialize)]
pub struct Look {
    pub config: BTreeMap<String, String>,
    pub lastpass: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    #[serde(default)]
    pub lastpass: i64,
}

/// What [`OBSERVE`] answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub halted: bool,
    pub open_triggers: Result<u64, String>,
    pub lane_admitted: bool,
    pub lastpass: i64,
    pub live_owing: Result<u64, String>,
    pub landings_since_lastpass: u64,
    pub home_repo: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub cadence_ms: u64,
    /// The pinned config the observe is asked with.
    pub pinned: BTreeMap<String, String>,
}

/// The pinned config a decider whose keys are `keys` is configured from.
pub fn pinned_of(values: &Values, keys: &[&str]) -> Result<BTreeMap<String, String>, String> {
    keys.iter()
        .map(|k| Ok((k.to_string(), values.get(k)?.to_string())))
        .collect()
}

fn number(config: &BTreeMap<String, String>, key: &str) -> Option<i64> {
    config.get(key).and_then(|v| v.trim().parse().ok())
}

/// Seconds of cooldown the cadence gives a pass: no new one is filed sooner after `lastpass`.
fn cooldown_s(config: &BTreeMap<String, String>) -> i64 {
    number(config, CADENCE_KEY).unwrap_or(0)
}

pub fn score(snap: &Snapshot) -> u64 {
    snap.live_owing.as_ref().copied().unwrap_or(0) + snap.landings_since_lastpass
}

/// The idempotency key of a filing made from the pass that ended at `lastpass`.
pub fn filing_key(lastpass: i64) -> String {
    format!("groom-trigger/{lastpass}")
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
    let Some(threshold) = number(config, THRESHOLD_KEY).and_then(|t| u64::try_from(t).ok()) else {
        return Verdict::Skip("unreadable".into());
    };
    if score(snap) < threshold {
        return Verdict::Skip("score".into());
    }
    if snap.lastpass > 0 && now_s - snap.lastpass < cooldown_s(config) {
        return Verdict::Skip("cooldown".into());
    }
    let run = config.get("SPIRA_RUN").cloned().unwrap_or_default();
    let mut labels = dedup_list(config, "SPIRA_GROOMER_LABEL");
    labels.extend([
        format!("delivers:note:{run}/groom.log"),
        "groom-trigger".into(),
    ]);
    Verdict::File(Bead {
        title: TITLE.into(),
        kind: "task".into(),
        priority: 3,
        labels,
        body: BODY.into(),
        persona: Some("groomer".into()),
        repo: Some(snap.home_repo.clone()).filter(|r| !r.is_empty()),
    })
}

/// While the score is at or over its bound, the moment the last pass's cooldown ends, as a time on
/// the clock `now_ms` reads.
pub fn due(snap: &Snapshot, config: &BTreeMap<String, String>, now_ms: u64) -> Option<u64> {
    let threshold = number(config, THRESHOLD_KEY).and_then(|t| u64::try_from(t).ok())?;
    let left_s = snap.lastpass + cooldown_s(config) - (now_ms / 1000) as i64;
    (snap.lastpass > 0 && score(snap) >= threshold && left_s > 0)
        .then(|| now_ms + left_s as u64 * 1000)
}

/// When the latest pass heard finished on `topic` among `delivered` ended, else `held`.
pub fn heard_pass(held: i64, topic: &str, delivered: &[String]) -> i64 {
    #[derive(Deserialize)]
    struct Told {
        topic: String,
        payload: String,
    }
    #[derive(Deserialize)]
    struct Pass {
        state: String,
        at: u64,
        #[allow(dead_code)]
        session: String,
    }
    delivered
        .iter()
        .filter_map(|d| serde_json::from_str::<Told>(d.strip_prefix("topic:")?).ok())
        .filter(|t| t.topic == topic)
        .filter_map(|t| serde_json::from_str::<Pass>(&t.payload).ok())
        .filter(|p| p.state == "finished")
        .filter_map(|p| i64::try_from(p.at).ok())
        .fold(held, i64::max)
}

#[derive(Default)]
pub struct Decide;

/// The turn that asks for the look, shared by the two triggers that hold a last pass.
pub fn look_request(name: &str, config: &BTreeMap<String, String>, lastpass: i64, deadline_ms: u64) -> Effect {
    Effect::Probe(Request {
        name: name.into(),
        key: name.into(),
        input: serde_json::to_string(&Look {
            config: config.clone(),
            lastpass,
        })
        .unwrap_or_default(),
        deadline_ms,
    })
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const ROWS: &'static [decider::Row] = &[decider::Row::Field("lastpass")];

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

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried.clone();
        match input.event {
            Event::Woke => {
                let lastpass = heard_pass(carry.lastpass, PASS_TOPIC, input.delivered);
                Decision {
                    effects: vec![look_request(OBSERVE, &input.config.pinned, lastpass, DEADLINE_MS)],
                    carry: Carry { lastpass },
                    next_wake_ms: Some(input.now_ms + input.config.cadence_ms),
                }
            }
            Event::Answered {
                asked: Asked { name, .. },
                outcome: Outcome::Succeeded(body),
            } if name == OBSERVE => {
                let Ok(snap) = serde_json::from_str::<Snapshot>(body) else {
                    return Decision {
                        effects: vec![],
                        carry,
                        next_wake_ms: None,
                    };
                };
                let config = &input.config.pinned;
                let effects = match judge(&snap, config, (input.now_ms / 1000) as i64) {
                    Verdict::Skip(_) => vec![],
                    Verdict::File(bead) => vec![file_request(
                        FILE,
                        filing_key(snap.lastpass),
                        bead,
                        dedup_labels(config, "SPIRA_GROOMER_LABEL"),
                        DEADLINE_MS,
                    )],
                };
                Decision {
                    effects,
                    carry,
                    next_wake_ms: due(&snap, config, input.now_ms),
                }
            }
            Event::Answered { .. } | Event::Heard { .. } => Decision {
                effects: vec![],
                carry,
                next_wake_ms: None,
            },
        }
    }
}

#[cfg(test)]
mod tests;
