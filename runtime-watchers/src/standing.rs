//! Two standing duties the engine's rows do not carry: the sweep of held beads and the reminder
//! for a suspension whose date has come. Each runs on what it reads and on the deadline its
//! last look armed, and journals what it remembers only when it changes.

use std::collections::{BTreeMap, BTreeSet};

use reconciler::{hold_record, EventRow, Mail, Observation};
use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

const OBSERVE_DEADLINE_MS: u64 = 280_000;
const EFFECT_DEADLINE_MS: u64 = 30_000;

/// What each look is asked: the instant, the keys the observers read, and what was already sent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookIn {
    pub at: u64,
    #[serde(default)]
    pub reminded: BTreeSet<String>,
    #[serde(default)]
    pub values: BTreeMap<String, String>,
}

fn spec<T: Serialize>(name: &str, key: String, input: &T, deadline_ms: u64) -> EffectSpec {
    EffectSpec::keyed(
        name,
        key,
        serde_json::to_string(input).unwrap_or_default(),
        deadline_ms,
    )
}

fn due_in(ev: &Event, obs: &Observation) -> Option<Command> {
    obs.due_secs
        .filter(|due| *due > obs.now_secs)
        .map(|due| Command::Due {
            at: ev.at + (due - obs.now_secs) * 1000,
        })
}

pub mod hold_sweep {
    use super::*;

    pub const NAME: &str = "hold-sweep";
    pub const STREAM: &str = "watch.hold_sweep";
    pub const TICK: EventKindTag = "hold-sweep.tick";
    pub const OBSERVE: &str = "hold-sweep.observe";
    pub const RECORD: &str = "hold-sweep.record";

    /// The hold sweep's remedy events and log lines.
    #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
    pub struct Record {
        pub at: u64,
        pub events: Vec<EventRow>,
        pub log: Vec<String>,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct HoldSweep {
        pub values: BTreeMap<String, String>,
    }

    impl HoldSweep {
        pub fn registration(self) -> Registration {
            Registration::new(NAME, self)
        }

        pub fn boot() -> (&'static str, &'static str, EventKind) {
            ("hold-sweep/boot", STREAM, EventKind::new(TICK, ""))
        }
    }

    impl Handler for HoldSweep {
        fn interests(&self) -> &[EventKindTag] {
            &[TICK, EFFECT_SUCCEEDED]
        }

        fn handle(&self, _: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
            if ev.stream.0 != STREAM {
                return vec![];
            }
            if ev.kind.tag == TICK {
                let input = LookIn {
                    at: ev.at,
                    values: self.values.clone(),
                    ..LookIn::default()
                };
                return vec![Command::Probe(spec(
                    OBSERVE,
                    OBSERVE.into(),
                    &input,
                    OBSERVE_DEADLINE_MS,
                ))];
            }
            if !(ev.kind.tag == EFFECT_SUCCEEDED
                && super::super::answers_observe(view, ev, OBSERVE))
            {
                return vec![];
            }
            let Ok(obs) = serde_json::from_str::<Observation>(&ev.kind.body) else {
                return vec![];
            };
            if obs.halted {
                return vec![];
            }
            let (log, events) = hold_record(&obs.holds);
            let mut cmds: Vec<Command> = due_in(ev, &obs).into_iter().collect();
            if !log.is_empty() || !events.is_empty() {
                let record = Record {
                    at: ev.at,
                    events,
                    log,
                };
                cmds.push(Command::Effect(spec(
                    RECORD,
                    format!("{NAME}:record:{}", ev.at),
                    &record,
                    EFFECT_DEADLINE_MS,
                )));
            }
            cmds
        }
    }
}

pub mod suspension_reminders {
    use super::*;

    pub const NAME: &str = "suspension-reminders";
    pub const STREAM: &str = "watch.suspension_reminders";
    pub const TICK: EventKindTag = "suspension-reminders.tick";
    pub const STATE: EventKindTag = "suspension-reminders.state";
    pub const OBSERVE: &str = "suspension-reminders.observe";
    pub const MAIL: &str = "suspension-reminders.mail";

