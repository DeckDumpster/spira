//! Where the scheduler gets the facts a decider declared.

use decider::{Ask, Facts};

pub trait FactSource: Send + Sync {
    /// What `task` declared it decides from, as the store holds it now. The scheduler calls it
    /// under the task's name, so the store records the read as that task's.
    fn fetch(&self, task: &str, asks: &[Ask]) -> Result<Facts, String>;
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
