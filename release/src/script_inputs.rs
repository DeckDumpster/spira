//! What a shell script in a release reads: itself, every file it sources, and every path it
//! names relative to its own directory or `$SPIRA_HOME`, followed through sourced files and
//! named scripts.

use crate::activate::lexical_join;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// How a script spells the harness directory, and that directory relative to a release root.
const HARNESS_ANCHORS: [&str; 2] = ["$SPIRA_HOME", "${SPIRA_HOME}"];
const HARNESS_DIR: &str = "spira";

/// The input paths of `script` under `root`, both relative to it: files, or directories taken
/// whole. A path `root` does not hold is kept. `Err` names what could not be resolved.
pub fn script_inputs(root: &Path, script: &Path) -> Result<BTreeSet<PathBuf>, String> {
    let mut inputs = BTreeSet::from([script.to_path_buf()]);
    let mut read = BTreeSet::new();
    let mut pending = vec![script.to_path_buf()];
    while let Some(file) = pending.pop() {
        let full = root.join(&file);
        if !full.is_file() || !read.insert(file.clone()) {
            continue;
        }
        let bytes = std::fs::read(&full).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
        let text = String::from_utf8_lossy(&bytes);
        let script = Lexed::of(&text).map_err(|(line, why)| format!("cannot resolve what {} reads at line {line} ({why})", file.display()))?;
        let reader = Reader { dir: file.parent().unwrap_or(Path::new("")), vars: anchor_variables(&script.commands) };
        for (i, _) in script.code.match_indices('$') {
            if belongs_to_a_directory_substitution(&script.code, i) {
                continue;
            }
            let Some(named) = reader.named_path(&script.code[i..]) else { continue };
            if std::fs::read(root.join(&named)).is_ok_and(|b| b.starts_with(b"#!")) {
                pending.push(named.clone());
            }
            inputs.insert(named);
        }
        for command in &script.commands {
            let Some((line, verb, name)) = command.source() else { continue };
            let target = reader.sourced(name).or_else(|| reader.directive(&text, line)).ok_or_else(|| {
                format!("cannot resolve what {} sources at line {line} ({verb} {name})", file.display())
            })?;
            inputs.insert(target.clone());
            pending.push(target);
        }
    }
    Ok(inputs)
}

/// How one file's paths resolve: its directory, and the variables it assigns an anchor to, each
/// with that anchor's offset from the directory (`""`, `"/.."`).
struct Reader<'a> {
    dir: &'a Path,
    vars: BTreeMap<String, String>,
}

struct Anchored<'t> {
    base: PathBuf,
    offset: String,
    /// What follows the anchor and the quote that may close it.
    rest: &'t str,
}

impl Reader<'_> {
    fn anchored<'t>(&self, text: &'t str) -> Option<Anchored<'t>> {
        let harness = HARNESS_ANCHORS.iter().find_map(|a| {
            text.strip_prefix(a).filter(|rest| !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'))
        });
        let (base, offset, rest) = if let Some(rest) = harness {
            (PathBuf::from(HARNESS_DIR), String::new(), rest)
        } else if let Some((offset, rest)) = directory_substitution(text) {
            (self.dir.to_path_buf(), offset, rest)
        } else {
            let (name, rest) = variable(text)?;
            (self.dir.to_path_buf(), self.vars.get(name)?.clone(), rest)
        };
        Some(Anchored { base, offset, rest: rest.strip_prefix('"').unwrap_or(rest) })
    }

    /// The path `text` starts with, when it is `<anchor>/<literal>`. A literal cut short by an
    /// expansion or a glob names the directory before the cut.
    fn named_path(&self, text: &str) -> Option<PathBuf> {
        let a = self.anchored(text)?;
        let tail = a.rest.strip_prefix('/')?;
        let end = tail.find(|c: char| !is_literal(c)).unwrap_or(tail.len());
        let mut literal = &tail[..end];
        if tail[end..].starts_with(['$', '*', '?', '[', '{', '`']) {
            literal = &literal[..literal.rfind('/').unwrap_or(0)];
        }
        resolve(&a, literal.trim_end_matches('/'))
    }

    /// A source statement's name, when the whole word is `<anchor>/<literal>`.
    fn sourced(&self, word: &str) -> Option<PathBuf> {
        let a = self.anchored(word.strip_prefix('"').unwrap_or(word))?;
        let tail = a.rest.strip_prefix('/')?;
        let literal = tail.strip_suffix('"').unwrap_or(tail);
        literal.chars().all(is_literal).then(|| resolve(&a, literal)).flatten()
    }

    /// The path a `# shellcheck source=` line directly above `line` names.
    fn directive(&self, text: &str, line: usize) -> Option<PathBuf> {
        let above = text.lines().nth(line.checked_sub(2)?)?;
        let path = above.trim().strip_prefix("# shellcheck source=")?;
        (!path.is_empty() && path.chars().all(is_literal)).then(|| lexical_join(self.dir, path)).flatten()
    }
}

