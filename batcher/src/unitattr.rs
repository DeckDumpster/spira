//! Package attribution of a red unit phase: which members' diffs reach the packages whose tests failed.

use std::collections::{BTreeMap, BTreeSet};

use crate::buildattr::MemberDiff;
use crate::core::Id;

/// The workspace's packages: each one's directory (repo-relative, no trailing slash; empty for
/// the root) and the workspace packages it depends on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PackageGraph {
    pub dirs: BTreeMap<String, String>,
    /// Test target name -> the packages with a test target of that name.
    pub tests: BTreeMap<String, Vec<String>>,
    /// Package -> the workspace packages it depends on, of any kind.
    pub deps: BTreeMap<String, BTreeSet<String>>,
}

/// Whether a member's change can reach the packages of the failing tests in the build graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reach {
    /// The packages of the change that are, or are depended on by, a failing test's package.
    Reaches(Vec<String>),
    NotReach,
    CannotTell(String),
}

impl PackageGraph {
    /// The graph of `cargo metadata --no-deps` output.
    pub fn from_metadata(metadata_json: &str) -> Option<PackageGraph> {
        let v: serde_json::Value = serde_json::from_str(metadata_json).ok()?;
        let root = v["workspace_root"].as_str()?.trim_end_matches('/');
        let mut g = PackageGraph::default();
        let packages = v["packages"].as_array()?;
        for p in packages {
            let dir = std::path::Path::new(p["manifest_path"].as_str()?)
                .parent()?
                .to_str()?;
            g.dirs.insert(
                p["name"].as_str()?.to_string(),
                dir.strip_prefix(root)?.trim_start_matches('/').to_string(),
            );
        }
        for p in packages {
            let name = p["name"].as_str()?;
            for d in p["dependencies"].as_array().into_iter().flatten() {
                if let Some(dep) = d["name"].as_str().filter(|n| g.dirs.contains_key(*n)) {
                    g.deps
                        .entry(name.to_string())
                        .or_default()
                        .insert(dep.to_string());
                }
            }
            for t in p["targets"].as_array().into_iter().flatten() {
                let is_test = t["kind"]
                    .as_array()
                    .is_some_and(|k| k.iter().any(|k| k == "test"));
                if let (true, Some(target)) = (is_test, t["name"].as_str()) {
                    g.tests
                        .entry(target.to_string())
                        .or_default()
                        .push(name.to_string());
                }
            }
        }
        Some(g)
    }

    /// The packages of the failing tests `output` lists, as `rerun_scope` names them.
    pub fn failing_packages(&self, output: &str) -> Vec<String> {
        let mut out: Vec<String> = vec![];
        for line in failing_lines(output) {
            let Some([_, binary, _]) = failing_words(&line) else {
                continue;
            };
            let package = binary.split("::").next().unwrap_or(binary);
            for p in self.owners(package) {
                if !out.contains(&p) {
                    out.push(p);
                }
            }
        }
        out
    }

    /// The package whose directory holds `path`: the deepest one.
    fn owner_of(&self, path: &str) -> Option<&str> {
        self.dirs
            .iter()
            .filter(|(_, d)| {
                d.is_empty()
                    || path
                        .strip_prefix(d.as_str())
                        .is_some_and(|r| r.starts_with('/'))
            })
            .max_by_key(|(_, d)| d.len())
            .map(|(name, _)| name.as_str())
    }

