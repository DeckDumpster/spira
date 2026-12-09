//! `otel-binaries` — every workspace crate that builds a binary depends on `spira-otel`, the one
//! way a component sends OTLP to the metrics store. A crate that does not is listed in
//! counted in `spira-lint/otel-binaries-allow`, which only shrinks: a crate added to the workspace
//! after it was written can never join it.

use std::collections::BTreeSet;

use crate::{Entry, Finding, LintError, Rule, Tree};

pub struct OtelBinaries;

const NAME: &str = "otel-binaries";
const ALLOW_FILE: &str = "spira-lint/otel-binaries-allow";
const ROOT: &str = "Cargo.toml";
const OTEL: &str = "spira-otel";

const HINT: &str = "every component sends OTLP to the metrics store through spira-otel: add the spira-otel \
dependency and push at least the standard run metrics (invocations, duration, outcome), fire-and-forget \
with a short deadline. spira-lint/otel-binaries-allow counts the uninstrumented binaries, only shrinks, \
and takes no new crate.";

fn has_dependency(manifest: &toml::Table, name: &str) -> bool {
    manifest
        .get("dependencies")
        .and_then(|d| d.as_table())
        .is_some_and(|d| d.contains_key(name))
}

fn builds_binary(tree: &Tree, dir: &str, manifest: &toml::Table) -> bool {
    let pre = if dir.is_empty() {
        String::new()
    } else {
        format!("{dir}/")
    };
    manifest.contains_key("bin")
        || tree.entries.iter().any(|e| {
            e.path.strip_prefix(&pre).is_some_and(|r| {
                r == "src/main.rs" || (r.starts_with("src/bin/") && r.ends_with(".rs"))
            })
        })
}

impl Rule for OtelBinaries {
    fn name(&self) -> &'static str {
        NAME
    }

    fn allow_file(&self) -> Option<&'static str> {
        Some(ALLOW_FILE)
    }

    fn allows_sites(&self) -> bool {
        true
    }

    fn applies_to(&self, e: &Entry) -> bool {
        e.path == ROOT
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        crate::scope(tree, self)?;
        let root: toml::Table = tree
            .read_text(ROOT)
            .parse()
            .map_err(|e| LintError::Refused(format!("{ROOT}: {e}")))?;
        let members: BTreeSet<String> = tree
            .workspace_members(&root)
            .ok_or_else(|| {
                LintError::Refused(format!(
                    "{ROOT} has no [workspace] members — nothing to judge"
                ))
            })?
            .into_iter()
            .collect();

        let mut uninstrumented = BTreeSet::new();
        for dir in &members {
            let manifest: toml::Table = tree
                .read_text(&format!("{dir}/Cargo.toml"))
                .parse()
                .map_err(|e| LintError::Refused(format!("{dir}/Cargo.toml: {e}")))?;
            if builds_binary(tree, dir, &manifest) && !has_dependency(&manifest, OTEL) {
                uninstrumented.insert(dir.clone());
            }
        }

        Ok(uninstrumented
            .iter()
            .map(|dir| Finding {
                rule: NAME,
                path: format!("{dir}/Cargo.toml"),
                line: None,
                message: format!("{dir} builds a binary and does not depend on {OTEL} — every component sends OTLP to the metrics store; add the dependency and push the standard run metrics (invocations, duration, outcome)"),
            })
            .collect())
    }

    fn checked(&self) -> Option<(usize, String)> {
        None
    }

    fn hint(&self) -> &'static str {
        HINT
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(OtelBinaries)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn workspace(t: &TempDir, member: &str) -> Vec<String> {
        t.write(
            "Cargo.toml",
            &format!("[workspace]\nmembers = [\"{member}\"]\n"),
        );
        t.write(
            &format!("{member}/Cargo.toml"),
            "[package]\nname = \"c\"\n[dependencies]\n",
        );
        t.write(&format!("{member}/src/main.rs"), "fn main() {}\n");
        [
            "Cargo.toml".to_string(),
            format!("{member}/Cargo.toml"),
            format!("{member}/src/main.rs"),
        ]
        .into()
    }

    fn run(t: &TempDir, files: &[String]) -> Vec<String> {
        let tree = Tree::from_paths(
            t.path(),
            files.iter().cloned(),
            std::iter::empty::<String>(),
        );
        crate::check_allowed(&tree, &OtelBinaries)
            .unwrap()
            .iter()
            .map(|f| f.to_string())
            .collect()
    }

    #[test_id(tx2ips3)]
    #[test]
    fn an_allowed_crate_moved_to_a_new_directory_needs_no_edit_to_the_allow_file() {
        let t = TempDir::new("ob-move");
        t.write(ALLOW_FILE, "1\n");
        assert!(run(&t, &workspace(&t, "old")).is_empty());
        t.remove("old/src/main.rs");
        t.remove("old/Cargo.toml");
        assert!(run(&t, &workspace(&t, "tasks-new")).is_empty());
    }

    #[test_id(tsn9xyy)]
    #[test]
    fn a_crate_beyond_the_count_is_found_and_an_unfilled_count_is_lowered() {
        let t = TempDir::new("ob-count");
        let files = workspace(&t, "old");
        assert_eq!(run(&t, &files).len(), 1);
        t.write(ALLOW_FILE, "1\n");
        assert!(run(&t, &files).is_empty());
        t.write(
            "old/Cargo.toml",
            "[package]\nname = \"c\"\n[dependencies]\nspira-otel = { path = \"../spira-otel\" }\n",
        );
        let got = run(&t, &files);
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0].contains("which now has 0 — remove the line"),
            "{got:?}"
        );
    }

    #[test_id(t6f76i8)]
    #[test]
    fn glob_members_with_an_exclude_judge_exactly_the_crate_directories() {
        let t = crate::testutil::TempDir::new("otel-glob");
        let files = [
            (
                ROOT,
                "[workspace]\nmembers = [\"*\", \"cockpit/*\"]\nexclude = [\"skip\"]\n",
            ),
            ("a/Cargo.toml", "[package]\nname = \"a\"\n"),
            ("a/src/main.rs", "fn main() {}\n"),
            ("cockpit/ops/Cargo.toml", "[package]\nname = \"ops\"\n"),
            ("cockpit/ops/src/main.rs", "fn main() {}\n"),
            ("skip/Cargo.toml", "[package]\nname = \"skip\"\n"),
            ("skip/src/main.rs", "fn main() {}\n"),
            ("nodir/src/main.rs", "fn main() {}\n"),
        ];
        for (path, text) in &files {
            t.write(path, text);
        }
        let tree = Tree::from_paths(
            t.path(),
            files.iter().map(|(p, _)| *p),
            std::iter::empty::<&str>(),
        );
        let got: Vec<String> = OtelBinaries
            .check(&tree)
            .unwrap()
            .iter()
            .map(|f| f.path.clone())
            .collect();
        assert_eq!(got, ["a/Cargo.toml", "cockpit/ops/Cargo.toml"], "{got:?}");
    }
}
