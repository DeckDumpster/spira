//! What the sagas of the recorded Agent Client Protocol sessions hold. That the adapter writes
//! them from the recordings is `saga-acp`'s to prove.

use std::collections::BTreeMap;

use saga::{Body, Entry, Outcome, Told2Agent, Why};

const RECORDED: [(&str, &str); 3] = [
    (
        "agy-refused-then-told-why",
        include_str!("../fixtures/acp/agy-refused-then-told-why.saga"),
    ),
    (
        "agy-never-answered",
        include_str!("../fixtures/acp/agy-never-answered.saga"),
    ),
    (
        "codex-refused-then-told-why",
        include_str!("../fixtures/acp/codex-refused-then-told-why.saga"),
    ),
];

fn entries(saga: &str) -> Vec<Entry> {
    saga::entries(saga.as_bytes(), "").expect("a readable saga")
}

#[test_id(tuluw7i)]
#[test]
fn every_call_refusal_and_unanswered_request_is_in_the_saga() {
    for (name, committed) in RECORDED {
        let saga = entries(committed);
        let started: Vec<&str> = saga
            .iter()
            .filter_map(|e| match &e.body {
                Body::CallStarted { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        let ended: BTreeMap<&str, Outcome> = saga
            .iter()
            .filter_map(|e| match &e.body {
                Body::CallEnded { id, outcome, .. } => Some((id.as_str(), *outcome)),
                _ => None,
            })
            .collect();
        let refused = ended.values().filter(|o| **o == Outcome::Refused).count();
        let told = saga.iter().any(|e| {
            matches!(&e.body, Body::FromSpira { kind: Told2Agent::Refusal, text }
                if text.contains("forbidden.txt may not be written"))
        });
        let cancelled = saga.iter().any(|e| {
            matches!(
                e.body,
                Body::TurnEnded {
                    outcome: Outcome::Stopped,
                    why: Why::Cancelled,
                    ..
                }
            )
        });
        if name == "agy-never-answered" {
            let unanswered = started.iter().filter(|id| !ended.contains_key(*id));
            assert_eq!(unanswered.count(), 1, "{name}");
            assert_eq!((refused, told), (0, false), "{name}");
        } else {
            assert_eq!(started.len(), ended.len(), "{name}");
            assert_eq!((refused, told), (1, true), "{name}");
        }
        assert_eq!(cancelled, name.starts_with("codex"), "{name}");
    }
}
