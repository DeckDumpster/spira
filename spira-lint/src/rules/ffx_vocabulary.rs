//! `ffx-vocabulary` — no Final Fantasy X term survives in a path or a file. Contract: DESIGN.md.

use std::collections::BTreeMap;
use std::sync::Mutex;

use regex::Regex;

use crate::lex::cover::Covered;
use crate::lex::rust;
use crate::{Entry, Finding, LintError, Rule, SyncCell, Tree};

pub struct FfxVocabulary {
    mode: Option<Result<Mode, String>>,
    checked: SyncCell<Option<usize>>,
    report: Mutex<Option<String>>,
}

const NAME: &str = "ffx-vocabulary";
const MODE_KEY: &str = "SPIRA_FFX_VOCABULARY_MODE";
const SELF_PATH: &str = "spira-lint/src/rules/ffx_vocabulary.rs";
const KEY_HISTORY_PATH: &str = "spira/conf.key-history";
const LINE_MARKER: &str = "ffx-ok";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Report,
    Enforce,
}

impl Mode {
    pub fn parse(v: &str) -> Result<Mode, String> {
        match v.trim() {
            "report" => Ok(Mode::Report),
            "enforce" => Ok(Mode::Enforce),
            other => Err(format!(
                "{MODE_KEY} = {other:?} — expected \"report\" or \"enforce\""
            )),
        }
    }
}

/// Matched case-insensitively against one word of a name (words split at every non-alphanumeric
/// and at camelCase joins), each with its replacement. "summonses" is deliberately absent: it is
/// the legal plural, not the verb.
const TERMS: &[(&str, &str)] = &[
    ("aeon", "dwarf"),
    ("aeons", "dwarves"),
    ("fayth", "rune"),
    ("fayths", "runes"),
    ("chamber", "runes"),
    ("chambers", "runes"),
    ("maechen", "Mimir"),
    ("auron", "Heimdall"),
    ("summon", "call"),
    ("summons", "calls"),
    ("summoned", "called"),
    ("summoning", "calling"),
    ("summoner", "caller"),
    ("summoners", "callers"),
    ("sphere", "well"),
    ("spheres", "wells"),
    ("guardian", "warden"),
    ("guardians", "wardens"),
    ("valefor", "brokkr"),
    ("ifrit", "eitri"),
    ("ixion", "dvalin"),
    ("shiva", "andvari"),
    ("bahamut", "alviss"),
    ("yojimbo", "fjalar"),
    ("anima", "galar"),
    ("cindy", "regin"),
    ("sandy", "nordri"),
    ("mindy", "austri"),
    ("magus", NO_REPLACEMENT),
];

/// Case-sensitive: "Sin" is the villain, "sin" is English.
const CASED: &[(&str, &str)] = &[("Sin", "Fenrir")];

const PHRASES: &[(&str, &str)] = &[("the Sending", "Hel"), ("sending_keys", "hel_keys")];

const NO_REPLACEMENT: &str = "(none; rephrase)";

/// What replaces a term `terms_in` returned.
pub fn replacement(term: &str) -> &'static str {
    TERMS
        .iter()
        .chain(CASED)
        .chain(PHRASES)
        .find(|(t, _)| *t == term)
        .map_or(NO_REPLACEMENT, |(_, r)| r)
}

/// The terms of one content line: none when the line carries the marker.
pub fn line_terms(line: &str) -> Vec<String> {
    if line.contains(LINE_MARKER) {
        return Vec::new();
    }
    terms_in(line)
}

/// A base-side name as the rename cutover now spells it, so a name carried across the
/// cutover is the same entry, not a new one.
pub fn renamed(s: &str) -> String {
    s.replace("aeons", "dwarves").replace("aeon", "dwarf")
}

fn exempt(path: &str) -> bool {
    path == SELF_PATH
        || path == KEY_HISTORY_PATH
        || path.starts_with("docs/spikes/")
        || path.ends_with(".tsv")
        || (path.starts_with("loom/tests/fixtures/") && path.ends_with(".log"))
        || path == "spira-lint/DESIGN.md"
}

