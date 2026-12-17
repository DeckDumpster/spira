//! Sagas: each attempt is one writer, its lines are its own sequence. A saga records no store
//! number and no id of what started it, so neither is told.

use crate::entry::{about_of, Class, Entry};
use saga::{Body, Speaker};
use serde_json::{json, Value};

/// The attempts of one saga file: who each mark line names, and the bytes under it.
fn attempts<'a>(bytes: &'a [u8], mark: &str) -> Vec<(String, &'a [u8])> {
    let mut starts = Vec::new();
    let mut at = 0;
    for line in bytes.split_inclusive(|&b| b == b'\n') {
        if !mark.is_empty() && line.starts_with(mark.as_bytes()) {
            let text = String::from_utf8_lossy(line);
            let dwarf = text
                .split_whitespace()
                .find_map(|w| w.strip_prefix("dwarf="));
            starts.push((at, dwarf.unwrap_or("").to_string()));
        }
        at += line.len();
    }
    if starts.first().is_none_or(|(at, _)| *at > 0) {
        starts.insert(0, (0, String::new()));
    }
    let ends = starts
        .iter()
        .skip(1)
        .map(|(at, _)| *at)
        .chain([bytes.len()]);
    starts
        .iter()
        .zip(ends)
        .map(|((from, who), to)| (who.clone(), &bytes[*from..to]))
        .collect()
}

pub fn entries(item: &str, bytes: &[u8], mark: &str) -> Result<Vec<Entry>, String> {
    let mut out = Vec::new();
    for (attempt, (dwarf, bytes)) in attempts(bytes, mark).into_iter().enumerate() {
        let writer = format!("saga:{item}#{attempt}");
        let lines = saga::entries(bytes, mark)
            .map_err(|(at, why)| format!("{item}.saga: attempt {attempt}, byte {at}: {why}"))?;
        let who = match dwarf.as_str() {
            "" => format!("session on {item}"),
            d => format!("dwarf-{d}"),
        };
        let mut asked = std::collections::HashMap::new();
        for (n, line) in lines.into_iter().enumerate() {
            let id = format!("{writer}:{n}");
            let mut because = Vec::new();
            let class = match &line.body {
                Body::StillWorking { .. } => continue,
                Body::Message {
                    speaker: Speaker::Agent,
                    ..
                } => Class::Decided,
                Body::Message { .. } | Body::FromSpira { .. } => Class::CameIn,
                Body::CallStarted { id: call, .. } => {
                    asked.insert(call.clone(), id.clone());
                    Class::Asked
                }
                Body::CallEnded { id: call, .. } => {
                    // The start this answers may be before the attempt: then its id is missing.
                    let start = asked.get(call).cloned();
                    because.push(start.unwrap_or_else(|| format!("{writer}:call {call}")));
                    Class::Answered
                }
                Body::SessionOpened { .. } | Body::TurnEnded { .. } => Class::Done,
            };
            let mut what = serde_json::to_value(&line.body).map_err(|e| e.to_string())?;
            if let Value::Object(o) = &mut what {
                let kind = o.remove("entry").unwrap_or(json!(""));
                o.insert("kind".into(), kind);
            }
            out.push(Entry {
                id,
                class,
                because,
                seen: None,
                at: u64::try_from(line.at).ok(),
                who: who.clone(),
                about: about_of([item.to_string()]),
                what,
                writer: writer.clone(),
                n: n as u64,
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    #[test_id(tqxa0wv)]
    #[test]
    fn each_attempt_is_its_own_writer_and_an_answer_names_its_call() {
        let line = |body: Body| saga::Entry::new(5, body).line();
        let started = line(Body::CallStarted {
            id: "c1".into(),
            kind: saga::Kind::Execute,
            name: "Bash".into(),
            input: json!({"command": "ls"}),
            background: saga::Told::Not,
            speaker: Speaker::Agent,
        });
        let ended = line(Body::CallEnded {
            id: "c1".into(),
            outcome: saga::Outcome::Done,
            exit: saga::Told::Not,
            output: saga::Told::Not,
        });
        let text = format!("== mark dwarf=a\n{started}{ended}== mark dwarf=b\n{started}");
        let got = entries("it-1", text.as_bytes(), "== mark").unwrap();
        let ids: Vec<&str> = got.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["saga:it-1#0:0", "saga:it-1#0:1", "saga:it-1#1:0"]);
        assert_eq!(got[1].because, ["saga:it-1#0:0"]);
        assert_eq!(got[2].who, "dwarf-b");
    }
}
