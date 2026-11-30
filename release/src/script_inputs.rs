//! What a shell script in a release reads: itself, every file it sources, and every path it
//! names relative to its own directory or `$SPIRA_HOME`, followed through sourced files and
//! named scripts; and the config keys that code can read.

use crate::activate::{lexical_join, REGISTRY_DERIVED};
use spira_lint::lex::shell::{parse_script, Command, Word};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// How a script spells the harness directory, and that directory relative to a release root.
const HARNESS_ANCHORS: [&str; 2] = ["$SPIRA_HOME", "${SPIRA_HOME}"];
const HARNESS_DIR: &str = "spira";

/// Programs that run another named in their arguments, so their own name says nothing.
const WRAPPERS: [&str; 14] = ["bash", "sh", "env", "timeout", "nice", "ionice", "chrt", "flock", "nohup", "setsid", "stdbuf", "sudo", "xargs", "systemd-run"];

#[derive(Debug)]
pub struct ScriptInputs {
    /// Paths relative to the root: files, or directories taken whole.
    pub paths: BTreeSet<PathBuf>,
    /// Every upper-case identifier in the code read, whole: the registry keys it can name.
    pub names: BTreeSet<String>,
    /// It `exec`s a binary of the release, or a program that cannot be told from one: what
    /// that reads cannot be known from here.
    pub execs_binary: bool,
}

/// The inputs of `script` under `root`. A path `root` does not hold is kept. `Err` names what
/// could not be resolved.
pub fn script_inputs(root: &Path, script: &Path) -> Result<ScriptInputs, String> {
    let mut inputs = BTreeSet::from([script.to_path_buf()]);
    let mut names = BTreeSet::new();
    let mut execs_binary = false;
    let mut read = BTreeSet::new();
    let mut pending = vec![script.to_path_buf()];
    while let Some(file) = pending.pop() {
        let full = root.join(&file);
        if !full.is_file() || !read.insert(file.clone()) {
            continue;
        }
        let bytes = std::fs::read(&full).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
        let text = String::from_utf8_lossy(&bytes);
        let script = parse_script(&bytes);
        if let Some((line, what)) = script.unterminated {
            return Err(format!("cannot resolve what {} reads at line {line} ({what} is never closed)", file.display()));
        }
        let reader = Reader { dir: file.parent().unwrap_or(Path::new("")), vars: anchor_variables(&script.commands) };
        // The generated fragments name every key there is.
        if !REGISTRY_DERIVED.iter().any(|d| file == Path::new(d)) {
            names.extend(identifiers(&script.code).map(str::to_string));
        }
        execs_binary |= script.commands.iter().any(|c| execs_a_binary(c, &script.commands, &reader, root));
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
        for (line, verb, name) in script.commands.iter().filter_map(source_statement) {
            let target = reader.sourced(name).or_else(|| reader.directive(&text, line)).ok_or_else(|| {
                format!("cannot resolve what {} sources at line {line} ({verb} {name})", file.display())
            })?;
            inputs.insert(target.clone());
            pending.push(target);
        }
    }
    Ok(ScriptInputs { paths: inputs, names, execs_binary })
}

/// The upper-case identifiers of `text`, each whole: `SPIRA_RUN_DIR` does not hold `SPIRA_RUN`.
pub(crate) fn identifiers(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| w.starts_with(|c: char| c.is_ascii_uppercase()) && !w.bytes().any(|b| b.is_ascii_lowercase()))
}

/// Whether `command` is an `exec` of something that may be a binary of the release at `root`.
/// A redirection-only `exec` runs nothing.
fn execs_a_binary(command: &Command, all: &[Command], reader: &Reader, root: &Path) -> bool {
    let mut words = command.split_env().1.iter().skip_while(|w| matches!(w.raw.as_str(), "command" | "builtin"));
    if words.next().is_none_or(|w| w.raw != "exec") {
        return false;
    }
    while let Some(word) = words.next() {
        match word.raw.as_str() {
            "-a" => {
                words.next();
            }
            flag if flag.starts_with('-') => {}
            // `exec {fd}>file`
            fd if fd.starts_with('{') && fd.ends_with('}') && !command.redirects.is_empty() => {}
            program => return may_be_a_binary(program, all, reader, root),
        }
    }
    false
}

fn may_be_a_binary(word: &str, all: &[Command], reader: &Reader, root: &Path) -> bool {
    // A script named beside this one is followed as an input, so its own reads are counted.
    if let Some(path) = reader.sourced(word) {
        return !std::fs::read(root.join(path)).is_ok_and(|b| b.starts_with(b"#!"));
    }
    let bare = unquoted_whole(word);
    match variable(bare) {
        Some((name, "")) => {
            let mut held = all.iter().flat_map(assignments).filter(|w| w.assignment_name() == Some(name)).peekable();
            // Each value must begin with a literal program: `TM="tmux -L $SOCKET"`.
            held.peek().is_none()
                || held.any(|w| {
                    let value = w.raw[name.len()..].strip_prefix('=').map(unquoted_whole);
                    value.and_then(|v| v.split_whitespace().next()).is_none_or(|program| literal_may_be_a_binary(program, root))
                })
        }
        _ => literal_may_be_a_binary(bare, root),
    }
}

