//! The `Retires:` line: an item that deletes a detector, alarm, alert or sender names the item
//! that builds its replacement, and the filing refuses one that does not. Pure: what a store
//! holds (does the replacement exist, does the item wait on it) is asked of the caller.

use crate::is_bead_token;

pub const LINE: &str = "Retires:";
/// A label per replacement the item waits on until it has LANDED; the claim reads it, never the body.
pub use spira_config::edges::AWAITS_LANDED_PREFIX;

const VERBS: [&str; 3] = ["delet", "remov", "retir"];
const NOUNS: [&str; 9] = [
    "detector",
    "detectors",
    "alarm",
    "alarms",
    "sender",
    "senders",
    "alert",
    "alerts",
    "alerting",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Replacement {
    Item(String),
    /// A draft of the same Skuld request, not yet filed.
    Draft(u32),
}

impl std::fmt::Display for Replacement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Replacement::Item(id) => f.write_str(id),
            Replacement::Draft(n) => write!(f, "draft {n}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Retired {
    pub name: String,
    pub replacement: Replacement,
}

fn exits() -> String {
    format!("Add `{LINE} <name>; replaced by <item id>` for each detector, alarm, alert or sender the item deletes, with the edge (`bead.sh dep add <item> <item id>`; `bead.sh file` writes it from the line), or `{LINE} none` if it deletes none. A deletion with no replacement is not filed this way: it is the operator's own act.")
}

fn replacement_of(token: &str) -> Option<Replacement> {
    let t = token.trim();
    if is_bead_token(t) {
        return Some(Replacement::Item(t.to_string()));
    }
    let lower = t.to_ascii_lowercase();
    let n = lower.strip_prefix("draft ")?.trim();
    let digits = !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
    digits
        .then(|| n.parse::<u32>().ok())
        .flatten()
        .filter(|n| *n > 0)
        .map(Replacement::Draft)
}

/// What a body's `Retires:` lines say: `Ok(None)` with no line, `Ok(Some(vec![]))` for `none`.
pub fn parse(body: &str) -> Result<Option<Vec<Retired>>, String> {
    let lines: Vec<&str> = body.lines().filter_map(|l| l.strip_prefix(LINE)).collect();
    if lines.is_empty() {
        return Ok(None);
    }
    let mut named = Vec::new();
    let mut none = false;
    for raw in lines {
        let rest = raw.trim();
        if rest.eq_ignore_ascii_case("none") {
            none = true;
            continue;
        }
        let lower = rest.to_ascii_lowercase();
        let Some(at) = lower.find("; replaced by") else {
            return Err(format!(
                "refused by the `{LINE}` rule: the line `{LINE} {rest}` names a thing but no replacement item, or is malformed. {}",
                exits()
            ));
        };
        let name = rest[..at].trim();
        let token = rest[at + "; replaced by".len()..].trim();
        let Some(replacement) = replacement_of(token).filter(|_| !name.is_empty()) else {
            return Err(format!(
                "refused by the `{LINE}` rule: the line `{LINE} {rest}` must read `{LINE} <name>; replaced by <item id>`, the id a bead id (or `draft N` in a Skuld draft). {}",
                exits()
            ));
        };
        named.push(Retired {
            name: name.to_string(),
            replacement,
        });
    }
    if none && !named.is_empty() {
        return Err(format!(
            "refused by the `{LINE}` rule: `{LINE} none` contradicts the lines that name what is retired. {}",
            exits()
        ));
    }
    Ok(Some(named))
}

fn sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        cur.push(c);
        if matches!(c, '.' | '?' | '!') && chars.peek().is_none_or(|n| n.is_whitespace()) {
            out.push(std::mem::take(&mut cur));
        }
    }
    out.push(cur);
    out.into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn list_item(line: &str) -> Option<(usize, &str)> {
    let indent = line.len() - line.trim_start().len();
    let t = line.trim_start();
    let rest = match t.as_bytes().first()? {
        b'-' | b'*' | b'+' => t.get(1..)?,
        b'0'..=b'9' => {
            let digits = t.bytes().take_while(u8::is_ascii_digit).count();
            let after = t.get(digits..)?;
            after
                .strip_prefix('.')
                .or_else(|| after.strip_prefix(')'))?
        }
        _ => return None,
    };
    rest.strip_prefix(' ').map(|r| (indent, r.trim()))
}

