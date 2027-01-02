//! The causes a run delivers: each task's declared units and forge kinds, delivered at the message
//! boundary, the topics nothing in the world publishes, and the account of which tasks a declared
//! cause began a turn for.

use std::collections::{BTreeMap, BTreeSet};

use runtime::firings::CauseKind;
use runtime::wide::{MemSink, Value};
use runtime::{EventKind, ForgeChanged, Wake};

use crate::messages;

/// A task as the engine was given it: its name and the wake it declares.
#[derive(Clone, Debug)]
pub struct Declared {
    pub name: String,
    pub wake: Wake,
    pub effects: Vec<&'static str>,
    pub refused: Option<String>,
}

/// One delivery: the id of its submission, its stream and the event.
pub type Delivery = (String, String, EventKind);

impl Declared {
    pub fn of(regs: &[runtime::Registration]) -> Vec<Declared> {
        regs.iter()
            .filter(|r| !r.check)
            .map(|r| Declared {
                name: r.name.clone(),
                wake: r.wake.clone().unwrap_or_default(),
                effects: r.effects.clone(),
                refused: r.refused.clone(),
            })
            .collect()
    }

    /// The kinds of cause the task declares; a run that began a turn by another kind did not give it one.
    pub fn kinds(&self) -> BTreeSet<CauseKind> {
        let w = &self.wake;
        let mut kinds = BTreeSet::new();
        let mut when = |declared: bool, of: &[CauseKind]| {
            if declared {
                kinds.extend(of.iter().copied());
            }
        };
        when(!w.reads.is_empty(), &[CauseKind::Store, CauseKind::Sweep]);
        when(!w.files.is_empty(), &[CauseKind::File]);
        when(!w.units.is_empty(), &[CauseKind::Unit]);
        when(!w.forge.is_empty(), &[CauseKind::Forge]);
        when(!w.topics.is_empty(), &[CauseKind::Topic, CauseKind::Unit]);
        when(
            w.period_ms.is_some(),
            &[CauseKind::Period, CauseKind::Timer],
        );
        when(w.backstop_ms.is_some(), &[CauseKind::Backstop]);
        kinds
    }
}

/// A topic a filter selects: each wildcard level named, a trailing `#` dropped.
fn topic_of(filter: &str) -> String {
    let levels: Vec<&str> = filter.split('/').filter(|l| *l != "#").collect();
    levels
        .iter()
        .map(|l| if *l == "+" { "any" } else { l })
        .collect::<Vec<_>>()
        .join("/")
}

/// Every message the tasks' units and forge kinds declare, once each: a unit's end, a forge
/// delivery of a repository.
pub fn deliveries(tasks: &[Declared], repository: &str) -> Vec<Delivery> {
    let mut bodies: BTreeSet<(&'static str, String)> = BTreeSet::new();
    let mut put = |stream: &'static str, kind: EventKind| {
        bodies.insert((stream, kind.body));
    };
    for t in tasks {
        for unit in &t.wake.units {
            let unit = unit.replace('*', "any");
            put(
                runtime::TOPIC_STREAM,
                runtime::units::scripted_end(&unit, "failed"),
            );
        }
        for kind in &t.wake.forge {
            put(
                runtime::FORGE_STREAM,
                ForgeChanged {
                    repository: repository.into(),
                    kind: *kind,
                    number: None,
                    action: None,
                    made_ms: None,
                }
                .kind(),
            );
        }
    }
    bodies
        .into_iter()
        .enumerate()
        .map(|(i, (stream, body))| {
            let kind = if stream == runtime::TOPIC_STREAM {
                EventKind::new(runtime::TOPIC_CHANGED, &body)
            } else {
                EventKind::new(runtime::FORGE_CHANGED, &body)
            };
            (format!("declared/{i}"), stream.to_string(), kind)
        })
        .collect()
}

