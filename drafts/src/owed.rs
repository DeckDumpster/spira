//! The steps a draft says somebody owes before it is filed, and the record that one is done. The
//! lines are the draft's; whether a step is done is only ever read from the record.

use serde_json::{Map, Value};

use crate::{draft_key, last_headed, last_note, DraftMark, Session};

pub const PREFIX: &str = "Before filing:";
const CONTROL_RUN: &str = "## Control run (Concierge)";
const NO_ONE: &str = "no one named";

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Step {
    pub what: String,
    pub who: String,
}

fn own_lines(body: &str) -> impl Iterator<Item = &str> {
    body.lines()
        .take_while(|l| !l.starts_with("Open:"))
        .map(str::trim_end)
}

/// Each `Before filing:` line of a body, as written.
pub fn lines(body: &str) -> Vec<&str> {
    own_lines(body).filter(|l| l.starts_with(PREFIX)).collect()
}

/// What a line names, when it has the form `Before filing: <what>; by <who>`.
fn parsed(line: &str) -> Option<Step> {
    let (what, who) = line.strip_prefix(PREFIX)?.rsplit_once("; by ")?;
    let (what, who) = (what.trim(), who.trim());
    (!what.is_empty() && !who.is_empty()).then(|| Step {
        what: what.to_string(),
        who: who.to_string(),
    })
}

/// A line that does not have the form is a step still owed, by no one named.
fn step(line: &str) -> Step {
    parsed(line).unwrap_or_else(|| Step {
        what: line.trim_start_matches(PREFIX).trim().to_string(),
        who: NO_ONE.to_string(),
    })
}

/// The `Before filing:` lines of the draft or replacement `title` as it last reads.
pub fn current(session: &Session, title: &str) -> Vec<String> {
    match last_note(session, title) {
        Some((kind, _, draft)) if kind.proposes_body() => {
            lines(&draft.body).into_iter().map(str::to_string).collect()
        }
        _ => Vec::new(),
    }
}

/// The record that `by` did the steps `lines` name.
pub fn record(lines: &[String], by: &str, did: &str) -> String {
    serde_json::json!({ "lines": lines, "by": by, "did": did }).to_string()
}

fn recorded(metadata: &Map<String, Value>, title: &str, lines: &[String]) -> bool {
    metadata
        .get(&draft_key(DraftMark::Owed, title))
        .and_then(Value::as_str)
        .and_then(|v| serde_json::from_str::<Value>(v).ok())
        .is_some_and(|v| {
            v["lines"].as_array().is_some_and(|a| {
                a.iter()
                    .map(Value::as_str)
                    .eq(lines.iter().map(|l| Some(l.as_str())))
            })
        })
}

/// The steps still owed before `title` is filed or applied.
pub fn owed(session: &Session, metadata: &Map<String, Value>, title: &str) -> Vec<Step> {
    let lines = current(session, title);
    if recorded(metadata, title, &lines) {
        return Vec::new();
    }
    lines.iter().map(|l| step(l)).collect()
}

/// `title` as one shell word. A bare priority word would be read as a line's level, so it is
/// split by an empty pair of quotes, which the shell drops.
fn shell_word(title: &str) -> String {
    let level = |w: &str| matches!(w, "P0" | "P1" | "P2" | "P3");
    if !title.split_whitespace().any(level) && !title.contains(['"', '$', '`', '\\', '!']) {
        return format!("\"{title}\"");
    }
    let split: Vec<String> = title
        .split(' ')
        .map(|w| match level(w) {
            true => format!("P''{}", &w[1..]),
            false => w.replace('\'', r"'\''"),
        })
        .collect();
    format!("'{}'", split.join(" "))
}

/// The command that records the steps of `title` done.
pub fn done_command(request: &str, title: &str) -> String {
    format!(
        "bead.sh owed-done --request {request} --title {} --did \"<what was done>\"",
        shell_word(title)
    )
}

/// The drafts and replacements `work done` refuses: a `Before filing:` line without its step or
/// its owner, and a section for the Concierge with no line saying what is owed.
pub fn refusals(session: &Session) -> Vec<String> {
    let form = format!("`{PREFIX} <what is owed>; by <who>`");
    let mut found = Vec::new();
    for (heading, body) in last_headed(session) {
        if !heading.kind.proposes_body() {
            continue;
        }
        let title = &heading.title;
        let owed = lines(&body);
        for line in owed.iter().filter(|l| parsed(l).is_none()) {
            found.push(format!(
                "\"{title}\": `{line}` does not name the step and who owes it; write it as {form}"
            ));
        }
        let section = own_lines(&body)
            .find(|l| l.starts_with("## ") && l.ends_with("(Concierge)") && *l != CONTROL_RUN);
        if let (true, Some(section)) = (owed.is_empty(), section) {
            found.push(format!("\"{title}\": `{section}` is read by no one before filing; write the line {form} above any `Open:` line, or drop the section"));
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notes::Notebook;

    fn session(notes: &str) -> Session {
        Notebook::session(&[notes]).read()
    }

    const DRAFT: &str = "### Draft: A\n\ntext\nBefore filing: write it; then read it; by the Concierge\nOpen: x?; default: y\nBefore filing: after the open line; by no one";

    fn marked(line: &str) -> Map<String, Value> {
        let done = record(&[line.to_string()], "c", "done");
        [(draft_key(DraftMark::Owed, "A"), done.into())]
            .into_iter()
            .collect()
    }

    #[test_id(tyhnet7)]
    #[test]
    fn a_step_is_read_from_each_line_above_the_open_line() {
        let found = owed(&session(DRAFT), &Map::new(), "A");
        let want = Step {
            what: "write it; then read it".into(),
            who: "the Concierge".into(),
        };
        assert_eq!(found, [want]);
    }

    #[test_id(tc6ee2u)]
    #[test]
    fn a_record_stands_only_for_the_lines_it_names() {
        let line = "Before filing: write it; then read it; by the Concierge";
        assert!(owed(&session(DRAFT), &marked(line), "A").is_empty());
        assert_eq!(
            owed(&session(DRAFT), &marked("Before filing: x; by y"), "A").len(),
            1
        );
    }

    #[test_id(twazxk3)]
    #[test]
    fn a_line_without_its_owner_is_still_owed_and_refused_at_done() {
        let s = session("### Draft: A\n\nBefore filing: write it\n");
        assert_eq!(owed(&s, &Map::new(), "A")[0].who, NO_ONE);
        assert!(refusals(&s)[0].contains("; by <who>"));
    }

    #[test_id(ty4x54j)]
    #[test]
    fn only_the_control_run_section_passes_with_no_line() {
        let s = |h: &str| session(&format!("### Draft: A\n\ntext\n{h}\nwords\n"));
        assert_eq!(refusals(&s("## Runbook (Concierge)")).len(), 1);
        assert!(refusals(&s(CONTROL_RUN)).is_empty());
    }

    #[test_id(tjt1sou)]
    #[test]
    fn a_priority_word_in_a_title_is_never_bare_in_the_command() {
        assert_eq!(shell_word("Page a P1 twice"), "'Page a P''1 twice'");
        assert_eq!(shell_word("Fix it"), "\"Fix it\"");
    }
}
