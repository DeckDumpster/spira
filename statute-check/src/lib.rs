//! The statutes in force that govern a decision. The shelf is the statute directory itself, one
//! `<slug>.txt` per statute; nothing here names a statute. A vocabulary file of synonym sets
//! bridges the words a decision uses to the words a statute uses.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod chat;
pub mod doors;
pub mod hook;
pub mod mender_fence;
pub mod ruling;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Debug, Clone, PartialEq)]
pub struct Statute {
    pub slug: String,
    pub text: String,
    /// The ruling's `--answers` sentences: ranked with the text, never shown as it.
    pub answers: Vec<String>,
    /// The words of the ruling's stored cases: ranked with the text, never shown as it.
    pub cases: Vec<String>,
}

impl Statute {
    fn sentences(&self) -> String {
        self.answers
            .iter()
            .chain(&self.cases)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// How many statutes a ranking returns unless `--max` says otherwise.
pub const DEFAULT_MAX: usize = 5;

#[derive(Debug, Clone, PartialEq)]
pub struct Ranked {
    pub statute: Statute,
    pub score: f64,
}

const STOP: &[&str] = &[
    "the", "and", "for", "with", "that", "this", "from", "into", "are", "was", "were", "has",
    "have", "had", "not", "but", "its", "their", "then", "than", "when", "while", "which", "who",
    "what", "any", "all", "each", "one", "two", "may", "must", "can", "will", "would", "should",
    "also", "only", "own", "per", "via", "run", "use", "used", "using", "after", "before", "does",
    "did", "out", "off", "too", "now", "bin",
];

/// Every `law-<slug>.txt` in `dir`, with its ruling record, and every ruling entered by pointer;
/// an unreadable or empty shelf is an error, never "nothing governs".
pub fn load_shelf(dir: &Path) -> Result<Vec<Statute>, String> {
    let rd = std::fs::read_dir(dir)
        .map_err(|e| format!("cannot read the statute shelf {}: {e}", dir.display()))?;
    let mut out = Vec::new();
    let mut rulings = BTreeMap::new();
    for ent in rd.flatten() {
        let p = ent.path();
        if p.extension().and_then(|e| e.to_str()) != Some("txt") {
            continue;
        }
        let Some(name) = p.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let (slug, annotation) = match name.strip_prefix(ruling::PREFIX) {
            Some(slug) => (slug, true),
            None => (name, false),
        };
        if !slug.starts_with("law-") {
            continue;
        }
        let text =
            std::fs::read_to_string(&p).map_err(|e| format!("cannot read {}: {e}", p.display()))?;
        if !annotation {
            out.push(Statute {
                slug: slug.to_string(),
                text: text.trim().to_string(),
                answers: Vec::new(),
                cases: Vec::new(),
            });
            continue;
        }
        match ruling::Ruling::parse(&text) {
            Ok(r) => {
                rulings.insert(slug.to_string(), r);
            }
            Err(e) => eprintln!("statute-check: {}: {e}; ranked without it", p.display()),
        }
    }
    for s in &mut out {
        if let Some(r) = rulings.remove(&s.slug) {
            s.answers = r.answers;
            s.cases = r.cases.into_iter().map(|c| c.words).collect();
        }
    }
    for (slug, r) in rulings {
        if let Some(text) = r.pointed_text() {
            out.push(Statute {
                slug,
                text,
                answers: r.answers,
                cases: r.cases.into_iter().map(|c| c.words).collect(),
            });
        }
    }
    if out.is_empty() {
        return Err(format!(
            "the statute shelf {} holds no statute; an empty shelf is not a pass",
            dir.display()
        ));
    }
    out.sort_by(|a, b| a.slug.cmp(&b.slug));
    Ok(out)
}

/// Synonym sets, one per line: `a b c`. Any word of a set stands for every other. `#` comments.
#[derive(Debug, Default, Clone)]
pub struct Vocab(Vec<BTreeSet<String>>);

impl Vocab {
    pub fn parse(text: &str) -> Vocab {
        let sets = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|l| l.split_whitespace().map(stem).collect::<BTreeSet<_>>())
            .filter(|s| s.len() > 1)
            .collect();
        Vocab(sets)
    }

    pub fn load(path: &Path) -> Result<Vocab, String> {
        std::fs::read_to_string(path)
            .map(|t| Vocab::parse(&t))
            .map_err(|e| format!("cannot read the vocabulary {}: {e}", path.display()))
    }

    fn related(&self, term: &str) -> BTreeSet<&str> {
        self.0
            .iter()
            .filter(|s| s.contains(term))
            .flatten()
            .map(String::as_str)
            .filter(|w| *w != term)
            .collect()
    }
}

fn stem(w: &str) -> String {
    let w = w.to_ascii_lowercase();
    for suf in ["ing", "ed", "es", "s"] {
        if w.len() > suf.len() + 3 && w.ends_with(suf) {
            return w[..w.len() - suf.len()].to_string();
        }
    }
    w
}

fn terms(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| w.len() >= 3 && !STOP.contains(&w.to_ascii_lowercase().as_str()))
        .map(stem)
        .collect()
}

