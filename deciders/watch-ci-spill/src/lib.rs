//! CI SPILL: a `provision` step in a repository's workflows, at its landing ref, whose `spill:` is
//! not `ec2-only`, or a repository with no landing ref, held on `watch/ci-spill-guard/<repo>`. The
//! refs and workflows arrive as the answer of `watch.ci_spill.observe`, which `worker-git` runs.

use std::collections::BTreeMap;

use conditions::{asked_with, resend, Change, Standing, Watching};
use decider::{Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Row, Values, Watch, PUBLISH};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "watch.ci_spill";
pub const OBSERVE: &str = "watch.ci_spill.observe";
/// The row's topic name.
pub const ROW: &str = "ci-spill-guard";
pub const CADENCE_MS: u64 = 900_000;
const OBSERVE_DEADLINE_MS: u64 = 30_000;
const NOREF: &str = "noref";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repo {
    pub name: String,
    #[serde(rename = "ref")]
    pub ref_: Option<String>,
    pub sha: Option<String>,
    /// `(path, text)` of each workflow; only when `sha` differs from the carried one.
    pub workflows: Option<Vec<(String, String)>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub repos: Vec<Repo>,
}

/// `seen` maps a repo to the sha its workflows were last read at.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub seen: BTreeMap<String, String>,
    pub watch: Watching,
}

