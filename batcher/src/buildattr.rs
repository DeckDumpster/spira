//! What a red build says, for the mender to weigh: the compiler's errors, the members touching or
//! providing what they name, and the failure texts that are the harness's own. Nothing here names a
//! cause or ejects.

use crate::core::Id;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberDiff {
    pub id: Id,
    pub paths: Vec<String>,
    /// The member's added lines, as `git diff` prints them (`+` prefixed).
    pub added: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompileError {
    pub head: String,
    pub message: String,
    pub file: String,
    pub line: u32,
    /// Where the error's `note: … defined here` points, when it has one.
    pub defined: Option<Defined>,
}

/// The item a `defined here` note points at: its file, line and identifier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Defined {
    pub file: String,
    pub line: u32,
    pub item: String,
}

/// `file:line:col` of a `--> ` location line.
fn location(l: &str) -> Option<(String, u32, usize)> {
    let at = l.trim_start().strip_prefix("--> ")?;
    let mut p = at.rsplitn(3, ':');
    let col = p.next()?.parse().ok()?;
    let line = p.next()?.parse().ok()?;
    Some((p.next()?.to_string(), line, col))
}

/// The identifier starting at the note's column, read from the snippet line rustc prints under it.
fn defined_here(block: &[&str]) -> Option<Defined> {
    let note = block
        .iter()
        .position(|l| l.starts_with("note: ") && l.trim_end().ends_with(" defined here"))?;
    let rest = &block[note + 1..];
    let (file, line, col) = rest.first().and_then(|l| location(l))?;
    let source = rest.iter().find_map(|l| {
        let (gutter, code) = l.split_once('|')?;
        (gutter.trim() == line.to_string()).then(|| code.strip_prefix(' ').unwrap_or(code))
    })?;
    let item: String = source
        .chars()
        .skip(col.checked_sub(1)?)
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    (!item.is_empty()).then_some(Defined { file, line, item })
}

pub fn compile_errors(stderr: &str) -> Vec<CompileError> {
    let lines: Vec<&str> = stderr.lines().collect();
    let mut out = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        let Some(rest) = l.strip_prefix("error") else {
            continue;
        };
        let Some((head, message)) = rest.split_once(": ") else {
            continue;
        };
        if !(head.is_empty() || (head.starts_with('[') && head.ends_with(']'))) {
            continue;
        }
        let after = &lines[i + 1..];
        let Some((file, line, _)) = after.iter().take(3).find_map(|n| location(n)) else {
            continue;
        };
        let end = after
            .iter()
            .position(|n| n.starts_with("error") || n.starts_with("warning"))
            .unwrap_or(after.len());
        out.push(CompileError {
            head: format!("error{head}"),
            message: message.to_string(),
            file,
            line,
            defined: defined_here(&after[..end]),
        });
    }
    out
}

/// The added line of `diff` (whole `git diff` text) in `file` that defines `item`, matched on
/// the whole identifier.
pub fn changed_definition(diff: &str, file: &str, item: &str) -> Option<String> {
    let mut current = "";
    for l in diff.lines() {
        if let Some(f) = l.strip_prefix("+++ ") {
            current = f.strip_prefix("b/").unwrap_or(f);
        } else if current == file && l.starts_with('+') && has_word(l, item) && defines(l, item) {
            return Some(l.to_string());
        }
    }
    None
}

/// The members whose diff (whole `git diff` text) changed the definition of an item the error
/// names: through its `defined here` note, or an item its message quotes at the error's own path.
/// Each member comes with its first such changed line.
pub fn definition_ties(e: &CompileError, diffs: &[(Id, String)]) -> Vec<(Id, String)> {
    let named: Vec<(&str, String)> = e
        .defined
        .iter()
        .map(|d| (d.file.as_str(), d.item.clone()))
        .chain(quoted(&e.message).into_iter().map(|i| (e.file.as_str(), i)))
        .collect();
    diffs
        .iter()
        .filter_map(|(id, diff)| {
            named
                .iter()
                .find_map(|(file, item)| changed_definition(diff, file, item))
                .map(|line| (id.clone(), line))
        })
        .collect()
}

fn quoted(message: &str) -> Vec<String> {
    let mut out = Vec::new();
    for q in ['`', '\''] {
        for (i, part) in message.split(q).enumerate() {
            let ident = part.rsplit("::").next().unwrap_or(part);
            if i % 2 == 1
                && !ident.is_empty()
                && ident.chars().all(|c| c.is_alphanumeric() || c == '_')
            {
                out.push(ident.to_string());
            }
        }
    }
    out
}

fn has_word(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + word.len()..].chars().next();
        let part = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
        !part(before) && !part(after)
    })
}

