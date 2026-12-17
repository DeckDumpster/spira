//! Every top-level directory is a member of a group document under `docs/components/`.

use std::collections::BTreeSet;

/// The first cell of each row under `## Members`, up to the next heading, without backticks
/// or a trailing `/`. Nothing else in the document counts.
fn members(doc: &str) -> Vec<String> {
    let mut rows = doc
        .lines()
        .skip_while(|l| l.trim_end() != "## Members")
        .skip(1)
        .take_while(|l| !l.starts_with('#'))
        .filter_map(|l| l.strip_prefix('|'));
    // The header and the rule under it.
    rows.by_ref().take(2).for_each(drop);
    rows.filter_map(|r| r.split('|').next())
        .map(|c| c.trim().trim_matches('`').trim_end_matches('/').to_string())
        .collect()
}

fn offenders(top: &[String], docs: &[String], is_dir: &dyn Fn(&str) -> bool) -> Vec<String> {
    let listed: BTreeSet<String> = docs.iter().flat_map(|d| members(d)).collect();
    let unlisted = top
        .iter()
        .filter(|d| !d.starts_with('.') && *d != "docs" && !listed.contains(*d))
        .map(|d| format!("{d}: in no group document's member list"));
    let gone = listed
        .iter()
        .filter(|m| !is_dir(m))
        .map(|m| format!("{m}: a member row names no directory"));
    unlisted.chain(gone).collect()
}

#[test_id(tgd4mbr)]
#[test]
fn every_top_level_directory_is_in_a_member_list_and_every_member_exists() {
    let root = spira_test_support::manifest_dir().join("..");
    let components = spira_test_support::manifest_dir().join("../docs/components");
    let ignored = std::fs::read_to_string(root.join(".gitignore")).unwrap();
    // Build output in a checkout is no part of the tree.
    let ignored: BTreeSet<&str> = ignored
        .lines()
        .filter_map(|l| l.strip_suffix('/'))
        .map(|l| l.trim_start_matches('/'))
        .collect();
    let top: Vec<String> = std::fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| e.file_type().unwrap().is_dir())
        .map(|e| e.file_name().into_string().unwrap())
        .filter(|d| !ignored.contains(d.as_str()))
        .collect();
    let docs: Vec<String> = std::fs::read_dir(components)
        .unwrap()
        .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
        .collect();
    assert!(docs.iter().any(|d| !members(d).is_empty()));
    let found = offenders(&top, &docs, &|m| root.join(m).is_dir());
    assert!(found.is_empty(), "\n{}", found.join("\n"));
}

#[test_id(tgd7prs)]
#[test]
fn a_directory_named_only_in_prose_or_another_rows_description_is_not_a_member() {
    let doc = "`prose` hosts it.\n\n## Members\n\n| Crate | What |\n|---|---|\n\
               | `a/` | composed over `described` |\n\n## Other\n\n| `elsewhere` | x |\n";
    let top = ["a", "prose", "described", "elsewhere", ".git", "docs"].map(String::from);
    let found = offenders(&top, &[doc.to_string()], &|_| true);
    assert_eq!(
        found,
        ["prose", "described", "elsewhere"]
            .map(|d| format!("{d}: in no group document's member list"))
    );
    assert_eq!(
        offenders(&[], &[doc.to_string()], &|_| false),
        ["a: a member row names no directory"]
    );
}
