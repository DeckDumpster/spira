//! The cover sheet Skuld fills in on a request. The request itself is never changed: a builder
//! gets it as written, with this on top.

use crate::numbered;

/// The form, as it is shown to Skuld. `parse` reads the same names.
pub const FORM: &str = "\
Expected:   where the request says it, or the line you add
Done when:  where the request says it, or the lines you add
Limits:     where the request says it, the line you add, or none
Waits for:  item ids or #issue numbers, or none
Priority:   P0, P1, P2 or P3, then why
Verdict:    ready, question, question for the operator, or no
Question:   only with a question: what to ask in one short sentence, more if needed, then
            `I would pick <the answer>.`; numbered questions each end with their own
Why:        only with no: why not
";

const FIELDS: [&str; 8] = [
    "Expected",
    "Done when",
    "Limits",
    "Waits for",
    "Priority",
    "Verdict",
    "Question",
    "Why",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Ready,
    /// To the Concierge, unless the item carries the operator's own issue.
    Question,
    OperatorQuestion,
    No,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sheet {
    pub priority: u8,
    pub verdict: Verdict,
    /// The item ids and `#n` issue numbers the work waits for.
    pub waits_for: Vec<String>,
    /// The question, or why not; empty when the verdict is ready.
    pub said: String,
    /// The question as it is sent; only with a question.
    pub ask: Option<Ask>,
    /// The sheet as written.
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    /// The question's first sentence, whole.
    pub subject: String,
    /// What is picked, numbered as the questions are.
    pub pick: String,
}

/// What opens the sentence that states a pick.
const PICK: &str = "I would pick";

/// The longest subject or pick: a longer one is refused, never cut.
const SHORT: usize = 200;

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The sentence `text` opens with. A stop before a lower-case word or a digit ends nothing.
fn sentence(text: &str) -> &str {
    for (i, c) in text.char_indices() {
        if !matches!(c, '.' | '?' | '!') {
            continue;
        }
        let after = text[i + 1..].trim_start_matches(['"', '\'', '`', ')', '*']);
        let next = after.trim_start().chars().next();
        let spaced = after.starts_with(char::is_whitespace);
        if spaced && !next.is_some_and(|n| n.is_lowercase() || n.is_ascii_digit()) {
            return &text[..text.len() - after.len()];
        }
    }
    text
}

fn short(what: &str, said: &str) -> Result<String, String> {
    match said.chars().count() {
        n if n > SHORT => Err(format!(
            "`Question:` {what} is {n} characters; make it one sentence of at most {SHORT}: {said}"
        )),
        _ => Ok(said.to_string()),
    }
}

/// The last pick `text` states.
fn picked(text: &str) -> Option<&str> {
    let said = sentence(&text[text.rfind(PICK)?..]);
    said[PICK.len()..]
        .contains(char::is_alphanumeric)
        .then_some(said)
}

fn ask(question: &str) -> Result<Ask, String> {
    let paragraphs: Vec<String> = question.split("\n\n").map(one_line).collect();
    let parts = numbered::parts(question);
    let missing =
        |of: &str| format!("`Question:` holds no pick{of}: add a sentence that starts `{PICK}`");
    let mut picks = Vec::new();
    for (n, part) in &parts {
        let said = picked(part).ok_or_else(|| missing(&format!(" for number {n}")))?;
        picks.push(format!("{n}. {}", short("a pick", said)?));
    }
    if parts.is_empty() {
        let said = paragraphs.iter().rev().find_map(|p| picked(p));
        picks.push(short("its pick", said.ok_or_else(|| missing(""))?)?);
    }
    let intro = question
        .lines()
        .take_while(|l| numbered::marker(l.trim()).is_none_or(|(n, _)| n != 1))
        .collect::<Vec<_>>()
        .join("\n");
    let opening = match (parts.first(), intro.trim()) {
        (Some((_, first)), "") => first.clone(),
        (Some(_), intro) => one_line(intro.split("\n\n").next().unwrap_or(intro)),
        (None, _) => paragraphs.first().cloned().unwrap_or_default(),
    };
    Ok(Ask {
        subject: short("its first sentence", sentence(&opening))?,
        pick: picks.join(" "),
    })
}

/// The metadata key an item's sheet is kept under.
pub const KEY: &str = "cover_sheet";

/// The sheet in `text`, or what is wrong with it.
pub fn parse(text: &str) -> Result<Sheet, String> {
    let mut held: Vec<(&str, String)> = Vec::new();
    for line in text.trim().lines() {
        let field = FIELDS
            .iter()
            .find_map(|f| Some((*f, line.strip_prefix(f)?.strip_prefix(':')?)));
        match (field, held.last_mut()) {
            (Some((name, rest)), _) => held.push((name, rest.trim().to_string())),
            (None, Some((_, value))) => {
                value.push('\n');
                value.push_str(line.trim_end());
            }
            (None, None) if line.trim().is_empty() => {}
            (None, None) => {
                return Err(format!("the sheet starts with none of its fields: {line}"))
            }
        }
    }
    let get = |name: &str| {
        held.iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    let want = |name: &str| get(name).ok_or_else(|| format!("`{name}:` is missing or empty"));
    for name in ["Expected", "Done when", "Limits"] {
        want(name)?;
    }
    let waits = want("Waits for")?;
    let priority = want("Priority")?;
    let verdict = match want("Verdict")?.as_str() {
        "ready" => Verdict::Ready,
        "question" => Verdict::Question,
        "question for the operator" => Verdict::OperatorQuestion,
        "no" => Verdict::No,
        other => {
            return Err(format!(
                "`Verdict:` is ready, question, question for the operator or no, not `{other}`"
            ))
        }
    };
    let said = match verdict {
        Verdict::Ready => String::new(),
        Verdict::Question | Verdict::OperatorQuestion => want("Question")?,
        Verdict::No => want("Why")?,
    };
    let ask = match verdict {
        Verdict::Question | Verdict::OperatorQuestion => Some(ask(&said)?),
        Verdict::Ready | Verdict::No => None,
    };
    Ok(Sheet {
        priority: match priority.as_bytes() {
            [b'P', n @ b'0'..=b'3', ..] => n - b'0',
            _ => {
                return Err(format!(
                    "`Priority:` starts with P0, P1, P2 or P3, not `{priority}`"
                ))
            }
        },
        // "none" ends the answer: what follows says why, and may name an item.
        waits_for: Some(waits.as_str())
            .filter(|w| !w.to_lowercase().starts_with("none"))
            .unwrap_or_default()
            .split(|c: char| c.is_whitespace() || matches!(c, ',' | ':' | ';' | '(' | ')' | '.'))
            .filter(|w| w.starts_with('#') || (w.contains('-') && w.starts_with("sp-")))
            .map(str::to_string)
            .collect(),
        said,
        ask,
        verdict,
        text: text.trim().to_string(),
    })
}

/// What a reader sees above the request.
pub fn section(sheet: &str) -> String {
    format!(
        "## Cover sheet (added by Skuld; the request below wins)\n\n{}\n",
        sheet.trim()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const READY: &str = "Expected: in the issue, \"Keeps\" and \"Adds\"\nDone when: in the issue, \"Acceptance\"\nLimits: none\nWaits for: #836 (open): its prices\nPriority: P2, part of an epic, nothing is broken\nVerdict: ready\n";

    #[test_id(t0csh01)]
    #[test]
    fn a_ready_sheet_names_its_priority_and_what_it_waits_for() {
        let s = parse(READY).unwrap();
        assert_eq!((s.priority, s.verdict), (2, Verdict::Ready));
        assert_eq!(s.waits_for, ["#836"]);
        assert_eq!(s.text, READY.trim());
        let none = READY.replace(
            "#836 (open): its prices",
            "none. sp-dkxud3 is held, #835 landed",
        );
        assert!(parse(&none).unwrap().waits_for.is_empty());
        for (said, verdict) in [
            ("question", Verdict::Question),
            ("question for the operator", Verdict::OperatorQuestion),
        ] {
            let text = READY.replace(
                "Verdict: ready",
                &format!("Verdict: {said}\nQuestion: Q? I would pick q."),
            );
            assert_eq!(parse(&text).unwrap().verdict, verdict);
        }
    }

    fn asked(question: &str) -> Result<Ask, String> {
        let to = format!("Verdict: question\nQuestion: {question}");
        parse(&READY.replace("Verdict: ready", &to)).map(|s| s.ask.unwrap())
    }

    #[test_id(t0csh03)]
    #[test]
    fn a_question_is_sent_as_its_first_sentence_with_its_picks() {
        let long = format!(
            "Does v1.2 of e.g. the card stay blue? {} I would pick blue, as drawn. It is cheap.",
            "Much context. ".repeat(60)
        );
        let a = asked(&long).unwrap();
        assert_eq!(a.subject, "Does v1.2 of e.g. the card stay blue?");
        assert_eq!(a.pick, "I would pick blue, as drawn.");

        let two = "Two things about the card\n1. Blue? I would pick blue.\n2. A border?\n   I would pick none";
        let a = asked(two).unwrap();
        assert_eq!(a.subject, "Two things about the card");
        assert_eq!(a.pick, "1. I would pick blue. 2. I would pick none");
        assert_eq!(
            asked("1. Blue? I would pick blue.\n2. Big? I would pick no.")
                .unwrap()
                .subject,
            "Blue?"
        );

        let endless = "word ".repeat(60);
        for (question, why) in [
            ("Blue or red?", "holds no pick"),
            ("Blue? I would pick.", "holds no pick"),
            ("1. Blue? I would pick blue.\n2. A border?", "number 2"),
            (&format!("{endless}? I would pick blue."), "first sentence"),
            (&format!("Blue? I would pick {endless}."), "its pick"),
        ] {
            let e = asked(question).unwrap_err();
            assert!(e.contains(why), "{why}: {e}");
        }
    }

    #[test_id(t0csh02)]
    #[test]
    fn a_sheet_that_cannot_be_acted_on_is_refused_by_the_field_at_fault() {
        for (from, to, at) in [
            ("Done when: in the issue, \"Acceptance\"\n", "", "Done when"),
            ("Priority: P2", "Priority: urgent", "Priority"),
            ("Verdict: ready", "Verdict: mostly", "Verdict"),
            ("Verdict: ready", "Verdict: question", "Question"),
            ("Verdict: ready", "Verdict: no", "Why"),
        ] {
            let e = parse(&READY.replace(from, to)).unwrap_err();
            assert!(e.contains(at), "{at}: {e}");
        }
    }
}
