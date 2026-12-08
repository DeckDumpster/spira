//! The row engine the `reconciler` task hosts: each tick and each `unit.ran` a row reads asks one
//! `reconciler.pass` probe naming what woke it. The backstop is the task's own period. A task with
//! no row registered, or in `Observe` mode, asks nothing: a pass steps rows, and a step is a write.

use std::collections::BTreeSet;

use runtime::engine::{FORGE_KIND_PREFIX, STORE_KEYS_OVERFLOW, STORE_KEY_PREFIX};
use runtime::event::*;
use runtime::units::{UnitRan, UNIT_RAN};
use runtime::ForgeKind;

use super::reconciler::{Reconciler, STREAM, TICK};
use crate::row_host::{PassIn, PassOut, Woken};
use crate::settings::Settings;
use crate::tasks::a::sentinel_call;

pub const PASS: &str = "reconciler.pass";

/// A pass runs the main-health fences, two of which and a worktree add must fit.
const PASS_DEADLINE_MS: u64 = 280_000;

/// The `reconciler` registration with the rows of `s` hosted.
pub fn hosting(s: &Settings) -> Registration {
    let rows = Rows::of(s);
    Registration::new(
        super::reconciler::NAME,
        Hosting {
            inner: s.reconciler.clone(),
            rows,
        },
    )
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
    pub fn of(s: &Settings) -> Rows {
        let reads = s.reconciler_rows.reads();
        Rows {
            act: s.task_modes.get(super::reconciler::NAME) == Some(&runtime::Mode::Act)
                && !reads.is_empty(),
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
            UNIT_RAN => match UnitRan::from_event_kind(&ev.kind) {
                Some(ran) if self.units.contains(&ran.handle.name) => self.pass(
                    view,
                    &ev.stream,
                    ev.at,
                    false,
                    vec![Woken::Unit(ran.handle.name.clone())],
                ),
                _ => vec![],
            },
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
                    stream: StreamKey(sentinel_call::STREAM.into()),
                    kind: EventKind::new(sentinel_call::CALL_WANTED, r#"{"rune":"reconciler"}"#),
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
            UNIT_RAN,
        ]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        let mut cmds = self.inner.handle(ctx, view, ev);
        cmds.extend(self.rows.handle(ctx, view, ev));
        cmds
    }
}
