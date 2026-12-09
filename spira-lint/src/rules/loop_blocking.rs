//! `loop-blocking` — nothing that blocks runs on the runtime's event loop or in its handlers
//! (law-an-event-loop-never-blocks). Contract and known limits: DESIGN.md.
//!
//! A match is exempt inside the arguments of an `offload(…)` or `on_pool(…)` call, or on a line marked
//! `// loop-safe: <why>` (or under an unbroken comment block that carries it). The marker is
//! read from comment bytes only. A handler module takes neither exit.
//!
//! Existing violations are counted in `spira-lint/loop-blocking-allow`, which only shrinks.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use regex::bytes::Regex;

use super::call_deadline::{fn_spans, is_marked, marked_lines, trimmed};
use crate::lex::cover::Covered;
use crate::lex::rust::{self, Class};
use crate::rust_test::{shape, whole_test_files, Shape};
use crate::{Entry, Finding, LintError, Rule, Tree};

pub struct LoopBlocking;

const NAME: &str = "loop-blocking";
const ALLOW_FILE: &str = "spira-lint/loop-blocking-allow";
const OFFLOAD_FILE: &str = "runtime/src/offload.rs";
const LOOP_MODULES: &[&str] = &[
    "runtime/src/host.rs",
    "spira-runtime/src/notify.rs",
    "spira-runtime/src/main.rs",
];
const HANDLER_MODULES: &[&str] = &[
    "runtime-watchers/src/",
    "runtime/src/heartbeat.rs",
    "runtime/src/engine.rs",
];

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("static regex"))
}

fn marker_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"loop-safe:\s*\S")
}

pub struct Hit {
    pub line: usize,
    pub message: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Loop,
    Handler,
    Other,
}

fn kind_of(path: &str) -> Kind {
    if LOOP_MODULES.contains(&path) {
        Kind::Loop
    } else if HANDLER_MODULES.iter().any(|h| {
        if h.ends_with('/') {
            path.starts_with(h)
        } else {
            path == *h
        }
    }) {
        Kind::Handler
    } else {
        Kind::Other
    }
}

fn in_scope(path: &str) -> bool {
    (path.starts_with("runtime/src/")
        || path.starts_with("runtime-host/src/")
        || path.starts_with("spira-runtime/src/"))
        && path.ends_with(".rs")
}

/// The index of the bracket closing the one at `open`, over code-only bytes.
fn close_of(code: &[u8], open: usize) -> usize {
    let (o, c) = if code[open] == b'(' {
        (b'(', b')')
    } else {
        (b'{', b'}')
    };
    let mut depth = 0i32;
    for (i, &b) in code.iter().enumerate().skip(open) {
        if b == o {
            depth += 1;
        } else if b == c {
            depth -= 1;
            if depth == 0 {
                return i;
            }
        }
    }
    code.len()
}

/// Byte ranges of every `async fn` body and `async {}` / `async move {}` block.
fn async_ranges(code: &[u8]) -> Vec<(usize, usize)> {
    static BLOCK: OnceLock<Regex> = OnceLock::new();
    let mut out = Vec::new();
    for f in fn_spans(code) {
        let before = code[..f.start].trim_ascii_end();
        let before = before
            .strip_suffix(b"unsafe")
            .map_or(before, |b| b.trim_ascii_end());
        if before.ends_with(b"async")
            && !before[..before.len() - 5]
                .last()
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
        {
            out.push((f.start, f.end));
        }
    }
    for m in re(&BLOCK, r"\basync\s+(?:move\s+)?\{").find_iter(code) {
        let open = m.end() - 1;
        out.push((open, close_of(code, open)));
    }
    out
}

/// Byte ranges of the argument list of every `offload(…)` or `on_pool(…)` call.
fn offload_ranges(code: &[u8]) -> Vec<(usize, usize)> {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"\b(?:offload|on_pool)\s*\(")
        .find_iter(code)
        .map(|m| (m.end() - 1, close_of(code, m.end() - 1)))
        .collect()
}

fn within(ranges: &[(usize, usize)], at: usize) -> bool {
    ranges.iter().any(|(a, b)| *a <= at && at < *b)
}

/// The path segments written directly before `at`, e.g. `tokio::net::` for `tokio::net::TcpStream`.
fn path_before(code: &[u8], at: usize) -> &[u8] {
    let from = code[..at]
        .iter()
        .rposition(|b| !(b.is_ascii_alphanumeric() || *b == b'_' || *b == b':'))
        .map_or(0, |p| p + 1);
    &code[from..at]
}

fn is_tokio(code: &[u8], at: usize) -> bool {
    path_before(code, at).starts_with(b"tokio::")
}

