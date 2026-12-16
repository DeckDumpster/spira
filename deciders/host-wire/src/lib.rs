//! What the reconciler's host rows and the `source-host` program say to each other: the readings
//! the program answers, the steps a row asks it to run, and the one turn every host row takes over
//! them. Each row keeps its gap's history in a [`Keep`]; a reading taken while the world is halted
//! or the remedies lane is stopped is unknown, and no step is taken on it.

use decider::{Effect, Event, Input, Outcome, Request};
use serde::{Deserialize, Serialize};

use crate::row_hysteresis::{self as hysteresis, Keep, Limits, Reading};

/// The program that reads the host for the rows and runs their steps.
pub const SOURCE: &str = "source-host";

pub const UNITS_READ: &str = "source-host.units.read";
pub const DISK_READ: &str = "source-host.disk.read";
pub const COCKPIT_READ: &str = "source-host.cockpit.read";
pub const RELEASE_READ: &str = "source-host.release.read";
pub const IMAGES_READ: &str = "source-host.images.read";
pub const LOCKS_READ: &str = "source-host.queue-locks.read";

/// `systemctl --user start <unit>`.
pub const UNIT_START: &str = "host.unit.start";
/// `systemctl --user enable [--now] <unit>`.
pub const UNIT_ENABLE: &str = "host.unit.enable";
/// `target-reap`, then, where the harness owns container cleanup, the declared backend's image and volume prunes, each whether or not the last succeeded.
pub const DISK_PRUNE: &str = "host.disk.prune";
/// `systemctl --user start --no-block` of the store's online collection.
pub const STORE_GC: &str = "host.store.gc";
pub const COCKPIT_REBUILD: &str = "host.cockpit.rebuild";
pub const COCKPIT_ENSURE: &str = "host.cockpit.ensure";

/// How long a message to the source may wait.
pub const READ_DEADLINE_MS: u64 = 5_000;
/// How long a step may run: the disk's prune is three bounded calls.
pub const STEP_DEADLINE_MS: u64 = 30_000;

/// The input of [`UNIT_START`] and [`UNIT_ENABLE`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UnitStep {
    pub unit: String,
    /// `enable --now`: a timer is enabled and started in one call.
    pub now: bool,
}

/// The input of [`DISK_PRUNE`] and [`STORE_GC`]: the path under its floor.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PathStep {
    pub path: String,
}

/// A unit the installer enables, as the program read it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitSeen {
    pub name: String,
    /// `<subject>: <reason>` of the operator's suspension covering it; it is not judged.
    #[serde(default)]
    pub suspended: Option<String>,
    /// The store's own unit: never started by a step.
    #[serde(default)]
    pub store: bool,
    /// `is-enabled`'s state word, or why there is none.
    pub enabled: Result<String, String>,
    /// `is-active`'s state word, or why there is none.
    pub active: Result<String, String>,
}

/// A release activation running now and the units it waits on.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activation {
    pub sha: String,
    pub units: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UnitsSeen {
    /// Why no step may be taken now: the world is halted or the remedies lane is stopped.
    pub held: Option<String>,
    /// Why systemd's listing went unanswered; no unit was read.
    pub unlisted: Option<String>,
    pub units: Vec<UnitSeen>,
    /// Read only when a wanted daemon is activating.
    pub activation: Option<Result<Option<Activation>, String>>,
}

