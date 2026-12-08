//! An agent diagnosing an item the hold sweep tripped or found poisoned: the case it reads and
//! the one write, the verdict. The case and the answer are `spira_config::hold_diagnosis`'s.

use spira_config::hold_diagnosis::{self as diagnosis, Case, Kind};
use std::path::Path;

fn render(case: &Case) -> String {
    let claims: String = case
        .claims
        .iter()
        .enumerate()
        .map(|(i, c)| {
            format!(
                "claim {} of {}: held by {}, ended at unix {}\n  note: {}\n",
                i + 1,
                case.claims.len(),
                c.holder,
                c.ended_at,
                c.note
            )
        })
        .collect();
    format!(
        "{} on {} ({}), deadline unix {}\nhold reason: {}\nsession log of every claim (a claim's segment carries its holder's name): {}\n\n{} counted:\n{claims}\nlifecycle history, oldest first:\n{}",
        case.trigger,
        case.bead,
        case.repo,
        case.deadline,
        case.reason,
        case.transcript,
        match case.trigger.as_str() {
            "breaker" => "claims the breaker",
            "strand" => "recent claims",
            _ => "attempts the poison",
        },
        case.history
    )
}

fn flag<'a>(flags: &[&'a str], name: &str) -> Result<Option<&'a str>, String> {
    let mut it = flags.iter();
    let mut found = None;
    while let Some(f) = it.next() {
        if !["--detail", "--default", "--evidence"].contains(f) {
            return Err(format!("hold: unknown flag {f:?}; usage: hold verdict <spec> <split|missing-input|harness|rewrite> --detail <text> [--default <text>] --evidence <text> (diagnosis on stdin)"));
        }
        let value = it
            .next()
            .ok_or_else(|| format!("hold: {f} needs a value"))?;
        if *f == name {
            found = Some(*value);
        }
    }
    Ok(found)
}

/// `hold read <spec>` and `hold verdict <spec> <kind> --detail <text> [--default <text>] --evidence <text>`.
pub fn run(args: &[&str], now: u64, stdin: &str) -> Result<String, String> {
    match args {
        ["read", spec] => Ok(render(&diagnosis::read_case(Path::new(spec))?)),
        ["verdict", spec, kind, flags @ ..] => {
            let case = diagnosis::read_case(Path::new(spec))?;
            let kind = Kind::parse(kind).ok_or_else(|| format!("hold: {kind:?} is not a verdict: split | missing-input | harness | rewrite"))?;
            let get = |name| flag(flags, name).map(|v| v.unwrap_or(""));
            diagnosis::write_answer(Path::new(spec), now, kind, get("--detail")?, get("--default")?, stdin, get("--evidence")?)?;
            Ok(format!("hold: {} recorded for {}", kind.word(), case.bead))
        }
        _ => Err("usage: hold read <spec> | hold verdict <spec> <split|missing-input|harness|rewrite> --detail <text> [--default <text>] --evidence <text> (diagnosis on stdin)".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_config::hold_diagnosis::Claim;

    fn case() -> Case {
        Case {
            kind: diagnosis::CASE_KIND.into(),
            bead: "sp-a".into(),
            repo: "spira".into(),
            trigger: "breaker".into(),
            id: "9".into(),
            started: 10,
            deadline: 300,
            reason: "4 claims".into(),
            transcript: "run/sp-a.log".into(),
            done: vec![],
            claims: vec![Claim {
                ended_at: 5,
                note: "needs the schema".into(),
                holder: "dwarf-nordri".into(),
            }],
            history: "  #1 Claim\n".into(),
            session: String::new(),
        }
    }

    #[test_id(ta5t301)]
    #[test]
    fn the_read_verb_shows_each_claims_note_and_holder_the_session_log_and_the_history() {
        let t = testkit::TempDir::new("hold-read");
        let path = diagnosis::case_path(t.path(), "sp-a", "breaker", "9");
        diagnosis::write_case(&path, &case()).unwrap();
        let out = run(&["read", &path.display().to_string()], 20, "").unwrap();
        assert!(
            out.contains("needs the schema")
                && out.contains("dwarf-nordri")
                && out.contains("run/sp-a.log")
                && out.contains("#1 Claim"),
            "{out}"
        );
    }

    #[test_id(tn6quw2)]
    #[test]
    fn the_verdict_verb_records_the_answer_and_refuses_one_missing_a_part() {
        let t = testkit::TempDir::new("hold-verdict");
        let path = diagnosis::case_path(t.path(), "sp-a", "breaker", "9");
        diagnosis::write_case(&path, &case()).unwrap();
        let spec = path.display().to_string();
        assert!(run(
            &["verdict", &spec, "split", "--detail", "two items"],
            20,
            "why"
        )
        .unwrap_err()
        .contains("evidence"));
        assert!(run(
            &[
                "verdict",
                &spec,
                "maybe",
                "--detail",
                "x",
                "--evidence",
                "y"
            ],
            20,
            "why"
        )
        .is_err());
        assert!(run(&["verdict", &spec, "split", "--bogus", "x"], 20, "why").is_err());
        run(
            &[
                "verdict",
                &spec,
                "missing-input",
                "--detail",
                "which schema?",
                "--default",
                "drop it",
                "--evidence",
                "the notes",
            ],
            20,
            "needs input",
        )
        .unwrap();
        let a = diagnosis::read_answer(&path).unwrap().unwrap();
        assert_eq!(
            (
                a.kind,
                a.detail.as_str(),
                a.default.as_str(),
                a.diagnosis.as_str()
            ),
            (
                Kind::MissingInput,
                "which schema?",
                "drop it",
                "needs input"
            )
        );
    }
}
