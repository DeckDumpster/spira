//! How an answer of the operator's is classed: the law it became, why it is a one-off, or the
//! ruling that had already answered it. The answer is recorded before any of this runs, so no
//! failure here loses it.

use std::path::Path;

use serde_json::{json, Value};
use statute_check::{rank, render, Statute, Vocab, DEFAULT_MAX};

use crate::resolve::{answer_from_chat, Closer, Outcome};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Class {
    /// `write` is the `rule.sh` verb and its arguments after the slug that enter the ruling; empty
    /// for a ruling already entered.
    Becomes {
        slug: String,
        write: Vec<String>,
    },
    OneOff(String),
    Governed(String),
}

/// The statute book and the defect tracker, as a close reaches them.
pub trait Law {
    /// What the finder ranks, and its synonyms.
    fn finder(&self) -> Result<(Vec<Statute>, Vocab), String>;
    /// The words of the cases `slug`'s ruling holds.
    fn cases(&self, slug: &str) -> Result<Vec<String>, String>;
    /// `rule.sh <argv>`: what it printed, `Err` when it failed.
    fn rule(&self, argv: &[String]) -> Result<String, String>;
    /// Files a defect against the harness; the new bead's id.
    fn file_defect(&self, title: &str, body: &str) -> Result<String, String>;
}

fn law_slug(raw: &str) -> String {
    format!("law-{}", raw.strip_prefix("law-").unwrap_or(raw))
}

/// The subject with the body's Question and Default, which are what was asked; a body with
/// neither heading is taken whole.
pub fn question_words(subject: &str, body: &str) -> String {
    let mut kept = Vec::new();
    let mut inside = false;
    for line in body.lines() {
        if let Some(heading) = line.strip_prefix("## ") {
            inside = matches!(heading.trim(), "Question" | "Default");
        } else if inside && !line.trim().is_empty() {
            kept.push(line.trim());
        }
    }
    if kept.is_empty() {
        kept.push(body.trim());
    }
    format!("{subject}\n{}", kept.join("\n")).trim().to_string()
}

struct Ask {
    words: String,
    quote: String,
    class: Value,
}

fn read_ask(id: &str, db: &Path, closer: &dyn Closer) -> Result<Ask, String> {
    let (code, out) = closer.ask_machine(&["show-ask", id]);
    if code != 0 {
        return Err(format!(
            "spira-lc show-ask {id} exit {code}: {}",
            out.trim()
        ));
    }
    let ask: Value =
        serde_json::from_str(out.trim()).map_err(|e| format!("show-ask {id}: not JSON: {e}"))?;
    if ask["state"] != "ANSWERED" {
        return Err(format!(
            "{id} reads {}; only an answer of his is classed. Record it with --chat-answer and --account",
            ask["state"].as_str().unwrap_or("?")
        ));
    }
    let shown = closer.show_json(db, id)?;
    let bead: Value =
        serde_json::from_str(&shown).map_err(|e| format!("content show {id}: not JSON: {e}"))?;
    let bead = bead.get(0).unwrap_or(&bead);
    let subject = ask["subject"]
        .as_str()
        .or_else(|| bead["title"].as_str())
        .unwrap_or_default();
    Ok(Ask {
        words: question_words(subject, bead["description"].as_str().unwrap_or_default()),
        quote: ask["quote"].as_str().unwrap_or_default().to_string(),
        class: ask["class"].clone(),
    })
}

fn record(id: &str, class: &Value, closer: &dyn Closer) -> Result<(), String> {
    let class = class.to_string();
    match closer.ask_machine(&["class-ask", id, "--class", &class, "--actor", "claude"]) {
        (0, _) => Ok(()),
        (code, out) => Err(format!("spira-lc class-ask exit {code}: {}", out.trim())),
    }
}

