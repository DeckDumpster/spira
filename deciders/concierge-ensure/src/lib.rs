use std::collections::BTreeSet;
use std::path::Path;

use decider::{Ask, Decider, Decision, Effect, Event, Input, Outcome, Request, Root, Values, Watch};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "concierge.ensure";
pub const STREAM: &str = "concierge.ensure";
pub const TICK: &str = "concierge.ensure.tick";
pub const STATE: &str = "concierge.ensure.state";
pub const HEARD: &str = "concierge.ensure.heard";
pub const OBSERVE: &str = "concierge.ensure.observe";
/// The name of the unit-start request, as `runtime::units` names it.
pub const START: &str = "unit.start_installed";
pub const ALERT: &str = "concierge.ensure.alert";
pub const SERVICE: &str = "concierge.service";
pub const SCOPE: &str = "spira-concierge-session.scope";
pub const RUN_KEY: &str = "SPIRA_RUN";
pub const SETTINGS_KEY: &str = "SPIRA_CLIENT_SETTINGS";
pub const RELEASES_KEY: &str = "SPIRA_RELEASES";
pub const CONTROL_DIR_KEY: &str = "SPIRA_SUB_CONTROL_DIR";
/// The session record `session-hook` keeps in the run directory.
pub const RECORD_FILE: &str = "concierge-session";
/// The control socket of the Concierge's `spira-sub run`, under the control directory.
pub const SUB_SOCKET: &str = "concierge.sock";
/// Touched in the run directory when the session's pane dies.
pub const CLAUDE_EXITED: &str = "concierge-claude-exited";
pub const CADENCE_MS: u64 = 600_000;
pub const FIRST_LOOK_MS: u64 = 60_000;
pub const OBSERVE_DEADLINE_MS: u64 = 5_000;
const START_DEADLINE_MS: u64 = 30_000;
const ALERT_DEADLINE_MS: u64 = 10_000;
const MAILBOX: &str = "operator";
const FROM: &str = "Concierge Ensure <concierge-ensure@spira>";

/// Where the observe looks, as the row resolved it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Look {
    pub run: String,
    pub settings: String,
    pub releases: String,
    /// The Concierge's `spira-sub run` control socket.
    pub sub_socket: String,
}

/// The session record `session-hook` keeps.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    pub cwd: String,
}

/// The session is the same holder only in the same invocation of its scope.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holder {
    pub invocation: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReadingState {
    Reading,
    Unconfirmed,
    Gone,
}

impl ReadingState {
    pub fn name(self) -> &'static str {
        match self {
            ReadingState::Reading => "reading",
            ReadingState::Unconfirmed => "unconfirmed",
            ReadingState::Gone => "gone",
        }
    }
}