/// Whether the added line `line` defines `item`: an item keyword before it, or a field
/// declaration `item: Type`. An initializer `item: value` does not.
fn defines(line: &str, item: &str) -> bool {
    let line = line.trim_start_matches('+').trim();
    const KEYWORDS: [&str; 8] = [
        "fn", "struct", "enum", "trait", "type", "const", "static", "mod",
    ];
    let words: Vec<&str> = line
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .collect();
    if let Some(i) = words.iter().position(|w| *w == item) {
        if i > 0 && KEYWORDS.contains(&words[i - 1]) {
            return true;
        }
    }
    let tail = match line.strip_prefix("pub") {
        Some(r) => r
            .trim_start()
            .strip_prefix('(')
            .and_then(|r| r.split_once(')'))
            .map_or(r.trim_start(), |(_, t)| t.trim_start()),
        None => line,
    };
    let Some(ty) = tail
        .strip_prefix(item)
        .and_then(|r| r.trim_start().strip_prefix(':'))
    else {
        return false;
    };
    let ty = ty.trim();
    const PRIMITIVES: [&str; 14] = [
        "bool", "u8", "u16", "u32", "u64", "usize", "i8", "i16", "i32", "i64", "isize", "f32",
        "f64", "str",
    ];
    let name: String = ty
        .trim_start_matches(['&', '[', '\''])
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    let after = &ty
        .trim_start_matches(['&', '[', '\''])
        .get(name.len()..)
        .unwrap_or("");
    let is_type =
        PRIMITIVES.contains(&name.as_str()) || name.chars().next().is_some_and(char::is_uppercase);
    is_type
        && !after.starts_with("::")
        && !after.starts_with('(')
        && !after.starts_with(" {")
        && !after.starts_with('{')
}

fn provides(m: &MemberDiff, item: &str) -> bool {
    m.added
        .lines()
        .any(|l| l.starts_with('+') && has_word(l, item) && defines(l, item))
}

fn touches(m: &MemberDiff, file: &str) -> bool {
    m.paths.iter().any(|p| crate::pathattr::names(file, p))
}

/// Every member whose diff touches the file the error is at, in round order.
pub fn touchers<'a>(e: &CompileError, members: &'a [MemberDiff]) -> Vec<&'a MemberDiff> {
    members.iter().filter(|m| touches(m, &e.file)).collect()
}

/// Every member in the error's crate whose diff defines an item the error's message quotes, in round order.
pub fn providers<'a>(e: &CompileError, members: &'a [MemberDiff]) -> Vec<&'a MemberDiff> {
    let items = quoted(&e.message);
    let krate = e.file.split('/').next().unwrap_or_default();
    let in_crate = |m: &MemberDiff| m.paths.iter().any(|p| p.split('/').next() == Some(krate));
    members
        .iter()
        .filter(|m| in_crate(m) && items.iter().any(|i| provides(m, i)))
        .collect()
}

/// The paths whose change makes the round image build.
pub const RECIPE_PATHS: [&str; 11] = [
    "round-vm/ami-setup.sh",
    "round-vm/src/template.sh",
    "round-vm/src/recipe.rs",
    "round-vm/setup-attempt.sh",
    "round-vm/wait-setup.sh",
    "round-vm/wait-image.sh",
    "round-vm/ssm-commands.jq",
    "rust-toolchain.toml",
    "flake.nix",
    "flake.lock",
    "spira/testenv/Containerfile",
];

/// The line round-vm prints when the merged tree's config delta cannot be applied.
pub const CONFIG_DELTA_RED: &str = "CONFIG-DELTA: RED";

/// Whether the round's output says the merged config delta did not apply.
pub fn is_config_delta_red(output: &str) -> bool {
    output.lines().any(|l| l.contains(CONFIG_DELTA_RED))
}

/// The members whose diff touches the image recipe.
pub fn recipe_touchers(members: &[MemberDiff]) -> Vec<&MemberDiff> {
    members
        .iter()
        .filter(|m| m.paths.iter().any(|p| RECIPE_PATHS.contains(&p.as_str())))
        .collect()
}

pub const RUNNER_PATHS: [&str; 2] = ["round-vm/", "testenv/"];

/// The members whose diff touches the code that runs the suites in the round VM.
pub fn runner_touchers(members: &[MemberDiff]) -> Vec<&MemberDiff> {
    members
        .iter()
        .filter(|m| {
            m.paths
                .iter()
                .any(|p| RUNNER_PATHS.iter().any(|r| p.starts_with(r)))
        })
        .collect()
}

/// Whether the failure text is the merged tree's config refusing to resolve a key it reads.
pub fn is_config_fault(err: &str) -> bool {
    err.contains("is not declared") || err.contains("is not in the registry being resolved against")
}

/// Whether the runner's failure text shows testenv killed by a signal (exit 128+n), which is
/// outside its contract and so never a verdict.
pub fn is_signal_death(err: &str) -> bool {
    if err.contains("over-cap") {
        return false;
    }
    let after = |key: &str| {
        err.match_indices(key).any(|(i, _)| {
            let n: String = err[i + key.len()..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            n.parse::<u32>().is_ok_and(|rc| (129..=192).contains(&rc))
        })
    };
    after("PHASE-FAILED phase=suites rc=") || after("the remote runner exited ")
}

#[cfg(test)]
mod tests;
