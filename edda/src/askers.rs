//! What the askers kept of their store calls, `<run>/*.asks`: the session door's lines, which
//! make the asked and answered entries of a `work` call, and the scheduler's, which say what
//! the store made of an effect. The store's own side is its `because`.

use crate::entry::{about_of, Class, Entry, STORE};
use crate::scheduler;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

pub const WORK: &str = "work:";

/// The entry id a store change's `because` names: a `work` call's own id, or the scheduler
/// event a step asked under.
pub fn entry_of(because: &str) -> String {
    if because.starts_with(WORK) {
        because.to_string()
    } else {
        scheduler::entry_id(because)
    }
}

/// The scheduler event ids a store change names as what asked.
pub fn requests(because: impl IntoIterator<Item = String>) -> Vec<String> {
    because
        .into_iter()
        .filter(|b| !b.starts_with(WORK))
        .collect()
}

#[derive(Default)]
struct Call {
    asked: Option<Value>,
    answered: Option<Value>,
}

/// The entries of the `work` calls one file holds, and what the scheduler was answered by
/// outcome event id. A call sent again under its id is one call: its first ask, its last answer.
pub struct Read {
    pub entries: Vec<Entry>,
    pub effects: HashMap<String, (Vec<u64>, u64)>,
}

pub fn read(text: &str) -> Read {
    let mut calls: BTreeMap<String, Call> = BTreeMap::new();
    let mut effects = HashMap::new();
    for line in text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
    {
        if let Some(key) = line["of"].as_str() {
            let revs = revs_of(&line);
            effects.insert(
                scheduler::outcome_of(key),
                (revs, line["seen"].as_u64().unwrap_or(0)),
            );
            continue;
        }
        let Some(id) = line["id"].as_str() else {
            continue;
        };
        let call = calls.entry(id.to_string()).or_default();
        match line["kind"].as_str() {
            Some("asked") => {
                call.asked.get_or_insert(line);
            }
            Some("answered") => call.answered = Some(line),
            _ => {}
        }
    }
    let mut entries = Vec::new();
    for (id, call) in calls {
        let Some(line) = call.asked.as_ref().or(call.answered.as_ref()) else {
            continue;
        };
        let item = line["item"].as_str().unwrap_or("").to_string();
        let who = format!("{} on {item}", line["who"].as_str().unwrap_or("session"));
        let verb = line["verb"].as_str().unwrap_or("").to_string();
        let entry = |class, n, because: Vec<String>, seen, line: &Value, what| Entry {
            id: if n == 0 {
                id.clone()
            } else {
                format!("{id}/answered")
            },
            class,
            because,
            seen,
            at: line["at"].as_u64(),
            who: who.clone(),
            about: about_of([item.clone()]),
            what,
            writer: id.clone(),
            n,
        };
        if let Some(asked) = &call.asked {
            entries.push(entry(
                Class::Asked,
                0,
                Vec::new(),
                None,
                asked,
                json!({"kind": "work", "verb": verb}),
            ));
        }
        if let Some(answered) = &call.answered {
            let revs = revs_of(answered);
            let mut because: Vec<String> = call.asked.iter().map(|_| id.clone()).collect();
            because.extend(revs.iter().map(|r| format!("{STORE}:{r}")));
            entries.push(entry(
                Class::Answered,
                1,
                because,
                answered["seen"].as_u64(),
                answered,
                json!({
                    "kind": "work.answered", "verb": verb, "code": answered["code"],
                    "revs": revs,
                    "refused": answered["code"].as_i64().is_some_and(|c| c != 0),
                }),
            ));
        }
    }
    Read { entries, effects }
}