fn counts(ts: &[String]) -> BTreeMap<&str, usize> {
    let mut m = BTreeMap::new();
    for t in ts {
        *m.entry(t.as_str()).or_insert(0) += 1;
    }
    m
}

const SLUG_WEIGHT: f64 = 3.0;
const RELATED_WEIGHT: f64 = 0.6;
const RELATED_CAP: f64 = 2.0;
/// A statute must reach this share of the best score to be returned.
const KEEP_SHARE: f64 = 0.4;

/// The statutes governing `query`, best first, at most `max`. Empty when no word of the query
/// reaches any statute.
pub fn rank(shelf: &[Statute], vocab: &Vocab, query: &str, max: usize) -> Vec<Ranked> {
    rank_over(shelf, vocab, query, max, false)
}

/// The rulings that may already answer `query`: those whose `--answers` sentences or stored
/// cases match it first, then those that match by slug or text, at most `max`.
pub fn candidates(shelf: &[Statute], vocab: &Vocab, query: &str, max: usize) -> Vec<Ranked> {
    let mut out = rank_over(shelf, vocab, query, max, true);
    for r in rank_over(shelf, vocab, query, max, false) {
        if !out.iter().any(|o| o.statute.slug == r.statute.slug) {
            out.push(r);
        }
    }
    out.truncate(max);
    out
}

fn rank_over(
    shelf: &[Statute],
    vocab: &Vocab,
    query: &str,
    max: usize,
    answers_only: bool,
) -> Vec<Ranked> {
    let shelf: Vec<Statute> = if answers_only {
        shelf
            .iter()
            .filter(|s| !s.answers.is_empty() || !s.cases.is_empty())
            .cloned()
            .collect()
    } else {
        shelf.to_vec()
    };
    let shelf = &shelf[..];
    let qterms = terms(query);
    let mut weights: BTreeMap<String, f64> = BTreeMap::new();
    for t in &qterms {
        let w = weights.entry(t.clone()).or_insert(0.0);
        *w = w.max(1.0);
    }
    for t in &qterms {
        for r in vocab.related(t) {
            let w = weights.entry(r.to_string()).or_insert(0.0);
            *w = (*w + RELATED_WEIGHT).min(RELATED_CAP);
        }
    }
    let docs: Vec<(Vec<String>, Vec<String>)> = shelf
        .iter()
        .map(|s| {
            if answers_only {
                return (Vec::new(), terms(&s.sentences()));
            }
            (
                terms(&s.slug.trim_start_matches("law-").replace('-', " ")),
                terms(&format!("{}\n{}", s.text, s.sentences())),
            )
        })
        .collect();
    let n = shelf.len() as f64;
    let df = |t: &str| {
        docs.iter()
            .filter(|(sl, tx)| sl.iter().chain(tx).any(|x| x == t))
            .count() as f64
    };
    let mut scored: Vec<Ranked> = Vec::new();
    for (s, (slug_terms, text_terms)) in shelf.iter().zip(&docs) {
        let tf = counts(text_terms);
        let mut score = 0.0;
        for (t, w) in &weights {
            let idf = (1.0 + n / (1.0 + df(t))).ln();
            let in_text = tf.get(t.as_str()).copied().unwrap_or(0);
            if in_text > 0 {
                score += w * idf * (1.0 + (in_text as f64).ln());
            }
            if slug_terms.contains(t) {
                score += w * idf * SLUG_WEIGHT;
            }
        }
        if score > 0.0 {
            scored.push(Ranked {
                statute: s.clone(),
                score,
            });
        }
    }
    scored.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.statute.slug.cmp(&b.statute.slug))
    });
    let best = scored.first().map_or(0.0, |r| r.score);
    scored.retain(|r| r.score >= best * KEEP_SHARE);
    scored.truncate(max);
    scored
}

