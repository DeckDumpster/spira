//! `outside-door` — a push or a GitHub write goes through `spira_config::outside`, which ends it at
//! its time limit. Contract: ../../README.md.

use std::sync::OnceLock;

use regex::bytes::Regex;

use crate::lex::rust;
use crate::rust_test::{shape, whole_test_files, Shape};
use crate::spans::{enclosing, fn_spans, is_marked, marked_lines, trimmed};
use crate::{Entry, Finding, LintError, Rule, Tree};

pub struct OutsideDoor;

const NAME: &str = "outside-door";
const OWN_SOURCE: &str = "spira-lint/src/rules/outside_door.rs";
/// Runs on GitHub's runners (`gate.yml` calls it), which are no installation.
const RUNNER_SCRIPTS: &[&str] = &["spira/release-retract.sh"];
const MESSAGE: &str = "a change outside Spira that goes round the door (spira_config::outside)";

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("static regex"))
}

fn rust_write() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        concat!(
            r#"(?:\[|\.args?\()(?:[^\[\]();]|\([^()]*\))*?"push"|"#,
            r#""pr"\s*,\s*"(?:create|merge|close|comment|edit|ready|reopen|review)"|"#,
            r#""issue"\s*,\s*"(?:create|close|comment|edit|reopen|delete)"|"#,
            r#""run"\s*,\s*"(?:cancel|rerun|delete)"|"#,
            r#""workflow"\s*,\s*"(?:run|enable|disable)"|"#,
            r#""release"\s*,\s*"(?:create|delete|edit|upload)"|"#,
            r#""(?:variable|secret)"\s*,\s*"(?:set|delete)"|"#,
            r#""(?:--method|-X)"\s*,\s*"(?:POST|PUT|PATCH|DELETE)""#,
        ),
    )
}

/// A write by HTTP, looked for only in a file that speaks to GitHub.
fn http_write() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r#"\b(?:call|request)\(\s*"(?:POST|PUT|PATCH|DELETE)"|\.(?:post|put|patch)\("#,
    )
}

fn door() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r"\boutside\s*::\s*(?:change|change_within|within)\b|\.\s*(?:change|change_merged)\s*\(",
    )
}

/// Whether the statement holding `at` names the door, or builds on a command bound from it.
fn through_door(code: &[u8], at: usize, body: (usize, usize)) -> bool {
    let from = code[..at]
        .iter()
        .rposition(|b| matches!(b, b';' | b'{' | b'}'))
        .map_or(0, |p| p + 1);
    let head = trimmed(&code[from..at]);
    if door().is_match(head) {
        return true;
    }
    let receiver: Vec<u8> = head
        .iter()
        .copied()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .collect();
    if receiver.is_empty() {
        return false;
    }
    let bound = format!(
        r"\blet\s+(?:mut\s+)?{}\s*=[^;]*\boutside\s*::\s*change",
        String::from_utf8_lossy(&receiver)
    );
    Regex::new(&bound).is_ok_and(|r| r.is_match(&code[body.0..body.1]))
}

/// The 1-based lines of `src` where a write is not through the door, test regions aside.
fn scan_rust(src: &[u8], shape: &Shape) -> Vec<usize> {
    static MARK: OnceLock<Regex> = OnceLock::new();
    let cl = rust::classify(src);
    let code = cl.code_only();
    let text = cl.without_comments();
    let github = text.windows(10).any(|w| w == b"vnd.github");
    let mut hits: Vec<usize> = rust_write().find_iter(&text).map(|m| m.start()).collect();
    if github {
        hits.extend(http_write().find_iter(&text).map(|m| m.start()));
    }
    if hits.is_empty() {
        return Vec::new();
    }
    hits.sort_unstable();
    let spans = fn_spans(&code);
    let lines = crate::lines(src);
    let marked = marked_lines(src, re(&MARK, r"outside-door:\s*\S"), |i| {
        code.get(i) == Some(&b' ') && text.get(i) == Some(&b' ')
    });
    hits.into_iter()
        .filter(|&at| !shape.regions.iter().any(|(a, b)| *a <= at && at < *b))
        .filter(|&at| {
            let body = enclosing(&spans, at).map_or((0, code.len()), |s| (s.start, s.end));
            !through_door(&code, at, body)
        })
        .map(|at| cl.line_of(at))
        .filter(|&line| {
            !is_marked(&lines, &marked, line, |l| {
                trimmed(l).starts_with(b"//") || trimmed(l).starts_with(b"#[")
            })
        })
        .collect()
}

/// A command at the head of a shell line, or one a rune tells its reader to type.
fn shell_write() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        concat!(
            r#"(?:^\s*(?:#\s*)?|[;&|(]\s*|\b(?:then|do|else|if)\s+|\btimeout\s+\S+\s+)"#,
            r#"(?:!\s*)?(?:[A-Za-z_]\w*=(?:"[^"]*"|'[^']*'|[^\s"']*)\s+)*"#,
            r#"(?:git(?:\s+-[Cc]\s+(?:"[^"]*"|'[^']*'|[^\s"'])+|\s+--[\w-]+(?:=\S+)?)*\s+push\b|"#,
            r#"(?:ghq?|"?\$\{?SPIRA_GH[^\s"]*"?)\s+(?:"#,
            r#"pr\s+(?:create|merge|close|comment|edit|ready|reopen|review)|"#,
            r#"issue\s+(?:create|close|comment|edit|reopen|delete)|"#,
            r#"run\s+(?:cancel|rerun|delete)|workflow\s+(?:run|enable|disable)|"#,
            r#"release\s+(?:create|delete|edit|upload)|(?:variable|secret)\s+(?:set|delete)|"#,
            r#"api\b.*(?:-X|--method)[ =]?(?:POST|PUT|PATCH|DELETE))\b)"#,
        ),
    )
}

