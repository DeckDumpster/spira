//! The exemption markers on the lines a diff adds: each comment a lint rule reads as leave to
//! break it, with the code it sits on. Only comments are read (and, in a script, the two
//! assignment forms), so a marker quoted in a string is not one.

use super::knob;
use super::rust_src::brace_end;
use source_reads::cover::Covered;
use source_reads::rust::{self, Class, Classified};
use std::collections::BTreeSet;

/// Every marker, and the spira-lint rules that read it. A test holds this to the rules.
const MARKERS: &[(&str, &str)] = &[
    ("batch-job:", "call-deadline, core-full-list"),
    ("clock-safe:", "test-real-clock"),
    ("loop-safe:", "loop-blocking"),
    ("waits-on:", "time-only-wait"),
    ("literal-ok", "literal-lint"), // literal-ok: the marker's own name
    ("unit-test-binary:", "unit-test-binary"),
    ("not a path:", "compile-time-path"),
    ("not-a-lifecycle-list:", "core-full-list"),
    ("ffx-ok", "ffx-vocabulary"), // ffx-ok: the marker's own name
    ("BDQ_READ_CONSIDERED=", "bdq-read"),
    ("STORE_DOOR_CONSIDERED=", "store-door"),
    ("one-test-program:", "one-test-program"),
    ("Sourced, never executed", "script-exec"),
    ("path-ok:", NO_RULE),
];
const NO_RULE: &str = "no spira-lint rule reads it";

pub struct Marker {
    pub line: usize,
    pub name: String,
    pub rules: &'static str,
    /// The comment from the marker's line on, its continuation lines included.
    pub text: String,
    /// The first and last line of the code it sits on.
    pub code: (usize, usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lang {
    Rust,
    Shell,
    /// `#` comments and quoted strings: TOML and YAML.
    Hash,
}

fn lang(path: &str, src: &str) -> Option<Lang> {
    if path.ends_with(".rs") {
        Some(Lang::Rust)
    } else if knob::is_shell(path, src) {
        Some(Lang::Shell)
    } else {
        [".toml", ".yml", ".yaml"]
            .iter()
            .any(|e| path.ends_with(e))
            .then_some(Lang::Hash)
    }
}

/// `src` classified as a script: `#` comments, quoted strings and heredoc bodies. A `$(…)`
/// inside double quotes is code.
fn classify_hash(src: &[u8], shell: bool) -> Classified<'_> {
    let mut class = vec![Class::Code; src.len()];
    let mut pending: Vec<Vec<u8>> = Vec::new();
    // The open parentheses of each substitution a double quote holds.
    let mut substitutions: Vec<usize> = Vec::new();
    let mut quoted = false;
    let mut i = 0;
    while i < src.len() {
        if quoted {
            match src[i] {
                b'"' => quoted = false,
                b'$' if shell && src.get(i + 1) == Some(&b'(') => {
                    substitutions.push(0);
                    quoted = false;
                    i += 1;
                }
                b => {
                    class[i] = Class::Literal;
                    if b == b'\\' && i + 1 < src.len() {
                        i += 1;
                        class[i] = Class::Literal;
                    }
                }
            }
            i += 1;
            continue;
        }
        match src[i] {
            b'\\' => i += 2,
            b'\n' => {
                i += 1;
                for tag in pending.drain(..) {
                    while i < src.len() {
                        let end = src[i..]
                            .iter()
                            .position(|b| *b == b'\n')
                            .map_or(src.len(), |p| i + p);
                        let done = src[i..end].trim_ascii() == tag.as_slice();
                        class[i..end].fill(Class::Literal);
                        i = (end + 1).min(src.len());
                        if done {
                            break;
                        }
                    }
                }
            }
            b'#' if i == 0 || b" \t\n;&|(".contains(&src[i - 1]) => {
                while i < src.len() && src[i] != b'\n' {
                    class[i] = Class::Comment;
                    i += 1;
                }
            }
            b'"' => {
                quoted = true;
                i += 1;
            }
            b'\'' => {
                let start = i + 1;
                i += 1;
                while i < src.len() && src[i] != b'\'' {
                    i += 1;
                }
                class[start.min(src.len())..i.min(src.len())].fill(Class::Literal);
                i += 1;
            }
            b'(' => {
                if let Some(depth) = substitutions.last_mut() {
                    *depth += 1;
                }
                i += 1;
            }
            b')' => {
                match substitutions.last_mut() {
                    Some(0) => {
                        substitutions.pop();
                        quoted = true;
                    }
                    Some(depth) => *depth -= 1,
                    None => {}
                }
                i += 1;
            }
            b'<' if shell && src[i..].starts_with(b"<<") && !src[i..].starts_with(b"<<<") => {
                let rest = &src[i + 2..];
                let rest = rest.strip_prefix(b"-").unwrap_or(rest).trim_ascii_start();
                let tag: Vec<u8> = rest
                    .iter()
                    .skip_while(|b| matches!(b, b'\'' | b'"' | b'\\'))
                    .take_while(|b| b.is_ascii_alphanumeric() || **b == b'_')
                    .copied()
                    .collect();
                if tag.first().is_some_and(|b| !b.is_ascii_digit()) {
                    pending.push(tag);
                }
                i += 2;
            }
            _ => i += 1,
        }
    }
    Classified { src, class }
}

/// The byte ranges of the comments, one per line comment or block comment.
fn comments(cl: &Classified) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < cl.src.len() {
        if cl.class[i] != Class::Comment {
            i += 1;
            continue;
        }
        let start = i;
        while i < cl.src.len() && cl.class[i] == Class::Comment {
            i += 1;
        }
        out.push((start, i));
    }
    out
}

