//! The row engine the `reconciler` task hosts: each tick asks one `reconciler.pass` probe naming
//! what woke it, a unit a row reads included. The backstop is the task's own period. A task with
//! no row registered, or in `Observe` mode, asks nothing: a pass steps rows, and a step is a write.

use std::collections::BTreeSet;

use reconciler_engine::table::Reads;
use runtime::engine::{FORGE_KIND_PREFIX, STORE_KEYS_OVERFLOW, STORE_KEY_PREFIX};
use runtime::event::*;
use runtime::ForgeKind;
use serde::{Deserialize, Serialize};

use super::reconciler::{Reconciler, STREAM, TICK};

pub const PASS: &str = "reconciler.pass";

/// A pass runs the main-health fences, two of which and a worktree add must fit.
const PASS_DEADLINE_MS: u64 = 280_000;

/// What woke the engine, as the handler sends it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Woken {
    Store(String),
    File(String),
    Unit(String),
    Forge(String),
}

/// One pass asked for: when it was asked, and what woke it. No wake is a tick that only time caused.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PassIn {
    pub at: u64,
    /// Whether the task's own tick asked, which is what the backstop period is counted on.
    pub tick: bool,
    pub woken: Vec<Woken>,
    #[serde(default)]
    pub stranded: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PassOut {
    pub ran: Vec<String>,
    pub stepped: Vec<String>,
    pub errors: Vec<String>,
    /// When a row's own judgement or backoff falls due, which the handler arms a deadline for.
    pub due: Option<u64>,
    /// Builder calls the fleet row asked for; the handler asks the scheduler for them.
    #[serde(default)]
    pub calls: u64,
    /// The stranded-run row read what it was asked and found nothing left to do.
    #[serde(default)]
    pub stranded_settled: bool,
}

/// The `reconciler` registration with `reads` hosted; `act` is whether the task runs in `Act` mode.
pub fn hosting(inner: Reconciler, act: bool, reads: &[Reads]) -> Registration {
    let rows = Rows::of(act, reads);
    Registration::new(super::reconciler::NAME, Hosting { inner, rows })
        .with_rows(Reconciler::row_codec())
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

    fn pass(
        &self,
        view: &Projection,
        stream: &StreamKey,
        at: u64,
        tick: bool,
        woken: Vec<Woken>,
    ) -> Vec<Command> {
        if !self.act {
            return vec![];
        }
        let stranded: BTreeSet<String> = Reconciler::book(view, stream)
            .stranded
            .iter()
            .filter(|(_, due)| **due <= at)
            .map(|(key, _)| super::reconciler::slug_of(key).to_string())
            .collect();
        let mut woken = woken;
        if !stranded.is_empty() {
            woken.push(Woken::Forge(ForgeKind::JobQueued.as_str().to_string()));
        }
        let input = serde_json::to_string(&PassIn {
            at,
            tick,
            woken,
            stranded,
        })
        .unwrap_or_default();
        vec![Command::Probe(EffectSpec::probe(
            PASS,
            input,
            PASS_DEADLINE_MS,
        ))]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        match ev.kind.tag.as_str() {
            TICK if ev.stream.0 == STREAM => {
                self.pass(view, &ev.stream, ev.at, true, self.woken(ctx.delivered()))
            }
            EFFECT_SUCCEEDED if ev.stream.0 == STREAM && super::answers_observe(view, ev, PASS) => {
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
                let forgotten = out
                    .stranded_settled
                    .then(|| Reconciler::forget_read(view, ev))
                    .flatten();
                call.into_iter()
                    .chain(forgotten)
                    .chain(out.due.map(|at| Command::Due { at }))
                    .collect()
            }
            _ => vec![],
        }
    }
}

/// The structural reconciler with the row engine beside it.
pub struct Hosting {
    inner: Reconciler,
    rows: Rows,
}

impl Handler for Hosting {
    fn interests(&self) -> &[EventKindTag] {
        &[
            TICK,
            FORGE_CHANGED,
            super::reconciler::JOB_QUEUED,
            super::reconciler::JOB_LEFT_QUEUE,
            EFFECT_SUCCEEDED,
            EFFECT_FAILED,
            EFFECT_TIMED_OUT,
        ]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        let mut cmds = self.inner.handle(ctx, view, ev);
        cmds.extend(self.rows.handle(ctx, view, ev));
        cmds
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reconciler::{Book, Reconciler, JOB_QUEUED, STATE};
    use crate::scene::*;

    fn inner() -> Reconciler {
        Reconciler {
            values: Default::default(),
            home: "home".into(),
            stranded_min_age_ms: 600_000,
        }
    }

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
        Hosting {
            inner: inner(),
            rows: rows(act),
        }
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
        for h in [
            Hosting {
                inner: inner(),
                rows: rows(false),
            },
            Hosting {
                inner: inner(),
                rows: Rows::of(true, &[]),
            },
        ] {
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

    #[test_id(tpuffqg)]
    #[test]
    fn a_deadline_that_has_fallen_due_adds_a_job_queued_wake_and_names_its_repository() {
        let book = Book {
            stranded: [("o/r#7".to_string(), 500), ("p/q#1".to_string(), 9_000)].into(),
        };
        let mut s = Scene::on(STREAM).carrying(STATE, &serde_json::to_string(&book).unwrap());
        let tick = s.hear(TICK, "", 1_000);
        let asked = pass_in(&run(&hosted(true), &s, &tick, &[]));
        assert_eq!(asked.stranded, ["o/r".to_string()].into());
        assert_eq!(asked.woken, vec![Woken::Forge("job_queued".into())]);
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

    #[test_id(tguygoa)]
    #[test]
    fn a_settled_stranded_read_forgets_the_deadlines_it_covered() {
        let book = Book {
            stranded: [("o/r#7".to_string(), 500)].into(),
        };
        let mut s = Scene::on(STREAM).carrying(STATE, &serde_json::to_string(&book).unwrap());
        let asked = PassIn {
            at: 1_000,
            stranded: ["o/r".to_string()].into(),
            ..PassIn::default()
        };
        let spec = EffectSpec::probe(PASS, serde_json::to_string(&asked).unwrap(), 1);
        let out = serde_json::to_string(&PassOut {
            stranded_settled: true,
            ..PassOut::default()
        })
        .unwrap();
        let done = s.outcome(&spec, EFFECT_SUCCEEDED, &out, 1_000);
        assert_eq!(
            emits(&run(&hosted(true), &s, &done, &[]))[0].body,
            r#"{"stranded":{}}"#
        );
        let unsettled = serde_json::to_string(&PassOut::default()).unwrap();
        let done = s.outcome(&spec, EFFECT_SUCCEEDED, &unsettled, 1_000);
        assert!(emits(&run(&hosted(true), &s, &done, &[])).is_empty());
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

    #[test_id(tln6js5)]
    #[test]
    fn the_hosted_task_still_arms_a_queued_jobs_deadline() {
        let mut s = Scene::on(STREAM);
        let body = serde_json::to_string(&crate::reconciler::JobDeadline {
            key: "o/r#1".into(),
            due: 4_000,
        })
        .unwrap();
        let ev = s.hear(JOB_QUEUED, &body, 1_000);
        assert_eq!(dues(&run(&hosted(true), &s, &ev, &[])), vec![4_000]);
    }

    #[test_id(t5uqg7y)]
    #[test]
    fn rows_act_only_when_the_task_acts_and_some_row_reads() {
        assert!(rows(true).act);
        assert!(!rows(false).act);
        assert!(!Rows::of(true, &[]).act);
    }
}
