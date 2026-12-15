//! What a task waits on outside the scheduler, which `scheduler status` shows beside its row.

use runtime::engine::Wait;

/// The waits the carried `body` of `task` holds: `None` for a task whose carry holds none.
pub fn of(task: &str, body: &str) -> Option<Vec<Wait>> {
    match task {
        deciders::queue_step::NAME => Some(queue_step(body)),
        _ => None,
    }
}

/// One wait per waiting repository; a body that does not parse is one fault naming why.
fn queue_step(body: &str) -> Vec<Wait> {
    match deciders::queue_step::waits(body) {
        Ok(waits) => waits
            .into_iter()
            .map(|(repo, w)| Wait {
                on: w.on,
                id: w.id,
                pr: w.pr,
                repo: Some(repo),
                since_ms: Some(w.since_ms),
                ends_by: w.ends_by,
            })
            .collect(),
        Err(why) => vec![Wait {
            on: "host".into(),
            id: "carry unreadable".into(),
            pr: None,
            repo: None,
            since_ms: None,
            ends_by: why,
        }],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deciders::queue_step::{Carry, RepoCarry, Waiting};

    fn waiting(id: &str) -> RepoCarry {
        RepoCarry {
            waiting: Some(Waiting {
                on: "forge".into(),
                id: id.into(),
                pr: Some(7),
                owner: "queue.step".into(),
                since_ms: 5,
                ends_by: "a check".into(),
                ..Waiting::default()
            }),
            ..RepoCarry::default()
        }
    }

    #[test_id(tmrymc1)]
    #[test]
    fn each_repository_the_carry_holds_waiting_is_one_wait_named_for_it() {
        let mut carry = Carry::default();
        carry.repos.insert("a".into(), waiting("run-1"));
        carry.repos.insert("b".into(), RepoCarry::default());
        carry.repos.insert("c".into(), waiting("run-2"));
        let body = serde_json::to_string(&carry).unwrap();
        let waits = of(deciders::queue_step::NAME, &body).unwrap();
        let named: Vec<_> = waits
            .iter()
            .map(|w| (w.repo.clone().unwrap(), w.id.clone(), w.pr, w.since_ms))
            .collect();
        assert_eq!(
            named,
            vec![
                ("a".into(), "run-1".into(), Some(7), Some(5)),
                ("c".into(), "run-2".into(), Some(7), Some(5)),
            ]
        );
    }

    #[test_id(t5y54wt)]
    #[test]
    fn a_carry_that_cannot_be_read_is_one_fault_naming_why_and_an_empty_one_waits_on_nothing() {
        let fault = of(deciders::queue_step::NAME, "{not json").unwrap();
        assert_eq!(fault.len(), 1);
        assert_eq!(fault[0].id, "carry unreadable");
        assert!(!fault[0].ends_by.is_empty());
        assert!(of(deciders::queue_step::NAME, "").unwrap().is_empty());
    }

    #[test_id(tp5c7da)]
    #[test]
    fn a_task_other_than_the_queue_step_has_no_waits_here() {
        assert!(of("publish", "{}").is_none());
    }
}