/// What `spira-sub run` answers to a `reading` request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reading {
    pub state: ReadingState,
    pub since_ms: u64,
    pub last_ack_ms: Option<u64>,
    pub unacked: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observation {
    pub record: Option<Record>,
    pub holder: Option<Holder>,
    pub settings_mtime_ms: Option<u64>,
    pub release_target: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub obs: Observation,
    /// The service's `Result` as the manager reports it; `success` for a unit that never ran.
    pub unit_result: Option<String>,
    pub reading: Option<Reading>,
    /// `run` did not answer, so `reading` is this probe's `gone` and knows of no ack.
    pub run_down: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Started {
    pub obs: Observation,
    pub start_failed: bool,
    pub alerted: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    pub held: Option<Observation>,
    pub started: Option<Started>,
    /// The reading states already mailed in this episode.
    pub reading_alerted: BTreeSet<String>,
    /// The latest ack of the `run` that last answered: what outlives its going down.
    pub reading_acked_ms: Option<u64>,
    /// When the first look of a task that had never looked was set for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_look_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Verdict {
    pub start: bool,
    pub alert: Option<String>,
    /// The whole line to mail about a session that is not reading.
    pub reading_alert: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub look: Look,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

/// The line to mail about the reading, if any; keeps the episode in `carry`.
fn judge_reading(carry: &mut Carry, reading: &Reading, run_down: bool) -> Option<String> {
    if !run_down {
        carry.reading_acked_ms = reading.last_ack_ms;
    }
    if reading.state == ReadingState::Reading {
        carry.reading_alerted.clear();
        return None;
    }
    let last_ack = carry.reading_acked_ms;
    let deliberate = reading.state == ReadingState::Gone && last_ack.is_none();
    let state = reading.state.name();
    if deliberate || !carry.reading_alerted.insert(state.to_string()) {
        return None;
    }
    let unacked = if run_down {
        "unknown (run does not answer)".to_string()
    } else {
        reading.unacked.to_string()
    };
    let last_ack = last_ack.map_or("none".to_string(), |ms| ms.to_string());
    Some(format!("the Concierge is not reading its deliveries: {state}, unacked {unacked}, last_ack_ms {last_ack}; see the topic subscriber/concierge/reading"))
}

/// Whether the look leaves the session's reading unconfirmed and a fault if it stays so: no
/// acking reader before one ever acked is a channel not armed.
fn unconfirmed(next: &Carry, snap: &Snapshot) -> bool {
    snap.reading.as_ref().is_some_and(|r| {
        r.state != ReadingState::Reading
            && !(r.state == ReadingState::Gone && next.reading_acked_ms.is_none())
    })
}

/// Whether `obs` differs from `held` in anything a start could answer: a holder that appears where
/// there was none is the Concierge a start brought back, not a change.
fn moved(held: &Observation, obs: &Observation) -> bool {
    held.record != obs.record
        || held.settings_mtime_ms != obs.settings_mtime_ms
        || held.release_target != obs.release_target
        || (held.holder.is_some() && held.holder != obs.holder)
}

/// The next carry and what the look calls for.
pub fn judge(carry: &Carry, snap: &Snapshot) -> (Carry, Verdict) {
    let obs = &snap.obs;
    let unit_red = snap.unit_result.as_deref().is_some_and(|r| r != "success");
    let mut started = carry.started.clone().filter(|s| s.obs == *obs);
    let red = started.as_ref().is_some_and(|s| s.start_failed || unit_red);
    let start =
        !red && (obs.holder.is_none() || carry.held.as_ref().is_none_or(|held| moved(held, obs)));
    let mut alert = None;
    if let Some(s) = started.as_mut().filter(|s| red && !s.alerted) {
        s.alerted = true;
        alert = Some(if s.start_failed {
            "the start was refused".to_string()
        } else {
            format!(
                "the unit's Result is {}",
                snap.unit_result.as_deref().unwrap_or_default()
            )
        });
    }
    if start {
        started = Some(Started {
            obs: obs.clone(),
            start_failed: false,
            alerted: false,
        });
    }
    let mut next = Carry {
        held: Some(obs.clone()),
        started,
        ..carry.clone()
    };
    let reading_alert = snap
        .reading
        .as_ref()
        .and_then(|reading| judge_reading(&mut next, reading, snap.run_down));
    (
        next,
        Verdict {
            start,
            alert,
            reading_alert,
        },
    )
}

/// What of a carry is a row: whether the session ever acked, not when it last did, which moves
/// with every delivery.
fn persisted(carry: &Carry) -> Carry {
    Carry {
        reading_acked_ms: carry.reading_acked_ms.map(|_| 0),
        ..carry.clone()
    }
}

fn mail(key: String, line: &str) -> Effect {
    let input = serde_json::json!({
        "mailbox": MAILBOX,
        "from": FROM,
        "subject": format!("concierge: {line}"),
        "kind": "alert",
        "body": format!("## Alert\n{line}\n"),
        "urgent": false,
    });
    Effect::Request(Request {
        name: ALERT.to_string(),
        key,
        input: input.to_string(),
        deadline_ms: ALERT_DEADLINE_MS,
    })
}

impl Decide {
    fn quiet(input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        Decision {
            effects: vec![],
            carry: input.carried.clone(),
            next_wake_ms: None,
        }
    }

    fn woke(input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        if carry.held.is_none() && carry.first_look_ms.is_none() {
            let first = input.now_ms + FIRST_LOOK_MS;
            return Decision {
                effects: vec![],
                carry: Carry {
                    first_look_ms: Some(first),
                    ..carry.clone()
                },
                next_wake_ms: Some(first),
            };
        }
        Decision {
            effects: vec![Effect::Probe(Request {
                name: OBSERVE.to_string(),
                key: String::new(),
                input: serde_json::to_string(&input.config.look).unwrap_or_default(),
                deadline_ms: OBSERVE_DEADLINE_MS,
            })],
            carry: carry.clone(),
            next_wake_ms: None,
        }
    }

    fn observed(input: &Input<'_, Carry, Config>, body: &str) -> Decision<Carry> {
        let Ok(snap) = serde_json::from_str::<Snapshot>(body) else {
            return Self::quiet(input);
        };
        let (next, v) = judge(input.carried, &snap);
        let now = input.now_ms;
        let mut effects = vec![];
        if v.start {
            effects.push(Effect::Request(Request {
                name: START.to_string(),
                key: format!("{NAME}:{now}"),
                input: serde_json::json!({ "name": SERVICE }).to_string(),
                deadline_ms: START_DEADLINE_MS,
            }));
        }
        if let Some(why) = v.alert {
            let log = Path::new(&input.config.look.run).join("concierge.log");
            let line = format!(
                "{SERVICE} did not bring the Concierge back ({why}); see {}",
                log.display()
            );
            effects.push(mail(format!("{NAME}:alert:{now}"), &line));
        }
        if let Some(line) = v.reading_alert {
            effects.push(mail(format!("{NAME}:reading:{now}"), &line));
        }
        if persisted(input.carried) == persisted(&next) {
            effects.push(Effect::CarryUnjournaled);
        }
        Decision {
            effects,
            carry: next.clone(),
            next_wake_ms: unconfirmed(&next, &snap).then_some(now + CADENCE_MS),
        }
    }

    /// A start lost at a restart was not refused: the next observe decides.
    fn started(input: &Input<'_, Carry, Config>, outcome: &Outcome) -> Decision<Carry> {
        let failed = match outcome {
            Outcome::Succeeded(_) => false,
            Outcome::Failed(_) => true,
            Outcome::TimedOut { lost_at_restart } if *lost_at_restart => {
                return Self::quiet(input)
            }
            Outcome::Shadowed => return Self::quiet(input),
            Outcome::TimedOut { .. } => true,
        };
        let mut next = input.carried.clone();
        if let Some(s) = next.started.as_mut() {
            s.start_failed = failed;
        }
        let unjournaled = persisted(input.carried) == persisted(&next);
        Decision {
            effects: unjournaled.then_some(Effect::CarryUnjournaled).into_iter().collect(),
            carry: next,
            next_wake_ms: None,
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const WATCHES: &'static [Watch] = &[
        Watch::File(Root::Run, RECORD_FILE),
        Watch::File(Root::Run, CLAUDE_EXITED),
        Watch::Path(SETTINGS_KEY),
        Watch::Path(RELEASES_KEY),
    ];
    const UNITS: &'static [&'static str] = &[SERVICE, SCOPE];

    fn min_gap_ms(_: &Config) -> u64 {
        0
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let run = values.get(RUN_KEY)?;
        let control = values.get(CONTROL_DIR_KEY)?;
        if control.is_empty() {
            return Err(format!(
                "{CONTROL_DIR_KEY} is empty: spira-sub has nowhere to keep its socket"
            ));
        }
        Ok(Config {
            look: Look {
                run: run.to_string(),
                settings: values.get(SETTINGS_KEY)?.to_string(),
                releases: values.get(RELEASES_KEY)?.to_string(),
                sub_socket: Path::new(run)
                    .join(control)
                    .join(SUB_SOCKET)
                    .display()
                    .to_string(),
            },
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        match input.event {
            Event::Woke => Self::woke(input),
            Event::Answered { asked, outcome } => match (asked.name.as_str(), outcome) {
                (OBSERVE, Outcome::Succeeded(body)) => Self::observed(input, body),
                (START, outcome) => Self::started(input, outcome),
                _ => Self::quiet(input),
            },
            Event::Heard { .. } => Self::quiet(input),
        }
    }
}

#[cfg(test)]
mod tests;
