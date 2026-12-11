//! Where the scheduler gets the facts a decider declared.

use std::collections::BTreeMap;

use decider::{Arg, Ask, Facts};

pub trait FactSource: Send + Sync {
    /// What `task` declared it decides from, as the store holds it now. The scheduler calls it
    /// under the task's name, so the store records the read as that task's.
    fn fetch(&self, task: &str, asks: &[Ask]) -> Result<Facts, String>;
}

/// What the scheduler settles before the source is asked: the asks the source answers, with each
/// argument taken from the task's carry now text, and the carried state of the tasks it asked for.
#[derive(Debug, PartialEq, Eq)]
pub struct Settled {
    pub fetch: Vec<Ask>,
    pub carries: BTreeMap<String, String>,
}

/// Settles `asks` against `own`, the task's carried state as JSON, and `carry_of`, the latest
/// carried state of the task it names.
pub fn settle(
    asks: &[Ask],
    own: Option<&str>,
    carry_of: impl Fn(&str) -> Option<String>,
) -> Result<Settled, String> {
    let mut settled = Settled {
        fetch: vec![],
        carries: BTreeMap::new(),
    };
    for ask in asks {
        match ask {
            Ask::Carry { task } => {
                if let Some(body) = carry_of(task) {
                    settled.carries.insert(task.clone(), body);
                }
            }
            Ask::Read { fact, argv } => {
                let argv = argv
                    .iter()
                    .map(|arg| match arg {
                        Arg::Text(t) => Ok(Arg::Text(t.clone())),
                        Arg::Carried { pointer, initially } => {
                            carried_text(fact, own, pointer, initially).map(Arg::Text)
                        }
                        Arg::Ids(picks) => Ok(Arg::Ids(picks.clone())),
                    })
                    .collect::<Result<_, _>>()?;
                settled.fetch.push(Ask::Read {
                    fact: fact.clone(),
                    argv,
                });
            }
            other => settled.fetch.push(other.clone()),
        }
    }
    Ok(settled)
}

fn carried_text(
    fact: &str,
    own: Option<&str>,
    pointer: &str,
    initially: &str,
) -> Result<String, String> {
    let Some(own) = own else {
        return Ok(initially.to_string());
    };
    let carry: serde_json::Value =
        serde_json::from_str(own).map_err(|e| format!("{fact}: the carry is unreadable: {e}"))?;
    match carry.pointer(pointer) {
        Some(serde_json::Value::String(s)) => Ok(s.clone()),
        Some(v @ (serde_json::Value::Number(_) | serde_json::Value::Bool(_))) => Ok(v.to_string()),
        other => Err(format!(
            "{fact}: {pointer} of the carry is {other:?}, not a scalar"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{
        Command, Ctx, Event, EventKind, EventKindTag, Handler, Projection, Registration,
    };
    use crate::taskrig::TaskRig;
    use decider::LiveItem;
    use std::sync::{Arc, Mutex};

    const TICK: EventKindTag = "t.tick";

    struct Reads(Arc<Mutex<Vec<String>>>);

    impl Handler for Reads {
        fn interests(&self) -> &[EventKindTag] {
            &[TICK]
        }

        fn handle(&self, ctx: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
            let seen = match ctx.facts() {
                None => "none".to_string(),
                Some(Ok(f)) => f
                    .live
                    .iter()
                    .map(|i| i.id.clone())
                    .collect::<Vec<_>>()
                    .join(","),
                Some(Err(why)) => format!("err:{why}"),
            };
            self.0.lock().unwrap().push(seen);
            vec![]
        }
    }

    struct Source(
        Mutex<Vec<(String, usize)>>,
        Result<Vec<&'static str>, &'static str>,
    );

    impl FactSource for Source {
        fn fetch(&self, task: &str, asks: &[Ask]) -> Result<Facts, String> {
            self.0.lock().unwrap().push((task.into(), asks.len()));
            self.1.clone().map_err(String::from).map(|ids| Facts {
                live: ids
                    .into_iter()
                    .map(|id| LiveItem {
                        id: id.into(),
                        builder_claims: 1,
                        session_ends: vec![],
                    })
                    .collect(),
                ..Default::default()
            })
        }
    }

    fn turn(declares: &[Ask], source: Option<Arc<Source>>) -> Vec<String> {
        let seen = Arc::new(Mutex::new(vec![]));
        let reg = Registration::new("t", Reads(seen.clone())).with_facts(declares);
        let mut rig = TaskRig::new(1, reg).expect("boots");
        if let Some(source) = source {
            rig = rig.with_facts(source);
        }
        rig.tick("t.stream", EventKind::new(TICK, ""))
            .expect("ticks");
        let seen = seen.lock().unwrap().clone();
        seen
    }

    #[test_id(t37b2p7)]
    #[test]
    fn a_carry_argument_that_is_no_scalar_is_refused_naming_the_read_and_one_before_any_carry_is_its_initial_text(
    ) {
        let read = |own: Option<&str>| {
            settle(
                &[Ask::read(
                    "seq",
                    vec![decider::Arg::carried("/through", "0")],
                )], // not a path: a JSON pointer into the carry
                own,
                |_| None,
            )
        };
        let argv = |settled: Settled| match &settled.fetch[0] {
            Ask::Read { argv, .. } => argv.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(argv(read(None).unwrap()), [decider::Arg::text("0")]);
        assert_eq!(
            argv(read(Some(r#"{"through":7}"#)).unwrap()),
            [decider::Arg::text("7")]
        );
        for own in [r#"{"through":[1]}"#, r#"{"other":1}"#, "garbage"] {
            let why = read(Some(own)).unwrap_err();
            assert!(why.starts_with("seq:"), "{own}: {why}");
        }
    }

    #[test_id(t8j3qpw)]
    #[test]
    fn a_task_that_declared_facts_is_handed_what_the_source_fetched_for_it_by_name() {
        let source = Arc::new(Source(Mutex::new(vec![]), Ok(vec!["sp-a", "sp-b"])));
        assert_eq!(
            turn(&[Ask::LiveLifecycle], Some(source.clone())),
            ["sp-a,sp-b"]
        );
        assert_eq!(*source.0.lock().unwrap(), [("t".to_string(), 1)]);
    }

    #[test_id(tz5m1hn)]
    #[test]
    fn facts_that_could_not_be_fetched_reach_the_task_as_the_reason_and_none_are_fetched_for_a_task_that_declared_none(
    ) {
        let failing = Arc::new(Source(Mutex::new(vec![]), Err("store unavailable")));
        assert_eq!(
            turn(&[Ask::LiveLifecycle], Some(failing)),
            ["err:store unavailable"]
        );
        assert_eq!(turn(&[Ask::LiveLifecycle], None).len(), 1);
        let unused = Arc::new(Source(Mutex::new(vec![]), Ok(vec![])));
        assert_eq!(turn(&[], Some(unused.clone())), ["none"]);
        assert!(unused.0.lock().unwrap().is_empty());
    }
}
