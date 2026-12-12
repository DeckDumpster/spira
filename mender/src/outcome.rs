//! The six triage outcomes and what each must carry before the machine is asked to apply it.

use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Mended,
    Environment,
    Flaky,
    Return,
    Unsure,
    Unreached,
}

impl Kind {
    pub fn parse(s: &str) -> Option<Kind> {
        Some(match s {
            "mended" => Kind::Mended,
            "environment" => Kind::Environment,
            "flaky" => Kind::Flaky,
            "return" => Kind::Return,
            "unsure" => Kind::Unsure,
            "unreached" => Kind::Unreached,
            _ => return None,
        })
    }
}

/// Whether `text` holds `id` as a whole word, so `sp-a` is not found in `sp-ab`.
fn names_word(text: &str, id: &str) -> bool {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .any(|w| w == id)
}

/// The kinds a mender may record while it still works, as the rune and the refusals name them.
pub const PROVISIONAL_KINDS: &str = "environment | flaky | return | unsure";

impl Kind {
    /// A mend is its commit and `unreached` is the round's rerun, so only the other four are leanings.
    pub fn provisional(self) -> bool {
        !matches!(self, Kind::Mended | Kind::Unreached)
    }
}

/// `path.ext:LINE` — the shape a returned member's builder can act on without starting blind.
pub fn cites_file_line(text: &str) -> bool {
    text.split_whitespace().any(|tok| {
        let tok = tok.trim_matches(|c: char| {
            matches!(c, '`' | '(' | ')' | ',' | ';' | ':' | '"' | '\'' | '.')
        });
        let Some((path, line)) = tok.rsplit_once(':') else {
            return false;
        };
        let file = path.rsplit('/').next().unwrap_or("");
        !line.is_empty()
            && line.chars().all(|c| c.is_ascii_digit())
            && file.contains('.')
            && !file.starts_with('.')
            && !file.ends_with('.')
    })
}

pub struct Answer<'a> {
    pub kind: Kind,
    pub diagnosis: &'a str,
    pub checks: Option<&'a str>,
    /// The members a return sends back, and the members of the round it may name.
    pub members: &'a [&'a str],
    pub round: &'a [&'a str],
    /// The cause named with `--cause`, and the failing test ids named with `--test`.
    pub cause: Option<&'a str>,
    pub tests: &'a [&'a str],
}

pub const TEST_OUTSIDE: &str = "test-outside";

fn validate_cause(a: &Answer) -> Result<(), String> {
    match (a.cause, a.tests.is_empty()) {
        (None, true) => Ok(()),
        (None, false) => Err(format!("--test belongs to --cause {TEST_OUTSIDE}")),
        (Some(c), _) if c != TEST_OUTSIDE => Err(format!("{c:?} is not a cause: {TEST_OUTSIDE}")),
        (Some(_), _) if a.kind == Kind::Unsure => {
            Err(format!("{TEST_OUTSIDE}: unsure settles no cause"))
        }
        (Some(_), true) => Err(format!(
            "{TEST_OUTSIDE}: name the failing test ids with --test <id>"
        )),
        (Some(_), false) => Ok(()),
    }
}

/// The diagnosis to record, or why the outcome cannot be recorded yet.
pub fn validate(a: &Answer) -> Result<String, String> {
    let d = a.diagnosis.trim();
    if d.is_empty() {
        return Err(
            "an outcome carries its diagnosis on stdin: what the failure is and why".into(),
        );
    }
    validate_cause(a)?;
    match a.kind {
        Kind::Return if !cites_file_line(d) => Err("return: the diagnosis must cite the defect as <file>:<line>, so the builder never starts blind".into()),
        Kind::Return => match a.members.iter().find(|m| !a.round.contains(m)) {
            _ if a.members.is_empty() => Err(format!("return: name the member(s) it sends back with --member <bead>; the spec's members: {}", a.round.join(", "))),
            Some(m) => Err(format!("return: {m} is not a member of the round; the spec's members: {}", a.round.join(", "))),
            None if a.checks.is_some() => Err("--checks belongs to mended alone".into()),
            None => Ok(d.to_string()),
        },
        _ if !a.members.is_empty() => Err("--member belongs to return alone".into()),
        Kind::Mended => match a.checks.map(str::trim).filter(|c| !c.is_empty()) {
            None => Err("mended: --checks must say what ran (the pack's check for each touched crate, the suites naming touched non-Rust files) and that it passed; a failing check is a return".into()),
            Some(c) => Ok(format!("{d}\nchecks: {c}")),
        },
        _ if a.checks.is_some() => Err("--checks belongs to mended alone".into()),
        Kind::Unreached => match a.round.iter().find(|m| !names_word(d, m)) {
            Some(m) => Err(format!("unreached: the diagnosis must name every member of the round and say why its change does not reach the failing tests; {m} is not named; the spec's members: {}", a.round.join(", "))),
            None => Ok(d.to_string()),
        },
        _ => Ok(d.to_string()),
    }
}

