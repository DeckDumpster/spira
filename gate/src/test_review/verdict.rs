//! The reviewer's answer read into a verdict. An answer outside the form is no verdict.

#[derive(Debug, PartialEq, Eq)]
pub struct SendBack {
    pub file: String,
    pub line: u32,
    pub question: u8,
    pub evidence: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Clean {
        notes: Vec<String>,
    },
    SendBack {
        items: Vec<SendBack>,
        notes: Vec<String>,
    },
    None(String),
}

fn finding(l: &str) -> Option<SendBack> {
    let rest = l.strip_prefix("- ")?;
    let mut parts = rest.splitn(3, " — ");
    let at = parts.next()?;
    let question = parts.next()?.trim().strip_prefix("question ")?;
    let evidence = parts.next()?.trim();
    let (file, line) = at.trim().rsplit_once(':')?;
    let question: u8 = question
        .trim()
        .parse()
        .ok()
        .filter(|q| (1..=3).contains(q))?;
    let line: u32 = line.parse().ok()?;
    (!file.is_empty() && !evidence.is_empty()).then(|| SendBack {
        file: file.to_string(),
        line,
        question,
        evidence: evidence.to_string(),
    })
}

pub fn parse(answer: &str) -> Verdict {
    let outside = |why: &str| Verdict::None(format!("the answer is outside the form: {why}"));
    let mut lines = answer
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty());
    let send_back = match lines.next().map(str::trim) {
        Some("VERDICT: clean") => false,
        Some("VERDICT: send-back") => true,
        _ => return outside("its first line is not `VERDICT: clean` or `VERDICT: send-back`"),
    };
    let (mut items, mut notes) = (Vec::new(), Vec::new());
    for l in lines {
        if let Some(n) = l.trim().strip_prefix("NOTE:") {
            notes.push(n.trim().to_string());
        } else if let (true, Some(f)) = (send_back, finding(l.trim())) {
            items.push(f);
        } else {
            return outside(&format!("{:?}", l.chars().take(80).collect::<String>()));
        }
    }
    match (send_back, items.is_empty()) {
        (false, _) => Verdict::Clean { notes },
        (true, false) => Verdict::SendBack { items, notes },
        (true, true) => outside("a send-back names no finding"),
    }
}

impl Verdict {
    pub fn render(&self) -> String {
        let notes = |ns: &[String]| {
            ns.iter()
                .map(|n| format!("\n  note: {n}"))
                .collect::<String>()
        };
        match self {
            Verdict::Clean { notes: n } => format!("verdict: clean{}", notes(n)),
            Verdict::SendBack { items, notes: n } => {
                let lines: String = items
                    .iter()
                    .map(|i| {
                        format!(
                            "\n  - {}:{} — question {} — {}",
                            i.file, i.line, i.question, i.evidence
                        )
                    })
                    .collect();
                format!("verdict: send-back{lines}{}", notes(n))
            }
            Verdict::None(why) => format!("verdict: none — {why}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tdimmsf)]
    #[test]
    fn a_send_back_names_file_line_question_and_evidence() {
        let v =
            parse("VERDICT: send-back\n- a/b.rs:12 — question 3 — sleeps 200ms\nNOTE: odd name\n");
        let Verdict::SendBack { items, notes } = v else {
            panic!("{v:?}")
        };
        assert_eq!(
            items[0],
            SendBack {
                file: "a/b.rs".into(),
                line: 12,
                question: 3,
                evidence: "sleeps 200ms".into()
            }
        );
        assert_eq!(notes, vec!["odd name"]);
    }

    #[test_id(t7uu38o)]
    #[test]
    fn a_clean_answer_may_carry_notes_and_nothing_else() {
        assert_eq!(
            parse("VERDICT: clean\nNOTE: fine"),
            Verdict::Clean {
                notes: vec!["fine".into()]
            }
        );
        assert!(matches!(
            parse("VERDICT: clean\n- a.rs:1 — question 3 — x"),
            Verdict::None(_)
        ));
    }

    #[test_id(t71ew6h)]
    #[test]
    fn an_answer_outside_the_form_is_no_verdict() {
        for bad in [
            "Looks good to me",
            "VERDICT: send-back",
            "VERDICT: send-back\n- a.rs:x — question 3 — e",
            "VERDICT: send-back\n- a.rs:1 — question 4 — e",
            "VERDICT: send-back\nprose between",
            "preface\nVERDICT: clean",
        ] {
            assert!(matches!(parse(bad), Verdict::None(_)), "{bad}");
        }
    }
}
