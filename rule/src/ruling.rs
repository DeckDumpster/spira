//! The ruling records of the book: written by `enact` and `point`, and their cases run.

use std::path::Path;

use statute_check::ruling::{key, Case, Ruling, PREFIX};
use statute_check::{finds, load_shelf, Statute, Vocab};

use crate::book::{Book, Memories};
use crate::mirror;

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

/// Whether `words` find `slug` on a shelf where the ruling does not hold those words as a case:
/// a case that finds itself says nothing about the finder.
fn finds_unaided(shelf: &[Statute], vocab: &Vocab, slug: &str, words: &str) -> bool {
    let mut shelf = shelf.to_vec();
    if let Some(s) = shelf.iter_mut().find(|s| s.slug == slug) {
        s.cases.retain(|c| c != words);
    }
    finds(&shelf, vocab, slug, words)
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
            case.found = finds_unaided(shelf, vocab, slug, &case.words);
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

/// Writes what `add` changes in `slug`'s record, to the store and into `memories`; `Ok(true)` if
/// it wrote.
pub fn record(
    book: &Book,
    memories: &mut Memories,
    slug: &str,
    add: &Addition,
) -> Result<bool, String> {
    let old = read(memories, slug)?.unwrap_or_default();
    let new = amended(old.clone(), add);
    if new == old {
        return Ok(false);
    }
    put(book, memories, key(slug), new.to_json())
        .map_err(|e| format!("rule: the record {} was not written: {e}", key(slug)))?;
    Ok(true)
}

/// Stores `words` as a case of a ruling in force; a slug that names none is refused.
pub fn add_case(
    book: &Book,
    memories: &mut Memories,
    slug: &str,
    words: &str,
) -> Result<(), String> {
    let pointed = read(memories, slug)?.is_some_and(|r| r.at.is_some());
    if !memories.contains_key(slug) && !pointed {
        return Err(format!("rule: no ruling {slug} is in force, so it takes no case. Enter it with `rule.sh enact` or `rule.sh point`."));
    }
    let add = Addition {
        cases: vec![words.to_string()],
        ..Addition::default()
    };
    record(book, memories, slug, &add).map(|_| ())
}

fn put(book: &Book, memories: &mut Memories, key: String, value: String) -> Result<(), String> {
    book.remember(&key, &value)?;
    memories.insert(key, serde_json::Value::String(value));
    Ok(())
}

/// Mirrors `memories` into `dir`, runs every case against that shelf and records the results. The
/// lines are what to print; a missed case is one of them, never an error.
pub fn check(
    book: &Book,
    dir: &Path,
    vocab: &Vocab,
    memories: &Memories,
) -> Result<Vec<String>, String> {
    mirror::sync(dir, memories)?;
    let run = run_cases(memories, &load_shelf(dir)?, vocab);
    if !run.changed.is_empty() {
        let mut after = memories.clone();
        for (record, value) in run.changed {
            put(book, &mut after, record, value)?;
        }
        mirror::sync(dir, &after)?;
    }
    Ok(run.lines)
}

/// Retires a ruling entered by pointer, which has only its record; `Ok(false)` when `slug` is not
/// one. It holds no section, so nothing can point from it to a successor.
pub fn forget_pointed(
    book: &Book,
    dir: &Path,
    slug: &str,
    successor: bool,
) -> Result<bool, String> {
    let mut memories = book.memories()?;
    if memories.contains_key(slug) || memories.remove(&key(slug)).is_none() {
        return Ok(false);
    }
    if successor {
        return Err(format!("rule: refusing — {slug} is a ruling by pointer, which holds no section, so --replaced-by and --merged-into cannot be kept."));
    }
    book.forget(&key(slug))
        .map_err(|e| format!("rule: failed to forget {slug}: {e}"))?;
    mirror::sync(dir, &memories)?;
    Ok(true)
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
            cases: Vec::new(),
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

    /// The content door's `memories`, `remember` and `forget`, over a map.
    #[derive(Default)]
    struct Store(std::sync::Mutex<Memories>);

    impl spira_store::lc_call::Transport for Store {
        fn exchange(
            &self,
            argv: &[String],
            stdin: Option<&str>,
            _d: std::time::Duration,
        ) -> Result<spira_store::lc_call::Reply, String> {
            let mut kept = self.0.lock().unwrap();
            let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
            let out = match argv[1..] {
                ["memories", "--json"] => serde_json::to_string(&*kept).unwrap(),
                ["remember", "--key", k] => {
                    kept.insert(k.into(), json!(stdin.unwrap()));
                    String::new()
                }
                ["forget", k] => {
                    kept.remove(k);
                    String::new()
                }
                _ => return Err(format!("unexpected {argv:?}")),
            };
            Ok(spira_store::lc_call::Reply {
                code: 0,
                out,
                err: String::new(),
                read_ended: false,
            })
        }
    }

    fn stored() -> (std::sync::Arc<Store>, Book) {
        let store = std::sync::Arc::new(Store::default());
        let book = Book::over(spira_store::lc_call::LcClient::over(store.clone(), true));
        (store, book)
    }

    #[test_id(tw6d9pe)]
    #[test]
    fn a_pointed_ruling_is_written_checked_and_retired_and_a_missed_case_refuses_nothing() {
        let t = testkit::TempDir::new("pointed-store");
        let (store, book) = stored();
        let add = Addition {
            answers: vec!["Move the toolchain to another disk.".into()],
            cases: vec![CASE.into(), "Unrelated words entirely?".into()],
            at: Some("notes/disks.md".into()),
            words: Some("Nothing changes.".into()),
        };
        let mut memories = Memories::new();
        assert!(record(&book, &mut memories, "law-disks", &add).unwrap());
        assert!(!record(&book, &mut memories, "law-disks", &add).unwrap());

        let lines = check(&book, t.path(), &Vocab::default(), &memories).unwrap();
        assert_eq!(
            lines.last().unwrap(),
            "cases: 2 run, 1 did not find their ruling."
        );
        let kept = read(&store.0.lock().unwrap(), "law-disks")
            .unwrap()
            .unwrap();
        assert_eq!(
            kept.cases.iter().map(|c| c.found).collect::<Vec<_>>(),
            [true, false]
        );
        assert_eq!(
            crate::mirror::read(t.path()).unwrap(),
            *store.0.lock().unwrap()
        );

        add_case(&book, &mut memories, "law-disks", "One more question?").unwrap();
        assert_eq!(
            read(&memories, "law-disks").unwrap().unwrap().cases.len(),
            3
        );
        assert!(add_case(&book, &mut memories, "law-absent", CASE).is_err());

        assert!(forget_pointed(&book, t.path(), "law-disks", true).is_err());
        assert!(!forget_pointed(&book, t.path(), "law-other", false).unwrap());
        assert!(forget_pointed(&book, t.path(), "law-disks", false).unwrap());
        assert!(store.0.lock().unwrap().is_empty());
        assert!(crate::mirror::read(t.path()).is_none());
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

    #[test_id(t7c2nq9)]
    #[test]
    fn a_case_does_not_count_as_found_for_finding_itself() {
        let mut held = statute("law-placement", "Follow the model.", &[]);
        held.cases = vec![CASE.to_string()];
        let run = run_cases(&book_with(&with_case()), &[held], &Vocab::default());
        assert_eq!(run.lines.len(), 2, "{:?}", run.lines);
        assert!(run.lines[0].contains("does not find law-placement"));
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
