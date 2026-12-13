//! A reading of Rust source for the pack: items found line by line over a copy of the source whose
//! comments and literals are blanked, so a brace or a keyword inside a string is never read.

use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Fn,
    Trait,
    Struct,
    Enum,
    Mod,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub kind: Kind,
    pub name: String,
    /// 1-based, the first attribute or doc line included.
    pub start: usize,
    pub end: usize,
    pub attrs: Vec<String>,
    /// Byte range of the braces, when the item has a body.
    pub body: Option<(usize, usize)>,
    pub text: String,
}

impl Item {
    pub fn test_id(&self) -> Option<String> {
        self.attrs.iter().find_map(|a| {
            let rest = a.split("test_id(").nth(1)?;
            let id: String = rest
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            (!id.is_empty()).then_some(id)
        })
    }

    pub fn is_cfg_test(&self) -> bool {
        self.attrs
            .iter()
            .any(|a| a.replace(' ', "") == "#[cfg(test)]")
    }
}

fn ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// `src` with comments and the insides of string and character literals replaced by spaces
/// (newlines kept), so offsets and lines are the same in both.
pub fn mask(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = b.to_vec();
    let n = b.len();
    let blank = |out: &mut Vec<u8>, from: usize, to: usize| {
        for byte in out.iter_mut().take(to.min(n)).skip(from) {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    };
    let mut i = 0;
    while i < n {
        let c = b[i];
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            let end = src[i..].find('\n').map_or(n, |p| i + p);
            blank(&mut out, i, end);
            i = end;
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            let mut depth = 1;
            let mut j = i + 2;
            while j < n && depth > 0 {
                if b[j] == b'/' && b.get(j + 1) == Some(&b'*') {
                    depth += 1;
                    j += 2;
                } else if b[j] == b'*' && b.get(j + 1) == Some(&b'/') {
                    depth -= 1;
                    j += 2;
                } else {
                    j += 1;
                }
            }
            blank(&mut out, i, j);
            i = j;
        } else if c == b'r' && raw_start(b, i) {
            let mut j = i + 1;
            let mut hashes = 0;
            while b.get(j) == Some(&b'#') {
                hashes += 1;
                j += 1;
            }
            let close = format!("\"{}", "#".repeat(hashes));
            let end = src[j + 1..]
                .find(&close)
                .map_or(n, |p| j + 1 + p + close.len());
            blank(&mut out, j + 1, end.saturating_sub(close.len()));
            i = end;
        } else if c == b'"' {
            let mut j = i + 1;
            while j < n && b[j] != b'"' {
                j += if b[j] == b'\\' { 2 } else { 1 };
            }
            blank(&mut out, i + 1, j);
            i = j + 1;
        } else if c == b'\'' {
            i = match char_literal_end(src, i) {
                Some(end) => {
                    blank(&mut out, i + 1, end - 1);
                    end
                }
                None => i + 1,
            };
        } else {
            i += 1;
        }
    }
    String::from_utf8(out).expect("blanking keeps ascii")
}

fn raw_start(b: &[u8], i: usize) -> bool {
    let before_ok =
        i == 0 || !ident_byte(b[i - 1]) || (b[i - 1] == b'b' && (i < 2 || !ident_byte(b[i - 2])));
    if !before_ok {
        return false;
    }
    let mut j = i + 1;
    while b.get(j) == Some(&b'#') {
        j += 1;
    }
    b.get(j) == Some(&b'"')
}

/// The end (exclusive) of a character literal opening at `i`, none for a lifetime.
fn char_literal_end(src: &str, i: usize) -> Option<usize> {
    let rest = &src[i + 1..];
    let mut chars = rest.char_indices();
    let (_, first) = chars.next()?;
    if first == '\\' {
        let close = rest[1..].find('\'')?;
        return Some(i + 1 + 1 + close + 1);
    }
    let (at, second) = chars.next()?;
    (second == '\'').then_some(i + 1 + at + 1)
}

fn line_starts(src: &str) -> Vec<usize> {
    let mut v = vec![0];
    v.extend(src.match_indices('\n').map(|(p, _)| p + 1));
    v
}

