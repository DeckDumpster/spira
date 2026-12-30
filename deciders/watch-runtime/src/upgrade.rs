//! The weekly upgrade jobs: for each switched-on repository and kind, one job a week after the
//! last one of that kind landed, and none while one is open.

use std::collections::{BTreeMap, BTreeSet};

use decider::{Effect, Request};
use serde::{Deserialize, Serialize};

use super::{Bump, Carry, Live, Snapshot, FILE_BUMP, FILE_DEADLINE_MS, NAME, PERSONA};

pub const WEEK_MS: u64 = 7 * 86_400_000;
pub const NIX_CHECK: &str = "watch.runtime.nix_check";
pub const MOVES: &str = "moves";
pub const CURRENT: &str = "current";
const NIX_CHECK_DEADLINE_MS: u64 = 300_000;
pub const LABEL: &str = "upgrade";
/// The file of a repository that declares its `packages` update command.
pub const DECLARATION: &str = ".spira/upgrade.toml";

/// What an upgrade job updates, and the command that does it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Nix,
    Rust,
    /// Node and Python packages, by the command the repository declares.
    Packages,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Nix, Kind::Rust, Kind::Packages];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Nix => "nix",
            Kind::Rust => "rust",
            Kind::Packages => "packages",
        }
    }

    /// `declared` is the repository's own command, which only `packages` runs.
    fn command(self, declared: &str) -> &str {
        match self {
            Kind::Nix => "nix flake update",
            Kind::Rust => "cargo update",
            Kind::Packages => declared,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Kind::Nix => "upgrade the Nix tools",
            Kind::Rust => "upgrade the Rust libraries",
            // Naming Node or Python here would read as an open runtime bump.
            Kind::Packages => "upgrade the packages",
        }
    }

    fn parse(s: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.name() == s)
    }
}

/// `SPIRA_UPGRADES`: the `(repository, kind)` pairs switched on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub on: BTreeSet<(String, Kind)>,
}

impl Config {
    /// Whitespace-separated `<repository>:<kind>` entries.
    pub fn parse(text: &str) -> Result<Config, String> {
        let mut on = BTreeSet::new();
        for entry in text.split_whitespace() {
            let (repo, kind) = entry
                .rsplit_once(':')
                .filter(|(r, _)| !r.is_empty())
                .ok_or_else(|| format!("SPIRA_UPGRADES entry {entry:?} is not <repository>:<kind>"))?;
            let kind = Kind::parse(kind).ok_or_else(|| {
                let kinds = Kind::ALL.map(Kind::name).join(", ");
                format!("SPIRA_UPGRADES entry {entry:?} names a kind that is not one of {kinds}")
            })?;
            on.insert((repo.to_string(), kind));
        }
        Ok(Config { on })
    }
}

/// The job open for a repository and kind, and when the next is due once it is not.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Upgrade {
    pub job: String,
    pub due_ms: u64,
}

pub fn key(repo: &str, kind: Kind) -> String {
    format!("{repo}\t{}", kind.name())
}

pub fn asking(upgrades: &BTreeMap<String, Upgrade>) -> String {
    let ids: Vec<&str> = upgrades
        .values()
        .map(|u| u.job.as_str())
        .filter(|j| !j.is_empty())
        .collect();
    if ids.is_empty() {
        super::NO_JOBS.to_string()
    } else {
        ids.join(",")
    }
}

pub(crate) fn body(repo: &str, kind: Kind, declared: &str) -> String {
    let what = kind.title().trim_start_matches("upgrade the ");
    let command = kind.command(declared);
    match kind {
        Kind::Nix => format!(
            "Weekly upgrade of {repo}'s {what}.\n\n## Build\n\nFirst, in {repo}'s flake.nix, make every input pinned to a commit hash follow its channel or default branch instead (nixpkgs follows nixpkgs-unstable; another input, such as github:oxalica/rust-overlay, follows its default branch), so `{command}` has something to move; flake.lock holds the revision. An input pinned to a release tag stays as it is. Then run `{command}` in {repo}, run the tests and land the change if they pass. If nix is not on your PATH it is in /nix/var/nix/profiles/default/bin. The tests judge it: do not look up versions or treat any tool differently.\n"
        ),
        Kind::Rust => format!(
            "Weekly upgrade of {repo}'s {what}.\n\n## Build\n\nRun `{command}` in {repo} and nothing else, then run the tests and land the change if they pass. The tests judge it, and the fix-ups the update needs to pass them ride this item (a deprecation, a lint, a changed call); only an API change that needs a redesign is left for later, with that crate held at its old version by `cargo update --precise`: do not look up versions or treat any tool differently.\n"
        ),
        Kind::Packages => format!(
            "Weekly upgrade of {repo}'s Node and Python {what}.\n\n## Build\n\nRun `{command}` in {repo} and nothing else, then run the tests and land the change if they pass. The tests judge it, and the fix-ups the update needs to pass them ride this item (a deprecation, a lint, a changed call); only an API change that needs a redesign is left for later, with that package held at its old version: do not look up versions or treat any tool differently.\n"
        ),
    }
}

