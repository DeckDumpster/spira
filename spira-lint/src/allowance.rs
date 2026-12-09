//! A rule's allowance for the sites that predate it: how many, not where. The allowed code
//! may move or be renamed and the allowance still finds it. The count only shrinks: it may not
//! exceed what the branch's base allowed, and it is exact against the tree.
//!
//! An allow file holds `<count>` or `<count> <key>` per line; the key is a class the rule
//! chooses for a finding (a variable name, a state class) and is absent for most rules.

use std::collections::BTreeMap;

use crate::{Finding, LintError, Rule, Tree};

/// The shape of an allow list that still names files, read until the lists are converted to counts.
#[derive(Clone, Copy)]
pub enum Legacy {
    /// `<path>`: every site in the file is allowed.
    Paths,
    /// `<count> <path> [<note>]`.
    CountPath,
    /// `<key> <path>`: every site of the key in the file is allowed.
    KeyPath,
    /// `<count> <key> <path>`.
    CountKeyPath,
    /// `<path>:<key> <note>`: every site of the key in the file is allowed.
    PathColonKey,
}

impl Legacy {
    /// Whether `text` is in this per-file shape: a count list keeps no path, so a line with one is not a count.
    fn names_files(self, text: &str) -> bool {
        crate::allow_lines(text).iter().any(|l| {
            let mut w = l.split_whitespace();
            let first_is_count = w
                .next()
                .is_some_and(|t| t.bytes().all(|b| b.is_ascii_digit()));
            let words = l.split_whitespace().count();
            match self {
                Legacy::Paths | Legacy::KeyPath | Legacy::PathColonKey => !first_is_count,
                Legacy::CountPath => words >= 2,
                Legacy::CountKeyPath => words >= 3,
            }
        })
    }
}

struct Entry {
    line: usize,
    key: String,
    path: String,
    count: Option<usize>,
}

fn legacy_entries(form: Legacy, text: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    for (i, l) in text.lines().enumerate() {
        let t = l.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let w: Vec<&str> = t.split_whitespace().collect();
        let at = |n: usize| w.get(n).copied().unwrap_or_default().to_string();
        let count = |n: usize| at(n).parse::<usize>().ok();
        let (key, path, count) = match form {
            Legacy::Paths => (String::new(), at(0), None),
            Legacy::CountPath => (String::new(), at(1), count(0)),
            Legacy::KeyPath => (at(0), at(1), None),
            Legacy::CountKeyPath => (at(1), at(2), count(0)),
            Legacy::PathColonKey => {
                let (p, k) = w[0].split_once(':').unwrap_or((w[0], ""));
                (k.to_string(), p.to_string(), None)
            }
        };
        out.push(Entry {
            line: i + 1,
            key,
            path,
            count,
        });
    }
    out
}

fn apply_legacy(
    rule: &dyn Rule,
    file: &'static str,
    form: Legacy,
    text: &str,
    found: Vec<Finding>,
) -> Vec<Finding> {
    let entries = legacy_entries(form, text);
    let mut sites = BTreeMap::<(String, String), Vec<Finding>>::new();
    let mut out = Vec::new();
    for f in found {
        if rule.counts_as_site(&f) {
            sites
                .entry((rule.allowance_key(&f), f.path.clone()))
                .or_default()
                .push(f);
        } else {
            out.push(f);
        }
    }
    let against = |line: usize, message: String| Finding {
        rule: rule.name(),
        path: file.to_string(),
        line: Some(line),
        message,
    };
    for e in &entries {
        let now = sites
            .get(&(e.key.clone(), e.path.clone()))
            .map_or(0, Vec::len);
        match e.count {
            Some(n) if now > 0 && now < n => out.push(against(
                e.line,
                format!("allows {n} for {}, which now has {now} — lower it to {now} (the list only shrinks)", e.path),
            )),
            _ if now == 0 => out.push(against(
                e.line,
                format!("lists {}, which no longer needs an exception — remove the line (the list only shrinks)", e.path),
            )),
            _ => {}
        }
    }
    for ((key, path), fs) in sites {
        let entry = entries.iter().find(|e| e.key == key && e.path == path);
        let over = match entry {
            None => true,
            Some(e) => e.count.is_some_and(|n| fs.len() > n),
        };
        if !over {
            continue;
        }
        let note = match entry.and_then(|e| e.count) {
            Some(n) => format!(" ({n} allowed, {} found)", fs.len()),
            None => String::new(),
        };
        out.extend(fs.into_iter().map(|mut f| {
            f.message.push_str(&note);
            f
        }));
    }
    out
}

