//! The cover sheet Skuld fills in on a request. The request itself is never changed: a builder
//! gets it as written, with this on top.

/// The form, as it is shown to Skuld. `parse` reads the same names.
pub const FORM: &str = "\
Expected:   where the request says it, or the line you add
Done when:  where the request says it, or the lines you add
Limits:     where the request says it, the line you add, or none
Waits for:  item ids or #issue numbers, or none
Priority:   P0, P1, P2 or P3, then why
Verdict:    ready, question, question for the operator, or no
Question:   only with a question: what to ask, then the answer you would pick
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
    /// The sheet as written.
    pub text: String,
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
        said: match verdict {
            Verdict::Ready => String::new(),
            Verdict::Question | Verdict::OperatorQuestion => want("Question")?,
            Verdict::No => want("Why")?,
        },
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
            let text = READY.replace("Verdict: ready", &format!("Verdict: {said}\nQuestion: q"));
            assert_eq!(parse(&text).unwrap().verdict, verdict);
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
