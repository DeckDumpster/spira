//! The shape every task of a group shares. A task supplies its [`Spec`], its types and its
//! `decide`; the tick, the observe probe and the carried state are driven here.

use std::collections::BTreeMap;

use runtime::calendar::Calendar;
use runtime::event::*;
use runtime::units::{UnitRan, UNIT_RAN};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::answers::{answered_effect, answered_spec, carried, lost_at_restart, WATCH_PUBLISH};
use crate::watch_topics::{self, Published};
use crate::{Settings, Task};

/// An effect built elsewhere, as a journaled act.
impl From<EffectSpec> for Act {
    fn from(spec: EffectSpec) -> Self {
        Act {
            name: spec.name,
            input: spec.input,
            deadline_ms: spec.deadline_ms,
            key: spec.key,
            probe: false,
        }
    }
}

/// What a carry holds on the broker: the `published` of its `watch`, when it has one.
fn published<C: Serialize>(carry: &C) -> Published {
    serde_json::to_value(carry)
        .ok()
        .and_then(|v| serde_json::from_value(v["watch"]["published"].clone()).ok())
        .unwrap_or_default()
}

/// A task's configured values, by key: every key of its row, read once at build.
pub type Cfg = BTreeMap<String, String>;

/// The body of a boot tick. A calendar task's boot tick arms its first elapse and runs
/// nothing unless `catch_up` resumes a pass; any other task's runs the pass unless
/// `resume_at` defers it. Every other tick (body [`FIRE`]) runs the pass. A calendar pass is stamped by `Input::Fire` when it starts.
pub const BOOT: &str = "boot";
pub const FIRE: &str = "";

/// The interests every stub registers: its tick, the outcomes of what it asked for, and
/// the completions of the units it started.
pub const fn interests(tick: EventKindTag) -> [EventKindTag; 5] {
    [
        tick,
        EFFECT_SUCCEEDED,
        EFFECT_FAILED,
        EFFECT_TIMED_OUT,
        UNIT_RAN,
    ]
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cadence {
    /// A monotonic interval: the next tick is a period after this one.
    Every(u64),
    /// An `OnCalendar` spec (S8): the next tick is the next elapse.
    /// The jitter bound in ms: each fire lands in `[elapse, elapse + bound)`; 0 is exact.
    Calendar(Calendar, u64),
}

impl Cadence {
    pub fn next(&self, now_ms: u64) -> u64 {
        match self {
            Cadence::Every(ms) => now_ms + ms,
            Cadence::Calendar(c, _) => c.next_after(now_ms),
        }
    }

    /// What the boot tick at virtual 0 arms: the period, or for a calendar the first
    /// elapse after the epoch. The row's `cadence_ms` is this.
    pub fn first_ms(&self) -> u64 {
        self.next(0)
    }

    pub fn is_calendar(&self) -> bool {
        matches!(self, Cadence::Calendar(..))
    }

    pub fn jitter_ms(&self) -> u64 {
        match self {
            Cadence::Calendar(_, bound) => *bound,
            Cadence::Every(_) => 0,
        }
    }

    /// When a tick armed after `now_ms` fires: [`Cadence::next`] plus a seeded draw below the jitter bound.
    pub fn fire_at(&self, now_ms: u64, ctx: &Ctx) -> u64 {
        match self {
            Cadence::Calendar(_, bound) if *bound > 0 => self.next(now_ms) + ctx.rand_u64() % bound,
            _ => self.next(now_ms),
        }
    }
}

/// The fixed facts of a task, named once in its module.
pub struct Spec {
    pub name: &'static str,
    pub stream: &'static str,
    pub tick: EventKindTag,
    /// The carried-state event; emitted only when the carry changes.
    pub state: EventKindTag,
    /// What a tick asks first: the observe probe, or for a task with no observe the one
    /// read it makes.
    pub probe: &'static str,
    pub probe_deadline_ms: u64,
    /// The key holding the interval in seconds, or the `OnCalendar` spec.
    pub cadence_key: &'static str,
    pub calendar: bool,
    /// Every effect and probe name the task may ask for.
    pub effects: &'static [&'static str],
    /// Every config key building the task reads.
    pub keys: &'static [&'static str],
    /// The key whose value is the observe probe's input, for a task with one; most send none.
    pub probe_input_key: Option<&'static str>,
    /// The key holding a calendar task's jitter in seconds; `None` fires exactly on the slot.
    pub jitter_key: Option<&'static str>,
}

/// What `decide` is handed.
#[derive(Clone, Debug, PartialEq)]
pub enum Input<S> {
    /// A tick, for the single-flight and catch-up rules.
    Fire,
    /// The observe probe's answer.
    Observed(S),
    /// The outcome of one of the task's own effects.
    Outcome {
        effect: String,
        ok: bool,
        body: String,
    },
    /// An effect in flight at a restart, as it was asked: whether it ran is unknown, so it
    /// is neither a success nor a refusal. A probe is never lost.
    Lost(Act),
    /// A unit the task started has ended (P2 long legs, S6).
    Ran(UnitRan),
}

/// One effect or probe `decide` asks for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Act {
    pub name: String,
    pub input: String,
    pub deadline_ms: u64,
    /// The idempotency key its contract's Act table names: one request per `(task, key)` is in flight.
    pub key: String,
    /// A memory-only read rather than a journaled effect.
    pub probe: bool,
}

impl Act {
    fn asked(spec: EffectSpec) -> Act {
        Act {
            name: spec.name,
            key: spec.key,
            input: spec.input,
            deadline_ms: spec.deadline_ms,
            probe: false,
        }
    }

    /// `decide` over the failed outcome a lost effect is to a task that does not tell the two apart.
    pub fn as_failure<S, C>(
        &self,
        decide: fn(&Cfg, &C, &Input<S>, u64) -> Decision<C>,
        cfg: &Cfg,
        carry: &C,
        now_ms: u64,
    ) -> Decision<C> {
        decide(
            cfg,
            carry,
            &Input::Outcome {
                effect: self.name.clone(),
                ok: false,
                body: runtime::engine::LOST_AT_RESTART.into(),
            },
            now_ms,
        )
    }
}

pub type Decision<C> = Result<(C, Vec<Act>), String>;

