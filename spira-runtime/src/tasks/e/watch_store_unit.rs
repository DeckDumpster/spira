//! # watch.store_unit
//!
//! Reads the bead store unit's state over the scheduler's `Units` backend, starts no program, and
//! alarms the operator once when the unit is not `active` or `activating`;
//! one clear when it is back. First tick `BOOT_DELAY_MS` after boot, then every `CADENCE_MS`.
//! With `SPIRA_DOLT_DATA` empty no store unit is installed and nothing is ever sent.
//! Topic: a condition, retained on `watch/store-unit/all` while the unit is down.

use runtime::event::*;
use runtime::units::{UnitFacts, UnitHandle, UnitState, Units};
use runtime::RuntimeError;
use serde::{Deserialize, Serialize};
use spira_config::process::cfg;

use crate::tasks::d::pattern;
use crate::tasks::e::alert::Alert;
use crate::watch_topics::{self, Standing, Watched};
use crate::watchers::{carried, WATCH_PUBLISH};

pub const NAME: &str = "watch.store_unit";
pub const STREAM: &str = "watch.store_unit";
pub const TICK: EventKindTag = "watch.store_unit.tick";
pub const STATE: EventKindTag = "watch.store_unit.state";
pub const OBSERVE: &str = "watch.store_unit.observe";
pub const MAIL: &str = "watch.store_unit.mail";
pub const EFFECTS: &[&str] = &[OBSERVE, MAIL, WATCH_PUBLISH];
pub const KEYS: &[&str] = &["SPIRA_DOLT_UNIT", "SPIRA_DOLT_DATA"];
pub const BOOT_DELAY_MS: u64 = 120_000;
pub const CADENCE_MS: u64 = 900_000;
const OBSERVE_DEADLINE_MS: u64 = 5_000;
const SEND_DEADLINE_MS: u64 = 10_000;
pub const MAILBOX: &str = "operator";
pub const FROM: &str = "Store Watch <store-watch@spira>";
pub const ROW: &str = "store-unit";
const BOOT_BODY: &str = "boot";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub unit: String,
    pub installed: bool,
}

