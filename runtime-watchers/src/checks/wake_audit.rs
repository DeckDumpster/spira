//! WAKE-MISSED reports: one per cause, not one per task. The engine reports
//! each run that found work on the sweep alone; this folds the reports and, on each tick, says
//! what is new. `source`: the store.changed source lost a change, once per process. `reads`: a
//! row's declared reads did not name what it decides from, each row named once per process.
//! `reads` also holds each (task, store prefix) a task read and its row does not declare, as one
//! retained condition `watch/wake-audit/reads` that the probe `wake-audit.reads` keeps current,
//! that clears when nothing is undeclared and that a restart does not raise again. The other causes are events on `watch/wake-audit/event`.

use std::collections::BTreeMap;
use std::path::Path;

use runtime::event::*;
use serde::{Deserialize, Serialize};

use crate::{answers_observe, carried};
use task_kernel::answers::WATCH_PUBLISH;
use task_kernel::watch_topics::{self, Published};

pub const STREAM: &str = WAKE_AUDIT_STREAM;
pub const TICK: EventKindTag = "wake-audit.tick";
pub const STATE: EventKindTag = "wake-audit.state";
pub const HELD: EventKindTag = "wake-audit.reads-held";
pub const NAME: &str = "wake-audit";
pub const READS: &str = "wake-audit.reads";
const READS_DEADLINE_MS: u64 = 30_000;
pub const EFFECTS: &[&str] = &[READS, WATCH_PUBLISH];

/// A store prefix a task read that its row's declared reads do not cover.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Undeclared {
    pub task: String,
    pub prefix: String,
}

impl Undeclared {
    fn said(&self) -> String {
        format!("{} {}", self.task, self.prefix)
    }
}

/// What each task read (`task`: prefixes) less what its row declares. `declared` answers `None` for a name that
/// is no row and for a row whose reads no prefix states: neither is held to a list.
pub fn undeclared(
    read: &BTreeMap<String, Vec<String>>,
    declared: impl Fn(&str) -> Option<Vec<&'static str>>,
) -> Vec<Undeclared> {
    read.iter()
        .filter_map(|(task, prefixes)| declared(task).map(|d| (task, prefixes, d)))
        .flat_map(|(task, prefixes, d)| {
            prefixes
                .iter()
                .filter(move |p| !d.iter().any(|d| p.starts_with(d)))
                .map(move |p| Undeclared {
                    task: task.clone(),
                    prefix: p.clone(),
                })
        })
        .collect()
}

const UNDECLARED_SUBJECT: &str = "reads";
const UNDECLARED_LIST_BYTES: usize = watch_topics::CHANGE_BYTES / 2;

fn undeclared_pairs(found: &[Undeclared]) -> Vec<String> {
    let mut pairs: Vec<String> = found.iter().map(Undeclared::said).collect();
    pairs.sort();
    pairs.dedup();
    pairs
}

fn undeclared_text(pairs: &[String]) -> (String, Vec<String>) {
    let head = format!("WAKE-MISSED reads: {} (task prefix) read and not declared by the row; declare each in the row's reads, in the group crate that declares the row, as a wake when the row decides from it, or as a look when the row reads it only while carrying out an act:", pairs.len());
    let (mut text, total, mut named) = (head, pairs.len(), Vec::new());
    for (n, pair) in pairs.iter().enumerate() {
        if text.len() + pair.len() > UNDECLARED_LIST_BYTES {
            text.push_str(&format!(" … and {} more", total - n));
            break;
        }
        text.push_str(if n == 0 { " " } else { ", " });
        text.push_str(pair);
        named.push(pair.clone());
    }
    (text, named)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WakeAudit {
    pub interval_ms: u64,
}

/// What the audit has paged since the process started; memory-only, so a restart pages again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    /// The newest finding of each task.
    pub found: BTreeMap<String, SweepFound>,
    pub source_paged: bool,
    pub named: Vec<String>,
}

/// The retained `reads` condition; emitted, so a restart says it only when its pairs moved.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Reads {
    published: Published,
    /// The (task prefix) pairs the published `reads` text lists.
    named: Vec<String>,
}