fn word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

/// The offsets where `marker` stands as a word of its own in `text`.
fn occurrences(text: &[u8], marker: &str) -> Vec<usize> {
    let m = marker.as_bytes();
    let open_end = m.last().is_some_and(u8::is_ascii_alphanumeric);
    text.windows(m.len())
        .enumerate()
        .filter(|(i, w)| {
            *w == m
                && (*i == 0 || !word_byte(text[i - 1]))
                && !(open_end && text.get(i + m.len()).is_some_and(|b| word_byte(*b)))
        })
        .map(|(i, _)| i)
        .collect()
}

/// The item id a comment opens with, and where. A doc comment documents its item and is not one.
fn item_id(comment: &[u8]) -> Option<(usize, String)> {
    if comment.starts_with(b"///") || comment.starts_with(b"//!") {
        return None;
    }
    let at = comment
        .iter()
        .position(|b| !matches!(b, b'/' | b'#' | b'*' | b' ' | b'\t'))?;
    let rest = comment[at..].strip_prefix(b"sp-")?;
    let body: String = rest
        .iter()
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
        .map(|b| char::from(*b))
        .collect();
    let body = body.trim_end_matches(['.', '-']);
    (body.len() >= 3).then(|| (at, format!("sp-{body}")))
}

fn words(code: &[u8]) -> impl Iterator<Item = (usize, &[u8])> {
    let ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut i = 0;
    std::iter::from_fn(move || {
        while i < code.len() && !ident(code[i]) {
            i += 1;
        }
        let start = i;
        while i < code.len() && ident(code[i]) {
            i += 1;
        }
        (start < i).then(|| (start, &code[start..i]))
    })
}

/// The Rust loops of `code` as `(keyword, past its closing brace)`.
fn rust_loops(text: &str) -> Vec<(usize, usize)> {
    let code = text.as_bytes();
    let mut out = Vec::new();
    for (at, w) in words(code) {
        if !matches!(w, b"loop" | b"while" | b"for") {
            continue;
        }
        let mut depth = 0i32;
        for (p, b) in code.iter().enumerate().skip(at + w.len()) {
            match b {
                b'(' | b'[' => depth += 1,
                b')' | b']' => depth -= 1,
                b';' | b'}' if depth <= 0 => break,
                b'{' if depth <= 0 => {
                    let in_clause = words(&code[at..p]).any(|(_, w)| w == b"in");
                    if w != b"for" || in_clause {
                        out.push((at, brace_end(text, p)));
                    }
                    break;
                }
                _ => {}
            }
        }
    }
    out
}