pub trait Stub: Handler + Sized + 'static {
    type Snapshot: DeserializeOwned;
    type Carry: Serialize + DeserializeOwned + Default + PartialEq + Clone;
    const SPEC: Spec;
    /// What a restart keeps of the carry, as keyed rows.
    const ROWS: &'static [runtime::rows::Part];
    /// The carry lives in memory only: a restart starts from `Carry::default()`.
    const OFF_JOURNAL: bool = false;

    fn from_cfg(get: &dyn Fn(&str) -> Result<String, String>) -> Result<Self, String>;
    fn cadence(&self) -> &Cadence;
    fn cfg(&self) -> &Cfg;
    fn decide(
        cfg: &Cfg,
        carry: &Self::Carry,
        input: &Input<Self::Snapshot>,
        now_ms: u64,
    ) -> Decision<Self::Carry>;
    /// A calendar task's boot tick: the probe input to observe at once because a restart
    /// lost a slot or a pass, or `None`. The timer that held the slot lives in memory only.
    /// A resumed pass is stamped by `Input::Fire`, as a slot's is.
    fn catch_up(carry: &Self::Carry, now_ms: u64, cadence: &Cadence) -> Option<String>;
    /// A non-calendar task's boot tick: when its pass is next due, or `None` to run it now.
    fn resume_at(_carry: &Self::Carry, _cadence: &Cadence, _now_ms: u64) -> Option<u64> {
        None
    }
    /// The part of a carry a restart keeps. A change outside it is noted in memory, writing no
    /// row and committing nothing.
    fn persisted(carry: &Self::Carry) -> Self::Carry {
        carry.clone()
    }
    /// A probe that failed or timed out is asked again a cadence later: for a row whose probe is a write the store may refuse, or a period-less row whose failed read nothing else would wake.
    const RETRY_PROBE: bool = false;
    /// An observe `decide` refuses is asked again a cadence later.
    const RETRY_REFUSED: bool = false;
    /// The effects that write, among those this task asks for as a `probe`.
    const QUIET: &'static [&'static str] = &[];
    /// The events beyond the kit's own that wake this task, on whatever stream they come.
    const HEARS: &'static [EventKindTag] = &[];
    /// What an event of [`Stub::HEARS`] asks for.
    fn heard(&self, _view: &Projection, _ev: &Event) -> Vec<Command> {
        vec![]
    }
    /// When the task's tick should run next because of what an observe answered, given the
    /// carry `decide` returned: a `Command::Due` beside the answer's other commands, or `None`.
    fn due_after(
        _cfg: &Cfg,
        _carry: &Self::Carry,
        _snapshot: &Self::Snapshot,
        _now_ms: u64,
    ) -> Option<u64> {
        None
    }
    /// When the task's tick should run next because an effect it asked for ended with `ok`, given the carry `decide` returned.
    fn due_after_outcome(
        _cfg: &Cfg,
        _carry: &Self::Carry,
        _effect: &str,
        _ok: bool,
        _now_ms: u64,
    ) -> Option<u64> {
        None
    }
    /// When the task's tick should run next because of what any input showed, given the carry
    /// `decide` returned: a `Command::Due` beside the input's other commands, or `None`.
    fn due_on(
        _cfg: &Cfg,
        _carry: &Self::Carry,
        _input: &Input<Self::Snapshot>,
        _now_ms: u64,
    ) -> Option<u64> {
        None
    }
    /// The observe probe's input.
    fn probe_input(cfg: &Cfg, carry: &Self::Carry) -> String {
        let held = || watch_topics::carried(Self::SPEC.name, &published(carry));
        Self::SPEC
            .probe_input_key
            .map_or_else(held, |k| cfg.get(k).cloned().unwrap_or_default())
    }
    /// The body `decide` is handed for a failed or timed-out effect, given what was asked.
    fn failure_body(request: &EffectSpec, body: &str) -> String {
        plain_failure(request, body)
    }

    fn registration(self) -> Registration {
        Registration::new(Self::SPEC.name, self).with_rows(runtime::row_codec!(
            Self::SPEC.stream,
            Self::SPEC.state,
            Self::ROWS
        ))
    }
}

/// Every key in `keys`, each read once through `get`, or the first that does not resolve.
pub fn configure(
    keys: &[&str],
    get: &dyn Fn(&str) -> Result<String, String>,
) -> Result<Cfg, String> {
    keys.iter()
        .map(|k| get(k).map(|v| (k.to_string(), v)))
        .collect()
}

/// The cadence from `cfg[key]`: positive seconds, or an `OnCalendar` spec.
pub fn cadence(
    cfg: &Cfg,
    key: &str,
    calendar: bool,
    jitter_key: Option<&str>,
) -> Result<Cadence, String> {
    let raw = cfg
        .get(key)
        .ok_or_else(|| format!("{key} is read but not declared"))?;
    if calendar {
        let jitter_ms = match jitter_key {
            None => 0,
            Some(j) => {
                let v = cfg
                    .get(j)
                    .ok_or_else(|| format!("{j} is read but not declared"))?;
                v.trim()
                    .parse::<u64>()
                    .ok()
                    .and_then(|s| s.checked_mul(1000))
                    .ok_or_else(|| {
                        format!("{j} must be a non-negative integer of seconds, got {v:?}")
                    })?
            }
        };
        return Calendar::parse(raw)
            .map(|c| Cadence::Calendar(c, jitter_ms))
            .map_err(|e| format!("{key}: {e}"));
    }
    raw.trim()
        .parse::<u64>()
        .ok()
        .filter(|s| *s > 0)
        .map(|s| Cadence::Every(s * 1000))
        .ok_or_else(|| format!("{key} must be a positive integer, got {raw:?}"))
}

/// `T` from the `Settings` its row is built with: each key as `Settings::from_lookup` read
/// it into `task_config`, never the process's own config door. A key the settings lack (no
/// row of a composed group declares it) is a broken table, and refuses the build naming it.
pub fn built<T: Stub, S: Settings>(settings: &S) -> T {
    let get = |k: &str| {
        settings.task_config().get(k).cloned().ok_or_else(|| {
            format!("{k} is not in the settings (no row of a composed group declares it)")
        })
    };
    T::from_cfg(&get).unwrap_or_else(|e| panic!("{}: {e}", T::SPEC.name))
}

pub fn build<T: Stub, S: Settings>(settings: &S) -> Registration {
    built::<T, S>(settings).registration()
}

pub fn cadence_ms<T: Stub, S: Settings>(settings: &S) -> u64 {
    built::<T, S>(settings).cadence().first_ms()
}

pub fn boot<T: Stub>() -> (&'static str, &'static str, EventKind) {
    (
        T::SPEC.name,
        T::SPEC.stream,
        EventKind::new(T::SPEC.tick, BOOT),
    )
}

/// [`Stub::catch_up`] for a task whose boot tick only arms the next slot.
pub fn no_catch_up<C>(_: &C, _: u64, _: &Cadence) -> Option<String> {
    None
}

/// [`Stub::catch_up`] for a calendar row that wakes on what it reads: a restart loses the `Due` its last observe armed, so the boot tick observes.
pub fn catch_up_always<C>(_: &C, _: u64, _: &Cadence) -> Option<String> {
    Some(String::new())
}

