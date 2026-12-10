//! The scratch reaper's rule, which the `hel` binary's own reaper reads too: a terminal bead's
//! worktree and unclaimed scratch are removed, and nothing else. State comes from the lifecycle machine.

use std::time::Duration;

use crate::sentinel_pure::is_terminal;

/// What the worktree's HEAD holds that no ref keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unsaved {
    No,
    Yes,
    /// Git could not answer: not a checkout, a land ref that does not resolve.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    Terminal,
    Scratch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Remove(Why),
    Keep(&'static str),
}

/// `state`: the lifecycle state of the entry's name, None when no row exists. `is_git`: the
/// entry is a git checkout. `age`: since the newest mtime beneath it. `held`: why a person or
/// process is using it (keep marker, live holder record), which outranks every other reason to reap.
pub fn decide(
    name: &str,
    state: Option<&str>,
    is_git: bool,
    unsaved: Unsaved,
    age: Duration,
    max_age: Duration,
    held: Option<&'static str>,
) -> Decision {
    if name.starts_with('.') {
        return Decision::Keep("harness tree");
    }
    if let Some(why) = held {
        return Decision::Keep(why);
    }
    let why = match state {
        Some(s) if is_terminal(s) => Why::Terminal,
        Some(_) => return Decision::Keep("live bead"),
        None if age < max_age => return Decision::Keep("younger than the scratch age"),
        None => Why::Scratch,
    };
    if is_git {
        match unsaved {
            Unsaved::No => {}
            Unsaved::Yes => return Decision::Keep("commits no ref holds"),
            Unsaved::Unknown => return Decision::Keep("cannot tell what its HEAD holds"),
        }
    }
    Decision::Remove(why)
}
