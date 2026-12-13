//! What code a Rust comment annotates, read from brackets and separators rather than lines, so
//! a marker covers the same code however rustfmt wraps it. A trailing comment covers the
//! statement or list element it ends; a comment on its own line covers the one that follows,
//! and, directly after a `{`, the header that opened it (where rustfmt moves `if x { // why`).

use super::rust::{Class, Classified};

const NONE: usize = usize::MAX;
const HEADERS: &[&[u8]] = &[
    b"if", b"while", b"for", b"match", b"loop", b"else", b"fn", b"impl", b"mod", b"trait",
    b"unsafe", b"enum", b"struct", b"async",
];

/// The bracket structure of one source's code bytes.
pub struct Shape {
    code: Vec<u8>,
    /// `code` with literals kept: the last token before a comment may be one.
    kept: Vec<u8>,
    pair: Vec<usize>,
    parent: Vec<usize>,
}

impl Shape {
    pub fn new(cl: &Classified<'_>) -> Shape {
        let code = cl.code_only();
        let (mut pair, mut parent) = (vec![NONE; code.len()], vec![NONE; code.len()]);
        let mut stack: Vec<usize> = Vec::new();
        for (i, &b) in code.iter().enumerate() {
            if matches!(b, b')' | b']' | b'}') {
                if let Some(o) = stack.pop() {
                    pair[o] = i;
                    pair[i] = o;
                }
            }
            parent[i] = stack.last().copied().unwrap_or(NONE);
            if matches!(b, b'(' | b'[' | b'{') {
                stack.push(i);
            }
        }
        Shape {
            kept: cl.without_comments(),
            code,
            pair,
            parent,
        }
    }