/// The first interval of the row's cadence, from its config: how long a check that found something held waits to look again.
pub fn first_cadence_ms(cfg: &Cfg, spec: &Spec) -> Option<u64> {
    cadence(cfg, spec.cadence_key, spec.calendar, spec.jitter_key)
        .ok()
        .map(|c| c.first_ms())
}

/// [`Stub::failure_body`] for a task that needs only the outcome's own text.
pub fn plain_failure(_: &EffectSpec, body: &str) -> String {
    body.to_string()
}

/// The handler body every task of the kit shares.
pub fn handle<T: Stub>(t: &T, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
    let spec = &T::SPEC;
    let stream = StreamKey(spec.stream.into());
    if ev.kind.tag == UNIT_RAN {
        return match UnitRan::from_event_kind(&ev.kind).filter(|r| r.key_for(spec.name).is_some()) {
            Some(ran) => run(t, ctx, view, &stream, Input::Ran(ran), ev.at),
            None => vec![],
        };
    }
    if T::HEARS.contains(&ev.kind.tag.as_str()) {
        return t.heard(view, ev);
    }
    if ev.stream != stream {
        return vec![];
    }
    if ev.kind.tag == spec.tick {
        let mut cmds = vec![];
        let boot_tick = ev.kind.body == BOOT;
        if boot_tick && !t.cadence().is_calendar() {
            let due = T::resume_at(
                &carried::<T::Carry>(view, &stream, spec.state),
                t.cadence(),
                ev.at,
            );
            if let Some(at) = due.filter(|at| *at > ev.at) {
                return vec![Command::Timer {
                    at,
                    kind: EventKind::new(spec.tick, FIRE),
                }];
            }
        }
        let booting = boot_tick && t.cadence().is_calendar();
        let resumed = if booting {
            T::catch_up(
                &carried::<T::Carry>(view, &stream, spec.state),
                ev.at,
                t.cadence(),
            )
        } else {
            None
        };
        if t.cadence().is_calendar() && (!booting || resumed.is_some()) {
            cmds.extend(run(t, ctx, view, &stream, Input::Fire, ev.at));
        }
        if !booting {
            let input = T::probe_input(t.cfg(), &carried::<T::Carry>(view, &stream, spec.state));
            cmds.push(Command::Probe(EffectSpec::probe(
                spec.probe,
                input,
                spec.probe_deadline_ms,
            )));
        } else if let Some(input) = resumed {
            cmds.push(Command::Probe(EffectSpec::probe(
                spec.probe,
                input,
                spec.probe_deadline_ms,
            )));
        }
        cmds.push(Command::Timer {
            at: t.cadence().fire_at(ev.at, ctx),
            kind: EventKind::new(spec.tick, FIRE),
        });
        return cmds;
    }
    let Some(asked) = answered_effect(view, ev) else {
        return vec![];
    };
    if asked == spec.probe {
        if ev.kind.tag != EFFECT_SUCCEEDED {
            return if T::RETRY_PROBE {
                vec![Command::Due {
                    at: t.cadence().next(ev.at),
                }]
            } else {
                vec![]
            };
        }
        let Ok(snap) = serde_json::from_str::<T::Snapshot>(&ev.kind.body) else {
            return vec![];
        };
        return run(t, ctx, view, &stream, Input::Observed(snap), ev.at);
    }
    if asked == WATCH_PUBLISH {
        // A topic's outcome is no input to `decide`; only a publish lost at a restart is owed.
        return watch_topics::again(
            view,
            ev,
            &published(&carried::<T::Carry>(view, &stream, spec.state)),
        )
        .map(Command::Effect)
        .into_iter()
        .collect();
    }
    if !spec.effects.contains(&asked.as_str()) {
        return vec![];
    }
    if let Some(request) = answered_spec(view, ev).filter(|_| lost_at_restart(ev)) {
        return run(
            t,
            ctx,
            view,
            &stream,
            Input::Lost(Act::asked(request)),
            ev.at,
        );
    }
    let ok = ev.kind.tag == EFFECT_SUCCEEDED;
    let body = answered_spec(view, ev).filter(|_| !ok).map_or_else(
        || ev.kind.body.clone(),
        |request| T::failure_body(&request, &ev.kind.body),
    );
    run(
        t,
        ctx,
        view,
        &stream,
        Input::Outcome {
            effect: asked,
            ok,
            body,
        },
        ev.at,
    )
}

fn run<T: Stub>(
    t: &T,
    ctx: &Ctx,
    view: &Projection,
    stream: &StreamKey,
    input: Input<T::Snapshot>,
    now: u64,
) -> Vec<Command> {
    let carry = carried::<T::Carry>(view, stream, T::SPEC.state);
    match T::decide(t.cfg(), &carry, &input, now) {
        Ok((next, acts)) => {
            let mut cmds = vec![];
            if next != carry {
                let state = EventKind::new(
                    T::SPEC.state,
                    &serde_json::to_string(&next).unwrap_or_default(),
                );
                cmds.push(
                    if T::OFF_JOURNAL || T::persisted(&next) == T::persisted(&carry) {
                        Command::Note(state)
                    } else {
                        Command::Emit(state)
                    },
                );
            }
            let due = match &input {
                Input::Observed(snap) => T::due_after(t.cfg(), &next, snap, now),
                Input::Outcome { effect, ok, .. } => {
                    T::due_after_outcome(t.cfg(), &next, effect, *ok, now)
                }
                _ => None,
            };
            cmds.extend(due.map(|at| Command::Due { at }));
            cmds.extend(T::due_on(t.cfg(), &next, &input, now).map(|at| Command::Due { at }));
            for a in acts {
                let quiet = T::QUIET.contains(&a.name.as_str());
                let spec = EffectSpec::keyed(a.name, a.key, a.input, a.deadline_ms);
                cmds.push(match a.probe {
                    true if quiet => Command::Quiet(spec),
                    true => Command::Probe(spec),
                    false => Command::Effect(spec),
                });
            }
            cmds
        }
        Err(why) => {
            ctx.event()
                .set(&format!("{}.refused", T::SPEC.name), why.as_str());
            if T::RETRY_REFUSED && matches!(input, Input::Observed(_)) {
                return vec![Command::Due {
                    at: t.cadence().next(now),
                }];
            }
            vec![]
        }
    }
}

/// The names of `acts`, in order, for parity assertions.
pub fn names(acts: &[Act]) -> Vec<&str> {
    acts.iter().map(|a| a.name.as_str()).collect()
}

/// The acceptance helpers T1–T6 (design §6) for a stub, used by `tests/task_{b,c}_*.rs`.
pub mod testing {
    use super::*;
    use runtime::journal::Journal;
    use runtime::taskrig::{assert_silent_tick, effects_runnable, TaskRig, PLANTED_UNKNOWN};