/// The input of [`DISK_READ`]: the operator's paths; the program adds the store's and the declared container backend's storage root.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiskAsk {
    pub paths: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PathSeen {
    pub path: String,
    /// Free percent, as `df -kP` reports it; none when it could not be read.
    pub free_pct: Option<i64>,
    /// One of the operator's paths, which must be readable.
    pub configured: bool,
    /// The store's RAM-backed data directory, which only its online collection frees.
    pub store: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiskSeen {
    pub held: Option<String>,
    pub paths: Vec<PathSeen>,
    /// Why the container backend's root is unknown: the declaration was refused, its client could
    /// not be named, or its `info` failed or has not answered. Absent when it answered, or when
    /// its client is not installed.
    pub backend_refused: Option<String>,
}

/// The input of [`COCKPIT_READ`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CockpitAsk {
    pub sessions: Vec<String>,
    pub dashboards: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CockpitSeen {
    pub held: Option<String>,
    /// `layout down` was run: the operator dismissed the cockpit on purpose.
    pub stood_down: bool,
    pub server_up: bool,
    /// The first session asked for that the server does not have.
    pub missing_session: Option<String>,
    /// The `@cockpit` tag of each pane of the dashboard window.
    pub tags: Vec<String>,
    /// The first cockpit change hook the server lacks.
    pub missing_hook: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReleaseSeen {
    pub held: Option<String>,
    /// The harness home, resolved; none when it cannot be.
    pub home: Option<String>,
    /// `releases/current`, resolved; none when there is none.
    pub current: Option<String>,
    /// Whether the home's checkout is on `main`; none when its branch is unreadable.
    pub on_main: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ImagesSeen {
    pub held: Option<String>,
    /// The declared container backend's storage root; none when it is absent. A backend that did
    /// not say is an unanswered reading, unless the world is held.
    pub root: Option<String>,
    /// Dangling images; none when the backend could not list them.
    pub dangling: Option<u64>,
    /// The name of the backend that was asked; absent in the default answer.
    pub backend: Option<String>,
    /// The command cut off at its bound and how long it ran, when that is why there is no count;
    /// with no root too when the command was `info`.
    pub slow: Option<String>,
}

/// A queue lock someone else holds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LockSeen {
    pub repo: String,
    /// Epoch seconds of the newer of the lock and its heartbeat; none when unreadable.
    pub mtime: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocksSeen {
    pub held: Option<String>,
    pub locks: Vec<LockSeen>,
}

/// The probe that asks the source for `fact`.
pub fn read(fact: &str, input: &impl Serialize) -> Effect {
    Effect::Probe(Request {
        name: fact.into(),
        key: String::new(),
        input: serde_json::to_string(input).unwrap_or_default(),
        deadline_ms: READ_DEADLINE_MS,
    })
}

/// A step the source runs, keyed by the row and the turn.
pub fn step(name: &str, row: &str, now_ms: u64, n: usize, input: &impl Serialize) -> Effect {
    Effect::Request(Request {
        name: name.into(),
        key: format!("{row}:{now_ms}:{n}"),
        input: serde_json::to_string(input).unwrap_or_default(),
        deadline_ms: STEP_DEADLINE_MS,
    })
}

/// What one reading came to: the gap, and the steps a turn that may step takes on it.
#[derive(Debug, PartialEq)]
pub struct Judged {
    pub reading: Reading,
    pub steps: Vec<Effect>,
}

impl Judged {
    pub fn held() -> Judged {
        Judged {
            reading: Reading::Unknown,
            steps: vec![],
        }
    }

    /// The gap of `checks`: their size when any is a gap, unreadable when none is and one could
    /// not be read, none otherwise.
    pub fn of(gap: f64, unreadable: Option<String>, steps: Vec<Effect>) -> Judged {
        let reading = match unreadable {
            Some(why) if gap == 0.0 => Reading::Unreadable(why),
            _ => Reading::Gap(gap),
        };
        Judged { reading, steps }
    }
}

/// Carried between turns: the gap's history, and when the reading awaited was asked for, which is
/// the time it is judged at, as the engine's pass judged at the time it looked.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub keep: Keep,
    pub asked_ms: u64,
}

/// A host row: how it is named to an incident, the fact it reads, and whether it declares a step.
pub struct HostRow {
    pub row: hysteresis::Row<'static>,
    pub read: &'static str,
    pub steps: bool,
}

/// A gap with no declared step that has stood past the grace is handed on once.
fn hand_unstepped(
    keep: &mut Keep,
    now: u64,
    gap: f64,
    row: &HostRow,
    limits: &Limits,
) -> Option<Effect> {
    let first = keep.first_seen_ms?;
    if row.steps
        || gap <= 0.0
        || keep.handed_off_ms.is_some()
        || now.saturating_sub(first) < limits.grace_ms
    {
        return None;
    }
    keep.handed_off_ms = Some(now);
    let name = row.row.name;
    let title = format!("reconciler row {name}: a gap with no declared step has stood past grace");
    let mut body = format!(
        "row: {name}\nunit: {}\nfirst seen: {first}ms\nraised: {now}ms\ngap now: {gap}\nthe row declares no step; the gap stood past grace of {}ms\n\nmeasurements:\n",
        row.row.resource, limits.grace_ms
    );
    if keep.measurements_dropped > 0 {
        body.push_str(&format!(
            "  ({} earlier measurements omitted)\n",
            keep.measurements_dropped
        ));
    }
    for (at, g) in &keep.measurements {
        body.push_str(&format!("  {at}ms gap {g}\n"));
    }
    Some(hysteresis::raise(limits, &row.row, now, &title, &body))
}

/// What a row does with a reading that went unanswered or could not be observed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Unread {
    /// Handed to an incident once it has stood past the grace.
    HandedOn,
    /// Unknown: no incident, and the gap's history stands.
    Ignored,
}

/// The one turn of a host row. A wake asks the source; the
/// answer is judged and stepped on; a source that failed or did not answer is a reading that went
/// unanswered; a refused incident is raised again.
pub fn turn<C>(
    row: &HostRow,
    input: &Input<'_, Carry, C>,
    limits: &Limits,
    ask: &impl Serialize,
    judge: impl FnOnce(&str) -> Result<Judged, String>,
) -> decider::Decision<Carry> {
    turn_with(row, input, limits, Unread::HandedOn, ask, judge)
}

/// [`turn`] for a row that says what an unread reading does.
pub fn turn_with<C>(
    row: &HostRow,
    input: &Input<'_, Carry, C>,
    limits: &Limits,
    unread: Unread,
    ask: &impl Serialize,
    judge: impl FnOnce(&str) -> Result<Judged, String>,
) -> decider::Decision<Carry> {
    let mut keep = input.carried.keep.clone();
    let mut asked_ms = input.carried.asked_ms;
    let mut effects = vec![];
    match input.event {
        Event::Woke => {
            effects.push(read(row.read, ask));
            asked_ms = input.now_ms;
        }
        Event::Answered { asked, outcome } if asked.name == row.read => {
            let judged = match outcome {
                Outcome::Succeeded(body) => judge(body).unwrap_or_else(|why| Judged {
                    reading: Reading::Unreadable(why),
                    steps: vec![],
                }),
                Outcome::Failed(why) => Judged {
                    reading: Reading::Unreadable(format!("{} failed: {why}", row.read)),
                    steps: vec![],
                },
                Outcome::TimedOut { .. } | Outcome::Shadowed => Judged {
                    reading: Reading::Unreadable(format!("{} gave no answer", row.read)),
                    steps: vec![],
                },
            };
            let reading = match judged.reading {
                Reading::Unreadable(_) if unread == Unread::Ignored => Reading::Unknown,
                other => other,
            };
            let gap = match reading {
                Reading::Gap(g) => g,
                _ => 0.0,
            };
            let now = asked_ms;
            let looked = keep.look(now, reading, &row.row, limits);
            effects.extend(looked.effects);
            if row.steps {
                if let Some(on) = looked.step_on {
                    keep.stepped(now, on, &row.row, limits);
                    effects.extend(judged.steps);
                }
            } else {
                effects.extend(hand_unstepped(&mut keep, now, gap, row, limits));
            }
        }
        Event::Answered { asked, outcome } => {
            if hysteresis::is_raise(&asked.input) && !matches!(outcome, Outcome::Succeeded(_)) {
                keep.handoff_refused();
            }
        }
        Event::Heard { .. } => {}
    }
    let next_wake_ms = keep.next_wake_ms(input.now_ms, limits);
    decider::Decision {
        effects,
        carry: Carry { keep, asked_ms },
        next_wake_ms,
    }
}

/// What a host row's tests are given: its turns over readings, and what they asked for.
#[cfg(test)]
pub mod fixture {
    use decider::{Asked, Decider, Decision, Effect, Event, Facts, Input, Outcome};

    use super::Carry;

    /// A turn of `d` at `now` woken by `event`.
    pub fn turn_of<D: Decider<State = Carry>>(
        d: &D,
        config: &D::Config,
        now: u64,
        carried: &Carry,
        event: &Event,
    ) -> Decision<Carry> {
        d.decide(&Input {
            event,
            now_ms: now,
            facts: Ok(&Facts::default()),
            delivered: &[],
            carried,
            config,
        })
    }

    /// The source's answer to `fact`.
    pub fn answered(fact: &str, seen: &impl serde::Serialize) -> Event {
        Event::Answered {
            asked: Asked {
                name: fact.into(),
                input: String::new(),
            },
            outcome: Outcome::Succeeded(serde_json::to_string(seen).unwrap()),
        }
    }

    /// The source's failure to answer `fact`.
    pub fn failed(fact: &str, why: &str) -> Event {
        Event::Answered {
            asked: Asked {
                name: fact.into(),
                input: String::new(),
            },
            outcome: Outcome::Failed(why.into()),
        }
    }

    /// The source giving no answer to `fact` within its deadline.
    pub fn timed_out(fact: &str) -> Event {
        Event::Answered {
            asked: Asked {
                name: fact.into(),
                input: String::new(),
            },
            outcome: Outcome::TimedOut {
                lost_at_restart: false,
            },
        }
    }

    /// (name, input) of each request among `effects` that is not a store call.
    pub fn steps(effects: &[Effect]) -> Vec<(String, serde_json::Value)> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name != decider::STORE_CALL => Some((
                    r.name.clone(),
                    serde_json::from_str(&r.input).unwrap_or_default(),
                )),
                _ => None,
            })
            .collect()
    }

    pub use crate::row_hysteresis::fixture::incidents;

    /// A wake at `now` and the source's `answer` to the read it asked for: the answer's turn.
    pub fn looked<D: Decider<State = Carry>>(
        d: &D,
        config: &D::Config,
        now: u64,
        carried: &Carry,
        answer: &Event,
    ) -> Decision<Carry> {
        let woke = turn_of(d, config, now, carried, &Event::Woke);
        turn_of(d, config, now + 1, &woke.carry, answer)
    }

    /// A wake and the same `answer` at each backstop from zero to `until`.
    pub fn standing<D: Decider<State = Carry>>(
        d: &D,
        config: &D::Config,
        backstop: u64,
        until: u64,
        answer: &Event,
    ) -> Vec<Decision<Carry>> {
        let (mut carried, mut now, mut out) = (Carry::default(), 0, vec![]);
        while now <= until {
            let got = looked(d, config, now, &carried, answer);
            carried = got.carry.clone();
            out.push(got);
            now += backstop;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::*;
    use crate::row_hysteresis::fixture::{limits, BACKSTOP_MS, GRACE_MS};

    #[test_id(tf6o6yq)]
    #[test]
    fn a_source_that_does_not_answer_is_an_unread_reading_with_no_step_handed_off_past_grace() {
        let turns = standing(
            &crate::release::Decide,
            &limits(),
            BACKSTOP_MS,
            GRACE_MS,
            &timed_out(crate::host_wire::RELEASE_READ),
        );
        assert!(turns.iter().all(|d| steps(&d.effects).is_empty()));
        let raised: Vec<_> = turns.iter().flat_map(|d| incidents(&d.effects)).collect();
        assert_eq!(
            raised,
            [(
                "reconciler:release".to_string(),
                "reconciler row release: its reading has gone unanswered past grace".to_string()
            )]
        );
    }
}
