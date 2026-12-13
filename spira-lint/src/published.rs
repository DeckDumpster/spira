//! The commands named in the texts components publish: a Rust string literal outside test code,
//! and an argument word of a shell script that runs `spira-pub`. `published-command-refs` asks a
//! tree about them, `rule audit` a release.

use std::collections::BTreeSet;

use crate::lex::{rust, shell};
use crate::rules::script_callers::literal_candidates;
use crate::rust_test::{shape, test_by_path, whole_test_files, Shape};
use crate::tool_refs::{self, base, ToolRef};
use crate::{is_suite, Entry, LintError, Tree};

const ROOT: &str = "Cargo.toml";
const PUBLISHER: &str = "spira-pub";

/// One line of a text, with the source line each stretch of it was written on.
#[derive(Debug, Default)]
struct Line {
    text: String,
    from: Vec<(usize, usize)>,
}

impl Line {
    /// The source line `r` is named on: that of its tool standing whole, with its verb.
    fn source_line(&self, r: &ToolRef) -> usize {
        let part = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        let quoting = |c: char| c.is_whitespace() || "`'\"(),;:.[]".contains(c);
        let named = |(at, tool): &(usize, &str)| {
            let after = &self.text[at + tool.len()..];
            let verb = |v: &str| {
                after
                    .trim_start_matches(quoting)
                    .strip_prefix(v)
                    .is_some_and(|rest| !rest.starts_with(part))
            };
            !self.text[..*at].ends_with(part)
                && !after.starts_with(part)
                && r.verb.as_deref().is_none_or(verb)
        };
        let at = self
            .text
            .match_indices(r.tool.as_str())
            .find(named)
            .map_or(0, |(at, _)| at);
        self.from
            .iter()
            .rev()
            .find(|(offset, _)| *offset <= at)
            .map_or(0, |(_, line)| *line)
    }
}

/// One string literal or argument word, as its reader receives it.
#[derive(Debug)]
pub struct Text {
    pub path: String,
    lines: Vec<Line>,
}

struct Builder {
    lines: Vec<Line>,
    source: usize,
}

impl Builder {
    fn new(source: usize) -> Builder {
        let mut b = Builder {
            lines: Vec::new(),
            source,
        };
        b.line();
        b
    }

    fn line(&mut self) {
        self.lines.push(Line {
            text: String::new(),
            from: vec![(0, self.source)],
        });
    }

    fn push(&mut self, c: char) {
        if c == '\n' {
            self.line();
        } else if let Some(l) = self.lines.last_mut() {
            l.text.push(c);
        }
    }

    /// A newline of the source that the reader receives.
    fn newline(&mut self) {
        self.source += 1;
        self.line();
    }

    /// A newline of the source that the reader does not receive.
    fn folded(&mut self) {
        self.source += 1;
        if let Some(l) = self.lines.last_mut() {
            l.from.push((l.text.len(), self.source));
        }
    }
}

/// The string literal starting at `src[0]`, or `None` for a character literal.
fn unescape(src: &str, line: usize) -> Option<Vec<Line>> {
    let prefix = src.find('"')?;
    if !src[..prefix]
        .chars()
        .all(|c| matches!(c, 'b' | 'c' | 'r' | '#'))
    {
        return None;
    }
    let raw = src[..prefix].contains('r');
    let hashes = src[..prefix].matches('#').count();
    let body = src.get(prefix + 1..src.len().checked_sub(1 + hashes)?)?;
    let mut out = Builder::new(line);
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' => out.newline(),
            '\\' if !raw => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t' | 'r' | '0') => out.push(' '),
                Some('\n') => {
                    out.folded();
                    while let Some(&w) = chars.peek().filter(|w| w.is_whitespace()) {
                        if w == '\n' {
                            out.folded();
                        }
                        chars.next();
                    }
                }
                Some('x') => {
                    let hex: String = chars.by_ref().take(2).collect();
                    out.push(u8::from_str_radix(&hex, 16).map_or(' ', char::from));
                }
                Some('u') => {
                    let hex: String = chars
                        .by_ref()
                        .take_while(|&c| c != '}')
                        .filter(char::is_ascii_hexdigit)
                        .collect();
                    let code = u32::from_str_radix(&hex, 16).ok();
                    out.push(code.and_then(char::from_u32).unwrap_or(' '));
                }
                Some(c) => out.push(c),
                None => {}
            },
            c => out.push(c),
        }
    }
    Some(out.lines)
}

fn rust_texts(path: &str, src: &[u8], shape: &Shape) -> Vec<Text> {
    let cl = rust::classify(src);
    let paths: BTreeSet<usize> = literal_candidates(&cl).into_iter().map(|c| c.0).collect();
    let mut out = Vec::new();
    let mut at = 0;
    let mut line = 1;
    while at < src.len() {
        if cl.class[at] != rust::Class::Literal {
            line += usize::from(src[at] == b'\n');
            at += 1;
            continue;
        }
        let start = at;
        while at < src.len() && cl.class[at] == rust::Class::Literal {
            at += 1;
        }
        let literal = String::from_utf8_lossy(&src[start..at]);
        let content = literal.find('"').map(|q| start + q + 1);
        if !shape.covers(start) && !content.is_some_and(|c| paths.contains(&c)) {
            if let Some(lines) = unescape(&literal, line) {
                out.push(Text {
                    path: path.to_string(),
                    lines,
                });
            }
        }
        line += literal.matches('\n').count();
    }
    out
}

