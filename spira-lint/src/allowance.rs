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
    let allowed = parse(file, &tree.read_text(file))?;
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
    let base = base_allowed(tree, file)?;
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

/// What the branch's base allowed, when there is a base whose file is a count list this module wrote (an older list of paths has no count to compare); a count list that does not read is a refusal.
fn base_allowed(tree: &Tree, file: &str) -> Result<Option<Allowed>, LintError> {
    let Ok(base) = tree.base_commit() else {
        return Ok(None);
    };
    match tree.show(&base, file) {
        Some(text) if text.contains(FORM) => parse(file, &text).map(Some),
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