    /// The launchers `tests/it/no_spawn.rs` scans for, each split so this file does not name one.
    pub const LAUNCHERS: &[&str] = &[
        concat!("Command", "::new"),
        concat!("std", "::process"),
        concat!("process", "::Command"),
        concat!("libc", "::fork"),
        concat!("libc", "::exec"),
        concat!("posix", "_spawn"),
        concat!("nix", "::unistd"),
    ];

    /// A config door that answers exactly `T`'s declared keys, `set` first and `"fixture"`
    /// otherwise, and refuses any other key: building through it proves every key read is
    /// declared on the row.
    pub fn lookup<T: Stub>(set: &[(&str, &str)]) -> impl Fn(&str) -> Result<String, String> {
        let set: BTreeMap<String, String> = set
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k: &str| {
            if !T::SPEC.keys.contains(&k) {
                return Err(format!(
                    "{k} is read but {} does not declare it",
                    T::SPEC.name
                ));
            }
            Ok(set.get(k).cloned().unwrap_or_else(|| "fixture".into()))
        }
    }

    pub fn handler<T: Stub>(set: &[(&str, &str)]) -> T {
        T::from_cfg(&lookup::<T>(set)).unwrap_or_else(|e| panic!("{}: {e}", T::SPEC.name))
    }

    /// A rig on `T` whose observe probe answers `snapshot`, booted.
    pub fn rig<T: Stub>(seed: u64, set: &[(&str, &str)], snapshot: &str) -> TaskRig {
        rig_cycle::<T>(seed, set, vec![snapshot.to_string()])
    }

