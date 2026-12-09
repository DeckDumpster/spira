//! `test-id-row-orphan` — a tip does not remove the last `#[test_id(<id>)]` an active registry
//! `test:<id>` row names. The rows come from the file the caller
//! hands spira-lint with `--deny-list` (the gate's `SPIRA_TEST_DENY_LIST`), carried on the `Tree`.
//! Each gated item, which may delete its own disabled test, comes the same way from a `--gate-bead`.
//!
//! The checked count is registries read, not rows: a registry with no `test:` row is a check
//! that ran. A tree handed no deny list is refused, unless its caller waived the registry, and
//! then 0 is counted.

use std::collections::BTreeSet;
use std::sync::Mutex;

use spira_config::unit_tier::{DenyList, DENY_LIST_ENV};

use crate::rust_test::{carries_ids, test_ids};
use crate::{Entry, Finding, LintError, Rule, Tree};

const NAME: &str = "test-id-row-orphan";

#[derive(Default)]
pub struct TestIdRowOrphan {
    read: Mutex<Option<Read>>,
}

struct Read {
    path: String,
    rows: usize,
    test_rows: usize,
}

impl TestIdRowOrphan {
    fn deny_list(tree: &Tree) -> Result<(String, DenyList), LintError> {
        let Some(path) = tree.deny_list().map(str::to_string) else {
            return Err(LintError::Refused(format!(
                "no deny list to check against — pass --deny-list <file> ({DENY_LIST_ENV}, from `test-registry deny-list`)"
            )));
        };
        let text = std::fs::read_to_string(&path)
            .map_err(|e| LintError::Refused(format!("{DENY_LIST_ENV} {path}: {e}")))?;
        let list = DenyList::parse(&text)
            .map_err(|e| LintError::Refused(format!("{DENY_LIST_ENV} {path}: {e}")))?;
        Ok((path, list))
    }
}

impl Rule for TestIdRowOrphan {
    fn name(&self) -> &'static str {
        NAME
    }

    fn applies_to(&self, e: &Entry) -> bool {
        carries_ids(&e.path)
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        if tree.deny_list().is_none() && tree.registry_waived() {
            *self.read.lock().unwrap() = None;
            return Ok(Vec::new());
        }
        let (deny_path, list) = Self::deny_list(tree)?;
        let rows = list.test_rows();
        *self.read.lock().unwrap() = Some(Read {
            path: deny_path.clone(),
            rows: list.len(),
            test_rows: rows.len(),
        });
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let base = tree.base_commit()?;
        let mut carried = BTreeSet::new();
        for e in crate::scope(tree, self)? {
            if let Some(src) = tree.content(e) {
                carried.extend(test_ids(&e.path, src).into_iter().map(|(_, id)| id));
            }
        }
        let mut out = Vec::new();
        for (state, id, bead) in rows {
            if carried.contains(id) || tree.is_gate_bead(bead) {
                continue;
            }
            let path = self
                .file_at(tree, &base, id)
                .unwrap_or_else(|| deny_path.clone());
            out.push(Finding {
                rule: NAME,
                path,
                line: None,
                message: format!(
                    "test:{id} is {state} on {bead} and no test carries it any more: clear the row (test-registry activate --test test:{id} --reason … --actor …) or keep the test"
                ),
            });
        }
        Ok(out)
    }

    fn hint(&self) -> &'static str {
        "A deny-list row names a test by its id. A tip that deletes that test leaves the row \
pointing at nothing; clear the row first, or keep the test. A bead may delete its own disabled \
test: its landing clears the row."
    }

    fn checked(&self) -> Option<(usize, String)> {
        Some(match &*self.read.lock().unwrap() {
            Some(r) => (
                1,
                format!(
                    "registry ({}: {} rows, {} test rows)",
                    r.path, r.rows, r.test_rows
                ),
            ),
            None => (0, "registry (none read)".into()),
        })
    }
}

