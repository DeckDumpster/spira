//! WAKE-MISSED reports: one per cause, not one per task. The engine reports
//! each run that found work on the sweep alone; this folds the reports and, on each tick, says
//! what is new. `source`: the store.changed source lost a change, once per process. `reads`: a
//! row's declared reads did not name what it decides from, each row named once per process.
//! `reads` also holds each (task, store prefix) a task read and its row does not declare, as one
//! retained condition `watch/wake-audit/reads` that the probe `wake-audit.reads` keeps current,
//! that clears when nothing is undeclared and that a restart does not raise again. The other causes are events on `watch/wake-audit/event`.

use std::collections::BTreeMap;

use runtime::event::*;
use serde::{Deserialize, Serialize};

use super::{answers_observe, carried};
use crate::watch_topics::{self, Published};

pub const STREAM: &str = WAKE_AUDIT_STREAM;
pub const TICK: EventKindTag = "wake-audit.tick";
pub const STATE: EventKindTag = "wake-audit.state";
pub const HELD: EventKindTag = "wake-audit.reads-held";
pub const NAME: &str = "wake-audit";
pub const READS: &str = "wake-audit.reads";
const READS_DEADLINE_MS: u64 = 30_000;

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
    let head = format!("WAKE-MISSED reads: {} (task prefix) read and not declared by the row; declare each in the row's reads in spira-runtime/src/tasks*.rs, as a wake when the row decides from it, or as a look when the row reads it only while carrying out an act:", pairs.len());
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
        "WAKE-MISSED store.changed: the source lost a change up to rev {rev}; found on the one-minute sweep by {}. Fix the store.changed source (spira-runtime/src/sources/store_changed.rs).",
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
    format!("WAKE-MISSED reads: the store moved to rev {rev} and no declared read named the change; found on the one-minute sweep by {}; changed prefixes: {changed}. Fix those rows' reads in spira-runtime/src/tasks*.rs.", tasks.join(", "))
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

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::taskrig::TaskRig;

    fn found(task: &str, count: u64, rev: u64, lost: bool) -> EventKind {
        let f = SweepFound {
            task: task.into(),
            count,
            rev,
            reads: vec!["lifecycle/".into(), "readiness/".into()],
            lost,
            changed: vec![],
        };
        EventKind::new(WAKE_SWEEP_FOUND, &serde_json::to_string(&f).unwrap())
    }

    fn rig() -> TaskRig {
        let mut rig = TaskRig::new(
            1,
            WakeAudit {
                interval_ms: 60_000,
            }
            .registration(),
        )
        .unwrap()
        .double(READS, |_| Ok("[]".into()));
        let (_, stream, boot) = WakeAudit::boot();
        rig.tick(stream, boot).unwrap();
        rig
    }

    fn asked_but_reads(rig: &TaskRig) -> usize {
        rig.requested().iter().filter(|q| q.name != READS).count()
    }

    fn lines(rig: &TaskRig) -> Vec<String> {
        watch_topics::asked(rig)
            .into_iter()
            .filter_map(|c| c.event)
            .map(|e| e.text)
            .collect()
    }

    fn causes(rig: &TaskRig) -> Vec<String> {
        lines(rig)
            .iter()
            .map(|l| l.split(':').next().unwrap().to_string())
            .collect()
    }

    #[test_id(tifpk5s)]
    #[test]
    fn a_lost_change_pages_once_for_all_tasks_it_hit_and_never_again() {
        let mut rig = rig();
        assert_eq!(asked_but_reads(&rig), 0, "the boot tick asks nothing");
        let stream = WakeAudit::boot().1;
        for (task, count, rev) in [("a", 1, 5), ("a", 2, 6), ("b", 1, 9), ("c", 4, 7)] {
            rig.deliver(stream, found(task, count, rev, true)).unwrap();
        }
        assert_eq!(asked_but_reads(&rig), 0, "a finding only folds");
        rig.advance(60_000).unwrap();
        assert_eq!(causes(&rig), ["WAKE-MISSED store.changed"]);
        let text = lines(&rig).remove(0);
        for part in [
            "WAKE-MISSED store.changed:",
            "up to rev 9",
            "a (2), b (1), c (4)",
            "store_changed.rs",
        ] {
            assert!(text.contains(part), "{part} missing from {text}");
        }
        rig.deliver(stream, found("d", 1, 11, true)).unwrap();
        rig.advance(60_000).unwrap();
        assert_eq!(causes(&rig), ["WAKE-MISSED store.changed"]);
    }

    #[test_id(t4rqezv)]
    #[test]
    fn rows_whose_reads_missed_page_once_each_in_one_line_per_minute() {
        let mut rig = rig();
        let stream = WakeAudit::boot().1;
        rig.deliver(stream, found("b", 2, 8, false)).unwrap();
        rig.deliver(stream, found("a", 1, 8, false)).unwrap();
        rig.advance(60_000).unwrap();
        assert_eq!(causes(&rig), ["WAKE-MISSED reads"]);
        let text = lines(&rig).remove(0);
        for part in [
            "WAKE-MISSED reads:",
            "rev 8",
            "a (1; reads lifecycle/, readiness/), b (2; reads lifecycle/, readiness/)",
            "tasks*.rs",
        ] {
            assert!(text.contains(part), "{part} missing from {text}");
        }
        rig.deliver(stream, found("a", 2, 9, false)).unwrap();
        rig.deliver(stream, found("b", 3, 9, false)).unwrap();
        rig.advance(60_000).unwrap();
        assert_eq!(lines(&rig).len(), 1, "named rows are not named again");
        rig.deliver(stream, found("c", 1, 10, false)).unwrap();
        rig.advance(60_000).unwrap();
        assert_eq!(causes(&rig), ["WAKE-MISSED reads", "WAKE-MISSED reads"]);
        assert!(!lines(&rig)[1].contains("a ("));
    }

    #[test_id(tq8c2dv)]
    #[test]
    fn the_reads_line_names_the_prefixes_that_changed() {
        let mut rig = rig();
        let stream = WakeAudit::boot().1;
        let f = SweepFound {
            task: "a".into(),
            count: 1,
            rev: 8,
            reads: vec!["lifecycle/".into()],
            lost: false,
            changed: vec!["edges/".into(), "planning/".into()],
        };
        rig.deliver(
            stream,
            EventKind::new(WAKE_SWEEP_FOUND, &serde_json::to_string(&f).unwrap()),
        )
        .unwrap();
        rig.advance(60_000).unwrap();
        let text = lines(&rig).remove(0);
        assert!(
            text.contains("changed prefixes: edges/, planning/."),
            "{text}"
        );
    }

    #[test_id(t60s0qn)]
    #[test]
    fn one_of_each_cause_in_a_minute_is_two_lines() {
        let mut rig = rig();
        let stream = WakeAudit::boot().1;
        rig.deliver(stream, found("a", 1, 5, true)).unwrap();
        rig.deliver(stream, found("b", 1, 5, false)).unwrap();
        rig.advance(60_000).unwrap();
        assert_eq!(
            causes(&rig),
            ["WAKE-MISSED store.changed", "WAKE-MISSED reads"]
        );
    }

    #[test_id(tgp7vpe)]
    #[test]
    fn an_hour_of_ticks_with_no_finding_requests_nothing() {
        let mut rig = rig();
        let stream = WakeAudit::boot().1;
        rig.advance(3_600_000).unwrap();
        assert_eq!(asked_but_reads(&rig), 0);
        rig.deliver(stream, found("a", 1, 5, true)).unwrap();
        rig.advance(60_000).unwrap();
        assert_eq!(
            lines(&rig).len(),
            1,
            "the same tick pages when there is a finding"
        );
    }

    #[test_id(tn3wq7a)]
    #[test]
    fn a_restart_pages_the_same_cause_again_and_the_boot_tick_arms_the_next_tick() {
        let mut rig = rig();
        let (_, stream, boot) = WakeAudit::boot();
        assert_eq!(rig.engine().next_timer_at(), Some(60_000));
        rig.deliver(stream, found("a", 1, 5, true)).unwrap();
        rig.advance(60_000).unwrap();
        rig.reopen(
            WakeAudit {
                interval_ms: 60_000,
            }
            .registration(),
        )
        .unwrap();
        rig.tick(stream, boot).unwrap();
        rig.deliver(stream, found("a", 2, 6, true)).unwrap();
        rig.advance(60_000).unwrap();
        assert_eq!(
            causes(&rig),
            ["WAKE-MISSED store.changed", "WAKE-MISSED store.changed"]
        );
    }

    #[test_id(tas5x2m)]
    #[test]
    fn a_missed_wake_publishes_one_event() {
        let mut rig = rig();
        rig.deliver(WakeAudit::boot().1, found("a", 1, 5, true))
            .unwrap();
        rig.advance(60_000).unwrap();
        let [change] = &watch_topics::asked(&rig)[..] else {
            panic!("one publish")
        };
        let event = change.event.as_ref().expect("an event");
        assert_eq!(
            (change.prefix.as_str(), change.set.len()),
            (&*format!("watch/{NAME}"), 0)
        );
        assert!(
            event.text.starts_with("WAKE-MISSED store.changed:"),
            "{event:?}"
        );
    }

    #[test_id(t4nqqgi)]
    #[test]
    fn a_first_finding_is_said_at_the_finding_plus_the_interval_and_not_before() {
        let mut rig = crate::watchers::due_rig(
            WakeAudit {
                interval_ms: 60_000,
            }
            .registration(),
            60_000,
        );
        let (_, stream, boot) = WakeAudit::boot();
        rig.tick(stream, boot).unwrap();
        rig.advance(3_600_000).unwrap();
        rig.deliver(stream, found("a", 1, 5, true)).unwrap();
        rig.advance(59_999).unwrap();
        assert!(lines(&rig).is_empty(), "not before the interval");
        rig.advance(1).unwrap();
        assert_eq!(causes(&rig), ["WAKE-MISSED store.changed"]);
    }

    fn read(sets: &[(&str, &[&str])]) -> BTreeMap<String, Vec<String>> {
        sets.iter()
            .map(|(t, p)| (t.to_string(), p.iter().map(|p| p.to_string()).collect()))
            .collect()
    }

    fn rows(task: &str) -> Option<Vec<&'static str>> {
        match task {
            "t" => Some(vec!["planning/"]),
            "w" => Some(vec!["lifecycle/", "planning/"]),
            _ => None,
        }
    }

    fn rig_reading(body: &str) -> TaskRig {
        rig_answering(&std::sync::Arc::new(std::sync::Mutex::new(
            body.to_string(),
        )))
    }

    fn rig_answering(body: &std::sync::Arc<std::sync::Mutex<String>>) -> TaskRig {
        let body = body.clone();
        let mut rig = TaskRig::new(
            1,
            WakeAudit {
                interval_ms: 60_000,
            }
            .registration(),
        )
        .unwrap()
        .double(READS, move |_| Ok(body.lock().unwrap().clone()));
        let (_, stream, boot) = WakeAudit::boot();
        rig.tick(stream, boot).unwrap();
        rig.run_until_idle().unwrap();
        rig
    }

    #[test_id(tm9d4ka)]
    #[test]
    fn a_prefix_a_task_read_that_its_row_does_not_declare_is_found_and_a_declared_one_is_not() {
        let found = undeclared(
            &read(&[
                ("t", &["lifecycle/"]),
                ("w", &["lifecycle/sp-"]),
                ("x", &["mends/"]),
            ]),
            rows,
        );
        assert_eq!(
            found,
            [Undeclared {
                task: "t".into(),
                prefix: "lifecycle/".into()
            }],
            "x is no row; w declares what it read"
        );
        assert!(undeclared(&read(&[("t", &["planning/"])]), rows).is_empty());
        assert!(
            undeclared(&read(&[("t", &["planning/"])]), |_| None).is_empty(),
            "a row whose reads no prefix states is not held to a list"
        );
    }

    fn pairs(n: usize) -> String {
        serde_json::to_string(
            &(0..n)
                .map(|i| Undeclared {
                    task: format!("task{i:04}"),
                    prefix: "lifecycle/".into(),
                })
                .collect::<Vec<_>>(),
        )
        .unwrap()
    }

    fn changes(rig: &TaskRig) -> Vec<watch_topics::Change> {
        watch_topics::asked(rig)
    }

    #[test_id(tr2wb6h)]
    #[test]
    fn undeclared_pairs_are_one_retained_condition_that_changes_with_the_count_and_clears_when_none_remain(
    ) {
        let answer = std::sync::Arc::new(std::sync::Mutex::new(pairs(30)));
        let mut rig = rig_answering(&answer);
        let all = changes(&rig);
        let [change] = &all[..] else {
            panic!("one publish: {all:?}")
        };
        assert!(
            change.event.is_none() && change.clear.is_empty(),
            "{change:?}"
        );
        assert_eq!(
            (
                change.prefix.as_str(),
                change.set.keys().map(String::as_str).collect::<Vec<_>>()
            ),
            ("watch/wake-audit", vec!["reads"])
        );
        let text = &change.set["reads"].text;
        assert!(text.starts_with("WAKE-MISSED reads: 30"), "{text}");
        assert!(
            text.contains("task0000 lifecycle/") && text.contains("tasks*.rs"),
            "{text}"
        );
        assert!(
            text.contains("as a wake when the row decides from it")
                && text.contains("as a look when the row reads it only while carrying out an act"),
            "{text}"
        );
        let (_, stream, boot) = WakeAudit::boot();
        rig.tick(stream, boot.clone()).unwrap();
        rig.run_until_idle().unwrap();
        assert_eq!(changes(&rig).len(), 1, "the same answer says nothing");

        *answer.lock().unwrap() = pairs(31);
        rig.tick(stream, boot.clone()).unwrap();
        rig.run_until_idle().unwrap();
        let all = changes(&rig);
        assert_eq!(all.len(), 2, "{all:?}");
        assert!(all[1].set["reads"]
            .text
            .starts_with("WAKE-MISSED reads: 31"));

        *answer.lock().unwrap() = "[]".into();
        rig.tick(stream, boot).unwrap();
        rig.run_until_idle().unwrap();
        let all = changes(&rig);
        assert_eq!(
            (all.len(), all[2].clear.as_slice()),
            (3, ["reads".to_string()].as_slice())
        );
    }

    #[test_id(tf2vhk8)]
    #[test]
    fn a_thousand_undeclared_pairs_are_one_condition_inside_the_change_bound_ending_in_a_count() {
        let rig = rig_reading(&pairs(1000));
        let all = changes(&rig);
        let [change] = &all[..] else {
            panic!("one publish")
        };
        assert!(serde_json::to_string(change).unwrap().len() < watch_topics::CHANGE_BYTES);
        let text = &change.set["reads"].text;
        assert!(
            text.starts_with("WAKE-MISSED reads: 1000")
                && text.contains(" … and ")
                && text.ends_with(" more"),
            "{text}"
        );
    }

    fn pair_set(names: &[&str]) -> String {
        serde_json::to_string(
            &names
                .iter()
                .map(|n| Undeclared {
                    task: n.to_string(),
                    prefix: "lifecycle/".into(),
                })
                .collect::<Vec<_>>(),
        )
        .unwrap()
    }

    #[test_id(tfjykpb)]
    #[test]
    fn a_standing_undeclared_condition_publishes_when_a_new_pair_enters_or_it_clears_and_not_when_pairs_leave(
    ) {
        let answer = std::sync::Arc::new(std::sync::Mutex::new(pair_set(&["a"])));
        let mut rig = rig_answering(&answer);
        let (_, stream, boot) = WakeAudit::boot();
        let answer_with = |rig: &mut TaskRig, body: String| {
            *answer.lock().unwrap() = body;
            rig.tick(stream, boot.clone()).unwrap();
            rig.run_until_idle().unwrap();
            changes(rig).len()
        };
        assert_eq!(answer_with(&mut rig, pair_set(&["a", "b", "c"])), 2);
        assert_eq!(answer_with(&mut rig, pair_set(&["a", "b", "c", "d"])), 3);
        assert_eq!(
            answer_with(&mut rig, pair_set(&["b", "d"])),
            3,
            "pairs leaving move nothing"
        );
        assert_eq!(answer_with(&mut rig, "[]".into()), 4);
        assert_eq!(answer_with(&mut rig, pair_set(&["x"])), 5);
        assert_eq!(answer_with(&mut rig, pair_set(&["x", "y"])), 6);
        let all = changes(&rig);
        assert!(all[5].set["reads"].text.contains("y lifecycle/"), "{all:?}");
        assert_eq!(
            answer_with(&mut rig, pair_set(&["x", "y"])),
            6,
            "the identical answer says nothing"
        );
    }

    #[test_id(tq5nv0x)]
    #[test]
    fn a_read_that_finds_nothing_undeclared_publishes_nothing() {
        let rig = rig_reading("[]");
        assert!(lines(&rig).is_empty());
    }

    #[test_id(toquit3)]
    #[test]
    fn a_restart_publishes_the_undeclared_condition_only_when_its_pairs_changed_or_it_cleared() {
        let answer = std::sync::Arc::new(std::sync::Mutex::new(pair_set(&["a", "b", "c"])));
        let mut rig = rig_answering(&answer);
        let first = changes(&rig).remove(0);
        let (_, stream, boot) = WakeAudit::boot();
        rig.reopen(
            WakeAudit {
                interval_ms: 60_000,
            }
            .registration(),
        )
        .unwrap();
        rig.tick(stream, boot.clone()).unwrap();
        assert_eq!(
            changes(&rig).len(),
            1,
            "the same pairs after a restart say nothing"
        );
        let asked = rig
            .requested()
            .iter()
            .rev()
            .find(|q| q.name == READS)
            .unwrap();
        assert_eq!(
            asked.input,
            watch_topics::carried(NAME, &first.set),
            "the read carries what the broker is to hold"
        );

        *answer.lock().unwrap() = pair_set(&["a", "b", "c", "d"]);
        rig.tick(stream, boot.clone()).unwrap();
        let all = changes(&rig);
        assert_eq!(all.len(), 2, "{all:?}");
        assert!(all[1].set["reads"].text.contains("d lifecycle/"), "{all:?}");

        rig.reopen(
            WakeAudit {
                interval_ms: 60_000,
            }
            .registration(),
        )
        .unwrap();
        *answer.lock().unwrap() = "[]".into();
        rig.tick(stream, boot).unwrap();
        let all = changes(&rig);
        assert_eq!(
            (all.len(), all[2].clear.as_slice()),
            (3, ["reads".to_string()].as_slice())
        );
    }
}
