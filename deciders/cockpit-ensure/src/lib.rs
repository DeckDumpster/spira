use decider::{Ask, Decider, Decision, Effect, Event, Input, Outcome, Request, Root, Values, Watch};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "cockpit.ensure";
pub const STREAM: &str = "cockpit.ensure";
pub const TICK: &str = "cockpit.ensure.tick";
pub const STATE: &str = "cockpit.ensure.state";
pub const HEARD: &str = "cockpit.ensure.heard";
pub const OBSERVE: &str = "cockpit.ensure.observe";
/// The name of the unit-start request, as `runtime::units` names it.
pub const UNIT_START_INSTALLED: &str = "unit.start_installed";
pub const UNIT: &str = "cockpit-ensure.service";
pub const RELEASE_KEY: &str = "SPIRA_RELEASE";
/// The files in the run directory that move when an input of the cockpit does.
pub const DOWN_MARKER: &str = "cockpit.down";
pub const MOVED_STAMP: &str = "cockpit.moved";
/// The shortest time between two looks.
pub const CADENCE_MS: u64 = 60_000;
pub const BOOT_DELAY_MS: u64 = 120_000;
pub const OBSERVE_DEADLINE_MS: u64 = 5_000;
pub const START_DEADLINE_MS: u64 = 10_000;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conf {
    pub right_pct: u32,
    pub mouse: bool,
    pub clipboard: bool,
    pub idle_secs: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observation {
    pub socket: Option<String>,
    pub moved_ns: Option<u64>,
    pub down: bool,
    pub health_mtime_ns: Option<u64>,
    pub layout_mtime_ns: Option<u64>,
    pub conf: Conf,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    pub held: Option<Observation>,
    pub started_ms: u64,
    /// When the first look of a task that had never looked was set for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_look_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

fn observe() -> Effect {
    Effect::Probe(Request {
        name: OBSERVE.to_string(),
        key: String::new(),
        input: String::new(),
        deadline_ms: OBSERVE_DEADLINE_MS,
    })
}

fn start(now_ms: u64) -> Effect {
    Effect::Request(Request {
        name: UNIT_START_INSTALLED.to_string(),
        key: format!("{NAME}:{now_ms}"),
        input: serde_json::json!({ "name": UNIT }).to_string(),
        deadline_ms: START_DEADLINE_MS,
    })
}

impl Decide {
    fn woke(input: &Input<'_, Carry, ()>) -> Decision<Carry> {
        let carry = input.carried;
        if carry.held.is_none() && carry.first_look_ms.is_none() {
            let first = input.now_ms + BOOT_DELAY_MS;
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
            effects: vec![observe()],
            carry: carry.clone(),
            next_wake_ms: None,
        }
    }

    fn observed(input: &Input<'_, Carry, ()>, body: &str) -> Decision<Carry> {
        let carry = input.carried;
        let unchanged = Decision {
            effects: vec![],
            carry: carry.clone(),
            next_wake_ms: None,
        };
        let Ok(obs) = serde_json::from_str::<Observation>(body) else {
            return unchanged;
        };
        if carry.held.as_ref() == Some(&obs) {
            return unchanged;
        }
        Decision {
            effects: vec![start(input.now_ms)],
            carry: Carry {
                held: Some(obs),
                started_ms: input.now_ms,
                ..carry.clone()
            },
            next_wake_ms: None,
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = ();

    const WATCHES: &'static [Watch] = &[
        Watch::File(Root::Run, DOWN_MARKER),
        Watch::PathUnder(RELEASE_KEY, "bin"),
        Watch::File(Root::Run, MOVED_STAMP),
        Watch::TmuxSocketDir,
        Watch::ConfigLayers,
    ];
    const UNITS: &'static [&'static str] = &[UNIT];

    fn min_gap_ms(_: &()) -> u64 {
        CADENCE_MS
    }

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, ()>) -> Decision<Carry> {
        match input.event {
            Event::Woke => Self::woke(input),
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(body),
            } if asked.name == OBSERVE => Self::observed(input, body),
            _ => Decision {
                effects: vec![],
                carry: input.carried.clone(),
                next_wake_ms: None,
            },
        }
    }
}

#[cfg(test)]
mod tests;