pub fn line_of(starts: &[usize], offset: usize) -> usize {
    starts.partition_point(|s| *s <= offset)
}

fn strip_modifiers(mut s: &str) -> &str {
    loop {
        let t = s.trim_start();
        let next = if let Some(r) = t.strip_prefix("pub(") {
            r.split_once(')').map(|(_, r)| r)
        } else {
            ["pub ", "async ", "unsafe ", "const ", "extern "]
                .iter()
                .find_map(|m| t.strip_prefix(m))
        };
        match next {
            Some(r) => s = r,
            None => return t,
        }
    }
}

fn head(line: &str) -> Option<(Kind, String)> {
    let rest = strip_modifiers(line);
    let rest = rest.trim_start_matches(['"', ' ']);
    for (kw, kind) in [
        ("fn ", Kind::Fn),
        ("trait ", Kind::Trait),
        ("struct ", Kind::Struct),
        ("enum ", Kind::Enum),
        ("mod ", Kind::Mod),
    ] {
        if let Some(r) = rest.strip_prefix(kw) {
            let name: String = r
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() {
                return Some((kind, name));
            }
        }
    }
    None
}

/// The byte just past the brace matching the one at `open`.
pub(super) fn brace_end(masked: &str, open: usize) -> usize {
    let mut depth = 0usize;
    for (p, c) in masked[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return open + p + 1;
                }
            }
            _ => {}
        }
    }
    masked.len()
}

/// Every `fn`, `trait`, `struct`, `enum` and `mod` that opens a line.
pub fn items(src: &str, masked: &str) -> Vec<Item> {
    let starts = line_starts(src);
    let src_lines: Vec<&str> = src.lines().collect();
    let mut out = Vec::new();
    for (idx, mline) in masked.lines().enumerate() {
        let Some((kind, name)) = head(mline) else {
            continue;
        };
        let line_off = starts[idx];
        let mut depth = 0i32;
        let mut end_off = masked.len();
        let mut body = None;
        for (p, c) in masked[line_off..].char_indices() {
            match c {
                '(' | '[' => depth += 1,
                ')' | ']' => depth -= 1,
                ';' if depth <= 0 => {
                    end_off = line_off + p + 1;
                    break;
                }
                '{' if depth <= 0 => {
                    let open = line_off + p;
                    let close = brace_end(masked, open);
                    body = Some((open, close));
                    end_off = close;
                    break;
                }
                _ => {}
            }
        }
        let end = line_of(&starts, end_off.saturating_sub(1).max(line_off));
        let mut start = idx + 1;
        let mut attrs = Vec::new();
        while start > 1 {
            let prev = src_lines[start - 2].trim();
            if prev.starts_with("#[") {
                attrs.push(prev.to_string());
            } else if !prev.starts_with("//") {
                break;
            }
            start -= 1;
        }
        attrs.reverse();
        out.push(Item {
            kind,
            name,
            start,
            end,
            attrs,
            body,
            text: src_lines[start - 1..end.min(src_lines.len())].join("\n"),
        });
    }
    out
}

/// Line ranges of the `#[cfg(test)]` modules.
pub fn cfg_test_spans(items: &[Item]) -> Vec<(usize, usize)> {
    items
        .iter()
        .filter(|i| i.kind == Kind::Mod && i.is_cfg_test())
        .map(|i| (i.start, i.end))
        .collect()
}

const NOT_CALLS: [&str; 14] = [
    "if", "while", "match", "for", "return", "fn", "loop", "in", "as", "move", "unsafe", "else",
    "let", "mut",
];

/// A call to a free function or path: the path segment before the name, if any, and the name.
pub type Call = (Option<String>, String);