pub fn filing(repo: &str, kind: Kind, declared: &str) -> Effect {
    let bump = Bump {
        key: key(repo, kind),
        repo: repo.into(),
        persona: PERSONA.into(),
        title: kind.title().into(),
        body: body(repo, kind, declared),
        kind: kind.name().into(),
    };
    Effect::Request(Request {
        name: FILE_BUMP.into(),
        key: format!("{NAME}:upgrade:{repo}:{}", kind.name()),
        input: serde_json::to_string(&bump).unwrap_or_default(),
        deadline_ms: FILE_DEADLINE_MS,
    })
}

/// The answer of a Nix check: a job is filed when inputs would move, and none for a week when
/// they are current; any other answer leaves the repository due, to be checked at the next wake.
pub fn checked(carry: &Carry, repo: &str, answer: &str, now_ms: u64) -> (Carry, Vec<Effect>, Option<u64>) {
    let mut next = carry.clone();
    match answer.trim() {
        MOVES => (next, vec![filing(repo, Kind::Nix, "")], None),
        CURRENT => {
            let due = now_ms + WEEK_MS;
            next.upgrades.entry(key(repo, Kind::Nix)).or_default().due_ms = due;
            let line = super::request(
                super::LOG,
                format!("{NAME}:nix_current:{repo}:{now_ms}"),
                format!("{}: {repo}: Nix inputs current, no upgrade job this week", super::COMPONENT),
                super::ACT_DEADLINE_MS,
            );
            (next, vec![line], Some(due))
        }
        _ => (next, vec![], None),
    }
}

/// Settles the jobs the carry holds from their rows (a landing, or a job closed as done or superseded,
/// sets the next deadline a week out; a drop sets none), then files the job of each switched-on, registered repository and kind
/// that has none open and whose deadline has come; a `packages` repository that declares no command
/// is named in the log instead. Returns the carry, the filings and when the
/// earliest pending deadline falls.
pub fn turn(
    carry: &Carry,
    config: &Config,
    snap: &Snapshot,
    live: &[Live],
    jobs: &[Live],
    now_ms: u64,
) -> (Carry, Vec<Effect>, Option<u64>) {
    let mut next = carry.clone();
    for u in next.upgrades.values_mut().filter(|u| !u.job.is_empty()) {
        match jobs.iter().find(|j| j.bead_id == u.job).map(|j| j.state.as_str()) {
            Some("LANDED" | "SUPERSEDED" | "DONE") => {
                u.job.clear();
                u.due_ms = now_ms + WEEK_MS;
            }
            Some("DROPPED") => u.job.clear(),
            _ => {}
        }
    }
    let mut filings = vec![];
    let mut due = None;
    for (repo, kind) in &config.on {
        let Some(registered) = snap.repos.iter().find(|r| &r.name == repo) else {
            continue;
        };
        let k = key(repo, *kind);
        let held = next.upgrades.get(&k).cloned();
        if held.as_ref().is_some_and(|u| !u.job.is_empty()) {
            continue;
        }
        let open_unrecorded = live.iter().any(|b| {
            b.repo.as_deref() == Some(repo.as_str())
                && b.title.as_deref() == Some(kind.title())
                && !super::is_terminal_state(&b.state)
        });
        let at = held.map_or(0, |u| u.due_ms);
        if at > now_ms {
            due = due.into_iter().chain([at]).min();
        } else if !open_unrecorded {
            filings.push(match kind {
                Kind::Nix => Effect::Probe(Request {
                    name: NIX_CHECK.into(),
                    key: format!("{NAME}:nix_check:{repo}"),
                    input: repo.clone(),
                    deadline_ms: NIX_CHECK_DEADLINE_MS,
                }),
                Kind::Rust => filing(repo, *kind, ""),
                Kind::Packages => match &registered.packages {
                    Some(command) => filing(repo, *kind, command),
                    None => super::request(
                        super::LOG,
                        format!("{NAME}:no_command:{repo}:{now_ms}"),
                        format!(
                            "{}: {repo}: no {kind} job: no update command ({DECLARATION} declares no `{kind}`)",
                            super::COMPONENT,
                            kind = kind.name()
                        ),
                        super::ACT_DEADLINE_MS,
                    ),
                },
            });
        }
    }
    next.asking = asking(&next.upgrades);
    (next, filings, due)
}