const FORM: &str = "how many sites the rule allows, as `<count>` or `<count> <key>`";

/// Allowed counts per key, each with the line it was read from.
pub type Allowed = BTreeMap<String, (usize, usize)>;

pub fn parse(file: &str, text: &str) -> Result<Allowed, LintError> {
    let mut out = Allowed::new();
    for (i, l) in text.lines().enumerate() {
        let t = l.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let bad = |reason: &str| LintError::BadAllow {
            file: file.to_string(),
            line: i + 1,
            reason: reason.to_string(),
        };
        let (count, key) = t.split_once(char::is_whitespace).unwrap_or((t, ""));
        let n: usize = count
            .parse()
            .map_err(|_| bad("want `<count>` or `<count> <key>`"))?;
        if n == 0 {
            return Err(bad("a count of 0 is a line to delete"));
        }
        if out.insert(key.trim().to_string(), (n, i + 1)).is_some() {
            return Err(bad("key listed twice"));
        }
    }
    Ok(out)
}

pub fn render(rule: &str, found: &[Finding], key: impl Fn(&Finding) -> String) -> String {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for f in found {
        *counts.entry(key(f)).or_default() += 1;
    }
    let mut s = format!(
        "# {rule}: {FORM}. Generated:\n\
# spira-lint --only {rule} --emit-allow.\n\
#\n\
# SHRINK-ONLY. The count goes down as sites are fixed; it is never raised for new code.\n"
    );
    for (k, n) in counts {
        if k.is_empty() {
            s.push_str(&format!("{n}\n"));
        } else {
            s.push_str(&format!("{n} {k}\n"));
        }
    }
    s
}

/// `rule`'s findings with its allowance applied: the sites of a key within its count are
/// dropped and the sites of a key over it are all kept. A count the sites no longer fill, or
/// one above what the branch's base allowed, is a finding against the allow file.
pub fn apply(
    tree: &Tree,
    rule: &dyn Rule,
    file: &'static str,
    found: Vec<Finding>,
) -> Result<Vec<Finding>, LintError> {
    let text = tree.read_text(file);
    if let Some(form) = rule.legacy_form() {
        if form.names_files(&text) {
            return Ok(apply_legacy(rule, file, form, &text, found));
        }
    }
    let allowed = parse(file, &text)?;
    let (mut sites, mut out) = (BTreeMap::<String, Vec<Finding>>::new(), Vec::new());
    for f in found {
        if rule.counts_as_site(&f) {
            sites.entry(rule.allowance_key(&f)).or_default().push(f);
        } else {
            out.push(f);
        }
    }
    let against = |line: usize, message: String| Finding {
        rule: rule.name(),
        path: file.to_string(),
        line: Some(line),
        message,
    };
    let label = |k: &str| {
        if k.is_empty() {
            "sites".to_string()
        } else {
            format!("sites of {k}")
        }
    };
    let base = base_allowed(tree, rule, file)?;
    for (k, (n, line)) in &allowed {
        let now = sites.get(k).map_or(0, Vec::len);
        if now < *n {
            let fix = if now == 0 {
                "remove the line".to_string()
            } else {
                format!("lower it to {now}")
            };
            out.push(against(
                *line,
                format!(
                    "allows {n} {}, which now has {now} — {fix} (the list only shrinks)",
                    label(k)
                ),
            ));
        }
        if let Some(b) = &base {
            let was = b.get(k).map_or(0, |a| a.0);
            if *n > was {
                out.push(against(
                    *line,
                    format!(
                        "allows {n} {}, and the base allowed {was} — the list only shrinks",
                        label(k)
                    ),
                ));
            }
        }
    }
    for (k, fs) in sites {
        let n = allowed.get(&k).map_or(0, |a| a.0);
        if fs.len() <= n {
            continue;
        }
        let note = if n == 0 {
            String::new()
        } else {
            format!(" ({n} allowed, {} found)", fs.len())
        };
        out.extend(fs.into_iter().map(|mut f| {
            f.message.push_str(&note);
            f
        }));
    }
    Ok(out)
}

