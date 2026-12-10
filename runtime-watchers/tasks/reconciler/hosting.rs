//! The row engine the `reconciler` task hosts: each tick asks one `reconciler.pass` probe naming
//! what woke it, a unit a row reads included. The backstop is the task's own period. A task with
//! no row registered, or in `Observe` mode, asks nothing: a pass steps rows, and a step is a write.

use std::collections::BTreeSet;

use reconciler_engine::table::Reads;
use runtime::engine::{FORGE_KIND_PREFIX, STORE_KEYS_OVERFLOW, STORE_KEY_PREFIX};
use runtime::event::*;

use super::{STREAM, TICK};
use crate::row_host::{PassIn, PassOut, Woken};

pub const PASS: &str = "reconciler.pass";

/// A pass runs the main-health fences, two of which and a worktree add must fit.
const PASS_DEADLINE_MS: u64 = 280_000;

/// The `reconciler` registration with `reads` hosted; `act` is whether the task runs in `Act` mode.
pub fn hosting(act: bool, reads: &[Reads]) -> Registration {
    Registration::new(super::NAME, Rows::of(act, reads))
}

/// What the handler needs of the registered rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rows {
    pub act: bool,
    pub prefixes: BTreeSet<String>,
    pub units: BTreeSet<String>,
}

impl Rows {
    pub fn of(act: bool, reads: &[Reads]) -> Rows {
        Rows {
            act: act && !reads.is_empty(),
            prefixes: reads
                .iter()
                .flat_map(|r| r.prefixes.iter().cloned())
                .collect(),
            units: reads.iter().flat_map(|r| r.units.iter().cloned()).collect(),
        }
    }

    fn woken(&self, delivered: &[String]) -> Vec<Woken> {
        let mut out = vec![];
        for entry in delivered {
            if entry == STORE_KEYS_OVERFLOW {
                out.extend(self.prefixes.iter().cloned().map(Woken::Store));
            } else if let Some(key) = entry.strip_prefix(STORE_KEY_PREFIX) {
                out.push(Woken::Store(key.to_string()));
            } else if let Some(kind) = entry.strip_prefix(FORGE_KIND_PREFIX) {
                out.push(Woken::Forge(kind.to_string()));
            } else if let Some(unit) = TopicChanged::from_delivery(entry)
                .as_ref()
                .and_then(|c| spira_pub::units::unit_of(&c.topic))
            {
                if self.units.contains(unit) {
                    out.push(Woken::Unit(unit.to_string()));
                }
            } else {
                out.push(Woken::File(entry.clone()));
            }
        }
        out
    }

    fn pass(&self, at: u64, tick: bool, woken: Vec<Woken>) -> Vec<Command> {
        if !self.act {
            return vec![];
        }
        let input = serde_json::to_string(&PassIn { at, tick, woken }).unwrap_or_default();
        vec![Command::Probe(EffectSpec::probe(
            PASS,
            input,
            PASS_DEADLINE_MS,
        ))]
    }

}

impl Handler for Rows {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        match ev.kind.tag.as_str() {
            TICK if ev.stream.0 == STREAM => self.pass(ev.at, true, self.woken(ctx.delivered())),
            EFFECT_SUCCEEDED if ev.stream.0 == STREAM && crate::answers_observe(view, ev, PASS) => {
                let Ok(out) = serde_json::from_str::<PassOut>(&ev.kind.body) else {
                    return vec![];
                };
                ctx.event().set("reconciler_rows.ran", out.ran.len() as u64);
                ctx.event()
                    .set("reconciler_rows.stepped", out.stepped.len() as u64);
                ctx.event()
                    .set("reconciler_rows.errors", out.errors.len() as u64);
                let call = (out.calls > 0).then(|| Command::EmitTo {
                    stream: StreamKey(task_kernel::shape::SENTINEL_CALL_STREAM.into()),
                    kind: EventKind::new(
                        task_kernel::shape::CALL_WANTED,
                        r#"{"rune":"reconciler"}"#,
                    ),
                });
                call.into_iter()
                    .chain(out.due.map(|at| Command::Due { at }))
                    .collect()
            }
            _ => vec![],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::*;

    fn reads() -> Vec<Reads> {
        vec![Reads {
            prefixes: vec!["lifecycle/".into()],
            units: vec!["landing".into()],
            ..Reads::default()
        }]
    }

    fn rows(act: bool) -> Rows {
        Rows::of(act, &reads())
    }

    fn run(h: &impl Handler, s: &Scene, ev: &Event, delivered: &[&str]) -> Vec<Command> {
        let ctx =
            Ctx::new(ev.at, 1).with_delivered(delivered.iter().map(|d| d.to_string()).collect());
        h.handle(&ctx, &s.view, ev)
    }

    fn pass_in(cmds: &[Command]) -> PassIn {
        serde_json::from_str(&probes(cmds)[0].input).unwrap()
    }

    fn hosted(act: bool) -> impl Handler {
        rows(act)
    }