fn becomes(
    id: &str,
    slug: &str,
    write: &[String],
    ask: &Ask,
    closer: &dyn Closer,
    law: &dyn Law,
) -> Result<String, String> {
    let slug = law_slug(slug);
    let argv: Vec<String> = match write.split_first() {
        Some((verb, rest)) => [verb.clone(), slug.clone()]
            .into_iter()
            .chain(rest.iter().cloned())
            .chain(["--case".into(), ask.words.clone()])
            .collect(),
        None => vec!["case".into(), slug.clone(), ask.words.clone()],
    };
    let said = law.rule(&argv).map_err(|e| {
        format!("{slug} was not entered with this question as its case, and the answer is not counted as law: {e}\nExit: fix that and run `resolve --ask {id} --becomes {slug}`, with the same `-- enact` or `-- point` if the ruling is not yet in force")
    })?;
    record(id, &json!({ "law": slug }), closer)
        .map_err(|e| format!("{slug} holds the case, but the answer is not recorded as law: {e}\nExit: `resolve --ask {id} --becomes {slug}`"))?;
    Ok(format!("{}\nanswered as law: {slug}", said.trim()))
}

fn governed(
    id: &str,
    slug: &str,
    ask: &Ask,
    finder: &Result<Vec<(String, String)>, String>,
    shelf: &Result<(Vec<Statute>, Vocab), String>,
    closer: &dyn Closer,
    law: &dyn Law,
) -> Result<String, String> {
    let slug = law_slug(slug);
    let retry = format!("Exit: `resolve --ask {id} --was-governed-by {slug}`");
    let case = || {
        law.rule(&["case".into(), slug.clone(), ask.words.clone()])
            .map_err(|e| format!("the question was not stored as a case of {slug}: {e}\n{retry}"))
    };
    if ask.class["missed"]["slug"] == slug.as_str() {
        case()?;
        return Ok(format!(
            "{id} is already recorded as a miss of {slug}; nothing was counted again"
        ));
    }
    let not_recorded = |why: String| format!("the miss was not recorded: {why}\n{retry}");
    let (shelf, _) = shelf.as_ref().map_err(|e| not_recorded(e.clone()))?;
    let Some(ruling) = shelf.iter().find(|s| s.slug == slug) else {
        return Err(not_recorded(format!("no ruling {slug} is in force")));
    };
    // A case this same answer put there when it was classed as law is not an earlier one.
    let own = ask.class["law"] == slug.as_str();
    let repeat = law
        .cases(&slug)
        .map_err(not_recorded)?
        .iter()
        .any(|c| !own || *c != ask.words);
    let found = finder
        .as_ref()
        .is_ok_and(|hits| hits.iter().any(|(s, _)| *s == slug));
    record(
        id,
        &json!({ "missed": { "slug": slug, "ruling": ruling.text, "repeat": repeat, "found": found } }),
        closer,
    )
    .map_err(not_recorded)?;
    let mut said = vec![format!(
        "recorded: {slug} had already answered this.\n  the ruling: {}\n  his words: {}",
        ruling.text, ask.quote
    )];
    let mut failed = case().err();
    if repeat {
        let title = format!("The finder let a question {slug} already had a case for reach him");
        let body = format!(
            "Ask {id} was answered, and {slug} had already answered it. The ruling already held a case, so this is a repeat: the fault is in the finder, not in the asker.\n\nThe question:\n{}\n\nThe finder returned {slug} for it at close: {}.",
            ask.words,
            if found { "yes" } else { "no" }
        );
        match law.file_defect(&title, &body) {
            Ok(bead) => said.push(format!("a repeat: filed {bead} against the finder")),
            Err(e) => {
                let why =
                    format!("a repeat, and its defect was not filed ({e}). File it: \"{title}\"");
                failed = Some(failed.map_or(why.clone(), |f| format!("{f}\n{why}")));
            }
        }
    }
    match failed {
        Some(f) => Err(format!("{}\n{f}", said.join("\n"))),
        None => Ok(said.join("\n")),
    }
}

