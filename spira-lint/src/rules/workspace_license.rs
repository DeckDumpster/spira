//! `workspace-license` — every workspace crate is licensed Apache-2.0, and the root carries the
//! licence text and a NOTICE, which the release tarball packs because git tracks them.

use std::collections::BTreeSet;

use crate::{Finding, LintError, Rule, Tree};

pub struct WorkspaceLicense;

const NAME: &str = "workspace-license";
const ROOT: &str = "Cargo.toml";
const SPDX: &str = "Apache-2.0";

const HINT: &str = "give the crate `license.workspace = true` (the root [workspace.package] sets \
Apache-2.0), and keep the unmodified Apache License 2.0 text in LICENSE and a NOTICE at the root";

/// FNV-1a over the licence text with whitespace collapsed; any edit to a clause changes it.
const LICENSE_FNV: u64 = 0x8142395774dbd300;

fn fnv(text: &str) -> u64 {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
        })
}

fn parse(path: &str, text: &str) -> Result<toml::Table, LintError> {
    text.parse()
        .map_err(|e| LintError::Refused(format!("{path}: {e}")))
}

fn finding(path: &str, message: String) -> Finding {
    Finding {
        rule: NAME,
        path: path.to_string(),
        line: None,
        message,
    }
}

fn license_of<'a>(package: &'a toml::Value, inherited: Option<&'a str>) -> Option<&'a str> {
    match package.get("license")? {
        toml::Value::String(s) => Some(s),
        t if t.get("workspace").and_then(|w| w.as_bool()) == Some(true) => inherited,
        _ => None,
    }
}

