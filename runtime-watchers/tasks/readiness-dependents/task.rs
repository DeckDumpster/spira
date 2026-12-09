//! Readiness of the records that wait on, or sit under, a record that changed. Each tick asks the
//! store which records had an event since the carried revision, and has their dependents judged
//! again; the revision moves only once that has been done, so a failed pass is asked for again.
//! The first cursor, the baseline, is journaled once, and after that only a pass that judged
//! records journals it; a look that names none moves it in memory, so a restart reads once more
//! from the last journaled revision.

pub mod config;
mod reads;
mod row;
pub use row::{TaskRow, CLASSES};

use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

use super::{answered_effect, answers_observe, carried};
use task_kernel::shape::EVENT_SEQ_SPAN;

pub const STREAM: &str = "watch.readiness-dependents";
pub const TICK: EventKindTag = "readiness-dependents.tick";
pub const STATE: EventKindTag = "readiness-dependents.state";
pub const LOOK: &str = "readiness-dependents.look";
pub const RUN: &str = "readiness-dependents.run";
pub const NAME: &str = "readiness-dependents";

const ROW_PARTS: &[Part] = &[Part::Field("through")];

const DEADLINE_MS: u64 = 120_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadinessDependents {
    pub interval_ms: u64,
}

/// The store revision the dependents are judged through; `None` before the first pass, which
/// takes the head as its baseline rather than judging every record the store holds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    pub through: Option<u64>,
}

/// What the effect is asked, and what it answers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pass {
    pub through: Option<u64>,
    #[serde(default)]
    pub changed: u64,
    #[serde(default)]
    pub keys: Vec<String>,
}

impl ReadinessDependents {
    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        (
            "readiness-dependents/boot",
            STREAM,
            EventKind::new(TICK, ""),
        )
    }
}

/// The carry after a pass answered `body`; a body that is not a pass leaves it as it was.
pub fn decide(carry: &Carry, body: &str) -> Carry {
    match serde_json::from_str::<Pass>(body) {
        Ok(Pass {
            through: Some(t), ..
        }) if Some(t) >= carry.through => Carry { through: Some(t) },
        _ => carry.clone(),
    }
}

impl ReadinessDependents {
    /// A failed pass is asked for again after the interval; the row's only wake is a change.
    fn retry(&self, ev: &Event) -> Command {
        Command::Due {
            at: ev.at + self.interval_ms,
        }
    }

    /// A pass that advanced a whole slice may still be behind the head, and a quiet store sends
    /// no change to wake the row.
    fn catch_up(&self, from: &Carry, to: &Carry, ev: &Event) -> Option<Command> {
        let full = from.through.map(|t| t.saturating_add(EVENT_SEQ_SPAN));
        (full.is_some() && to.through == full).then(|| Command::Due {
            at: ev.at + self.interval_ms,
        })
    }
}