/// Comment lines count only in a rune, where they are instructions.
fn scan_shell(src: &[u8], rune: bool) -> Vec<usize> {
    crate::lines(src)
        .iter()
        .enumerate()
        .filter(|(_, l)| rune || !trimmed(l).starts_with(b"#"))
        .filter(|(_, l)| shell_write().is_match(l))
        .map(|(i, _)| i + 1)
        .collect()
}

impl Rule for OutsideDoor {
    fn name(&self) -> &'static str {
        NAME
    }

    fn applies_to(&self, e: &Entry) -> bool {
        e.tracked
            && [".rs", ".sh", ".rune"].iter().any(|x| e.path.ends_with(x))
            && !e.path.starts_with("spira/test-fixtures/")
            && !e.path.split('/').any(|d| d == "tests")
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        let files = crate::scope(tree, self)?;
        let shapes: Vec<(&Entry, Shape)> = files
            .iter()
            .filter(|e| e.path.ends_with(".rs"))
            .filter_map(|e| tree.content(e).map(|c| (*e, shape(c))))
            .collect();
        let whole = whole_test_files(tree, &shapes);
        let mut found: Vec<(&str, usize)> = Vec::new();
        for (e, s) in &shapes {
            if e.path == OWN_SOURCE || whole.contains(&e.path) {
                continue;
            }
            let Some(src) = tree.content(e) else { continue };
            found.extend(scan_rust(src, s).into_iter().map(|l| (e.path.as_str(), l)));
        }
        for e in files.iter().filter(|e| !e.path.ends_with(".rs")) {
            if RUNNER_SCRIPTS.contains(&e.path.as_str()) {
                continue;
            }
            let Some(src) = tree.content(e) else { continue };
            let hits = scan_shell(src, e.path.ends_with(".rune"));
            found.extend(hits.into_iter().map(|l| (e.path.as_str(), l)));
        }
        Ok(found
            .into_iter()
            .map(|(path, line)| Finding {
                rule: NAME,
                path: path.to_string(),
                line: Some(line),
                message: MESSAGE.into(),
            })
            .collect())
    }

    fn hint(&self) -> &'static str {
        "Rust: spira_config::outside (forge: Gh::change). Shell: `spira-config outside <program> ...`. Not a change outside Spira: say why in an `outside-door:` comment."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(OutsideDoor)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rust_hits(src: &str) -> Vec<usize> {
        scan_rust(src.as_bytes(), &shape(src.as_bytes()))
    }

    #[test_id(thcrjiu)]
    #[test]
    fn a_rust_write_round_the_door_is_found_and_one_through_it_is_not() {
        for round in [
            "fn f(g: &Git) { g.ok(&[\"push\", \"-q\"]); }",
            "fn f() { Command::new(\"git\").arg(\"push\").status(); }",
            "fn f(c: &mut Command) { c.args([\"-C\", d.to_str(), \"push\"]); }",
            "fn f() { run(&[\"-c\", cfg, \"push\"]); }",
            "fn f(gh: &dyn Gh) { gh.call(None, &[\"pr\", \"merge\", n]); }",
            "fn f(c: &mut Command) {\n    c.args([\"issue\", \"comment\", n]);\n}",
            "fn f() { let a = spira_config::outside::change(\"git\"); run(&[\"push\"]); }",
            "const A: &str = \"vnd.github\";\nfn f(s: &S) { s.call(\"PATCH\", None); }",
        ] {
            assert_eq!(rust_hits(round).len(), 1, "{round}");
        }
        for through in [
            "fn f(gh: &dyn Gh) { gh.change(None, &[\"pr\", \"merge\", n]); }",
            "fn f() { spira_config::outside::change(\"git\").arg(\"-C\").args([\"push\"]); }",
            "fn f() {\n    let mut c = spira_config::outside::change(\"git\");\n    c.arg(\"push\");\n}",
            "fn f(r: &R) {\n    // outside-door: into this run's own VM.\n    r.args([\"push\"]);\n}",
            "// gh pr merge: [\"pr\", \"merge\"]\nfn f() {}",
            "#[cfg(test)]\nmod tests {\n    fn t() { git(&[\"push\"]); }\n}",
        ] {
            assert_eq!(rust_hits(through), Vec::<usize>::new(), "{through}");
        }
    }

    #[test_id(tyuycjq)]
    #[test]
    fn a_shell_or_rune_write_is_found_only_where_it_would_run() {
        let sh = b"git -C \"$w\" push\nx=$(timeout 30 git push 2>&1)\n( cd r && ghq workflow run g.yml )\n# git push\ncase $c in *\"git push\"*) ;; esac\nspira-config outside git push\ngit -c a.b=\"c d\" push\nGIT_SSH=x git push\n! git push\n";
        assert_eq!(scan_shell(sh, false), vec![1, 2, 3, 7, 8, 9]);
        let rune = b"#      git push origin b\n#      gh workflow run w.yml\n# before gh workflow run resolves it\n#      spira-config outside git push origin b\n";
        assert_eq!(scan_shell(rune, true), vec![1, 2]);
    }
}