impl Rule for WorkspaceLicense {
    fn name(&self) -> &'static str {
        NAME
    }

    fn applies_to(&self, e: &crate::Entry) -> bool {
        e.path == ROOT
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        crate::scope(tree, self)?;
        let root = parse(ROOT, &tree.read_text(ROOT))?;
        let members: BTreeSet<String> = tree
            .workspace_members(&root)
            .unwrap_or_default()
            .into_iter()
            .collect();
        if members.is_empty() {
            return Err(LintError::Refused(format!(
                "{ROOT} has no [workspace] members — nothing to judge"
            )));
        }
        let inherited = root
            .get("workspace")
            .and_then(|w| w.get("package"))
            .and_then(|p| p.get("license"))
            .and_then(|l| l.as_str());

        let mut out = Vec::new();
        for dir in members {
            let path = format!("{dir}/Cargo.toml");
            let manifest = parse(&path, &tree.read_text(&path))?;
            let licence = manifest
                .get("package")
                .and_then(|p| license_of(p, inherited));
            if licence != Some(SPDX) {
                out.push(finding(
                    &path,
                    format!("crate {dir} gives license {licence:?}, not {SPDX:?}"),
                ));
            }
        }

        if tree.entry("LICENSE").is_none() {
            out.push(finding("LICENSE", "the root LICENSE is missing".into()));
        } else {
            if fnv(&tree.read_text("LICENSE")) != LICENSE_FNV {
                out.push(finding(
                    "LICENSE",
                    "LICENSE is not the unmodified Apache License 2.0 text".into(),
                ));
            }
        }
        if tree.entry("NOTICE").is_none() {
            out.push(finding("NOTICE", "the root NOTICE is missing".into()));
        }
        Ok(out)
    }

    fn hint(&self) -> &'static str {
        HINT
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(WorkspaceLicense)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    const ROOT_INHERIT: &str =
        "[workspace]\nmembers = [\"a\", \"b\"]\n\n[workspace.package]\nlicense = \"Apache-2.0\"\n";
    const INHERITS: &str = "[package]\nname = \"x\"\nlicense.workspace = true\n";
    const SILENT: &str = "[package]\nname = \"x\"\n";
    const NOTICE: &str = "Spira\nCopyright Someone\n";

    fn apache() -> String {
        include_str!("../../../LICENSE").to_string()
    }

    fn run(
        tag: &str,
        root: &str,
        a: &str,
        b: &str,
        extra: &[(&str, &str)],
    ) -> Result<Vec<String>, LintError> {
        let t = TempDir::new(tag);
        let base = [(ROOT, root), ("a/Cargo.toml", a), ("b/Cargo.toml", b)];
        let all: Vec<(&str, &str)> = base.into_iter().chain(extra.iter().copied()).collect();
        for (path, text) in &all {
            t.write(path, text);
        }
        let tree = Tree::from_paths(
            t.path(),
            all.iter().map(|(p, _)| *p),
            std::iter::empty::<&str>(),
        );
        WorkspaceLicense
            .check(&tree)
            .map(|v| v.iter().map(|f| f.to_string()).collect())
    }

    #[test_id(t1v2zag)]
    #[test]
    fn a_member_with_no_licence_is_named_and_an_inheriting_one_is_not() {
        let lic = apache();
        let files = [("LICENSE", lic.as_str()), ("NOTICE", NOTICE)];
        let got = run("wslic-one", ROOT_INHERIT, INHERITS, SILENT, &files).unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0].starts_with("workspace-license: b/Cargo.toml") && got[0].contains("crate b "),
            "{got:?}"
        );
    }

    #[test_id(tbsomm2)]
    #[test]
    fn both_members_inheriting_or_spelling_the_licence_with_the_files_present_passes() {
        let lic = apache();
        let files = [("LICENSE", lic.as_str()), ("NOTICE", NOTICE)];
        let own = "[package]\nname = \"x\"\nlicense = \"Apache-2.0\"\n";
        assert_eq!(
            run("wslic-ok", ROOT_INHERIT, INHERITS, INHERITS, &files).unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            run("wslic-own", ROOT_INHERIT, INHERITS, own, &files).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test_id(ttfulb6)]
    #[test]
    fn inheriting_from_a_root_that_sets_no_licence_or_another_one_is_a_finding() {
        let lic = apache();
        let files = [("LICENSE", lic.as_str()), ("NOTICE", NOTICE)];
        let bare = "[workspace]\nmembers = [\"a\", \"b\"]\n";
        assert_eq!(
            run("wslic-bare", bare, INHERITS, INHERITS, &files)
                .unwrap()
                .len(),
            2
        );
        let mit = "[workspace]\nmembers = [\"a\", \"b\"]\n[workspace.package]\nlicense = \"MIT\"\n";
        assert_eq!(
            run("wslic-mit", mit, INHERITS, INHERITS, &files)
                .unwrap()
                .len(),
            2
        );
    }

    #[test_id(tjwu8ph)]
    #[test]
    fn a_missing_or_foreign_licence_text_and_a_missing_notice_are_each_a_finding() {
        let lic = apache();
        let none = run(
            "wslic-nolic",
            ROOT_INHERIT,
            INHERITS,
            INHERITS,
            &[("NOTICE", NOTICE)],
        )
        .unwrap();
        assert!(
            none.len() == 1 && none[0].contains("LICENSE is missing"),
            "{none:?}"
        );
        let foreign = run(
            "wslic-mit-text",
            ROOT_INHERIT,
            INHERITS,
            INHERITS,
            &[("LICENSE", "MIT License\n"), ("NOTICE", NOTICE)],
        )
        .unwrap();
        assert!(
            foreign.len() == 1 && foreign[0].contains("not the unmodified Apache License 2.0 text"),
            "{foreign:?}"
        );
        let altered = lic.replace("Grant of Patent License", "Grant of Some Rights");
        let edited = run(
            "wslic-edited",
            ROOT_INHERIT,
            INHERITS,
            INHERITS,
            &[("LICENSE", altered.as_str()), ("NOTICE", NOTICE)],
        )
        .unwrap();
        assert!(
            edited.len() == 1 && edited[0].contains("unmodified"),
            "{edited:?}"
        );
        let nonotice = run(
            "wslic-nonotice",
            ROOT_INHERIT,
            INHERITS,
            INHERITS,
            &[("LICENSE", lic.as_str())],
        )
        .unwrap();
        assert!(
            nonotice.len() == 1 && nonotice[0].contains("NOTICE is missing"),
            "{nonotice:?}"
        );
    }

    #[test_id(ti3ri9c)]
    #[test]
    fn a_root_with_no_workspace_members_is_refused() {
        let t = TempDir::new("wslic-empty");
        t.write(ROOT, "[workspace]\nmembers = []\n");
        let tree = Tree::from_paths(t.path(), [ROOT], std::iter::empty::<&str>());
        assert!(matches!(
            WorkspaceLicense.check(&tree),
            Err(LintError::Refused(_))
        ));
    }

    #[test_id(tgvmtyt)]
    #[test]
    fn the_real_tree_is_licensed_apache_throughout() {
        let manifest = testkit::manifest_dir();
        let root = manifest.parent().unwrap();
        let files = crate::testutil::files_under(root, "", |p| {
            p == "Cargo.toml" || p.ends_with("/Cargo.toml") || p == "LICENSE" || p == "NOTICE"
        });
        let tree = Tree::from_paths(root, files, std::iter::empty::<String>());
        assert!(
            tree.entry("spira-runtime/Cargo.toml").is_some(),
            "the walk must reach the crates for its silence to mean anything"
        );
        let found = WorkspaceLicense.check(&tree).unwrap();
        assert!(
            found.is_empty(),
            "{:?}",
            found.iter().map(|f| f.to_string()).collect::<Vec<_>>()
        );
    }

    #[test_id(t0l7z4w)]
    #[test]
    fn glob_members_with_an_exclude_judge_exactly_the_crate_directories() {
        let t = TempDir::new("wslic-glob");
        let lic = apache();
        let files = [
            (
                ROOT,
                "[workspace]\nmembers = [\"*\", \"cockpit/*\"]\nexclude = [\"skip\"]\n",
            ),
            ("a/Cargo.toml", SILENT),
            ("cockpit/ops/Cargo.toml", SILENT),
            ("skip/Cargo.toml", SILENT),
            ("nodir/readme.md", "x\n"),
            ("LICENSE", lic.as_str()),
            ("NOTICE", NOTICE),
        ];
        for (path, text) in &files {
            t.write(path, text);
        }
        let tree = Tree::from_paths(
            t.path(),
            files.iter().map(|(p, _)| *p),
            std::iter::empty::<&str>(),
        );
        let got: Vec<String> = WorkspaceLicense
            .check(&tree)
            .unwrap()
            .iter()
            .map(|f| f.path.clone())
            .collect();
        assert_eq!(got, ["a/Cargo.toml", "cockpit/ops/Cargo.toml"], "{got:?}");
    }
}
