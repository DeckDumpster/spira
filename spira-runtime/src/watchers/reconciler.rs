//! The structural pass that was `reconciler --pass` on a timer. Each run, woken by a change in what
//! the invariants read or by a deadline the last pass armed, asks the world for one observation (the invariants' checks, the suspensions due a reminder, the hold sweep);
//! `reconciler::decide` steps every check through the shared hysteresis and says what to do;
//! remedies, mail and telemetry leave as effects. What the pass remembers is journaled only when
//! it changes, so a tick that finds everything satisfied writes nothing.

use std::collections::{BTreeMap, BTreeSet};

use reconciler::{checks_of, decide, judge_holds, prune, Act, Book, EventRow, Mail, Observation, Rules};
use reconciler_engine::io::StatusRecord;
use runtime::event::*;
use runtime::rows::Part;
use crate::tasks::a::{kit, sentinel_call};
use serde::{Deserialize, Serialize};

pub const STREAM: &str = "watch.reconciler";
pub const TICK: EventKindTag = "reconciler.tick";
pub const STATE: EventKindTag = "reconciler.state";
/// A job's queued delivery, journaled on the task's own stream so the deadline it arms is carried; its body is a [`JobDeadline`].
pub const JOB_QUEUED: EventKindTag = "reconciler.job_queued";
pub const JOB_LEFT_QUEUE: EventKindTag = "reconciler.job_left_queue";
pub const OBSERVE: &str = "reconciler.observe";
pub const RECORD: &str = "reconciler.record";
pub const REMEDY: &str = "reconciler.remedy";
pub const MAIL: &str = "reconciler.mail";
pub const NAME: &str = "reconciler";

const ROW_PARTS: &[Part] = &[Part::Map { name: "state", drop: &[] }, Part::Map { name: "pending", drop: &[] }, Part::Map { name: "alerted", drop: &[] }, Part::Map { name: "noted", drop: &[] }, Part::Map { name: "stranded", drop: &[] }, Part::Field("reminded")];

/// A pass runs the fences of a whole checkout of the landing ref; the old unit allowed it five minutes.
pub const OBSERVE_DEADLINE_MS: u64 = 280_000;
const EFFECT_DEADLINE_MS: u64 = 30_000;
/// The stranded-run step waits up to 150 s on a cancel; the effect outlives it.
const REMEDY_DEADLINE_MS: u64 = 160_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reconciler {
    pub interval_ms: u64,
    pub rules: Rules,
    /// The registered keys the observers read, as they stood when the service started.
    pub values: BTreeMap<String, String>,
    /// Where the harness is installed: a fact about the process, not a key.
    pub home: String,
    /// How long after a job's queued delivery its runner is judged gone.
    pub stranded_min_age_ms: u64,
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
    /// The sentinel's call carry's starts with no `unit.ran` yet, as `{unit → rune}`; the ones already live are counted as dwarves, not as starts.
    #[serde(default)]
    pub starting: BTreeMap<String, String>,
    /// The repositories (lowercase `owner/name`) whose queued-job deadline has fallen due: the only ones the pass reads the forge about.
    #[serde(default)]
    pub stranded: BTreeSet<String>,
}

/// Telemetry for the metrics store: a status row per check every pass, and the remedy events.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub at: u64,
    pub status: Vec<StatusRecord>,
    pub events: Vec<EventRow>,
    pub log: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemedyJob {
    pub key: String,
    pub steps: Vec<(String, Vec<String>)>,
    #[serde(default)]
    pub note: Option<String>,
}

/// One mail, and what to forget if it does not go: the escalation, or the reminder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailJob {
    pub mail: Mail,
    pub unalert: Option<String>,
    pub remind: Option<String>,
    pub what: String,
}