/// What introduces the list items that follow: a heading, or a paragraph ending in a colon, with
/// the items above the one being read.
#[derive(Default)]
struct Reader {
    out: Vec<String>,
    intro: Option<String>,
    stack: Vec<(usize, String)>,
    para: String,
}

impl Reader {
    fn flush(&mut self) {
        if self.para.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.para);
        self.out.extend(sentences(&text));
        self.intro = text.ends_with(':').then_some(text);
    }

    fn heading(&mut self, text: &str) {
        self.flush();
        self.out.push(text.to_string());
        self.intro = Some(text.to_string());
        self.stack.clear();
    }

    fn under(&mut self, text: &str) {
        let head: Vec<&str> = self
            .intro
            .iter()
            .map(String::as_str)
            .chain(self.stack.iter().map(|(_, t)| t.as_str()))
            .collect();
        let head = head.join(" ");
        for s in sentences(text) {
            self.out.push(format!("{head} {s}").trim().to_string());
        }
    }

    fn line(&mut self, line: &str) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            self.flush();
        } else if trimmed.starts_with('#') {
            self.heading(trimmed.trim_start_matches('#').trim());
        } else if let Some((indent, text)) = list_item(line) {
            self.flush();
            while self.stack.last().is_some_and(|(i, _)| *i >= indent) {
                self.stack.pop();
            }
            self.under(text);
            self.stack.push((indent, text.to_string()));
        } else if !self.stack.is_empty() && line.starts_with(char::is_whitespace) {
            self.under(trimmed);
        } else {
            self.stack.clear();
            if !self.para.is_empty() {
                self.para.push(' ');
            }
            self.para.push_str(trimmed);
        }
    }
}

/// The units of the title, `## Outcome` and `## Build`: a sentence or a heading, a list item with
/// the line or heading that introduces it and each item above it.
fn units(title: Option<&str>, body: &str) -> Vec<String> {
    let mut r = Reader {
        out: title.map(str::to_string).into_iter().collect(),
        ..Reader::default()
    };
    let mut read = false;
    for line in body.lines() {
        if let Some(h) = line.strip_prefix("## ") {
            r.flush();
            let name = h.trim();
            read = name.eq_ignore_ascii_case("outcome") || name.eq_ignore_ascii_case("build");
            r.intro = None;
            r.stack.clear();
            if read {
                r.heading(name);
            }
        } else if read {
            r.line(line);
        }
    }
    r.flush();
    r.out
}

/// The unit, the verb and the noun of the first unit that reads as a deletion.
fn tripped(title: Option<&str>, body: &str) -> Option<(String, String, String)> {
    units(title, body).into_iter().find_map(|unit| {
        let words: Vec<String> = unit
            .split(|c: char| !c.is_alphabetic())
            .filter(|w| !w.is_empty())
            .map(str::to_lowercase)
            .collect();
        let verb = words
            .iter()
            .find(|w| VERBS.iter().any(|v| w.starts_with(v)))?
            .clone();
        let noun = words.iter().find(|w| NOUNS.contains(&w.as_str()))?.clone();
        Some((unit, verb, noun))
    })
}

/// Why the body's own text is refused, or the replacements its `Retires:` lines name. `title` is
/// judged when it is known. Whether a replacement exists and is waited on is for the caller.
pub fn judge(title: Option<&str>, body: &str) -> Result<Vec<Retired>, String> {
    match parse(body)? {
        Some(named) => Ok(named),
        None => match tripped(title, body) {
            None => Ok(Vec::new()),
            Some((unit, verb, noun)) => Err(format!(
                "refused by the `{LINE}` rule: the body has no `{LINE}` line and reads as a deletion: \"{unit}\" holds `{verb}` and `{noun}`. {}",
                exits()
            )),
        },
    }
}