    /// A rig on `T` whose observe probe answers `answers` in turn, round and round, booted.
    pub fn rig_cycle<T: Stub>(seed: u64, set: &[(&str, &str)], answers: Vec<String>) -> TaskRig {
        let asked = std::sync::atomic::AtomicUsize::new(0);
        let answer = move |_: &str| {
            Ok(
                answers[asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) % answers.len()]
                    .clone(),
            )
        };
        let mut r = TaskRig::new(seed, handler::<T>(set).registration())
            .unwrap()
            .double(T::SPEC.probe, answer);
        let (_, stream, kind) = boot::<T>();
        r.tick(stream, kind).unwrap();
        r
    }

    /// Panics with the handler's own panic when the stream was quarantined, so a stub's
    /// `unimplemented!` is the failure a test reports rather than a silent poisoned stream.
    pub fn assert_ported(rig: &TaskRig, stream: &str) {
        if let Some(p) = rig
            .journal
            .poisoned(&StreamKey(stream.into()))
            .expect("read poison")
        {
            panic!("{}", p.message);
        }
    }

    /// The last carried state `rig` journaled on `T`'s stream.
    pub fn recorded<T: Stub>(rig: &TaskRig) -> Option<T::Carry> {
        rig.journaled()
            .into_iter()
            .rev()
            .find(|e| e.stream.0 == T::SPEC.stream && e.kind.tag == T::SPEC.state)
            .and_then(|e| serde_json::from_str(&e.kind.body).ok())
    }

    /// T1: `T` builds from its declared keys alone, its boot tick arms the first tick at
    /// `first_ms`, and `row` carries its declared keys and effects.
    pub fn t1_registered_and_boots<T: Stub, S, E>(
        row: &Task<S, E>,
        set: &[(&str, &str)],
        first_ms: u64,
    ) {
        assert_eq!(row.name, T::SPEC.name);
        let rig = boots_by_period::<T>(row.period.is_some(), set, first_ms);
        for q in rig.requested() {
            assert!(
                T::SPEC.effects.contains(&q.name.as_str()),
                "{} asked for undeclared {}",
                T::SPEC.name,
                q.name
            );
        }
        assert_eq!(row.effects, T::SPEC.effects);
        assert_eq!(
            row.keys
                .iter()
                .flat_map(|k| k.iter().copied())
                .collect::<Vec<_>>(),
            T::SPEC.keys
        );
        assert_eq!(row.stream(), T::SPEC.stream);
    }

    /// `T` booted: with a period, its boot tick arms the first tick in `[first_ms, first_ms + jitter)`; without one, an hour on
    /// the engine's sweep runs it no tick because time passed.
    pub fn boots_by_period<T: Stub>(
        has_period: bool,
        set: &[(&str, &str)],
        first_ms: u64,
    ) -> TaskRig {
        let h = handler::<T>(set);
        assert_eq!(
            h.cadence().first_ms(),
            first_ms,
            "{}: cadence",
            T::SPEC.name
        );
        let h_jitter_ms = h.cadence().jitter_ms();
        let (_, stream, kind) = boot::<T>();
        assert_eq!(stream, T::SPEC.stream);
        if has_period {
            let mut rig = TaskRig::new(1, h.registration()).unwrap();
            rig.tick(stream, kind).unwrap();
            let armed = rig.engine().next_timer_at().unwrap_or_else(|| {
                panic!("{}: the boot tick must arm the first tick", T::SPEC.name)
            });
            assert!((first_ms..=first_ms + h_jitter_ms.saturating_sub(1)).contains(&armed), "{}: the boot tick must arm the first tick in [{first_ms}, {first_ms} + {h_jitter_ms} ms), got {armed}", T::SPEC.name);
            rig
        } else {
            let wake = runtime::Wake {
                period_ms: None,
                ..Default::default()
            };
            let mut rig = TaskRig::new(1, h.registration().with_wake(wake))
                .unwrap()
                .with_sweep()
                .double(T::SPEC.probe, |_| Ok(String::new()));
            rig.tick(stream, kind).unwrap();
            rig.advance(3_600_000).unwrap();
            let by_time = rig.engine().status().tasks[0]
                .runs_by_wake
                .get("timer")
                .copied()
                .unwrap_or(0);
            assert_eq!(
                by_time,
                0,
                "{}: a row with no period ticked {by_time} times because time passed",
                T::SPEC.name
            );
            rig
        }
    }

    /// T2: on `idle`, a tick journals nothing and asks for nothing beyond its probe.
    pub fn t2_silent<T: Stub>(set: &[(&str, &str)], idle: &str) {
        let mut r = rig::<T>(1, set, idle);
        r.tick(T::SPEC.stream, EventKind::new(T::SPEC.tick, FIRE))
            .unwrap();
        assert_ported(&r, T::SPEC.stream);
        assert_silent_tick(&mut r, T::SPEC.stream);
        assert_ported(&r, T::SPEC.stream);
    }

    /// T4: every declared effect has a real runner (`real`, the names the host routes) and a double in
    /// `sim`, the simulator's names (the matcher refuses a planted name first), and `src`,
    /// the module's text, launches no process.
    pub fn t4_runnable<T: Stub>(src: &str, real: &[&str], sim: &[&str]) {
        assert!(
            launcher(concat!("fn f() { Command", "::new(\"x\"); }")).is_some(),
            "the spawn scan must see a planted launcher"
        );
        assert_eq!(launcher(src), None, "{} launches a process", T::SPEC.name);
        assert!(!real.contains(&PLANTED_UNKNOWN) && !sim.contains(&PLANTED_UNKNOWN));
        assert_eq!(
            effects_runnable(T::SPEC.effects, real, sim),
            Ok(()),
            "{}",
            T::SPEC.name
        );
    }

    /// The first launcher `text` names before its `#[cfg(test)]` tail.
    pub fn launcher(text: &str) -> Option<&'static str> {
        let code = text.split("#[cfg(test)]").next().unwrap_or_default();
        LAUNCHERS.iter().copied().find(|l| code.contains(l))
    }

    /// A rig on `T`, driven by `drive` to a carry worth keeping, restarted on its journal: the
    /// first tick then asks for what the same tick asks of a process that never stopped.
    pub fn assert_boot_matches_an_unstopped_run<T: Stub>(
        set: &'static [(&'static str, &'static str)],
        answers: Vec<String>,
        drive: impl Fn(&mut TaskRig) + Copy,
    ) {
        let make = || {
            let mut r = rig_cycle::<T>(1, set, answers.clone());
            drive(&mut r);
            r
        };
        crate::rig::assert_boot_matches_an_unstopped_run(
            make,
            || handler::<T>(set).registration(),
            T::SPEC.stream,
            EventKind::new(T::SPEC.tick, FIRE),
        );
    }

    /// A rig on `T` as its row runs it, not yet booted: its row's prefixes, no period, the
    /// registration's `min_gap_ms` the cadence, the engine's sweep on.
    pub fn by_wake<T: Stub>(reads: &[&'static str], seed: u64, set: &[(&str, &str)]) -> TaskRig {
        let h = handler::<T>(set);
        let reads = reads.to_vec();
        let wake = runtime::Wake {
            reads,
            period_ms: None,
            min_gap_ms: h.cadence().first_ms(),
            ..Default::default()
        };
        TaskRig::new(seed, h.registration().with_wake(wake))
            .unwrap()
            .with_sweep()
    }

    /// `r` after `T`'s boot tick.
    pub fn booted<T: Stub>(mut r: TaskRig) -> TaskRig {
        let (_, stream, kind) = boot::<T>();
        r.tick(stream, kind).unwrap();
        r
    }

    /// [`by_wake`], booted, its observe probe answered by `answer`.
    pub fn rig_by_wake<T: Stub>(
        reads: &[&'static str],
        set: &[(&str, &str)],
        answer: impl Fn(&str) -> Result<String, String> + Send + Sync + 'static,
    ) -> TaskRig {
        booted::<T>(by_wake::<T>(reads, 1, set).double(T::SPEC.probe, answer))
    }

    /// A rig of `row` alone, as production wakes it, its effects all answered with an empty success; booted.
    pub fn row_rig<S: Settings, E>(row: &Task<S, E>, s: &S, waking: Waking<S, E>) -> TaskRig {
        row_rig_answering(row, s, waking, |_| String::new())
    }

    /// The host's way of giving a row's registration the wake the row declares.
    pub type Waking<S, E> = fn(&Task<S, E>, &S, Registration) -> Registration;

    /// [`row_rig`] with each effect answered by `answer(name)`.
    pub fn row_rig_answering<S: Settings, E>(
        row: &Task<S, E>,
        s: &S,
        waking: Waking<S, E>,
        answer: impl Fn(&str) -> String + Clone + Send + Sync + 'static,
    ) -> TaskRig {
        let reg = waking(row, s, (row.build)(s));
        let mut r = row
            .effects
            .iter()
            .fold(TaskRig::new(1, reg).unwrap().with_sweep(), |r, e| {
                let (name, answer) = (e.to_string(), answer.clone());
                r.double(e, move |_| Ok(answer(&name)))
            });
        let (_, stream, kind) = (row.boot)();
        r.tick(stream, kind).unwrap();
        r
    }

    /// Tells the rig the store moved under `key`.
    pub fn store_moved(rig: &mut TaskRig, rev: u64, key: &str) {
        rig.deliver(
            runtime::event::STORE_STREAM,
            StoreChanged {
                rev,
                keys: vec![key.into()],
                reload: false,
                ..Default::default()
            }
            .kind(),
        )
        .unwrap();
    }

    /// The times `T`'s probe was asked, in order.
    pub fn fired_at<T: Stub>(rig: &TaskRig) -> Vec<u64> {
        rig.requested()
            .iter()
            .filter(|q| q.name == T::SPEC.probe)
            .map(|q| q.at)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pins<'a>(set: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Result<String, String> + 'a {
        move |k| {
            set.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
                .ok_or_else(|| format!("{k} unknown"))
        }
    }

    #[test_id(ti6n17h)]
    #[test]
    fn configure_refuses_naming_the_first_key_the_door_does_not_resolve() {
        let door = pins(&[("A", "1")]);
        assert_eq!(configure(&["A"], &door).unwrap()["A"], "1");
        assert_eq!(configure(&["A", "B", "C"], &door), Err("B unknown".into()));
    }

    #[test_id(tc0g81d)]
    #[test]
    fn a_cadence_is_positive_seconds_or_a_calendar_and_nothing_else() {
        let cfg = |v: &str| configure(&["K"], &pins(&[("K", v)])).unwrap();
        assert_eq!(
            cadence(&cfg("60"), "K", false, None).unwrap(),
            Cadence::Every(60_000)
        );
        assert!(cadence(&cfg("0"), "K", false, None).is_err());
        assert!(cadence(&cfg("soon"), "K", false, None).is_err());
        assert!(cadence(&cfg("*-*-* 04:20:00"), "K", true, None)
            .unwrap()
            .is_calendar());
        assert!(cadence(&cfg("60"), "ABSENT", false, None).is_err());
    }

    #[test_id(txrg1qj)]
    #[test]
    fn a_calendar_jitter_is_whole_seconds_and_a_period_has_none() {
        let cfg = configure(&["K", "J"], &pins(&[("K", "*-*-* 04:20:00"), ("J", "300")])).unwrap();
        assert_eq!(
            cadence(&cfg, "K", true, Some("J")).unwrap().jitter_ms(),
            300_000
        );
        assert_eq!(Cadence::Every(5).jitter_ms(), 0);
        let bad = configure(&["K", "J"], &pins(&[("K", "*-*-* 04:20:00"), ("J", "-1")])).unwrap();
        assert!(cadence(&bad, "K", true, Some("J")).is_err());
    }

    use crate::fixture::{event, requested, show, view, Pins};
    use runtime::units::{Exit, UnitHandle};

    #[derive(Deserialize)]
    struct Snap {
        n: u32,
    }

    #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
    struct Carry {
        n: u32,
        seen: u32,
        last: String,
        watch: crate::watch_topics::Watched,
    }

    struct Fake<const CAL: bool, const RETRY: bool> {
        cadence: Cadence,
        cfg: Cfg,
    }

    impl<const CAL: bool, const RETRY: bool> Handler for Fake<CAL, RETRY> {
        fn interests(&self) -> &[EventKindTag] {
            &[]
        }
        fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
            handle(self, ctx, view, ev)
        }
    }

    impl<const CAL: bool, const RETRY: bool> Stub for Fake<CAL, RETRY> {
        type Snapshot = Snap;
        type Carry = Carry;
        const SPEC: Spec = Spec {
            name: "t",
            stream: "t.stream",
            tick: "t.tick",
            state: "t.state",
            probe: "t.observe",
            probe_deadline_ms: 77,
            cadence_key: "period",
            calendar: CAL,
            effects: &["t.write", "t.quiet", "t.read"],
            keys: &["period"],
            probe_input_key: None,
            jitter_key: None,
        };
        const ROWS: &'static [runtime::rows::Part] = &[];
        const RETRY_PROBE: bool = RETRY;
        const RETRY_REFUSED: bool = RETRY;
        const QUIET: &'static [&'static str] = &["t.quiet"];
        const HEARS: &'static [EventKindTag] = &["t.hear"];

        fn from_cfg(get: &dyn Fn(&str) -> Result<String, String>) -> Result<Self, String> {
            let cfg = configure(Self::SPEC.keys, get)?;
            Ok(Fake {
                cadence: cadence(&cfg, "period", CAL, None)?,
                cfg,
            })
        }
        fn cadence(&self) -> &Cadence {
            &self.cadence
        }
        fn cfg(&self) -> &Cfg {
            &self.cfg
        }
        fn decide(_: &Cfg, carry: &Carry, input: &Input<Snap>, _: u64) -> Decision<Carry> {
            let mut next = carry.clone();
            let mut acts = vec![];
            let act = |name: &str, probe: bool| Act {
                name: name.into(),
                input: "in".into(),
                deadline_ms: 5,
                key: format!("{name}/k"),
                probe,
            };
            match input {
                Input::Fire => next.last = "fire".into(),
                Input::Observed(Snap { n: 99 }) => return Err("refused".into()),
                Input::Observed(s) => {
                    next.n = s.n;
                    if s.n != carry.n {
                        acts = vec![
                            act("t.write", false),
                            act("t.quiet", true),
                            act("t.read", true),
                        ];
                    }
                }
                Input::Outcome { effect, ok, body } => {
                    next.seen += u32::from(*ok);
                    next.last = format!("{effect}:{ok}:{body}");
                }
                Input::Lost(a) => next.last = format!("lost:{}", a.name),
                Input::Ran(r) => next.last = format!("ran:{:?}", r.exit),
            }
            Ok((next, acts))
        }
        fn catch_up(carry: &Carry, _: u64, _: &Cadence) -> Option<String> {
            (carry.n == 1).then(|| "resume".to_string())
        }
        fn resume_at(carry: &Carry, _: &Cadence, now_ms: u64) -> Option<u64> {
            match carry.n {
                3 => Some(now_ms + 500),
                2 => Some(now_ms.saturating_sub(1)),
                _ => None,
            }
        }
        fn persisted(carry: &Carry) -> Carry {
            Carry {
                seen: 0,
                last: String::new(),
                ..carry.clone()
            }
        }
        fn heard(&self, _: &Projection, ev: &Event) -> Vec<Command> {
            vec![Command::Due { at: ev.at + 1 }]
        }
        fn due_after(_: &Cfg, _: &Carry, snap: &Snap, now_ms: u64) -> Option<u64> {
            (snap.n > 5).then_some(now_ms + 10)
        }
        fn due_after_outcome(_: &Cfg, _: &Carry, _: &str, ok: bool, now_ms: u64) -> Option<u64> {
            (!ok).then_some(now_ms + 20)
        }
        fn due_on(_: &Cfg, _: &Carry, input: &Input<Snap>, now_ms: u64) -> Option<u64> {
            matches!(input, Input::Ran(_)).then_some(now_ms + 30)
        }
    }

    type Every = Fake<false, false>;
    type Retrying = Fake<false, true>;
    type Calendared = Fake<true, false>;

    fn stub<T: Stub>(period: &str) -> T {
        T::from_cfg(&pins(&[("period", period)])).unwrap()
    }

    fn carried_at(n: u32) -> Event {
        let body = serde_json::to_string(&Carry {
            n,
            ..Default::default()
        })
        .unwrap();
        event("t.stream", "t.state", &body, 1, "state", None)
    }

    fn tick(body: &str, at: u64) -> Event {
        event("t.stream", "t.tick", body, at, "tick", None)
    }

    fn timer(at: u64) -> String {
        format!("timer {at} t.tick ")
    }

    fn observe_probe(input: &str) -> String {
        format!("probe t.observe|t.observe|{input}|77")
    }

    fn stated(c: &Carry) -> String {
        format!("t.state {}", serde_json::to_string(c).unwrap())
    }

    fn handled<T: Stub>(t: &T, events: &[Event], ev: &Event) -> Vec<String> {
        let mut all = events.to_vec();
        all.push(ev.clone());
        show(&handle(t, &Ctx::new(ev.at, 1), &view(&all), ev))
    }

    fn answered(
        t: &impl Stub,
        stream_events: &[Event],
        spec: EffectSpec,
        tag: &str,
        body: &str,
        at: u64,
    ) -> Vec<String> {
        let mut events = stream_events.to_vec();
        events.push(requested("t.stream", "req", &spec));
        handled(
            t,
            &events,
            &event("t.stream", tag, body, at, "ans", Some("req")),
        )
    }

    #[test_id(txwe19c)]
    #[test]
    fn a_boot_tick_of_a_period_task_probes_at_once_and_arms_the_next_tick_a_period_on() {
        let out = handled(&stub::<Every>("60"), &[], &tick(BOOT, 1_000));
        assert_eq!(out, [observe_probe(""), timer(61_000)]);
    }

    #[test_id(tvxfao7)]
    #[test]
    fn a_boot_tick_of_a_period_task_defers_its_pass_to_the_time_the_carry_resumes_at() {
        let out = handled(&stub::<Every>("60"), &[carried_at(3)], &tick(BOOT, 1_000));
        assert_eq!(out, [timer(1_500)]);
    }

    #[test_id(tk8sm86)]
    #[test]
    fn a_resume_time_already_past_runs_the_pass_now() {
        let out = handled(&stub::<Every>("60"), &[carried_at(2)], &tick(BOOT, 1_000));
        assert_eq!(out, [observe_probe(""), timer(61_000)]);
        let out = handled(&stub::<Every>("60"), &[carried_at(4)], &tick(BOOT, 1_000));
        assert_eq!(out, [observe_probe(""), timer(61_000)]);
    }

    #[test_id(t07efwe)]
    #[test]
    fn a_boot_tick_of_a_calendar_task_arms_its_first_elapse_and_runs_nothing() {
        let out = handled(&stub::<Calendared>("*-*-* 04:20:00"), &[], &tick(BOOT, 0));
        assert_eq!(out, [timer(15_600_000)]);
    }

    #[test_id(tl8il9v)]
    #[test]
    fn a_boot_tick_of_a_calendar_task_resumes_a_pass_the_restart_lost() {
        let out = handled(
            &stub::<Calendared>("*-*-* 04:20:00"),
            &[carried_at(1)],
            &tick(BOOT, 0),
        );
        let fired = Carry {
            n: 1,
            last: "fire".into(),
            ..Default::default()
        };
        assert_eq!(
            out,
            [
                format!("note {}", stated(&fired)),
                observe_probe("resume"),
                timer(15_600_000),
            ]
        );
    }

    #[test_id(t5qefsh)]
    #[test]
    fn a_fire_of_a_calendar_task_runs_the_pass_before_it_probes() {
        let out = handled(
            &stub::<Calendared>("*-*-* 04:20:00"),
            &[],
            &tick(FIRE, 15_600_000),
        );
        assert!(out[0].starts_with("note t.state"), "{out:?}");
        assert_eq!(out[1], observe_probe(""));
        assert_eq!(out[2], timer(15_600_000 + 86_400_000));
    }

    #[test_id(t3jzfdy)]
    #[test]
    fn a_fire_of_a_period_task_only_probes_and_rearms() {
        let out = handled(&stub::<Every>("2"), &[], &tick(FIRE, 10));
        assert_eq!(out, [observe_probe(""), timer(2_010)]);
    }

    #[test_id(tsu3yot)]
    #[test]
    fn a_tick_on_another_stream_is_not_this_tasks_to_answer() {
        let ev = event("other", "t.tick", FIRE, 1, "x", None);
        assert!(handled(&stub::<Every>("60"), &[], &ev).is_empty());
    }

    #[test_id(t83im82)]
    #[test]
    fn an_observe_answer_that_moves_the_carry_emits_it_and_asks_for_each_act_by_its_kind() {
        let out = answered(
            &stub::<Every>("60"),
            &[],
            EffectSpec::probe("t.observe", "", 77),
            EFFECT_SUCCEEDED,
            r#"{"n":4}"#,
            100,
        );
        let spec = |n: &str| format!("{n}|{n}/k|in|5");
        let state = Carry {
            n: 4,
            ..Default::default()
        };
        assert_eq!(
            out,
            [
                format!("emit {}", stated(&state)),
                format!("effect {}", spec("t.write")),
                format!("quiet {}", spec("t.quiet")),
                format!("probe {}", spec("t.read")),
            ]
        );
    }

    #[test_id(txfd35t)]
    #[test]
    fn an_observe_answer_that_leaves_the_carry_unmoved_asks_for_nothing() {
        let out = answered(
            &stub::<Every>("60"),
            &[carried_at(4)],
            EffectSpec::probe("t.observe", "", 77),
            EFFECT_SUCCEEDED,
            r#"{"n":4}"#,
            100,
        );
        assert!(out.is_empty(), "{out:?}");
    }

    #[test_id(tagxi08)]
    #[test]
    fn an_observe_answer_arms_the_due_time_the_task_computes_from_the_snapshot() {
        let out = answered(
            &stub::<Every>("60"),
            &[carried_at(6)],
            EffectSpec::probe("t.observe", "", 77),
            EFFECT_SUCCEEDED,
            r#"{"n":6}"#,
            100,
        );
        assert_eq!(out, ["due 110"]);
    }

    #[test_id(taqsp8q)]
    #[test]
    fn a_failed_probe_is_asked_again_a_cadence_later_only_by_a_task_that_retries_it() {
        let probe = || EffectSpec::probe("t.observe", "", 77);
        let again = answered(
            &stub::<Retrying>("60"),
            &[],
            probe(),
            EFFECT_FAILED,
            "no",
            100,
        );
        assert_eq!(again, ["due 60100"]);
        let timed = answered(
            &stub::<Retrying>("60"),
            &[],
            probe(),
            EFFECT_TIMED_OUT,
            "",
            100,
        );
        assert_eq!(timed, ["due 60100"]);
        assert!(answered(&stub::<Every>("60"), &[], probe(), EFFECT_FAILED, "no", 100).is_empty());
    }

    #[test_id(twua9uq)]
    #[test]
    fn an_observe_answer_that_is_no_snapshot_is_ignored() {
        let probe = EffectSpec::probe("t.observe", "", 77);
        assert!(answered(
            &stub::<Retrying>("60"),
            &[],
            probe,
            EFFECT_SUCCEEDED,
            "garbage",
            1
        )
        .is_empty());
    }

    #[test_id(tullc1z)]
    #[test]
    fn a_snapshot_decide_refuses_is_asked_again_only_by_a_task_that_retries_refusals() {
        let probe = || EffectSpec::probe("t.observe", "", 77);
        let body = r#"{"n":99}"#;
        let again = answered(
            &stub::<Retrying>("60"),
            &[],
            probe(),
            EFFECT_SUCCEEDED,
            body,
            100,
        );
        assert_eq!(again, ["due 60100"]);
        assert!(answered(
            &stub::<Every>("60"),
            &[],
            probe(),
            EFFECT_SUCCEEDED,
            body,
            100
        )
        .is_empty());
    }

    #[test_id(t1hvpfx)]
    #[test]
    fn an_effect_outcome_reaches_decide_with_its_body_and_arms_the_due_time_of_a_failure() {
        let write = || EffectSpec::keyed("t.write", "t.write/k", "in", 5);
        let ok = answered(
            &stub::<Every>("60"),
            &[],
            write(),
            EFFECT_SUCCEEDED,
            "done",
            100,
        );
        let state = Carry {
            seen: 1,
            last: "t.write:true:done".into(),
            ..Default::default()
        };
        assert_eq!(
            ok,
            [format!("note {}", stated(&state))],
            "a change outside the persisted part is noted in memory, not emitted"
        );
        let failed = answered(
            &stub::<Every>("60"),
            &[],
            write(),
            EFFECT_FAILED,
            "boom",
            100,
        );
        assert_eq!(failed.last(), Some(&"due 120".to_string()));
    }

    #[test_id(tvaelrn)]
    #[test]
    fn an_effect_the_task_does_not_declare_has_no_outcome_here() {
        let foreign = EffectSpec::keyed("other.write", "k", "in", 5);
        assert!(answered(&stub::<Every>("60"), &[], foreign, EFFECT_SUCCEEDED, "x", 1).is_empty());
    }

    #[test_id(tbz9qx0)]
    #[test]
    fn an_effect_lost_at_a_restart_is_neither_a_success_nor_a_failure() {
        let write = EffectSpec::keyed("t.write", "t.write/k", "in", 5);
        let out = answered(
            &stub::<Every>("60"),
            &[],
            write,
            EFFECT_TIMED_OUT,
            runtime::engine::LOST_AT_RESTART,
            100,
        );
        let state = Carry {
            last: "lost:t.write".into(),
            ..Default::default()
        };
        assert_eq!(out, [format!("note {}", stated(&state))]);
    }

    #[test_id(tssps44)]
    #[test]
    fn a_publish_outcome_is_no_input_to_decide() {
        let publish = EffectSpec::keyed("watch.publish", "k", "{}", 5);
        assert!(answered(
            &stub::<Every>("60"),
            &[],
            publish,
            EFFECT_SUCCEEDED,
            "ok",
            1
        )
        .is_empty());
    }

    fn ran(task: &str, exit: Exit, at: u64) -> Event {
        let r = runtime::units::UnitRan {
            handle: UnitHandle::of(task, "leg1").unwrap(),
            exit,
            duration_ms: 3,
        };
        event("t.stream", UNIT_RAN, &r.event_kind().body, at, "ran", None)
    }

    #[test_id(tdi7mjg)]
    #[test]
    fn the_end_of_a_unit_the_task_started_is_an_input_and_the_end_of_anothers_is_not() {
        let out = handled(&stub::<Every>("60"), &[], &ran("t", Exit::Code(0), 100));
        let state = Carry {
            last: "ran:Code(0)".into(),
            ..Default::default()
        };
        assert_eq!(
            out,
            [format!("note {}", stated(&state)), "due 130".to_string(),]
        );
        assert!(handled(
            &stub::<Every>("60"),
            &[],
            &ran("someone-else", Exit::Code(0), 100)
        )
        .is_empty());
    }

    #[test_id(twpjd5t)]
    #[test]
    fn an_event_the_task_declares_it_hears_is_answered_by_its_own_heard() {
        let ev = event("elsewhere", "t.hear", "", 40, "h", None);
        assert_eq!(handled(&stub::<Every>("60"), &[], &ev), ["due 41"]);
    }

    #[test_id(t5yp8ze)]
    #[test]
    fn a_cadence_next_is_a_period_on_or_the_next_elapse_and_a_jittered_fire_stays_inside_its_bound()
    {
        assert_eq!(Cadence::Every(500).next(10), 510);
        let cal = Cadence::Calendar(Calendar::parse("*-*-* 04:20:00").unwrap(), 5_000);
        assert_eq!(cal.first_ms(), 15_600_000);
        assert_eq!(cal.next(15_600_000), 15_600_000 + 86_400_000);
        let ctx = Ctx::new(0, 9);
        let at = cal.fire_at(0, &ctx);
        assert!((15_600_000..15_605_000).contains(&at), "{at}");
        let exact = Cadence::Calendar(Calendar::parse("*-*-* 04:20:00").unwrap(), 0);
        assert_eq!(exact.fire_at(0, &ctx), 15_600_000);
        assert_eq!(Cadence::Every(500).fire_at(10, &ctx), 510);
    }

    #[test_id(tnvp7qu)]
    #[test]
    fn a_boot_tick_is_named_for_the_task_and_carries_the_boot_body() {
        assert_eq!(
            boot::<Every>(),
            ("t", "t.stream", EventKind::new("t.tick", BOOT))
        );
    }

    #[test_id(tiwsohh)]
    #[test]
    fn a_task_is_built_from_the_settings_its_row_pins_and_refuses_naming_a_key_they_lack() {
        let settings = Pins::of(&[("period", "3")]);
        assert_eq!(cadence_ms::<Every, _>(&settings), 3_000);
        let refused = std::panic::catch_unwind(|| built::<Every, _>(&Pins::of(&[])));
        assert!(refused.is_err());
    }

    #[test_id(tth0eqz)]
    #[test]
    fn the_first_cadence_is_none_when_the_config_does_not_make_one() {
        let spec = &Every::SPEC;
        let cfg = |v: &str| configure(&["period"], &pins(&[("period", v)])).unwrap();
        assert_eq!(first_cadence_ms(&cfg("2"), spec), Some(2_000));
        assert_eq!(first_cadence_ms(&cfg("0"), spec), None);
    }

    #[test_id(tkulfcw)]
    #[test]
    fn a_plain_failure_is_the_outcomes_own_text() {
        let req = EffectSpec::probe("p", "", 1);
        assert_eq!(plain_failure(&req, "why"), "why");
        assert_eq!(Every::failure_body(&req, "why"), "why");
    }

    #[test_id(tiqoi79)]
    #[test]
    fn a_decide_that_asks_for_names_is_read_in_order() {
        let acts = ["a", "b"].map(|n| Act {
            name: n.into(),
            input: String::new(),
            deadline_ms: 1,
            key: String::new(),
            probe: false,
        });
        assert_eq!(names(&acts), ["a", "b"]);
    }

    #[test_id(tia0aiu)]
    #[test]
    fn an_effect_built_elsewhere_is_a_journaled_act_not_a_probe() {
        let act = Act::from(EffectSpec::keyed("n", "k", "i", 9));
        assert_eq!(
            (
                act.name.as_str(),
                act.key.as_str(),
                act.deadline_ms,
                act.probe
            ),
            ("n", "k", 9, false)
        );
    }

    #[test_id(ty33jls)]
    #[test]
    fn a_lost_act_is_decided_as_a_failed_outcome_carrying_the_restart_text() {
        fn decide(_: &Cfg, _: &u32, input: &Input<()>, _: u64) -> Decision<u32> {
            match input {
                Input::Outcome {
                    effect,
                    ok: false,
                    body,
                } => Err(format!("{effect}/{body}")),
                _ => Ok((0, vec![])),
            }
        }
        let act = Act::from(EffectSpec::keyed("n", "k", "i", 9));
        let why = act.as_failure(decide, &Cfg::new(), &0, 1).unwrap_err();
        assert_eq!(why, format!("n/{}", runtime::engine::LOST_AT_RESTART));
    }
}