/// Skips a `$(…)` or backtick substitution already opened: its commands are read on their own.
fn skip_substitution(chars: &mut std::str::Chars, close: char, out: &mut Builder) {
    let (mut depth, mut quote) = (0usize, None);
    while let Some(c) = chars.next() {
        match c {
            '\n' => out.folded(),
            '\\' => {
                chars.next();
            }
            c if quote == Some(c) => quote = None,
            _ if quote.is_some() => {}
            c if c == close && depth == 0 => break,
            '\'' | '"' => quote = Some(c),
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    // A `$` keeps the token it stood in from reading as a name.
    out.push('$');
}

/// A shell word as the command receives it, its substitutions left out.
fn unquote(word: &shell::Word) -> Vec<Line> {
    let mut out = Builder::new(word.line);
    let mut chars = word.raw.chars();
    let mut quote = None;
    while let Some(c) = chars.next() {
        match (quote, c) {
            (_, '\n') => out.newline(),
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (None, '\'' | '"') => quote = Some(c),
            (Some('\''), c) => out.push(c),
            (_, '\\') => match chars.next() {
                Some('\n') => out.folded(),
                Some(n) => {
                    if quote.is_some() && !matches!(n, '"' | '\\' | '$' | '`') {
                        out.push('\\');
                    }
                    out.push(n);
                }
                None => {}
            },
            (_, '`') => skip_substitution(&mut chars, '`', &mut out),
            (_, '$') if chars.as_str().starts_with('(') => {
                chars.next();
                skip_substitution(&mut chars, ')', &mut out);
            }
            (_, c) => out.push(c),
        }
    }
    out.lines
}

fn shell_texts(path: &str, src: &[u8]) -> Vec<Text> {
    let commands = shell::parse(src);
    let publishes = commands.iter().any(|c| {
        c.split_env()
            .1
            .first()
            .is_some_and(|w| base(&w.unquoted()) == PUBLISHER)
    });
    if !publishes {
        return Vec::new();
    }
    commands
        .iter()
        .flat_map(|c| c.split_env().1.iter().skip(1))
        .map(|w| Text {
            path: path.to_string(),
            lines: unquote(w),
        })
        .collect()
}

fn workspace_sources(tree: &Tree) -> Result<Vec<&Entry>, LintError> {
    let root: toml::Table = tree
        .text_of(ROOT)
        .ok_or_else(|| LintError::Refused(format!("{ROOT}: no workspace source to read")))?
        .parse()
        .map_err(|e| LintError::Refused(format!("{ROOT}: {e}")))?;
    let members = tree.workspace_members(&root).unwrap_or_default();
    let sources: Vec<&Entry> = tree
        .entries
        .iter()
        .filter(|e| e.path.ends_with(".rs"))
        .filter(|e| {
            members.iter().any(|m| {
                e.path
                    .strip_prefix(m.as_str())
                    .is_some_and(|r| r.starts_with('/'))
            })
        })
        .collect();
    if sources.is_empty() {
        return Err(LintError::Refused(
            "no workspace member holds Rust source — refusing to report it clean".to_string(),
        ));
    }
    Ok(sources)
}

/// Every published text of `tree`, by path and then place in the file.
pub fn texts(tree: &Tree) -> Result<Vec<Text>, LintError> {
    let shapes: Vec<(&Entry, Shape)> = workspace_sources(tree)?
        .into_iter()
        .filter_map(|e| tree.content(e).map(|c| (e, shape(c))))
        .collect();
    let test_files = whole_test_files(tree, &shapes);
    let mut out = Vec::new();
    for (e, s) in &shapes {
        if let Some(src) = tree.content(e).filter(|_| !test_files.contains(&e.path)) {
            out.extend(rust_texts(&e.path, src, s));
        }
    }
    let scripts = tree
        .entries
        .iter()
        .filter(|e| e.path.ends_with(".sh") && !test_by_path(&e.path) && !is_suite(&e.path));
    for e in scripts {
        if let Some(src) = tree.content(e) {
            out.extend(shell_texts(&e.path, src));
        }
    }
    if out.is_empty() {
        return Err(LintError::Refused(
            "no published text was read — refusing to report them clean".to_string(),
        ));
    }
    Ok(out)
}

/// A `tool verb` pair standing where a command is told: after `: `, `; ` or `(`, or opening
/// the text.
fn placed_pairs(line: &str, opens_text: bool) -> impl Iterator<Item = ToolRef> + '_ {
    let start = opens_text.then_some(0);
    let after = [": ", "; ", "("]
        .into_iter()
        .flat_map(move |mark| line.match_indices(mark).map(move |(i, m)| i + m.len()));
    start.into_iter().chain(after).filter_map(move |at| {
        let mut words = line[at..].split_whitespace();
        let (tool, verb) = (words.next()?, words.next()?);
        let verb = verb.trim_end_matches(['`', '\'', '"', ')', ',', ';', ':', '.', ']']);
        tool_refs::is_verb(verb).then(|| ToolRef {
            tool: tool.to_string(),
            verb: Some(verb.to_string()),
            script: false,
        })
    })
}

impl Text {
    /// What the text names, each with its source line. A bare `tool verb` counts only for a
    /// tool in `names`, so prose is not read as a command.
    pub fn refs(&self, names: &BTreeSet<String>) -> Vec<(usize, ToolRef)> {
        let mut out: Vec<(usize, ToolRef)> = Vec::new();
        for (n, line) in self.lines.iter().enumerate() {
            let named = tool_refs::extract_refs(&line.text)
                .into_iter()
                .chain(placed_pairs(&line.text, n == 0));
            for r in named.filter(|r| r.script || names.contains(&r.tool)) {
                let found = (line.source_line(&r), r);
                if !out.contains(&found) {
                    out.push(found);
                }
            }
        }
        out
    }
}
