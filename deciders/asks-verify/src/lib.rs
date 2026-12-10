//! What `asks.verify` decides: from the open ask-labelled beads the store listed, which asks to
//! check; from a check's answer, whether to close the ask; from the close, which work beads to
//! withdraw it from. The check is a probe request answered by the host's runner; the close and
//! each withdraw are requests answered by the row's runners.

use std::collections::{BTreeMap, BTreeSet};

use conditions::{fnv1a, Standing, Watching};
use decider::{Arg, Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Row, Values};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "asks.verify";
pub const STREAM: &str = "task.asks.verify";
pub const TICK: &str = "asks.verify.tick";
pub const STATE: &str = "asks.verify.state";

pub const CHECK: &str = "asks.verify.check";
pub const CLOSE: &str = "asks.verify.close";
pub const WITHDRAW: &str = "asks.verify.withdraw";
pub const WATCH_PUBLISH: &str = decider::PUBLISH;
pub const STORE_CALL: &str = decider::STORE_CALL;
pub const EFFECTS: &[&str] = &[CHECK, CLOSE, WITHDRAW, STORE_CALL, WATCH_PUBLISH];

/// Work-bead states a withdraw skips.
pub const TERMINAL: &[&str] = &["LANDED", "SUPERSEDED", "DROPPED", "DONE"];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_ASKS_VERIFY_SECS";
pub const LABEL_KEY: &str = "SPIRA_ASK_LABEL";
pub const TIMEOUT_KEY: &str = "SPIRA_VERIFY_TIMEOUT";
pub const KEYS: &[&str] = &[CADENCE_KEY, "SPIRA_DB", LABEL_KEY, TIMEOUT_KEY];

/// The open ask-labelled beads, as the store lists them.
pub const ASKS: &str = "asks";

const STORE_MS: u64 = 15_000;
const DEFAULT_TIMEOUT_SECS: u64 = 120;

/// An open ask that carries a check.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AskRow {
    pub id: String,
    pub works: Vec<String>,
    /// The `VERIFY:` command.
    pub cmd: String,
}

/// The input of a check, a close and a withdraw.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    pub id: String,
    pub work: String,
    pub reason: String,
    pub cmd: String,
    pub timeout_secs: u64,
}

/// What the check's runner answers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckOutcome {
    pub id: String,
    pub rc: i32,
    pub output: String,
}

/// Per ask.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Open,
    Checking,
    Satisfied,
    Closed,
    Withdrawn,
    StillOpen,
}

/// `state × event → state` per ask.
pub const TRANSITIONS: &[(Phase, &str, Phase)] = &[
    (Phase::Open, "check", Phase::Checking),
    (Phase::StillOpen, "check", Phase::Checking),
    (Phase::Checking, "rc:0", Phase::Satisfied),
    (Phase::Checking, "rc:nonzero", Phase::StillOpen),
    (Phase::Satisfied, "close:ok", Phase::Closed),
    (Phase::Closed, "states:read", Phase::Withdrawn),
    (Phase::Withdrawn, "withdraw:ok", Phase::Open),
];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub asks: BTreeMap<String, Phase>,
    /// Each ask in flight as last listed: its command (the close reason quotes it) and the work
    /// beads a satisfied close withdraws.
    pub checks: BTreeMap<String, AskRow>,
    pub watch: Watching,
}

/// The declared keys' values, read once.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub gap_ms: u64,
    pub label: String,
    pub timeout_secs: u64,
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Decide {
    /// The decider reading the asks that carry `label`.
    pub fn labelled(label: &str) -> Decide {
        Decide {
            asks: vec![Ask::read(
                ASKS,
                ["content", "list", "--limit", "0", "--json", "--label-any"]
                    .map(Arg::text)
                    .into_iter()
                    .chain([Arg::text(label)])
                    .collect(),
            )],
        }
    }
}

impl Default for Decide {
    fn default() -> Self {
        Decide::labelled("")
    }
}

