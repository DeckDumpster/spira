//! The masked Rust source as logical lines: one per statement, field or match arm, cut at the
//! code's own `;`, `{`, `}` and `,`, never at its line breaks, so every rule sees the same text
//! before and after rustfmt. The braces and trailing commas rustfmt adds or removes (around a
//! closure's or an arm's single expression, before a closing bracket) are dropped.

pub(crate) struct Line {
    pub text: String,
    /// The source line of each byte of `text`.
    from: Vec<usize>,
}

impl Line {
    /// The 1-based source line holding byte `at` of `text`.
    pub fn source_line(&self, at: usize) -> usize {
        self.from.get(at).or(self.from.last()).copied().unwrap_or(1)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Open {
    Group,
    Block,
    /// The braces of a closure's or an arm's single expression; `arm` ends a match arm.
    Inline {
        arm: bool,
    },
}

#[derive(Default)]
struct Out {
    lines: Vec<Line>,
    text: String,
    from: Vec<usize>,
}

impl Out {
    fn push(&mut self, c: char, line: usize) {
        self.text.push(c);
        self.from.resize(self.text.len(), line);
    }

    fn drop_trailing_comma(&mut self) {
        let kept = self.text.trim_end();
        if kept.ends_with(',') {
            let n = kept.len() - 1;
            self.text.truncate(n);
            self.from.truncate(n);
        }
    }

    fn cut(&mut self) {
        self.drop_trailing_comma();
        if !self.text.is_empty() {
            self.lines.push(Line {
                text: std::mem::take(&mut self.text),
                from: std::mem::take(&mut self.from),
            });
        }
    }
}

/// Whether the brace opening at `open` holds one expression: no `;` of its own.
fn single_expression(code: &str, open: usize) -> bool {
    let mut depth = 0usize;
    for b in code.bytes().skip(open) {
        match b {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return true;
                }
            }
            b';' if depth == 1 => return false,
            _ => {}
        }
    }
    true
}

pub(crate) fn lines(code: &str) -> Vec<Line> {
    let mut out = Out::default();
    let mut stack: Vec<Open> = Vec::new();
    let mut line = 1usize;
    let mut space = false;
    for (i, c) in code.char_indices() {
        if c.is_whitespace() {
            line += usize::from(c == '\n');
            space = true;
            continue;
        }
        let next = code[i + c.len_utf8()..].trim_start();
        let cuts = matches!(stack.last(), None | Some(Open::Block));
        if c == '{' {
            let before = out.text.trim_end();
            let arm = before.ends_with("=>");
            if (arm || before.ends_with('|')) && single_expression(code, i) {
                stack.push(Open::Inline { arm });
                space = true;
                continue;
            }
        }
        if c == '}' {
            if let Some(Open::Inline { arm }) = stack.last().copied() {
                stack.pop();
                out.drop_trailing_comma();
                if arm && !next.starts_with(',') && matches!(stack.last(), None | Some(Open::Block))
                {
                    out.cut();
                }
                continue;
            }
        }
        if matches!(c, ')' | ']' | '}') {
            out.drop_trailing_comma();
        }
        if c == '}' {
            stack.pop();
            out.cut();
        }
        let tight =
            matches!(c, '.' | '?' | ',' | ')' | ']' | ';') || out.text.ends_with(['(', '[', '.']);
        if space && !tight && !out.text.is_empty() {
            out.push(' ', line);
        }
        space = false;
        out.push(c, line);
        match c {
            '(' | '[' => stack.push(Open::Group),
            ')' | ']' => {
                stack.pop();
            }
            '{' => {
                stack.push(Open::Block);
                out.cut();
            }
            '}' => {
                let continues =
                    next.starts_with(['.', '?', ')', ']', ',', ';']) || next.starts_with("else");
                if !continues {
                    out.cut();
                }
            }
            ';' | ',' if cuts => out.cut(),
            _ => {}
        }
    }
    out.cut();
    out.lines
}

/// Whether `line` opens a test module: what follows it in the file decides nothing.
pub(crate) fn opens_test_module(line: &str) -> bool {
    line.strip_prefix("#[cfg(test)]")
        .is_some_and(|rest| rest.trim_start().starts_with("mod ") || rest.contains(" mod "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(src: &str) -> Vec<String> {
        lines(src).into_iter().map(|l| l.text).collect()
    }

    #[test_id(t9w0j2v)]
    #[test]
    fn a_source_and_its_wrapped_form_give_the_same_logical_lines() {
        let narrow = "fn f() { let a = b.iter().map(|x| x.status == s).count(); match a { 1 => g(h, i), _ => 0 } }\n";
        let wrapped = "fn f() {\n    let a = b\n        .iter()\n        .map(|x| {\n            x.status == s\n        })\n        .count();\n    match a {\n        1 => {\n            g(\n                h,\n                i,\n            )\n        }\n        _ => 0,\n    }\n}\n";
        assert_eq!(texts(narrow), texts(wrapped));
        assert_eq!(
            texts(narrow)[1],
            "let a = b.iter().map(|x| x.status == s).count();"
        );
    }
}
