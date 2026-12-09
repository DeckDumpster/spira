//! The engine's host task: each wake runs the rows (`reconciler_rows`), and the task keeps the
//! deadline of each queued job whose runner may have been lost. What it remembers is journaled
//! only when it changes.

mod row;
pub use row::{TaskRow, CLASSES};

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::*;

    const MIN_AGE: u64 = 600_000;

    fn row() -> Reconciler {
        Reconciler {
            values: BTreeMap::new(),
            home: "home".into(),
            stranded_min_age_ms: MIN_AGE,
        }
    }

    fn forge(kind: ForgeKind, repo: &str, number: Option<u64>) -> String {
        serde_json::to_string(&ForgeChanged {
            repository: repo.into(),
            kind,
            number,
        })
        .unwrap()
    }

    fn book(entries: &[(&str, u64)]) -> String {
        serde_json::to_string(&Book {
            stranded: entries.iter().map(|(k, d)| (k.to_string(), *d)).collect(),
        })
        .unwrap()
    }

    #[test_id(t2plnv4)]
    #[test]
    fn a_queued_job_delivery_is_passed_to_the_tasks_stream_with_its_deadline() {
        let mut s = Scene::on("forge");
        let ev = s.hear(
            FORGE_CHANGED,
            &forge(ForgeKind::JobQueued, "o/r", Some(7)),
            1_000,
        );
        let sent = emits_to(&s.handle(&row(), &ev));
        assert_eq!(sent.len(), 1);
        assert_eq!(
            (sent[0].0.as_str(), sent[0].1.tag.as_str()),
            (STREAM, JOB_QUEUED)
        );
        let due: JobDeadline = serde_json::from_str(&sent[0].1.body).unwrap();
        assert_eq!((due.key.as_str(), due.due), ("o/r#7", 1_000 + MIN_AGE));
    }

    #[test_id(tw5q20y)]
    #[test]
    fn a_job_leaving_the_queue_is_passed_on_as_such() {
        let mut s = Scene::on("forge");
        let ev = s.hear(
            FORGE_CHANGED,
            &forge(ForgeKind::JobLeftQueue, "o/r", Some(7)),
            1_000,
        );
        assert_eq!(emits_to(&s.handle(&row(), &ev))[0].1.tag, JOB_LEFT_QUEUE);
    }

    #[test_id(tg4vhyo)]
    #[test]
    fn a_forge_delivery_that_is_no_job_or_names_none_is_ignored() {
        let mut s = Scene::on("forge");
        for body in [
            forge(ForgeKind::Push, "o/r", None),
            forge(ForgeKind::PullRequest, "o/r", Some(3)),
            forge(ForgeKind::JobQueued, "o/r", None),
            "junk".to_string(),
        ] {
            let ev = s.hear(FORGE_CHANGED, &body, 1);
            assert!(s.handle(&row(), &ev).is_empty(), "{body}");
        }
    }

    #[test_id(tdja1de)]
    #[test]
    fn a_queued_delivery_arms_its_deadline_as_state_and_a_wake() {
        let mut s = Scene::on(STREAM);
        let body = serde_json::to_string(&JobDeadline {
            key: "o/r#7".into(),
            due: 5_000,
        })
        .unwrap();
        let ev = s.hear(JOB_QUEUED, &body, 1_000);
        let cmds = s.handle(&row(), &ev);
        assert_eq!(emits(&cmds)[0].body, book(&[("o/r#7", 5_000)]));
        assert_eq!(dues(&cmds), vec![5_000]);
    }

    #[test_id(ts6lash)]
    #[test]
    fn a_job_already_armed_keeps_its_first_deadline() {
        let mut s = Scene::on(STREAM).carrying(STATE, &book(&[("o/r#7", 5_000)]));
        let body = serde_json::to_string(&JobDeadline {
            key: "o/r#7".into(),
            due: 9_000,
        })
        .unwrap();
        let ev = s.hear(JOB_QUEUED, &body, 1_000);
        assert!(s.handle(&row(), &ev).is_empty());
    }

    #[test_id(t65f01b)]
    #[test]
    fn a_job_leaving_the_queue_disarms_its_deadline_and_wakes_for_the_next_earliest() {
        let mut s = Scene::on(STREAM).carrying(STATE, &book(&[("o/r#7", 5_000), ("o/r#8", 8_000)]));
        let body = serde_json::to_string(&JobDeadline {
            key: "o/r#7".into(),
            due: 0,
        })
        .unwrap();
        let ev = s.hear(JOB_LEFT_QUEUE, &body, 1_000);
        let cmds = s.handle(&row(), &ev);
        assert_eq!(emits(&cmds)[0].body, book(&[("o/r#8", 8_000)]));
        assert_eq!(dues(&cmds), vec![8_000]);
    }

    #[test_id(t3r2jxb)]
    #[test]
    fn a_job_leaving_that_was_never_armed_changes_nothing() {
        let mut s = Scene::on(STREAM);
        let body = serde_json::to_string(&JobDeadline {
            key: "o/r#7".into(),
            due: 0,
        })
        .unwrap();
        let ev = s.hear(JOB_LEFT_QUEUE, &body, 1_000);
        assert!(s.handle(&row(), &ev).is_empty());
    }

    #[test_id(ttaartn)]
    #[test]
    fn a_tick_wakes_for_the_earliest_deadline_still_ahead_and_none_when_all_have_passed() {
        let mut s = Scene::on(STREAM).carrying(
            STATE,
            &book(&[("a#1", 500), ("a#2", 9_000), ("a#3", 7_000)]),
        );
        let tick = s.hear(TICK, "", 1_000);
        assert_eq!(dues(&s.handle(&row(), &tick)), vec![7_000]);
        let tick = s.hear(TICK, "", 10_000);
        assert!(s.handle(&row(), &tick).is_empty());
    }

    #[test_id(ttx363f)]
    #[test]
    fn a_job_event_on_a_stream_other_than_the_tasks_own_is_ignored() {
        let mut s = Scene::on("watch.elsewhere");
        let body = serde_json::to_string(&JobDeadline {
            key: "o/r#7".into(),
            due: 5_000,
        })
        .unwrap();
        let ev = s.hear(JOB_QUEUED, &body, 1_000);
        assert!(s.handle(&row(), &ev).is_empty());
        let tick = s.hear(TICK, "", 1_000);
        assert!(s.handle(&row(), &tick).is_empty());
    }

    #[test_id(ti56qf2)]
    #[test]
    fn the_slug_of_a_job_key_is_the_repository() {
        assert_eq!(slug_of("o/r#12"), "o/r");
        assert_eq!(slug_of("o/r"), "o/r");
    }

    #[test_id(tw1gm43)]
    #[test]
    fn a_pass_read_forgets_only_the_fired_deadlines_it_was_asked_about() {
        let asked = PassIn {
            at: 6_000,
            tick: true,
            woken: vec![],
            stranded: ["o/r".to_string()].into(),
        };
        let spec = EffectSpec::probe(
            crate::reconciler_rows::PASS,
            serde_json::to_string(&asked).unwrap(),
            1,
        );
        let mut s = Scene::on(STREAM).carrying(
            STATE,
            &book(&[("o/r#7", 5_000), ("o/r#8", 9_000), ("x/y#1", 1_000)]),
        );
        let done = s.outcome(&spec, EFFECT_SUCCEEDED, "{}", 6_000);
        let forgot = Reconciler::forget_read(&s.view, &done).expect("a state to write");
        let Command::Emit(kind) = forgot else {
            panic!("not a state")
        };
        assert_eq!(kind.body, book(&[("o/r#8", 9_000), ("x/y#1", 1_000)]));
    }

    #[test_id(ty3ovow)]
    #[test]
    fn forgetting_when_nothing_asked_is_due_writes_nothing() {
        let asked = PassIn {
            at: 100,
            stranded: ["o/r".to_string()].into(),
            ..PassIn::default()
        };
        let spec = EffectSpec::probe(
            crate::reconciler_rows::PASS,
            serde_json::to_string(&asked).unwrap(),
            1,
        );
        let mut s = Scene::on(STREAM).carrying(STATE, &book(&[("o/r#7", 5_000)]));
        let done = s.outcome(&spec, EFFECT_SUCCEEDED, "{}", 100);
        assert!(Reconciler::forget_read(&s.view, &done).is_none());
    }
}

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn reconciler_rows_pass(&self, input: &str) -> Result<String, String>;
}

/// What this task reads of the host's settings.
pub trait SettingsBinding: crate::Config {
    /// What the engine's rows read, which the reconciler row hosts.
    fn reconciler_reads(&self) -> Vec<reconciler_engine::table::Reads>;
    /// The files the engine's rows read.
    fn reconciler_row_files(&self) -> Vec<std::path::PathBuf>;
    /// The wake the engine's rows add to the reconciler row's.
    fn reconciler_wake(&self, base: runtime::Wake) -> runtime::Wake;
}
