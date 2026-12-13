//! A rule's allowance for the sites that predate it: how many, not where. The allowed code
//! may move or be renamed and the allowance still finds it. The count only shrinks: it may not
//! exceed what the branch's base allowed, and it is exact against the tree.
//!
//! An allow file holds `<count>` or `<count> <key>` per line; the key is a class the rule
//! chooses for a finding (a variable name, a state class) and is absent for most rules.

use std::collections::BTreeMap;

use crate::{Finding, LintError, Rule, Tree};

pub(crate) const FORM: &str = "how many sites the rule allows, as `<count>` or `<count> <key>`";

/// Allowed counts per key, each with the line it was read from.
pub type Allowed = BTreeMap<String, (usize, usize)>;

/// What a rule's allow lines may carry after the count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keys {
    None,
    Word,
    Phrase,
}

impl Keys {
    fn of(rule: &dyn Rule) -> Keys {
        match (rule.counts_by_key(), rule.keys_are_phrases()) {
            (false, _) => Keys::None,
            (true, false) => Keys::Word,
            (true, true) => Keys::Phrase,
        }
    }
}

/// A line of any other shape is refused, a path among them: a rule that keeps one count takes no key.
pub fn parse(file: &str, text: &str, keys: Keys) -> Result<Allowed, LintError> {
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
        let key = key.trim();
        let n: usize = count
            .parse()
            .ok()
            .filter(|_| keys == Keys::Phrase || !key.contains(char::is_whitespace))
            .ok_or_else(|| bad("want `<count>` or `<count> <key>`"))?;
        if keys == Keys::None && !key.is_empty() {
            return Err(bad("this rule keeps one count: want `<count>`"));
        }
        if n == 0 {
            return Err(bad("a count of 0 is a line to delete"));
        }
        if out.insert(key.to_string(), (n, i + 1)).is_some() {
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
    let allowed = parse(file, &tree.read_text(file), Keys::of(rule))?;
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

/// What the branch's base allowed. A base list that reads is compared; one that does not is a
/// refusal when it carries the generated header, and otherwise a list of paths from before counts.
fn base_allowed(tree: &Tree, rule: &dyn Rule, file: &str) -> Result<Option<Allowed>, LintError> {
    let Ok(base) = tree.base_commit() else {
        return Ok(None);
    };
    let Some(text) = tree.show(&base, file) else {
        return Ok(None);
    };
    match parse(file, &text, Keys::of(rule)) {
        Ok(allowed) => Ok(Some(allowed)),
        Err(e) if text.contains(FORM) => Err(e),
        Err(_) => Ok(None),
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

    struct Planted {
        keyed: bool,
    }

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
        fn counts_by_key(&self) -> bool {
            self.keyed
        }
        fn allowance_key(&self, f: &Finding) -> String {
            if self.keyed {
                f.message.clone()
            } else {
                String::new()
            }
        }
        fn applies_to(&self, _: &Entry) -> bool {
            true
        }
        fn hint(&self) -> &'static str {
            "planted"
        }
        fn check(&self, _: &Tree) -> Result<Vec<Finding>, LintError> {
            Ok(vec![Finding {
                rule: "planted",
                path: "a.rs".into(),
                line: Some(1),
                message: "k".into(),
            }])
        }
    }

    fn judged(keyed: bool, list: &str) -> Result<Vec<Finding>, LintError> {
        let t = TempDir::new("allowance-form");
        t.write("allow", list);
        let tree = Tree::from_paths(t.path(), ["allow"], std::iter::empty::<&str>());
        crate::check_allowed(&tree, &Planted { keyed })
    }

    #[test_id(tgywkfl)]
    #[test]
    fn a_line_that_names_a_file_is_refused_as_a_malformed_allow_line() {
        assert!(judged(false, "1\n").unwrap().is_empty());
        assert!(judged(true, "1 k\n").unwrap().is_empty());
        let per_path = [
            (false, "a.rs\n"),
            (false, "1 a.rs\n"),
            (false, "1 a.rs sp-note\n"),
            (true, "k a.rs\n"),
            (true, "1 k a.rs\n"),
            (true, "a.rs:k why\n"),
        ];
        for (keyed, list) in per_path {
            assert!(
                matches!(
                    judged(keyed, list),
                    Err(LintError::BadAllow { line: 1, .. })
                ),
                "{list:?}"
            );
        }
    }
}