    /// Whether the change to `changed` files reaches `failing` packages: a file is read as
    /// reaching when its package is a failing one or one a failing one depends on. A file no
    /// package holds is beyond the graph, and the answer is then that it cannot be told.
    pub fn reach(&self, changed: &[String], failing: &[String]) -> Reach {
        if failing.is_empty() {
            return Reach::CannotTell(
                "the red names no failing test of a workspace package".into(),
            );
        }
        if let Some(missing) = failing.iter().find(|p| !self.dirs.contains_key(*p)) {
            return Reach::CannotTell(format!("{missing} is not a package of the build graph"));
        }
        let mut under: BTreeSet<&str> = failing.iter().map(String::as_str).collect();
        let mut todo: Vec<&str> = under.iter().copied().collect();
        while let Some(p) = todo.pop() {
            for d in self.deps.get(p).into_iter().flatten() {
                if under.insert(d.as_str()) {
                    todo.push(d.as_str());
                }
            }
        }
        let mut reached = BTreeSet::new();
        for file in changed {
            match self.owner_of(file) {
                None => {
                    return Reach::CannotTell(format!(
                    "{file} is held by no package, so the build graph does not say what reads it"
                ))
                }
                Some(owner) if under.contains(owner) => {
                    reached.insert(owner.to_string());
                }
                Some(_) => {}
            }
        }
        if reached.is_empty() {
            Reach::NotReach
        } else {
            Reach::Reaches(reached.into_iter().collect())
        }
    }
}

impl PackageGraph {
    /// Each `dir:<directory>` word as the package that lives there, and each `test:<target>` word
    /// as the sole package with a test target of that name (what a plain `cargo test` log can
    /// name); a word no package, or more than one, owns stays as it is (`owners` names them all).
    pub fn resolve(&self, packages: &[String]) -> Vec<String> {
        packages
            .iter()
            .map(
                |p| match (p.strip_prefix("dir:"), p.strip_prefix("test:")) {
                    (Some(dir), _) => self
                        .dirs
                        .iter()
                        .find(|(_, d)| d.as_str() == if dir == "." { "" } else { dir })
                        .map_or(p.clone(), |(name, _)| name.clone()),
                    (_, Some(target)) => match self.tests.get(target).map(Vec::as_slice) {
                        Some([only]) => only.clone(),
                        _ => p.clone(),
                    },
                    _ => p.clone(),
                },
            )
            .collect()
    }

    /// Like `resolve` for one word, but a `test:<target>` word shared by several packages names
    /// every one of them.
    pub fn owners(&self, word: &str) -> Vec<String> {
        match word.strip_prefix("test:").and_then(|t| self.tests.get(t)) {
            Some(all) if all.len() > 1 => all.clone(),
            _ => self.resolve(&[word.to_string()]),
        }
    }
}

fn token_of(package: &str, test: &str) -> String {
    format!("{package}={test}")
}

/// Whether a scope token (`package` or `package=test`) is made only of what a package or test
/// filter can carry, so the VM script never takes a name it would have to quote.
pub fn scope_token_ok(token: &str) -> bool {
    let word = |w: &str, extra: &[u8]| {
        !w.is_empty()
            && w.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || extra.contains(&b))
    };
    match token.split_once('=') {
        Some((p, test)) => word(p, b"") && word(test, b":"),
        None => word(token, b""),
    }
}

/// What a rerun of a red test phase judges: `package=test` for each failing test, the bare
/// `package` for a failure whose test name cannot be handed to a test filter. A run of exactly
/// the failed tests is never narrower than the red.
pub fn rerun_scope(failed: &[String], graph: Option<&PackageGraph>) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for l in failed {
        let mut w = l.split_whitespace();
        let (Some(_), Some(bin), Some(test)) = (w.next(), w.next(), w.next()) else {
            continue;
        };
        let package = bin.split("::").next().unwrap_or(bin).to_string();
        let packages = match graph {
            Some(g) => g.owners(&package),
            None => vec![package],
        };
        for package in packages {
            let token = token_of(&package, test);
            let token = if scope_token_ok(&token) {
                token
            } else {
                package.clone()
            };
            if !out.contains(&token) {
                out.push(token);
            }
        }
    }
    let whole: Vec<String> = out.iter().filter(|t| !t.contains('=')).cloned().collect();
    out.retain(|t| {
        t.split_once('=')
            .is_none_or(|(p, _)| !whole.iter().any(|w| w == p))
    });
    out
}