impl TestIdRowOrphan {
    fn file_at(&self, tree: &Tree, base: &str, id: &str) -> Option<String> {
        let at = |pattern: String, pathspec: &str| {
            let out = tree
                .git(&["grep", "-l", "-F", "-e", &pattern, base, "--", pathspec])
                .ok()?;
            String::from_utf8_lossy(&out)
                .lines()
                .filter_map(|l| l.strip_prefix(base)?.strip_prefix(':'))
                .map(str::to_string)
                .next()
        };
        at(format!("test_id({id})"), "*.rs")
            .or_else(|| at(format!("id = \"{id}\""), "spira/sim/scenarios/*.toml"))
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(TestIdRowOrphan::default())]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    const ROW: &str = "disabled\ttest:t0aaaaa\tsp-x\t-\n";

    fn tree(t: &TempDir, tip: &str, base: Option<&str>) -> Tree {
        t.write("c/src/lib.rs", tip);
        let deny = t.path().join("deny");
        let tree = Tree::from_paths(t.path(), ["c/src/lib.rs"], std::iter::empty::<&str>())
            .with_deny_list(deny.exists().then(|| deny.to_str().unwrap().to_string()));
        let Some(base_src) = base else { return tree };
        let base_src = base_src.to_string();
        tree.with_base(Some("main".into()))
            .with_git(Box::new(move |a| match a[0] {
                "rev-parse" => Ok(b"B\n".to_vec()),
                "merge-base" => Ok(b"F\n".to_vec()),
                "grep"
                    if base_src
                        .contains(a[4].trim_start_matches("test_id(").trim_end_matches(')')) =>
                {
                    Ok(b"F:c/src/old.rs\n".to_vec())
                }
                "grep" => Ok(Vec::new()),
                _ => Err("unexpected".into()),
            }))
    }

    const WITH_ID: &str = "#[test_id(t0aaaaa)]\n#[test]\nfn a() {}\n";