/// Split a name or line into its words: alphanumeric runs, cut again at `aB` and `ABc` joins.
fn words(s: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if !b[i].is_ascii_alphanumeric() {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && b[i].is_ascii_alphanumeric() {
            i += 1;
        }
        let mut from = start;
        for k in start + 1..i {
            let (p, c) = (b[k - 1], b[k]);
            let next_lower = k + 1 < i && b[k + 1].is_ascii_lowercase();
            let cut = c.is_ascii_uppercase()
                && (p.is_ascii_lowercase()
                    || p.is_ascii_digit()
                    || (p.is_ascii_uppercase() && next_lower));
            if cut {
                out.push((from, &s[from..k]));
                from = k;
            }
        }
        out.push((from, &s[from..i]));
    }
    out
}

fn phrase_re() -> &'static Regex {
    static PHRASE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    PHRASE.get_or_init(|| {
        Regex::new(r"(?i:\bthe)\s+Sending\b|(?i:\bsending[_-]keys\b)").expect("static regex")
    })
}

/// Every FFX term in `text`, as the term lowercased (`Sin` as written).
pub fn terms_in(text: &str) -> Vec<String> {
    terms_at(text).into_iter().map(|(_, t)| t).collect()
}

/// [`terms_in`], each with its byte offset in `text`.
fn terms_at(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (at, w) in words(text) {
        let lower = w.to_ascii_lowercase();
        if TERMS.iter().any(|(t, _)| *t == lower) {
            out.push((at, lower));
        } else if CASED.iter().any(|(t, _)| *t == w) {
            out.push((at, w.to_string()));
        }
    }
    for m in phrase_re().find_iter(text) {
        let term = if m.as_str().to_ascii_lowercase().contains("keys") {
            "sending_keys"
        } else {
            "the Sending"
        };
        out.push((m.start(), term.into()));
    }
    out
}

/// The unmarked terms of one file's content, each with its line. In Rust a marker comment also
/// excuses the statement or element it annotates, however many lines that is.
fn content_terms(path: &str, src: &[u8]) -> Vec<(usize, String)> {
    let cl = rust::classify(src);
    let covered = path.ends_with(".rs").then(|| {
        Covered::new(&cl, |c| {
            c.windows(LINE_MARKER.len())
                .any(|w| w == LINE_MARKER.as_bytes())
        })
    });
    let mut out = Vec::new();
    let mut start = 0;
    for (i, raw) in src.split(|b| *b == b'\n').enumerate() {
        let line = String::from_utf8_lossy(raw);
        if !line.contains(LINE_MARKER) {
            let kept = terms_at(&line)
                .into_iter()
                .filter(|(at, _)| !covered.as_ref().is_some_and(|c| c.has(start + at)));
            out.extend(kept.map(|(_, t)| (i + 1, t)));
        }
        start += raw.len() + 1;
    }
    out
}

impl FfxVocabulary {
    pub fn with_mode(mode: Result<Mode, String>) -> FfxVocabulary {
        FfxVocabulary {
            mode: Some(mode),
            checked: SyncCell::new(None),
            report: Mutex::new(None),
        }
    }

    #[allow(clippy::type_complexity)]
    fn hits(&self, tree: &Tree) -> Result<(Vec<(String, usize, String)>, usize), LintError> {
        let files = crate::scope(tree, self)?;
        let mut hits = Vec::new();
        for e in &files {
            for t in terms_in(&e.path) {
                hits.push((e.path.clone(), 0, t));
            }
            let Some(src) = tree.content(e) else { continue };
            if src.contains(&0) {
                continue;
            }
            for (line, t) in content_terms(&e.path, src) {
                hits.push((e.path.clone(), line, t));
            }
        }
        Ok((hits, files.len()))
    }
}