/// Why a replacement cannot stand for `item`, judged against what the store holds.
/// `waits_on` is `Some` for an item that exists and already has its edges.
pub fn replacement_refusal(
    item: Option<&str>,
    retired: &[Retired],
    exists: &dyn Fn(&str) -> bool,
    waits_on: Option<&[String]>,
) -> Option<String> {
    for r in retired {
        let id = match &r.replacement {
            Replacement::Draft(n) => {
                return Some(format!("refused by the `{LINE}` rule: `{}` names draft {n}, which is not an item yet. File draft {n} first; filing the draft that retires `{}` writes the id", r.name, r.name))
            }
            Replacement::Item(id) => id,
        };
        if item == Some(id.as_str()) {
            return Some(format!("refused by the `{LINE}` rule: `{}` is replaced by {id}, which is the item itself. {}", r.name, exits()));
        }
        if !exists(id) {
            return Some(format!(
                "refused by the `{LINE}` rule: `{}` is replaced by {id}, which does not exist. {}",
                r.name,
                exits()
            ));
        }
        if let (Some(item), Some(waits)) = (item, waits_on) {
            if !waits.contains(id) {
                return Some(format!("refused by the `{LINE}` rule: `{}` is replaced by {id}, but {item} does not wait on it. An amend files no edge: run `bead.sh dep add {item} {id}` and apply it again", r.name));
            }
        }
    }
    None
}

/// The ids a body's lines name, for the labels the claim reads and the edges filing writes.
pub fn ids(retired: &[Retired]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for r in retired {
        if let Replacement::Item(id) = &r.replacement {
            if !out.contains(id) {
                out.push(id.clone());
            }
        }
    }
    out
}

