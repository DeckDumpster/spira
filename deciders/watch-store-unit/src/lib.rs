//! What `watch.store_unit` decides: from the bead store unit's state, as its observe answers it,
//! one urgent mail to the operator when the unit goes down, one note when it is back, and the
//! down condition held on `watch/store-unit/all` meanwhile. The unit's end wakes it; nothing else
//! does. It does no input or output: the observe and the mail are `tasks-alert`'s runners.

use conditions::{carried, resend, Change, Standing, Watching};
use decider::{
    Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Values, PUBLISH,
};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "watch.store_unit";
pub const STREAM: &str = "watch.store_unit";
pub const TICK: &str = "watch.store_unit.tick";
pub const STATE: &str = "watch.store_unit.state";
pub const HEARD: &str = "watch.store_unit.heard";
pub const OBSERVE: &str = "watch.store_unit.observe";
pub const MAIL: &str = "watch.store_unit.mail";
pub const EFFECTS: &[&str] = &[OBSERVE, MAIL, PUBLISH];
pub const UNIT_KEY: &str = "SPIRA_DOLT_UNIT";
pub const KEYS: &[&str] = &[UNIT_KEY, "SPIRA_DOLT_DATA"];
pub const OBSERVE_DEADLINE_MS: u64 = 5_000;
pub const SEND_DEADLINE_MS: u64 = 10_000;
pub const MAILBOX: &str = "operator";
pub const FROM: &str = "Store Watch <store-watch@spira>";
pub const ROW: &str = "store-unit";

/// The store unit as the observe read it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Snapshot {
    NotInstalled,
    Unit {
        unit: String,
        up: bool,
        state: String,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Carry {
    #[default]
    Unseen,
    Ok,
    Down,
}

/// What the task carries: where the unit stands, and what is held on the broker.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Journaled")]
pub struct Stored {
    pub unit: Carry,
    pub watch: Watching,
}

/// A state body is the whole of [`Stored`]; the bare [`Carry`] is how it was written before.
#[derive(Deserialize)]
#[serde(untagged)]
enum Journaled {
    Bare(Carry),
    Whole { unit: Carry, watch: Watching },
}

impl From<Journaled> for Stored {
    fn from(j: Journaled) -> Self {
        match j {
            Journaled::Bare(unit) => Stored {
                unit,
                watch: Watching::default(),
            },
            Journaled::Whole { unit, watch } => Stored { unit, watch },
        }
    }
}

/// The mail the runner sends: `mail send <mailbox> --from … --subject … --kind …` with a
/// `## <Kind>\n<line>` body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Alert {
    pub mailbox: String,
    pub from: String,
    pub subject: String,
    pub kind: String,
    pub body: String,
    #[serde(default)]
    pub urgent: bool,
}

impl Alert {
    fn of(prefix: &str, line: &str, urgent: bool) -> Alert {
        Alert {
            mailbox: MAILBOX.into(),
            from: FROM.into(),
            subject: format!("{prefix}: {line}"),
            kind: "note".into(),
            body: format!("## Note\n{line}\n"),
            urgent,
        }
    }
}

fn down_line(unit: &str, state: &str) -> String {
    format!("{unit} is '{state}': the bead store is down. Run: systemctl --user start {unit}")
}

/// What the topic holds: the down line, from the pass that first held it.
fn standing(watch: &Watching, carry: Carry, snap: &Snapshot) -> Vec<Standing> {
    match snap {
        Snapshot::NotInstalled => watch.held.clone(),
        Snapshot::Unit { unit, state, .. } if carry == Carry::Down => {
            vec![watch.kept("down", "all", || down_line(unit, state))]
        }
        Snapshot::Unit { .. } => vec![],
    }
}

/// `Down` from anything but `Down` mails urgently; `Ok` from `Down` mails the note that it is
/// back; the rest is silent.
fn crossing(carry: Carry, snap: &Snapshot, now_ms: u64) -> (Carry, Option<Effect>) {
    let Snapshot::Unit { unit, up, state } = snap else {
        return (carry, None);
    };
    let (next, alert) = match (carry, up) {
        (Carry::Down, false) => return (Carry::Down, None),
        (_, true) if carry != Carry::Down => return (Carry::Ok, None),
        (_, true) => (
            Carry::Ok,
            Alert::of(
                "bead store running",
                &format!("{unit} is '{state}': the bead store is back"),
                false,
            ),
        ),
        (_, false) => (
            Carry::Down,
            Alert::of("bead store not running", &down_line(unit, state), true),
        ),
    };
    let mail = Request {
        name: MAIL.into(),
        key: format!("{NAME}:mail:{now_ms}"),
        input: serde_json::to_string(&alert).unwrap_or_default(),
        deadline_ms: SEND_DEADLINE_MS,
    };
    (next, Some(Effect::Request(mail)))
}

/// The turn on an observe's answer: the mail a crossing asks for, then the topic's change.
pub fn pass(stored: &Stored, snap: &Snapshot, now_ms: u64) -> (Stored, Vec<Effect>) {
    let (unit, mail) = crossing(stored.unit, snap, now_ms);
    let mut watch = stored.watch.clone();
    let change = watch.pass(ROW, standing(&stored.watch, unit, snap), now_ms);
    let effects = mail
        .into_iter()
        .chain(change.map(Effect::Publish))
        .collect();
    (Stored { unit, watch }, effects)
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

impl Decide {
    fn observe(carried_now: &Stored) -> Effect {
        Effect::Probe(Request {
            name: OBSERVE.into(),
            key: OBSERVE.into(),
            input: carried(ROW, &carried_now.watch.published),
            deadline_ms: OBSERVE_DEADLINE_MS,
        })
    }

    fn lost_publish(asked: &Asked, stored: &Stored) -> Option<Change> {
        let lost: Change = serde_json::from_str(&asked.input).ok()?;
        resend(&lost, &stored.watch.published)
    }
}

impl Decider for Decide {
    type State = Stored;
    type Config = ();

    const UNIT_KEYS: &'static [&'static str] = &[UNIT_KEY];

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Stored, ()>) -> Decision<Stored> {
        let carried = input.carried;
        let (carry, effects) = match input.event {
            Event::Woke => (carried.clone(), vec![Decide::observe(carried)]),
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(body),
            } if asked.name == OBSERVE => match serde_json::from_str::<Snapshot>(body) {
                Ok(snap) => pass(carried, &snap, input.now_ms),
                Err(_) => (carried.clone(), vec![]),
            },
            Event::Answered {
                asked,
                outcome:
                    Outcome::TimedOut {
                        lost_at_restart: true,
                    },
            } if asked.name == PUBLISH => (
                carried.clone(),
                Decide::lost_publish(asked, carried)
                    .map(Effect::Publish)
                    .into_iter()
                    .collect(),
            ),
            Event::Answered { .. } | Event::Heard { .. } => (carried.clone(), vec![]),
        };
        Decision {
            effects,
            carry,
            next_wake_ms: None,
        }
    }
}

#[cfg(test)]
mod tests;
