//! The row engine the `reconciler` task hosts: each tick asks one `reconciler.pass` probe naming
//! what woke it, a unit a row reads included. The backstop is the task's own period. A task with
//! no row registered, or in `Observe` mode, asks nothing: a pass steps rows, and a step is a write.

use std::collections::BTreeSet;

use runtime::engine::{FORGE_KIND_PREFIX, STORE_KEYS_OVERFLOW, STORE_KEY_PREFIX};
use runtime::event::*;
use reconciler_engine::table::Reads;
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
                    kind: EventKind::new(task_kernel::shape::CALL_WANTED, r#"{"rune":"reconciler"}"#),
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