/// The shell loops of `code` as `(keyword, past its done)`.
fn shell_loops(code: &[u8]) -> Vec<(usize, usize)> {
    let mut open = Vec::new();
    let mut out = Vec::new();
    for (at, w) in words(code) {
        match w {
            b"while" | b"until" | b"for" | b"select" => open.push(at),
            b"done" => {
                if let Some(from) = open.pop() {
                    out.push((from, at + w.len()));
                }
            }
            _ => {}
        }
    }
    out
}

/// The script lines the comment at `start` sits on: its own when code precedes it, else the
/// next command (with a table header, the whole table).
fn script_cover(cl: &Classified, start: usize, table: bool) -> (usize, usize) {
    let code = cl.code_only();
    let kept = cl.without_comments();
    let line_start = |at: usize| {
        code[..at]
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(0, |p| p + 1)
    };
    let line_end = |at: usize| {
        code[at..]
            .iter()
            .position(|b| *b == b'\n')
            .map_or(code.len(), |p| at + p)
    };
    // Whether the command goes on past the newline at `at`.
    let continued = |at: usize| {
        let line = kept[..at].trim_ascii_end();
        cl.class.get(at) == Some(&Class::Literal)
            || [&b"\\"[..], b"|", b"&&"]
                .iter()
                .any(|tail| line.ends_with(tail))
    };
    let mut from = line_start(start);
    if kept[from..start].trim_ascii().is_empty() {
        let next = kept[start..].iter().position(|b| !b.is_ascii_whitespace());
        from = next.map_or(from, |p| line_start(start + p));
    }
    while from > 0 && continued(from - 1) {
        from = line_start(from - 1);
    }
    let mut depth = 0i32;
    let mut at = from;
    let mut to = line_end(from);
    loop {
        for b in &code[at..to] {
            match b {
                b'(' => depth += 1,
                b')' => depth -= 1,
                _ => {}
            }
        }
        if to >= code.len() || !(depth > 0 || continued(to) || to < start) {
            break;
        }
        at = to;
        to = line_end(to + 1);
    }
    if table && code[from..].trim_ascii_start().starts_with(b"[") {
        while to < code.len() {
            let end = line_end(to + 1);
            let line = kept[to + 1..end].trim_ascii();
            if line.is_empty() || line.starts_with(b"[") {
                break;
            }
            to = end;
        }
    }
    (from, to)
}

/// The statement or call the comment `(start, end)` covers, whole, with the loop around it.
fn covered(
    cl: &Classified,
    lang: Lang,
    shape: &Covered,
    loops: &[(usize, usize)],
    code: &str,
    (start, end): (usize, usize),
) -> (usize, usize) {
    let (from, to) = match lang {
        Lang::Rust => shape.range_of(&cl.src[start..end]).unwrap_or((start, end)),
        _ => script_cover(cl, start, lang == Lang::Hash),
    };
    let from = from
        + code.as_bytes()[from..to]
            .iter()
            .take_while(|b| b.is_ascii_whitespace())
            .count();
    let to = from
        + cl.without_comments()[from..to.max(from)]
            .trim_ascii_end()
            .len();
    let mut to = to.max(from + 1);
    if lang == Lang::Rust && code.as_bytes()[from..to].trim_ascii_end().ends_with(b"{") {
        let open = from + code.as_bytes()[from..to].trim_ascii_end().len() - 1;
        to = brace_end(code, open);
    }
    let around = loops
        .iter()
        .filter(|(a, b)| *a < to && from < *b)
        .filter(|(a, b)| (*a <= from && to <= *b) || (from <= *a && *a < to))
        .min_by_key(|(a, b)| b - a);
    around.map_or((from, to), |(a, b)| (from.min(*a), to.max(*b)))
}

