// The open pull-request topics an observe hands the scheduler's publisher: the observe runs in the
// program, so the service's effects hand them over before sending it.

use std::sync::{Arc, Mutex};

use runtime::host::EffectRunner;
use runtime::programs::{Message, Programs, Reply};
use runtime::EffectSpec;
use spira_runtime::Effects;

/// Runs every effect, answering `{}`.
struct Runs;

impl Programs for Runs {
    fn names(&self) -> Vec<String> {
        vec![super::WORKER.into()]
    }

    fn runs(&self, _: &str, _: &str) -> bool {
        true
    }

    fn ask(&self, _: &Message) -> Reply {
        Reply::Answered("{}".into())
    }
}

/// The publishers the service's effects asked the broker for, by source name.
fn dialed(name: &str, input: &str) -> Vec<String> {
    let asked = Arc::new(Mutex::new(vec![]));
    let dial = {
        let asked = asked.clone();
        runtime_host::dial::Dial::new(move |source| {
            asked.lock().unwrap().push(source.to_string());
            Err(spira_pub::PubError::Config("no broker here".into()))
        })
    };
    let e = Effects {
        programs: Some(Arc::new(Runs)),
        pr_topics: runtime_host::pr_topics::PrPublishers::dialing(dial),
        ..Effects::default()
    };
    e.run("k", &EffectSpec::keyed(name, "k", input, 1_000))
        .unwrap();
    let said = asked.lock().unwrap().clone();
    said
}

#[test_id(tbl4zey)]
#[test]
fn an_observe_the_program_runs_hands_the_topics_it_tracks_to_the_publisher_and_no_other_effect_does(
) {
    let tracked = r#"{"repos":{},"read":true,"tracked":{"pr/r/9":{"state":"OPENED"}}}"#;
    assert_eq!(
        dialed(tasks_landing::publish::OBSERVE, tracked),
        [runtime_host::pr_topics::SOURCE]
    );
    assert_eq!(
        dialed(tasks_landing::queue_step::OBSERVE, tracked),
        [runtime_host::pr_topics::SOURCE]
    );
    assert!(dialed(tasks_landing::publish::SETTLE, tracked).is_empty());
    assert!(dialed(tasks_landing::publish::OBSERVE, r#"{"repos":{}}"#).is_empty());
}