fn blocking_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r"\bstd::fs\b|\bfs::|\bFile::(?:open|create)\b|\bOpenOptions\b|\bread_dir\b|\bstd::net\b|\b(?:Tcp|Udp|Unix)Stream::|\bUdpSocket::|\bUnix(?:Datagram|Listener)::|\bsend_to_addr\b|\bstd::process\b|\bCommand::new\b|\bthread::sleep\b|\bflock\b|\bureq::|\blc_call\s*\(|\bblock_on\s*\(|\be?println!|\bstd::io::stdin\b",
    )
}

fn lock_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"\.lock\s*\(\s*\)")
}

fn port_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r"\.(?:run_until_idle|pump|tick)\s*\(|\bengine\s*\.\s*(?:submit|complete)\s*\(|\bExecutor::(?:submit|complete)\s*\(|\bEngine::open\s*\(|\bopen_engine\s*\(|\.with_marker\s*\(|\bSettings::load\s*\(",
    )
}

fn spawn_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"\bspawn_blocking\s*\(")
}

fn word(code: &[u8], m: regex::bytes::Match<'_>) -> String {
    String::from_utf8_lossy(&code[m.start()..m.end()])
        .trim()
        .trim_end_matches('(')
        .to_string()
}

/// Every loop-blocking violation in one Rust source at `path`; `in_test` says whether a byte
/// offset is test code, which is exempt.
pub fn scan(path: &str, src: &[u8], in_test: &dyn Fn(usize) -> bool) -> Vec<Hit> {
    let kind = kind_of(path);
    let cl = rust::classify(src);
    let code = cl.code_only();
    let asyncs = async_ranges(&code);
    let offloads = offload_ranges(&code);
    let lines: Vec<&[u8]> = src.split(|b| *b == b'\n').collect();
    let marked = marked_lines(src, marker_re(), |i| cl.class[i] == Class::Comment);
    let skip_above = |t: &[u8]| {
        let t = trimmed(t);
        t.starts_with(b"//") || t.starts_with(b"/*") || t.starts_with(b"*")
    };
    let is_use = |at: usize| {
        let from = code[..at]
            .iter()
            .rposition(|b| matches!(b, b';' | b'{' | b'}'))
            .map_or(0, |p| p + 1);
        let stmt = code[from..at].trim_ascii_start();
        stmt.starts_with(b"use ")
            || stmt.starts_with(b"pub use ")
            || stmt.starts_with(b"pub(crate) use ")
    };

    let on_loop = |at: usize| kind != Kind::Other || within(&asyncs, at);
    let covered = Covered::new(&cl, |c| marker_re().is_match(c));
    let exempt = |at: usize| {
        kind != Kind::Handler
            && (within(&offloads, at)
                || covered.has(at)
                || is_marked(&lines, &marked, cl.line_of(at), skip_above))
    };

    let mut seen: BTreeSet<(usize, String)> = BTreeSet::new();
    let mut out = Vec::new();
    let mut add = |at: usize, what: String, why: &str| {
        if seen.insert((at, what.clone())) {
            let line = cl.line_of(at);
            out.push(Hit {
                line,
                message: format!("{what} {why}"),
            });
        }
    };

    for m in blocking_re().find_iter(&code) {
        let at = m.start();
        if in_test(at) || !on_loop(at) || exempt(at) || is_tokio(&code, at) || is_use(at) {
            continue;
        }
        add(at, format!("`{}`", word(&code, m)), "blocks the event loop");
    }
    for m in lock_re().find_iter(&code) {
        let at = m.start();
        if in_test(at)
            || !on_loop(at)
            || exempt(at)
            || code[m.end()..].trim_ascii_start().starts_with(b".await")
        {
            continue;
        }
        add(at, "`.lock()`".to_string(), "blocks the event loop");
    }
    if kind != Kind::Handler {
        for m in port_re().find_iter(&code) {
            let at = m.start();
            if in_test(at) || !on_loop(at) || exempt(at) {
                continue;
            }
            add(
                at,
                format!("`{}`", word(&code, m)),
                "is an engine or port call on the event loop",
            );
        }
    }
    if path != OFFLOAD_FILE {
        for m in spawn_re().find_iter(&code) {
            let at = m.start();
            if in_test(at) || exempt(at) || is_use(at) {
                continue;
            }
            add(
                at,
                "`spawn_blocking`".to_string(),
                "outside `runtime::offload`",
            );
        }
    }
    out.sort_by_key(|h| h.line);
    out
}

