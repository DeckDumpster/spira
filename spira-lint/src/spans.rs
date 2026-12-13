//! Where a Rust source's functions, statements and comment markers are, for the rules that
//! judge a call by what surrounds it.

use std::sync::OnceLock;

use regex::bytes::Regex;

/// Per line, whether a comment on it matches `marker`.
pub(crate) fn marked_lines(
    src: &[u8],
    marker: &Regex,
    comment: impl Fn(usize) -> bool,
) -> Vec<bool> {
    let mut out = vec![false];
    let mut buf: Vec<u8> = Vec::new();
    let flush = |buf: &mut Vec<u8>, out: &mut Vec<bool>| {
        *out.last_mut().unwrap() = marker.is_match(buf);
        buf.clear();
    };
    for (i, &b) in src.iter().enumerate() {
        if b == b'\n' {
            flush(&mut buf, &mut out);
            out.push(false);
        } else if comment(i) {
            buf.push(b);
        }
    }
    flush(&mut buf, &mut out);
    out
}

/// Whether `line` (1-based) is marked: on it, or in the comment/attribute block directly above.
pub(crate) fn is_marked(
    lines: &[&[u8]],
    marked: &[bool],
    line: usize,
    skip: impl Fn(&[u8]) -> bool,
) -> bool {
    if marked.get(line - 1).copied().unwrap_or(false) {
        return true;
    }
    let mut l = line - 1;
    while l > 0 {
        let text = lines.get(l - 1).copied().unwrap_or(b"");
        if !skip(text) {
            break;
        }
        if marked.get(l - 1).copied().unwrap_or(false) {
            return true;
        }
        l -= 1;
    }
    false
}

pub(crate) fn trimmed(b: &[u8]) -> &[u8] {
    let s = b
        .iter()
        .position(|c| !c.is_ascii_whitespace())
        .unwrap_or(b.len());
    &b[s..]
}

pub(crate) struct FnSpan {
    pub(crate) start: usize,
    pub(crate) end: usize,
}

pub(crate) fn fn_spans(code: &[u8]) -> Vec<FnSpan> {
    static R: OnceLock<Regex> = OnceLock::new();
    let mut out = Vec::new();
    let decl = R.get_or_init(|| Regex::new(r"\bfn\s+[A-Za-z_]\w*").expect("static regex"));
    for m in decl.find_iter(code) {
        let mut i = m.end();
        let mut paren = 0i32;
        let mut open = None;
        while i < code.len() {
            match code[i] {
                b'(' | b'[' => paren += 1,
                b')' | b']' => paren -= 1,
                b';' if paren == 0 => break,
                b'{' if paren == 0 => {
                    open = Some(i);
                    break;
                }
                _ => {}
            }
            i += 1;
        }
        let Some(o) = open else { continue };
        let mut depth = 0i32;
        let mut j = o;
        while j < code.len() {
            match code[j] {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            j += 1;
        }
        out.push(FnSpan {
            start: m.start(),
            end: j.min(code.len()),
        });
    }
    out
}

pub(crate) fn enclosing(spans: &[FnSpan], at: usize) -> Option<&FnSpan> {
    spans
        .iter()
        .filter(|s| s.start <= at && at < s.end)
        .min_by_key(|s| s.end - s.start)
}

pub(crate) fn statement(code: &[u8], at: usize) -> &[u8] {
    let from = code[..at]
        .iter()
        .rposition(|b| matches!(b, b';' | b'{' | b'}'))
        .map_or(0, |p| p + 1);
    let to = code[at..]
        .iter()
        .position(|b| *b == b';')
        .map_or(code.len(), |p| at + p);
    &code[from..to]
}