/// `body` with each `draft N` its `Retires:` lines name replaced by the id `filed` gives it, or the
/// first draft that has none yet.
pub fn with_filed(body: &str, filed: &dyn Fn(u32) -> Option<String>) -> Result<String, u32> {
    let mut out = Vec::new();
    for line in body.split('\n') {
        let Some(rest) = line.strip_prefix(LINE) else {
            out.push(line.to_string());
            continue;
        };
        let lower = rest.to_ascii_lowercase();
        let Some(at) = lower.find("; replaced by") else {
            out.push(line.to_string());
            continue;
        };
        let head = &rest[..at + "; replaced by".len()];
        match replacement_of(&rest[head.len()..]) {
            Some(Replacement::Draft(n)) => {
                let id = filed(n).ok_or(n)?;
                out.push(format!("{LINE}{head} {id}"));
            }
            _ => out.push(line.to_string()),
        }
    }
    Ok(out.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(build: &str) -> String {
        format!("## Outcome\nSomething.\n\n## Context\nHistory.\n\n## Build\n{build}\n\n## Acceptance\nx\n")
    }

    fn refused(title: &str, build: &str) -> String {
        judge(Some(title), &body(build)).expect_err("refused")
    }

    #[test_id(t5x93kh)]
    #[test]
    fn a_build_line_that_deletes_an_alarm_alert_rule_or_alerting_is_refused_without_a_line() {
        for build in [
            "Delete the alert rule for a stalled landing and its drill",
            "Remove the alerting for slow queries",
            "Retire the two alerts",
            "Delete the round-red alarm.",
            "The slow-query detectors are removed.",
        ] {
            let why = refused("Title", build);
            assert!(
                why.contains("Retires: <name>; replaced by"),
                "{build}: {why}"
            );
            assert!(why.contains("Retires: none"), "{build}: {why}");
            assert!(why.contains("operator's own act"), "{build}: {why}");
        }
    }

    #[test_id(twe8vpw)]
    #[test]
    fn a_delete_list_is_judged_with_the_line_that_introduces_it_and_a_nested_one_with_each_item_above(
    ) {
        let flat = refused(
            "Title",
            "Delete:\n- the round-red alarm\n- the slow-query detector",
        );
        assert!(flat.contains("Delete: the round-red alarm"), "{flat}");
        let nested = refused(
            "Title",
            "- Delete:\n  - the round-red alarm\n  - the slow-query detector",
        );
        assert!(nested.contains("Delete: the round-red alarm"), "{nested}");
        let numbered = refused("Title", "Delete:\n\n1. the round-red alarm");
        assert!(
            numbered.contains("Delete: the round-red alarm"),
            "{numbered}"
        );
    }

    #[test_id(tlz2vkp)]
    #[test]
    fn text_that_does_not_read_as_a_deletion_of_a_detector_alarm_alert_or_sender_files() {
        let ok = |title: &str, build: &str| judge(Some(title), &body(build)).expect("files");
        ok(
            "Title",
            "Delete:\n- the unused flag\n- the old helper\n\nAdd the alarm for stalls.",
        );
        ok(
            "Title",
            "Add an alert rule for a stalled landing.\nThe alarm stays.",
        );
        ok("Title", "Remove the helper. The alarm is untouched.");
        let context = "## Outcome\nA thing.\n\n## Context\nWe deleted the alarm and the alert last week.\n\n## Build\nAdd it back.\n";
        assert_eq!(judge(Some("Title"), context), Ok(Vec::new()));
        assert!(judge(Some("Delete the alarm"), &body("Do it.")).is_err());
    }

    #[test_id(tzny4nl)]
    #[test]
    fn a_retires_line_replaces_the_prose_read_and_none_admits_a_body_that_only_sounds_like_a_deletion(
    ) {
        let none = body("Retires: none\nRemove the alarm's unused field");
        assert_eq!(judge(Some("T"), &none), Ok(Vec::new()));
        let named = body("Delete the alarm.\nRetires: the round-red alarm; replaced by sp-abc1\nRetires: the old sender; replaced by sp-def2");
        let got = judge(Some("T"), &named).expect("files");
        assert_eq!(ids(&got), vec!["sp-abc1", "sp-def2"]);
        assert_eq!(got[0].name, "the round-red alarm");
    }

    #[test_id(t136gkf)]
    #[test]
    fn a_retires_line_without_a_replacement_or_with_a_malformed_one_is_refused() {
        for line in [
            "Retires: the round-red alarm",
            "Retires: the round-red alarm; replaced by",
            "Retires: the round-red alarm; replaced by nothing",
            "Retires: ; replaced by sp-a",
            "Retires: none\nRetires: x; replaced by sp-a",
        ] {
            let why = judge(None, &body(line)).expect_err(line);
            assert!(why.contains("Retires:"), "{line}: {why}");
            assert!(why.contains("operator's own act"), "{line}: {why}");
        }
        assert_eq!(
            parse("Retires: x; replaced by draft 2\n").unwrap().unwrap()[0].replacement,
            Replacement::Draft(2)
        );
    }

    #[test_id(t4ru9cc)]
    #[test]
    fn a_replacement_must_exist_not_be_the_item_and_be_waited_on_by_an_item_that_exists() {
        let r = |id: &str| {
            vec![Retired {
                name: "a".into(),
                replacement: Replacement::Item(id.into()),
            }]
        };
        let exists = |id: &str| id != "sp-gone";
        assert!(replacement_refusal(None, &r("sp-gone"), &exists, None)
            .unwrap()
            .contains("does not exist"));
        assert!(
            replacement_refusal(Some("sp-me"), &r("sp-me"), &exists, None)
                .unwrap()
                .contains("the item itself")
        );
        assert_eq!(replacement_refusal(None, &r("sp-a"), &exists, None), None);
        let waits = vec!["sp-b".to_string()];
        let why = replacement_refusal(Some("sp-me"), &r("sp-a"), &exists, Some(&waits)).unwrap();
        assert!(why.contains("bead.sh dep add sp-me sp-a"), "{why}");
        assert_eq!(
            replacement_refusal(Some("sp-me"), &r("sp-b"), &exists, Some(&waits)),
            None
        );
        let draft = vec![Retired {
            name: "a".into(),
            replacement: Replacement::Draft(1),
        }];
        assert!(replacement_refusal(None, &draft, &exists, None)
            .unwrap()
            .contains("draft 1"));
    }

    #[test_id(tjy3fsd)]
    #[test]
    fn a_draft_the_line_names_is_replaced_by_the_id_it_was_filed_as_and_waits_until_it_is() {
        let text =
            "x\nRetires: the alarm; replaced by draft 2\nRetires: the sender; replaced by sp-z\n";
        let filed = |n: u32| (n == 2).then(|| "sp-two".to_string());
        assert_eq!(
            with_filed(text, &filed).unwrap(),
            "x\nRetires: the alarm; replaced by sp-two\nRetires: the sender; replaced by sp-z\n"
        );
        assert_eq!(with_filed(text, &|_| None), Err(2));
    }
}
