//! `plan-matrix` — the test plan's gate fence: a Rust `// covers:` line naming an undeclared
//! use case is refused, and so is a catalogue the coverage matrix cannot be built from. A use
//! case that loses its last cover is not refused: deleting tests writes the plan. Ported
//! from `spira/plan-matrix-fence.sh` (sp-ufbkh). Contract: DESIGN.md.
//!
//! It judges the tree spira-lint walks (the gate tree, at the gate) against [`Tree::base`];
//! the bash fence was skipped at every gate because its caller compared `SPIRA_GATE_REPO`
//! (the repository) with the tree it sat in (the gate's worktree), and they never matched.

use crate::SyncCell as Cell;
use std::collections::BTreeMap;

use test_plan::{
    build_matrix, load_catalogues, render_markdown,
    unknown_uc_violations, SuiteCoverage,
};

use crate::{is_suite, Entry, Finding, LintError, Rule, Tree};
use spira_config::suite_header::covers_of;

const NAME: &str = "plan-matrix";
const CATALOGUE_DIR: &str = "docs/test-plan";

#[derive(Default)]
pub struct PlanMatrix {
    /// (use cases, shell suites at the base) after a clean check.
    checked: Cell<Option<(usize, usize)>>,
}

/// `suite_tier_of`: the first `# tier:` value before `set -` — the one suite-header
/// parser (sp-wx2tw).
pub use spira_config::suite_header::tier_of;

/// One suite's declared coverage, as `suite-coverage-json.sh` renders it.
pub fn coverage(path: &str, text: &str) -> SuiteCoverage {
    SuiteCoverage {
        path: path.to_string(),
        tier: tier_of(text).filter(|t| !t.is_empty()),
        covers: covers_of(text).unwrap_or_default(),
    }
}

/// A Rust source's `// covers: UC-…` lines as one T0 cover, as `suite-coverage-json.sh` reads them.
fn rust_coverage(path: &str, text: &str) -> Option<SuiteCoverage> {
    let mut covers: Vec<String> = Vec::new();
    for l in text
        .lines()
        .filter(|l| l.trim_start().starts_with("// covers: UC-"))
    {
        for tok in l.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-')) {
            if tok.starts_with("UC-") && !covers.iter().any(|c| c == tok) {
                covers.push(tok.to_string());
            }
        }
    }
    (!covers.is_empty()).then(|| SuiteCoverage {
        path: path.to_string(),
        tier: Some("T0".into()),
        covers,
    })
}

/// Every `spira/test-*.sh` as it stood at `rev`, read in one `git cat-file --batch`.
fn suites_at(tree: &Tree, rev: &str) -> Result<Vec<SuiteCoverage>, String> {
    let names = tree.git(&["ls-tree", "-r", "--name-only", rev, "--", "spira"])?;
    let paths: Vec<String> = String::from_utf8_lossy(&names)
        .lines()
        .filter(|p| is_suite(p))
        .map(str::to_string)
        .collect();
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let req = paths
        .iter()
        .fold(String::new(), |acc, p| acc + rev + ":" + p + "\n");
    let buf = tree.git_fed(&["cat-file", "--batch"], Some(req))?;
    let mut at = 0;
    let mut suites = Vec::new();
    for p in &paths {
        let nl = buf[at..]
            .iter()
            .position(|b| *b == b'\n')
            .ok_or("git cat-file: truncated output")?;
        let header = String::from_utf8_lossy(&buf[at..at + nl]).into_owned();
        at += nl + 1;
        let mut f = header.split(' ');
        let (_, kind, size) = (f.next(), f.next(), f.next());
        if kind != Some("blob") {
            return Err(format!("git cat-file: {rev}:{p}: {header}"));
        }
        let size: usize = size
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| format!("git cat-file: bad header {header}"))?;
        let end = at + size;
        if end > buf.len() {
            return Err("git cat-file: truncated output".into());
        }
        suites.push(coverage(p, &String::from_utf8_lossy(&buf[at..end])));
        at = end + 1; // the newline after each object
    }
    Ok(suites)
}

