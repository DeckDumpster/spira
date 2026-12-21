//! The ruling records of the book: written by `enact` and `point`, and their cases run.

use statute_check::ruling::{key, Case, Ruling, PREFIX};
use statute_check::{finds, Statute, Vocab};

use crate::book::Memories;

/// What one `enact` or `point` adds to a ruling.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Addition {
    pub answers: Vec<String>,
    pub cases: Vec<String>,
    pub at: Option<String>,
    pub words: Option<String>,
}

pub fn read(book: &Memories, slug: &str) -> Result<Option<Ruling>, String> {
    let Some(text) = book.get(&key(slug)).and_then(|v| v.as_str()) else {
        return Ok(None);
    };
    Ruling::parse(text)
        .map(Some)
        .map_err(|e| format!("rule: the record {} cannot be read: {e}", key(slug)))
}

/// `old` with `add` on it: new sentences and a new pointer replace the old ones, cases accumulate,
/// and whatever `add` does not name stays.
pub fn amended(old: Ruling, add: &Addition) -> Ruling {
    let mut new = old;
    if !add.answers.is_empty() {
        new.answers = add.answers.clone();
    }
    for words in &add.cases {
        if !new.cases.iter().any(|c| c.words == *words) {
            new.cases.push(Case {
                words: words.clone(),
                found: false,
            });
        }
    }
    new.at = add.at.clone().or(new.at);
    new.words = add.words.clone().or(new.words);
    new
}

/// The rulings in force by pointer alone: (slug, where).
pub fn pointed(book: &Memories) -> Vec<(String, String)> {
    book.keys()
        .filter_map(|k| k.strip_prefix(PREFIX))
        .filter(|slug| !book.contains_key(*slug))
        .filter_map(|slug| Some((slug.to_string(), read(book, slug).ok()??.at?)))
        .collect()
}

#[derive(Debug, Default, PartialEq)]
pub struct CaseRun {
    pub lines: Vec<String>,
    /// Records whose results differ from what is stored: (key, new value).
    pub changed: Vec<(String, String)>,
}

/// Runs every stored case against `shelf`. A case that does not find its ruling is a line and a
/// recorded result, never a failure.
pub fn run_cases(book: &Memories, shelf: &[Statute], vocab: &Vocab) -> CaseRun {
    let mut run = CaseRun::default();
    let (mut total, mut missed) = (0, 0);
    for slug in book.keys().filter_map(|k| k.strip_prefix(PREFIX)) {
        let mut ruling = match read(book, slug) {
            Ok(Some(r)) => r,
            Ok(None) => continue,
            Err(e) => {
                run.lines.push(e);
                continue;
            }
        };
        // A record outliving its retired statute has nothing to be found.
        if !book.contains_key(slug) && ruling.at.is_none() {
            continue;
        }
        let before = ruling.clone();
        for case in &mut ruling.cases {
            total += 1;
            case.found = finds(shelf, vocab, slug, &case.words);
            if !case.found {
                missed += 1;
                let shown: String = case.words.chars().take(80).collect();
                run.lines
                    .push(format!("rule: case does not find {slug}: \"{shown}\""));
            }
        }
        if ruling != before {
            run.changed.push((key(slug), ruling.to_json()));
        }
    }
    if total > 0 {
        run.lines.push(format!(
            "cases: {total} run, {missed} did not find their ruling."
        ));
    }
    run
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CASE: &str = "Shall I move the toolchain off the boot disk?";

    fn statute(slug: &str, text: &str, answers: &[&str]) -> Statute {
        Statute {
            slug: slug.into(),
            text: text.into(),
            answers: answers.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn book_with(ruling: &Ruling) -> Memories {
        [
            ("law-placement".to_string(), json!("Follow the model.")),
            (key("law-placement"), json!(ruling.to_json())),
        ]
        .into()
    }

    fn with_case() -> Ruling {
        amended(
            Ruling::default(),
            &Addition {
                cases: vec![CASE.into()],
                ..Addition::default()
            },
        )
    }

    #[test_id(tq3h7ka)]
    #[test]
    fn a_case_finds_a_ruling_by_its_sentences_and_is_reported_when_it_stops() {
        let vocab = Vocab::default();
        let plain = [statute("law-placement", "Follow the model.", &[])];
        let answered = [statute(
            "law-placement",
            "Follow the model.",
            &["Move the toolchain to another disk."],
        )];

        let miss = run_cases(&book_with(&with_case()), &plain, &vocab);
        assert_eq!(
            miss.lines,
            [
                format!("rule: case does not find law-placement: \"{CASE}\""),
                "cases: 1 run, 1 did not find their ruling.".to_string()
            ]
        );
        assert!(miss.changed.is_empty(), "already recorded as not found");

        let hit = run_cases(&book_with(&with_case()), &answered, &vocab);
        assert_eq!(hit.lines, ["cases: 1 run, 0 did not find their ruling."]);
        let recorded = Ruling::parse(&hit.changed[0].1).unwrap();
        assert!(recorded.cases[0].found);

        let stopped = run_cases(&book_with(&recorded), &plain, &vocab);
        assert!(stopped.lines[0].contains("does not find law-placement"));
        assert!(!Ruling::parse(&stopped.changed[0].1).unwrap().cases[0].found);
    }

    #[test_id(t5mzr2d)]
    #[test]
    fn an_amendment_that_names_no_case_keeps_the_cases_and_sentences() {
        let mut old = with_case();
        old.answers = vec!["Old sentence.".into()];
        assert_eq!(amended(old.clone(), &Addition::default()), old);
        let new = amended(
            old,
            &Addition {
                answers: vec!["New sentence.".into()],
                cases: vec![CASE.into(), "Another?".into()],
                ..Addition::default()
            },
        );
        assert_eq!(new.answers, ["New sentence."]);
        assert_eq!(new.cases.len(), 2);
    }

    #[test_id(tn8c4we)]
    #[test]
    fn a_pointed_page_is_found_on_the_mirrored_shelf_and_listed() {
        let t = testkit::TempDir::new("pointed");
        let ruling = amended(
            Ruling::default(),
            &Addition {
                answers: vec!["Move the toolchain to another disk.".into()],
                cases: vec![CASE.into()],
                at: Some("notes/disks.md".into()),
                words: Some("Nothing changes.".into()),
            },
        );
        let book: Memories = [(key("law-disks"), json!(ruling.to_json()))].into();
        crate::mirror::sync(t.path(), &book).unwrap();
        let shelf = statute_check::load_shelf(t.path()).unwrap();
        assert_eq!(shelf[0].text, "Nothing changes.\nRuled in: notes/disks.md");
        let run = run_cases(&book, &shelf, &Vocab::default());
        assert_eq!(run.lines, ["cases: 1 run, 0 did not find their ruling."]);
        assert_eq!(
            pointed(&book),
            [("law-disks".to_string(), "notes/disks.md".to_string())]
        );
    }
}