    /// The words of the header that the brace at `open` ends.
    fn header_has(&self, open: usize, words: &[&[u8]]) -> bool {
        let mut i = open;
        while i > 0 {
            i -= 1;
            match self.code[i] {
                b')' | b']' if self.pair[i] != NONE => i = self.pair[i],
                b';' | b'{' | b'}' | b'(' | b'[' | b',' => break,
                _ => {}
            }
        }
        self.code[i..open]
            .split(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
            .any(|w| words.contains(&w))
    }

    /// Whether the brace at `open` opens statements or items, rather than a struct literal or the
    /// single expression of a closure or match arm (braces rustfmt itself adds and removes).
    fn is_block(&self, open: usize) -> bool {
        let before = self.code[..open].trim_ascii_end();
        let close = if self.pair[open] == NONE {
            self.code.len()
        } else {
            self.pair[open]
        };
        let has_statement = (open + 1..close).any(|i| {
            self.parent[i] == open && (self.code[i] == b';' || self.code[i..].starts_with(b"=>"))
        });
        if before.ends_with(b"=>") || before.ends_with(b"|") {
            return (open + 1..close).any(|i| self.parent[i] == open && self.code[i] == b';');
        }
        has_statement
            || matches!(before.last(), None | Some(b'{' | b'}' | b';'))
            || self.header_has(open, HEADERS)
    }

    fn comma_separates(&self, at: usize) -> bool {
        let p = self.parent[at];
        if p == NONE {
            return false;
        }
        self.code[p] != b'{'
            || !self.is_block(p)
            || self.header_has(p, &[b"match", b"struct", b"enum"])
    }

    /// Where the statement or element that `end`'s last byte closes begins. A last byte that
    /// opens a bracket stands for the whole line up to it, so enclosing calls are climbed.
    fn start_of(&self, end: usize) -> usize {
        let last = end - 1;
        let opens = matches!(self.code[last], b'(' | b'[' | b'{');
        let mut i = if opens || matches!(self.code[last], b';' | b',') {
            last
        } else {
            end
        };
        while i > 0 {
            let at = i - 1;
            match self.code[at] {
                b')' | b']' | b'}' if self.pair[at] != NONE => {
                    let open = self.pair[at];
                    let after = self.code[at + 1..].trim_ascii_start();
                    let continues = at == last
                        || matches!(after.first(), Some(b'.' | b'?' | b')' | b']' | b',' | b';'));
                    let chained = !opens && after.starts_with(b"else");
                    let arm = self.code[open] == b'{'
                        && self.code[..open].trim_ascii_end().ends_with(b"=>");
                    if self.code[at] == b'}'
                        && (self.is_block(open) || arm)
                        && !continues
                        && !chained
                    {
                        break;
                    }
                    i = open;
                }
                b'(' | b'[' if opens => i = at,
                b'{' if opens && !self.is_block(at) => i = at,
                b'(' | b'[' | b'{' | b';' => break,
                b',' if self.comma_separates(at)
                    && !(opens && self.code[self.parent[at]] == b'(') =>
                {
                    break
                }
                _ => i = at,
            }
        }
        i
    }

    /// Just past the statement or element that begins at `start`; a block statement ends at its `{`.
    fn end_of(&self, start: usize) -> usize {
        let mut i = start;
        while i < self.code.len() {
            match self.code[i] {
                b'(' | b'[' if self.pair[i] != NONE => i = self.pair[i] + 1,
                b'{' if self.pair[i] != NONE && !self.is_block(i) => i = self.pair[i] + 1,
                b'{' | b';' => return i + 1,
                b')' | b']' | b'}' => return i,
                b',' if self.comma_separates(i) => return i + 1,
                _ => i += 1,
            }
        }
        self.code.len()
    }

    /// [`Shape::statement`] narrowed to the field or arm of the braces around `at`.
    pub fn element(&self, at: usize) -> (usize, usize) {
        let (from, to) = self.statement(at);
        let splits = |i: &usize| {
            let p = self.parent[*i];
            self.code[*i] == b','
                && p != NONE
                && self.code[p] == b'{'
                && p < at
                && self.pair[p] > at
                && self.comma_separates(*i)
        };
        let a = (from..at).rev().find(splits).map_or(from, |i| i + 1);
        let b = (at..to).find(splits).unwrap_or(to);
        (a, b)
    }

    /// The offset of the first code byte at or after `from`.
    pub fn first_code(&self, from: usize) -> usize {
        self.kept.len() - self.kept[from..].trim_ascii_start().len()
    }

    /// The byte range of the statement holding `at`: between the nearest `;` or block brace on
    /// each side, however many lines that is.
    pub fn statement(&self, at: usize) -> (usize, usize) {
        let bounds = |i: usize| match self.code[i] {
            b';' => true,
            b'{' => self.is_block(i),
            b'}' => self.pair[i] != NONE && self.is_block(self.pair[i]),
            _ => false,
        };
        let from = (0..at).rev().find(|&i| bounds(i)).map_or(0, |i| i + 1);
        let to = (at..self.code.len())
            .find(|&i| bounds(i))
            .unwrap_or(self.code.len());
        (from, to)
    }
}

/// The ranges a source's marker comments cover, each with the comment that covers it.
pub struct Covered<'a> {
    ranges: Vec<(usize, usize, &'a [u8])>,
}

impl<'a> Covered<'a> {
    /// The comments of `cl` that `marker` accepts.
    pub fn new(cl: &Classified<'a>, marker: impl Fn(&[u8]) -> bool) -> Covered<'a> {
        let src = cl.src;
        let mut found: Vec<(usize, usize)> = Vec::new();
        let mut i = 0;
        while i < src.len() {
            if cl.class[i] != Class::Comment {
                i += 1;
                continue;
            }
            let start = i;
            while i < src.len() && cl.class[i] == Class::Comment {
                i += 1;
            }
            if marker(&src[start..i]) {
                found.push((start, i));
            }
        }
        let mut ranges = Vec::new();
        if found.is_empty() {
            return Covered { ranges };
        }
        let shape = Shape::new(cl);
        for (start, end) in found {
            let text = &src[start..end];
            let line = src[..start]
                .iter()
                .rposition(|b| *b == b'\n')
                .map_or(0, |p| p + 1);
            let before = shape.kept[..start].trim_ascii_end().len();
            if before > line {
                ranges.push((shape.start_of(before), before, text));
                continue;
            }
            let next = shape.kept.len() - shape.kept[end..].trim_ascii_start().len();
            // A blank line detaches a comment from what follows it.
            let between: Vec<&[u8]> = src[end..next].split(|b| *b == b'\n').collect();
            let detached = between.len() > 2
                && between[1..between.len() - 1]
                    .iter()
                    .any(|l| l.trim_ascii().is_empty());
            let follows = shape
                .code
                .get(next)
                .is_some_and(|b| !matches!(b, b')' | b']' | b'}'));
            if follows && !detached {
                ranges.push((next, shape.end_of(next), text));
            }
            // With nothing after it in its block, or directly after an opening bracket, it is a
            // trailing comment rustfmt moved down a line.
            if before > 0 && (!follows || matches!(shape.code[before - 1], b'(' | b'[' | b'{')) {
                ranges.push((shape.start_of(before), before, text));
            }
        }
        Covered { ranges }
    }

    /// The first range covered by `comment`, a slice of the classified source.
    pub fn range_of(&self, comment: &[u8]) -> Option<(usize, usize)> {
        self.ranges
            .iter()
            .find(|r| std::ptr::eq(r.2.as_ptr(), comment.as_ptr()))
            .map(|r| (r.0, r.1))
    }

    /// The comment covering byte `at`, if any.
    pub fn by(&self, at: usize) -> Option<&'a [u8]> {
        self.ranges
            .iter()
            .find(|(a, b, _)| *a <= at && at < *b)
            .map(|r| r.2)
    }