    const ROW_PARTS: &[Part] = &[Part::Field("reminded")];
    pub const RESEND_MS: u64 = 60_000;

    /// What the task remembers between looks: the reminders already sent.
    #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Book {
        pub reminded: BTreeSet<String>,
    }

    /// One reminder mail, and the marker to forget if it does not go.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct MailJob {
        pub mail: Mail,
        pub remind: String,
        pub what: String,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct SuspensionReminders {
        pub values: BTreeMap<String, String>,
    }

    impl SuspensionReminders {
        pub fn registration(self) -> Registration {
            Registration::new(NAME, self).with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
        }

        pub fn boot() -> (&'static str, &'static str, EventKind) {
            (
                "suspension-reminders/boot",
                STREAM,
                EventKind::new(TICK, ""),
            )
        }

        fn book(view: &Projection, stream: &StreamKey) -> Book {
            super::super::carried(view, stream, STATE)
        }

        fn state(book: &Book) -> Command {
            Command::Emit(EventKind::new(
                STATE,
                &serde_json::to_string(book).unwrap_or_default(),
            ))
        }

        fn unsent(&self, view: &Projection, ev: &Event) -> Vec<Command> {
            let Some(job) = super::super::answered_spec(view, ev)
                .and_then(|s| serde_json::from_str::<MailJob>(&s.input).ok())
            else {
                return vec![];
            };
            let mut book = Self::book(view, &ev.stream);
            if !book.reminded.remove(&job.remind) {
                return vec![];
            }
            vec![
                Self::state(&book),
                Command::Due {
                    at: ev.at + RESEND_MS,
                },
            ]
        }
    }

    impl Handler for SuspensionReminders {
        fn interests(&self) -> &[EventKindTag] {
            &[TICK, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
        }

        fn handle(&self, _: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
            if ev.stream.0 != STREAM {
                return vec![];
            }
            if ev.kind.tag == TICK {
                let input = LookIn {
                    at: ev.at,
                    reminded: Self::book(view, &ev.stream).reminded,
                    values: self.values.clone(),
                };
                return vec![Command::Probe(spec(
                    OBSERVE,
                    OBSERVE.into(),
                    &input,
                    OBSERVE_DEADLINE_MS,
                ))];
            }
            match (
                super::super::answered_effect(view, ev).as_deref(),
                ev.kind.tag.as_str(),
            ) {
                (Some(OBSERVE), EFFECT_SUCCEEDED) => {
                    let Ok(obs) = serde_json::from_str::<Observation>(&ev.kind.body) else {
                        return vec![];
                    };
                    if obs.halted {
                        return vec![];
                    }
                    let carried = Self::book(view, &ev.stream);
                    let mut book = carried.clone();
                    book.reminded.retain(|m| obs.reminders.live.contains(m));
                    let mut mails = vec![];
                    for r in &obs.reminders.due {
                        book.reminded.insert(r.marker.clone());
                        mails.push(MailJob {
                            mail: r.mail.clone(),
                            remind: r.marker.clone(),
                            what: format!("reminded — {}: {}", r.subject, r.why),
                        });
                    }
                    let mut cmds = vec![];
                    if book != carried {
                        cmds.push(Self::state(&book));
                    }
                    cmds.extend(due_in(ev, &obs));
                    cmds.extend(mails.iter().map(|m| {
                        Command::Effect(spec(
                            MAIL,
                            format!(
                                "{NAME}:mail:{}:{:016x}",
                                ev.at,
                                runtime::event::fnv1a(&m.what)
                            ),
                            m,
                            EFFECT_DEADLINE_MS,
                        ))
                    }));
                    cmds
                }
                // At least once: a second reminder is cheaper than one that never goes.
                (Some(MAIL), _) if super::super::lost_at_restart(ev) => self.unsent(view, ev),
                (Some(MAIL), EFFECT_FAILED | EFFECT_TIMED_OUT) => self.unsent(view, ev),
                _ => vec![],
            }
        }
    }
}
