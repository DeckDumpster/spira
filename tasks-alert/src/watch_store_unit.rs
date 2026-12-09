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

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::None,
        plane: runtime::Plane::Work,
        signal: &[MAIL],
        boot: WatchStoreUnit::boot,
        cadence_ms: |_| 0,
        files: |_| vec![],
        units,
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |e, _, s| {
                e.watch_track(&s.input);
                observe(e.units())
            }),
            (MAIL, |e, _, s| crate::alert::send(e, &s.input)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |_| WatchStoreUnit::pinned().registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("watch.store_unit.mail", runtime::pools::EffectClass::Store),
    (
        "watch.store_unit.observe",
        runtime::pools::EffectClass::Host,
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::taskrig::TaskRig;

    fn unit(up: bool, state: &str) -> Snapshot {
        unit_named("store.service", up, state)
    }

    fn unit_named(name: &str, up: bool, state: &str) -> Snapshot {
        Snapshot::Unit {
            unit: name.into(),
            up,
            state: state.into(),
        }
    }

    fn mail_of(acts: &[EffectSpec]) -> Alert {
        let mail: Vec<_> = acts.iter().filter(|a| a.name == MAIL).collect();
        assert_eq!(mail.len(), 1, "{acts:?}");
        serde_json::from_str(&mail[0].input).unwrap()
    }

    fn published(acts: &[EffectSpec]) -> usize {
        acts.iter().filter(|a| a.name == WATCH_PUBLISH).count()
    }

    fn rig_with(snapshot: Snapshot, mail: Result<String, String>) -> TaskRig {
        let body = serde_json::to_string(&snapshot).unwrap();
        let mut r = TaskRig::new(1, WatchStoreUnit::pinned().registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(body.clone()))
            .double(MAIL, move |_| mail.clone())
            .double(WATCH_PUBLISH, |_| Ok("published".into()));
        let (_, stream, kind) = WatchStoreUnit::boot();
        r.tick(stream, kind).unwrap();
        r
    }

    fn rig(snapshot: Snapshot) -> TaskRig {
        rig_with(snapshot, Ok("sent".into()))
    }

    fn asked(r: &TaskRig, name: &str) -> usize {
        r.requested().iter().filter(|q| q.name == name).count()
    }

    #[test_id(tn7urx2)]
    #[test]
    fn a_unit_going_down_from_unseen_or_ok_mails_the_operator_once_urgently() {
        for before in [Carry::Unseen, Carry::Ok] {
            let (next, acts) = decide(&before, &unit(false, "failed"), 7_000);
            assert_eq!(next, Carry::Down);
            let a = mail_of(&acts);
            assert!(a.urgent);
            assert_eq!(a.mailbox, MAILBOX);
            assert_eq!(a.from, FROM);
            assert!(a.subject.starts_with("bead store not running: "));
            assert!(a.body.contains("systemctl --user start store.service"));
            assert_eq!(acts[0].key, format!("{NAME}:mail:7000"));
            assert_eq!(acts[0].deadline_ms, SEND_DEADLINE_MS);
        }
    }

    #[test_id(tbusy8t)]
    #[test]
    fn a_unit_still_down_is_silent() {
        let (next, acts) = decide(&Carry::Down, &unit(false, "inactive"), 1);
        assert_eq!(next, Carry::Down);
        assert!(acts.is_empty());
    }

    #[test_id(tir7bin)]
    #[test]
    fn a_unit_back_from_down_clears_with_one_non_urgent_note() {
        let (next, acts) = decide(&Carry::Down, &unit(true, "active"), 9);
        assert_eq!(next, Carry::Ok);
        let a = mail_of(&acts);
        assert!(!a.urgent);
        assert_eq!(a.kind, "note");
        assert!(a.subject.starts_with("bead store running: "));
        assert!(a.subject.ends_with("the bead store is back"));
    }

    #[test_id(trd3iqk)]
    #[test]
    fn a_unit_up_with_nothing_held_down_is_silent_and_settles_on_ok() {
        for before in [Carry::Unseen, Carry::Ok] {
            let (next, acts) = decide(&before, &unit(true, "active"), 1);
            assert_eq!(next, Carry::Ok);
            assert!(acts.is_empty());
        }
    }

    #[test_id(timq13c)]
    #[test]
    fn no_installed_store_changes_no_carry_and_sends_nothing() {
        for before in [Carry::Unseen, Carry::Ok, Carry::Down] {
            let (next, acts) = decide(&before, &Snapshot::NotInstalled, 1);
            assert_eq!(next, before);
            assert!(acts.is_empty());
        }
    }

    #[test_id(ttrefwh)]
    #[test]
    fn active_and_activating_are_up_and_every_other_state_or_a_failed_read_is_down() {
        let facts = |state| {
            Ok(UnitFacts {
                state,
                main_pid: None,
                exit: None,
                since_ms: None,
            })
        };
        for (state, up, word) in [
            (UnitState::Active, true, "active"),
            (UnitState::Activating, true, "activating"),
            (UnitState::Inactive, false, "inactive"),
            (UnitState::Failed, false, "failed"),
            (UnitState::Absent, false, "absent"),
        ] {
            assert_eq!(snapshot_of("u", facts(state)), unit_named("u", up, word));
        }
        assert_eq!(
            snapshot_of("u", Err(RuntimeError::new("no bus"))),
            unit_named("u", false, "no bus")
        );
    }

    #[test_id(t2iuoud)]
    #[test]
    fn observing_without_an_installed_store_or_a_backend_says_so() {
        let installed = Config {
            unit: "u".into(),
            installed: true,
        };
        let absent = Config {
            installed: false,
            ..installed.clone()
        };
        assert_eq!(observe_with(&absent, None), Snapshot::NotInstalled);
        assert_eq!(
            observe_with(&installed, None),
            unit_named("u", false, "no unit backend")
        );
    }

    #[test_id(t3904hs)]
    #[test]
    fn a_state_written_as_the_bare_carry_reads_as_a_whole_with_nothing_held() {
        let old: Stored = serde_json::from_str("\"Down\"").unwrap();
        assert_eq!(old.unit, Carry::Down);
        assert_eq!(old.watch, Watched::default());
        let whole = Stored {
            unit: Carry::Ok,
            watch: Watched::default(),
        };
        let back: Stored = serde_json::from_str(&serde_json::to_string(&whole).unwrap()).unwrap();
        assert_eq!(back, whole);
    }

    #[test_id(t35p54r)]
    #[test]
    fn going_down_publishes_the_down_condition_once_and_coming_back_withdraws_it() {
        let down = unit(false, "failed");
        let (held, acts) = pass(&Stored::default(), &down, 1_000);
        assert_eq!(held.unit, Carry::Down);
        assert_eq!(published(&acts), 1);
        assert_eq!(held.watch.held.len(), 1);
        assert_eq!(held.watch.held[0].id, "down");

        let (again, acts) = pass(&held, &down, 2_000);
        assert!(acts.is_empty());
        assert_eq!(again.watch.held, held.watch.held);

        let (cleared, acts) = pass(&again, &unit(true, "active"), 3_000);
        assert_eq!(cleared.unit, Carry::Ok);
        assert!(cleared.watch.held.is_empty());
        assert_eq!(published(&acts), 1);
        assert_eq!(acts.iter().filter(|a| a.name == MAIL).count(), 1);
    }

    #[test_id(tpbnhx0)]
    #[test]
    fn a_pass_with_no_installed_store_keeps_what_was_held() {
        let (held, _) = pass(&Stored::default(), &unit(false, "failed"), 1_000);
        let (next, acts) = pass(&held, &Snapshot::NotInstalled, 2_000);
        assert_eq!(next.watch.held, held.watch.held);
        assert_eq!(next.unit, Carry::Down);
        assert!(acts.is_empty());
    }

    #[test_id(tvjxvws)]
    #[test]
    fn the_down_line_is_held_as_first_worded_while_the_unit_stays_down() {
        let (held, _) = pass(&Stored::default(), &unit(false, "failed"), 1_000);
        let (next, _) = pass(&held, &unit(false, "inactive"), 2_000);
        assert_eq!(next.watch.held[0].line, held.watch.held[0].line);
        assert!(held.watch.held[0].line.contains("'failed'"));
    }

    #[test_id(tcplt5u)]
    #[test]
    fn a_tick_asks_one_memory_only_observe_and_nothing_else() {
        let r = rig(Snapshot::NotInstalled);
        assert_eq!(r.requested().len(), 1);
        assert_eq!(r.requested()[0].name, OBSERVE);
        assert!(!r.requested()[0].journaled);
    }

    #[test_id(tmb5w80)]
    #[test]
    fn a_down_answer_requests_the_mail_and_the_topic_and_a_repeat_answer_requests_nothing() {
        let mut r = rig(unit(false, "failed"));
        assert_eq!(asked(&r, MAIL), 1);
        assert_eq!(asked(&r, WATCH_PUBLISH), 1);
        r.boot_again().unwrap();
        assert_eq!(asked(&r, OBSERVE), 2);
        assert_eq!(asked(&r, MAIL), 1);
        assert_eq!(asked(&r, WATCH_PUBLISH), 1);
    }

    #[test_id(twopp95)]
    #[test]
    fn an_up_answer_on_a_fresh_task_requests_no_mail() {
        let r = rig(unit(true, "active"));
        assert_eq!(asked(&r, MAIL), 0);
        assert_eq!(asked(&r, WATCH_PUBLISH), 0);
    }

    #[test_id(trseboz)]
    #[test]
    fn a_failed_mail_is_not_retried_by_the_task() {
        let mut r = rig_with(unit(false, "failed"), Err("mail refused".into()));
        r.advance(3_600_000).unwrap();
        assert_eq!(asked(&r, MAIL), 1);
    }

    #[test_id(tbggj1h)]
    #[test]
    fn an_observe_that_times_out_acts_on_nothing() {
        let mut r = TaskRig::new(1, WatchStoreUnit::pinned().registration())
            .unwrap()
            .timing_out();
        let (_, stream, kind) = WatchStoreUnit::boot();
        r.tick(stream, kind).unwrap();
        let names: Vec<_> = r.requested().iter().map(|q| q.name.as_str()).collect();
        assert_eq!(names, [OBSERVE]);
    }

    #[test_id(t35vkw9)]
    #[test]
    fn the_task_arms_no_interval_and_observes_only_when_delivered() {
        let mut r = rig(Snapshot::NotInstalled);
        r.advance(86_400_000).unwrap();
        assert_eq!(asked(&r, OBSERVE), 1);
    }
}
