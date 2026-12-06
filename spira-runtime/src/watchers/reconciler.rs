//! The engine's host task: each wake runs the rows (`reconciler_rows`), and beside them the task
//! reads the suspensions due a reminder and runs the hold sweep, and keeps the deadline of each
//! queued job whose runner may have been lost. What it remembers is journaled only when it changes.

use std::collections::{BTreeMap, BTreeSet};

use reconciler::{hold_record, EventRow, Mail, Observation};
use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

pub const STREAM: &str = "watch.reconciler";
pub const TICK: EventKindTag = "reconciler.tick";
pub const STATE: EventKindTag = "reconciler.state";
/// A job's queued delivery, journaled on the task's own stream so the deadline it arms is carried; its body is a [`JobDeadline`].
pub const JOB_QUEUED: EventKindTag = "reconciler.job_queued";
pub const JOB_LEFT_QUEUE: EventKindTag = "reconciler.job_left_queue";
pub const OBSERVE: &str = "reconciler.observe";
pub const RECORD: &str = "reconciler.record";
pub const MAIL: &str = "reconciler.mail";
pub const NAME: &str = "reconciler";

const ROW_PARTS: &[Part] = &[Part::Map { name: "stranded", drop: &[] }, Part::Field("reminded")];

/// A pass runs the fences of a whole checkout of the landing ref; the old unit allowed it five minutes.
pub const OBSERVE_DEADLINE_MS: u64 = 280_000;
const EFFECT_DEADLINE_MS: u64 = 30_000;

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
    pub reminded: BTreeSet<String>,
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

/// What the observe effect is asked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObserveIn {
    pub at: u64,
    pub reminded: std::collections::BTreeSet<String>,
    /// The keys the observers read, as the scheduler holds them for this tick.
    #[serde(default)]
    pub values: BTreeMap<String, String>,
    /// The repositories (lowercase `owner/name`) whose queued-job deadline has fallen due: the only ones the pass reads the forge about.
    #[serde(default)]
    pub stranded: BTreeSet<String>,
}

/// The hold sweep's remedy events and log lines.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub at: u64,
    pub events: Vec<EventRow>,
    pub log: Vec<String>,
}

/// One reminder mail, and the marker to forget if it does not go.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailJob {
    pub mail: Mail,
    pub remind: String,
    pub what: String,
}

pub(super) fn slug_of(key: &str) -> &str {
    key.rsplit_once('#').map_or(key, |(repo, _)| repo)
}

