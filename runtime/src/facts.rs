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

/// The reads `asks` make, for a reason that names what was being fetched.
pub fn names(asks: &[Ask]) -> String {
    asks.iter()
        .map(|ask| match ask {
            Ask::LiveLifecycle => "live lifecycle".to_string(),
            Ask::WikiDirty => "wiki dirty".to_string(),
            Ask::Read { fact, .. } => fact.clone(),
            Ask::Carry { task } => format!("carry of {task}"),
            Ask::Published { fact } => (*fact).to_string(),
        })
        .collect::<Vec<_>>()
        .join(", ")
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
        None | Some(serde_json::Value::Null) => Ok(initially.to_string()),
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
        for own in [r#"{"other":1}"#, r#"{"through":null}"#] {
            assert_eq!(
                argv(read(Some(own)).unwrap()),
                [decider::Arg::text("0")],
                "{own}"
            );
        }
        for own in [r#"{"through":[1]}"#, r#"{"through":{}}"#, "garbage"] {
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

    struct Acts;

    impl Handler for Acts {
        fn interests(&self) -> &[EventKindTag] {
            &[TICK]
        }

        fn handle(&self, _: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
            vec![Command::Emit(EventKind::new("t.done", ""))]
        }
    }

    fn rig_with(
        declares: &[Ask],
        source: Option<Arc<Source>>,
        handler: impl Handler + 'static,
    ) -> TaskRig {
        let reg = Registration::new("t", handler).with_facts(declares);
        let mut rig = TaskRig::new(1, reg).expect("boots");
        if let Some(source) = source {
            rig = rig.with_facts(source);
        }
        rig
    }

    fn tick(rig: &mut TaskRig) {
        rig.tick("t.stream", EventKind::new(TICK, ""))
            .expect("ticks");
        rig.advance(1000).expect("advances");
    }

    fn dispatches(rig: &TaskRig) -> Vec<crate::wide::Fields> {
        rig.wide_records()
            .into_iter()
            .filter(|r| r.get("unit") == Some(&crate::wide::Value::Str("dispatch".into())))
            .collect()
    }

    fn unavailable(rig: &TaskRig) -> Vec<String> {
        dispatches(rig)
            .iter()
            .filter_map(|r| match r.get("facts.unavailable") {
                Some(crate::wide::Value::Str(s)) => Some(s.clone()),
                _ => None,
            })
            .collect()
    }

    #[test_id(tq4v8cn)]
    #[test]
    fn a_turn_whose_source_failed_records_the_task_and_the_fact_it_was_fetching_though_it_ended_ok()
    {
        let failing = Arc::new(Source(Mutex::new(vec![]), Err("store unavailable")));
        let mut rig = rig_with(&[Ask::read("seq", vec![])], Some(failing), Acts);
        tick(&mut rig);
        let rows = dispatches(&rig);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(
            rows[0].get("handler"),
            Some(&crate::wide::Value::Str("t".into()))
        );
        assert_eq!(
            rows[0].get("outcome"),
            Some(&crate::wide::Value::Str("ok".into()))
        );
        assert_eq!(unavailable(&rig), ["seq: store unavailable"]);
    }

    #[test_id(tb9e2wd)]
    #[test]
    fn a_turn_with_no_source_and_a_turn_whose_carry_pointer_does_not_resolve_say_which_read_failed()
    {
        let mut rig = rig_with(&[Ask::LiveLifecycle], None, Acts);
        tick(&mut rig);
        assert_eq!(
            unavailable(&rig),
            ["live lifecycle: the scheduler has no source of facts"]
        );
        let why = settle(
            &[Ask::read("want", vec![decider::Arg::carried("/want", "0")])], // not a path: a JSON pointer into the carry
            Some(r#"{"want":[1]}"#),
            |_| None,
        )
        .unwrap_err();
        assert!(why.contains("want") && why.contains("/want"), "{why}");
    }

    #[test_id(tv5ca5r)]
    #[test]
    fn a_carried_read_whose_field_is_missing_or_null_takes_its_declared_initial_and_other_carries_are_still_refused(
    ) {
        let read = |own: &str| {
            settle(
                &[Ask::read(
                    "want",
                    vec![decider::Arg::carried("/want", "dflt")],
                )], // not a path: a JSON pointer into the carry
                Some(own),
                |_| None,
            )
        };
        for own in [r#"{"other":1}"#, r#"{"want":null}"#] {
            let settled = read(own).unwrap();
            assert_eq!(
                settled.fetch,
                [Ask::read("want", vec![decider::Arg::text("dflt")])],
                "{own}"
            );
        }
        for own in [r#"{"want":[1]}"#, r#"{"want":{}}"#, "garbage"] {
            let why = read(own).unwrap_err();
            assert!(why.starts_with("want:"), "{own}: {why}");
        }
    }

    #[test_id(tw6m3kx)]
    #[test]
    fn status_shows_the_run_of_turns_without_facts_and_the_first_turn_with_facts_clears_it() {
        let source = Arc::new(Source(Mutex::new(vec![]), Err("store unavailable")));
        let mut rig = rig_with(&[Ask::read("seq", vec![])], Some(source), Acts);
        let run = |rig: &TaskRig| rig.engine().status().tasks[0].facts_unavailable.clone();
        assert_eq!(run(&rig), None);
        let mut firsts = vec![];
        for _ in 0..3 {
            tick(&mut rig);
            firsts.push(run(&rig).expect("a run"));
        }
        assert_eq!(firsts[0].turns, 1);
        let last = &firsts[2];
        assert_eq!(last.turns, 3);
        assert_eq!(last.since, firsts[0].since);
        assert!(last.at > last.since, "{last:?}");
        assert_eq!(last.why, "seq: store unavailable");
        let mut ok = rig_with(
            &[Ask::read("seq", vec![])],
            Some(Arc::new(Source(Mutex::new(vec![]), Ok(vec![])))),
            Acts,
        );
        tick(&mut ok);
        assert_eq!(run(&ok), None);
    }

    #[test_id(tn5r7yh)]
    #[test]
    fn a_task_with_facts_or_with_none_declared_writes_no_unavailable_record() {
        let source = Arc::new(Source(Mutex::new(vec![]), Ok(vec![])));
        let mut fetched = rig_with(&[Ask::LiveLifecycle], Some(source), Acts);
        tick(&mut fetched);
        let mut none = rig_with(&[], None, Acts);
        tick(&mut none);
        for rig in [&fetched, &none] {
            assert!(unavailable(rig).is_empty());
            assert_eq!(rig.engine().status().tasks[0].facts_unavailable, None);
        }
    }
}