/// The read of the lifecycle states of `works`, unjournaled: asked of the store as it prints them.
fn states_probe(works: &[String]) -> Effect {
    let joined = works.join(",");
    Effect::Probe(Request::store_call(
        &format!("{NAME}/states"),
        &["list", "--ids", &joined],
        STORE_MS,
    ))
}

fn request(name: &str, key: String, job: &Job, deadline_ms: u64) -> Request {
    Request {
        name: name.into(),
        key,
        input: serde_json::to_string(job).unwrap_or_default(),
        deadline_ms,
    }
}

/// The close reason, the evidence cut at 400 bytes on a char boundary.
pub fn close_reason(cmd: &str, output: &str) -> String {
    let mut end = output.len().min(400);
    while !output.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "Verified already done — its own VERIFY check now passes: {cmd} → exit 0. Evidence: {}",
        &output[..end]
    )
}

fn mislabelled_line((id, kind, title): &(String, String, String)) -> String {
    format!("MISLABELLED {id} ({kind}) — {title}: an {kind} cannot be answered; strip the ask label or write the question")
}

/// The `VERIFY:` command in a description: the first line that reads `VERIFY: <cmd>`.
pub fn verify_cmd(description: &str) -> Option<String> {
    description.lines().find_map(|l| {
        l.trim_start()
            .strip_prefix("VERIFY:")
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty())
    })
}

/// Two passes over one `content list --json` answer: the ask-labelled non-epic beads that carry
/// a check, and the ask-labelled epics. The store lists no closed bead without being asked to.
pub fn parse_rows(
    doc: &serde_json::Value,
    label: &str,
) -> (Vec<AskRow>, Vec<(String, String, String)>) {
    let rows = doc
        .as_array()
        .or_else(|| doc["issues"].as_array())
        .cloned()
        .unwrap_or_default();
    let (mut asks, mut bogus) = (vec![], vec![]);
    for r in rows {
        let labels: Vec<&str> = r["labels"]
            .as_array()
            .map(|a| a.iter().filter_map(|l| l.as_str()).collect())
            .unwrap_or_default();
        if !labels.contains(&label) {
            continue;
        }
        let id = r["id"].as_str().unwrap_or_default().to_string();
        let kind = r["issue_type"].as_str().unwrap_or_default();
        if kind == "epic" {
            let title = r["title"].as_str().unwrap_or_default();
            bogus.push((id, kind.to_string(), title.chars().take(60).collect()));
            continue;
        }
        if let Some(cmd) = verify_cmd(r["description"].as_str().unwrap_or_default()) {
            let works = labels
                .iter()
                .filter_map(|l| l.strip_prefix("work-bead:"))
                .filter(|w| !w.is_empty())
                .map(str::to_string)
                .collect();
            asks.push(AskRow { id, works, cmd });
        }
    }
    (asks, bogus)
}

type Turn = (Carry, Vec<Effect>);

