mod effects;
mod row;
pub use row::{TaskRow, CLASSES};
use std::collections::{BTreeMap, BTreeSet};

use crate::standing::*;
use reconciler::{Mail, Observation};
use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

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
        crate::carried(view, stream, STATE)
    }

    fn state(book: &Book) -> Command {
        Command::Emit(EventKind::new(
            STATE,
            &serde_json::to_string(book).unwrap_or_default(),
        ))
    }

    fn unsent(&self, view: &Projection, ev: &Event) -> Vec<Command> {
        let Some(job) = crate::answered_spec(view, ev)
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
            crate::answered_effect(view, ev).as_deref(),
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
            (Some(MAIL), _) if crate::lost_at_restart(ev) => self.unsent(view, ev),
            (Some(MAIL), EFFECT_FAILED | EFFECT_TIMED_OUT) => self.unsent(view, ev),
            _ => vec![],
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

    mod reminders {
        use super::*;
        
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

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn suspension_reminders_observe(&self, input: &str) -> Result<String, String>;
    fn suspension_reminder_mail(&self, key: &str, input: &str) -> Result<String, String>;
}