/// Every violation in the walk, before the allow list.
pub fn violations(tree: &Tree) -> Vec<(String, Hit)> {
    let files: Vec<&Entry> = tree.entries.iter().filter(|e| in_scope(&e.path)).collect();
    let shapes: Vec<(&Entry, Shape)> = files
        .iter()
        .filter_map(|e| tree.content(e).map(|c| (*e, shape(c))))
        .collect();
    let whole = whole_test_files(tree, &shapes);
    let mut out = Vec::new();
    for (e, s) in &shapes {
        if whole.contains(&e.path) {
            continue;
        }
        let Some(src) = tree.content(e) else { continue };
        let hits = scan(&e.path, src, &|at| {
            s.regions.iter().any(|(a, b)| *a <= at && at < *b)
        });
        out.extend(hits.into_iter().map(|h| (e.path.clone(), h)));
    }
    out.sort_by(|a, b| (&a.0, a.1.line).cmp(&(&b.0, b.1.line)));
    out
}

impl Rule for LoopBlocking {
    fn name(&self) -> &'static str {
        NAME
    }

    fn allow_file(&self) -> Option<&'static str> {
        Some(ALLOW_FILE)
    }

    fn allows_sites(&self) -> bool {
        true
    }

    fn legacy_form(&self) -> Option<crate::allowance::Legacy> {
        Some(crate::allowance::Legacy::CountPath)
    }

    fn applies_to(&self, e: &Entry) -> bool {
        in_scope(&e.path)
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        Ok(violations(tree)
            .into_iter()
            .map(|(path, h)| Finding {
                rule: NAME,
                path,
                line: Some(h.line),
                message: h.message,
            })
            .collect())
    }

    fn hint(&self) -> &'static str {
        "a blocking call on the event loop stops every turn, the watchdog kick included \
(law-an-event-loop-never-blocks). Wrap the call in `runtime::offload` and await it under a deadline, \
or move the I/O behind a port that the offloaded engine calls. A line that really cannot block carries \
`// loop-safe: <why>`; a handler module takes no exemption. Existing violations are counted in \
spira-lint/loop-blocking-allow, which only shrinks."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(LoopBlocking)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn hits(src: &str) -> usize {
        scan("runtime/src/sources.rs", src.as_bytes(), &|_| false).len()
    }

    #[test_id(t408cla)]
    #[test]
    fn a_blocking_call_in_an_on_pool_argument_list_is_exempt_and_outside_it_is_not() {
        let planted = "async fn a() { let _ = std::fs::read(\"x\"); }";
        assert_eq!(hits(planted), 1, "the matcher can find an offender");
        let pooled =
            "async fn a() { let _ = on_pool(\"w\", Arc::new(|| std::fs::read(\"x\"))).await; }";
        assert_eq!(hits(pooled), 0);
    }

    const BLOCKS: &str = "async fn a() { let _ = std::fs::read(\"x\"); }\n";

    fn run(t: &TempDir, files: &[&str]) -> Result<Vec<String>, LintError> {
        let tree = Tree::from_paths(t.path(), files.iter().copied(), std::iter::empty::<&str>());
        crate::check_allowed(&tree, &LoopBlocking)
            .map(|v| v.iter().map(|f| f.to_string()).collect())
    }

    #[test_id(tlo6foa)]
    #[test]
    fn an_allowed_file_moved_to_a_new_path_needs_no_edit_to_the_allow_file() {
        let t = TempDir::new("lb-move");
        t.write(ALLOW_FILE, "1\n");
        t.write("runtime/src/sources.rs", BLOCKS);
        assert!(run(&t, &["runtime/src/sources.rs"]).unwrap().is_empty());
        t.remove("runtime/src/sources.rs");
        t.write("runtime-host/src/sources.rs", BLOCKS);
        assert_eq!(
            run(&t, &["runtime-host/src/sources.rs"]).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test_id(tnoby4m)]
    #[test]
    fn a_site_beyond_the_count_is_found_and_a_count_above_the_sites_is_lowered() {
        let t = TempDir::new("lb-count");
        t.write(ALLOW_FILE, "1\n");
        t.write("runtime/src/a.rs", BLOCKS);
        t.write("runtime/src/b.rs", BLOCKS);
        let got = run(&t, &["runtime/src/a.rs", "runtime/src/b.rs"]).unwrap();
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(
            got.iter().all(|f| f.ends_with("(1 allowed, 2 found)")),
            "{got:?}"
        );
        t.write(ALLOW_FILE, "3\n");
        assert_eq!(
            run(&t, &["runtime/src/a.rs", "runtime/src/b.rs"]).unwrap(),
            vec!["loop-blocking: spira-lint/loop-blocking-allow:1: allows 3 sites, which now has 2 — lower it to 2 (the list only shrinks)"]
        );
    }
}
