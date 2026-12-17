use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeSet;

pub const STORE: &str = "store";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Class {
    #[serde(rename = "came in")]
    CameIn,
    #[serde(rename = "decided")]
    Decided,
    #[serde(rename = "asked")]
    Asked,
    #[serde(rename = "answered")]
    Answered,
    #[serde(rename = "done")]
    Done,
}

impl Class {
    pub fn word(self) -> &'static str {
        match self {
            Class::CameIn => "came in",
            Class::Decided => "decided",
            Class::Asked => "asked",
            Class::Answered => "answered",
            Class::Done => "done",
        }
    }
}

/// One thing that happened, told by the one who did it. Serialises as the format's eight
/// fields; `writer` and `n` are what `id` is made of. An untold field is empty or null.
#[derive(Clone, Debug, Serialize)]
pub struct Entry {
    pub id: String,
    pub class: Class,
    pub because: Vec<String>,
    pub seen: Option<u64>,
    /// Milliseconds since the epoch. Shown, never ordered by.
    pub at: Option<u64>,
    pub who: String,
    pub about: Vec<String>,
    pub what: Value,
    #[serde(skip)]
    pub writer: String,
    #[serde(skip)]
    pub n: u64,
}

impl Entry {
    pub fn kind(&self) -> &str {
        self.what.get("kind").and_then(Value::as_str).unwrap_or("")
    }

    /// The store's change number, for a store entry.
    pub fn rev(&self) -> Option<u64> {
        (self.writer == STORE).then_some(self.n)
    }

    /// Whether `token` is named in `about`, or stands as a whole word in `what`.
    pub fn concerns(&self, token: &str) -> bool {
        self.about.iter().any(|a| a == token)
            || self.what.as_object().is_some_and(|fields| {
                // An event id carries the ids of everything that led to it.
                fields
                    .iter()
                    .filter(|(k, _)| *k != "event_id")
                    .any(|(_, v)| value_names(v, token))
            })
    }
}

pub fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '#'))
        .filter(|w| !w.is_empty())
}

fn value_names(v: &Value, token: &str) -> bool {
    match v {
        Value::String(s) => words(s).any(|w| w == token),
        Value::Array(a) => a.iter().any(|v| value_names(v, token)),
        Value::Object(o) => o.values().any(|v| value_names(v, token)),
        _ => false,
    }
}

/// `about`, without repeats and in a fixed order.
pub fn about_of(items: impl IntoIterator<Item = String>) -> Vec<String> {
    items
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Which entries concern `x`: those that name it, and, `x` being an item, what the rounds it
/// was in did. `rounds` is sorted.
pub fn concerning(entries: &[Entry], x: &str, rounds: &[String]) -> Vec<bool> {
    entries
        .iter()
        .map(|e| {
            let named = !crate::scheduler::snapshot(e.kind()) && e.concerns(x);
            named || e.about.iter().any(|a| rounds.binary_search(a).is_ok())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::order::tests::entry;
    use serde_json::json;
    use spira_test_id::test_id;

    #[test_id(t4ai6w9)]
    #[test]
    fn about_takes_what_names_the_item_and_not_what_only_descends_from_it() {
        let mut es: Vec<Entry> = (0..4)
            .map(|n| entry(&format!("sched:{n}"), 0, Class::Done, &[]))
            .collect();
        es[0].what = json!({"kind": "k", "body": {"id": "it-1"}});
        es[1].what = json!({"kind": "k", "event_id": "a/b/it-1/outcome"});
        es[2].what = json!({"kind": "x.state", "body": ["it-1"]});
        es[3].about = vec!["round-9".into()];
        let got = concerning(&es, "it-1", &["round-9".to_string()]);
        assert_eq!(got, [true, false, false, true]);
    }
}
