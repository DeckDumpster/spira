//! The Rust half of design §3.4 ("bd status is inert for work beads", sp-mve9i): a Rust
//! decision that reads a bead's bd `status` or `assignee`. bd holds content; spira-lc holds
//! state — a work bead's READY/WORKING/LANDED is `spira-lc show`/`list`, its holder is the
//! lifecycle row's `holder`, and nothing reads either off a bd row to decide something.
//!
//! The shell half is `lifecycle-read` (shell.rs, a bd show/list in a conditional). Rust has
//! no grammar in this crate, so this is a pass by logical line (`logical.rs`) over the masked source
//! ([`mask_rust`]: comments blanked, string contents blanked), with a short,
//! identifier-like literal's text restored so `"closed"` and `"status"` stay visible while
//! prose inside a longer string never matches. Four shapes are a finding:
//!
//! 1. **compare** — a bd status value (`"open"`, `"in_progress"`, `"closed"`, …) compared
//!    against a status-named expression on the same line: `b.status == "closed"`,
//!    `r.get("status")… != Some("closed")`, `matches!(b.status.as_str(), "open" | …)`.
//! 2. **match** — an arm on a bd status value inside a `match` over a status-named
//!    expression (`match status { "closed" => … }`, `match (st, assignee) { ("in_progress", …`).
//! 3. **query** — a bd query or write filtered by status: a `"--status"` argument (gh spells
//!    its own `--state`, so the flag is bd's alone), or a bd status value handed to a
//!    `…list…(` call (`bd.list(db, &["open", "in_progress"], …)`).
//! 4. **assignee** — a bd row's `assignee` read in a condition (`if`/`match`/`==`/`!=`/
//!    `is_some`/`is_none`): the claim's holder is the lifecycle row's, not bd's.
//!
//! Scope, not an allow-list: test code (a `tests/` directory, a `tests.rs`/`*_tests.rs`
//! file, or what follows a `#[cfg(test)]` module header) decides nothing in production; the
//! `lifecycle` crate is the machine. A bead that is not a work bead — an ask, an alert, an insight, an epic —
//! has no lifecycle row, and its bd status is its only state; a decision over those names
//! the kind it reads through `nonwork_pure` (`spira_config::nonwork`), whose one file, nonwork-pure/src/lib.rs, is the
//! scope that carries bd status for non-work beads.

use crate::finding::{Class, Finding};
use crate::logical;
use regex::Regex;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// bd's status vocabulary (bd 0.5x `--status` values).
const BD_STATUSES: &str = "open|in_progress|closed|blocked|deferred|tombstone|hooked|pinned";

struct Res {
    status_tok: Regex,
    cmp_right: Regex,
    cmp_left: Regex,
    cmp_matches: Regex,
    cmp_contains: Regex,
    boundary: Regex,
    lit: Regex,
    arm: Regex,
    match_head: Regex,
    status_flag: Regex,
    status_flag_bare: Regex,
    status_flag_chain: Regex,
    status_value_line: Regex,
    operands: Regex,
    status_var: Regex,
    other_states: Regex,
    list_call: Regex,
    assignee: Regex,
    assignee_cond: Regex,
}