impl Handler for ReadinessDependents {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        let carry = carried::<Carry>(view, &ev.stream, STATE);
        if ev.kind.tag == TICK {
            let input = serde_json::to_string(&Pass {
                through: carry.through,
                ..Pass::default()
            })
            .unwrap_or_default();
            return vec![
                Command::Probe(EffectSpec::probe(LOOK, input, DEADLINE_MS)),
                Command::Timer {
                    at: ev.at + self.interval_ms,
                    kind: EventKind::new(TICK, ""),
                },
            ];
        }
        if answers_observe(view, ev, LOOK) {
            if ev.kind.tag != EFFECT_SUCCEEDED {
                return vec![self.retry(ev)];
            }
            let Ok(seen) = serde_json::from_str::<Pass>(&ev.kind.body) else {
                return vec![];
            };
            if !seen.keys.is_empty() {
                let through = seen.through.map_or(String::new(), |t| t.to_string());
                let input = serde_json::to_string(&seen).unwrap_or_default();
                return vec![Command::Effect(EffectSpec::keyed(
                    RUN,
                    format!("{NAME}:run:{through}"),
                    input,
                    DEADLINE_MS,
                ))];
            }
            let next = decide(&carry, &ev.kind.body);
            if next == carry {
                return vec![];
            }
            let state = EventKind::new(STATE, &serde_json::to_string(&next).unwrap_or_default());
            // The baseline is journaled so a restart judges what changed since. Any later write here
            // would move the head the next look reads, and so never stop.
            let kept = if carry.through.is_none() {
                Command::Emit(state)
            } else {
                Command::Note(state)
            };
            return std::iter::once(kept)
                .chain(self.catch_up(&carry, &next, ev))
                .collect();
        }
        if answered_effect(view, ev).as_deref() != Some(RUN) {
            return vec![];
        }
        ctx.event().set(
            "readiness-dependents.failed",
            u64::from(ev.kind.tag != EFFECT_SUCCEEDED),
        );
        if ev.kind.tag != EFFECT_SUCCEEDED {
            return vec![self.retry(ev)];
        }
        let next = decide(&carry, &ev.kind.body);
        ctx.event().set(
            "readiness-dependents.changed",
            serde_json::from_str::<Pass>(&ev.kind.body).map_or(0, |p| p.changed),
        );
        if next == carry {
            return vec![];
        }
        let kept = Command::Emit(EventKind::new(
            STATE,
            &serde_json::to_string(&next).unwrap_or_default(),
        ));
        std::iter::once(kept)
            .chain(self.catch_up(&carry, &next, ev))
            .collect()
    }
}

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn readiness_look(&self, input: &str) -> Result<String, String>;
    fn readiness_dependents(&self, input: &str) -> Result<String, String>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::*;

    const GAP: u64 = 45_000;

    fn row() -> ReadinessDependents {
        ReadinessDependents { interval_ms: GAP }
    }

    fn pass(through: Option<u64>, keys: &[&str]) -> String {
        serde_json::to_string(&Pass {
            through,
            changed: keys.len() as u64,
            keys: keys.iter().map(|k| k.to_string()).collect(),
        })
        .unwrap()
    }

    fn look_spec(through: Option<u64>) -> EffectSpec {
        EffectSpec::probe(
            LOOK,
            serde_json::to_string(&Pass {
                through,
                ..Pass::default()
            })
            .unwrap(),
            DEADLINE_MS,
        )
    }

    #[test_id(t8zxrtp)]
    #[test]
    fn a_tick_looks_from_the_carried_revision_and_rearms_itself_an_interval_later() {
        let mut s = Scene::on(STREAM).carrying(STATE, r#"{"through":70}"#);
        let tick = s.hear(TICK, "", 1_000);
        let cmds = s.handle(&row(), &tick);
        let looks = probes(&cmds);
        assert_eq!(looks[0].name, LOOK);
        assert_eq!(looks[0].input, look_spec(Some(70)).input);
        assert_eq!(timers(&cmds), vec![(1_000 + GAP, TICK.to_string())]);
    }

    #[test_id(t319rvy)]
    #[test]
    fn a_look_that_names_records_has_them_judged_under_a_key_of_its_revision() {
        let mut s = Scene::on(STREAM).carrying(STATE, r#"{"through":70}"#);
        let done = s.outcome(
            &look_spec(Some(70)),
            EFFECT_SUCCEEDED,
            &pass(Some(80), &["a", "b"]),
            5,
        );
        let cmds = s.handle(&row(), &done);
        let run = &effects(&cmds)[0];
        assert_eq!(
            (run.name.as_str(), run.key.as_str()),
            (RUN, "readiness-dependents:run:80")
        );
        assert_eq!(run.input, pass(Some(80), &["a", "b"]));
        assert!(emits(&cmds).is_empty() && notes(&cmds).is_empty());
    }

    #[test_id(t1lvs9y)]
    #[test]
    fn the_first_quiet_look_journals_the_baseline() {
        let mut s = Scene::on(STREAM);
        let done = s.outcome(&look_spec(None), EFFECT_SUCCEEDED, &pass(Some(500), &[]), 5);
        let cmds = s.handle(&row(), &done);
        assert_eq!(emits(&cmds)[0].body, r#"{"through":500}"#);
    }

    #[test_id(t2ixpew)]
    #[test]
    fn a_later_quiet_look_moves_the_revision_in_memory_only() {
        let mut s = Scene::on(STREAM).carrying(STATE, r#"{"through":70}"#);
        let done = s.outcome(
            &look_spec(Some(70)),
            EFFECT_SUCCEEDED,
            &pass(Some(90), &[]),
            5,
        );
        let cmds = s.handle(&row(), &done);
        assert!(emits(&cmds).is_empty());
        assert_eq!(notes(&cmds)[0].body, r#"{"through":90}"#);
    }

    #[test_id(t8rawq1)]
    #[test]
    fn a_look_behind_the_carried_revision_changes_nothing() {
        let mut s = Scene::on(STREAM).carrying(STATE, r#"{"through":70}"#);
        let done = s.outcome(
            &look_spec(Some(70)),
            EFFECT_SUCCEEDED,
            &pass(Some(60), &[]),
            5,
        );
        assert!(s.handle(&row(), &done).is_empty());
    }

    #[test_id(trza9zx)]
    #[test]
    fn a_quiet_look_that_advanced_a_whole_slice_asks_to_run_again() {
        let mut s = Scene::on(STREAM).carrying(STATE, r#"{"through":70}"#);
        let to = 70 + task_kernel::shape::EVENT_SEQ_SPAN;
        let done = s.outcome(
            &look_spec(Some(70)),
            EFFECT_SUCCEEDED,
            &pass(Some(to), &[]),
            1_000,
        );
        assert_eq!(dues(&s.handle(&row(), &done)), vec![1_000 + GAP]);
    }

    #[test_id(ta7oyo7)]
    #[test]
    fn a_look_that_failed_or_timed_out_is_asked_again_after_the_interval() {
        for tag in [EFFECT_FAILED, EFFECT_TIMED_OUT] {
            let mut s = Scene::on(STREAM);
            let done = s.outcome(&look_spec(None), tag, "boom", 2_000);
            assert_eq!(dues(&s.handle(&row(), &done)), vec![2_000 + GAP], "{tag}");
        }
    }

    #[test_id(taf5qtk)]
    #[test]
    fn a_look_answered_with_a_body_that_is_not_a_pass_is_ignored() {
        let mut s = Scene::on(STREAM);
        let done = s.outcome(&look_spec(None), EFFECT_SUCCEEDED, "not json", 5);
        assert!(s.handle(&row(), &done).is_empty());
    }

    #[test_id(tyni79r)]
    #[test]
    fn a_judged_pass_moves_the_revision_and_journals_it() {
        let mut s = Scene::on(STREAM).carrying(STATE, r#"{"through":70}"#);
        let spec = EffectSpec::keyed(RUN, "k", pass(Some(80), &["a"]), DEADLINE_MS);
        let done = s.outcome(&spec, EFFECT_SUCCEEDED, &pass(Some(80), &["a"]), 5);
        assert_eq!(emits(&s.handle(&row(), &done))[0].body, r#"{"through":80}"#);
    }

    #[test_id(ttpq5rt)]
    #[test]
    fn a_judged_pass_that_failed_or_timed_out_keeps_the_revision_and_is_retried() {
        for tag in [EFFECT_FAILED, EFFECT_TIMED_OUT] {
            let mut s = Scene::on(STREAM).carrying(STATE, r#"{"through":70}"#);
            let spec = EffectSpec::keyed(RUN, "k", pass(Some(80), &["a"]), DEADLINE_MS);
            let done = s.outcome(&spec, tag, "boom", 3_000);
            let cmds = s.handle(&row(), &done);
            assert!(emits(&cmds).is_empty(), "{tag}");
            assert_eq!(dues(&cmds), vec![3_000 + GAP], "{tag}");
        }
    }

    #[test_id(tczgvs9)]
    #[test]
    fn an_outcome_on_another_stream_or_of_another_effect_is_not_heard() {
        let mut other = Scene::on("watch.other");
        let done = other.outcome(&look_spec(None), EFFECT_SUCCEEDED, &pass(Some(1), &[]), 5);
        assert!(other.handle(&row(), &done).is_empty());
        let mut s = Scene::on(STREAM);
        let foreign = EffectSpec::keyed("something.else", "k", "", 1);
        let done = s.outcome(&foreign, EFFECT_SUCCEEDED, &pass(Some(1), &[]), 5);
        assert!(s.handle(&row(), &done).is_empty());
    }

    #[test_id(tph4zrh)]
    #[test]
    fn decide_never_moves_the_revision_back_or_on_a_body_that_is_no_pass() {
        let c = Carry { through: Some(9) };
        assert_eq!(decide(&c, &pass(Some(8), &[])), c);
        assert_eq!(decide(&c, "junk"), c);
        assert_eq!(decide(&c, &pass(None, &[])), c);
        assert_eq!(decide(&c, &pass(Some(9), &[])), c);
        assert_eq!(
            decide(&Carry::default(), &pass(Some(0), &[])).through,
            Some(0)
        );
    }
}