/// `None` for a literal made only of `.` and `..`: it walks to a directory and names nothing
/// in it.
fn resolve(a: &Anchored, literal: &str) -> Option<PathBuf> {
    if literal.split('/').all(|part| matches!(part, "" | "." | "..")) {
        return None;
    }
    lexical_join(&a.base, &format!(".{}/{literal}", a.offset))
}

fn is_literal(c: char) -> bool {
    c.is_ascii_alphanumeric() || "_.-/+@%,".contains(c)
}

const DIRNAME_ARGS: [&str; 4] = ["\"$0\"", "\"${BASH_SOURCE[0]}\"", "$0", "${BASH_SOURCE[0]}"];

fn dirname_of_self(text: &str) -> Option<&str> {
    let args = text.strip_prefix("$(dirname ")?;
    DIRNAME_ARGS.iter().find_map(|a| args.strip_prefix(a)?.strip_prefix(')'))
}

/// `$(dirname <self>)`, or `$(cd "$(dirname <self>)<offset>" && pwd [-P])`, at the start of
/// `text`: the offset and what follows.
fn directory_substitution(text: &str) -> Option<(String, &str)> {
    if let Some(rest) = dirname_of_self(text) {
        return Some((String::new(), rest));
    }
    let rest = dirname_of_self(text.strip_prefix("$(cd \"")?)?;
    let end = rest.find('"')?;
    let (offset, rest) = (&rest[..end], &rest[end + 1..]);
    if !offset.chars().all(is_literal) || !(offset.is_empty() || offset.starts_with('/')) {
        return None;
    }
    let rest = rest.strip_prefix(" && pwd")?;
    let rest = rest.strip_prefix(" -P").unwrap_or(rest).strip_prefix(')')?;
    Some((offset.to_string(), rest))
}

/// Whether the `$(dirname …)` at `at` is the inside of a `$(cd "…" && pwd)`: it names nothing
/// apart from the whole.
fn belongs_to_a_directory_substitution(code: &str, at: usize) -> bool {
    const CD: &str = "$(cd \"";
    code[..at].ends_with(CD) && directory_substitution(&code[at - CD.len()..]).is_some()
}

/// `$NAME` or `${NAME}` at the start of `text`.
fn variable(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix('$')?;
    let (braced, rest) = rest.strip_prefix('{').map_or((false, rest), |r| (true, r));
    let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(rest.len());
    let (name, rest) = rest.split_at(end);
    let rest = if braced { rest.strip_prefix('}')? } else { rest };
    (!name.is_empty()).then_some((name, rest))
}