/// A topic for each declared filter the world publishes nothing under, once each. A unit's end is
/// the unit's to say.
pub fn unpublished(tasks: &[Declared]) -> Vec<String> {
    tasks
        .iter()
        .flat_map(|t| &t.wake.topics)
        .filter(|f| !messages::publishes(f))
        .map(|f| topic_of(f))
        .filter(|topic| spira_pub::units::unit_of(topic).is_none())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// The causes each task's turns began from, by task, read from the engine's run records.
pub fn turns(sink: &MemSink) -> BTreeMap<String, BTreeSet<CauseKind>> {
    let mut by_task: BTreeMap<String, BTreeSet<CauseKind>> = BTreeMap::new();
    for r in sink.records() {
        if r.get("unit") != Some(&Value::Str(runtime::engine::RUN_UNIT.into())) {
            continue;
        }
        let (Some(Value::Str(task)), Some(Value::Str(cause))) = (r.get("task"), r.get("cause"))
        else {
            continue;
        };
        if let Some(kind) = CauseKind::ALL.into_iter().find(|k| k.as_str() == cause) {
            by_task.entry(task.clone()).or_default().insert(kind);
        }
    }
    by_task
}

/// Why each task that no declared cause began a turn for took none, by task.
pub fn idle(tasks: &[Declared], turns: &BTreeMap<String, BTreeSet<CauseKind>>) -> Vec<String> {
    tasks
        .iter()
        .filter_map(|t| {
            let declared = t.kinds();
            let declared = if declared.is_empty() && t.refused.is_none() {
                BTreeSet::from([CauseKind::Boot])
            } else {
                declared
            };
            let began: Vec<&str> = turns
                .get(&t.name)
                .into_iter()
                .flatten()
                .filter(|k| declared.contains(k))
                .map(|k| k.as_str())
                .collect();
            if !began.is_empty() {
                return None;
            }
            let why = match (&t.refused, declared.is_empty()) {
                (Some(why), _) => format!("refused: {why}"),
                (None, true) => format!(
                    "declares no cause; it ran from {:?}",
                    turns
                        .get(&t.name)
                        .into_iter()
                        .flatten()
                        .map(|k| k.as_str())
                        .collect::<Vec<_>>()
                ),
                (None, false) => format!(
                    "none of its declared causes ({}) began a turn; it ran from {:?}",
                    declared
                        .iter()
                        .map(|k| k.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                    turns
                        .get(&t.name)
                        .into_iter()
                        .flatten()
                        .map(|k| k.as_str())
                        .collect::<Vec<_>>()
                ),
            };
            Some(format!("{}: {why}", t.name))
        })
        .collect()
}

/// How long past the run the tasks that no cause has begun a turn for, and whose declared causes
/// are all of time, still wait for their first: the longest of their periods and backstops.
pub fn timed_wait_ms(tasks: &[Declared], turns: &BTreeMap<String, BTreeSet<CauseKind>>) -> u64 {
    let timed = BTreeSet::from([CauseKind::Period, CauseKind::Timer, CauseKind::Backstop]);
    let idle: BTreeSet<String> = idle(tasks, turns)
        .iter()
        .filter_map(|line| line.split(':').next().map(str::to_string))
        .collect();
    tasks
        .iter()
        .filter(|t| idle.contains(&t.name) && t.refused.is_none())
        .filter(|t| !t.kinds().is_empty() && t.kinds().is_subset(&timed))
        .map(|t| {
            t.wake
                .period_ms
                .into_iter()
                .chain(t.wake.backstop_ms)
                .max()
                .unwrap_or(0)
        })
        .max()
        .unwrap_or(0)
}

/// Each request answered with no default of its own, with the tasks that declare it as an effect.
pub fn named_requests(tasks: &[Declared], requests: &[(String, String)]) -> Vec<String> {
    requests
        .iter()
        .map(|(program, fact)| {
            let by = format!("{program}.{fact}");
            let askers: Vec<&str> = tasks
                .iter()
                .filter(|t| t.effects.iter().any(|e| *e == fact || *e == by))
                .map(|t| t.name.as_str())
                .collect();
            format!("{} asked {program} {fact}", askers.join(", "))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declared(name: &str, wake: Wake) -> Declared {
        Declared {
            name: name.into(),
            wake,
            effects: vec!["worker.act"],
            refused: None,
        }
    }

    fn topic_task() -> Declared {
        declared(
            "heard",
            Wake {
                topics: vec!["a/+/b".into()],
                ..Wake::default()
            },
        )
    }

    fn turns_of(kinds: &[CauseKind]) -> BTreeMap<String, BTreeSet<CauseKind>> {
        BTreeMap::from([("heard".to_string(), kinds.iter().copied().collect())])
    }

    #[test_id(tzf5y15)]
    #[test]
    fn a_turn_begun_by_a_cause_the_task_does_not_declare_is_no_turn_of_its_own() {
        let tasks = [topic_task()];
        assert!(idle(&tasks, &turns_of(&[CauseKind::Topic])).is_empty());
        for undeclared in [CauseKind::Event, CauseKind::Boot, CauseKind::File] {
            let named = idle(&tasks, &turns_of(&[undeclared]));
            assert!(
                named.len() == 1 && named[0].starts_with("heard:"),
                "{named:?}"
            );
        }
        assert_eq!(idle(&tasks, &BTreeMap::new()).len(), 1);
    }

    #[test_id(t4l6of2)]
    #[test]
    fn a_task_declaring_no_cause_is_given_its_boot_turn_and_a_refused_one_is_named() {
        let bare = declared("bare", Wake::default());
        let turns = BTreeMap::from([("bare".to_string(), BTreeSet::from([CauseKind::Boot]))]);
        assert!(idle(std::slice::from_ref(&bare), &turns).is_empty());
        let refused = Declared {
            refused: Some("a key is missing".into()),
            ..bare
        };
        let named = idle(&[refused], &turns);
        assert!(named[0].contains("refused: a key is missing"), "{named:?}");
    }

    #[test_id(t9r1mpp)]
    #[test]
    fn each_declared_unit_and_forge_kind_is_delivered_once_and_no_topic_message_is_made_up() {
        let both = declared(
            "both",
            Wake {
                topics: vec!["a/+/b".into(), "unit/+/ran".into(), "bead/+/state".into()],
                units: vec!["spira-*.service".into()],
                forge: vec![runtime::ForgeKind::Push],
                ..Wake::default()
            },
        );
        let tasks = [topic_task(), both.clone(), both];
        let sent = deliveries(&tasks, "repo");
        let bodies: Vec<&str> = sent.iter().map(|(_, _, k)| k.body.as_str()).collect();
        assert_eq!(bodies.len(), 2, "{bodies:?}");
        assert!(
            bodies.iter().any(|b| b.contains("spira-any.service")),
            "{bodies:?}"
        );
        assert!(bodies.iter().any(|b| b.contains("\"push\"")), "{bodies:?}");
        assert_eq!(unpublished(&tasks), ["a/any/b"]);
    }

    #[test_id(tkviym9)]
    #[test]
    fn a_request_answered_without_a_default_names_the_tasks_that_declare_it() {
        let tasks = [topic_task(), declared("other", Wake::default())];
        let named = named_requests(&tasks, &[("w".into(), "worker.act".into())]);
        assert_eq!(named, ["heard, other asked w worker.act"]);
    }
}