impl Decide {
    /// One check per listed ask that is not yet satisfied; each mislabelled epic is a condition.
    fn listed(&self, input: &Input<'_, Carry, Config>) -> Turn {
        let carry = input.carried;
        let unchanged = || (carry.clone(), vec![]);
        let Ok(facts) = input.facts else {
            return unchanged();
        };
        let Ok(text) = facts.read(ASKS) else {
            return unchanged();
        };
        let Ok(doc) = serde_json::from_str::<serde_json::Value>(text) else {
            return unchanged();
        };
        let (asks, mislabelled) = parse_rows(&doc, &input.config.label);
        let mut next = carry.clone();
        let mut effects = vec![];
        let held = mislabelled
            .iter()
            .map(|m| -> Standing { carry.watch.kept(&m.0, &m.0, || mislabelled_line(m)) })
            .collect();
        effects.extend(next.watch.pass(NAME, held, input.now_ms).map(Effect::Publish));
        let present: BTreeSet<&str> = asks.iter().map(|a| a.id.as_str()).collect();
        next.asks.retain(|id, p| {
            present.contains(id.as_str()) || matches!(p, Phase::Satisfied | Phase::Closed)
        });
        next.checks
            .retain(|id, _| next.asks.contains_key(id) || present.contains(id.as_str()));
        for a in &asks {
            let phase = carry.asks.get(&a.id).copied().unwrap_or_default();
            if matches!(phase, Phase::Satisfied | Phase::Closed) {
                continue;
            }
            next.checks.insert(a.id.clone(), a.clone());
            if matches!(phase, Phase::Open | Phase::Withdrawn) {
                next.asks.insert(a.id.clone(), Phase::Checking);
            }
            let secs = input.config.timeout_secs;
            let job = Job {
                id: a.id.clone(),
                cmd: a.cmd.clone(),
                timeout_secs: secs,
                ..Job::default()
            };
            effects.push(Effect::Probe(request(
                CHECK,
                format!("{}/{:016x}/{}", a.id, fnv1a(&a.cmd), input.now_ms),
                &job,
                secs * 1000,
            )));
        }
        (next, effects)
    }

    fn checked(&self, carry: &Carry, outcome: &Outcome) -> Turn {
        let mut next = carry.clone();
        let mut effects = vec![];
        let Outcome::Succeeded(body) = outcome else {
            return (next, effects);
        };
        let Ok(c) = serde_json::from_str::<CheckOutcome>(body) else {
            return (next, effects);
        };
        let phase = carry.asks.get(&c.id).copied().unwrap_or_default();
        if !matches!(phase, Phase::Checking | Phase::StillOpen) {
            return (next, effects);
        }
        if c.rc == 0 {
            let cmd = carry.checks.get(&c.id).map(|a| a.cmd.clone()).unwrap_or_default();
            next.asks.insert(c.id.clone(), Phase::Satisfied);
            let job = Job {
                id: c.id.clone(),
                reason: close_reason(&cmd, &c.output),
                ..Job::default()
            };
            effects.push(Effect::Request(request(CLOSE, format!("{}/close", c.id), &job, STORE_MS)));
        } else if phase == Phase::Checking {
            next.asks.insert(c.id, Phase::StillOpen);
        }
        (next, effects)
    }

    fn closed(&self, carry: &Carry, asked: &Asked, outcome: &Outcome) -> Turn {
        let mut next = carry.clone();
        let Ok(job) = serde_json::from_str::<Job>(&asked.input) else {
            return (next, vec![]);
        };
        let id = job.id;
        if matches!(outcome, Outcome::TimedOut { lost_at_restart: true }) {
            return (next, vec![Effect::Request(Request {
                name: asked.name.clone(),
                key: format!("{id}/close"),
                input: asked.input.clone(),
                deadline_ms: STORE_MS,
            })]);
        }
        if carry.asks.get(&id).copied().unwrap_or_default() != Phase::Satisfied {
            return (next, vec![]);
        }
        if !matches!(outcome, Outcome::Succeeded(_)) {
            next.asks.insert(id, Phase::StillOpen);
            return (next, vec![]);
        }
        next.asks.insert(id.clone(), Phase::Closed);
        let works = carry.checks.get(&id).map(|a| a.works.clone()).unwrap_or_default();
        if works.is_empty() {
            next.asks.remove(&id);
            next.checks.remove(&id);
            return (next, vec![]);
        }
        (next, vec![states_probe(&works)])
    }