/// Classes the answered ask `id`. The rulings the finder returns for the question are shown
/// either way: the closing agent judges them against his words.
pub fn classify(
    id: &str,
    class: Option<&Class>,
    db: &Path,
    closer: &dyn Closer,
    law: &dyn Law,
) -> Outcome {
    let ask = match read_ask(id, db, closer) {
        Ok(a) => a,
        Err(e) => {
            return Outcome::Failed(format!(
                "resolve: cannot class {id}: {e}. No law, one-off reason or miss was recorded"
            ))
        }
    };
    let shelf = law.finder();
    let finder = shelf.as_ref().map_err(Clone::clone).map(|(shelf, vocab)| {
        rank(shelf, vocab, &ask.words, DEFAULT_MAX)
            .into_iter()
            .map(|h| (h.statute.slug.clone(), render(std::slice::from_ref(&h))))
            .collect::<Vec<_>>()
    });
    let shown = match &finder {
        Err(e) => format!("the finder did not run: {e}"),
        Ok(hits) if hits.is_empty() => "the finder returned no ruling".into(),
        Ok(hits) => format!(
            "the finder returned these rulings; judge each against his words \"{}\":\n\n{}",
            ask.quote,
            hits.iter()
                .map(|(_, text)| text.as_str())
                .collect::<Vec<_>>()
                .join("\n")
                .trim_end()
        ),
    };
    let done = match class {
        None => Ok(format!(
            "counted as a one-off with no reason. To say what it was:\n  resolve --ask {id} --one-off \"<why it does not generalise>\"\n  resolve --ask {id} --becomes <slug> [-- enact \"<text>\" ... | -- point --at <path> --words \"<his words>\" --answers \"<the decision>\"]\n  resolve --ask {id} --was-governed-by <slug>   (a ruling that had already answered it)"
        )),
        Some(Class::OneOff(why)) => record(id, &json!({ "one_off": why }), closer)
            .map(|()| "answered as a one-off".to_string())
            .map_err(|e| format!("the one-off reason was not recorded: {e}\nExit: `resolve --ask {id} --one-off \"<why>\"`")),
        Some(Class::Becomes { slug, write }) => becomes(id, slug, write, &ask, closer, law),
        Some(Class::Governed(slug)) => governed(id, slug, &ask, &finder, &shelf, closer, law),
    };
    match done {
        Ok(said) => Outcome::Closed(format!("{shown}\n\n{said}")),
        Err(said) => Outcome::Failed(format!("{shown}\n\nresolve: {said}")),
    }
}

