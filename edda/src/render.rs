//! The screen: entries that are ordered follow each other in a thread; threads stand side by
//! side, and a line says `after` where one of another thread comes before it.

use crate::entry::Entry;
use crate::order::Rule;
use crate::redact;
use jiff::{tz::TimeZone, Timestamp};
use serde_json::Value;
use std::collections::BTreeMap;

const SUMMARY: usize = 160;

pub type Links = [BTreeMap<usize, Rule>];

/// Chains of the kept entries, in the order `line` meets them. Within one, each entry comes
/// after the one above it.
pub fn threads(entries: &[Entry], line: &[usize], keep: &[bool], links: &Links) -> Vec<Vec<usize>> {
    let mut threads: Vec<Vec<usize>> = Vec::new();
    let mut tail: std::collections::HashMap<usize, usize> = Default::default();
    for &i in line.iter().filter(|&&i| keep[i]) {
        let ends = |same_writer: bool| {
            links[i].keys().copied().find(|p| {
                tail.contains_key(p) && (!same_writer || entries[*p].writer == entries[i].writer)
            })
        };
        match ends(true).or_else(|| ends(false)) {
            Some(p) => {
                let t = tail.remove(&p).expect("p is a tail");
                threads[t].push(i);
                tail.insert(i, t);
            }
            None => {
                tail.insert(i, threads.len());
                threads.push(vec![i]);
            }
        }
    }
    threads
}

pub fn clock(at: Option<u64>, tz: &TimeZone, format: &str) -> String {
    at.and_then(|ms| Timestamp::from_millisecond(i64::try_from(ms).ok()?).ok())
        .map(|t| t.to_zoned(tz.clone()).strftime(format).to_string())
        .unwrap_or_else(|| "untold".into())
}

fn short(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}

/// The entry's kind and its own fields, on one line. Redacted before it is cut.
pub fn summary(e: &Entry) -> String {
    let w = &e.what;
    let said = match e.kind() {
        "change" | "refusal" => w["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| {
                let refused = if r["applied"] == false {
                    "refused "
                } else {
                    ""
                };
                let (from, to) = (text(r, "from"), text(r, "to"));
                let moved = if from == to {
                    to.to_string()
                } else {
                    format!("{from}→{to}")
                };
                format!("{refused}{} {} {moved}", text(r, "key"), text(r, "event"))
            })
            .collect::<Vec<_>>()
            .join("; "),
        "commit" => {
            let message = text(w, "message");
            let subject = message.lines().next().unwrap_or("");
            let sha = e.id.rsplit(':').next().unwrap_or("");
            format!("{} commit {} {subject}", text(w, "repo"), short(sha))
        }
        "call_started" => format!("call {} {}", text(w, "name"), w["input"]),
        "call_ended" => format!("call ended {} {}", text(w, "outcome"), w["output"]["value"]),
        "message" | "from_spira" => format!("{} {}", e.kind(), text(w, "text")),
        kind => match &w["body"] {
            Value::Null => {
                let mut rest = w.clone();
                if let Some(o) = rest.as_object_mut() {
                    o.remove("kind");
                }
                format!("{kind} {rest}")
            }
            Value::String(s) => format!("{kind} {s}"),
            body => match &body["spec"] {
                Value::Null => format!("{kind} {body}"),
                spec => format!("{kind} {} {}", text(spec, "name"), text(spec, "input")),
            },
        },
    };
    let said = redact::text(&said).replace(['\n', '\r'], " ");
    match said.char_indices().nth(SUMMARY) {
        Some((end, _)) => format!("{}…", &said[..end]),
        None => said,
    }
}

pub fn line(e: &Entry, tz: &TimeZone) -> String {
    let turn = e.what["turn"]
        .as_str()
        .map(|t| format!("  [turn: {t}]"))
        .unwrap_or_default();
    format!(
        "{}  {}  {:<8}  {}  {}{turn}",
        clock(e.at, tz, "%H:%M:%S"),
        e.id,
        e.class.word(),
        redact::text(&e.who),
        summary(e)
    )
}