/// What a body calls as free functions or paths (`name(`, `krate::name(`), never methods,
/// macros, associated functions of a type or variants.
pub fn called(masked_body: &str) -> BTreeSet<Call> {
    let b = masked_body.as_bytes();
    let mut out = BTreeSet::new();
    let mut i = 0;
    while i < b.len() {
        if ident_byte(b[i]) && (i == 0 || !ident_byte(b[i - 1])) {
            let mut j = i;
            while j < b.len() && ident_byte(b[j]) {
                j += 1;
            }
            let word = &masked_body[i..j];
            let mut k = j;
            while k < b.len() && (b[k] == b' ' || b[k] == b'\n') {
                k += 1;
            }
            let before = masked_body[..i].trim_end();
            let prefix: Option<String> = before.strip_suffix("::").map(|p| {
                p.trim_end()
                    .chars()
                    .rev()
                    .take_while(|c| ident_byte(*c as u8))
                    .collect::<Vec<char>>()
                    .into_iter()
                    .rev()
                    .collect()
            });
            let typed = prefix
                .as_deref()
                .is_some_and(|p| p.starts_with(|c: char| c.is_ascii_uppercase()));
            let first = word.chars().next().unwrap_or('A');
            if b.get(k) == Some(&b'(')
                && !before.ends_with('.')
                && !typed
                && !NOT_CALLS.contains(&word)
                && (first.is_ascii_lowercase() || first == '_')
            {
                out.insert((prefix.filter(|p| !p.is_empty()), word.to_string()));
            }
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

/// The innermost function whose lines hold `line`.
pub fn enclosing_fn(items: &[Item], line: usize) -> Option<&Item> {
    items
        .iter()
        .filter(|i| i.kind == Kind::Fn && i.body.is_some() && i.start <= line && line <= i.end)
        .min_by_key(|i| i.end - i.start)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = "use x;\n\n#[test_id(tabc123)]\n#[test]\nfn a_test() {\n    let s = \"}{ fn fake() {\"; // fn nope() {\n    helper(1);\n    x.method(2);\n}\n\nfn helper(n: [u8; 2]) -> u8 {\n    n[0]\n}\n\n#[cfg(test)]\nmod tests {\n    fn inner() {}\n}\n\npub trait Port {\n    fn now(&self) -> u64;\n}\n\nstruct FakeClock(u64);\n";

    #[test_id(tbwyhhf)]
    #[test]
    fn items_are_found_whole_with_their_attributes_and_ids() {
        let m = mask(SRC);
        let its = items(SRC, &m);
        let t = its.iter().find(|i| i.name == "a_test").unwrap();
        assert_eq!((t.start, t.end), (3, 9));
        assert_eq!(t.test_id().as_deref(), Some("tabc123"));
        assert!(t.text.contains("helper(1);"));
        assert!(!its.iter().any(|i| i.name == "fake" || i.name == "nope"));
        let h = its.iter().find(|i| i.name == "helper").unwrap();
        assert_eq!((h.start, h.end), (11, 13));
        let p = its.iter().find(|i| i.name == "Port").unwrap();
        assert_eq!(p.kind, Kind::Trait);
        assert!(p.text.contains("fn now"));
        let f = its.iter().find(|i| i.name == "FakeClock").unwrap();
        assert_eq!((f.kind, f.start, f.end), (Kind::Struct, 24, 24));
        assert_eq!(cfg_test_spans(&its), vec![(15, 18)]);
    }

    #[test_id(ttvkey9)]
    #[test]
    fn a_call_is_a_free_function_never_a_method_a_macro_or_a_variant() {
        let m = mask("{ helper(1); x.method(2); kit::polled(|| 1); println!(\"a(b)\"); Some(3); }");
        let c = called(&m);
        let want = [(None, "helper"), (Some("kit"), "polled")]
            .map(|(p, n)| (p.map(str::to_string), n.to_string()));
        assert_eq!(c.into_iter().collect::<Vec<_>>(), want);
    }

    #[test_id(t5azoak)]
    #[test]
    fn masking_blanks_comments_strings_raw_strings_and_chars_and_keeps_lifetimes() {
        let src = "let a = r#\"x \" { \"#; let c = '{'; fn f<'a>(x: &'a str) {} /* { */ // }\n";
        let m = mask(src);
        assert_eq!(m.len(), src.len());
        assert_eq!(m.matches('{').count(), 1, "{m}");
        assert!(m.contains("'a"));
    }
}