/// Whether `program` is anything but a bare name `PATH` finds outside the release. A path that
/// was not followed, and a word that is not wholly literal, name a program nothing here reads.
fn literal_may_be_a_binary(program: &str, root: &Path) -> bool {
    program.is_empty()
        || program.contains('/')
        || !program.chars().all(is_literal)
        || WRAPPERS.contains(&program)
        || root.join("bin").join(program).is_file()
}

fn unquoted_whole(word: &str) -> &str {
    word.strip_prefix('"').and_then(|w| w.strip_suffix('"')).unwrap_or(word)
}

/// How one file's paths resolve: its directory, and the variables it assigns an anchor to, each
/// with that anchor's offset from the directory (`""`, `"/.."`).
struct Reader<'a> {
    dir: &'a Path,
    vars: BTreeMap<String, Assigned>,
}

/// What a file's assignments to one variable say it holds.
#[derive(Default)]
struct Assigned {
    /// The offsets of the anchors it is assigned.
    anchors: BTreeSet<String>,
    /// It is also assigned something that is not an anchor.
    otherwise: bool,
}

impl Assigned {
    /// The one directory it can hold; `None` leaves a source through it unresolved.
    fn only(&self) -> Option<&String> {
        self.anchors.first().filter(|_| self.anchors.len() == 1 && !self.otherwise)
    }
}

/// Whether an anchor must be the only thing a variable can hold.
#[derive(Clone, Copy, PartialEq)]
enum Certainty {
    /// A source statement's name: a guess would hide the file really read.
    Required,
    /// A path: naming one anchor's file too many only restarts more.
    AnyAnchor,
}

struct Anchored<'t> {
    base: PathBuf,
    offset: String,
    /// What follows the anchor and the quote that may close it.
    rest: &'t str,
}

impl Reader<'_> {
    fn anchored<'t>(&self, text: &'t str, certainty: Certainty) -> Option<Anchored<'t>> {
        let harness = HARNESS_ANCHORS.iter().find_map(|a| {
            text.strip_prefix(a).filter(|rest| !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'))
        });
        let (base, offset, rest) = if let Some(rest) = harness {
            (PathBuf::from(HARNESS_DIR), String::new(), rest)
        } else if let Some((offset, rest)) = directory_substitution(text) {
            (self.dir.to_path_buf(), offset, rest)
        } else {
            let (name, rest) = variable(text)?;
            let held = self.vars.get(name)?;
            let offset = match certainty {
                Certainty::Required => held.only()?,
                Certainty::AnyAnchor => held.anchors.first()?,
            };
            (self.dir.to_path_buf(), offset.clone(), rest)
        };
        Some(Anchored { base, offset, rest: rest.strip_prefix('"').unwrap_or(rest) })
    }

    /// The path `text` starts with, when it is `<anchor>/<literal>`. A literal cut short by an
    /// expansion or a glob names the directory before the cut, and nothing when no directory
    /// comes before it: the anchor's own directory is not taken whole.
    fn named_path(&self, text: &str) -> Option<PathBuf> {
        let a = self.anchored(text, Certainty::AnyAnchor)?;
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
        let a = self.anchored(word.strip_prefix('"').unwrap_or(word), Certainty::Required)?;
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

/// The line, verb and file name of a `.` or `source` statement.
fn source_statement(command: &Command) -> Option<(usize, &str, &str)> {
    let mut words = command.split_env().1.iter().skip_while(|w| matches!(w.raw.as_str(), "command" | "builtin"));
    let verb = words.next().filter(|w| w.raw == "." || w.raw == "source")?;
    Some((verb.line, &verb.raw, &words.next()?.raw))
}

/// The words of `command` that assign a variable: its prefix, or a declaration's operands.
fn assignments(command: &Command) -> impl Iterator<Item = &Word> {
    let (prefix, argv) = command.split_env();
    let declares = argv.first().is_some_and(|w| matches!(w.raw.as_str(), "local" | "export" | "readonly" | "declare" | "typeset"));
    prefix.iter().chain(argv.iter().filter(move |w| declares && w.assignment_name().is_some()))
}

fn anchor_variables(commands: &[Command]) -> BTreeMap<String, Assigned> {
    let mut vars: BTreeMap<String, Assigned> = BTreeMap::new();
    for word in commands.iter().flat_map(assignments) {
        let Some(name) = word.assignment_name() else { continue };
        let value = word.raw[name.len()..].strip_prefix('=');
        let value = value.map(unquoted_whole);
        let held = vars.entry(name.to_string()).or_default();
        match value.and_then(directory_substitution) {
            Some((offset, "")) => {
                held.anchors.insert(offset);
            }
            _ => held.otherwise = true,
        }
    }
    vars
}