impl Config {
    pub fn pinned() -> Result<Config, String> {
        Ok(Config { unit: cfg("SPIRA_DOLT_UNIT")?, installed: !cfg("SPIRA_DOLT_DATA")?.is_empty() })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Snapshot {
    NotInstalled,
    Unit { unit: String, up: bool, state: String },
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
            Journaled::Bare(unit) => Stored { unit, watch: Watched::default() },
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
        Snapshot::Unit { unit, state, .. } if carry == Carry::Down => vec![watch.kept("down", "all", || down_line(unit, state))],
        Snapshot::Unit { .. } => vec![],
    }
}

fn pass(stored: &Stored, snap: &Snapshot, now_ms: u64) -> (Stored, Vec<EffectSpec>) {
    let (unit, mut acts) = decide(&stored.unit, snap, now_ms);
    let mut next = Stored { unit, watch: stored.watch.clone() };
    let held = standing(&stored.watch, unit, snap);
    acts.extend(next.watch.pass(ROW, held, now_ms));
    (next, acts)
}

/// `Down` from anything but `Down` alarms; `Ok` from `Down` clears; the rest is silent.
pub fn decide(carry: &Carry, snap: &Snapshot, now_ms: u64) -> (Carry, Vec<EffectSpec>) {
    let Snapshot::Unit { unit, up, state } = snap else { return (*carry, vec![]) };
    let (next, prefix, line, urgent) = match (carry, up) {
        (Carry::Down, false) => return (Carry::Down, vec![]),
        (_, true) if *carry != Carry::Down => return (Carry::Ok, vec![]),
        (_, true) => (Carry::Ok, "bead store running", format!("{unit} is '{state}': the bead store is back"), false),
        (_, false) => (Carry::Down, "bead store not running", down_line(unit, state), true),
    };
    let alert = Alert::of(MAILBOX, FROM, prefix, "note", &line);
    let alert = if urgent { alert.urgent() } else { alert };
    let key = |what: &str| format!("{NAME}:{what}:{now_ms}");
    (next, vec![alert.effect(MAIL, key("mail"), SEND_DEADLINE_MS)])
}

/// `active`, `activating` and `reloading` (which the backend reports as active) are up.
fn snapshot_of(unit: &str, facts: Result<UnitFacts, RuntimeError>) -> Snapshot {
    let (up, state) = match facts {
        Ok(f) => (matches!(f.state, UnitState::Active | UnitState::Activating), format!("{:?}", f.state).to_lowercase()),
        Err(e) => (false, e.0),
    };
    Snapshot::Unit { unit: unit.into(), up, state }
}

pub fn observe_with(config: &Config, units: Option<&dyn Units>) -> Snapshot {
    if !config.installed {
        return Snapshot::NotInstalled;
    }
    match units {
        Some(units) => snapshot_of(&config.unit, units.facts(&UnitHandle::named(&config.unit))),
        None => Snapshot::Unit { unit: config.unit.clone(), up: false, state: "no unit backend".into() },
    }
}

/// The store unit, whose run is what the observe reads the state of.
pub fn units(_: &crate::settings::Settings) -> Vec<String> {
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
        ("watch.store_unit/boot", STREAM, EventKind::new(TICK, BOOT_BODY))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(RowCodec { stream: STREAM, also: &[], tag: STATE, split: runtime::rows::split_whole, join: runtime::rows::join_whole })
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
        if ev.kind.tag == TICK && ev.kind.body == BOOT_BODY {
            let at = ev.at + BOOT_DELAY_MS;
            return vec![Command::Timer { at, kind: EventKind::new(TICK, "") }, Command::Due { at }];
        }
        if ev.kind.tag == TICK {
            return pattern::tick(ev, OBSERVE, carried::<Stored>(view, &ev.stream, STATE).watch.input(ROW), OBSERVE_DEADLINE_MS, ev.at + CADENCE_MS);
        }
        if let Some(again) = watch_topics::again(view, ev, &carried::<Stored>(view, &ev.stream, STATE).watch.published) {
            return vec![Command::Effect(again)];
        }
        pattern::on_answer(ctx, view, ev, OBSERVE, STATE, &Ok::<(), String>(()), |c: &Stored, s: &Snapshot, now, _: &()| pass(c, s, now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(state: &str, up: bool) -> Snapshot {
        Snapshot::Unit { unit: "dolt-beads.service".into(), up, state: state.into() }
    }

    fn names(fx: &[EffectSpec]) -> Vec<&str> {
        fx.iter().map(|e| e.name.as_str()).collect()
    }

    #[test_id(t3zzbo1)]
    #[test]
    fn an_up_unit_sends_nothing_at_the_first_tick_and_after() {
        for state in [UnitState::Active, UnitState::Activating] {
            let snap = snapshot_of("dolt-beads.service", Ok(UnitFacts { state, ..UnitFacts::absent() }));
            for carry in [Carry::Unseen, Carry::Ok] {
                assert_eq!(decide(&carry, &snap, 1), (Carry::Ok, vec![]), "{snap:?}");
            }
        }
        let reloading = snapshot_of("dolt-beads.service", Ok(UnitFacts { state: runtime::units::state_of_word("reloading"), ..UnitFacts::absent() }));
        assert_eq!(decide(&Carry::Ok, &reloading, 1), (Carry::Ok, vec![]), "reloading is up");
    }

    #[test_id(t0jvyou)]
    #[test]
    fn a_down_unit_alarms_once_then_clears_once_when_it_is_back() {
        let (c, fx) = decide(&Carry::Unseen, &unit("inactive", false), 1);
        assert_eq!((c, names(&fx)), (Carry::Down, vec![MAIL]));
        let alert: Alert = serde_json::from_str(&fx[0].input).unwrap();
        assert!(alert.subject.ends_with("dolt-beads.service is 'inactive': the bead store is down. Run: systemctl --user start dolt-beads.service"), "{}", alert.subject);
        assert!(alert.urgent && alert.mailbox == MAILBOX && alert.kind == "note");
        let (c, fx) = decide(&c, &unit("failed", false), 2);
        assert_eq!((c, fx.len()), (Carry::Down, 0));
        let (c, fx) = decide(&c, &unit("active", true), 3);
        assert_eq!((c, names(&fx)), (Carry::Ok, vec![MAIL]));
        assert!(!serde_json::from_str::<Alert>(&fx[0].input).unwrap().urgent);
        assert_eq!(decide(&c, &unit("active", true), 4).1.len(), 0);
    }

    #[test_id(t96ftuu)]
    #[test]
    fn a_unit_that_goes_down_after_being_ok_alarms_again() {
        let (c, fx) = decide(&Carry::Ok, &unit("inactive", false), 1);
        assert_eq!((c, fx.len()), (Carry::Down, 1));
    }

    #[test_id(tlg9m8r)]
    #[test]
    fn a_failed_facts_read_alarms_with_its_error_as_the_state() {
        let snap = snapshot_of("dolt-beads.service", Err(RuntimeError::new("bus gone")));
        let (c, fx) = decide(&Carry::Unseen, &snap, 1);
        assert_eq!((c, names(&fx)), (Carry::Down, vec![MAIL]));
        assert!(fx[0].input.contains("is 'bus gone': the bead store is down"), "{}", fx[0].input);
    }

    #[test_id(t3pzus1)]
    #[test]
    fn a_box_without_a_store_never_sends() {
        for carry in [Carry::Unseen, Carry::Ok, Carry::Down] {
            assert_eq!(decide(&carry, &Snapshot::NotInstalled, 1), (carry, vec![]));
        }
        let off = Config { unit: "dolt-beads.service".into(), installed: false };
        assert_eq!(observe_with(&off, None), Snapshot::NotInstalled);
    }

    #[test_id(tic2s1j)]
    #[test]
    fn a_down_unit_publishes_the_condition_on_its_topic() {
        let world = serde_json::to_string(&unit("inactive", false)).unwrap();
        let mut rig = watch_topics::fired(WatchStoreUnit.registration(), WatchStoreUnit::boot(), OBSERVE, world);
        rig.advance(BOOT_DELAY_MS).unwrap();
        let [change] = &watch_topics::asked(&rig)[..] else { panic!("one publish") };
        assert_eq!((change.prefix.as_str(), change.set.keys().map(String::as_str).collect::<Vec<_>>()), (&*format!("watch/{ROW}"), vec!["all"]));
        assert!(change.set["all"].text.starts_with("dolt-beads.service is 'inactive': the bead store is down"), "{change:?}");
        watch_topics::assert_next_observe_carries(&mut rig, OBSERVE, change);
    }

    #[test_id(t8wssx4)]
    #[test]
    fn a_state_written_before_the_topics_still_reads() {
        let old: Stored = serde_json::from_str(&serde_json::to_string(&Carry::Down).unwrap()).unwrap();
        assert_eq!(old, Stored { unit: Carry::Down, watch: Watched::default() });
        assert_eq!(serde_json::from_str::<Stored>(&serde_json::to_string(&old).unwrap()).unwrap(), old);
    }

    #[test_id(tel3ayg)]
    #[test]
    fn a_unit_already_down_in_an_old_state_is_published_without_a_second_page() {
        let old: Stored = serde_json::from_str(&serde_json::to_string(&Carry::Down).unwrap()).unwrap();
        let (_, acts) = pass(&old, &unit("failed", false), 1);
        assert_eq!(names(&acts), vec![WATCH_PUBLISH]);
        assert!(acts[0].input.contains("the bead store is down"), "{}", acts[0].input);
    }

    #[test_id(te7tr32)]
    #[test]
    fn the_boot_arms_the_first_look_a_boot_delay_on_and_the_unit_it_names_is_the_declared_one() {
        use crate::tasks::e::duerig::*;
        let (t, mut rig) = booted(NAME, WatchStoreUnit.registration(), 10_000, vec![serde_json::to_string(&unit("active", true)).unwrap()]);
        assert_eq!(observes(t, &rig), 0, "the boot looks at nothing");
        assert_runs_at(t, &mut rig, BOOT_DELAY_MS);
        assert_quiet_for(t, &mut rig, 3_600_000);
        crate::fixture::fixture_config_door();
        let s = crate::settings::fixture();
        assert_eq!((t.units)(&s), vec![Config::pinned().unwrap().unit]);
    }
}