/// The terminal mending event for every outcome but a mend, which goes through `mending mend`.
/// The clock is the machine's: `at` is overwritten there.
pub fn terminal_event(kind: Kind, diagnosis: &str, members: &[&str]) -> Value {
    match kind {
        Kind::Mended => {
            unreachable!("a mend is assessed by `mending mend`, never sent as an event")
        }
        Kind::Environment => json!({"Environment": {"at": 0}}),
        Kind::Flaky => json!({"Flaky": {"at": 0}}),
        Kind::Unsure => json!({"Unsure": {"at": 0}}),
        Kind::Unreached => json!({"Unreached": {"at": 0}}),
        Kind::Return => json!({"Return": {"at": 0, "diagnosis": diagnosis, "members": members}}),
    }
}

/// The event recording a leaning the failure settles at if the deadline comes first.
pub fn provisional_event(kind: Kind, diagnosis: &str, members: &[&str]) -> Value {
    let verdict = match kind {
        Kind::Mended | Kind::Unreached => {
            unreachable!("a mend and an unreached are not provisional verdicts")
        }
        Kind::Environment => json!("Environment"),
        Kind::Flaky => json!("Flaky"),
        Kind::Unsure => json!("Unsure"),
        Kind::Return => json!({"Return": {"members": members}}),
    };
    json!({"Provisional": {"verdict": verdict, "diagnosis": diagnosis}})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a<'a>(kind: Kind, diagnosis: &'a str, checks: Option<&'a str>) -> Answer<'a> {
        Answer {
            kind,
            diagnosis,
            checks,
            members: if kind == Kind::Return { &["sp-a"] } else { &[] },
            round: &["sp-a", "sp-b"],
            cause: None,
            tests: &[],
        }
    }

    #[test_id(tmy4uci)]
    #[test]
    fn every_name_parses_and_nothing_else_does() {
        for (s, k) in [
            ("mended", Kind::Mended),
            ("environment", Kind::Environment),
            ("flaky", Kind::Flaky),
            ("return", Kind::Return),
            ("unsure", Kind::Unsure),
            ("unreached", Kind::Unreached),
        ] {
            assert_eq!(Kind::parse(s), Some(k));
        }
        assert_eq!(Kind::parse("fixed"), None);
        assert_eq!(Kind::parse("Mended"), None);
    }

    #[test_id(tdzd12u)]
    #[test]
    fn file_line_is_recognised_and_prose_is_not() {
        assert!(cites_file_line(
            "wrong approach at spira-lc/src/work.rs:412: reads bd directly"
        ));
        assert!(cites_file_line("see (spira/lib.sh:88)."));
        assert!(!cites_file_line("the approach in work.rs is wrong"));
        assert!(!cites_file_line("took 12:30 minutes"));
        assert!(!cites_file_line("ratio a:1"));
    }

    #[test_id(tlltvue)]
    #[test]
    fn a_return_without_file_line_is_refused_and_with_one_is_kept() {
        assert!(validate(&a(Kind::Return, "it is wrong somewhere", None)).is_err());
        assert_eq!(
            validate(&a(Kind::Return, "bad at x/y.rs:9", None)).unwrap(),
            "bad at x/y.rs:9"
        );
    }

    #[test_id(t32xpb5)]
    #[test]
    fn mended_needs_the_checks_and_records_them_in_the_diagnosis() {
        assert!(validate(&a(Kind::Mended, "fixed", None)).is_err());
        assert!(validate(&a(Kind::Mended, "fixed", Some("  "))).is_err());
        assert_eq!(
            validate(&a(Kind::Mended, "fixed", Some("cargo test -p spira-lc ok"))).unwrap(),
            "fixed\nchecks: cargo test -p spira-lc ok"
        );
    }

    #[test_id(tsng6e8)]
    #[test]
    fn checks_on_any_other_outcome_and_an_empty_diagnosis_are_refused() {
        assert!(validate(&a(Kind::Flaky, "ok", Some("x"))).is_err());
        for k in [
            Kind::Mended,
            Kind::Environment,
            Kind::Flaky,
            Kind::Return,
            Kind::Unsure,
            Kind::Unreached,
        ] {
            assert!(validate(&a(k, "  \n", Some("x"))).is_err());
        }
    }

    #[test_id(t8j31c2)]
    #[test]
    fn a_return_names_a_member_of_the_round_or_is_refused_naming_the_round() {
        let ret = |members: &[&str]| {
            validate(&Answer {
                kind: Kind::Return,
                diagnosis: "bad at x/y.rs:9",
                checks: None,
                members,
                round: &["sp-a", "sp-b"],
                cause: None,
                tests: &[],
            })
        };
        assert!(ret(&["sp-b"]).is_ok());
        for bad in [ret(&[]), ret(&["sp-z"]), ret(&["sp-a", "sp-z"])] {
            assert!(bad.unwrap_err().contains("sp-a, sp-b"));
        }
    }

    #[test_id(tqygho1)]
    #[test]
    fn an_unreached_diagnosis_names_every_member_of_the_round_or_is_refused_naming_the_one_left_out(
    ) {
        let unreached = |diagnosis| {
            validate(&Answer {
                kind: Kind::Unreached,
                diagnosis,
                checks: None,
                members: &[],
                round: &["sp-a", "sp-b"],
                cause: None,
                tests: &[],
            })
        };
        assert!(
            unreached("sp-a touches release, sp-b touches runtime: neither reaches it").is_ok()
        );
        let err = unreached("sp-a touches release only").unwrap_err();
        assert!(err.contains("sp-b is not named"), "{err}");
        assert!(unreached("sp-a sp-b").is_ok());
        assert!(unreached("sp-ab and sp-b").is_err(), "sp-a is not sp-ab");
    }

    #[test_id(tvn7ozu)]
    #[test]
    fn a_member_on_any_other_outcome_is_refused() {
        let flaky = validate(&Answer {
            kind: Kind::Flaky,
            diagnosis: "ok",
            checks: None,
            members: &["sp-a"],
            round: &["sp-a"],
            cause: None,
            tests: &[],
        });
        assert!(flaky.is_err());
    }

    #[test_id(tgdwhx2)]
    #[test]
    fn the_return_event_carries_its_members() {
        assert_eq!(
            terminal_event(Kind::Return, "d", &["sp-b"]),
            json!({"Return": {"at": 0, "diagnosis": "d", "members": ["sp-b"]}})
        );
    }

    fn caused<'a>(kind: Kind, cause: Option<&'a str>, tests: &'a [&'a str]) -> Answer<'a> {
        Answer {
            cause,
            tests,
            diagnosis: "bad at x/y.rs:9; sp-a sp-b",
            checks: if kind == Kind::Mended {
                Some("ok")
            } else {
                None
            },
            ..a(kind, "", None)
        }
    }

    #[test_id(t7yhynw)]
    #[test]
    fn test_outside_is_accepted_on_every_kind_that_names_a_cause_and_refused_on_unsure() {
        for k in [
            Kind::Mended,
            Kind::Environment,
            Kind::Flaky,
            Kind::Return,
            Kind::Unreached,
        ] {
            assert!(
                validate(&caused(k, Some("test-outside"), &["t1"])).is_ok(),
                "{k:?}"
            );
        }
        let err = validate(&caused(Kind::Unsure, Some("test-outside"), &["t1"])).unwrap_err();
        assert!(err.contains("unsure settles no cause"), "{err}");
    }

    #[test_id(tsia4hn)]
    #[test]
    fn test_outside_naming_no_test_and_tests_without_the_cause_are_refused() {
        let err = validate(&caused(Kind::Flaky, Some("test-outside"), &[])).unwrap_err();
        assert!(err.contains("--test"), "{err}");
        assert!(validate(&caused(Kind::Flaky, None, &["t1"])).is_err());
        assert!(validate(&caused(Kind::Flaky, Some("load"), &["t1"])).is_err());
    }
}