fn counted(f: &SweepFound, with_reads: bool) -> String {
    if with_reads {
        format!("{} ({}; reads {})", f.task, f.count, f.reads.join(", "))
    } else {
        format!("{} ({})", f.task, f.count)
    }
}

fn source_line(lost: &[&SweepFound]) -> String {
    let rev = lost.iter().map(|f| f.rev).max().unwrap_or(0);
    let tasks: Vec<_> = lost.iter().map(|f| counted(f, false)).collect();
    format!(
        "WAKE-MISSED store.changed: the source lost a change up to rev {rev}; found on the one-minute sweep by {}. Fix the store.changed source (runtime-host/src/sources/store_changed.rs).",
        tasks.join(", ")
    )
}

fn reads_line(fresh: &[&SweepFound]) -> String {
    let rev = fresh.iter().map(|f| f.rev).max().unwrap_or(0);
    let tasks: Vec<_> = fresh.iter().map(|f| counted(f, true)).collect();
    let changed: std::collections::BTreeSet<&str> = fresh
        .iter()
        .flat_map(|f| f.changed.iter().map(String::as_str))
        .collect();
    let changed = if changed.is_empty() {
        "none heard".to_string()
    } else {
        changed.into_iter().collect::<Vec<_>>().join(", ")
    };
    format!("WAKE-MISSED reads: the store moved to rev {rev} and no declared read named the change; found on the one-minute sweep by {}; changed prefixes: {changed}. Fix those rows' reads in the group crate that declares the row.", tasks.join(", "))
}

impl WakeAudit {
    pub fn registration(self) -> Registration {
        Registration::new(NAME, self)
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("wake-audit/boot", STREAM, EventKind::new(TICK, ""))
    }

    fn note(carry: &Carry) -> Command {
        Command::Note(EventKind::new(
            STATE,
            &serde_json::to_string(carry).unwrap_or_default(),
        ))
    }
}

impl Handler for WakeAudit {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, WAKE_SWEEP_FOUND, EFFECT_SUCCEEDED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, _: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        let mut reads: Reads = carried(view, &ev.stream, HELD);
        if ev.kind.tag == EFFECT_TIMED_OUT {
            return watch_topics::again(view, ev, &reads.published)
                .map(Command::Effect)
                .into_iter()
                .collect();
        }
        if ev.kind.tag == EFFECT_SUCCEEDED {
            if !answers_observe(view, ev, READS) {
                return vec![];
            }
            let Ok(found) = serde_json::from_str::<Vec<Undeclared>>(&ev.kind.body) else {
                return vec![];
            };
            let pairs = undeclared_pairs(&found);
            let standing = reads.published.contains_key(UNDECLARED_SUBJECT);
            if standing && !pairs.is_empty() && pairs.iter().all(|p| reads.named.contains(p)) {
                return vec![];
            }
            let (text, named) = undeclared_text(&pairs);
            let conditions = (!pairs.is_empty())
                .then(|| (UNDECLARED_SUBJECT.to_string(), text))
                .into_iter()
                .collect();
            let (published, change) =
                watch_topics::settle(NAME, &reads.published, conditions, ev.at);
            let Some(change) = change else { return vec![] };
            reads = Reads { published, named };
            let held = EventKind::new(HELD, &serde_json::to_string(&reads).unwrap_or_default());
            return vec![
                Command::Effect(watch_topics::effect(&change, ev.at)),
                Command::Emit(held),
            ];
        }
        let mut carry: Carry = carried(view, &ev.stream, STATE);
        if ev.kind.tag == WAKE_SWEEP_FOUND {
            let Ok(found) = serde_json::from_str::<SweepFound>(&ev.kind.body) else {
                return vec![];
            };
            carry.found.insert(found.task.clone(), found);
            let unsaid = carry.found.values().any(|f| {
                if f.lost {
                    !carry.source_paged
                } else {
                    !carry.named.contains(&f.task)
                }
            });
            return std::iter::once(Self::note(&carry))
                .chain(unsaid.then_some(Command::Due {
                    at: ev.at + self.interval_ms,
                }))
                .collect();
        }
        let held = watch_topics::carried(NAME, &reads.published);
        let mut out = vec![
            Command::Probe(EffectSpec::probe(READS, held, READS_DEADLINE_MS)),
            Command::Timer {
                at: ev.at + self.interval_ms,
                kind: EventKind::new(TICK, ""),
            },
        ];
        let lost: Vec<&SweepFound> = carry.found.values().filter(|f| f.lost).collect();
        let fresh: Vec<&SweepFound> = carry
            .found
            .values()
            .filter(|f| !f.lost && !carry.named.contains(&f.task))
            .collect();
        let (page_source, page_reads) =
            (!carry.source_paged && !lost.is_empty(), !fresh.is_empty());
        if page_source {
            out.push(Command::Effect(watch_topics::report(
                NAME,
                &source_line(&lost),
                ev.at,
            )));
        }
        if page_reads {
            out.push(Command::Effect(watch_topics::report(
                NAME,
                &reads_line(&fresh),
                ev.at,
            )));
        }
        if page_source || page_reads {
            let named: Vec<String> = fresh.iter().map(|f| f.task.clone()).collect();
            carry.source_paged |= page_source;
            carry.named.extend(named);
            out.push(Self::note(&carry));
        }
        out
    }
}

