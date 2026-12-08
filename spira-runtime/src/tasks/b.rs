//! Family B, reconcilers and alarms, of the scheduler consolidation design
//! (`wiki/projects/spira/designs/scheduler-consolidation-2026-11-03.md`). Its rows join the
//! service through `tasks::FAMILIES`.
//!
//! Each module under `b/` holds its contract (the module doc), its snapshot and carry types,
//! its effect names, its boot tick and registration, and its `decide`.
//!
//! [`kit`] is the shape every family B and C task shares: the tick, the observe probe, the
//! carried state and the acceptance helpers T1–T6 are written against.

use super::{Reads, Task};

/// `Stub` and `Handler` for a stub module's handler struct `$ty`, which has fields `cadence`
/// and `cfg`, beside the module's `SPEC`, `KEYS`, `CADENCE_KEY`, `TICK`, `Snapshot`, `Carry`,
/// `ROW_PARTS` and `decide`.
macro_rules! hosted {
    ($ty:ident) => {
        $crate::tasks::b::hosted!($ty, catch_up = $crate::tasks::b::kit::no_catch_up);
    };
    ($ty:ident, off_journal) => {
        $crate::tasks::b::hosted!($ty, catch_up = $crate::tasks::b::kit::no_catch_up, off_journal = true);
    };
    ($ty:ident, catch_up = $catch_up:path) => {
        $crate::tasks::b::hosted!($ty, catch_up = $catch_up, off_journal = false);
    };
    ($ty:ident, catch_up = $catch_up:path, off_journal = $off:expr) => {
        $crate::tasks::b::hosted!($ty, catch_up = $catch_up, off_journal = $off, failure = $crate::tasks::b::kit::plain_failure);
    };
    ($ty:ident, catch_up = $catch_up:path, failure = $failure:path) => {
        $crate::tasks::b::hosted!($ty, catch_up = $catch_up, off_journal = false, failure = $failure);
    };
    ($ty:ident, catch_up = $catch_up:path, failure = $failure:path, extra = { $($extra:item)* }) => {
        $crate::tasks::b::hosted!($ty, catch_up = $catch_up, off_journal = false, failure = $failure, extra = { $($extra)* });
    };
    ($ty:ident, catch_up = $catch_up:path, extra = { $($extra:item)* }) => {
        $crate::tasks::b::hosted!($ty, catch_up = $catch_up, off_journal = false, failure = $crate::tasks::b::kit::plain_failure, extra = { $($extra)* });
    };
    ($ty:ident, off_journal, extra = { $($extra:item)* }) => {
        $crate::tasks::b::hosted!($ty, catch_up = $crate::tasks::b::kit::no_catch_up, off_journal = true, failure = $crate::tasks::b::kit::plain_failure, extra = { $($extra)* });
    };
    ($ty:ident, extra = { $($extra:item)* }, failure = $failure:path) => {
        $crate::tasks::b::hosted!($ty, catch_up = $crate::tasks::b::kit::no_catch_up, off_journal = false, failure = $failure, extra = { $($extra)* });
    };
    ($ty:ident, catch_up = $catch_up:path, off_journal = $off:expr, failure = $failure:path $(, extra = { $($extra:item)* })?) => {
        impl $crate::tasks::b::kit::Stub for $ty {
            type Snapshot = Snapshot;
            type Carry = Carry;
            const SPEC: $crate::tasks::b::kit::Spec = SPEC;
            const ROWS: &'static [runtime::rows::Part] = ROW_PARTS;
            const OFF_JOURNAL: bool = $off;

            fn from_cfg(get: &dyn Fn(&str) -> Result<String, String>) -> Result<Self, String> {
                let cfg = $crate::tasks::b::kit::configure(KEYS, get)?;
                Ok($ty { cadence: $crate::tasks::b::kit::cadence(&cfg, CADENCE_KEY, SPEC.calendar, SPEC.jitter_key)?, cfg })
            }

            fn cadence(&self) -> &$crate::tasks::b::kit::Cadence {
                &self.cadence
            }

            fn cfg(&self) -> &$crate::tasks::b::kit::Cfg {
                &self.cfg
            }

            fn decide(cfg: &$crate::tasks::b::kit::Cfg, carry: &Carry, input: &$crate::tasks::b::kit::Input<Snapshot>, now_ms: u64) -> $crate::tasks::b::kit::Decision<Carry> {
                decide(cfg, carry, input, now_ms)
            }

            fn catch_up(carry: &Carry, now_ms: u64, cadence: &$crate::tasks::b::kit::Cadence) -> Option<String> {
                $catch_up(carry, now_ms, cadence)
            }

            fn failure_body(request: &runtime::event::EffectSpec, body: &str) -> String {
                $failure(request, body)
            }

            $($($extra)*)?
        }

        impl $ty {
            /// The first tick, handed to `Engine::start` each time the process starts.
            pub fn boot() -> (&'static str, &'static str, runtime::event::EventKind) {
                $crate::tasks::b::kit::boot::<$ty>()
            }

            pub fn registration(self) -> runtime::event::Registration {
                <$ty as $crate::tasks::b::kit::Stub>::registration(self)
            }
        }

        impl runtime::event::Handler for $ty {
            fn interests(&self) -> &[runtime::event::EventKindTag] {
                static INTERESTS: std::sync::OnceLock<Vec<runtime::event::EventKindTag>> = std::sync::OnceLock::new();
                INTERESTS.get_or_init(|| $crate::tasks::b::kit::interests(TICK).into_iter().chain(<$ty as $crate::tasks::b::kit::Stub>::HEARS.iter().copied()).collect())
            }

            fn handle(&self, ctx: &runtime::event::Ctx, view: &runtime::event::Projection, ev: &runtime::event::Event) -> Vec<runtime::event::Command> {
                $crate::tasks::b::kit::handle(self, ctx, view, ev)
            }
        }
    };
}
pub(crate) use hosted;