impl Rule for FfxVocabulary {
    fn name(&self) -> &'static str {
        NAME
    }

    fn applies_to(&self, e: &Entry) -> bool {
        !exempt(&e.path)
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        let resolved = match &self.mode {
            Some(m) => m.clone(),
            None => spira_config::process::cfg(MODE_KEY).and_then(|v| Mode::parse(&v)),
        };
        let mode = match &resolved {
            Ok(m) => *m,
            Err(e) => pending_mode(tree).ok_or_else(|| LintError::Refused(e.clone()))?,
        };
        let (hits, nfiles) = self.hits(tree)?;
        self.checked.set(Some(nfiles));
        match mode {
            Mode::Enforce => Ok(hits
                .into_iter()
                .map(|(path, line, term)| Finding {
                    rule: NAME,
                    path,
                    line: (line > 0).then_some(line),
                    message: format!("the term \"{term}\""),
                })
                .collect()),
            Mode::Report => {
                let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
                let mut text = String::new();
                for (path, line, term) in &hits {
                    text.push_str(&format!("{NAME}: {path}:{line}:{term}\n"));
                    *counts.entry(term.as_str()).or_default() += 1;
                }
                for (term, n) in &counts {
                    text.push_str(&format!("{NAME}: count {term} {n}\n"));
                }
                text.push_str(&format!(
                    "{NAME}: remaining {} hit(s) in {} file(s) (report mode)\n",
                    hits.len(),
                    nfiles
                ));
                *self.report.lock().unwrap_or_else(|e| e.into_inner()) = Some(text);
                Ok(Vec::new())
            }
        }
    }

    fn report(&self) -> Option<String> {
        self.report
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn checked(&self) -> Option<(usize, String)> {
        self.checked.get().map(|n| (n, "files".into()))
    }

    fn hint(&self) -> &'static str {
        "A Final Fantasy X term is retired from the working vocabulary; use its Norse replacement. \
Line 0 is a hit in the path itself."
    }
}

/// The mode this release's config-delta adds, for a lint run before activation has declared the key.
fn pending_mode(tree: &Tree) -> Option<Mode> {
    let delta = tree.delta_text().ok()??;
    let added = spira_config::delta_added(&delta).ok()?;
    Mode::parse(added.get("spira")?.get("ffx_vocabulary_mode")?.as_str()?).ok()
}