/// Whether `words` put `slug` among the statutes a ranking with the default settings returns.
pub fn finds(shelf: &[Statute], vocab: &Vocab, slug: &str, words: &str) -> bool {
    rank(shelf, vocab, words, DEFAULT_MAX)
        .iter()
        .any(|r| r.statute.slug == slug)
}

pub fn render(hits: &[Ranked]) -> String {
    hits.iter()
        .map(|h| format!("{}\n{}\n", h.statute.slug, h.statute.text))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn law(slug: &str, text: &str, answers: &[&str]) -> Statute {
        Statute {
            slug: slug.into(),
            text: text.into(),
            answers: answers.iter().map(|a| a.to_string()).collect(),
            cases: Vec::new(),
        }
    }

    #[test_id(tcn4d02)]
    #[test]
    fn a_stored_case_finds_its_ruling_by_both_lookups() {
        let q = "relocate the toolchain onto another disk";
        let mut ruling = law("law-placement", "Follow the model.", &[]);
        let filler = [
            law("law-other", "Pause the queue when drained.", &[]),
            law("law-more", "Land the branch before repair.", &[]),
        ];
        let mut shelf = vec![ruling.clone(), filler[0].clone(), filler[1].clone()];
        let vocab = Vocab::default();
        assert!(!finds(&shelf, &vocab, "law-placement", q));
        assert!(candidates(&shelf, &vocab, q, DEFAULT_MAX).is_empty());
        ruling.cases = vec![q.to_string()];
        shelf[0] = ruling;
        assert!(finds(&shelf, &vocab, "law-placement", q));
        assert_eq!(
            candidates(&shelf, &vocab, q, DEFAULT_MAX)[0].statute.slug,
            "law-placement"
        );
        assert!(!render(&rank(&shelf, &vocab, q, DEFAULT_MAX)).contains(q));
    }

    #[test_id(tcn4d01)]
    #[test]
    fn a_ruling_whose_answers_match_is_listed_ahead_of_one_matching_by_text() {
        let shelf = vec![
            law(
                "law-aaa-text",
                "Proposals to expand the volume are refused outright, volume volume volume.",
                &[],
            ),
            law(
                "law-zzz-answers",
                "Unrelated wording.",
                &["whether to expand the volume"],
            ),
        ];
        let q = "expand the volume";
        let plain = rank(&shelf, &Vocab::default(), q, DEFAULT_MAX);
        assert_eq!(plain[0].statute.slug, "law-aaa-text", "control: text leads");
        let got = candidates(&shelf, &Vocab::default(), q, DEFAULT_MAX);
        assert_eq!(got[0].statute.slug, "law-zzz-answers");
        assert_eq!(got.len(), 2);
        assert!(candidates(&shelf, &Vocab::default(), "zebra", DEFAULT_MAX).is_empty());
    }
}
