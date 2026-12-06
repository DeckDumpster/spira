//! # reconciler — the row engine it hosts
//!
//! The `reconciler` task also hosts the reconciler's one row engine
//! (`reconciler_engine::table::Engine`). The rows come from `Settings::reconciler_rows`; the
//! service registers none, so until a row is registered a pass runs no row.
//!
//! ## Wakes
//!
//! - A change under a prefix, file or forge kind a registered row declares wakes the task as one
//!   under its own reads does, and a `unit.ran` as it already does for every unit. Each tick asks
//!   one probe, `reconciler.pass`, naming what woke it; a `unit.ran` a row reads asks one too.
//! - The backstop is the task's own period, `SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS`. The engine
//!   runs every row at the first tick that finds a backstop period gone since its last backstop,
//!   or a row's judgement or backoff due. The first tick after a start runs no row.
//! - A row's judgement or backoff falling due is a deadline the task arms.
//! - A task with no row registered, or in `Observe` mode, asks nothing: a pass steps rows, and a step is a write.
//!
//! ## Act
//!
//! The pass runs on the effect pool. The engine is built at its first pass, after one read of
//! `reconciler/rows/` through `spira-lc`; every record put or delete is a call on that thread.

use std::collections::BTreeSet;

use reconciler_engine::table::Reads;
use runtime::engine::{FORGE_KIND_PREFIX, STORE_KEYS_OVERFLOW, STORE_KEY_PREFIX};
use runtime::event::*;
use runtime::units::{UnitRan, UNIT_RAN};

use super::reconciler::{Reconciler, STREAM, TICK};
use crate::row_host::{PassIn, PassOut, Woken};
use crate::settings::Settings;

pub const PASS: &str = "reconciler.pass";

/// A pass starts programs through its rows' steps; it is given as long as the structural pass's own effects.
const PASS_DEADLINE_MS: u64 = 120_000;

fn reads_of(s: &Settings) -> Vec<Reads> {
    s.reconciler_rows.reads()
}

pub fn files(s: &Settings) -> Vec<std::path::PathBuf> {
    reads_of(s).into_iter().flat_map(|r| r.files).map(std::path::PathBuf::from).collect()
}

pub fn forge_kinds(s: &Settings) -> BTreeSet<runtime::ForgeKind> {
    let declared: BTreeSet<String> = reads_of(s).into_iter().flat_map(|r| r.forge).collect();
    runtime::ForgeKind::ALL.into_iter().filter(|k| declared.contains(k.as_str())).collect()
}

/// A prefix as the `'static` string a wake holds, kept once however often the registration is built.
fn interned(prefix: String) -> &'static str {
    static KEPT: std::sync::Mutex<BTreeSet<&'static str>> = std::sync::Mutex::new(BTreeSet::new());
    let mut kept = KEPT.lock().unwrap_or_else(|p| p.into_inner());
    match kept.get(prefix.as_str()) {
        Some(held) => held,
        None => {
            let held: &'static str = Box::leak(prefix.into_boxed_str());
            kept.insert(held);
            held
        }
    }
}

/// `base` with what the registered rows declare added: their store prefixes and forge kinds, and the moved keys delivered with each run.
pub fn wake_of(s: &Settings, mut base: runtime::Wake) -> runtime::Wake {
    let mut prefixes: BTreeSet<&'static str> = base.reads.iter().copied().collect();
    prefixes.extend(reads_of(s).into_iter().flat_map(|r| r.prefixes).map(interned));
    base.reads = prefixes.into_iter().collect();
    for kind in forge_kinds(s) {
        if !base.forge.contains(&kind) {
            base.forge.push(kind);
        }
    }
    base.keys = true;
    base
}

/// The `reconciler` registration with the rows of `s` hosted.
pub fn hosting(s: &Settings) -> Registration {
    let rows = Rows::of(s);
    Registration::new(super::reconciler::NAME, Hosting { inner: s.reconciler.clone(), rows }).with_rows(Reconciler::row_codec())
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
        let reads = reads_of(s);
        Rows {
            act: s.task_modes.get(super::reconciler::NAME) == Some(&runtime::Mode::Act) && !reads.is_empty(),
            prefixes: reads.iter().flat_map(|r| r.prefixes.iter().cloned()).collect(),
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

    fn pass(&self, at: u64, tick: bool, woken: Vec<Woken>) -> Vec<Command> {
        if !self.act {
            return vec![];
        }
        let input = serde_json::to_string(&PassIn { at, tick, woken }).unwrap_or_default();
        vec![Command::Probe(EffectSpec::probe(PASS, input, PASS_DEADLINE_MS))]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        match ev.kind.tag.as_str() {
            TICK if ev.stream.0 == STREAM => self.pass(ev.at, true, self.woken(ctx.delivered())),
            UNIT_RAN => match UnitRan::from_event_kind(&ev.kind) {
                Some(ran) if self.units.contains(&ran.handle.name) => self.pass(ev.at, false, vec![Woken::Unit(ran.handle.name.clone())]),
                _ => vec![],
            },
            EFFECT_SUCCEEDED if ev.stream.0 == STREAM && super::answers_observe(view, ev, PASS) => {
                let Ok(out) = serde_json::from_str::<PassOut>(&ev.kind.body) else { return vec![] };
                ctx.event().set("reconciler_rows.ran", out.ran.len() as u64);
                ctx.event().set("reconciler_rows.stepped", out.stepped.len() as u64);
                ctx.event().set("reconciler_rows.errors", out.errors.len() as u64);
                out.due.map(|at| Command::Due { at }).into_iter().collect()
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
        &[TICK, FORGE_CHANGED, super::reconciler::JOB_QUEUED, super::reconciler::JOB_LEFT_QUEUE, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT, UNIT_RAN]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        let mut cmds = self.inner.handle(ctx, view, ev);
        cmds.extend(self.rows.handle(ctx, view, ev));
        cmds
    }
}