/// The body of the edda.
pub fn body(
    entries: &[Entry],
    threads: &[Vec<usize>],
    links: &Links,
    causes: &[Vec<String>],
    tz: &TimeZone,
) -> String {
    let because = |out: &mut String, i: usize| {
        for c in causes.get(i).into_iter().flatten() {
            out.push_str(&format!("          because {c}\n"));
        }
    };
    let linked: std::collections::HashSet<usize> = threads
        .iter()
        .flatten()
        .flat_map(|&i| {
            links[i]
                .keys()
                .copied()
                .chain((!links[i].is_empty()).then_some(i))
        })
        .collect();
    let (alone, chains): (Vec<_>, Vec<_>) = threads
        .iter()
        .partition(|t| t.len() == 1 && !linked.contains(&t[0]));
    let mut out = String::new();
    let beside = chains.len() + alone.len() > 1;
    if beside {
        out.push_str(
            "Side by side: nothing recorded puts one thread before another, except where a line says `after`.\n",
        );
    }
    for (n, thread) in chains.iter().enumerate() {
        if beside {
            out.push_str(&format!("\n-- thread {} --\n", n + 1));
        }
        let mut above = None;
        for &i in thread.iter() {
            out.push_str(&line(&entries[i], tz));
            out.push('\n');
            let after: Vec<&str> = links[i]
                .keys()
                .filter(|&&p| Some(p) != above)
                .map(|&p| entries[p].id.as_str())
                .collect();
            if !after.is_empty() {
                out.push_str(&format!("          after {}\n", after.join(", ")));
            }
            because(&mut out, i);
            above = Some(i);
        }
    }
    if !alone.is_empty() {
        out.push_str(&format!(
            "\n-- on their own ({}), each side by side with everything --\n",
            alone.len()
        ));
        for t in &alone {
            out.push_str(&line(&entries[t[0]], tz));
            out.push('\n');
            because(&mut out, t[0]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::Class;
    use crate::order::tests::entry;
    use crate::order::Graph;
    use serde_json::json;
    use spira_test_id::test_id;

    #[test_id(t54kwes)]
    #[test]
    fn what_nothing_orders_is_shown_side_by_side_whatever_the_clocks_say() {
        let mut es = vec![
            entry("store", 1, Class::Done, &[]),
            entry("store", 2, Class::Done, &[]),
            entry("sched:a", 0, Class::Asked, &[]),
            entry("sched:b", 0, Class::Answered, &["sched:a:0"]),
            entry("sched:c", 0, Class::Decided, &[]),
        ];
        for (at, e) in es.iter_mut().rev().enumerate() {
            e.at = Some(at as u64 * 1000);
        }
        let g = Graph::build(&es);
        let keep = [true; 5];
        let links = g.among(&es, &keep);
        let t = threads(&es, &g.line(&es), &keep, &links);
        assert_eq!(t, [vec![0, 1], vec![2, 3], vec![4]]);
        let causes = [vec!["sched:x, which no record holds".to_string()]];
        let shown = body(&es, &t, &links, &causes, &TimeZone::UTC);
        assert!(
            shown.contains("because sched:x, which no record holds"),
            "{shown}"
        );
        assert!(shown.starts_with("Side by side"), "{shown}");
        assert!(shown.contains("on their own (1)"), "{shown}");
        assert!(!shown.contains("after sched"), "{shown}");
    }

    #[test_id(tij46ul)]
    #[test]
    fn commands_notes_and_mail_are_redacted_on_screen_and_in_the_entry() {
        let mut e = entry("saga:x", 0, Class::Asked, &[]);
        e.what = json!({"kind": "call_started", "name": "Bash",
            "input": {"command": "curl -H Bearer abc123def456", "password": "hunter2"}});
        assert!(!summary(&e).contains("abc123def456"), "{}", summary(&e));
        crate::redact::value(&mut e.what);
        let whole = e.what.to_string();
        assert!(
            !whole.contains("abc123def456") && !whole.contains("hunter2"),
            "{whole}"
        );
        assert!(whole.contains("curl -H Bearer ***"), "{whole}");
    }
}