fn assignment(word: &str) -> Option<(&str, &str)> {
    let (name, value) = word.split_once('=')?;
    let valid = !name.is_empty() && !name.starts_with(|c: char| c.is_ascii_digit()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    valid.then_some((name, value))
}

fn anchor_variables(commands: &[Command]) -> BTreeMap<String, String> {
    let mut vars = BTreeMap::new();
    for (name, value) in commands.iter().flat_map(|c| &c.words).filter_map(|w| assignment(w)) {
        let value = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(value);
        if let Some((offset, "")) = directory_substitution(value) {
            vars.entry(name.to_string()).or_insert(offset);
        }
    }
    vars
}

struct Command {
    /// The line its first word starts on, from 1.
    line: usize,
    words: Vec<String>,
}

impl Command {
    /// The line, verb and file name of a `.` or `source` statement.
    fn source(&self) -> Option<(usize, &str, &str)> {
        const LEADING: [&str; 11] = ["then", "do", "else", "if", "elif", "while", "until", "!", "{", "command", "builtin"];
        let mut words = self.words.iter().skip_while(|w| LEADING.contains(&w.as_str()) || assignment(w).is_some());
        let verb = words.next().filter(|w| *w == "." || *w == "source")?;
        Some((self.line, verb, words.next()?))
    }
}

/// A script with its comments removed and continued lines folded, and its simple commands,
/// those inside substitutions included. Here-document bodies stay in `code` and hold no
/// command.
struct Lexed {
    code: String,
    commands: Vec<Command>,
}

impl Lexed {
    /// `Err` is the line and what never closed: a file read wrongly past that point would
    /// hide a source statement.
    fn of(text: &str) -> Result<Lexed, (usize, &'static str)> {
        let mut lexer = Lexer { chars: text.chars().collect(), at: 0, line: 1, out: String::new(), commands: Vec::new(), heredocs: Vec::new() };
        lexer.code(None).map_err(|why| (lexer.line, why))?;
        Ok(Lexed { code: lexer.out, commands: lexer.commands })
    }
}

struct Lexer {
    chars: Vec<char>,
    at: usize,
    line: usize,
    out: String,
    commands: Vec<Command>,
    /// Delimiters awaiting their bodies, each with whether leading tabs are stripped.
    heredocs: Vec<(String, bool)>,
}

#[derive(Default)]
struct Words {
    start: Option<(usize, usize)>,
    line: usize,
    words: Vec<String>,
    /// Open `case` statements, whose patterns end in a `)` that closes nothing.
    cases: usize,
}

impl Lexer {
    fn peek(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.at + ahead).copied()
    }

    fn take(&mut self) -> Option<char> {
        let c = self.peek(0)?;
        self.at += 1;
        if c == '\n' {
            self.line += 1;
        }
        self.out.push(c);
        Some(c)
    }

    fn continuation(&mut self) -> bool {
        let folded = self.peek(0) == Some('\\') && self.peek(1) == Some('\n');
        if folded {
            self.at += 2;
            self.line += 1;
        }
        folded
    }

    fn end_word(&mut self, w: &mut Words) {
        let Some((start, line)) = w.start.take() else { return };
        let word = self.out[start..].to_string();
        if w.words.is_empty() {
            w.line = line;
            match word.as_str() {
                "case" => w.cases += 1,
                "esac" => w.cases = w.cases.saturating_sub(1),
                _ => {}
            }
        }
        w.words.push(word);
    }

    fn end_command(&mut self, w: &mut Words) {
        self.end_word(w);
        if !w.words.is_empty() {
            self.commands.push(Command { line: w.line, words: std::mem::take(&mut w.words) });
        }
    }

    /// Reads commands until `close` (the `)` or backtick ending a substitution), or the end.
    fn code(&mut self, close: Option<char>) -> Result<(), &'static str> {
        let mut w = Words::default();
        let mut parens = 0usize;
        while let Some(c) = self.peek(0) {
            if self.continuation() {
                continue;
            }
            match c {
                ' ' | '\t' | '<' | '>' => {
                    self.end_word(&mut w);
                    if c == '<' {
                        self.redirect_in();
                    } else {
                        self.take();
                    }
                }
                '\n' => {
                    self.end_command(&mut w);
                    self.take();
                    self.heredoc_bodies()?;
                }
                '#' if w.start.is_none() => {
                    while self.peek(0).is_some_and(|c| c != '\n') {
                        self.at += 1;
                    }
                }
                ';' | '&' | '|' | '(' => {
                    self.end_command(&mut w);
                    parens += usize::from(c == '(');
                    self.take();
                }
                ')' => {
                    self.end_command(&mut w);
                    self.take();
                    if parens > 0 {
                        parens -= 1;
                    } else if close == Some(')') && w.cases == 0 {
                        return Ok(());
                    }
                }
                '`' if close == Some('`') => {
                    self.end_command(&mut w);
                    self.take();
                    return Ok(());
                }
                _ => {
                    w.start.get_or_insert((self.out.len(), self.line));
                    match c {
                        '\'' => self.single_quoted(false)?,
                        '"' => self.double_quoted()?,
                        '$' => self.dollar(false)?,
                        '`' => {
                            self.take();
                            self.code(Some('`'))?;
                        }
                        '\\' => {
                            self.take();
                            self.take();
                        }
                        _ => {
                            self.take();
                        }
                    }
                }
            }
        }
        self.end_command(&mut w);
        match close {
            None => Ok(()),
            Some(_) => Err("a substitution is never closed"),
        }
    }

    /// From the opening quote through the closing one; `escapes` for `$'…'`.
    fn single_quoted(&mut self, escapes: bool) -> Result<(), &'static str> {
        self.take();
        while let Some(c) = self.take() {
            match c {
                '\'' => return Ok(()),
                '\\' if escapes => {
                    self.take();
                }
                _ => {}
            }
        }
        Err("a single quote is never closed")
    }

    fn double_quoted(&mut self) -> Result<(), &'static str> {
        self.take();
        while let Some(c) = self.peek(0) {
            if self.continuation() {
                continue;
            }
            match c {
                '"' => {
                    self.take();
                    return Ok(());
                }
                '$' => self.dollar(true)?,
                '`' => {
                    self.take();
                    self.code(Some('`'))?;
                }
                '\\' => {
                    self.take();
                    self.take();
                }
                _ => {
                    self.take();
                }
            }
        }
        Err("a double quote is never closed")
    }

    fn dollar(&mut self, quoted: bool) -> Result<(), &'static str> {
        self.take();
        match (self.peek(0), self.peek(1)) {
            (Some('('), Some('(')) => self.arithmetic(),
            (Some('('), _) => {
                self.take();
                self.code(Some(')'))
            }
            (Some('{'), _) => self.expansion(quoted),
            (Some('\''), _) if !quoted => self.single_quoted(true),
            (Some('#' | '$'), _) => {
                self.take();
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// `((…))`, where `<<` shifts and `#` is a base.
    fn arithmetic(&mut self) -> Result<(), &'static str> {
        let mut depth = 0usize;
        while let Some(c) = self.take() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(());
                    }
                }
                _ => {}
            }
        }
        Err("an arithmetic expression is never closed")
    }

    /// `${…}`, from its brace.
    fn expansion(&mut self, quoted: bool) -> Result<(), &'static str> {
        self.take();
        while let Some(c) = self.peek(0) {
            match c {
                '}' => {
                    self.take();
                    return Ok(());
                }
                '"' => self.double_quoted()?,
                '\'' if !quoted => self.single_quoted(false)?,
                '$' => self.dollar(quoted)?,
                '\\' => {
                    self.take();
                    self.take();
                }
                _ => {
                    self.take();
                }
            }
        }
        Err("a parameter expansion is never closed")
    }

    /// `<`, `<<<`, or `<<[-] DELIM`, whose body starts after the line it is on.
    fn redirect_in(&mut self) {
        self.take();
        if self.peek(0) != Some('<') {
            return;
        }
        self.take();
        if self.peek(0) == Some('<') {
            self.take();
            return;
        }
        let tabs = self.peek(0) == Some('-');
        if tabs {
            self.take();
        }
        while matches!(self.peek(0), Some(' ' | '\t')) {
            self.take();
        }
        let mut delimiter = String::new();
        while let Some(c) = self.peek(0).filter(|c| !" \t\n;&|<>()".contains(*c)) {
            self.take();
            if !matches!(c, '\'' | '"' | '\\') {
                delimiter.push(c);
            }
        }
        if delimiter.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
            self.heredocs.push((delimiter, tabs));
        }
    }

    fn heredoc_bodies(&mut self) -> Result<(), &'static str> {
        for (delimiter, tabs) in std::mem::take(&mut self.heredocs) {
            loop {
                if self.peek(0).is_none() {
                    return Err("a here-document is never closed");
                }
                let start = self.out.len();
                while self.take().is_some_and(|c| c != '\n') {}
                let line = self.out[start..].trim_end_matches('\n');
                if delimiter == if tabs { line.trim_start_matches('\t') } else { line } {
                    break;
                }
            }
        }
        Ok(())
    }
}