/// The failing-test lines of a unit phase's output: `<STATUS> <binary> <test>`, once each, in order.
pub fn failing_lines(out: &str) -> Vec<String> {
    let mut lines: Vec<String> = vec![];
    for l in out.lines() {
        if let Some(w) = failing_words(l) {
            let line = w.join(" ");
            if !lines.contains(&line) {
                lines.push(line);
            }
        }
    }
    lines
}

/// What a red phase's output says about its failures: without the run's progress lines (`Running`
/// and `Doc-tests` headers, passing and ignored tests) and, once a failing test is listed, the
/// log tail after `--- last output of the log ---`, which shows binaries that passed.
pub fn failure_evidence(out: &str) -> String {
    const MARKER: &str = "--- last output of the log ---";
    let cut_tail = !failing_lines(out.split(MARKER).next().unwrap_or("")).is_empty();
    let mut kept: Vec<&str> = vec![];
    for l in out.lines() {
        if cut_tail && l.trim() == MARKER {
            break;
        }
        let t = l.trim_start();
        let progress = t.starts_with("Running ")
            || t.starts_with("Doc-tests ")
            || (t.starts_with("test ") && (t.ends_with(" ... ok") || t.ends_with(" ... ignored")));
        if !progress {
            kept.push(l);
        }
    }
    kept.join("\n")
}

/// The `[status, binary, test]` words of a failing-test line, `None` for any other line.
pub fn failing_words(line: &str) -> Option<[&str; 3]> {
    const STATUS: [&str; 5] = ["FAIL", "TIMEOUT", "LEAK-FAIL", "EXEC-FAIL", "SIGSEGV"];
    let mut w = line.split_whitespace();
    let (Some(s), Some(b), Some(t), None) = (w.next(), w.next(), w.next(), w.next()) else {
        return None;
    };
    let ok = (STATUS.contains(&s) || s.starts_with("SIG"))
        && s.chars().all(|c| c.is_ascii_uppercase() || c == '-');
    ok.then_some([s, b, t])
}

/// Whether a failing-test binary is a `tests/` target, which only the integration phase runs:
/// nextest's `package::target` (a bin is `package::bin/name`), or the `dir:`/`test:` word a plain
/// `cargo test` log gives one.
pub fn is_integration_binary(binary: &str) -> bool {
    binary.starts_with("dir:")
        || binary.starts_with("test:")
        || binary
            .split_once("::")
            .is_some_and(|(_, target)| !target.contains('/'))
}

fn debug_string(s: &str) -> String {
    let s = s.trim();
    let Some(inner) = s.strip_prefix('"').and_then(|r| r.strip_suffix('"')) else {
        return s.to_string();
    };
    let mut out = String::new();
    let mut it = inner.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(o) => out.push(o),
            None => out.push('\\'),
        }
    }
    out
}

/// The trimmed, non-empty lines that one side of each `assertion `left == right` failed` block
/// holds and the other lacks, once each.
pub fn assertion_delta(out: &str) -> Vec<String> {
    let mut delta: Vec<String> = vec![];
    let mut lines = out.lines();
    while let Some(l) = lines.next() {
        if !l.contains("assertion `left == right` failed") {
            continue;
        }
        let (mut left, mut right) = (None, None);
        for l in lines.by_ref().take(8) {
            let l = l.trim();
            if let Some(v) = l.strip_prefix("left:") {
                left = Some(debug_string(v));
            } else if let Some(v) = l.strip_prefix("right:") {
                right = Some(debug_string(v));
            }
            if left.is_some() && right.is_some() {
                break;
            }
        }
        let (Some(left), Some(right)) = (left, right) else {
            continue;
        };
        let side = |t: &str| -> BTreeSet<String> {
            t.lines()
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(String::from)
                .collect()
        };
        let (a, b) = (side(&left), side(&right));
        for line in left.lines().chain(right.lines()).map(str::trim) {
            if !line.is_empty()
                && a.contains(line) != b.contains(line)
                && !delta.iter().any(|d| d == line)
            {
                delta.push(line.to_string());
            }
        }
    }
    delta
}