    fn unit_ran(unit: &str) -> String {
        format!(
            "topic:{}",
            serde_json::to_string(&TopicChanged {
                topic: format!("unit/{unit}/ran"),
                payload: String::new(),
            })
            .unwrap()
        )
    }

    #[test_id(t8q5onc)]
    #[test]
    fn a_task_with_no_rows_or_in_observe_mode_asks_nothing_on_a_tick() {
        for h in [rows(false), Rows::of(true, &[])] {
            let mut s = Scene::on(STREAM);
            let tick = s.hear(TICK, "", 1_000);
            assert!(probes(&run(&h, &s, &tick, &["a.rs"])).is_empty());
        }
    }

    #[test_id(tqc5mxu)]
    #[test]
    fn a_tick_asks_one_pass_naming_what_woke_it() {
        let mut s = Scene::on(STREAM);
        let tick = s.hear(TICK, "", 1_000);
        let delivered = [
            "store:lifecycle/x",
            "forge:push",
            "src/a.rs",
            &unit_ran("landing"),
            &unit_ran("other"),
        ];
        let cmds = run(&hosted(true), &s, &tick, &delivered);
        let asked = pass_in(&cmds);
        assert_eq!(probes(&cmds)[0].name, PASS);
        assert_eq!((asked.at, asked.tick), (1_000, true));
        assert_eq!(
            asked.woken,
            vec![
                Woken::Store("lifecycle/x".into()),
                Woken::Forge("push".into()),
                Woken::File("src/a.rs".into()),
                Woken::Unit("landing".into()),
            ]
        );
    }

    #[test_id(titq13c)]
    #[test]
    fn an_overflowed_store_delivery_wakes_every_prefix_a_row_reads() {
        let mut s = Scene::on(STREAM);
        let tick = s.hear(TICK, "", 1_000);
        let asked = pass_in(&run(&hosted(true), &s, &tick, &[STORE_KEYS_OVERFLOW]));
        assert_eq!(asked.woken, vec![Woken::Store("lifecycle/".into())]);
    }

    #[test_id(tqwufqq)]
    #[test]
    fn a_tick_with_nothing_delivered_is_a_pass_that_only_time_caused() {
        let mut s = Scene::on(STREAM);
        let tick = s.hear(TICK, "", 1_000);
        assert!(pass_in(&run(&hosted(true), &s, &tick, &[]))
            .woken
            .is_empty());
    }

    #[test_id(t5ord27)]
    #[test]
    fn a_pass_answer_arms_the_row_deadline_it_reports() {
        let mut s = Scene::on(STREAM);
        let spec = EffectSpec::probe(PASS, "{}", 1);
        let out = serde_json::to_string(&PassOut {
            due: Some(77_000),
            ..PassOut::default()
        })
        .unwrap();
        let done = s.outcome(&spec, EFFECT_SUCCEEDED, &out, 1_000);
        assert_eq!(dues(&run(&hosted(true), &s, &done, &[])), vec![77_000]);
    }

    #[test_id(tfiem7g)]
    #[test]
    fn a_pass_that_asked_for_builder_calls_wakes_the_reconciler_call() {
        let mut s = Scene::on(STREAM);
        let spec = EffectSpec::probe(PASS, "{}", 1);
        let out = serde_json::to_string(&PassOut {
            calls: 2,
            ..PassOut::default()
        })
        .unwrap();
        let done = s.outcome(&spec, EFFECT_SUCCEEDED, &out, 1_000);
        let sent = emits_to(&run(&hosted(true), &s, &done, &[]));
        assert_eq!(sent[0].0, task_kernel::shape::SENTINEL_CALL_STREAM);
        assert_eq!(sent[0].1.tag, task_kernel::shape::CALL_WANTED);
        assert!(sent[0].1.body.contains("reconciler"));
    }

    #[test_id(t763441)]
    #[test]
    fn a_pass_with_no_calls_and_no_due_asks_for_nothing_further() {
        let mut s = Scene::on(STREAM);
        let spec = EffectSpec::probe(PASS, "{}", 1);
        let done = s.outcome(
            &spec,
            EFFECT_SUCCEEDED,
            &serde_json::to_string(&PassOut::default()).unwrap(),
            1_000,
        );
        assert!(run(&hosted(true), &s, &done, &[]).is_empty());
    }

    #[test_id(t7hxv72)]
    #[test]
    fn a_failed_or_unreadable_pass_answer_does_nothing() {
        let mut s = Scene::on(STREAM);
        let spec = EffectSpec::probe(PASS, "{}", 1);
        let done = s.outcome(&spec, EFFECT_FAILED, "boom", 1_000);
        assert!(run(&hosted(true), &s, &done, &[]).is_empty());
        let done = s.outcome(&spec, EFFECT_SUCCEEDED, "junk", 1_000);
        assert!(run(&hosted(true), &s, &done, &[]).is_empty());
    }

    #[test_id(t5uqg7y)]
    #[test]
    fn rows_act_only_when_the_task_acts_and_some_row_reads() {
        assert!(rows(true).act);
        assert!(!rows(false).act);
        assert!(!Rows::of(true, &[]).act);
    }
}
