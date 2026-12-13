//! `bdq-resolve` — no Rust source resolves `bdq` or runs `gh` through it. Code under
//! `#[cfg(test)]` is not judged, nor are comments.

use crate::lex::rust;
use crate::rust_test::shape;
use crate::{Entry, Finding, LintError, Rule, Tree};

pub struct BdqResolve;

const NAME: &str = "bdq-resolve";

const OFFENCES: &[(&str, &str)] = &[
    ("tool(\"bdq\")", "resolves bdq"),
    ("bounded(\"bdq\")", "resolves bdq under a deadline"),
    ("\"__ghq\"", "runs gh through bdq"),
];

impl Rule for BdqResolve {
    fn name(&self) -> &'static str {
        NAME
    }

    fn applies_to(&self, e: &Entry) -> bool {
        e.path.ends_with(".rs")
            && !e.path.starts_with("target/")
            && !e.path.starts_with("spira-lint/")
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        let mut out = Vec::new();
        for e in crate::scope(tree, self)? {
            let Some(src) = tree.content(e) else { continue };
            let cl = rust::classify(src);
            let code = String::from_utf8_lossy(&cl.without_comments()).into_owned();
            let tests = shape(src);
            for (pattern, why) in OFFENCES {
                let hits = code
                    .match_indices(pattern)
                    .filter(|(at, _)| !tests.covers(*at));
                out.extend(hits.map(|(at, _)| Finding {
                    rule: NAME,
                    path: e.path.clone(),
                    line: Some(cl.line_of(at)),
                    message: (*why).to_string(),
                }));
            }
        }
        out.sort_by(|a, b| (&a.path, a.line).cmp(&(&b.path, b.line)));
        Ok(out)
    }

    fn hint(&self) -> &'static str {
        "Read bead content with `spira-lc content <verb>` and call gh directly; no source resolves bdq."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(BdqResolve)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn run(t: &TempDir, files: &[&str]) -> Result<Vec<String>, LintError> {
        let tree = Tree::from_paths(t.path(), files.iter().copied(), std::iter::empty::<&str>());
        crate::check_allowed(&tree, &BdqResolve).map(|v| v.iter().map(|f| f.to_string()).collect())
    }

    #[test_id(t4skikf)]
    #[test]
    fn each_planted_resolution_of_bdq_is_found_at_its_line() {
        let t = TempDir::new("bdqres-planted");
        t.write(
            "a/src/x.rs",
            "fn f() {\n    let b = spira_config::release_env::tool(\"bdq\")?;\n    let c = bounded(\"bdq\");\n    c.arg(\"__ghq\");\n}\n",
        );
        assert_eq!(
            run(&t, &["a/src/x.rs"]).unwrap(),
            vec![
                "bdq-resolve: a/src/x.rs:2: resolves bdq",
                "bdq-resolve: a/src/x.rs:3: resolves bdq under a deadline",
                "bdq-resolve: a/src/x.rs:4: runs gh through bdq",
            ]
        );
    }

    #[test_id(t1305rx)]
    #[test]
    fn a_comment_a_test_module_and_the_lints_own_fixtures_are_not_judged() {
        let t = TempDir::new("bdqres-quiet");
        t.write(
            "a/src/x.rs",
            "// once: tool(\"bdq\"), #[cfg(test)]\nfn f() {}\n#[cfg(test)]\nmod t { fn g() { tool(\"bdq\"); } }\n",
        );
        t.write("spira-lint/src/y.rs", "fn f() { tool(\"bdq\"); }\n");
        assert_eq!(
            run(&t, &["a/src/x.rs", "spira-lint/src/y.rs"]).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test_id(txvjpmk)]
    #[test]
    fn a_comment_naming_the_test_attribute_does_not_hide_the_code_after_it() {
        let t = TempDir::new("bdqres-hide");
        t.write(
            "a/src/x.rs",
            "// see #[cfg(test)]\nfn f() { tool(\"bdq\"); }\n",
        );
        assert_eq!(run(&t, &["a/src/x.rs"]).unwrap().len(), 1);
    }

    #[test_id(tsx9qd8)]
    #[test]
    fn production_code_after_a_test_item_is_still_judged() {
        let t = TempDir::new("bdqres-after");
        t.write(
            "a/src/x.rs",
            "#[cfg(test)]\nmod tests;\n#[cfg(test)]\nuse std::fs;\nfn f() { tool(\"bdq\"); }\n",
        );
        assert_eq!(
            run(&t, &["a/src/x.rs"]).unwrap(),
            vec!["bdq-resolve: a/src/x.rs:5: resolves bdq"]
        );
    }

    #[test_id(tamnf6y)]
    #[test]
    fn a_tree_with_no_rust_source_is_refused_not_passed() {
        let t = TempDir::new("bdqres-empty");
        t.write("a.sh", "echo\n");
        assert_eq!(run(&t, &["a.sh"]), Err(LintError::EmptyScope));
    }
}