    pub fn has(&self, at: usize) -> bool {
        self.by(at).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rust::classify;

    fn covered(src: &str) -> Vec<&str> {
        let cl = classify(src.as_bytes());
        let c = Covered::new(&cl, |t| t.windows(2).any(|w| w == b"ok"));
        let mut out: Vec<(usize, &str)> = ["hit_a", "hit_b", "hit_c"]
            .iter()
            .filter_map(|n| src.find(n).filter(|at| c.has(*at)).map(|at| (at, *n)))
            .collect();
        out.sort();
        out.into_iter().map(|(_, n)| n).collect()
    }

    #[test_id(tu98ojk)]
    #[test]
    fn a_marker_covers_the_same_code_on_one_line_and_wrapped() {
        for src in [
            "fn f() {\n    let x = g(hit_a, h(\"s\")); // ok\n    hit_b();\n}\n",
            "fn f() {\n    let x = g(\n        hit_a,\n        h(\"s\"),\n    ); // ok\n    hit_b();\n}\n",
            "fn f() {\n    // ok\n    let x = g(\n        hit_a,\n    );\n    hit_b();\n}\n",
            "fn f() {\n    if g(hit_a) {\n        // ok\n        other();\n        hit_b();\n    }\n}\n",
            "fn f() {\n    let j = move || {\n        run(\n            s.hit_a(),\n        )\n    }; // ok\n    hit_b();\n}\n",
        ] {
            assert_eq!(covered(src), ["hit_a"], "{src}");
        }
    }

    #[test_id(tk9eugw)]
    #[test]
    fn a_marker_on_one_element_or_statement_covers_no_sibling() {
        for src in [
            "const T: &[K] = &[\n    K {\n        k: hit_b,\n    },\n    K {\n        k: hit_a,\n    }, // ok\n    K { k: hit_c },\n];\n",
            "fn f() {\n    hit_b();\n    hit_a(); // ok\n    hit_c();\n}\n",
            "fn f() {\n    if x {\n        hit_b();\n    }\n    hit_a(); // ok\n}\n",
            "fn f() {\n    // ok\n    match g(S { d: hit_a }) {\n        _ => hit_b(),\n    }\n}\n",
        ] {
            assert_eq!(covered(src), ["hit_a"], "{src}");
        }
    }
}
