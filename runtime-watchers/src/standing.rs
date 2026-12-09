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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::*;
    use reconciler::{HoldsReport, Reminder, ReminderPlan};

    fn values() -> BTreeMap<String, String> {
        [("k".to_string(), "v".to_string())].into()
    }

    fn mail(tag: &str) -> Mail {
        Mail {
            mailbox: "concierge".into(),
            subject: format!("s {tag}"),
            kind: "info".into(),
            default: None,
            class: None,
            bead: None,
            body: "b".into(),
        }
    }

    fn reminder(marker: &str) -> Reminder {
        Reminder {
            marker: marker.into(),
            subject: format!("subj-{marker}"),
            why: "date has come".into(),
            mail: mail(marker),
        }
    }

    fn body(o: &Observation) -> String {
        serde_json::to_string(o).unwrap()
    }

    mod holds {
        use super::*;
        use crate::standing::hold_sweep::*;

        fn row() -> HoldSweep {
            HoldSweep { values: values() }
        }

        fn ran_with_log() -> HoldsReport {
            HoldsReport {
                ran: true,
                cannot_tell: Some("store down".into()),
                ..HoldsReport::default()
            }
        }

        fn look() -> EffectSpec {
            EffectSpec::probe(OBSERVE, "", 1)
        }

        #[test_id(tzeufrj)]
        #[test]
        fn a_tick_looks_at_the_instant_with_the_registered_values() {
            let mut s = Scene::on(STREAM);
            let tick = s.hear(TICK, "", 12_000);
            let cmds = s.handle(&row(), &tick);
            let input: LookIn = serde_json::from_str(&probes(&cmds)[0].input).unwrap();
            assert_eq!((input.at, input.values), (12_000, values()));
            assert_eq!(probes(&cmds)[0].name, OBSERVE);
        }

        #[test_id(tufg2ue)]
        #[test]
        fn a_sweep_that_acted_is_recorded_once_under_a_key_of_its_instant() {
            let mut s = Scene::on(STREAM);
            let obs = Observation {
                now_secs: 5,
                holds: ran_with_log(),
                ..Observation::default()
            };
            let done = s.outcome(&look(), EFFECT_SUCCEEDED, &body(&obs), 5_000);
            let cmds = s.handle(&row(), &done);
            let rec = &effects(&cmds)[0];
            assert_eq!(
                (rec.name.as_str(), rec.key.as_str()),
                (RECORD, "hold-sweep:record:5000")
            );
            let record: Record = serde_json::from_str(&rec.input).unwrap();
            assert_eq!(record.at, 5_000);
            assert!(record.log[0].contains("cannot tell"), "{:?}", record.log);
        }

        #[test_id(tyb09yy)]
        #[test]
        fn a_sweep_that_did_not_run_records_nothing() {
            let mut s = Scene::on(STREAM);
            let obs = Observation {
                now_secs: 5,
                ..Observation::default()
            };
            let done = s.outcome(&look(), EFFECT_SUCCEEDED, &body(&obs), 5_000);
            assert!(s.handle(&row(), &done).is_empty());
        }

        #[test_id(tptcz4o)]
        #[test]
        fn a_halted_world_is_neither_recorded_nor_waited_on() {
            let mut s = Scene::on(STREAM);
            let obs = Observation {
                now_secs: 5,
                halted: true,
                due_secs: Some(50),
                holds: ran_with_log(),
                ..Observation::default()
            };
            let done = s.outcome(&look(), EFFECT_SUCCEEDED, &body(&obs), 5_000);
            assert!(s.handle(&row(), &done).is_empty());
        }

        #[test_id(tesn626)]
        #[test]
        fn the_next_time_driven_change_is_a_wake_that_many_seconds_ahead() {
            let mut s = Scene::on(STREAM);
            let obs = Observation {
                now_secs: 100,
                due_secs: Some(160),
                ..Observation::default()
            };
            let done = s.outcome(&look(), EFFECT_SUCCEEDED, &body(&obs), 100_000);
            assert_eq!(dues(&s.handle(&row(), &done)), vec![160_000]);
        }

        #[test_id(t5qtxrj)]
        #[test]
        fn a_deadline_not_ahead_of_now_is_no_wake() {
            let mut s = Scene::on(STREAM);
            let obs = Observation {
                now_secs: 100,
                due_secs: Some(100),
                ..Observation::default()
            };
            let done = s.outcome(&look(), EFFECT_SUCCEEDED, &body(&obs), 100_000);
            assert!(s.handle(&row(), &done).is_empty());
        }

        #[test_id(tkku3kq)]
        #[test]
        fn a_failed_or_junk_look_and_another_streams_events_are_ignored() {
            let mut s = Scene::on(STREAM);
            let done = s.outcome(&look(), EFFECT_FAILED, "boom", 1);
            assert!(s.handle(&row(), &done).is_empty());
            let done = s.outcome(&look(), EFFECT_SUCCEEDED, "junk", 1);
            assert!(s.handle(&row(), &done).is_empty());
            let mut other = Scene::on("watch.other");
            let tick = other.hear(TICK, "", 1);
            assert!(other.handle(&row(), &tick).is_empty());
        }
    }

    mod reminders {
        use super::*;
        use crate::standing::suspension_reminders::*;

        fn row() -> SuspensionReminders {
            SuspensionReminders { values: values() }
        }

        fn look() -> EffectSpec {
            EffectSpec::probe(OBSERVE, "", 1)
        }

        fn book(markers: &[&str]) -> String {
            serde_json::to_string(&Book {
                reminded: markers.iter().map(|m| m.to_string()).collect(),
            })
            .unwrap()
        }

        fn plan(live: &[&str], due: &[&str]) -> Observation {
            Observation {
                now_secs: 100,
                reminders: ReminderPlan {
                    live: live.iter().map(|m| m.to_string()).collect(),
                    due: due.iter().map(|m| reminder(m)).collect(),
                },
                ..Observation::default()
            }
        }

        #[test_id(t5fh8a2)]
        #[test]
        fn a_tick_looks_with_the_reminders_already_sent() {
            let mut s = Scene::on(STREAM).carrying(STATE, &book(&["m1"]));
            let tick = s.hear(TICK, "", 3_000);
            let input: LookIn =
                serde_json::from_str(&probes(&s.handle(&row(), &tick))[0].input).unwrap();
            assert_eq!(input.reminded, ["m1".to_string()].into());
            assert_eq!((input.at, input.values), (3_000, values()));
        }

        #[test_id(teip993)]
        #[test]
        fn a_due_suspension_is_marked_reminded_and_mailed() {
            let mut s = Scene::on(STREAM);
            let done = s.outcome(
                &look(),
                EFFECT_SUCCEEDED,
                &body(&plan(&["m1"], &["m1"])),
                100_000,
            );
            let cmds = s.handle(&row(), &done);
            assert_eq!(emits(&cmds)[0].body, book(&["m1"]));
            let sent = &effects(&cmds)[0];
            assert_eq!(sent.name, MAIL);
            let job: MailJob = serde_json::from_str(&sent.input).unwrap();
            assert_eq!(job.remind, "m1");
            assert_eq!(job.what, "reminded — subj-m1: date has come");
        }

        #[test_id(tpfakcr)]
        #[test]
        fn two_due_reminders_are_two_mails_with_distinct_keys() {
            let mut s = Scene::on(STREAM);
            let done = s.outcome(
                &look(),
                EFFECT_SUCCEEDED,
                &body(&plan(&["a", "b"], &["a", "b"])),
                100_000,
            );
            let sent = effects(&s.handle(&row(), &done));
            assert_eq!(sent.len(), 2);
            assert_ne!(sent[0].key, sent[1].key);
        }

        #[test_id(t0uvmt0)]
        #[test]
        fn a_marker_no_longer_declared_is_forgotten_so_a_renewed_suspension_reminds_again() {
            let mut s = Scene::on(STREAM).carrying(STATE, &book(&["gone", "kept"]));
            let done = s.outcome(
                &look(),
                EFFECT_SUCCEEDED,
                &body(&plan(&["kept"], &[])),
                100_000,
            );
            let cmds = s.handle(&row(), &done);
            assert_eq!(emits(&cmds)[0].body, book(&["kept"]));
            assert!(effects(&cmds).is_empty());
        }

        #[test_id(ttyodnr)]
        #[test]
        fn a_look_that_changes_nothing_writes_nothing() {
            let mut s = Scene::on(STREAM).carrying(STATE, &book(&["kept"]));
            let done = s.outcome(
                &look(),
                EFFECT_SUCCEEDED,
                &body(&plan(&["kept"], &[])),
                100_000,
            );
            assert!(s.handle(&row(), &done).is_empty());
        }

        #[test_id(tbzgczy)]
        #[test]
        fn a_halted_look_reminds_nobody() {
            let mut s = Scene::on(STREAM);
            let mut obs = plan(&["m1"], &["m1"]);
            obs.halted = true;
            let done = s.outcome(&look(), EFFECT_SUCCEEDED, &body(&obs), 100_000);
            assert!(s.handle(&row(), &done).is_empty());
        }

        #[test_id(txtb8iu)]
        #[test]
        fn the_next_suspension_date_is_a_wake() {
            let mut s = Scene::on(STREAM);
            let mut obs = plan(&[], &[]);
            obs.due_secs = Some(130);
            let done = s.outcome(&look(), EFFECT_SUCCEEDED, &body(&obs), 100_000);
            assert_eq!(dues(&s.handle(&row(), &done)), vec![130_000]);
        }

        fn mail_job(marker: &str) -> EffectSpec {
            let job = MailJob {
                mail: mail(marker),
                remind: marker.into(),
                what: "w".into(),
            };
            EffectSpec::keyed(MAIL, "k", serde_json::to_string(&job).unwrap(), 1)
        }

        #[test_id(ti6z3on)]
        #[test]
        fn a_mail_that_failed_or_timed_out_is_unmarked_and_retried_a_minute_later() {
            for tag in [EFFECT_FAILED, EFFECT_TIMED_OUT] {
                let mut s = Scene::on(STREAM).carrying(STATE, &book(&["m1", "m2"]));
                let done = s.outcome(&mail_job("m1"), tag, "smtp down", 8_000);
                let cmds = s.handle(&row(), &done);
                assert_eq!(emits(&cmds)[0].body, book(&["m2"]), "{tag}");
                assert_eq!(dues(&cmds), vec![8_000 + RESEND_MS], "{tag}");
            }
        }

        #[test_id(t4lmfna)]
        #[test]
        fn a_mail_lost_at_a_restart_is_unmarked_so_it_is_sent_at_least_once() {
            let mut s = Scene::on(STREAM).carrying(STATE, &book(&["m1"]));
            let done = s.outcome(
                &mail_job("m1"),
                EFFECT_TIMED_OUT,
                runtime::engine::LOST_AT_RESTART,
                8_000,
            );
            assert_eq!(emits(&s.handle(&row(), &done))[0].body, book(&[]));
        }

        #[test_id(t5c68zt)]
        #[test]
        fn a_mail_that_went_changes_nothing() {
            let mut s = Scene::on(STREAM).carrying(STATE, &book(&["m1"]));
            let done = s.outcome(&mail_job("m1"), EFFECT_SUCCEEDED, "", 8_000);
            assert!(s.handle(&row(), &done).is_empty());
        }

        #[test_id(ty2ei0m)]
        #[test]
        fn a_failed_mail_whose_marker_was_already_forgotten_is_not_retried() {
            let mut s = Scene::on(STREAM).carrying(STATE, &book(&[]));
            let done = s.outcome(&mail_job("m1"), EFFECT_FAILED, "x", 8_000);
            assert!(s.handle(&row(), &done).is_empty());
        }
    }
}
