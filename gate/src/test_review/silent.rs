//! The ways a test can end green without asserting: a `return` before its assertions, and
//! assertions that all sit where only a failure reaches them. Marks to be judged, not verdicts.

use super::rust_src::{self, Item};
use std::collections::BTreeSet;

#[derive(Debug, PartialEq, Eq)]
pub enum Way {
    Return,
    ErrorPathOnly,
}

impl Way {
    pub fn says(&self) -> &'static str {
        match self {
            Way::Return => "returns before its assertions",
            Way::ErrorPathOnly => "asserts only on an error path",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Mark {
    pub line: usize,
    pub way: Way,
    pub text: String,
}

fn ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

struct Body<'a> {
    code: &'a [u8],
    /// Matching bracket of each bracket byte.
    pair: Vec<usize>,
    /// The braces of each function-like body: the function, closures, async blocks, nested fns.
    scopes: Vec<(usize, usize)>,
}

impl<'a> Body<'a> {
    fn new(code: &'a [u8]) -> Option<Body<'a>> {
        let mut pair = vec![0; code.len()];
        let mut stack = Vec::new();
        for (i, b) in code.iter().enumerate() {
            match b {
                b'(' | b'[' | b'{' => stack.push(i),
                b')' | b']' | b'}' => {
                    if let Some(o) = stack.pop() {
                        pair[o] = i;
                        pair[i] = o;
                    }
                }
                _ => {}
            }
        }
        let mut body = Body {
            code,
            pair,
            scopes: Vec::new(),
        };
        let mut braces = (0..code.len()).filter(|&i| code[i] == b'{' && body.pair[i] > i);
        let outer = braces.next()?;
        let inner: Vec<usize> = braces.filter(|&i| body.opens_function(i)).collect();
        body.scopes = std::iter::once(outer)
            .chain(inner)
            .map(|o| (o, body.pair[o]))
            .collect();
        Some(body)
    }

    /// The words of the header ending at `open`, back to the nearest statement boundary.
    fn header(&self, open: usize) -> &[u8] {
        let mut i = open;
        while i > 0 {
            match self.code[i - 1] {
                b')' | b']' => i = self.pair[i - 1],
                b';' | b'{' | b'}' | b'(' | b'[' => break,
                _ => i -= 1,
            }
        }
        &self.code[i..open]
    }

    fn opens_function(&self, open: usize) -> bool {
        let before = self.code[..open].trim_ascii_end();
        let header = self.header(open);
        let has = |w: &str| word_at(header, w).is_some();
        before.ends_with(b"|")
            || has("async")
            || has("fn")
            || (header.windows(2).any(|w| w == b"->") && header.contains(&b'|'))
    }

    fn scope_of(&self, at: usize) -> (usize, usize) {
        self.scopes
            .iter()
            .filter(|(o, c)| *o < at && at < *c)
            .max_by_key(|(o, _)| *o)
            .copied()
            .unwrap_or((0, self.code.len()))
    }

    /// The innermost brace holding `at`.
    fn block_of(&self, at: usize) -> Option<usize> {
        (0..at)
            .rev()
            .find(|&i| self.code[i] == b'{' && self.pair[i] > at)
    }

    /// Whether every path to `to` has run the statement at `from`: an earlier statement of a
    /// block that holds both.
    fn precedes(&self, from: usize, to: usize) -> bool {
        let Some(block) = self.block_of(from) else {
            return false;
        };
        self.pair[block] > to
            && (from..to).any(|i| self.code[i] == b';' && self.block_of(i) == Some(block))
    }

    /// The end of the expression starting at `from`: its `;`, `,` or closing bracket.
    fn expression_end(&self, from: usize) -> usize {
        let mut i = from;
        while i < self.code.len() {
            match self.code[i] {
                b'(' | b'[' | b'{' if self.pair[i] > i => i = self.pair[i],
                b';' | b',' | b')' | b']' | b'}' => return i,
                _ => {}
            }
            i += 1;
        }
        i
    }
}

/// The offset of `word` standing alone in `code`.
fn word_at(code: &[u8], word: &str) -> Option<usize> {
    words(code, word).next()
}

fn words<'a>(code: &'a [u8], word: &'a str) -> impl Iterator<Item = usize> + 'a {
    let w = word.as_bytes();
    code.windows(w.len())
        .enumerate()
        .filter(move |(i, s)| {
            *s == w
                && (*i == 0 || !ident(code[i - 1]))
                && !code.get(i + w.len()).is_some_and(|b| ident(*b))
        })
        .map(|(i, _)| i)
}

/// Every call or macro in `code` as `(offset, name)`.
fn calls(code: &[u8]) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < code.len() {
        if !ident(code[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < code.len() && ident(code[i]) {
            i += 1;
        }
        if matches!(code.get(i), Some(b'(' | b'!')) && !code[i..].starts_with(b"!=") {
            if let Ok(name) = std::str::from_utf8(&code[start..i]) {
                out.push((start, name));
            }
        }
    }
    out
}

fn is_assert(name: &str) -> bool {
    name.starts_with("assert") || name.starts_with("prop_assert")
}

fn is_check(name: &str) -> bool {
    is_assert(name) || matches!(name, "panic" | "unreachable")
}

/// Whether a function's text holds a check of its own.
pub fn checks(item: &Item) -> bool {
    let code = rust_src::mask(&item.text);
    calls(code.as_bytes()).iter().any(|(_, n)| is_check(n))
}

/// The ranges only a failure reaches: `Err` arms and blocks, and the closures given to them.
fn error_paths(b: &Body) -> Vec<(usize, usize)> {
    let code = b.code;
    let mut out = Vec::new();
    for at in words(code, "Err") {
        let open = at + 3;
        if code.get(open) != Some(&b'(') {
            continue;
        }
        let after = code[b.pair[open] + 1..].trim_ascii_start();
        let from = code.len() - after.len();
        if after.starts_with(b"=>") {
            let arm = code.len() - after[2..].trim_ascii_start().len();
            let to = match code.get(arm) {
                Some(b'{') => b.pair[arm],
                _ => b.expression_end(arm),
            };
            out.push((arm, to));
        } else if after.starts_with(b"=") && word_at(b.header(at), "let").is_some() {
            let mut i = from;
            while i < code.len() && code[i] != b'{' {
                i = match code[i] {
                    b'(' | b'[' => b.pair[i] + 1,
                    _ => i + 1,
                };
            }
            if i < code.len() {
                out.push((i, b.pair[i]));
            }
        }
    }
    for open in (0..code.len()).filter(|&i| code[i] == b'{' && b.pair[i] > i) {
        let header = b.header(open);
        if word_at(header, "if").is_none() {
            continue;
        }
        let close = b.pair[open];
        if word_at(header, "is_err").is_some() {
            out.push((open, close));
        }
        if word_at(header, "Ok").is_some() || word_at(header, "is_ok").is_some() {
            let after = code[close + 1..].trim_ascii_start();
            if after.starts_with(b"else") {
                let other = code.len() - after[4..].trim_ascii_start().len();
                if code.get(other) == Some(&b'{') {
                    out.push((other, b.pair[other]));
                }
            }
        }
    }
    for name in ["map_err", "inspect_err", "unwrap_or_else", "or_else"] {
        for at in words(code, name) {
            let open = at + name.len();
            if code.get(open) == Some(&b'(') {
                out.push((open, b.pair[open]));
            }
        }
    }
    out
}

/// Whether the `return` at `at` sits in the `else` block of a `let`.
fn in_let_else(b: &Body, at: usize) -> bool {
    (0..at)
        .rev()
        .filter(|&i| b.code[i] == b'{' && b.pair[i] > at)
        .any(|i| {
            let header = b.header(i);
            header.trim_ascii_end().ends_with(b"else") && word_at(header, "let").is_some()
        })
}

/// The marks of one test, or of one helper. `asserting` names the helpers that check something.
pub fn marks(item: &Item, is_test: bool, asserting: &BTreeSet<String>) -> Vec<Mark> {
    let code = rust_src::mask(&item.text);
    let Some(b) = Body::new(code.as_bytes()) else {
        return Vec::new();
    };
    let Some(&(outer, outer_close)) = b.scopes.first() else {
        return Vec::new();
    };
    let calls: Vec<(usize, &str)> = calls(b.code)
        .into_iter()
        .filter(|(at, _)| *at > outer)
        .collect();
    let verifies = |name: &str| is_assert(name) || asserting.contains(name);
    let signature = &b.code[..outer];
    let takes_code = ["Fn", "FnMut", "FnOnce", "fn"]
        .iter()
        .any(|w| words(signature, w).count() > usize::from(*w == "fn"));
    let lines: Vec<&str> = item.text.lines().collect();
    let mark = |at: usize, way: Way| {
        let n = b.code[..at].iter().filter(|c| **c == b'\n').count();
        Mark {
            line: item.start + n,
            way,
            text: lines.get(n).map_or("", |l| l.trim()).to_string(),
        }
    };
    let mut out = Vec::new();
    for at in words(b.code, "return") {
        let value = at + "return".len();
        if b.code[value..].trim_ascii_start().starts_with(b"Err") {
            continue;
        }
        let (scope, close) = b.scope_of(at);
        let end = b.expression_end(value);
        let later = calls
            .iter()
            .any(|(c, n)| *c > end && *c < close && verifies(n));
        let early = if scope != outer {
            later
        } else if is_test {
            let asserted = calls
                .iter()
                .any(|(c, n)| *c < at && verifies(n) && b.precedes(*c, at));
            let rest: Vec<u8> = b.code[end..close]
                .iter()
                .copied()
                .filter(|c| !c.is_ascii_whitespace() && !b"};,)".contains(c))
                .collect();
            // Only a last statement of the test itself skips nothing.
            let tail = b.block_of(at) == Some(outer) && (rest.is_empty() || rest == b"Ok((");
            !tail && (later || !asserted)
        } else {
            let skips_a_branch = calls
                .iter()
                .any(|(c, n)| *c < at && verifies(n) && !b.precedes(*c, at));
            later || skips_a_branch || in_let_else(&b, at) || (takes_code && end + 2 < outer_close)
        };
        if early {
            out.push(mark(at, Way::Return));
        }
    }
    if is_test {
        let errors = error_paths(&b);
        let failing = |at: usize| errors.iter().any(|(a, z)| *a <= at && at < *z);
        let elsewhere = calls
            .iter()
            .any(|(at, n)| (is_check(n) || asserting.contains(*n)) && !failing(*at));
        if !elsewhere {
            out.extend(
                calls
                    .iter()
                    .filter(|(at, n)| is_assert(n) && failing(*at))
                    .map(|(at, _)| mark(*at, Way::ErrorPathOnly)),
            );
        }
    }
    out.sort_by_key(|m| m.line);
    out
}