/// What the audit asks of the host's effects.
pub trait HostBinding: super::Host {
    fn task_reads_undeclared(&self) -> Result<String, String>;
}

/// The store prefixes each task read that its row in the task table does not declare.
pub fn task_reads_undeclared<'a, S: 'static, E: 'static>(
    lc_socket: &std::path::Path,
    rows: impl Iterator<Item = &'a task_kernel::Task<S, E>>,
) -> Result<String, String> {
    let said = lc_read(lc_socket, &["task-reads"])?; // BDQ_READ_CONSIDERED="the spira-lc store door, not a bd read"
    let read: BTreeMap<String, Vec<String>> =
        serde_json::from_str(&said).map_err(|e| format!("task-reads unparsed: {e}"))?;
    undeclared_in(&read, rows)
}

pub fn undeclared_in<'a, S: 'static, E: 'static>(
    read: &BTreeMap<String, Vec<String>>,
    rows: impl Iterator<Item = &'a task_kernel::Task<S, E>>,
) -> Result<String, String> {
    let rows: Vec<&task_kernel::Task<S, E>> = rows.collect();
    let declared = |task: &str| {
        rows.iter()
            .find(|t| t.name == task)
            .filter(|t| !matches!(t.reads, task_kernel::Reads::Undeclarable(_)))
            .map(|t| t.reads.declared())
    };
    serde_json::to_string(&undeclared(read, declared)).map_err(|e| e.to_string())
}

