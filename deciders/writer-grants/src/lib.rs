//! What `writer-grants` decides: from the verdict the store server keeps on the content writer's
//! grants, which conditions are held. A verdict that carries an error is read beside the release's
//! waiting record before it is judged, since an activation explains an unreadable list.

use conditions::{asked_with, resend, Standing, Watching};
use decider::{
    Arg, Ask, Decider, Decision, Effect, Event, Input, Outcome, Request, Root, Row, Values, Watch,
    PUBLISH,
};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "writer-grants";
pub const STREAM: &str = "watch.writer-grants";
pub const TICK: &str = "writer-grants.tick";
pub const STATE: &str = "writer-grants.state";
pub const OBSERVE: &str = "writer-grants.observe";
pub const HEARD: &str = "writer-grants.heard";
/// The release component's record of an activation under way, under the run directory.
pub const ACTIVATING_RECORD: &str = "release/activating";
pub const INTERVAL_KEY: &str = "SPIRA_RUNTIME_WRITER_GRANTS_SECS";
/// The store verb whose answer is the fact, and the name the fact goes by.
pub const VERDICT: &str = "writer-grants";

const DEADLINE_MS: u64 = 10_000;
const CANNOT: &str = "cannot";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub interval_ms: u64,
}

/// The `writer-grants` verb's answer. `checked_at` is null before the server's startup check ran.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub checked_at: Option<u64>,
    pub writer: bool,
    pub missing: Vec<String>,
    pub error: Option<String>,
    /// The release component records an activation under way; asked only beside an `error`.
    #[serde(default)]
    pub activating: bool,
}

/// Carried between turns: what is held and what is on the broker.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub watch: Watching,
}

#[derive(Clone, Debug)]
pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![Ask::read(VERDICT, vec![Arg::text(VERDICT)])],
        }
    }
}

/// Every failure mode a verdict shows, by the key its condition is held under.
fn found(snap: &Snapshot) -> Vec<(String, String)> {
    let mut lines: Vec<(String, String)> = snap.missing.iter().map(|t| (format!("missing:{t}"), format!("WRITER GRANTS: the content writer lacks write grants on {t}: run spira-lc admin-provision-writer"))).collect();
    if let Some(e) = &snap.error {
        lines.push((
            CANNOT.into(),
            format!("WRITER GRANTS: lc-serve cannot check the content writer's grants: {e}"),
        ));
    }
    lines
}

/// What the topics hold; unchanged while the startup check has not run, and while an activation,
/// which restarts the content store, explains why it cannot be read.
fn standing(watch: &Watching, snap: &Snapshot) -> Vec<Standing> {
    if snap.checked_at.is_none() || (snap.activating && snap.error.is_some()) {
        return watch.held.clone();
    }
    found(snap)
        .into_iter()
        .map(|(key, msg)| watch.kept(&key, "all", || msg))
        .collect()
}

fn unchanged(carry: &Carry, effects: Vec<Effect>, next_wake_ms: Option<u64>) -> Decision<Carry> {
    Decision {
        effects,
        carry: carry.clone(),
        next_wake_ms,
    }
}

impl Decide {
    fn judged(&self, input: &Input<'_, Carry, Config>, snap: &Snapshot) -> Decision<Carry> {
        let carry = input.carried;
        let mut next = carry.clone();
        let change = next
            .watch
            .pass(NAME, standing(&carry.watch, snap), input.now_ms);
        Decision {
            effects: change.map(Effect::Publish).into_iter().collect(),
            carry: next,
            next_wake_ms: None,
        }
    }

    fn woke(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        let wake = Some(input.now_ms + input.config.interval_ms);
        let Ok(facts) = input.facts else {
            return unchanged(carry, vec![], wake);
        };
        let Ok(body) = facts.read(VERDICT) else {
            return unchanged(carry, vec![], wake);
        };
        let Ok(snap) = serde_json::from_str::<Snapshot>(body) else {
            return unchanged(carry, vec![], wake);
        };
        if snap.checked_at.is_some() && snap.error.is_some() {
            let asked = asked_with(
                serde_json::to_value(&snap).unwrap_or_default(),
                NAME,
                &carry.watch.published,
            );
            let probe = Request {
                name: OBSERVE.into(),
                key: String::new(),
                input: asked,
                deadline_ms: DEADLINE_MS,
            };
            return unchanged(carry, vec![Effect::Probe(probe)], wake);
        }
        Decision {
            next_wake_ms: wake,
            ..self.judged(input, &snap)
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;
    const ROWS: &'static [Row] = &[Row::Field("watch")];
    const WATCHES: &'static [Watch] = &[Watch::File(Root::Run, ACTIVATING_RECORD)];
    const TOPICS: &'static [&'static str] = &["serve/spira-lc", "serve/writer-grants"];

    fn min_gap_ms(config: &Config) -> u64 {
        config.interval_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            interval_ms: values.positive::<u64>(INTERVAL_KEY)? * 1000,
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        match input.event {
            Event::Woke => self.woke(input),
            Event::Answered {
                asked,
                outcome:
                    Outcome::TimedOut {
                        lost_at_restart: true,
                    },
            } if asked.name == PUBLISH => {
                let again = serde_json::from_str(&asked.input)
                    .ok()
                    .and_then(|lost| resend(&lost, &carry.watch.published));
                unchanged(carry, again.map(Effect::Publish).into_iter().collect(), None)
            }
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(body),
            } if asked.name == OBSERVE => {
                let Ok(mut snap) = serde_json::from_str::<Snapshot>(&asked.input) else {
                    return unchanged(carry, vec![], None);
                };
                snap.activating = body.trim() == "true";
                self.judged(input, &snap)
            }
            _ => unchanged(carry, vec![], None),
        }
    }
}

#[cfg(test)]
mod tests;
