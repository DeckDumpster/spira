//! Whether a SessionStart is the Concierge's own session. Only the launcher, or the operator
//! by hand, names that session; a start of any other id is refused and reported, never recorded.

use serde::Deserialize;

use crate::transcript::Record;

#[derive(Debug, Default, Deserialize, PartialEq, Eq)]
pub struct Start {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub cwd: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The payload names no session: nothing is written, said or reported.
    Nothing,
    /// The recorded session; `hello` when its channel needs showing it is still attached.
    Own { hello: bool },
    Refused {
        id: String,
        source: String,
        cwd: String,
        recorded: Option<String>,
    },
}

pub fn parse(payload: &str) -> Start {
    serde_json::from_str(payload).unwrap_or_default()
}

pub fn decide(record: Option<&Record>, start: &Start) -> Verdict {
    if start.session_id.is_empty() {
        return Verdict::Nothing;
    }
    match record {
        Some(r) if r.id == start.session_id => Verdict::Own {
            hello: matches!(start.source.as_str(), "compact" | "clear"),
        },
        _ => Verdict::Refused {
            id: start.session_id.clone(),
            source: start.source.clone(),
            cwd: start.cwd.clone(),
            recorded: record.map(|r| r.id.clone()),
        },
    }
}

/// The verdict as the hook reads it: a word, then for a refusal the id, source, cwd and
/// recorded id (`-` for none), one to a line.
pub fn render(verdict: &Verdict) -> String {
    match verdict {
        Verdict::Nothing => "nothing\n".to_string(),
        Verdict::Own { hello: false } => "own\n".to_string(),
        Verdict::Own { hello: true } => "own-hello\n".to_string(),
        Verdict::Refused {
            id,
            source,
            cwd,
            recorded,
        } => format!(
            "refused\n{id}\n{source}\n{cwd}\n{}\n",
            recorded.as_deref().unwrap_or("-")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str) -> Record {
        Record {
            id: id.into(),
            cwd: "/brain".into(),
        }
    }

    fn start(id: &str, source: &str, cwd: &str) -> Start {
        Start {
            session_id: id.into(),
            source: source.into(),
            cwd: cwd.into(),
        }
    }

    #[test_id(tdh5q2n)]
    #[test]
    fn a_start_of_an_id_the_record_does_not_name_is_refused_whatever_its_source_or_directory() {
        let a = record("A");
        for (source, cwd) in [
            ("startup", "/brain"),
            ("startup", "/scratch"),
            ("resume", "/brain"),
            ("compact", "/brain"),
            ("fork", "/brain"),
            ("clear", "/brain"),
        ] {
            let verdict = decide(Some(&a), &start("B", source, cwd));
            assert_eq!(
                verdict,
                Verdict::Refused {
                    id: "B".into(),
                    source: source.into(),
                    cwd: cwd.into(),
                    recorded: Some("A".into())
                },
                "{source} in {cwd}"
            );
        }
        assert!(matches!(
            decide(None, &start("B", "startup", "/brain")),
            Verdict::Refused { recorded: None, .. }
        ));
    }

    #[test_id(tn6w8cy)]
    #[test]
    fn the_recorded_session_is_its_own_and_only_a_compaction_is_greeted() {
        let a = record("A");
        for source in ["startup", "resume"] {
            assert_eq!(
                decide(Some(&a), &start("A", source, "/anywhere")),
                Verdict::Own { hello: false }
            );
        }
        assert_eq!(
            decide(Some(&a), &start("A", "compact", "/brain")),
            Verdict::Own { hello: true }
        );
    }

    #[test_id(tf4j9ex)]
    #[test]
    fn a_payload_naming_no_session_decides_nothing() {
        let a = record("A");
        for payload in [
            "",
            "not json",
            "{}",
            r#"{"session_id":"","source":"startup"}"#,
        ] {
            assert_eq!(
                decide(Some(&a), &parse(payload)),
                Verdict::Nothing,
                "{payload}"
            );
        }
    }

    #[test_id(tq2m7bz)]
    #[test]
    fn the_hook_reads_the_verdict_word_then_a_refusals_four_facts() {
        let refused = decide(Some(&record("A")), &start("B", "clear", "/s p"));
        assert_eq!(render(&refused), "refused\nB\nclear\n/s p\nA\n");
        assert_eq!(
            render(&decide(None, &start("B", "x", "c"))),
            "refused\nB\nx\nc\n-\n"
        );
        assert_eq!(render(&Verdict::Nothing), "nothing\n");
    }
}