/// One read of the store: the view's, when it holds the read, else the store's socket.
fn lc_read(socket: &Path, argv: &[&str]) -> Result<String, String> {
    match store_view::held_read(argv) {
        Some(held) => held.map_err(|e| e.to_string()),
        None => task_kernel::world::lc_call(socket, argv).map_err(|e| e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tnjb3p4)]
    #[test]
    fn a_lost_store_change_names_the_file_of_the_source_that_lost_it() {
        let line = source_line(&[]);
        let named = line
            .split_once("source (")
            .and_then(|(_, rest)| rest.split_once(')'))
            .map(|(path, _)| path)
            .expect("the line names the source's file in parentheses");
        let file = testkit::manifest_dir().join("..").join(named);
        assert!(file.is_file(), "{} is not a file", file.display());
    }

    #[test_id(tsjbtlq)]
    #[test]
    fn a_missed_read_is_declared_in_the_group_crate_that_declares_the_row() {
        let (head, _) = undeclared_text(&["sentinel-pass history/".to_string()]);
        let found = SweepFound {
            task: "t".into(),
            count: 1,
            rev: 2,
            reads: vec!["a/".into()],
            lost: false,
            changed: vec![],
        };
        let line = reads_line(&[&found]);
        for text in [head, line] {
            assert!(text.contains("group crate that declares the row"), "{text}");
            assert!(!text.contains("src/tasks"), "{text}");
        }
    }

    use crate::rigs::*;
    use runtime::taskrig::TaskRig;

    fn rig(reads: &'static str) -> TaskRig {
        watching(
            WakeAudit {
                interval_ms: 60_000,
            }
            .registration(),
            READS,
            move || reads.into(),
        )
    }

    fn found(task: &str, lost: bool) -> EventKind {
        EventKind::new(
            WAKE_SWEEP_FOUND,
            &serde_json::to_string(&SweepFound {
                task: task.into(),
                count: 2,
                rev: 9,
                reads: vec!["a/".into()],
                lost,
                changed: vec![],
            })
            .unwrap(),
        )
    }

    fn reports(rig: &TaskRig) -> String {
        publishes(rig).iter().map(|p| p.to_string()).collect()
    }

    #[test_id(tx8h7xv)]
    #[test]
    fn undeclared_lists_prefixes_the_row_does_not_cover_and_skips_unknown_rows() {
        let read = BTreeMap::from([
            ("t".to_string(), vec!["a/x".to_string(), "b/y".to_string()]),
            ("ghost".to_string(), vec!["z".to_string()]),
        ]);
        let got = undeclared(&read, |t| (t == "t").then(|| vec!["a/"]));
        assert_eq!(
            got,
            vec![Undeclared {
                task: "t".into(),
                prefix: "b/y".into()
            }]
        );
    }

    #[test_id(t38mqu0)]
    #[test]
    fn a_tick_asks_the_reads_probe_and_arms_the_next_tick() {
        let mut rig = rig("[]");
        tick(&mut rig, STREAM, TICK);
        assert_eq!(asked(&rig, READS), 1);
        rig.advance(60_000).unwrap();
        assert_eq!(asked(&rig, READS), 2);
    }

    #[test_id(t6quswp)]
    #[test]
    fn a_lost_change_is_paged_once_per_process() {
        let mut rig = rig("[]");
        rig.deliver(STREAM, found("t", true)).unwrap();
        tick(&mut rig, STREAM, TICK);
        assert!(reports(&rig).contains("store.changed"));
        let n = publishes(&rig).len();
        rig.deliver(STREAM, found("t", true)).unwrap();
        tick(&mut rig, STREAM, TICK);
        assert_eq!(publishes(&rig).len(), n);
    }

    #[test_id(tb6jcjl)]
    #[test]
    fn a_read_the_row_does_not_declare_is_paged_once_per_task() {
        let mut rig = rig("[]");
        rig.deliver(STREAM, found("t", false)).unwrap();
        tick(&mut rig, STREAM, TICK);
        assert!(reports(&rig).contains("WAKE-MISSED reads"));
        let n = publishes(&rig).len();
        rig.deliver(STREAM, found("t", false)).unwrap();
        tick(&mut rig, STREAM, TICK);
        assert_eq!(publishes(&rig).len(), n);
    }

    #[test_id(tglwa6h)]
    #[test]
    fn an_undeclared_read_answer_is_held_as_the_reads_condition() {
        let mut rig = rig(r#"[{"task":"t","prefix":"b/y"}]"#);
        tick(&mut rig, STREAM, TICK);
        assert_eq!(set_subjects(&rig), vec!["reads"]);
        assert!(reports(&rig).contains("t b/y"));
    }

    #[test_id(t5gq3gh)]
    #[test]
    fn the_same_undeclared_pairs_are_not_published_again() {
        let mut rig = rig(r#"[{"task":"t","prefix":"b/y"}]"#);
        tick(&mut rig, STREAM, TICK);
        rig.advance(60_000).unwrap();
        assert_eq!(set_subjects(&rig).len(), 1);
    }

    #[test_id(tzftfzs)]
    #[test]
    fn an_empty_answer_with_nothing_held_publishes_nothing() {
        let mut rig = rig("[]");
        tick(&mut rig, STREAM, TICK);
        assert!(publishes(&rig).is_empty());
    }

    #[test_id(tkhxkx2)]
    #[test]
    fn a_malformed_reads_answer_is_ignored() {
        let mut rig = rig("not json");
        tick(&mut rig, STREAM, TICK);
        assert!(publishes(&rig).is_empty());
    }
}