fn res() -> &'static Res {
    static R: OnceLock<Res> = OnceLock::new();
    R.get_or_init(|| {
        let lit = format!(r#""(?:{BD_STATUSES})""#);
        Res {
            // A status-named expression: an identifier with `status` in it (not a type: those
            // are capitalised, and `.status()` is a process's ExitStatus), the key `"status"`,
            // or the short local `st` the dwarf and landing-pass use for one.
            status_tok: Regex::new(r#"(?:\b[a-z_]*status[a-z_]*\b(?:\s*[^\s(]|\s*$)|"status"|\bst\b)"#).unwrap(),
            cmp_right: Regex::new(&format!(r#"(?:==|!=)\s*(?:Some\(\s*)?{lit}"#)).unwrap(),
            cmp_left: Regex::new(&format!(r#"{lit}\s*\)?\s*(?:==|!=)"#)).unwrap(),
            cmp_matches: Regex::new(&format!(r#"matches!\(([^"]*?){lit}"#)).unwrap(),
            cmp_contains: Regex::new(&format!(r#"\[[^\]]*{lit}[^\]]*\]\s*\.contains\((.*)"#)).unwrap(),
            boundary: Regex::new(r"&&|\|\||[{;|]|=>|\s=\s").unwrap(),
            lit: Regex::new(&lit).unwrap(),
            arm: Regex::new(&format!(r#"{lit}[\s)|,_a-zA-Z(]*(?:\|[^=]*)?=>"#)).unwrap(),
            match_head: Regex::new(r"\bmatch\b").unwrap(),
            status_flag: Regex::new(&format!(r#""--status=(?:{BD_STATUSES})|"--status"\s*,\s*"(?:{BD_STATUSES})(?:,(?:{BD_STATUSES}))*""#)).unwrap(),
            status_flag_bare: Regex::new(r#""--status"(?:\.into\(\)|\.to_string\(\))?\s*[,)]\s*(?:\S.*)?$"#).unwrap(),
            status_flag_chain: Regex::new(&format!(r#""--status"(?:\.into\(\)|\.to_string\(\))?\)\.(?:arg|push)\("(?:{BD_STATUSES})(?:,(?:{BD_STATUSES}))*""#)).unwrap(),
            operands: Regex::new(r"&&|\|\|").unwrap(),
            status_value_line: Regex::new(&format!(r#"^\s*(?:\.arg\(|\.push\()?"(?:{BD_STATUSES})(?:,(?:{BD_STATUSES}))*""#)).unwrap(),
            status_var: Regex::new(r#""list".*"--status"\s*,\s*&?[a-z_]*status|"--status"\s*,\s*&?[a-z_]*statuses|"list".*"--status"\s*,\s*[A-Z][A-Z_]*\b|"--status"\.into\(\)\s*,\s*[a-z_]*status"#).unwrap(),
            other_states: Regex::new(r#""(?:queued|completed|merged|success|failure|waiting|pending|requested|cancelled)""#).unwrap(),
            list_call: Regex::new(&format!(r#"\b[a-z_]*list[a-z_]*\s*\([^;]*{lit}"#)).unwrap(),
            assignee: Regex::new(r#"(?:\.assignee\b|"assignee")"#).unwrap(),
            assignee_cond: Regex::new(r"(?:\bif\b|\bwhile\b|\bmatch\b|==|!=|is_some|is_none|is_some_and)").unwrap(),
        }
    })
}

/// A bd status value compared against a status-named operand: the operand is the piece of
/// the line between the comparison and the nearest boundary before it (`&&`, `||`, `{`, `;`,
/// a closure's `|`, `=>`, an assignment), so `o.status.success() && pr == "closed"` is a
/// PR's state, not a bead's. A line that reads the `"status"` key of a JSON row counts any
/// comparison on it (`get("status")…map(|s| s == "closed")`).
fn compares_status(r: &Res, n: &str) -> bool {
    let keyed = n.contains("\"status\"");
    let operand_is_status = |piece: &str| keyed || r.status_tok.is_match(piece);
    for m in r.cmp_right.find_iter(n) {
        let left = &n[..m.start()];
        let piece = r.boundary.split(left).last().unwrap_or(left);
        if operand_is_status(piece) {
            return true;
        }
    }
    for m in r.cmp_left.find_iter(n) {
        let right = &n[m.end()..];
        let piece = r.boundary.split(right).next().unwrap_or(right);
        if operand_is_status(piece) {
            return true;
        }
    }
    if let Some(c) = r.cmp_matches.captures(n) {
        if operand_is_status(c.get(1).map_or("", |g| g.as_str())) {
            return true;
        }
    }
    if let Some(c) = r.cmp_contains.captures(n) {
        let arg = c.get(1).map_or("", |g| g.as_str());
        if operand_is_status(arg.split(')').next().unwrap_or(arg)) {
            return true;
        }
    }
    false
}

/// The rowless controls — the rule's one NAMED exception (README.md "The rowless
/// controls", the Concierge's ruling on sp-mve9i): `(file, function)`. It is the positive
/// control for "no bead is rowless": a bead with no lifecycle row has no state but bd's, so
/// finding one means asking bd which beads it considers live and looking for each in the
/// machine. That read audits the machine's coverage; it decides nothing about a bead the
/// machine holds. Named here, by file and function, and argued at its definition — not an
/// allow-list file, and a second entry is a design change, not a configuration.
pub const ROWLESS_CONTROLS: &[(&str, &str)] = &[("source-disk/src/host/rowless.rs", "open_ids")];

/// What an operand compares: the last word left of its `==` or `!=`.
fn subject(operand: &str) -> &str {
    let left = operand
        .split_once("==")
        .or_else(|| operand.split_once("!="))
        .map_or(operand, |(l, _)| l);
    left.split_whitespace()
        .last()
        .unwrap_or("")
        .trim_start_matches('(')
}

/// Test code decides nothing in production: a file under a `tests/` directory, or named
/// `tests.rs` / `*_tests.rs`.
pub(crate) fn is_test_file(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    rel.starts_with("tests/")
        || rel.contains("/tests/")
        || name == "tests.rs"
        || name.ends_with("_tests.rs")
}

/// The machine itself, its door to bd and the non-work scope (module doc).
fn in_scope(rel: &str) -> bool {
    !(rel.starts_with("lifecycle/")
        || rel.starts_with("lifecycle-guard/")
        || rel == "nonwork-pure/src/lib.rs"
        // The machine's door to bd: the store half of close/reopen writes bd's status after
        // the row has moved (sp-3fue0j, sp-swh8b8) — a write that follows the machine.
        || rel == "spira-lc/src/bd.rs")
}

/// `text` with every comment and the contents of every string literal blanked to spaces,
/// line structure kept, so a call is never matched inside prose: `"never landed (gate-red)"`
/// or `// landed() used to ...` is not a call. Char literals and lifetimes are left alone
/// (neither can hold a call). Raw strings (`r"…"`, `r#"…"#`) and nested block comments are
/// handled; a quote inside a string is honoured through its escape.
pub(crate) fn mask_rust(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    let blank = |c: u8| if c == b'\n' { b'\n' } else { b' ' };
    while i < b.len() {
        let c = b[i];
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                out.push(b' ');
                i += 1;
            }
            continue;
        }
        if c == b'/' && b.get(i + 1) == Some(&b'*') {
            let mut depth = 0usize;
            while i < b.len() {
                if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    out.extend_from_slice(b"  ");
                    i += 2;
                } else if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    out.extend_from_slice(b"  ");
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    out.push(blank(b[i]));
                    i += 1;
                }
            }
            continue;
        }
        // Raw string: r"…" / r#"…"# / br"…", not part of a longer identifier.
        if c == b'r'
            && (i == 0
                || !is_word_byte(b[i - 1])
                || (b[i - 1] == b'b' && (i < 2 || !is_word_byte(b[i - 2]))))
        {
            let mut j = i + 1;
            while b.get(j) == Some(&b'#') {
                j += 1;
            }
            if b.get(j) == Some(&b'"') {
                let hashes = j - i - 1;
                out.extend_from_slice(&b[i..=j]);
                i = j + 1;
                while i < b.len() {
                    if b[i] == b'"'
                        && b.len() >= i + 1 + hashes
                        && b[i + 1..i + 1 + hashes].iter().all(|&h| h == b'#')
                    {
                        out.extend_from_slice(&b[i..i + 1 + hashes]);
                        i += 1 + hashes;
                        break;
                    }
                    out.push(blank(b[i]));
                    i += 1;
                }
                continue;
            }
        }
        // A char literal (`'"'`, `'\\''`, `b'x'`, `'é'`) is copied whole, so a quote inside one
        // never opens a string; a lifetime (`'a`) has no closing quote and falls through.
        if c == b'\'' {
            let end = if b.get(i + 1) == Some(&b'\\') {
                (i + 3..b.len().min(i + 12)).find(|&j| b[j] == b'\'')
            } else {
                let w = std::str::from_utf8(&b[i + 1..b.len().min(i + 5)])
                    .or_else(|e| std::str::from_utf8(&b[i + 1..i + 1 + e.valid_up_to()]))
                    .ok()
                    .and_then(|t| t.chars().next())
                    .map(char::len_utf8);
                w.filter(|n| b.get(i + 1 + n) == Some(&b'\''))
                    .map(|n| i + 1 + n)
            };
            if let Some(end) = end {
                out.extend_from_slice(&b[i..=end]);
                i = end + 1;
                continue;
            }
        }
        if c == b'"' {
            out.push(b'"');
            i += 1;
            while i < b.len() {
                if b[i] == b'\\' && i + 1 < b.len() {
                    out.push(b' ');
                    out.push(blank(b[i + 1]));
                    i += 2;
                    continue;
                }
                if b[i] == b'"' {
                    out.push(b'"');
                    i += 1;
                    break;
                }
                out.push(blank(b[i]));
                i += 1;
            }
            continue;
        }
        out.push(c);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_default()
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// `code` (masked) with every short, identifier-like string literal's text put back from
/// `orig`, byte for byte (masking keeps lengths), so `"closed"` reads as itself while a
/// long or escaped literal stays blank.
pub(crate) fn restore_short_literals(orig: &str, code: &str) -> String {
    let ob = orig.as_bytes();
    let mut cb = code.as_bytes().to_vec();
    let mut i = 0;
    while i < cb.len() {
        if cb[i] == b'"' {
            if let Some(off) = cb[i + 1..].iter().position(|&c| c == b'"') {
                let end = i + 1 + off;
                let body = &ob[i + 1..end.min(ob.len())];
                if !body.is_empty()
                    && body.len() <= 64
                    && body.iter().all(|&c| {
                        c.is_ascii_alphanumeric()
                            || c == b'_'
                            || c == b'-'
                            || c == b'='
                            || c == b','
                    })
                {
                    cb[i + 1..end].copy_from_slice(body);
                }
                i = end + 1;
                continue;
            }
        }
        i += 1;
    }
    String::from_utf8(cb).unwrap_or_default()
}

pub fn scan_rust(files: &[PathBuf], root: &Path) -> Vec<Finding> {
    let mut findings = Vec::new();
    for path in files {
        let rel = path
            .strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        if is_test_file(&rel) || !in_scope(&rel) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        findings.extend(scan_text(&rel, &text));
    }
    findings
}

pub fn scan_text(rel: &str, text: &str) -> Vec<Finding> {
    let r = res();
    let lines = logical::lines(&restore_short_literals(text, &mask_rust(text)));
    let mut out = Vec::new();
    // The status-named `match` heads still open: (brace depth at the head, line).
    let mut depth: i64 = 0;
    let mut heads: Vec<i64> = Vec::new();
    let controls: Vec<&str> = ROWLESS_CONTROLS
        .iter()
        .filter(|(f, _)| *f == rel)
        .map(|(_, n)| *n)
        .collect();
    // Inside a rowless control: the brace depth its `fn` line opened from.
    let mut control: Option<i64> = None;
    for (idx, line) in lines.iter().enumerate() {
        let n = line.text.as_str();
        if logical::opens_test_module(n) {
            break;
        }
        if control.is_none()
            && controls.iter().any(|name| {
                n.split("fn ").skip(1).any(|rest| {
                    rest.starts_with(name)
                        && rest[name.len()..].trim_start().starts_with(['(', '<'])
                })
            })
        {
            control = Some(depth);
        }
        let in_control = control.is_some();
        let has_status = r.status_tok.is_match(n);
        let mut push = |shape: &str, at: Option<regex::Match<'_>>, detail: String| {
            if in_control {
                return;
            }
            out.push(Finding {
                class: Class::BdStatusRead,
                file: rel.to_string(),
                line: line.source_line(at.map_or(0, |m| m.start())),
                function: None,
                callee: Some(shape.to_string()),
                detail,
            });
        };
        let flag_next = r.status_flag_bare.is_match(n)
            && lines
                .get(idx + 1)
                .is_some_and(|l| r.status_value_line.is_match(&l.text));
        // An operand that names a GitHub run/PR state ("queued", "merged", …) shows its subject
        // is that run or PR; it speaks for no comparison of anything else in the statement.
        let operands: Vec<&str> = r.operands.split(n).collect();
        let elsewhere: Vec<&str> = operands
            .iter()
            .filter(|o| r.other_states.is_match(o))
            .map(|o| subject(o))
            .collect();
        let compares = operands.iter().any(|o| {
            !r.other_states.is_match(o)
                && !elsewhere.contains(&subject(o))
                && r.status_tok.is_match(o)
                && compares_status(r, o)
        });
        if compares {
            push("compare", r.lit.find(n), "a bd status compared to decide; read the bead's state from spira-lc (show/list/state) instead".into());
        } else if r.other_states.is_match(n) {
        } else if !heads.is_empty() && r.arm.is_match(n) {
            push("match", r.lit.find(n), "a match arm on a bd status; read the bead's state from spira-lc (show/list/state) instead".into());
        } else if r.status_flag.is_match(n)
            || r.status_flag_chain.is_match(n)
            || flag_next
            || r.status_var.is_match(n)
            || r.list_call.is_match(n)
        {
            push("query", r.status_flag.find(n).or_else(|| r.lit.find(n)), "a bd query or write filtered by status; ask spira-lc list --state for a work bead's state, or nonwork_pure (spira_config::nonwork) for a non-work bead".into());
        } else if r.assignee.is_match(n) && r.assignee_cond.is_match(n) {
            push("assignee", r.assignee.find(n), "a bd assignee read in a condition; a work bead's holder is spira-lc's (show: holder)".into());
        }
        let opens = n.matches('{').count() as i64;
        let closes = n.matches('}').count() as i64;
        if r.match_head.is_match(n)
            && has_status
            && opens > closes
            && !r.lit.is_match(n.split("match").next().unwrap_or(""))
        {
            heads.push(depth);
        }
        depth += opens - closes;
        if control.is_some_and(|d| depth <= d && opens + closes > 0) {
            control = None;
        }
        while heads.last().is_some_and(|&d| depth <= d) {
            heads.pop();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shapes(src: &str) -> Vec<(usize, String)> {
        scan_text("x/src/a.rs", src)
            .into_iter()
            .map(|f| (f.line, f.callee.unwrap()))
            .collect()
    }

    #[test_id(tfj2bwm)]
    #[test]
    fn masking_blanks_comments_and_string_contents_and_keeps_lines() {
        let src =
            "let a = f(x); // f(y)\nlet s = \"never f(z)\";\n/* f(z)\n */ g(r#\"f(\"q\")\"#);\n";
        let m = mask_rust(src);
        assert_eq!(m.lines().count(), src.lines().count());
        let l: Vec<&str> = m.lines().collect();
        assert!(l[0].contains("f(x)"), "{m}");
        assert!(!l[0].contains("f(y)"), "{m}");
        assert!(!l[1].contains("f("), "{m}");
        assert!(!l[2].contains("f("), "{m}");
        assert!(!l[3].contains("f("), "{m}");
        // A quote in a char literal opens no string: the call after it is still seen, and
        // a lifetime is not a char literal.
        let m = mask_rust(
            "let q = b'\"'; let e = '\\''; fn f<'a>(x: &'a str) { g(x); }\nlet s = \"g(\";\n",
        );
        let l: Vec<&str> = m.lines().collect();
        assert!(l[0].contains("g(x)"), "{m}");
        assert!(!l[1].contains("g("), "{m}");
    }

    #[test_id(tg2m27b)]
    #[test]
    fn each_shape_is_found() {
        let src = r#"fn a(b: &Bead) -> bool { b.status == "closed" }
fn b(r: &Value) -> bool { r.get("status").and_then(|s| s.as_str()) != Some("closed") }
fn c(b: &Bead) -> bool { matches!(b.status.as_str(), "open" | "in_progress") }
fn d(st: &str) { if st != "closed" { x() } }
fn e(status: &str) -> u8 {
    match status {
        "closed" => 1,
        _ => 0,
    }
}
fn f() { bd(&["list", "--status", "open", "--json"]); }
fn g() { let _ = bd.list(db, &["open", "in_progress"], None, None); }
fn h(b: &Bead) -> bool { if b.assignee.is_some() { true } else { false } }
"#;
        assert_eq!(
            shapes(src),
            vec![
                (1, "compare".into()),
                (2, "compare".into()),
                (3, "compare".into()),
                (4, "compare".into()),
                (7, "match".into()),
                (11, "query".into()),
                (12, "query".into()),
                (13, "assignee".into()),
            ]
        );
    }

    #[test_id(teg36ud)]
    #[test]
    fn prose_other_states_and_tests_are_not_bd_status_reads() {
        let src = r#"// b.status == "closed" was the old check
fn a() { eprintln!("status == \"closed\" is never read"); }
fn b(o: &Output) -> bool { o.status.success() }
fn c(s: &str) -> Kind { match s { "closed" => Kind::C, _ => Kind::O } }
fn d(pr: &str) -> bool { pr == "closed" }
fn e(gh: &Gh) { gh.call(&["pr", "list", "--state", "open"]); }
fn f(q: &Path) -> PathBuf { q.join("closed") }
fn g(b: &Bead) -> String { b.assignee.clone().unwrap_or_default() }
#[cfg(test)]
mod tests {
    fn t(b: &Bead) { assert!(b.status == "closed"); }
}
"#;
        assert_eq!(shapes(src), Vec::<(usize, String)>::new());
    }

    #[test_id(t62bsvq)]
    #[test]
    fn a_match_closes_with_its_braces() {
        let src = r#"fn e(status: &str) -> u8 {
    let n = match status {
        "open" => 1,
        _ => 0,
    };
    match kind {
        "open" => 2,
        _ => n,
    }
}
"#;
        assert_eq!(shapes(src), vec![(3, "match".into())]);
    }

    /// The rowless controls are exempt by file and function, and only there: the same body
    /// in another function, or in another file, is a finding.
    #[test_id(tci4pfv)]
    #[test]
    fn the_rowless_controls_are_named_exceptions_and_nothing_else_is() {
        let body = |name: &str| {
            format!(
                "pub fn {name}(snap: &Snapshot) -> Vec<String> {{\n    snap.list.iter().filter(|b| matches!(b.status.as_str(), \"open\" | \"in_progress\")).map(|b| b.id.clone()).collect()\n}}\nfn after(b: &Bead) -> bool {{ b.status == \"closed\" }}\n"
            )
        };
        let lines = |rel: &str, name: &str| {
            scan_text(rel, &body(name))
                .into_iter()
                .map(|f| f.line)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            lines("source-disk/src/host/rowless.rs", "open_ids"),
            vec![4],
            "the control is exempt, the fn after it is not"
        );
        assert_eq!(
            lines("source-disk/src/host/rowless.rs", "open_ids_too"),
            vec![2, 4],
            "a name that only starts the same"
        );
        assert_eq!(
            lines("sentinel/src/store.rs", "rowless"),
            vec![2, 4],
            "the same name in another file"
        );
    }

    #[test_id(tbah8pq)]
    #[test]
    fn test_files_and_the_machine_are_out_of_scope() {
        assert!(is_test_file("sentinel/src/tests.rs"));
        assert!(is_test_file("spira-claim/src/unpoison_tests.rs"));
        assert!(is_test_file("loom/tests/endpoint.rs"));
        assert!(!is_test_file("sentinel/src/store.rs"));
        assert!(!in_scope("lifecycle/src/bead.rs"));
        assert!(in_scope("spira-lc/src/close_on_land.rs"));
    }

    #[test_id(tj6k57m)]
    #[test]
    fn only_the_non_work_scopes_own_file_is_exempt_and_a_status_comparison_elsewhere_is_a_finding()
    {
        let compare = "fn open(b: &Bead) -> bool { b.status == \"open\" }\n";
        assert!(!in_scope("nonwork-pure/src/lib.rs"));
        for rel in [
            "spira-config/src/nonwork.rs",
            "deciders/bead-sweep/src/lib.rs",
            "nonwork-pure/src/other.rs",
        ] {
            assert!(in_scope(rel), "{rel}");
            assert_eq!(scan_text(rel, compare).len(), 1, "{rel}");
        }
    }
}
