//! What a session and Spira may say to each other, and a checker that judges a saga against it.
//! The moves are listed for whoever plays a side; the checker enforces only [`Rule`].

mod submit;

use saga::{Body, Entry, Refusal};
use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};

/// What the agent may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentMove {
    /// Open a session and declare what it can do.
    OpenSession,
    Say,
    Think,
    StartCall,
    /// With an outcome.
    EndCall,
    /// Call a `work` verb.
    CallWork,
    GoQuiet,
    /// Yield to a running command.
    Yield,
    /// With a reason.
    EndTurn,
}

/// What Spira may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpiraMove {
    GiveInstructions,
    SendMail,
    SendAmendment,
    /// With a reason.
    RefuseCall,
    /// Answer a `work` verb: applied, or refused and why.
    Answer,
    Stop,
    AcceptEnd,
    SendOn,
    ReleaseItem,
}

/// What must never happen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    EndWithoutStart,
    EntryAfterSessionEnd,
    SubmitForAnotherItem,
}

impl Rule {
    pub const ALL: [Rule; 3] = [
        Rule::EndWithoutStart,
        Rule::EntryAfterSessionEnd,
        Rule::SubmitForAnotherItem,
    ];
}

impl fmt::Display for Rule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Rule::EndWithoutStart => "a call ends without starting",
            Rule::EntryAfterSessionEnd => "an entry after the session's end",
            Rule::SubmitForAnotherItem => "a submit for an item the session does not hold",
        })
    }
}

/// What a saga cannot say about its session. What the caller does not give is not guessed.
#[derive(Debug, Clone, Default)]
pub struct Given {
    /// The item the session holds.
    pub item: Option<String>,
    /// When Spira stopped the session or released its item, in milliseconds since the epoch. It
    /// ends the file's last attempt; earlier attempts are sessions of their own.
    pub ended: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Breach {
    pub path: PathBuf,
    pub line: usize,
    pub rule: Rule,
}

impl fmt::Display for Breach {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.path.display(), self.line, self.rule)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Verdict {
    pub breaches: Vec<Breach>,
    /// The rules whose fact was not given: neither kept nor broken.
    pub not_judged: Vec<Rule>,
}

impl Verdict {
    /// Nothing judged was broken.
    pub fn keeps(&self) -> bool {
        self.breaches.is_empty()
    }
}

/// The item a saga in the run directory is named for: `<item>.saga` or `<item>.review-<n>.saga`.
pub fn item_of(path: &Path) -> Option<String> {
    let stem = path.file_name()?.to_str()?.strip_suffix(".saga")?;
    let item = match stem.rsplit_once(".review-") {
        Some((item, n)) if n.parse::<u32>().is_ok() => item,
        _ => stem,
    };
    Some(item.to_string())
}

/// Judges every attempt in the saga at `path`, each headed by a line starting with `mark`
/// (empty for none). `Err` is a saga that cannot be read.
pub fn check(path: &Path, mark: &str, given: &Given) -> Result<Verdict, Refusal> {
    let refuse = |line: usize, why: String| Refusal {
        path: path.to_path_buf(),
        line,
        why,
    };
    let bytes = std::fs::read(path).map_err(|e| refuse(0, e.to_string()))?;
    let mut verdict = Verdict::default();
    if given.ended.is_none() {
        verdict.not_judged.push(Rule::EntryAfterSessionEnd);
    }
    if given.item.is_none() {
        verdict.not_judged.push(Rule::SubmitForAnotherItem);
    }
    let mut started = BTreeSet::new();
    let mut unread = false;
    for (n, line) in bytes.split_inclusive(|&b| b == b'\n').enumerate() {
        let number = n + 1;
        // A line not yet ended is still being written.
        let Some(line) = line.strip_suffix(b"\n") else {
            break;
        };
        if !mark.is_empty() && line.starts_with(mark.as_bytes()) {
            started.clear();
            verdict
                .breaches
                .retain(|b| b.rule != Rule::EntryAfterSessionEnd);
            continue;
        }
        if line.is_empty() {
            continue;
        }
        let text = std::str::from_utf8(line).map_err(|e| refuse(number, e.to_string()))?;
        let entry = Entry::parse(text).map_err(|why| refuse(number, why))?;
        let mut breaks = |rule| {
            verdict.breaches.push(Breach {
                path: path.to_path_buf(),
                line: number,
                rule,
            })
        };
        if given.ended.is_some_and(|end| entry.at > end) {
            breaks(Rule::EntryAfterSessionEnd);
        }
        match entry.body {
            Body::CallStarted {
                id,
                kind,
                name,
                input,
                background,
                speaker,
            } => {
                started.insert(id.clone());
                let Some(item) = &given.item else { continue };
                let command = match input {
                    serde_json::Value::Object(input) => saga::Call {
                        at: entry.at,
                        work_tree: None,
                        session: None,
                        id,
                        kind,
                        name,
                        input,
                        background,
                        speaker,
                    }
                    .command(),
                    _ => Err("a call with no input".to_string()),
                };
                match command {
                    Ok(Some(command)) if submit::names_another(&command, item) => {
                        breaks(Rule::SubmitForAnotherItem)
                    }
                    Ok(_) => {}
                    // What it ran is not told, so neither is what it submitted.
                    Err(_) => unread = true,
                }
            }
            Body::CallEnded { id, .. } if !started.contains(&id) => breaks(Rule::EndWithoutStart),
            _ => {}
        }
    }
    let broken = |b: &Breach| b.rule == Rule::SubmitForAnotherItem;
    if unread && !verdict.breaches.iter().any(broken) {
        verdict.not_judged.push(Rule::SubmitForAnotherItem);
    }
    Ok(verdict)
}

#[cfg(test)]
mod tests;