fn revs_of(line: &Value) -> Vec<u64> {
    line["revs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .collect()
}

/// Tells each scheduler outcome what the store made of its effect: the numbers, and the
/// highest the step had reached.
pub fn answer_effects(entries: &mut [Entry], effects: &HashMap<String, (Vec<u64>, u64)>) {
    for e in entries.iter_mut().filter(|e| e.class == Class::Answered) {
        let Some((revs, seen)) = e.what["event_id"].as_str().and_then(|id| effects.get(id)) else {
            continue;
        };
        e.seen = Some(*seen);
        e.because
            .extend(revs.iter().map(|r| format!("{STORE}:{r}")));
        e.what["revs"] = json!(revs);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    fn lines(l: &[Value]) -> String {
        l.iter().map(|l| format!("{l}\n")).collect()
    }

    #[test_id(t6h3dqs)]
    #[test]
    fn a_call_sent_again_is_one_ask_and_one_answer_naming_what_the_store_made() {
        let asked = json!({"id": "work:c1", "kind": "asked", "at": 5, "who": "builder", "item": "it-1", "verb": "submit"});
        let answered = json!({"id": "work:c1", "kind": "answered", "at": 9, "who": "builder", "item": "it-1", "verb": "submit", "code": 0, "revs": [7, 8], "seen": 8});
        let got = read(&lines(&[asked.clone(), asked, answered.clone(), answered]));
        let ids: Vec<&str> = got.entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["work:c1", "work:c1/answered"]);
        let a = &got.entries[1];
        assert_eq!(a.because, ["work:c1", "store:7", "store:8"]);
        assert_eq!(a.seen, Some(8));
        assert_eq!(
            (a.class, a.writer.as_str(), a.n),
            (Class::Answered, "work:c1", 1)
        );
        assert_eq!(got.entries[0].who, "builder on it-1");
    }

    #[test_id(tn1b5vx)]
    #[test]
    fn a_refused_call_says_so_and_names_none_and_a_lost_reply_is_an_ask_alone() {
        let text = lines(&[
            json!({"id": "work:r", "kind": "asked", "at": 1, "who": "b", "item": "it-1", "verb": "done"}),
            json!({"id": "work:r", "kind": "answered", "at": 2, "who": "b", "item": "it-1", "verb": "done", "code": 3, "revs": [], "seen": 40}),
            json!({"id": "work:lost", "kind": "asked", "at": 3, "who": "b", "item": "it-1", "verb": "note"}),
        ]);
        let got = read(&text).entries;
        let ids: Vec<&str> = got.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["work:lost", "work:r", "work:r/answered"]);
        assert_eq!(got[0].class, Class::Asked);
        assert_eq!(got[2].what["refused"], true);
        assert_eq!(got[2].what["revs"], json!([]));
        assert_eq!(got[2].because, ["work:r"]);
    }

    #[test_id(tq4w9ce)]
    #[test]
    fn an_effects_outcome_names_the_changes_the_scheduler_was_told_it_made() {
        let key = "local/watch.x/x.tick/17/4/t/1";
        let got = read(&lines(&[
            json!({"of": key, "at": 1, "revs": [3, 4], "seen": 4}),
        ]));
        let mut outcome = Entry {
            id: "sched:17/4#0".into(),
            class: Class::Answered,
            because: vec![scheduler::entry_id(key)],
            seen: None,
            at: None,
            who: "scheduler".into(),
            about: vec![],
            what: json!({"kind": "effect.succeeded", "event_id": scheduler::outcome_of(key)}),
            writer: "sched:17/4#0".into(),
            n: 0,
        };
        let mut other = outcome.clone();
        other.what = json!({"kind": "effect.succeeded", "event_id": "elsewhere"});
        let mut all = [outcome.clone(), other];
        answer_effects(&mut all, &got.effects);
        outcome.because.extend(["store:3".into(), "store:4".into()]);
        assert_eq!(all[0].because, outcome.because);
        assert_eq!(all[0].seen, Some(4));
        assert_eq!(all[0].what["revs"], json!([3, 4]));
        assert_eq!((all[1].seen, all[1].because.len()), (None, 1));
        assert_eq!(entry_of("work:c1"), "work:c1");
        assert_eq!(entry_of(key), scheduler::entry_id(key));
        assert_eq!(requests(["work:c1".into(), key.into()]), [key]);
    }
}