/// What the branch's base allowed, when there is a base whose file is a count list (an older list of paths has no count to compare); a count list that does not read is a refusal.
fn base_allowed(tree: &Tree, rule: &dyn Rule, file: &str) -> Result<Option<Allowed>, LintError> {
    let Ok(base) = tree.base_commit() else {
        return Ok(None);
    };
    match tree.show(&base, file) {
        Some(text) if !rule.legacy_form().is_some_and(|f| f.names_files(&text)) => {
            parse(file, &text).map(Some)
        }
        _ => Ok(None),
    }
}

/// The allow file's text for the tree as it stands: what `--emit-allow` prints.
pub fn render_allowed(tree: &Tree, rule: &dyn Rule) -> Result<String, LintError> {
    let sites: Vec<Finding> = rule
        .check(tree)?
        .into_iter()
        .filter(|f| rule.counts_as_site(f))
        .collect();
    Ok(render(rule.name(), &sites, |f| rule.allowance_key(f)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use crate::Entry;

    struct Planted(Legacy);

    impl Rule for Planted {
        fn name(&self) -> &'static str {
            "planted"
        }
        fn allow_file(&self) -> Option<&'static str> {
            Some("allow")
        }
        fn allows_sites(&self) -> bool {
            true
        }
        fn legacy_form(&self) -> Option<Legacy> {
            Some(self.0)
        }
        fn allowance_key(&self, f: &Finding) -> String {
            match self.0 {
                Legacy::Paths | Legacy::CountPath => String::new(),
                _ => f.message.clone(),
            }
        }
        fn applies_to(&self, _: &Entry) -> bool {
            true
        }
        fn hint(&self) -> &'static str {
            "planted"
        }
        fn check(&self, _: &Tree) -> Result<Vec<Finding>, LintError> {
            Ok(["a.rs", "a.rs", "b.rs"]
                .iter()
                .map(|p| Finding {
                    rule: "planted",
                    path: p.to_string(),
                    line: Some(1),
                    message: "k".into(),
                })
                .collect())
        }
    }

    fn judged(form: Legacy, list: &str) -> Vec<String> {
        let t = TempDir::new("allowance-legacy");
        t.write("allow", list);
        let tree = Tree::from_paths(t.path(), ["allow"], std::iter::empty::<&str>());
        crate::check_allowed(&tree, &Planted(form))
            .unwrap()
            .iter()
            .map(|f| f.to_string())
            .collect()
    }

    #[test_id(tjvve11)]
    #[test]
    fn a_list_that_still_names_files_is_read_by_file_in_every_shape() {
        let shapes = [
            (Legacy::Paths, "a.rs\nb.rs\n", "a.rs\n"),
            (Legacy::CountPath, "2 a.rs\n1 b.rs sp-note\n", "2 a.rs\n"),
            (Legacy::KeyPath, "k a.rs\nk b.rs\n", "k a.rs\n"),
            (Legacy::CountKeyPath, "2 k a.rs\n1 k b.rs\n", "2 k a.rs\n"),
            (
                Legacy::PathColonKey,
                "a.rs:k why\nb.rs:k why\n",
                "a.rs:k why\n",
            ),
        ];
        for (form, whole, partial) in shapes {
            assert_eq!(judged(form, whole), Vec::<String>::new(), "{whole:?}");
            let got = judged(form, partial);
            assert_eq!(got.len(), 1, "{partial:?}: {got:?}");
            assert!(got[0].starts_with("planted: b.rs:1: k"), "{got:?}");
        }
        let got = judged(Legacy::CountPath, "3 a.rs\n1 b.rs\n");
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0].contains("allows 3 for a.rs, which now has 2 — lower it to 2"),
            "{got:?}"
        );
        let got = judged(Legacy::Paths, "a.rs\nb.rs\ngone.rs\n");
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0].contains("lists gone.rs, which no longer needs an exception"),
            "{got:?}"
        );
        let got = judged(Legacy::CountPath, "1 a.rs\n1 b.rs\n");
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got[0].ends_with("(1 allowed, 2 found)"), "{got:?}");
    }
}
