//! # watch.store_unit
//!
//! Reads the bead store unit's state over the scheduler's `Units` backend, starts no program, and
//! alarms the operator once when the unit is not `active` or `activating`;
//! one clear when it is back. It runs when the unit's state is delivered, never on an interval.
//! With `SPIRA_DOLT_DATA` empty no store unit is installed and nothing is ever sent.
//! Topic: a condition, retained on `watch/store-unit/all` while the unit is down.

use runtime::event::*;
use runtime::units::{UnitFacts, UnitHandle, UnitState, Units};
use runtime::RuntimeError;
use serde::{Deserialize, Serialize};
use spira_config::process::cfg;

use crate::alert::Alert;
use task_kernel::answers::{carried, WATCH_PUBLISH};
use task_kernel::pattern;
use task_kernel::watch_topics::{self, Standing, Watched};

pub const NAME: &str = "watch.store_unit";
pub const STREAM: &str = "watch.store_unit";
pub const TICK: EventKindTag = "watch.store_unit.tick";
pub const STATE: EventKindTag = "watch.store_unit.state";
pub const OBSERVE: &str = "watch.store_unit.observe";
pub const MAIL: &str = "watch.store_unit.mail";
pub const EFFECTS: &[&str] = &[OBSERVE, MAIL, WATCH_PUBLISH];
pub const KEYS: &[&str] = &["SPIRA_DOLT_UNIT", "SPIRA_DOLT_DATA"];
const OBSERVE_DEADLINE_MS: u64 = 5_000;
const SEND_DEADLINE_MS: u64 = 10_000;
pub const MAILBOX: &str = "operator";
pub const FROM: &str = "Store Watch <store-watch@spira>";
pub const ROW: &str = "store-unit";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub unit: String,
    pub installed: bool,
}

impl Config {
    pub fn pinned() -> Result<Config, String> {
        Ok(Config {
            unit: cfg("SPIRA_DOLT_UNIT")?,
            installed: !cfg("SPIRA_DOLT_DATA")?.is_empty(),
        })
    }
}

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
    pub watch: Watched,
}

/// A state body is the whole of [`Stored`]; the bare [`Carry`] is how it was written before.
#[derive(Deserialize)]
#[serde(untagged)]
enum Journaled {
    Bare(Carry),
    Whole { unit: Carry, watch: Watched },
}

impl From<Journaled> for Stored {
    fn from(j: Journaled) -> Self {
        match j {
            Journaled::Bare(unit) => Stored {
                unit,
                watch: Watched::default(),
            },
            Journaled::Whole { unit, watch } => Stored { unit, watch },
        }
    }
}

fn down_line(unit: &str, state: &str) -> String {
    format!("{unit} is '{state}': the bead store is down. Run: systemctl --user start {unit}")
}

/// What the topic holds: the down line, from the pass that first held it.
fn standing(watch: &Watched, carry: Carry, snap: &Snapshot) -> Vec<Standing> {
    match snap {
        Snapshot::NotInstalled => watch.held.clone(),
        Snapshot::Unit { unit, state, .. } if carry == Carry::Down => {
            vec![watch.kept("down", "all", || down_line(unit, state))]
        }
        Snapshot::Unit { .. } => vec![],
    }
}

fn pass(stored: &Stored, snap: &Snapshot, now_ms: u64) -> (Stored, Vec<EffectSpec>) {
    let (unit, mut acts) = decide(&stored.unit, snap, now_ms);
    let mut next = Stored {
        unit,
        watch: stored.watch.clone(),
    };
    let held = standing(&stored.watch, unit, snap);
    acts.extend(next.watch.pass(ROW, held, now_ms));
    (next, acts)
}

/// `Down` from anything but `Down` alarms; `Ok` from `Down` clears; the rest is silent.
pub fn decide(carry: &Carry, snap: &Snapshot, now_ms: u64) -> (Carry, Vec<EffectSpec>) {
    let Snapshot::Unit { unit, up, state } = snap else {
        return (*carry, vec![]);
    };
    let (next, prefix, line, urgent) = match (carry, up) {
        (Carry::Down, false) => return (Carry::Down, vec![]),
        (_, true) if *carry != Carry::Down => return (Carry::Ok, vec![]),
        (_, true) => (
            Carry::Ok,
            "bead store running",
            format!("{unit} is '{state}': the bead store is back"),
            false,
        ),
        (_, false) => (
            Carry::Down,
            "bead store not running",
            down_line(unit, state),
            true,
        ),
    };
    let alert = Alert::of(MAILBOX, FROM, prefix, "note", &line);
    let alert = if urgent { alert.urgent() } else { alert };
    let key = |what: &str| format!("{NAME}:{what}:{now_ms}");
    (
        next,
        vec![alert.effect(MAIL, key("mail"), SEND_DEADLINE_MS)],
    )
}

/// `active`, `activating` and `reloading` (which the backend reports as active) are up.
fn snapshot_of(unit: &str, facts: Result<UnitFacts, RuntimeError>) -> Snapshot {
    let (up, state) = match facts {
        Ok(f) => (
            matches!(f.state, UnitState::Active | UnitState::Activating),
            format!("{:?}", f.state).to_lowercase(),
        ),
        Err(e) => (false, e.0),
    };
    Snapshot::Unit {
        unit: unit.into(),
        up,
        state,
    }
}

pub fn observe_with(config: &Config, units: Option<&dyn Units>) -> Snapshot {
    if !config.installed {
        return Snapshot::NotInstalled;
    }
    match units {
        Some(units) => snapshot_of(&config.unit, units.facts(&UnitHandle::named(&config.unit))),
        None => Snapshot::Unit {
            unit: config.unit.clone(),
            up: false,
            state: "no unit backend".into(),
        },
    }
}

/// The store unit, whose run is what the observe reads the state of.
pub fn units<S: task_kernel::Settings>(_: &S) -> Vec<String> {
    Config::pinned().map(|c| vec![c.unit]).unwrap_or_default()
}

pub fn observe(units: Option<&dyn Units>) -> Result<String, String> {
    serde_json::to_string(&observe_with(&Config::pinned()?, units)).map_err(|e| e.to_string())
}

pub struct WatchStoreUnit;

impl WatchStoreUnit {
    pub fn pinned() -> Self {
        WatchStoreUnit
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("watch.store_unit/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(RowCodec {
            stream: STREAM,
            also: &[],
            tag: STATE,
            split: runtime::rows::split_whole,
            join: runtime::rows::join_whole,
        })
    }
}

impl Handler for WatchStoreUnit {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        if ev.kind.tag == TICK {
            return vec![Command::Probe(EffectSpec::probe(
                OBSERVE,
                carried::<Stored>(view, &ev.stream, STATE).watch.input(ROW),
                OBSERVE_DEADLINE_MS,
            ))];
        }
        if let Some(again) = watch_topics::again(
            view,
            ev,
            &carried::<Stored>(view, &ev.stream, STATE).watch.published,
        ) {
            return vec![Command::Effect(again)];
        }
        pattern::on_answer(
            ctx,
            view,
            ev,
            OBSERVE,
            STATE,
            &Ok::<(), String>(()),
            |c: &Stored, s: &Snapshot, now, _: &()| pass(c, s, now),
        )
    }
}