    /// The states of the work beads a closed ask names are read, then the ask is withdrawn from
    /// each that is not past the builder's hands. A state that cannot be read withdraws from all.
    fn states(&self, carry: &Carry, asked: &Asked, outcome: &Outcome) -> Turn {
        let mut next = carry.clone();
        let Some(ids) = decider::store_argv(&asked.input).and_then(|a| a.get(2).cloned()) else {
            return (next, vec![]);
        };
        if matches!(outcome, Outcome::TimedOut { lost_at_restart: true }) {
            return (next, vec![states_probe(&ids.split(',').map(str::to_string).collect::<Vec<_>>())]);
        }
        let past: BTreeSet<String> = match outcome {
            Outcome::Succeeded(body) => serde_json::from_str::<Vec<serde_json::Value>>(body)
                .unwrap_or_default()
                .iter()
                .filter(|r| r["state"].as_str().is_some_and(|s| TERMINAL.contains(&s)))
                .filter_map(|r| r["bead_id"].as_str().map(str::to_string))
                .collect(),
            _ => BTreeSet::new(),
        };
        let mut effects = vec![];
        for (id, phase) in &carry.asks {
            let works = carry.checks.get(id).map(|a| a.works.join(","));
            if *phase != Phase::Closed || works.as_deref() != Some(ids.as_str()) {
                continue;
            }
            let live: Vec<&String> = carry.checks[id].works.iter().filter(|w| !past.contains(*w)).collect();
            if live.is_empty() {
                next.asks.remove(id);
                next.checks.remove(id);
                continue;
            }
            next.asks.insert(id.clone(), Phase::Withdrawn);
            effects.extend(live.into_iter().map(|w| {
                let job = Job {
                    id: id.clone(),
                    work: w.clone(),
                    ..Job::default()
                };
                Effect::Request(request(WITHDRAW, format!("{w}/withdraw/{id}"), &job, STORE_MS))
            }));
        }
        (next, effects)
    }

    fn withdrawn(&self, carry: &Carry, asked: &Asked, outcome: &Outcome) -> Turn {
        let mut next = carry.clone();
        let Ok(job) = serde_json::from_str::<Job>(&asked.input) else {
            return (next, vec![]);
        };
        if matches!(outcome, Outcome::TimedOut { lost_at_restart: true }) {
            return (next, vec![Effect::Request(Request {
                name: asked.name.clone(),
                key: format!("{}/withdraw/{}", job.work, job.id),
                input: asked.input.clone(),
                deadline_ms: STORE_MS,
            })]);
        }
        if matches!(carry.asks.get(&job.id), Some(Phase::Closed | Phase::Withdrawn)) {
            next.asks.remove(&job.id);
            next.checks.remove(&job.id);
        }
        (next, vec![])
    }

    fn answered(&self, carry: &Carry, asked: &Asked, outcome: &Outcome) -> (Turn, bool) {
        match asked.name.as_str() {
            CHECK => (
                self.checked(carry, outcome),
                !matches!(outcome, Outcome::TimedOut { lost_at_restart: true }),
            ),
            CLOSE => (self.closed(carry, asked, outcome), false),
            WITHDRAW => (self.withdrawn(carry, asked, outcome), false),
            STORE_CALL => (self.states(carry, asked, outcome), false),
            _ => ((carry.clone(), vec![]), false),
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;
    const ROWS: &'static [Row] = &[Row::Map("asks"), Row::Map("checks"), Row::Field("watch")];

    fn min_gap_ms(config: &Config) -> u64 {
        config.gap_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            gap_ms: values.positive::<u64>(CADENCE_KEY)? * 1000,
            label: values.get(LABEL_KEY)?.to_string(),
            timeout_secs: values
                .get(TIMEOUT_KEY)
                .ok()
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(DEFAULT_TIMEOUT_SECS),
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        let ((next, effects), checked) = match input.event {
            Event::Woke => (self.listed(input), false),
            Event::Answered { asked, outcome } => self.answered(carry, asked, outcome),
            Event::Heard { .. } => ((carry.clone(), vec![]), false),
        };
        let open = carry
            .asks
            .values()
            .any(|p| matches!(p, Phase::Checking | Phase::StillOpen));
        Decision {
            effects,
            carry: next,
            next_wake_ms: (checked && open).then(|| input.now_ms + input.config.gap_ms),
        }
    }
}

#[cfg(test)]
mod tests;
