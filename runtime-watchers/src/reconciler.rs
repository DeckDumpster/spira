//! The engine's host task: each wake runs the rows (`reconciler_rows`), and the task keeps the
//! deadline of each queued job whose runner may have been lost. What it remembers is journaled
//! only when it changes.

use std::collections::BTreeMap;

use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

use crate::reconciler_rows::PassIn;

pub const STREAM: &str = "watch.reconciler";
pub const TICK: EventKindTag = "reconciler.tick";
pub const STATE: EventKindTag = "reconciler.state";
/// A job's queued delivery, journaled on the task's own stream so the deadline it arms is carried; its body is a [`JobDeadline`].
pub const JOB_QUEUED: EventKindTag = "reconciler.job_queued";
pub const JOB_LEFT_QUEUE: EventKindTag = "reconciler.job_left_queue";
pub const NAME: &str = "reconciler";

const ROW_PARTS: &[Part] = &[Part::Map {
    name: "stranded",
    drop: &[],
}];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reconciler {
    /// The registered keys the observers read, as they stood when the service started.
    pub values: BTreeMap<String, String>,
    /// Where the harness is installed: a fact about the process, not a key.
    pub home: String,
    /// How long after a job's queued delivery its runner is judged gone.
    pub stranded_min_age_ms: u64,
}

/// What the task remembers between passes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Book {
    /// Queued-job deadlines armed by a delivery, `<owner/name>#<job id>` to the epoch millisecond they fall due.
    #[serde(default)]
    pub stranded: BTreeMap<String, u64>,
}

/// A queued job and the epoch millisecond its runner is judged gone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobDeadline {
    pub key: String,
    pub due: u64,
}

pub(crate) fn slug_of(key: &str) -> &str {
    key.rsplit_once('#').map_or(key, |(repo, _)| repo)
}

impl Reconciler {
    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(Self::row_codec())
    }

    pub fn row_codec() -> runtime::event::RowCodec {
        runtime::row_codec!(STREAM, STATE, ROW_PARTS)
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("reconciler/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub(super) fn book(view: &Projection, stream: &StreamKey) -> Book {
        super::carried(view, stream, STATE)
    }

    fn state(book: &Book) -> Command {
        Command::Emit(EventKind::new(
            STATE,
            &serde_json::to_string(book).unwrap_or_default(),
        ))
    }

    /// Forgets the fired deadlines the answered pass was asked to read. Until a pass settles them they
    /// stay, so one that failed, was halted or left a job still stranded is read again on a later tick.
    pub(super) fn forget_read(view: &Projection, ev: &Event) -> Option<Command> {
        let asked: PassIn = serde_json::from_str(&super::answered_spec(view, ev)?.input).ok()?;
        let carried = Self::book(view, &ev.stream);
        let mut book = carried.clone();
        book.stranded
            .retain(|key, due| !(asked.stranded.contains(slug_of(key)) && *due <= asked.at));
        (book != carried).then(|| Self::state(&book))
    }

    /// A job's delivery is passed to the task's own stream, where the deadline it arms or disarms is carried.
    fn job_delivery(&self, ev: &Event) -> Vec<Command> {
        let Some(ForgeChanged {
            repository,
            kind,
            number: Some(job),
        }) = ForgeChanged::parse(&ev.kind.body)
        else {
            return vec![];
        };
        let tag = match kind {
            ForgeKind::JobQueued => JOB_QUEUED,
            ForgeKind::JobLeftQueue => JOB_LEFT_QUEUE,
            _ => return vec![],
        };
        let deadline = JobDeadline {
            key: format!("{repository}#{job}"),
            due: ev.at + self.stranded_min_age_ms,
        };
        vec![Command::EmitTo {
            stream: StreamKey(STREAM.into()),
            kind: EventKind::new(tag, &serde_json::to_string(&deadline).unwrap_or_default()),
        }]
    }

    /// A queued delivery arms its deadline; a started or completed one disarms it. A delivery is a wake: the read at the deadline decides.
    fn arm(&self, view: &Projection, ev: &Event) -> Vec<Command> {
        let Ok(JobDeadline { key, due }) = serde_json::from_str(&ev.kind.body) else {
            return vec![];
        };
        let carried = Self::book(view, &ev.stream);
        let mut book = carried.clone();
        if ev.kind.tag == JOB_QUEUED {
            book.stranded.entry(key).or_insert(due);
        } else {
            book.stranded.remove(&key);
        }
        if book == carried {
            return vec![];
        }
        let mut cmds = vec![Self::state(&book)];
        cmds.extend(
            book.stranded
                .values()
                .min()
                .map(|at| Command::Due { at: *at }),
        );
        cmds
    }
}

impl Handler for Reconciler {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, FORGE_CHANGED, JOB_QUEUED, JOB_LEFT_QUEUE]
    }

    fn handle(&self, _: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.kind.tag == FORGE_CHANGED {
            return self.job_delivery(ev);
        }
        if ev.stream.0 != STREAM {
            return vec![];
        }
        if ev.kind.tag == TICK {
            return Self::book(view, &ev.stream)
                .stranded
                .values()
                .filter(|due| **due > ev.at)
                .min()
                .map(|at| Command::Due { at: *at })
                .into_iter()
                .collect();
        }
        self.arm(view, ev)
    }
}