/// Records his answer from chat, then classes it.
pub fn answer_and_class(
    id: &str,
    words: &str,
    account: &str,
    class: Option<&Class>,
    db: &Path,
    closer: &dyn Closer,
    law: &dyn Law,
) -> Outcome {
    match answer_from_chat(id, words, account, db, closer) {
        Outcome::Failed(s) if class.is_some() => Outcome::Failed(format!(
            "{s}\nNo law, one-off reason or miss was recorded with this"
        )),
        Outcome::Failed(s) => Outcome::Failed(s),
        Outcome::Closed(answered) => match classify(id, class, db, closer, law) {
            Outcome::Closed(s) => Outcome::Closed(format!("{answered}\n{s}")),
            Outcome::Failed(s) => {
                Outcome::Failed(format!("{answered}\nThe answer is recorded.\n{s}"))
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resolve::BdResult;
    use std::cell::RefCell;

    const WORDS: &str = "Move the toolchain?\nMay I move the toolchain to the data disk?\nmove it";

    /// An answered or open ask that keeps what is classed on it.
    struct Asks {
        state: RefCell<&'static str>,
        class: RefCell<Value>,
    }
    impl Asks {
        fn answered() -> Self {
            Asks {
                state: RefCell::new("ANSWERED"),
                class: RefCell::new(Value::Null),
            }
        }
    }
    impl Closer for Asks {
        fn close(&self, _db: &Path, _id: &str, _reason: &str) -> BdResult {
            BdResult {
                success: true,
                combined: String::new(),
            }
        }
        fn show_json(&self, _db: &Path, _id: &str) -> Result<String, String> {
            Ok(json!([{ "title": "Move the toolchain?", "description": "## Question\nMay I move the toolchain to the data disk?\n\n## Default\nmove it\n\n## What was read\nlaw-other\n" }]).to_string())
        }
        fn withdraw_ask(&self, _w: &str) -> (i32, String) {
            panic!("an answer withdraws nothing")
        }
        fn has_lifecycle_row(&self, _id: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn is_ask(&self, _id: &str) -> Result<bool, String> {
            Ok(true)
        }
        fn withdraw_ask_row(&self, _id: &str, _reason: &str) -> (i32, String) {
            panic!("an answer withdraws nothing")
        }
        fn ask_machine(&self, argv: &[&str]) -> (i32, String) {
            match argv[0] {
                "show-ask" => (
                    0,
                    json!({ "state": *self.state.borrow(), "quote": "no, never", "class": *self.class.borrow() }).to_string(),
                ),
                "close-ask" => {
                    *self.state.borrow_mut() = "ANSWERED";
                    (0, String::new())
                }
                "class-ask" => {
                    *self.class.borrow_mut() = serde_json::from_str(argv[3]).unwrap();
                    (0, String::new())
                }
                _ => panic!("{argv:?}"),
            }
        }
    }

    #[derive(Default)]
    struct Book {
        cases: RefCell<Vec<String>>,
        ran: RefCell<Vec<Vec<String>>>,
        defects: RefCell<Vec<String>>,
        rule_fails: bool,
        finder_fails: bool,
    }
    impl Law for Book {
        fn finder(&self) -> Result<(Vec<Statute>, Vocab), String> {
            if self.finder_fails {
                return Err("no shelf".into());
            }
            let shelf = vec![Statute {
                slug: "law-disks".into(),
                text: "The toolchain stays off the data disk.".into(),
                answers: Vec::new(),
                cases: Vec::new(),
            }];
            Ok((shelf, Vocab::default()))
        }
        fn cases(&self, _slug: &str) -> Result<Vec<String>, String> {
            Ok(self.cases.borrow().clone())
        }
        fn rule(&self, argv: &[String]) -> Result<String, String> {
            self.ran.borrow_mut().push(argv.to_vec());
            if self.rule_fails {
                return Err("the book is unreachable".into());
            }
            let words = argv.last().unwrap().clone();
            if !self.cases.borrow().contains(&words) {
                self.cases.borrow_mut().push(words);
            }
            Ok("cases: 1 run".into())
        }
        fn file_defect(&self, title: &str, _body: &str) -> Result<String, String> {
            self.defects.borrow_mut().push(title.into());
            Ok("sp-defect".into())
        }
    }

    fn said(o: Outcome) -> (bool, String) {
        match o {
            Outcome::Closed(s) => (true, s),
            Outcome::Failed(s) => (false, s),
        }
    }

    fn run(class: Option<Class>, asks: &Asks, book: &Book) -> (bool, String) {
        said(classify(
            "sp-q",
            class.as_ref(),
            Path::new("db"),
            asks,
            book,
        ))
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test_id(tw5n8qa)]
    // covers: UC-operator-channel-51
    #[test]
    fn an_answer_with_nothing_said_shows_the_rulings_and_how_to_class_it() {
        let (asks, book) = (Asks::answered(), Book::default());
        *asks.state.borrow_mut() = "OPEN";
        let (ok, out) = said(answer_and_class(
            "sp-q",
            "no, never",
            "left it",
            None,
            Path::new("db"),
            &asks,
            &book,
        ));
        assert!(ok, "{out}");
        for want in [
            "one-off with no reason",
            "--one-off",
            "--becomes",
            "--was-governed-by",
            "The toolchain stays off the data disk.",
            "no, never",
        ] {
            assert!(out.contains(want), "{want}: {out}");
        }
        assert_eq!(*asks.class.borrow(), Value::Null, "a candidate is no miss");
        assert!(book.ran.borrow().is_empty());
    }

    #[test_id(tq2j6mc)]
    // covers: UC-operator-channel-51
    #[test]
    fn a_one_off_and_both_forms_of_law_are_recorded_and_the_latest_stands() {
        let (asks, book) = (Asks::answered(), Book::default());
        assert!(run(Some(Class::OneOff("this disk only".into())), &asks, &book).0);
        assert_eq!(*asks.class.borrow(), json!({"one_off": "this disk only"}));

        let write = s(&["point", "--at", "p.md", "--words", "no", "--answers", "a"]);
        let class = Class::Becomes {
            slug: "disks".into(),
            write,
        };
        assert!(run(Some(class), &asks, &book).0);
        assert_eq!(*asks.class.borrow(), json!({"law": "law-disks"}));
        assert_eq!(
            book.ran.borrow()[0],
            s(&[
                "point",
                "law-disks",
                "--at",
                "p.md",
                "--words",
                "no",
                "--answers",
                "a",
                "--case",
                WORDS
            ])
        );

        let entered = Class::Becomes {
            slug: "law-disks".into(),
            write: Vec::new(),
        };
        assert!(run(Some(entered), &asks, &book).0);
        assert_eq!(book.ran.borrow()[1], s(&["case", "law-disks", WORDS]));
    }

    #[test_id(tm4x1ve)]
    // covers: UC-operator-channel-51
    #[test]
    fn a_first_miss_adds_a_case_and_a_miss_on_a_ruling_with_one_is_a_repeat_with_a_defect() {
        let book = Book::default();
        let first = Asks::answered();
        let miss = || Some(Class::Governed("disks".into()));
        let (ok, out) = run(miss(), &first, &book);
        assert!(ok, "{out}");
        assert_eq!(
            first.class.borrow()["missed"],
            json!({"slug": "law-disks", "ruling": "The toolchain stays off the data disk.", "repeat": false, "found": true})
        );
        assert_eq!(*book.cases.borrow(), s(&[WORDS]));
        assert!(book.defects.borrow().is_empty());

        assert!(run(miss(), &first, &book).0);
        assert_eq!(first.class.borrow()["missed"]["repeat"], false);
        assert!(book.defects.borrow().is_empty(), "said twice, counted once");

        let second = Asks::answered();
        let (ok, out) = run(miss(), &second, &book);
        assert!(ok && out.contains("sp-defect"), "{out}");
        assert_eq!(second.class.borrow()["missed"]["repeat"], true);
        assert_eq!(book.defects.borrow().len(), 1);
    }

    #[test_id(th7c3rb)]
    // covers: UC-operator-channel-51
    #[test]
    fn a_failed_ruling_write_or_finder_keeps_the_answer_and_is_reported() {
        let asks = Asks::answered();
        *asks.state.borrow_mut() = "OPEN";
        let broken = Book {
            rule_fails: true,
            ..Book::default()
        };
        let law = Class::Becomes {
            slug: "disks".into(),
            write: Vec::new(),
        };
        let (ok, out) = said(answer_and_class(
            "sp-q",
            "no",
            "left it",
            Some(&law),
            Path::new("db"),
            &asks,
            &broken,
        ));
        assert!(!ok);
        assert!(
            out.contains("The answer is recorded") && out.contains("unreachable"),
            "{out}"
        );
        assert_eq!(*asks.state.borrow(), "ANSWERED");
        assert_eq!(*asks.class.borrow(), Value::Null);

        let blind = Book {
            finder_fails: true,
            ..Book::default()
        };
        let (_, out) = run(None, &asks, &blind);
        assert!(out.contains("the finder did not run: no shelf"), "{out}");
        assert!(!out.contains("returned no ruling"), "{out}");
        let (ok, out) = run(Some(Class::Governed("disks".into())), &asks, &blind);
        assert!(!ok && out.contains("miss was not recorded"), "{out}");
    }

    #[test_id(tf9d2kp)]
    // covers: UC-operator-channel-51
    #[test]
    fn a_question_without_his_answer_is_not_classed_and_no_ruling_is_written() {
        let (asks, book) = (Asks::answered(), Book::default());
        *asks.state.borrow_mut() = "WITHDRAWN";
        let (ok, out) = run(Some(Class::OneOff("x".into())), &asks, &book);
        assert!(!ok && out.contains("WITHDRAWN"), "{out}");
        assert!(book.ran.borrow().is_empty());
    }
}