    #[test_id(tzzin2i)]
    #[test]
    fn a_row_whose_id_the_tip_removed_is_a_finding_at_the_file_the_base_carried_it_in() {
        let t = TempDir::new("tidorphan");
        t.write("deny", ROW);
        let r = TestIdRowOrphan::default();
        let got = r.check(&tree(&t, "fn a() {}\n", Some(WITH_ID))).unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].path, "c/src/old.rs");
        assert!(got[0].message.starts_with("test:t0aaaaa is disabled on sp-x and no test carries it any more: clear the row (test-registry activate"), "{got:?}");
        let (n, unit) = r.checked().unwrap();
        assert_eq!(n, 1);
        assert!(unit.contains("1 rows, 1 test rows"), "{unit}");
    }

    #[test_id(tiasoef)]
    #[test]
    fn a_row_whose_id_the_tip_still_carries_is_no_finding() {
        let t = TempDir::new("tidorphan-kept");
        t.write("deny", ROW);
        let r = TestIdRowOrphan::default();
        assert!(r
            .check(&tree(&t, WITH_ID, Some(WITH_ID)))
            .unwrap()
            .is_empty());
    }

    #[test_id(trxjoco)]
    #[test]
    fn the_gates_own_bead_may_delete_its_disabled_test() {
        let t = TempDir::new("tidorphan-own");
        t.write("deny", ROW);
        let r = TestIdRowOrphan::default();
        let own = tree(&t, "fn a() {}\n", Some(WITH_ID)).with_gate_bead(Some("sp-x".into()));
        assert!(r.check(&own).unwrap().is_empty());
    }

    #[test_id(tb6ah3i)]
    #[test]
    fn each_gated_item_may_delete_its_own_disabled_test_and_no_other() {
        let t = TempDir::new("tidorphan-several");
        t.write("deny", "disabled\ttest:t0aaaaa\tsp-a\t-\ndisabled\ttest:t0bbbbb\tsp-b\t-\ndisabled\ttest:t0ccccc\tsp-c\t-\n");
        let argv = ["--gate-bead", "sp-a", "--gate-bead", "sp-b"].map(String::from);
        let Ok(crate::args::Parsed::Run(a)) = crate::args::parse_args(argv.into_iter(), None)
        else {
            panic!()
        };
        let base = "#[test_id(t0aaaaa)]\n#[test_id(t0bbbbb)]\n#[test_id(t0ccccc)]\n";
        let got = TestIdRowOrphan::default()
            .check(&tree(&t, "fn a() {}\n", Some(base)).with_gate_bead(a.gate_bead))
            .unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0]
                .message
                .starts_with("test:t0ccccc is disabled on sp-c "),
            "{got:?}"
        );
    }

    #[test_id(thstu9t)]
    #[test]
    fn a_merged_tree_excuses_a_stacked_parent_members_deleted_test_and_no_outsiders() {
        let t = TempDir::new("tidorphan-stacked");
        t.write(
            "deny",
            "disabled\ttest:t0aaaaa\tsp-parent\t-\ndisabled\ttest:t0bbbbb\tsp-outsider\t-\n",
        );
        let merged = tree(
            &t,
            "fn a() {}\n",
            Some("#[test_id(t0aaaaa)]\n#[test_id(t0bbbbb)]\n"),
        )
        .with_gate_bead(["sp-staged".to_string(), "sp-parent".to_string()]);
        let got = TestIdRowOrphan::default().check(&merged).unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0]
                .message
                .starts_with("test:t0bbbbb is disabled on sp-outsider "),
            "{got:?}"
        );
    }

    #[test_id(tbdekdl)]
    #[test]
    fn another_gated_item_may_not_delete_the_rows_test() {
        let t = TempDir::new("tidorphan-other");
        t.write("deny", ROW);
        let other = tree(&t, "fn a() {}\n", Some(WITH_ID)).with_gate_bead(Some("sp-y".into()));
        let got = TestIdRowOrphan::default().check(&other).unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(
            got[0].message,
            "test:t0aaaaa is disabled on sp-x and no test carries it any more: clear the row (test-registry activate --test test:t0aaaaa --reason … --actor …) or keep the test"
        );
    }

    #[test_id(t7bimjq)]
    #[test]
    fn a_row_whose_id_only_a_scenario_file_carries_is_no_finding_and_is_one_when_that_file_loses_it(
    ) {
        let t = TempDir::new("tidorphan-scenario");
        t.write("deny", ROW);
        t.write(
            "spira/sim/scenarios/a.toml",
            "id = \"t0aaaaa\"\ncheck = \"a\"\n",
        );
        let deny = t.path().join("deny").to_str().unwrap().to_string();
        let with = |body: &str| {
            t.write("spira/sim/scenarios/a.toml", body);
            Tree::from_paths(
                t.path(),
                ["spira/sim/scenarios/a.toml"],
                std::iter::empty::<&str>(),
            )
            .with_deny_list(Some(deny.clone()))
            .with_base(Some("main".into()))
            .with_git(Box::new(|a| match a[0] {
                "rev-parse" => Ok(b"B\n".to_vec()),
                "merge-base" => Ok(b"F\n".to_vec()),
                "grep" if a[4].starts_with("id = ") => {
                    Ok(b"F:spira/sim/scenarios/a.toml\n".to_vec())
                }
                "grep" => Ok(Vec::new()),
                _ => Err("unexpected".into()),
            }))
        };
        let r = TestIdRowOrphan::default();
        assert!(r
            .check(&with("id = \"t0aaaaa\"\ncheck = \"a\"\n"))
            .unwrap()
            .is_empty());
        let got = r.check(&with("check = \"a\"\n")).unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].path, "spira/sim/scenarios/a.toml");
    }

    #[test_id(t482td6)]
    #[test]
    fn an_empty_deny_file_checks_one_registry_with_zero_test_rows() {
        let t = TempDir::new("tidorphan-empty");
        t.write("deny", "# test-registry deny-list at=1 rows=0\n");
        let r = TestIdRowOrphan::default();
        assert!(r.check(&tree(&t, "fn a() {}\n", None)).unwrap().is_empty());
        let (n, unit) = r.checked().unwrap();
        assert_eq!(n, 1);
        assert!(
            unit.contains("deny") && unit.contains("0 rows, 0 test rows"),
            "{unit}"
        );
    }

    #[test_id(tfjba2u)]
    #[test]
    fn a_registry_of_only_a_suite_row_checks_one_registry_with_no_findings() {
        let t = TempDir::new("tidorphan-suite");
        t.write("deny", "disabled\tsuite:test-example.sh\tsp-x22nuk\t-\n");
        let r = TestIdRowOrphan::default();
        assert!(r.check(&tree(&t, "fn a() {}\n", None)).unwrap().is_empty());
        let (n, unit) = r.checked().unwrap();
        assert_eq!(n, 1);
        assert!(unit.contains("1 rows, 0 test rows"), "{unit}");
    }

    #[test_id(t2lo8we)]
    #[test]
    fn no_configured_path_is_refused_naming_the_missing_input_and_reads_no_registry() {
        let t = TempDir::new("tidorphan-none");
        let r = TestIdRowOrphan::default();
        match r.check(&tree(&t, WITH_ID, Some(WITH_ID))) {
            Err(LintError::Refused(m)) => assert!(m.contains("--deny-list"), "{m}"),
            other => panic!("{:?}", other.map(|v| v.len())),
        }
        assert_eq!(r.checked().unwrap().0, 0);
    }

    #[test_id(tf5pirx)]
    #[test]
    fn test_rows_with_no_base_are_refused() {
        let t = TempDir::new("tidorphan-nobase");
        t.write("deny", ROW);
        let r = TestIdRowOrphan::default();
        let err = r.check(&tree(&t, "fn a() {}\n", None)).unwrap_err();
        assert!(matches!(err, LintError::Refused(_)), "{err}");
    }

    #[test_id(tnd0tym)]
    #[test]
    fn a_tree_handed_a_deny_file_checks_one_registry_naming_it() {
        let t = TempDir::new("tidorphan-handed");
        t.write("deny", ROW);
        let r = TestIdRowOrphan::default();
        r.check(&tree(&t, WITH_ID, Some(WITH_ID))).unwrap();
        let (n, unit) = r.checked().unwrap();
        let path = t.path().join("deny");
        assert_eq!(
            (n, unit),
            (
                1,
                format!("registry ({}: 1 rows, 1 test rows)", path.display())
            )
        );
    }

    #[test_id(t3cbq2a)]
    #[test]
    fn a_tree_handed_no_deny_file_is_refused_and_reports_none_read() {
        let t = TempDir::new("tidorphan-unhanded");
        let r = TestIdRowOrphan::default();
        assert!(matches!(
            r.check(&tree(&t, "fn a() {}\n", None)),
            Err(LintError::Refused(_))
        ));
        assert_eq!(
            r.checked().unwrap(),
            (0, "registry (none read)".to_string())
        );
    }

    #[test_id(t2bm14f)]
    #[test]
    fn a_waived_registry_judges_nothing_and_counts_zero() {
        let t = TempDir::new("tidorphan-waived");
        let r = TestIdRowOrphan::default();
        let tr = tree(&t, "fn a() {}\n", None).with_registry_waived(true);
        assert!(r.check(&tr).unwrap().is_empty());
        assert_eq!(r.checked().unwrap().0, 0);
    }

    #[test_id(tbdv8ky)]
    #[test]
    fn a_missing_deny_file_is_refused_naming_the_path() {
        let t = TempDir::new("tidorphan-missing");
        let missing = t.path().join("nope");
        let tr =
            tree(&t, "fn a() {}\n", None).with_deny_list(Some(missing.to_str().unwrap().into()));
        match TestIdRowOrphan::default().check(&tr) {
            Err(LintError::Refused(m)) => assert!(m.contains(missing.to_str().unwrap()), "{m}"),
            other => panic!("{:?}", other.map(|v| v.len())),
        }
    }
}