impl Rule for PlanMatrix {
    fn name(&self) -> &'static str {
        NAME
    }

    fn applies_to(&self, e: &Entry) -> bool {
        e.path.ends_with(".rs")
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        self.checked.set(None);
        let base_rev = tree.base_commit()?;
        let suites_base = suites_at(tree, &base_rev)
            .map_err(LintError::Refused)?
            .len();
        let mut cur = Vec::new();
        let mut rust_here = Vec::new();
        for e in crate::scope(tree, self)? {
            let Some(c) = tree.content(e) else { continue };
            if let Some(sc) = rust_coverage(&e.path, &String::from_utf8_lossy(c)) {
                rust_here.push(sc);
            }
        }
        let dir = tree.root.join(CATALOGUE_DIR);
        if !dir.is_dir() {
            return Err(LintError::Refused(format!(
                "no catalogue directory {CATALOGUE_DIR}"
            )));
        }
        let finding = |message: String| Finding {
            rule: NAME,
            path: CATALOGUE_DIR.into(),
            line: None,
            message,
        };
        let cats = match load_catalogues(&dir) {
            Ok(c) => c,
            // A catalogue the matrix cannot be built from: each error is a finding.
            Err(errs) => {
                let root = format!("{}/", tree.root.display());
                return Ok(errs
                    .into_iter()
                    .map(|e| finding(e.replace(&root, "")))
                    .collect());
            }
        };
        let use_cases: usize = cats.iter().map(|c| c.catalogue.use_case.len()).sum();
        if use_cases == 0 {
            return Err(LintError::Refused(format!(
                "{CATALOGUE_DIR} declares no use case — nothing to check"
            )));
        }
        let undeclared: Vec<String> = unknown_uc_violations(&cats, &rust_here)
            .into_iter()
            .map(|m| {
                format!(
                    "{m} — add the use case to docs/test-plan/<area>.toml, or name a declared one"
                )
            })
            .collect();
        cur.extend(rust_here);
        let out: Vec<Finding> = undeclared.into_iter().map(finding).collect();
        // The matrix is built and rendered in memory, as plan-matrix.sh does to disk: a
        // catalogue that loads but cannot be rendered is caught here, not by the next reader.
        let doc = build_matrix(&cats, &cur, &BTreeMap::new());
        if render_markdown(&doc).is_empty() {
            return Err(LintError::Refused(
                "the coverage matrix rendered empty".into(),
            ));
        }
        if out.is_empty() {
            self.checked.set(Some((use_cases, suites_base)));
        }
        Ok(out)
    }

    fn checked(&self) -> Option<(usize, String)> {
        self.checked
            .get()
            .map(|(n, base)| (n, format!("use-cases ({base} shell suites at the base)")))
    }

    fn hint(&self) -> &'static str {
        "a Rust test names an undeclared use-case id, or a catalogue cannot be loaded: declare the id in docs/test-plan/<area>.toml, or name a declared one"
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(PlanMatrix::default())]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t4fa867)]
    #[test]
    fn a_batch_read_of_the_suites_that_git_cannot_answer_is_kept_as_a_fault() {
        use std::os::unix::process::ExitStatusExt;
        let tree = Tree::from_paths(std::path::Path::new("tree"), ["a"], [""; 0]).with_git_run(
            Box::new(|args| {
                let listing = args[0] == "ls-tree";
                Ok(std::process::Output {
                    status: std::process::ExitStatus::from_raw(if listing { 0 } else { 128 << 8 }),
                    stdout: b"spira/test-a.sh\n".to_vec(),
                    stderr: b"fatal: unable to read pack\n".to_vec(),
                })
            }),
        );
        assert!(suites_at(&tree, "r").is_err());
        let fault = tree.git_fault().expect("the batch read's failure is kept");
        assert!(
            fault.contains("git cat-file --batch") && fault.contains("unable to read pack"),
            "{fault}"
        );
    }

    #[test_id(tupmkrs)]
    #[test]
    fn tier_of_stops_at_set_and_takes_the_first() {
        assert_eq!(tier_of("# tier: T2\n# tier: T3\n"), Some("T2".into()));
        assert_eq!(tier_of("set -u\n# tier: T2\n"), None);
        assert_eq!(tier_of("#tier:T1\n"), Some("T1".into()));
    }
}