fn slug_of(key: &str) -> &str {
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

    fn book(view: &Projection, stream: &StreamKey) -> Book {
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
        let (obs_clock, obs_due) = (obs.now_secs, obs.due_secs);
        let rules = Rules { now_secs: obs.now_secs, ..self.rules.clone() };
        let before: Vec<String> = book.state.keys().cloned().collect();
        prune(&mut book.state, &obs.groups);
        for key in before.iter().filter(|k| !book.state.contains_key(*k)) {
            book.noted.remove(key);
        }
        let checks = checks_of(obs.groups);
        ctx.event().set("reconciler.checks", checks.len() as u64);
        let mut acts: Vec<Act> = checks.into_iter().flat_map(|c| decide(&rules, &mut book.state, &mut book.pending, &mut book.alerted, &mut book.noted, c)).collect();
        acts.extend(judge_holds(&rules, &mut book.pending, &obs.holds));

        book.reminded.retain(|m| obs.reminders.live.contains(m));
        let mut mails: Vec<MailJob> = vec![];
        for r in obs.reminders.due {
            book.reminded.insert(r.marker.clone());
            mails.push(MailJob { mail: r.mail, unalert: None, remind: Some(r.marker), what: format!("reminded — {}: {}", r.subject, r.why) });
        }

        let mut record = Record { at: ev.at, ..Record::default() };
        let mut cmds = vec![];
        let mut remedies = vec![];
        let mut cmds_wake = vec![];
        for act in acts {
            match act {
                Act::Status(row) => record.status.push(row),
                Act::Event(e) => record.events.push(e),
                Act::Log(line) => record.log.push(line),
                Act::Remedy { key, steps, note } => remedies.push(RemedyJob { key, steps, note }),
                Act::CallWanted { .. } => cmds_wake.push(Command::EmitTo {
                    stream: StreamKey(sentinel_call::STREAM.into()),
                    kind: EventKind::new(sentinel_call::CALL_WANTED, r#"{"rune":"reconciler"}"#),
                }),
                Act::Mail { mail, unalert, what } => mails.push(MailJob { mail, unalert, remind: None, what }),
            }
        }
        if book != carried {
            cmds.push(Self::state(&book));
        }
        cmds.extend(self.next_look(ev.at, &obs_clock, obs_due, &book));
        ctx.event().set("reconciler.acted", (remedies.len() + mails.len()) as u64);
        if !record.events.is_empty() || !record.log.is_empty() {
            let journaled = Record { status: vec![], ..record.clone() };
            cmds.push(Command::Effect(spec(RECORD, format!("{NAME}:record:{}", ev.at), &journaled, EFFECT_DEADLINE_MS)));
        }
        if !record.status.is_empty() {
            let rows = Record { events: vec![], log: vec![], ..record };
            cmds.push(Command::Probe(spec(RECORD, RECORD.into(), &rows, EFFECT_DEADLINE_MS)));
        }
        cmds.extend(cmds_wake);
        cmds.extend(remedies.iter().map(|r| Command::Effect(spec(REMEDY, format!("{NAME}:remedy:{}", r.key), r, REMEDY_DEADLINE_MS))));
        cmds.extend(mails.iter().map(|m| Command::Effect(spec(MAIL, format!("{NAME}:mail:{}:{:016x}", ev.at, runtime::event::fnv1a(&m.what)), m, EFFECT_DEADLINE_MS))));
        cmds
    }

    /// The deadline of the first thing only time will change: a gap's grace ending, the next pass that verifies a pending remedy, and what the observers armed.
    fn next_look(&self, at: u64, now_secs: &u64, observed: Option<u64>, book: &Book) -> Option<Command> {
        let grace_ends = book.state.values().filter_map(|s| s.since()).map(|since| since + self.rules.grace_secs);
        let verifies = (!book.pending.is_empty()).then(|| now_secs + self.interval_ms.div_ceil(1000));
        let due = grace_ends.chain(verifies).chain(observed).filter(|due| due > now_secs).min()?;
        Some(Command::Due { at: at + (due - now_secs) * 1000 })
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
        if let Some(key) = &job.unalert {
            book.alerted.remove(key);
        }
        if let Some(marker) = &job.remind {
            book.reminded.remove(marker);
        }
        if book == carried {
            return vec![];
        }
        vec![Self::state(&book), Command::Due { at: ev.at + self.interval_ms }]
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
            let starting = kit::carry::<sentinel_call::Carry>(&sentinel_call::SHAPE, view).in_flight;
            let book = Self::book(view, &ev.stream);
            let stranded = book.stranded.iter().filter(|(_, due)| **due <= ev.at).map(|(key, _)| slug_of(key).to_string()).collect();
            let input = ObserveIn { at: ev.at, reminded: book.reminded.clone(), values: self.values.clone(), starting, stranded };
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