/// One line's indentation: its leading spaces, as the awk's `ind()`.
fn ind(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

/// `/^[ ]*-[ ]/`: a list item.
fn is_item(line: &str) -> bool {
    line.trim_start_matches(' ').starts_with("- ")
}

/// `/uses:[ ]*[^ #]*\/provision@/`: some `uses:` whose value, up to a space or `#`, names a
/// `provision` action at a ref.
fn uses_provision(line: &str) -> bool {
    line.match_indices("uses:").any(|(i, _)| {
        let rest = line[i + 5..].trim_start_matches(' ');
        rest.split([' ', '#'])
            .next()
            .is_some_and(|v| v.contains("/provision@"))
    })
}

/// The value of a `spill:` line as the awk cleans it: the key, a trailing comment and one quote
/// at either end removed.
fn spill_value(line: &str) -> String {
    let v = line
        .trim_start_matches(' ')
        .trim_start_matches("spill:")
        .trim_start_matches(' ');
    // `sub(/[ ]+#.*$/, "")`: from the spaces before the first `#` that follows a space.
    let v = match v.match_indices(" #").next() {
        Some((i, _)) => v[..i].trim_end_matches(' '),
        None => v,
    };
    let v = v.strip_prefix(['"', '\'']).unwrap_or(v);
    v.strip_suffix(['"', '\'']).unwrap_or(v).to_string()
}

/// The awk of `_csg_file` as Rust: a `uses: …/provision@…` step whose `spill:` is absent or not
/// `ec2-only`, one finding per step, each `<path>:<line>: …` as the awk printed it.
pub fn violations(path: &str, text: &str) -> Vec<String> {
    #[derive(Default)]
    struct Step {
        line: usize,
        indent: usize,
        spill: Option<(usize, String)>,
    }
    fn flush(step: &mut Option<Step>, path: &str, out: &mut Vec<String>) {
        match step.take() {
            Some(Step {
                line, spill: None, ..
            }) => out.push(format!(
                "{path}:{line}: provision has no spill: input; override: spill: ec2-only"
            )),
            Some(Step {
                spill: Some((at, v)),
                ..
            }) if v != "ec2-only" => out.push(format!(
                "{path}:{at}: provision spill: {v}; override: spill: ec2-only"
            )),
            _ => {}
        }
    }
    let (mut out, mut step, mut cur) = (vec![], None::<Step>, 0);
    for (i, line) in text.lines().enumerate() {
        let n = i + 1;
        if is_item(line) && step.as_ref().is_some_and(|s| ind(line) <= s.indent) {
            flush(&mut step, path, &mut out);
        }
        if is_item(line) {
            cur = ind(line);
        }
        if line.chars().next().is_some_and(|c| c != ' ' && c != '#') {
            flush(&mut step, path, &mut out);
        }
        if uses_provision(line) {
            flush(&mut step, path, &mut out);
            step = Some(Step {
                line: n,
                indent: cur,
                spill: None,
            });
            continue;
        }
        if let Some(s) = step.as_mut() {
            if line.trim_start_matches(' ').starts_with("spill:") {
                s.spill = Some((n, spill_value(line)));
            }
        }
    }
    flush(&mut step, path, &mut out);
    out
}

fn noref_line(repo: &str) -> String {
    format!("CI SPILL: {repo} has no resolvable landing ref; its workflows are unchecked")
}

fn violation_line(violation: &str, ref_: &str) -> String {
    format!("CI SPILL: law-buy-capacity-rather-than-wait: {violation} (at {ref_})")
}

/// What the topics hold after a snapshot. Workflows are read only when a repo's sha moved, so a
/// repo not read this time keeps what it held.
pub fn standing(watch: &Watching, snap: &Snapshot) -> Vec<Standing> {
    let mut held = vec![];
    // Conditions counted past the byte bound across repos may be any unread repo's.
    if snap.repos.iter().any(|r| r.ref_.is_some() && r.workflows.is_none()) {
        held.extend(
            watch
                .held
                .iter()
                .filter(|h| h.subject == "all" && conditions::counted(h).is_some())
                .cloned(),
        );
    }
    for repo in &snap.repos {
        let violations_held = || {
            watch
                .held
                .iter()
                .filter(|h| h.subject == repo.name && h.id != NOREF)
                .cloned()
        };
        let Some(ref_) = &repo.ref_ else {
            held.push(watch.kept(NOREF, &repo.name, || noref_line(&repo.name)));
            held.extend(violations_held());
            continue;
        };
        match &repo.workflows {
            Some(workflows) => {
                let found = workflows
                    .iter()
                    .flat_map(|(path, text)| violations(&format!("{}:{path}", repo.name), text));
                held.extend(found.map(|v| watch.kept(&v, &repo.name, || violation_line(&v, ref_))));
            }
            None => held.extend(violations_held()),
        }
    }
    held
}

/// `carry` with each read repo's sha taken into `seen`. A repo whose workflows were not read keeps
/// its old `seen`.
pub fn with_seen(carry: &Carry, snap: &Snapshot) -> Carry {
    let mut next = carry.clone();
    for repo in &snap.repos {
        if repo.ref_.is_some() && repo.workflows.is_some() {
            if let Some(sha) = &repo.sha {
                next.seen.insert(repo.name.clone(), sha.clone());
            }
        }
    }
    next
}

/// The turn on an answered observe: the carry and the change that takes the broker to what holds.
pub fn pass(carry: &Carry, snap: &Snapshot, now_ms: u64) -> (Carry, Option<Change>) {
    let mut next = with_seen(carry, snap);
    let change = next.watch.pass(ROW, standing(&carry.watch, snap), now_ms);
    next.watch.seeded |= snap.repos.iter().all(|r| r.ref_.is_none() || r.workflows.is_some());
    (next, change)
}

/// What the observe is asked: the shas seen, which count only once every repo has been read, and
/// what the row last published.
fn asked(carry: &Carry) -> String {
    let seen = if carry.watch.seeded { carry.seen.clone() } else { BTreeMap::new() };
    if carry.watch.published.is_empty() {
        serde_json::to_string(&seen).unwrap_or_default()
    } else {
        asked_with(serde_json::json!({ "seen": seen }), ROW, &carry.watch.published)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

impl Decide {
    fn lost_publish(asked: &Asked, carry: &Carry) -> Option<Change> {
        let lost: Change = serde_json::from_str(&asked.input).ok()?;
        resend(&lost, &carry.watch.published)
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = ();

    const ROWS: &'static [Row] = &[Row::Map("seen"), Row::Field("watch")];
    const WATCHES: &'static [Watch] = &[Watch::RepoMap];
    const TOPICS: &'static [&'static str] = &["ref/@land"];

    fn min_gap_ms(_: &()) -> u64 {
        CADENCE_MS
    }

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, ()>) -> Decision<Carry> {
        let carried = input.carried;
        let (carry, effects, next_wake_ms) = match input.event {
            Event::Woke => (
                carried.clone(),
                vec![Effect::Probe(Request {
                    name: OBSERVE.into(),
                    key: OBSERVE.into(),
                    input: asked(carried),
                    deadline_ms: OBSERVE_DEADLINE_MS,
                })],
                Some(input.now_ms + CADENCE_MS),
            ),
            Event::Answered {
                asked: Asked { name, .. },
                outcome: Outcome::Succeeded(body),
            } if name == OBSERVE => match serde_json::from_str::<Snapshot>(body) {
                Ok(snap) => {
                    let (carry, change) = pass(carried, &snap, input.now_ms);
                    (carry, change.map(Effect::Publish).into_iter().collect(), None)
                }
                Err(_) => (carried.clone(), vec![], None),
            },
            Event::Answered {
                asked,
                outcome: Outcome::TimedOut { lost_at_restart: true },
            } if asked.name == PUBLISH => (
                carried.clone(),
                Decide::lost_publish(asked, carried).map(Effect::Publish).into_iter().collect(),
                None,
            ),
            Event::Answered { .. } | Event::Heard { .. } => (carried.clone(), vec![], None),
        };
        Decision {
            effects,
            carry,
            next_wake_ms,
        }
    }
}

#[cfg(test)]
mod tests;