fn spec<T: Serialize>(name: &str, key: String, input: &T, deadline_ms: u64) -> EffectSpec {
    EffectSpec::keyed(name, key, serde_json::to_string(input).unwrap_or_default(), deadline_ms)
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
        Command::Emit(EventKind::new(STATE, &serde_json::to_string(book).unwrap_or_default()))
    }

    fn apply(&self, ctx: &Ctx, view: &Projection, ev: &Event, obs: Observation) -> Vec<Command> {
        if obs.halted {
            return vec![];
        }
        let carried = Self::book(view, &ev.stream);
        let mut book = carried.clone();
        if let Some(asked) = super::answered_spec(view, ev).and_then(|s| serde_json::from_str::<ObserveIn>(&s.input).ok()) {
            book.stranded.retain(|key, due| !(asked.stranded.contains(slug_of(key)) && *due <= asked.at));
        }
        let (now_secs, due_secs) = (obs.now_secs, obs.due_secs);
        book.reminded.retain(|m| obs.reminders.live.contains(m));
        let mut mails: Vec<MailJob> = vec![];
        for r in obs.reminders.due {
            book.reminded.insert(r.marker.clone());
            mails.push(MailJob { mail: r.mail, remind: r.marker, what: format!("reminded — {}: {}", r.subject, r.why) });
        }
        let (log, events) = hold_record(&obs.holds);
        let mut cmds = vec![];
        if book != carried {
            cmds.push(Self::state(&book));
        }
        cmds.extend(due_secs.filter(|due| *due > now_secs).map(|due| Command::Due { at: ev.at + (due - now_secs) * 1000 }));
        ctx.event().set("reconciler.acted", mails.len() as u64);
        if !events.is_empty() || !log.is_empty() {
            let record = Record { at: ev.at, events, log };
            cmds.push(Command::Effect(spec(RECORD, format!("{NAME}:record:{}", ev.at), &record, EFFECT_DEADLINE_MS)));
        }
        cmds.extend(mails.iter().map(|m| Command::Effect(spec(MAIL, format!("{NAME}:mail:{}:{:016x}", ev.at, runtime::event::fnv1a(&m.what)), m, EFFECT_DEADLINE_MS))));
        cmds
    }

    /// A job's delivery is passed to the task's own stream, where the deadline it arms or disarms is carried.
    fn job_delivery(&self, ev: &Event) -> Vec<Command> {
        let Some(ForgeChanged { repository, kind, number: Some(job) }) = ForgeChanged::parse(&ev.kind.body) else { return vec![] };
        let tag = match kind {
            ForgeKind::JobQueued => JOB_QUEUED,
            ForgeKind::JobLeftQueue => JOB_LEFT_QUEUE,
            _ => return vec![],
        };
        let deadline = JobDeadline { key: format!("{repository}#{job}"), due: ev.at + self.stranded_min_age_ms };
        vec![Command::EmitTo { stream: StreamKey(STREAM.into()), kind: EventKind::new(tag, &serde_json::to_string(&deadline).unwrap_or_default()) }]
    }

    /// A queued delivery arms its deadline; a started or completed one disarms it. A delivery is a wake: the read at the deadline decides.
    fn arm(&self, view: &Projection, ev: &Event) -> Vec<Command> {
        let Ok(JobDeadline { key, due }) = serde_json::from_str(&ev.kind.body) else { return vec![] };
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
        cmds.extend(book.stranded.values().min().map(|at| Command::Due { at: *at }));
        cmds
    }

    /// A mail that did not go: forget that it was sent, so the next pass sends it again.
    fn unsent(&self, view: &Projection, ev: &Event) -> Vec<Command> {
        let Some(job) = super::answered_spec(view, ev).and_then(|s| serde_json::from_str::<MailJob>(&s.input).ok()) else { return vec![] };
        let carried = Self::book(view, &ev.stream);
        let mut book = carried.clone();
        book.reminded.remove(&job.remind);
        if book == carried {
            return vec![];
        }
        vec![Self::state(&book)]
    }
}

impl Handler for Reconciler {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, FORGE_CHANGED, JOB_QUEUED, JOB_LEFT_QUEUE, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.kind.tag == FORGE_CHANGED {
            return self.job_delivery(ev);
        }
        if ev.stream.0 != STREAM {
            return vec![];
        }
        if ev.kind.tag == JOB_QUEUED || ev.kind.tag == JOB_LEFT_QUEUE {
            return self.arm(view, ev);
        }
        if ev.kind.tag == TICK {
            let book = Self::book(view, &ev.stream);
            let stranded = book.stranded.iter().filter(|(_, due)| **due <= ev.at).map(|(key, _)| slug_of(key).to_string()).collect();
            let input = ObserveIn { at: ev.at, reminded: book.reminded.clone(), values: self.values.clone(), stranded };
            let mut cmds = vec![Command::Probe(spec(OBSERVE, OBSERVE.into(), &input, OBSERVE_DEADLINE_MS))];
            cmds.extend(book.stranded.values().filter(|due| **due > ev.at).min().map(|at| Command::Due { at: *at }));
            return cmds;
        }
        match (super::answered_effect(view, ev).as_deref(), ev.kind.tag.as_str()) {
            (Some(OBSERVE), EFFECT_SUCCEEDED) => match serde_json::from_str::<Observation>(&ev.kind.body) {
                Ok(obs) => self.apply(ctx, view, ev, obs),
                Err(_) => vec![],
            },
            // At least once: a second operator mail is cheaper than an escalation that never goes.
            (Some(MAIL), _) if super::lost_at_restart(ev) => self.unsent(view, ev),
            (Some(MAIL), EFFECT_FAILED | EFFECT_TIMED_OUT) => self.unsent(view, ev),
            _ => vec![],
        }
    }
}