pub mod asks_verify;
pub mod incident_alarms;
pub mod incident_settle;
pub mod mail_reconcile;
pub mod reconcile_content;
pub mod reconcile_heimdall;
pub mod reconcile_section;

use asks_verify::AsksVerify;
use incident_alarms::IncidentAlarms;
use incident_settle::IncidentSettle;
use kit::{build, cadence_ms};
use mail_reconcile::MailReconcile;
use reconcile_content::ReconcileContent;
use reconcile_heimdall::ReconcileHeimdall;
use reconcile_section::ReconcileSection;

pub static TASKS: &[Task] = &[
    Task {
        name: reconcile_section::NAME,
        reads: Reads::Looks {
            wakes: &["lifecycle/"],
            looks: &["telemetry/sections/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: ReconcileSection::boot,
        cadence_ms: cadence_ms::<ReconcileSection>,
        files: run_files::<{ RUN_SECTION }>,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: reconcile_section::EFFECTS,
        runners: &[(reconcile_section::PUBLISH, |e, _, _| {
            reconcile_section::publish(&lc(e))
        })],
        keys: &[reconcile_section::KEYS],
        build: build::<ReconcileSection>,
    },
    Task {
        name: reconcile_content::NAME,
        reads: Reads::Only(&["lifecycle/", "planning/", "asks/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: ReconcileContent::boot,
        cadence_ms: cadence_ms::<ReconcileContent>,
        files: run_files::<{ RUN_HALT }>,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: reconcile_content::EFFECTS,
        runners: &[
            (reconcile_content::OBSERVE, |e, _, s| {
                reconcile_content::observe(&lc(e), &e.world.run_dir, &s.input)
            }),
            (reconcile_content::SKEW_CHECK, |e, _, _| {
                reconcile_content::skew_check(&lc(e))
            }),
            (reconcile_content::CLOSE, |e, _, s| {
                reconcile_content::close(&lc(e), &s.input)
            }),
        ],
        keys: &[reconcile_content::KEYS],
        build: build::<ReconcileContent>,
    },
    Task {
        name: reconcile_heimdall::NAME,
        reads: Reads::Only(&["conditions/", "telemetry/sections/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: ReconcileHeimdall::boot,
        cadence_ms: cadence_ms::<ReconcileHeimdall>,
        files: heimdall_files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: reconcile_heimdall::EFFECTS,
        runners: &[
            (reconcile_heimdall::OBSERVE, |e, _, s| {
                reconcile_heimdall::observe(&lc(e), &e.world.run_dir, &s.input, &e.broker)
            }),
            (reconcile_heimdall::RAISE, |e, _, s| {
                reconcile_heimdall::raise(&lc(e), &s.input)
            }),
            (reconcile_heimdall::CLEAR, |e, _, s| {
                reconcile_heimdall::clear(&lc(e), &s.input)
            }),
            (reconcile_heimdall::REFRESH, |e, _, s| {
                reconcile_heimdall::raise(&lc(e), &s.input)
            }),
            (reconcile_heimdall::FALLBACK, |e, _, s| {
                reconcile_heimdall::fallback(&e.world.run_dir, &s.input)
            }),
            (reconcile_heimdall::ALARMS, |e, _, s| {
                e.heimdall_alarms(&s.input)
            }),
            (reconcile_heimdall::BROKER, |e, _, s| {
                reconcile_heimdall::broker(
                    &lc(e),
                    e.mail
                        .as_deref()
                        .cloned()
                        .ok_or_else(|| "no mail environment configured".into()),
                    &s.input,
                )
            }),
        ],
        keys: &[reconcile_heimdall::KEYS],
        build: build::<ReconcileHeimdall>,
    },
    Task {
        name: mail_reconcile::NAME,
        reads: Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: MailReconcile::boot,
        cadence_ms: cadence_ms::<MailReconcile>,
        files: mail_files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: mail_reconcile::EFFECTS,
        runners: &[
            (mail_reconcile::OBSERVE, |e, _, s| mail_reconcile::run(e, s)),
            (mail_reconcile::NOTE, |e, _, s| mail_reconcile::run(e, s)),
            (mail_reconcile::CLOSE, |e, _, s| mail_reconcile::run(e, s)),
            (mail_reconcile::LIFT, |e, _, s| mail_reconcile::run(e, s)),
            (mail_reconcile::ANSWER, |e, _, s| mail_reconcile::run(e, s)),
            (mail_reconcile::INBOX, |e, _, s| mail_reconcile::run(e, s)),
            (mail_reconcile::MARK, |e, _, s| mail_reconcile::run(e, s)),
            (mail_reconcile::PUBLISH, |e, _, s| mail_reconcile::run(e, s)),
        ],
        keys: &[mail_reconcile::KEYS],
        build: build::<MailReconcile>,
    },
    Task {
        name: asks_verify::NAME,
        reads: Reads::Only(&["planning/", "lifecycle/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: AsksVerify::boot,
        cadence_ms: cadence_ms::<AsksVerify>,
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: asks_verify::EFFECTS,
        runners: &[
            (asks_verify::OBSERVE, |e, _, s| {
                e.watch_track(&s.input);
                asks_verify::observe(e, &e.world.ask_label)
            }),
            (asks_verify::CHECK, |e, _, s| asks_verify::run(e, s)),
            (asks_verify::CLOSE, |e, _, s| asks_verify::run(e, s)),
            (asks_verify::WITHDRAW, |e, _, s| asks_verify::run(e, s)),
        ],
        keys: &[asks_verify::KEYS],
        build: build::<AsksVerify>,
    },
    Task {
        name: incident_settle::NAME,
        reads: Reads::Looks {
            wakes: &[
                "lifecycle/",
                "planning/",
                "incidents/",
                "readiness/",
                "deliveries/",
            ],
            looks: &["locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: IncidentSettle::boot,
        cadence_ms: cadence_ms::<IncidentSettle>,
        files: release_files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: incident_settle::EFFECTS,
        runners: &[
            (incident_settle::OBSERVE, |e, _, _| {
                incident_settle::observe(e)
            }),
            (incident_settle::CLOSE, |e, _, s| incident_settle::run(e, s)),
            (incident_settle::NOTE, |e, _, s| incident_settle::run(e, s)),
            (incident_settle::LABEL, |e, _, s| incident_settle::run(e, s)),
            (incident_settle::LOG, |e, _, s| incident_settle::run(e, s)),
        ],
        keys: &[incident_settle::KEYS],
        build: build::<IncidentSettle>,
    },
    Task {
        name: incident_alarms::NAME,
        reads: Reads::Only(&["telemetry/sections/"]),
        plane: runtime::Plane::Work,
        signal: &[incident_alarms::PAGE, incident_alarms::FLOOR_ASK],
        boot: IncidentAlarms::boot,
        cadence_ms: cadence_ms::<IncidentAlarms>,
        files: alarms_files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: incident_alarms::EFFECTS,
        runners: &[
            (incident_alarms::OBSERVE, |e, _, _| {
                incident_alarms::observe_with(&lc(e), &e.world.run_dir, now_ms())
            }),
            (incident_alarms::PAGE, |e, _, s| {
                incident_alarms::send(&incident_alarms::Delivery::over(e)?, &s.input)
            }),
            (incident_alarms::FLOOR_ASK, |e, _, s| {
                incident_alarms::send(&incident_alarms::Delivery::over(e)?, &s.input)
            }),
            (incident_alarms::ATTEMPT, |e, _, s| {
                incident_alarms::attempt(&e.world.run_dir, &s.input)
            }),
            (incident_alarms::PUBLISH, |e, _, s| {
                incident_alarms::publish(&lc(e), &s.input)
            }),
        ],
        keys: &[incident_alarms::KEYS],
        build: build::<IncidentAlarms>,
    },
];

const RUN_HALT: u8 = 0;
const RUN_SECTION: u8 = 1;

/// The run dir's files a row reads: `world.halted`, and for the section row the tsd families its publish reads in the store.
fn run_files<const WHICH: u8>(s: &crate::Settings) -> Vec<std::path::PathBuf> {
    let run = &s.world.run_dir;
    let mut out = vec![run.join("world.halted")];
    if WHICH == RUN_SECTION {
        out.extend(
            [tsd::pass::FAMILY, "round-attribution"].map(|family| tsd::family_path(run, family)),
        );
    }
    out
}

fn heimdall_files(s: &crate::Settings) -> Vec<std::path::PathBuf> {
    let run = &s.world.run_dir;
    vec![
        run.join("world.halted"),
        run.join("world.draining"),
        run.join("dwarf"),
    ]
}

fn mail_files(s: &crate::Settings) -> Vec<std::path::PathBuf> {
    mail_reconcile::watched(
        &s.world.mail,
        s.task_config
            .get(mail_reconcile::READERS_KEY)
            .map_or("", String::as_str),
    )
}

fn release_files(s: &crate::Settings) -> Vec<std::path::PathBuf> {
    s.task_config
        .get("SPIRA_RELEASES")
        .map(std::path::PathBuf::from)
        .into_iter()
        .collect()
}

fn alarms_files(s: &crate::Settings) -> Vec<std::path::PathBuf> {
    let run = &s.world.run_dir;
    vec![tsd::family_path(run, "alarm-attempt")]
}

/// Wall time in ms, for a runner whose reading is an age (the effect itself runs on the host).
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// The store client every family B runner reaches lc-serve through: the world's socket, with the
/// socket client's 5 s deadline.
pub fn lc(e: &crate::Effects) -> spira_store::lc_call::LcClient {
    spira_store::lc_call::LcClient::socket(e.world.lc_socket.clone())
}

/// The shape every family B and C task shares. A task supplies its [`kit::Spec`], its types
/// and its `decide`; the tick, the observe probe and the carried state are driven here.
pub mod kit {
    use std::collections::BTreeMap;

    use runtime::calendar::Calendar;
    use runtime::event::*;
    use runtime::units::{UnitRan, UNIT_RAN};
    use serde::de::DeserializeOwned;
    use serde::{Deserialize, Serialize};

    use crate::watch_topics::{self, Published};
    use crate::watchers::{
        answered_effect, answered_spec, carried, lost_at_restart, WATCH_PUBLISH,
    };
    use crate::Settings;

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
                Cadence::Calendar(_, bound) if *bound > 0 => {
                    self.next(now_ms) + ctx.rand_u64() % bound
                }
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
    /// row of `tasks::all()` declares it) is a broken table, and refuses the build naming it.
    pub fn built<T: Stub>(settings: &Settings) -> T {
        let get = |k: &str| {
            settings.task_config.get(k).cloned().ok_or_else(|| {
                format!("{k} is not in the settings (no row of tasks::all() declares it)")
            })
        };
        T::from_cfg(&get).unwrap_or_else(|e| panic!("{}: {e}", T::SPEC.name))
    }

    pub fn build<T: Stub>(settings: &Settings) -> Registration {
        built::<T>(settings).registration()
    }

    pub fn cadence_ms<T: Stub>(settings: &Settings) -> u64 {
        built::<T>(settings).cadence().first_ms()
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
            return match UnitRan::from_event_kind(&ev.kind)
                .filter(|r| r.key_for(spec.name).is_some())
            {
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
                let input =
                    T::probe_input(t.cfg(), &carried::<T::Carry>(view, &stream, spec.state));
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
        pub fn rig_cycle<T: Stub>(
            seed: u64,
            set: &[(&str, &str)],
            answers: Vec<String>,
        ) -> TaskRig {
            let asked = std::sync::atomic::AtomicUsize::new(0);
            let answer =
                move |_: &str| {
                    Ok(answers
                        [asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) % answers.len()]
                    .clone())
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
        /// `first_ms`, and it is a row of `tasks::all()` with its declared keys and effects.
        pub fn t1_registered_and_boots<T: Stub>(set: &[(&str, &str)], first_ms: u64) {
            let row = crate::tasks::all()
                .find(|t| t.name == T::SPEC.name)
                .unwrap_or_else(|| panic!("{} is not a row of tasks::all()", T::SPEC.name));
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

        /// T4: every declared effect has a real runner (`tasks::routes()`) and a double in
        /// `sim`, the simulator's names (the matcher refuses a planted name first), and `src`,
        /// the module's text, launches no process.
        pub fn t4_runnable<T: Stub>(src: &str, sim: &[&str]) {
            assert!(
                launcher(concat!("fn f() { Command", "::new(\"x\"); }")).is_some(),
                "the spawn scan must see a planted launcher"
            );
            assert_eq!(launcher(src), None, "{} launches a process", T::SPEC.name);
            let real: Vec<&str> = crate::tasks::routes().keys().copied().collect();
            assert!(!real.contains(&PLANTED_UNKNOWN) && !sim.contains(&PLANTED_UNKNOWN));
            assert_eq!(
                effects_runnable(T::SPEC.effects, &real, sim),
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
            crate::tasks::a::kit::assert_boot_matches_an_unstopped_run(
                make,
                || handler::<T>(set).registration(),
                T::SPEC.stream,
                EventKind::new(T::SPEC.tick, FIRE),
            );
        }

        /// A rig on `T` as its row runs it, not yet booted: its row's prefixes, no period, the
        /// registration's `min_gap_ms` the cadence, the engine's sweep on.
        pub fn by_wake<T: Stub>(seed: u64, set: &[(&str, &str)]) -> TaskRig {
            let h = handler::<T>(set);
            let reads = crate::tasks::all()
                .find(|t| t.name == T::SPEC.name)
                .map(|t| t.reads.prefixes().to_vec())
                .unwrap_or_default();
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
            set: &[(&str, &str)],
            answer: impl Fn(&str) -> Result<String, String> + Send + Sync + 'static,
        ) -> TaskRig {
            booted::<T>(by_wake::<T>(1, set).double(T::SPEC.probe, answer))
        }

        /// A rig of `row` alone, as production wakes it, its effects all answered with an empty success; booted.
        pub fn row_rig(row: &crate::tasks::Task, s: &Settings) -> TaskRig {
            row_rig_answering(row, s, |_| String::new())
        }

        /// [`row_rig`] with each effect answered by `answer(name)`.
        pub fn row_rig_answering(
            row: &crate::tasks::Task,
            s: &Settings,
            answer: impl Fn(&str) -> String + Clone + Send + Sync + 'static,
        ) -> TaskRig {
            let reg = crate::waking(row, s, (row.build)(s));
            let mut r =
                row.effects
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
        use super::testing::{self, boots_by_period, fired_at, handler, row_rig_answering};
        use super::*;
        use crate::tasks::Task;
        use runtime::taskrig::TaskRig;

        /// `ReconcileSection` with a row's ask for a `Due` planted on it.
        struct Planted(crate::tasks::b::reconcile_section::ReconcileSection);

        impl Handler for Planted {
            fn interests(&self) -> &[EventKindTag] {
                self.0.interests()
            }
            fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
                handle(self, ctx, view, ev)
            }
        }

        impl Stub for Planted {
            type Snapshot =
                <crate::tasks::b::reconcile_section::ReconcileSection as Stub>::Snapshot;
            type Carry = <crate::tasks::b::reconcile_section::ReconcileSection as Stub>::Carry;
            const SPEC: Spec = <crate::tasks::b::reconcile_section::ReconcileSection as Stub>::SPEC;
            const ROWS: &'static [runtime::rows::Part] =
                <crate::tasks::b::reconcile_section::ReconcileSection as Stub>::ROWS;
            fn from_cfg(get: &dyn Fn(&str) -> Result<String, String>) -> Result<Self, String> {
                crate::tasks::b::reconcile_section::ReconcileSection::from_cfg(get).map(Planted)
            }
            fn cadence(&self) -> &Cadence {
                self.0.cadence()
            }
            fn cfg(&self) -> &Cfg {
                self.0.cfg()
            }
            fn decide(
                cfg: &Cfg,
                carry: &Self::Carry,
                input: &Input<Self::Snapshot>,
                now_ms: u64,
            ) -> Decision<Self::Carry> {
                crate::tasks::b::reconcile_section::ReconcileSection::decide(
                    cfg, carry, input, now_ms,
                )
            }
            fn catch_up(_: &Self::Carry, _: u64, _: &Cadence) -> Option<String> {
                None
            }
            fn due_after(_: &Cfg, _: &Self::Carry, _: &Self::Snapshot, now_ms: u64) -> Option<u64> {
                Some(now_ms + 7_000)
            }
        }

        #[test_id(t1n9w88)]
        #[test]
        fn a_row_with_no_period_boots_with_no_tick_because_time_passed() {
            use crate::tasks::b::reconcile_section::{ReconcileSection, CADENCE_KEY};
            let set = [(CADENCE_KEY, "60")];
            let rig = boots_by_period::<ReconcileSection>(false, &set, 60_000);
            assert_eq!(
                rig.requested()
                    .iter()
                    .filter(|q| q.name == ReconcileSection::SPEC.probe)
                    .count(),
                1,
                "the boot observed once and an hour of the clock alone asked for no more"
            );
        }

        #[test_id(t6o7sap)]
        #[test]
        fn a_row_asking_for_a_due_after_an_observe_runs_its_tick_at_that_time() {
            use crate::tasks::b::reconcile_section::CADENCE_KEY;
            let set = [(CADENCE_KEY, "60")];
            let registration = handler::<Planted>(&set)
                .registration()
                .with_wake(runtime::Wake {
                    period_ms: Some(60_000),
                    ..Default::default()
                });
            let mut r = TaskRig::new(1, registration)
                .unwrap()
                .with_sweep()
                .double(Planted::SPEC.probe, |_| {
                    Ok(r#"{"published":false,"reason":"x"}"#.into())
                });
            let (_, stream, kind) = boot::<Planted>();
            r.tick(stream, kind).unwrap();
            assert_eq!(fired_at::<Planted>(&r), [0]);
            r.advance(6_999).unwrap();
            assert_eq!(fired_at::<Planted>(&r), [0], "the due is not early");
            r.advance(1).unwrap();
            assert_eq!(
                fired_at::<Planted>(&r),
                [0, 7_000],
                "the answer's due ran the tick at its time, before the own-tick timer"
            );
        }

        fn b_rows() -> Vec<&'static Task> {
            super::super::TASKS.iter().collect()
        }

        /// Runs by any wake but the clock's.
        fn runs(e: &runtime::Engine) -> u64 {
            e.status()
                .tasks
                .iter()
                .flat_map(|t| {
                    t.runs_by_wake
                        .iter()
                        .filter(|(wake, _)| *wake != "timer")
                        .map(|(_, n)| n)
                })
                .sum()
        }

        /// What each row's observe answers on a quiet host: a snapshot its `decide` reads and acts on nothing.
        fn quiet(effect: &str) -> &'static str {
            use crate::tasks::b::*;
            match effect {
                reconcile_section::PUBLISH => {
                    r#"{"published":false,"reason":"unchanged within 5m"}"#
                }
                reconcile_content::OBSERVE => r#"{"pass":"head","through_seq":null}"#,
                reconcile_heimdall::OBSERVE => r#"{"db_reachable":true,"sentinel":{"armed":true}}"#,
                mail_reconcile::OBSERVE => r#"{"replies":[],"unread":{}}"#,
                asks_verify::OBSERVE => r#"{"asks":[]}"#,
                incident_settle::OBSERVE => r#"{"incidents":[]}"#,
                _ => "",
            }
        }

        #[test_id(ts3cflr)]
        #[test]
        fn every_quiet_answer_is_a_snapshot_its_row_reads() {
            use crate::tasks::b::*;
            fn reads<S: serde::de::DeserializeOwned>(effect: &str) {
                serde_json::from_str::<S>(quiet(effect))
                    .unwrap_or_else(|e| panic!("{effect}: {e}"));
            }
            reads::<reconcile_section::Snapshot>(reconcile_section::PUBLISH);
            reads::<reconcile_content::Snapshot>(reconcile_content::OBSERVE);
            reads::<reconcile_heimdall::Snapshot>(reconcile_heimdall::OBSERVE);
            reads::<mail_reconcile::Snapshot>(mail_reconcile::OBSERVE);
            reads::<asks_verify::Snapshot>(asks_verify::OBSERVE);
            reads::<incident_settle::Snapshot>(incident_settle::OBSERVE);
        }

        #[test_id(twncrnt)]
        #[test]
        fn an_idle_hour_of_family_b_runs_none_of_its_observes() {
            use runtime::Executor;
            let s = crate::settings::fixture();
            // `incident.alarms` owes its section a republish deadline; its own tests cover its idle hour.
            let rows: Vec<&Task> = b_rows()
                .into_iter()
                .filter(|row| row.name != crate::tasks::b::incident_alarms::NAME)
                .collect();
            let regs: Vec<runtime::Registration> = rows
                .iter()
                .map(|row| crate::waking(row, &s, (row.build)(&s)))
                .collect();
            let clock = runtime::ports::VirtualClock::new(0);
            let changes = std::sync::Arc::new(runtime::changes::ScriptedChanges::default());
            let mut e = runtime::Engine::open(
                runtime::MemJournal::new(),
                std::sync::Arc::new(clock.clone()),
                regs,
                1,
            )
            .unwrap()
            .with_sweep(60_000, changes.clone());
            changes.set(1);
            for row in &rows {
                assert!(row.period.is_none(), "{} has a period", row.name);
                let (_, stream, kind) = (row.boot)();
                e.start(stream, kind);
            }
            let mut asked = 0;
            let answer = |e: &mut runtime::Engine, asked: &mut u64| {
                for p in e.pending_effects() {
                    *asked += 1;
                    e.complete(
                        &p.key,
                        runtime::Outcome::Succeeded(quiet(&p.spec.name).into()),
                    )
                    .unwrap();
                }
                e.run_until_idle().unwrap();
            };
            e.run_until_idle().unwrap();
            answer(&mut e, &mut asked);
            assert!(
                asked > 0,
                "the boot ticks asked for nothing, so the quiet below proves nothing"
            );
            let before = runs(&e);
            asked = 0;
            for _ in 0..61 {
                clock.advance(60_000);
                e.run_until_idle().unwrap();
                answer(&mut e, &mut asked);
            }
            assert_eq!(
                (asked, runs(&e)),
                (0, before),
                "a family b row ran in an idle hour"
            );
        }

        #[test_id(txeq55t)]
        #[test]
        fn every_declared_cause_of_a_family_b_row_wakes_it_once() {
            let s = crate::settings::fixture();
            for row in b_rows() {
                let causes: Vec<(String, bool)> = row
                    .reads
                    .prefixes()
                    .iter()
                    .map(|p| (format!("{p}x"), false))
                    .chain(
                        (row.files)(&s)
                            .iter()
                            .map(|f| (f.display().to_string(), true)),
                    )
                    .collect();
                for (cause, is_file) in causes {
                    let mut r = row_rig_answering(row, &s, |effect| quiet(effect).into());
                    let before = runs(r.engine());
                    if is_file {
                        r.deliver_files(&[&cause]).unwrap();
                    } else {
                        testing::store_moved(&mut r, 5, &cause);
                    }
                    r.advance((row.cadence_ms)(&s) * 2).unwrap();
                    assert_eq!(
                        runs(r.engine()) - before,
                        1,
                        "{}: {cause} must wake the row exactly once",
                        row.name
                    );
                }
            }
        }

        /// Every family-B and family-C row (both build through this kit) builds from the
        /// `Settings` it is handed, with no config door resolved: a planted value there is the
        /// value pinned, and a key the settings lack refuses the build.
        #[test_id(t08phlq)]
        #[test]
        fn built_reads_the_settings_it_is_given_not_the_process_config() {
            use crate::tasks::b::reconcile_section::{ReconcileSection, CADENCE_KEY};
            let mut s = crate::settings::fixture();
            s.task_config.insert(CADENCE_KEY.into(), "4242".into());
            let t = built::<ReconcileSection>(&s);
            assert_eq!(
                t.cfg()[CADENCE_KEY],
                "4242",
                "the row pins what the settings hold"
            );
            assert_eq!(cadence_ms::<ReconcileSection>(&s), 4_242_000);
            for row in crate::tasks::b::TASKS.iter().chain(crate::tasks::c::TASKS) {
                let _ = (row.build)(&s);
                let _ = (row.cadence_ms)(&s);
            }
            s.task_config.remove(CADENCE_KEY);
            assert!(
                std::panic::catch_unwind(|| built::<ReconcileSection>(&s)).is_err(),
                "a key the settings lack refuses"
            );
        }
    }
}