/// The markers of `src` on the lines in `added`.
pub fn added_in(path: &str, src: &str, added: &BTreeSet<usize>) -> Vec<Marker> {
    let Some(lang) = lang(path, src) else {
        return Vec::new();
    };
    let cl = match lang {
        Lang::Rust => rust::classify(src.as_bytes()),
        _ => classify_hash(src.as_bytes(), lang == Lang::Shell),
    };
    let all = comments(&cl);
    // (offset, name, rules, comment index or none for one in code)
    let mut found: Vec<(usize, String, &'static str, Option<usize>)> = Vec::new();
    for (n, &(start, end)) in all.iter().enumerate() {
        let text = &cl.src[start..end];
        for (name, rules) in MARKERS {
            found.extend(
                occurrences(text, name)
                    .into_iter()
                    .map(|at| (start + at, name.to_string(), *rules, Some(n))),
            );
        }
        if let Some((at, id)) = item_id(text) {
            found.push((start + at, id, NO_RULE, Some(n)));
        }
    }
    if lang == Lang::Shell {
        let code = cl.code_only();
        for (name, rules) in MARKERS.iter().filter(|(m, _)| m.ends_with('=')) {
            found.extend(
                occurrences(&code, name)
                    .into_iter()
                    .map(|at| (at, name.to_string(), *rules, None)),
            );
        }
    }
    found.retain(|(at, ..)| added.contains(&cl.line_of(*at)));
    if found.is_empty() {
        return Vec::new();
    }
    found.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    found.dedup_by(|a, b| a.1 == b.1 && cl.line_of(a.0) == cl.line_of(b.0));
    let code = String::from_utf8_lossy(&cl.code_only()).into_owned();
    let shape = Covered::new(&cl, |_| lang == Lang::Rust);
    let loops = match lang {
        Lang::Rust => rust_loops(&code),
        Lang::Shell => shell_loops(code.as_bytes()),
        Lang::Hash => Vec::new(),
    };
    let lines: Vec<&str> = src.lines().collect();
    let last = lines.len().max(1);
    found
        .into_iter()
        .map(|(at, name, rules, comment)| {
            let line = cl.line_of(at);
            let span = comment.map_or((at, at + 1), |n| all[n]);
            let (from, to) = match comment {
                Some(_) => covered(&cl, lang, &shape, &loops, &code, span),
                None => {
                    let (from, to) = script_cover(&cl, at, false);
                    loops
                        .iter()
                        .filter(|(a, b)| *a <= from && to <= *b)
                        .min_by_key(|(a, b)| b - a)
                        .copied()
                        .unwrap_or((from, to))
                }
            };
            Marker {
                line,
                name,
                rules,
                text: text_of(&lines, &cl, comment.map(|n| &all[n..]), line),
                code: (cl.line_of(from).min(last), cl.line_of(to - 1).min(last)),
            }
        })
        .collect()
}

/// The marker's comment, with the comment-only lines that carry its reason on.
fn text_of(
    lines: &[&str],
    cl: &Classified,
    comments: Option<&[(usize, usize)]>,
    line: usize,
) -> String {
    let Some((&(start, end), after)) = comments.and_then(<[_]>::split_first) else {
        return lines.get(line - 1).map_or("", |l| l.trim()).to_string();
    };
    let slice = |a: usize, b: usize| String::from_utf8_lossy(&cl.src[a..b]).trim().to_string();
    let mut out = slice(start, end);
    let own_line = |at: usize| {
        cl.src[..at]
            .iter()
            .rev()
            .take_while(|b| **b != b'\n')
            .all(u8::is_ascii_whitespace)
    };
    let mut prev = end;
    for &(a, b) in after {
        let between = &cl.src[prev..a];
        let adjacent =
            between.trim_ascii().is_empty() && between.iter().filter(|c| **c == b'\n').count() == 1;
        if !own_line(start) || !adjacent {
            break;
        }
        out.push('\n');
        out.push_str(&slice(a, b));
        prev = b;
    }
    out
}
