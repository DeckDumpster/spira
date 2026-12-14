//! `new-shell-suite` — a `spira/test-*.sh` the base does not hold is refused: the round reads
//! it as a corpus suite that owes a verdict.

use std::collections::BTreeSet;

use crate::{direct_child, is_suite, Entry, Finding, LintError, Rule, Tree};

const NAME: &str = "new-shell-suite";

pub struct NewShellSuite;

fn suites_at(tree: &Tree, rev: &str) -> Result<BTreeSet<String>, LintError> {
    let names = tree
        .git(&["ls-tree", "--name-only", rev, "--", "spira/"])
        .map_err(|e| LintError::Refused(format!("could not read the base {rev}: {e}")))?;
    Ok(String::from_utf8_lossy(&names)
        .lines()
        .filter(|p| is_suite(p))
        .map(str::to_string)
        .collect())
}

impl Rule for NewShellSuite {
    fn name(&self) -> &'static str {
        NAME
    }

    // Wider than suites: a tree with none is the goal, not an empty scope.
    fn applies_to(&self, e: &Entry) -> bool {
        direct_child(&e.path, "spira").is_some()
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        let held = suites_at(tree, &tree.base_commit()?)?;
        Ok(crate::scope(tree, self)?
            .into_iter()
            .filter(|e| is_suite(&e.path) && !held.contains(&e.path))
            .filter(|e| tree.content(e).is_some())
            .map(|e| Finding {
                rule: NAME,
                path: e.path.clone(),
                line: None,
                message: "a new shell suite. The round reads every spira/test-*.sh as a corpus \
                          suite and abandons itself unjudged when one leaves no verdict, and \
                          §1.381 law-no-new-shell-test-suites forbids a new one — rename the file \
                          so it does not match spira/test-*.sh, or write the test in Rust"
                    .into(),
            })
            .collect())
    }

    fn hint(&self) -> &'static str {
        "Add no spira/test-*.sh: name a script that is not a test otherwise, and write a test in Rust."
    }
}

pub fn rules() -> Vec<Box<dyn Rule>> {
    vec![Box::new(NewShellSuite)]
}