pub fn rules() -> Vec<Box<dyn Rule>> {
    vec![Box::new(FfxVocabulary {
        mode: None,
        checked: SyncCell::new(None),
        report: Mutex::new(None),
    })]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    const ALL: &str = "aeon aeons fayth chamber Maechen Auron summon summoner the Sending sending_keys Sin sphere guardian \
valefor ifrit ixion shiva bahamut anima yojimbo cindy sandy mindy magus";

    fn tree(t: &TempDir, files: &[&str]) -> Tree {
        Tree::from_paths(t.path(), files.iter().copied(), std::iter::empty::<&str>())
    }

    fn fixture() -> TempDir {
        let t = TempDir::new("ffx");
        t.write("src/all.txt", &format!("{ALL}\n"));
        t.write("docs/spikes/old.md", "aeon fayth\n");
        t.write("data/runs.tsv", "aeon\n");
        t.write(
            "src/clean.txt",
            "a sin of omission; summonses; Single; AtmoSphere is split\n",
        );
        t
    }

    #[test_id(t79gz9m)]
    #[test]
    fn undeclared_key_takes_the_value_the_release_delta_adds() {
        let t = fixture();
        t.write(
            "spira/config-delta.toml",
            "[spira]\nffx_vocabulary_mode = \"enforce\"\n",
        );
        let tr = tree(&t, &["src/all.txt", "spira/config-delta.toml"]);
        let r = FfxVocabulary::with_mode(Err("undeclared".into()));
        assert!(!r.check(&tr).unwrap().is_empty());
        let bare = tree(&t, &["src/all.txt"]);
        assert!(r.check(&bare).is_err(), "no delta entry must still refuse");
    }

    #[test_id(ta4ysmi)]
    #[test]
    fn a_fragment_may_add_the_mode_and_two_fragments_that_disagree_read_as_undeclared() {
        let t = fixture();
        t.write(
            "spira/config-delta.d/sp-a.toml",
            "[spira]\nffx_vocabulary_mode = \"enforce\"\n",
        );
        let r = FfxVocabulary::with_mode(Err("undeclared".into()));
        assert!(!r
            .check(&tree(
                &t,
                &["src/all.txt", "spira/config-delta.d/sp-a.toml"]
            ))
            .unwrap()
            .is_empty());
        t.write(
            "spira/config-delta.d/sp-b.toml",
            "[spira]\nffx_vocabulary_mode = \"report\"\n",
        );
        let both = tree(
            &t,
            &[
                "src/all.txt",
                "spira/config-delta.d/sp-a.toml",
                "spira/config-delta.d/sp-b.toml",
            ],
        );
        assert!(both.delta_text().is_err());
        assert!(r.check(&both).is_err());
    }

    #[test_id(tuhsh18)]
    #[test]
    fn enforce_fails_on_every_term_and_report_lists_them_and_exits_clean() {
        let t = fixture();
        let tr = tree(
            &t,
            &[
                "src/all.txt",
                "docs/spikes/old.md",
                "data/runs.tsv",
                "src/clean.txt",
            ],
        );
        let found = FfxVocabulary::with_mode(Ok(Mode::Enforce))
            .check(&tr)
            .unwrap();
        let on_all: Vec<_> = found.iter().filter(|f| f.path == "src/all.txt").collect();
        assert_eq!(on_all.len(), 24, "{on_all:?}");
        assert!(found
            .iter()
            .all(|f| f.path != "docs/spikes/old.md" && f.path != "data/runs.tsv"));
        let r = FfxVocabulary::with_mode(Ok(Mode::Report));
        assert!(r.check(&tr).unwrap().is_empty());
        let text = r.report().unwrap();
        assert!(
            text.contains("ffx-vocabulary: src/all.txt:1:aeons\n")
                && text.contains("count aeon 1\n"),
            "{text}"
        );
        assert!(
            text.contains("ffx-vocabulary: src/all.txt:1:Sin\n") && text.contains("the Sending"),
            "{text}"
        );
        assert!(!text.contains("spikes") && !text.contains("tsv"), "{text}");
    }

    #[test_id(tzzugj4)]
    #[test]
    fn replacement_answers_every_term() {
        for t in terms_in(ALL) {
            assert_eq!(replacement(&t) == NO_REPLACEMENT, t == "magus", "{t}");
        }
        assert_eq!(replacement("aeon"), "dwarf");
        assert_eq!(replacement("Sin"), "Fenrir");
        assert_eq!(replacement("the Sending"), "Hel");
        assert_eq!(replacement("magus"), "(none; rephrase)");
    }

    #[test_id(tk593is)]
    #[test]
    fn lowercase_sin_and_longer_words_are_not_terms() {
        assert_eq!(
            terms_in("a sin; SIN; Single; summonses; chambermaid; sending a message"),
            Vec::<String>::new()
        );
        assert_eq!(
            terms_in("AeonState SPIRA_MAX_AEONS aeon-fence.sh"),
            vec!["aeon", "aeons", "aeon"]
        );
    }

    #[test_id(tn5r96i)]
    #[test]
    fn a_term_in_a_path_is_reported_at_line_zero() {
        let t = TempDir::new("ffx-path");
        t.write("spira/aeon-fence.sh", "echo hi\n");
        let found = FfxVocabulary::with_mode(Ok(Mode::Enforce))
            .check(&tree(&t, &["spira/aeon-fence.sh"]))
            .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].line, found[0].path.as_str()),
            (None, "spira/aeon-fence.sh")
        );
    }

    #[test_id(t6ieo2h)]
    #[test]
    fn an_unreadable_mode_refuses() {
        let t = fixture();
        let r = FfxVocabulary::with_mode(Mode::parse("loud")).check(&tree(&t, &["src/all.txt"]));
        assert!(matches!(r, Err(LintError::Refused(_))));
    }
}