/// Every member of `diffs` whose diff adds a line whole-line equal to a `delta` line, in round
/// order, with that line.
pub fn assertion_hits(delta: &[String], diffs: &[MemberDiff]) -> Vec<(Id, String)> {
    diffs
        .iter()
        .filter_map(|d| {
            let line = d
                .added
                .lines()
                .filter_map(|l| l.strip_prefix('+'))
                .map(str::trim)
                .find(|a| delta.iter().any(|x| x == a))?;
            Some((d.id.clone(), line.to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test_id(t5lh2ze)]
    #[test]
    fn assertion_delta_is_the_line_one_side_of_the_failed_assertion_holds_alone() {
        let out = "thread 'x' panicked at gate/src/tests.rs:2701:5:\nassertion `left == right` failed\n  left: \"[profile.default]\\nslow-timeout = { period = \\\"60s\\\", terminate-after = 2 }\\nstatus-level = \\\"skip\\\"\\n\"\n right: \"[profile.default]\\nslow-timeout = { period = \\\"60s\\\", terminate-after = 2 }\\n\"\n";
        assert_eq!(assertion_delta(out), ["status-level = \"skip\""]);
    }

    #[test_id(totvqof)]
    #[test]
    fn assertion_delta_is_empty_without_an_assertion_block_or_a_difference_in_lines() {
        assert!(assertion_delta("FAIL x y\nplain output\n").is_empty());
        let same = "assertion `left == right` failed\n  left: \"a\\nb\"\n right: \"b\\na\"\n";
        assert!(assertion_delta(same).is_empty());
    }

    use super::*;

    fn graph() -> PackageGraph {
        let dirs = [
            ("loom", "loom"),
            ("runtime", "spira-runtime"),
            ("gate", "gate"),
        ];
        PackageGraph {
            dirs: dirs
                .iter()
                .map(|(p, d)| (p.to_string(), d.to_string()))
                .collect(),
            ..Default::default()
        }
    }

    #[test_id(tvq8fvv)]
    #[test]
    fn a_red_naming_one_integration_test_reruns_that_test_alone() {
        let g = PackageGraph {
            dirs: [("testenv".to_string(), "testenv".to_string())].into(),
            ..Default::default()
        };
        let failed = vec!["FAIL dir:testenv lint_does_not_refuse_a_key".to_string()];
        assert_eq!(
            rerun_scope(&failed, Some(&g)),
            vec!["testenv=lint_does_not_refuse_a_key"]
        );
    }

    #[test_id(tzsqs4h)]
    #[test]
    fn a_failure_whose_name_a_test_filter_cannot_take_reruns_its_whole_package() {
        let failed = vec![
            "FAIL runtime::bin odd$name".to_string(),
            "FAIL runtime::bin ok::t".to_string(),
        ];
        assert_eq!(rerun_scope(&failed, None), vec!["runtime"]);
    }

    #[test_id(t8h223d)]
    #[test]
    fn a_dir_word_resolves_to_the_package_in_that_directory_and_an_unowned_one_stays() {
        assert_eq!(
            graph().resolve(&[
                "dir:spira-runtime".into(),
                "gate".into(),
                "dir:nowhere".into()
            ]),
            ["runtime", "gate", "dir:nowhere"]
        );
        let root = PackageGraph {
            dirs: BTreeMap::from([("root".to_string(), String::new())]),
            ..Default::default()
        };
        assert_eq!(root.resolve(&["dir:.".into()]), ["root"]);
    }

    #[test_id(tj3hg6g)]
    #[test]
    fn a_test_word_resolves_to_its_sole_owner_and_stays_unresolved_otherwise() {
        let g = PackageGraph {
            dirs: [
                ("a".to_string(), "a".to_string()),
                ("b".to_string(), "b".to_string()),
            ]
            .into(),
            tests: [
                ("solo".to_string(), vec!["a".to_string()]),
                ("shared".to_string(), vec!["a".to_string(), "b".to_string()]),
            ]
            .into(),
            ..Default::default()
        };
        let words = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            g.resolve(&words(&["test:solo", "test:shared", "test:none"])),
            words(&["a", "test:shared", "test:none"])
        );
    }

    #[test_id(t0vr7up)]
    #[test]
    fn a_test_word_two_packages_share_reruns_the_test_in_each_owner() {
        let g = PackageGraph {
            dirs: [
                ("a".to_string(), "a".to_string()),
                ("b".to_string(), "b".to_string()),
            ]
            .into(),
            tests: [("it".to_string(), vec!["a".to_string(), "b".to_string()])].into(),
            ..Default::default()
        };
        assert_eq!(
            rerun_scope(&["FAIL test:it x::y".to_string()], Some(&g)),
            vec!["a=x::y".to_string(), "b=x::y".to_string()]
        );
    }

    fn reach_graph() -> PackageGraph {
        PackageGraph {
            dirs: [
                ("app".to_string(), "app".to_string()),
                ("lib".to_string(), "lib".to_string()),
                ("lib-deep".to_string(), "lib/deep".to_string()),
                ("other".to_string(), "other".to_string()),
            ]
            .into(),
            deps: [
                ("app".to_string(), ["lib".to_string()].into()),
                ("lib".to_string(), ["lib-deep".to_string()].into()),
            ]
            .into(),
            ..Default::default()
        }
    }

    #[test_id(t2b12lm)]
    #[test]
    fn a_change_reaches_a_failing_package_through_its_own_directory_and_its_dependencies() {
        let g = reach_graph();
        let files = |f: &[&str]| f.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let app = vec!["app".to_string()];
        assert_eq!(
            g.reach(&files(&["app/src/x.rs"]), &app),
            Reach::Reaches(vec!["app".into()])
        );
        assert_eq!(
            g.reach(&files(&["lib/deep/src/y.rs"]), &app),
            Reach::Reaches(vec!["lib-deep".into()])
        );
        assert_eq!(
            g.reach(&files(&["lib/src/z.rs", "other/a.rs"]), &app),
            Reach::Reaches(vec!["lib".into()])
        );
    }

    #[test_id(tonenwe)]
    #[test]
    fn a_change_to_a_package_nothing_failing_depends_on_does_not_reach() {
        let g = reach_graph();
        let lib = vec!["lib".to_string()];
        assert_eq!(
            g.reach(&["other/a.rs".into(), "app/b.rs".into()], &lib),
            Reach::NotReach
        );
    }

    #[test_id(tbqec40)]
    #[test]
    fn a_file_no_package_holds_or_a_red_naming_no_package_cannot_be_told() {
        let g = reach_graph();
        let app = vec!["app".to_string()];
        assert!(
            matches!(g.reach(&["Cargo.lock".into()], &app), Reach::CannotTell(w) if w.contains("Cargo.lock"))
        );
        assert!(matches!(
            g.reach(&["other/a.rs".into()], &[]),
            Reach::CannotTell(_)
        ));
        assert!(
            matches!(g.reach(&["app/a.rs".into()], &["ghost".to_string()]), Reach::CannotTell(w) if w.contains("ghost"))
        );
    }

    #[test_id(tdgrlk6)]
    #[test]
    fn cargo_metadata_gives_directories_dependencies_and_test_targets_and_the_failing_packages() {
        let meta = r#"{"workspace_root":"/w","packages":[
          {"name":"app","manifest_path":"/w/app/Cargo.toml","dependencies":[{"name":"lib"},{"name":"serde"}],"targets":[{"kind":["test"],"name":"it"}]},
          {"name":"lib","manifest_path":"/w/lib/Cargo.toml","dependencies":[],"targets":[]}]}"#;
        let g = PackageGraph::from_metadata(meta).unwrap();
        assert_eq!(g.dirs["lib"], "lib");
        assert_eq!(g.deps["app"], ["lib".to_string()].into());
        assert_eq!(g.tests["it"], ["app".to_string()]);
        assert_eq!(
            g.failing_packages(
                "FAIL app::bin a::t
FAIL test:it x::y
"
            ),
            ["app"]
        );
    }
}
