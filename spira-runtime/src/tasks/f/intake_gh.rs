//! `intake.gh`: GitHub issues become work beads or untrusted records. Replaces
//! `spira-gh-intake-prod` (ExecStartPre `world guard`; ExecStart `bin/gh-intake`). Pattern P1.
//! Contract: `wiki/projects/spira/designs/tasks/intake-gh.md`. The rules are `gh_intake::logic`'s,
//! its text builders called as a library; GitHub, the store and the operator mail are reached
//! through `gh_intake::real` from the runners below.
//!
//! # Tick
//!
//! Single-flight; it has no period. An issue delivery for a repository it reads wakes it, as does a
//! change under `planning/` or `lifecycle/`, and so does a due the pass armed: the reset a
//! rate-limited answer names, the 3 h deferral alarm, a read a failed call or the lookup cap left
//! undone, and a refused or failed filing (`RETRY_MS` on). A run woken by a store change alone
//! is `offline`: it reads no list and asks GitHub only for a reopened issue whose beads are all
//! terminal. While the
//! world is halted the snapshot carries `halted` and `decide` returns no effects (a per-task read
//! standing in for the S14 halt gate).
//!
//! # Observe
//!
//! `intake.gh.observe` returns a [`Snapshot`]: the targets (`SPIRA_GH_INTAKE_REPO` plus every
//! registered repo with a forge remote, its slug from the `spira-config` registry), the store's
//! ingested refs (the `content` verb under S7), every open-issue page (at most 20, 30 s timeout,
//! asked with the ETag of that URL's last 200; a 304 is decided as the body kept beside it, on disk under the run
//! dir so a restart sends it too, and every answer is counted on `spira_gh_api_calls` as `intake.gh`),
//! and the trust answers GitHub gave inside the probe (`spira:accept` actor, org membership,
//! collaborator permission, the hidden-membership 404), so `decide` makes no calls. For a reopened
//! issue it also reads the lifecycle row (`show`) of each bead carrying the ref and, once all are
//! terminal, the issue's events, the reopen actor's access and the comments since the close. For
//! each carried-open number a good read lacks (at most 30 a probe, none started 45 s after the
//! first) it reads the issue, its events and the closing commit's pull requests; none of these is
//! made while the open set holds.
//!
//! # Decide
//!
//! `decide(carry, snap) -> (carry', acts)`, lifted from `logic::run`/`ingest_repo` with every rule
//! verbatim: refuse a zero-bead store; refuse an empty or unresolvable bead repo; the first read of a
//! slug (one with no carried `seen`) obeys the bead repo's `existing-issues` choice: `from-now`
//! records its open issues as seen and files nothing; `file` triages them that same pass, and the
//! probe asks about them as it does about new ones; with no choice nothing of the slug is carried,
//! and it waits for the operator, which fails nothing. A ref already tracked gets a note; trusted
//! authors or `spira:accept` from someone with access become work; everything
//! else gets an untrusted record; one digest mail per slug; a rate-limit deferral alarms after
//! 3 h. A reopened issue is examined even when seen: while `reopen_verdict` says tracked it draws
//! nothing (an unseen one its note), and once every bead is terminal and the reopen is newer than
//! each, the reopen actor's access decides between a `file_work` naming those beads and an
//! untrusted record. A number joins `seen` once its filing shows in the store; until then it waits in `filing`
//! and is asked for again each run it stays open, with no second digest.
//! A number whose untrusted record shows also joins `untrusted`; while it carries `spira:accept`
//! it is looked up, asked about and decided again, until promoted. Unlabelled, it costs nothing.
//! A reopen's untrusted record does not join: the reopen actor decides, and a label carries no
//! date to show it answers that reopen. A hidden accept actor is told once per issue (`warned`).
//! A slug carrying no `untrusted` set has each seen issue's record looked up once, to build it.
//! Beside that, each good read moves the slug's `open` set to its page: a number entering it is
//! `OPEN` or `REOPENED`, one leaving it `CLOSED` once the probe answers for it (until then it
//! stays), or silently dropped when GitHub no longer has it. A slug's first read publishes
//! nothing.
//! Carried state is `intake.gh.state { seen, filing, digested, refused, last_ok_hour, open,
//! untrusted, warned }`. Fixtures port
//! `gh-intake/src/tests.rs` (13 cases) and `spira/test-gh-intake.sh`.
//!
//! # Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `intake.gh.observe` (probe) | forge | 120 s | tick id | a run with no App token |
//! | `intake.gh.file_work` | store | 120 s | `github:<slug>#<n>`, `…@<newest earlier bead>` for a reopen | fails on a ref already in the store (for a reopen, one holding a bead the filing does not name) or any other error; the content door's refusal succeeds, answering `{"refused": …}` |
//! | `intake.gh.file_untrusted` | store | 120 s | `github-untrusted:<slug>#<n>` | as `file_work`, for an existing untrusted ref |
//! | `intake.gh.note_seen` | store | 30 s | `<bead-id>/<ref>` | nothing |
//! | `intake.gh.close_promoted` | store | 30 s | `<untrusted-id>` | a non-open bead; closes through `lifecycle_row::close` |
//! | `intake.gh.digest` | store (operator mail) | 30 s | `<slug>/<sorted new numbers>` | an empty list |
//! | `intake.gh.unverifiable` | store (operator mail) | 30 s | `<slug>/<login>` | a repeat login in one pass |
//! | `intake.gh.publish` | host (broker) | 30 s | `intake.gh:publish:<now>:<hash of input>` | an unreadable input |
//!
//! The post-check (`work bead(s) carry no <scope> label`) is the next tick's observe.
//!
//! # Topics
//!
//! A refusal is true again every tick, so it is a condition, retained
//! on `watch/intake.gh/<repo>` for a bead repo that does not resolve (`<repo>` is the slug when
//! the bead repo is empty) and on
//! `watch/intake.gh/all` for the rate limit and the unclaimable beads. A slug waiting on its
//! `existing-issues` choice is held on `watch/intake.gh/<bead repo>`, naming the command that
//! records it. A filing the door refused, and a `file_work` that failed, is held there too, naming
//! each such ref and the first text, a door refusal's in preference, from the next pass until the
//! store shows the ref or the issue is no longer open.
//!
//! Each issue's transition is retained on `issue/<bead repo>/<number>` as `{state, reason,
//! commit, pr, at}`, published as the resident `intake.gh`, whoever filed the issue. A large set
//! of transitions goes as several effects; one lost with a stopping process is asked for again.
//!
//! # Silence
//!
//! An idle tick (no new issues, every number seen, the open set unchanged) emits only the probe,
//! and no `intake.gh.state` when the `seen`, `filing`, `digested`, `open`, `untrusted` and
//! `warned` sets and `last_ok`
//! (carried at hour granularity) are unchanged.
//!
//! # Replaces
//!
//! `spira-gh-intake-prod.service` and `.timer` and their `world guard`; per tick `broker token`,
//! `bdq list/create/note`, `git remote` ×2 per repo, `mail send operator` and the `spira-lc`
//! close. Pinned config: [`KEYS`]. The closeout half is `intake.gh_closeout`.
//!
//! # Reverse
//!
//! Release rollback restores the unit and timer; short of that, Observe mode shadows every write.
//! The carried seen set is a superset of the old seen file, so seeding the file from it goes back.

use std::collections::BTreeMap;

use gh_intake::logic as gh;
use gh_intake::ports::ExistingIssues;
use runtime::engine::{STORE_KEYS_OVERFLOW, STORE_KEY_PREFIX};
use runtime::event::*;
use serde::{Deserialize, Serialize};

use super::{commands, Cycle, Transition};
use crate::held_inputs::{held_registry, stamp};
use crate::resident_topics::Topics;
use crate::tasks::a::kit;
use crate::watch_topics::{self, Standing, Watched};
use crate::watchers::{answered_spec, carried, lost_at_restart, WATCH_PUBLISH};
use crate::Effects;

pub const NAME: &str = "intake.gh";
pub const STREAM: &str = "task.intake.gh";
pub const TICK: EventKindTag = "intake.gh.tick";
pub const STATE: EventKindTag = "intake.gh.state";

pub const OBSERVE: &str = "intake.gh.observe";
pub const FILE_WORK: &str = "intake.gh.file_work";
pub const FILE_UNTRUSTED: &str = "intake.gh.file_untrusted";
pub const NOTE_SEEN: &str = "intake.gh.note_seen";
pub const CLOSE_PROMOTED: &str = "intake.gh.close_promoted";
pub const DIGEST: &str = "intake.gh.digest";
pub const UNVERIFIABLE: &str = "intake.gh.unverifiable";
pub const EFFECTS: &[&str] = &[
    OBSERVE,
    FILE_WORK,
    FILE_UNTRUSTED,
    NOTE_SEEN,
    CLOSE_PROMOTED,
    DIGEST,
    UNVERIFIABLE,
    PUBLISH,
    WATCH_PUBLISH,
];

pub const PUBLISH: &str = "intake.gh.publish";

pub const RETRY_MS: u64 = 60_000;
/// No floor between runs a wake brings: an issue is an item as soon as its delivery arrives.
pub const WAKE_GAP_MS: u64 = 0;
pub const KEYS: &[&str] = &[
    "SPIRA_GH_INTAKE_REPO",
    "SPIRA_GH_INTAKE_BEAD_REPO",
    "SPIRA_GH_INTAKE_PRIORITY",
    "SPIRA_GH_INTAKE_API",
    "SPIRA_SCOPE_LABEL",
    "SPIRA_SKULD_LABEL",
    "SPIRA_MAIL_BIN",
];

/// The departed issues one probe asks about: a mass close must not run the probe past its
/// deadline, which would leave the carry, and so all of intake, where it was.
const CLOSED_LOOKUPS: usize = 30;
/// And the time after its first, past which one probe starts no further departed issue.
const CLOSED_LOOKUP_SECS: u64 = 45;
const CALL_TIMEOUT_S: u64 = 5;
const OBSERVE_DEADLINE_MS: u64 = 120_000;
const STORE_DEADLINE_MS: u64 = 120_000;
const NOTE_DEADLINE_MS: u64 = 30_000;
const SHAPE: kit::Shape = kit::Shape {
    name: NAME,
    stream: STREAM,
    tick: TICK,
    state: STATE,
    observe: OBSERVE,
    observe_deadline_ms: OBSERVE_DEADLINE_MS,
};
const CYCLE: Cycle = Cycle {
    stream: STREAM,
    tick: TICK,
    observe: OBSERVE,
    deadline_ms: OBSERVE_DEADLINE_MS,
};
const HOUR_S: u64 = 3_600;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub slug: String,
    pub bead_repo: String,
    pub root_ok: bool,
    /// The bead repo's `existing-issues` choice, which only a slug's first read obeys.
    #[serde(default)]
    pub existing_issues: Option<ExistingIssues>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownRef {
    pub id: String,
    pub ext_ref: String,
    pub labels: Vec<String>,
    /// The lifecycle row's state and last write, read only for a reopened issue's work beads;
    /// empty is no state, which is never terminal.
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub updated_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GhIssue {
    pub number: u64,
    pub title: String,
    pub body: String,
    pub author: String,
    pub is_pr: bool,
    #[serde(default)]
    pub reopened: bool,
}

/// What GitHub says of a reopened issue whose work beads have all settled: the last reopen, who
/// did it and whether they may file work, and the comments since the close before it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reopened {
    pub slug: String,
    pub number: u64,
    pub at: u64,
    pub at_text: String,
    pub actor: String,
    pub has_access: bool,
    pub hidden: bool,
    /// (login, time, text)
    pub comments: Vec<(String, String, String)>,
}

/// One slug's issue pages as the probe read them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Pages {
    Issues(Vec<GhIssue>),
    RateLimited { reset: u64 },
    Error(String),
}

/// GitHub's trust answer for one issue, settled inside the probe. `actor` is the login that
/// applied `spira:accept`; `None` with `has_access` is a trusted author.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Accept {
    pub slug: String,
    pub number: u64,
    pub actor: Option<String>,
    pub has_access: bool,
    pub hidden: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub halted: bool,
    pub targets: Vec<Target>,
    pub store: Vec<KnownRef>,
    pub now: u64,
    pub pages: BTreeMap<String, Pages>,
    pub accept: Vec<Accept>,
    /// (slug, login, hidden) for each contributor whose membership GitHub hides.
    pub contributor_hidden: Vec<(String, String, bool)>,
    #[serde(default)]
    pub reopens: Vec<Reopened>,
    /// Carried-open numbers this read's pages lack, as far as GitHub answered for them.
    #[serde(default)]
    pub closed: Vec<Closed>,
    /// Read from the store and the held pages: no list, trust or closed read.
    #[serde(default)]
    pub offline: bool,
}

/// An issue that left the open list: how it closed, or `gone` when GitHub no longer has it
/// under that number (deleted or transferred).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Closed {
    pub slug: String,
    pub number: u64,
    pub reason: String,
    pub commit: String,
    pub pr: Option<u64>,
    pub at: u64,
    #[serde(default)]
    pub gone: bool,
}

/// `intake.gh.state`: per slug, `seen` holds the numbers settled (the first read's baseline, a
/// tracked ref, a filing the store shows; a reopen re-examines one), `filing` those asked for whose ref the store has
/// not shown, and `digested` those of `filing` whose digest has been asked for; and the last
/// good fetch, by hour; and in `refused`, by ref, the work filings last answered with a failure.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub seen: BTreeMap<String, Vec<u64>>,
    pub filing: BTreeMap<String, Vec<u64>>,
    pub digested: BTreeMap<String, Vec<u64>>,
    pub refused: BTreeMap<String, Refusal>,
    pub last_ok_hour: Option<u64>,
    pub watch: Watched,
    /// Per slug, the open issue numbers of the last good page read.
    #[serde(default)]
    pub open: BTreeMap<String, Vec<u64>>,
    /// Per slug, the seen numbers recorded as untrusted and not promoted. A slug with no entry
    /// has not had its seen numbers looked up for a record.
    pub untrusted: BTreeMap<String, Vec<u64>>,
    /// Per slug, each number and hidden accept actor the operator has been told of.
    pub warned: BTreeMap<String, Vec<(u64, String)>>,
    /// The due a pass armed, ms; an offline pass keeps it because any tick clears the engine's.
    pub look_at: Option<u64>,
}

/// Why a ref's work filing failed, as first heard, `at` ms.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    pub bead_repo: String,
    pub why: String,
    pub at: u64,
    /// The content door refused it, so `why` names the exit.
    #[serde(default)]
    pub door: bool,
}

/// One issue's life at intake.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum IssueState {
    Unseen,
    SeenBaseline,
    WorkFiled,
    UntrustedRecorded,
    Promoted,
}

pub const TRANSITIONS: &[Transition<IssueState>] = &[
    Transition {
        from: IssueState::Unseen,
        on: "baseline",
        to: IssueState::SeenBaseline,
        effects: &[],
    },
    Transition {
        from: IssueState::Unseen,
        on: "trusted",
        to: IssueState::WorkFiled,
        effects: &[FILE_WORK],
    },
    Transition {
        from: IssueState::Unseen,
        on: "untrusted",
        to: IssueState::UntrustedRecorded,
        effects: &[FILE_UNTRUSTED, DIGEST],
    },
    Transition {
        from: IssueState::UntrustedRecorded,
        on: "accepted",
        to: IssueState::Promoted,
        effects: &[FILE_WORK, CLOSE_PROMOTED],
    },
];

/// The issue's next state on `on`, or a refusal naming the state it is in.
pub fn step(from: IssueState, on: &str) -> Result<IssueState, String> {
    TRANSITIONS
        .iter()
        .find(|t| t.from == from && t.on == on)
        .map(|t| t.to)
        .ok_or_else(|| format!("{NAME}: an issue in {from:?} has no transition on {on}"))
}

/// A bead `file_work` or `file_untrusted` writes. The labels and priority are the runner's,
/// from the pinned config: `gh::work_labels` at the configured priority for
/// work, `gh-untrusted` at 4 for an untrusted record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filing {
    pub title: String,
    pub ext_ref: String,
    pub bead_repo: String,
    pub body: String,
    /// The settled beads a reopened issue's filing succeeds; empty for a first filing.
    #[serde(default)]
    pub reopen_of: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub id: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Close {
    pub id: String,
    pub reason: String,
}

/// One slug's new untrusted issues: (number, login, title, body).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Digest {
    pub slug: String,
    pub items: Vec<(u64, String, String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unverifiable {
    pub slug: String,
    pub login: String,
}

fn act<T: Serialize>(name: &str, key: String, body: &T, deadline_ms: u64) -> EffectSpec {
    EffectSpec::keyed(
        name,
        key,
        serde_json::to_string(body).unwrap_or_default(),
        deadline_ms,
    )
}

fn refusal(msg: &str) -> String {
    format!("gh-intake: {msg}")
}

fn find<'a>(store: &'a [KnownRef], ext_ref: &str) -> Option<&'a KnownRef> {
    store.iter().find(|k| k.ext_ref == ext_ref)
}

/// The pure decision over one snapshot: the next carry and the acts, each an effect spec.
///
/// `logic::ingest_repo`'s rules, in its order, over answers the probe already has. Two
/// differences, both forced by the seen file becoming carried state: the first read of a slug
/// is the read with no carried set (the old file's absence), so it baselines even when the
/// store already holds refs for it; and a settled number joins the set, so a tracked ref is
/// noted once, not every tick. An effect's outcome settles nothing: only the store's ref does.
pub fn decide(carry: &Carry, snap: &Snapshot) -> (Carry, Vec<EffectSpec>, Option<String>) {
    let mut next = carry.clone();
    let mut acts = vec![];
    let mut refused = None;
    if snap.halted || snap.targets.is_empty() {
        return (next, acts, refused);
    }
    if let Some(t) = snap.targets.iter().find(|t| !t.root_ok) {
        let msg = if t.bead_repo.is_empty() {
            gh::empty_bead_repo(&t.slug)
        } else {
            format!("repo:{r} does not resolve to a checkout through $SPIRA_REPO_MAP — every ingested bead would be parked on first claim; add {r} to that map, or set SPIRA_GH_INTAKE_BEAD_REPO to a name that resolves", r = t.bead_repo)
        };
        return (next, vec![], Some(refusal(&msg)));
    }
    let work: Vec<KnownRef> = snap
        .store
        .iter()
        .filter(|k| k.ext_ref.starts_with("github:"))
        .cloned()
        .collect();
    let untrusted: Vec<KnownRef> = snap
        .store
        .iter()
        .filter(|k| k.ext_ref.starts_with("github-untrusted:"))
        .cloned()
        .collect();
    next.refused
        .retain(|r, _| snap.targets.iter().any(|t| is_ref_of(r, &t.slug)));
    let mut changed = Topics::new();
    for t in &snap.targets {
        let issues = match snap.pages.get(&t.slug) {
            Some(Pages::Issues(list)) => list,
            Some(Pages::RateLimited { reset }) => {
                let last = carry.last_ok_hour.map(|h| h * HOUR_S);
                match last {
                    None => next.last_ok_hour = Some(snap.now / HOUR_S),
                    Some(last)
                        if snap.now.saturating_sub(last) > gh::RATE_LIMIT_ALARM_SECS as u64 =>
                    {
                        let reset = if *reset == 0 {
                            "unknown".to_string()
                        } else {
                            format!("{reset} (epoch seconds)")
                        };
                        refused = Some(refusal(&format!("GitHub's API rate limit has refused every poll since the last success at {last} (epoch seconds), {}s ago — reset {reset}", snap.now - last)));
                    }
                    Some(_) => {}
                }
                break;
            }
            Some(Pages::Error(_)) | None => continue,
        };
        if !snap.offline {
            next.last_ok_hour = Some(snap.now / HOUR_S);
        }
        let mut open: Vec<&GhIssue> = issues.iter().filter(|i| !i.is_pr).collect();
        open.sort_by_key(|i| i.number);
        let carried_seen = next.seen.get(&t.slug).cloned();
        // Held for the operator's choice (`standing` says so): nothing of the slug is carried.
        if carried_seen.is_none() && (t.existing_issues.is_none() || snap.offline) {
            continue;
        }
        if !snap.offline {
            follow_open(t, &open, snap, &mut next.open, &mut changed);
        }
        let skip = match (carried_seen, t.existing_issues) {
            (Some(skip), _) => skip,
            (None, Some(ExistingIssues::File)) => vec![],
            (None, _) => {
                next.seen
                    .insert(t.slug.clone(), open.iter().map(|i| i.number).collect());
                next.untrusted.insert(t.slug.clone(), vec![]);
                continue;
            }
        };
        let carried_records = next.untrusted.remove(&t.slug);
        let backfill = carried_records.is_none();
        let mut recorded = carried_records.unwrap_or_default();
        if backfill {
            let holds = |store: &[KnownRef], prefix: &str, n: u64| {
                find(store, &format!("{prefix}:{}#{n}", t.slug)).is_some()
            };
            recorded.extend(open.iter().map(|i| i.number).filter(|n| {
                skip.contains(n)
                    && holds(&untrusted, "github-untrusted", *n)
                    && !holds(&work, "github", *n)
            }));
        }
        let mut warned = next.warned.remove(&t.slug).unwrap_or_default();
        let mut handled = skip.clone();
        // Both rebuilt from this page, so a number no longer open drops out.
        let asked = next.filing.remove(&t.slug).unwrap_or_default();
        let told = next.digested.remove(&t.slug).unwrap_or_default();
        let mut filing = vec![];
        let mut digested = vec![];
        let mut unfiled = vec![];
        let mut new_untrusted = vec![];
        let mut unverifiable: Vec<String> = vec![];
        let mut note_unverifiable = |login: &str, acts: &mut Vec<EffectSpec>| {
            if !unverifiable.iter().any(|l| l == login) {
                unverifiable.push(login.to_string());
                acts.push(act(
                    UNVERIFIABLE,
                    format!("{}/{login}", t.slug),
                    &Unverifiable {
                        slug: t.slug.clone(),
                        login: login.into(),
                    },
                    NOTE_DEADLINE_MS,
                ));
            }
        };
        // The probe answers for a recorded number only while it carries the accept label. A set
        // built this pass is not yet answered for.
        let reconsider = |n: u64| {
            !backfill
                && recorded.contains(&n)
                && snap
                    .accept
                    .iter()
                    .any(|a| a.slug == t.slug && a.number == n)
        };
        let again: Vec<u64> = open
            .iter()
            .map(|i| i.number)
            .filter(|n| reconsider(*n))
            .collect();
        for issue in open
            .into_iter()
            .filter(|i| i.reopened || !skip.contains(&i.number) || again.contains(&i.number))
        {
            let baseline = skip.contains(&issue.number) && !again.contains(&issue.number);
            let retry = asked.contains(&issue.number);
            let ext_ref = format!("github:{}#{}", t.slug, issue.number);
            let uref = format!("github-untrusted:{}#{}", t.slug, issue.number);
            let beads: Vec<&KnownRef> = work.iter().filter(|k| k.ext_ref == ext_ref).collect();
            let mut refile = None;
            let tracked = if issue.reopened && !beads.is_empty() {
                let reopen = snap
                    .reopens
                    .iter()
                    .find(|r| r.slug == t.slug && r.number == issue.number);
                let facts: Vec<gh::BeadFact> = beads
                    .iter()
                    .map(|k| (k.id.clone(), k.state.clone(), k.updated_at))
                    .collect();
                if reopen.is_none() && gh::in_flight(&facts).is_none() {
                    // GitHub did not answer for this reopen: its carry stands until it does.
                    if retry {
                        filing.push(issue.number);
                    }
                    if told.contains(&issue.number) {
                        digested.push(issue.number);
                    }
                    unfiled.extend([ext_ref, uref]);
                    continue;
                }
                match gh::reopen_verdict(&facts, reopen.map(|r| r.at)) {
                    gh::Reopen::Tracked { id } => Some(id),
                    gh::Reopen::Refile { earlier } => {
                        refile = reopen.map(|r| (r, earlier));
                        None
                    }
                }
            } else if baseline {
                // A record closed through the backfill is first met again here.
                if beads.is_empty()
                    && find(&untrusted, &uref).is_some()
                    && !recorded.contains(&issue.number)
                {
                    recorded.push(issue.number);
                }
                continue;
            } else {
                beads.first().map(|k| k.id.clone())
            };
            if let Some(id) = tracked {
                if !retry && !baseline {
                    acts.push(act(
                        NOTE_SEEN,
                        format!("{id}/{ext_ref}"),
                        &Note {
                            id,
                            text: gh::seen_again_note(&ext_ref, issue.number),
                        },
                        NOTE_DEADLINE_MS,
                    ));
                }
                handled.push(issue.number);
                recorded.retain(|n| *n != issue.number);
                continue;
            }
            unfiled.push(ext_ref.clone());
            let accept = snap
                .accept
                .iter()
                .find(|a| a.slug == t.slug && a.number == issue.number);
            let (becomes_work, actor, hidden, author) = match &refile {
                Some((r, _)) => (r.has_access, r.actor.clone(), r.hidden, r.actor.clone()),
                None => (
                    accept.is_some_and(|a| a.has_access),
                    accept.and_then(|a| a.actor.clone()).unwrap_or_default(),
                    accept.is_some_and(|a| a.hidden),
                    issue.author.clone(),
                ),
            };
            if becomes_work {
                if let Some(u) = find(&untrusted, &uref) {
                    let reason = if refile.is_some() {
                        gh::reopened_reason(&actor)
                    } else {
                        gh::promoted_reason(&actor)
                    };
                    acts.push(act(
                        CLOSE_PROMOTED,
                        u.id.clone(),
                        &Close {
                            id: u.id.clone(),
                            reason,
                        },
                        NOTE_DEADLINE_MS,
                    ));
                }
                let (key, body, reopen_of) = match refile {
                    Some((r, earlier)) => {
                        let key =
                            format!("{ext_ref}@{}", earlier.last().map_or("", String::as_str));
                        (
                            key,
                            gh::reopen_body(&ext_ref, &earlier, &r.actor, &r.at_text, &r.comments),
                            earlier,
                        )
                    }
                    None => (
                        ext_ref.clone(),
                        gh::work_body(&ext_ref, &issue.author, &issue.body),
                        vec![],
                    ),
                };
                acts.push(act(
                    FILE_WORK,
                    key,
                    &Filing {
                        title: issue.title.clone(),
                        ext_ref,
                        bead_repo: t.bead_repo.clone(),
                        body,
                        reopen_of,
                    },
                    STORE_DEADLINE_MS,
                ));
                filing.push(issue.number);
                if told.contains(&issue.number) {
                    digested.push(issue.number);
                }
                // Unseen until the store shows the work, so a lost filing is asked for again.
                handled.retain(|n| *n != issue.number);
                recorded.retain(|n| *n != issue.number);
                continue;
            }
            // A settled reopen is decided again every tick, so it is told only when first recorded.
            let heard = (issue.number, actor.clone());
            let tell = match refile {
                None => !warned.contains(&heard),
                Some(_) => find(&untrusted, &uref).is_none() && !told.contains(&issue.number),
            };
            if tell && hidden && !actor.is_empty() {
                note_unverifiable(&actor, &mut acts);
                if refile.is_none() {
                    warned.push(heard);
                }
            }
            if find(&untrusted, &uref).is_some() {
                handled.push(issue.number);
                if refile.is_none() {
                    recorded.push(issue.number);
                }
                continue;
            }
            if refile.is_none()
                && snap
                    .contributor_hidden
                    .iter()
                    .any(|(s, l, hidden)| *hidden && s == &t.slug && l == &issue.author)
            {
                note_unverifiable(&issue.author, &mut acts);
            }
            if snap.offline && refile.is_none() {
                // Trust is GitHub's to answer: the carry stands until a read that asks.
                if retry {
                    filing.push(issue.number);
                }
                if told.contains(&issue.number) {
                    digested.push(issue.number);
                }
                unfiled.push(uref);
                continue;
            }
            let body = gh::untrusted_body(&uref, &author, &issue.body);
            unfiled.push(uref.clone());
            acts.push(act(
                FILE_UNTRUSTED,
                uref.clone(),
                &Filing {
                    title: issue.title.clone(),
                    ext_ref: uref,
                    bead_repo: t.bead_repo.clone(),
                    body,
                    reopen_of: vec![],
                },
                STORE_DEADLINE_MS,
            ));
            filing.push(issue.number);
            digested.push(issue.number);
            if !told.contains(&issue.number) {
                new_untrusted.push((
                    issue.number,
                    author,
                    issue.title.clone(),
                    issue.body.clone(),
                ));
            }
        }
        if !new_untrusted.is_empty() {
            acts.push(act(
                DIGEST,
                format!(
                    "{}/{}",
                    t.slug,
                    new_untrusted
                        .iter()
                        .map(|n| n.0.to_string())
                        .collect::<Vec<_>>()
                        .join(",")
                ),
                &Digest {
                    slug: t.slug.clone(),
                    items: new_untrusted,
                },
                NOTE_DEADLINE_MS,
            ));
        }
        next.refused
            .retain(|r, _| !is_ref_of(r, &t.slug) || unfiled.contains(r));
        handled.sort_unstable();
        handled.dedup();
        next.seen.insert(t.slug.clone(), handled);
        recorded.sort_unstable();
        recorded.dedup();
        next.untrusted.insert(t.slug.clone(), recorded);
        if !warned.is_empty() {
            next.warned.insert(t.slug.clone(), warned);
        }
        if !filing.is_empty() {
            next.filing.insert(t.slug.clone(), filing);
        }
        if !digested.is_empty() {
            next.digested.insert(t.slug.clone(), digested);
        }
    }
    let whole = watch_topics::Change {
        prefix: String::new(),
        set: changed,
        clear: vec![],
        seq: 0,
        event: None,
    };
    acts.extend(
        watch_topics::split(whole)
            .iter()
            .filter_map(|part| publication(&part.set, snap.now)),
    );
    (next, acts, refused)
}

/// Whether `ext_ref` names an issue of `slug`, as work or as an untrusted record.
fn is_ref_of(ext_ref: &str, slug: &str) -> bool {
    ["github", "github-untrusted"].iter().any(|p| {
        ext_ref
            .strip_prefix(p)
            .and_then(|r| r.strip_prefix(':'))
            .and_then(|r| r.strip_prefix(slug))
            .is_some_and(|r| r.starts_with('#'))
    })
}

/// Moves a slug's carried open set to this page's, adding to `changed` each issue that entered
/// or left it. A number that left stays until `snap.closed` answers for it.
fn follow_open(
    t: &Target,
    page: &[&GhIssue],
    snap: &Snapshot,
    carried: &mut BTreeMap<String, Vec<u64>>,
    changed: &mut Topics,
) {
    let mut open: Vec<u64> = page.iter().map(|i| i.number).collect();
    if let Some(before) = carried.get(&t.slug) {
        let mut say = |number: u64,
                       state: &str,
                       reason: &str,
                       commit: &str,
                       pr: Option<u64>,
                       at: u64| {
            changed.insert(format!("issue/{}/{number}", t.bead_repo), serde_json::json!({ "state": state, "reason": reason, "commit": commit, "pr": pr, "at": at }));
        };
        for issue in page.iter().filter(|i| !before.contains(&i.number)) {
            let (state, reason) = if issue.reopened {
                ("REOPENED", "reopened")
            } else {
                ("OPEN", "")
            };
            say(issue.number, state, reason, "", None, snap.now);
        }
        for &number in before
            .iter()
            .filter(|n| !page.iter().any(|i| i.number == **n))
        {
            match snap
                .closed
                .iter()
                .find(|c| c.slug == t.slug && c.number == number)
            {
                None => open.push(number),
                Some(c) if c.gone => {}
                Some(c) => say(number, "CLOSED", &c.reason, &c.commit, c.pr, c.at),
            }
        }
        open.sort_unstable();
    }
    carried.insert(t.slug.clone(), open);
}

fn publication(changed: &Topics, now: u64) -> Option<EffectSpec> {
    let input = serde_json::to_string(changed).unwrap_or_default();
    (!changed.is_empty()).then(|| {
        EffectSpec::keyed(
            PUBLISH,
            format!("{NAME}:publish:{now}:{:016x}", fnv1a(&input)),
            input,
            NOTE_DEADLINE_MS,
        )
    })
}

/// The post-check `logic::ingest_repo` ran after filing, run on the next tick's snapshot: every
/// work bead that carries no `scope` label, which no rune can claim. A settled bead needs no
/// claim.
pub fn unclaimable(snap: &Snapshot, scope: &str) -> Vec<String> {
    snap.store
        .iter()
        .filter(|k| {
            k.ext_ref.starts_with("github:")
                && gh::in_flight(&[(k.id.clone(), k.state.clone(), k.updated_at)]).is_some()
                && !k.labels.iter().any(|l| l == scope)
        })
        .map(|k| format!("{} {}", k.id, k.ext_ref))
        .collect()
}

/// What the topics hold after a pass over `snap` whose decision `refused`, with `left` the
/// unclaimable beads and the line that names them; `next` is the carry that decision left. A halted
/// pass judges nothing, so it ends nothing.
fn standing(
    watch: &Watched,
    snap: &Snapshot,
    refused: Option<&str>,
    left: Option<(&[String], &str)>,
    next: &Carry,
) -> Vec<Standing> {
    if snap.halted {
        return watch.held.clone();
    }
    let bad_root = snap.targets.iter().find(|t| !t.root_ok);
    let mut held: Vec<Standing> = refused
        .iter()
        .map(|line| match bad_root {
            Some(t) => {
                let subject = if t.bead_repo.is_empty() {
                    &t.slug
                } else {
                    &t.bead_repo
                };
                watch.kept(&format!("root/{subject}"), subject, || line.to_string())
            }
            None => watch.kept("rate-limit", "all", || line.to_string()),
        })
        .collect();
    let fetched = bad_root.is_none()
        && !snap.offline
        && snap.pages.values().any(|p| matches!(p, Pages::Issues(_)));
    if !fetched && !held.iter().any(|h| h.id == "rate-limit") {
        held.extend(watch.find("rate-limit", "all").cloned());
    }
    held.extend(held_backlogs(watch, snap, &next.seen));
    held.extend(refused_filings(&next.refused));
    held.extend(left.map(|(beads, line)| {
        watch.kept(
            &crate::watch_topics::digest_id("unclaimable/", &beads.join(",")),
            "all",
            || line.to_string(),
        )
    }));
    held
}

/// One condition per unread slug whose bead repo has no `existing-issues` choice. A pass that
/// got no page for it leaves the held one standing.
fn held_backlogs(
    watch: &Watched,
    snap: &Snapshot,
    seen: &BTreeMap<String, Vec<u64>>,
) -> Vec<Standing> {
    let waiting = snap
        .targets
        .iter()
        .filter(|t| t.root_ok && t.existing_issues.is_none() && !seen.contains_key(&t.slug));
    waiting.filter_map(|t| {
        let id = format!("backlog/{}", t.slug);
        let Some(Pages::Issues(issues)) = snap.pages.get(&t.slug) else {
            return watch.find(&id, &t.bead_repo).cloned();
        };
        let open = issues.iter().filter(|i| !i.is_pr).count();
        let line = keeping_the_end(refusal(&format!("{open} open issue(s) of {} wait on a choice, none read or recorded — set it with {}", t.slug, gh::set_choice_command(&t.bead_repo))));
        Some(Standing { id, subject: t.bead_repo.clone(), line })
    }).collect()
}

/// One condition per bead repo with refused filings. Built from carried facts alone, so it moves
/// only when the set of refs does; `watch.kept` would go on naming the old set.
fn refused_filings(unfiled: &BTreeMap<String, Refusal>) -> Vec<Standing> {
    let mut by_repo: BTreeMap<&str, Vec<(&str, &Refusal)>> = BTreeMap::new();
    for (ext_ref, r) in unfiled {
        by_repo.entry(&r.bead_repo).or_default().push((ext_ref, r));
    }
    by_repo
        .into_iter()
        .filter_map(|(repo, filings)| {
            let (_, first) = filings.iter().min_by_key(|(ext_ref, r)| (r.at, *ext_ref))?;
            let refs = filings.iter().map(|f| f.0).collect::<Vec<_>>().join(", ");
            let line = keeping_the_end(refusal(&format!("cannot file {refs}: {}", first.why)));
            Some(Standing {
                id: format!("refused/{repo}"),
                subject: repo.to_string(),
                line,
            })
        })
        .collect()
}

/// `line` inside the topics' line bound, losing its middle: a refusal names its exit last.
fn keeping_the_end(line: String) -> String {
    const END: usize = 400;
    const GAP: &str = " … ";
    if line.len() <= watch_topics::LINE_BYTES {
        return line;
    }
    let head = line.floor_char_boundary(watch_topics::LINE_BYTES - END - GAP.len());
    let tail = line.ceil_char_boundary(line.len() - END);
    format!("{}{GAP}{}", &line[..head], &line[tail..])
}

/// How long after this pass the next must run for something it left undone, or none: the reset a
/// rate-limited answer names (a retry spacing when it names none or one already past), the alarm
/// 3 h after the last good read until it has been raised, a failed read, and a carried-open
/// number the page lacks and no answer settled.
fn look_after_ms(next: &Carry, snap: &Snapshot, alarmed: bool) -> Option<u64> {
    let mut waits = vec![];
    for t in &snap.targets {
        match snap.pages.get(&t.slug) {
            Some(Pages::RateLimited { reset }) => {
                waits.push(if *reset > snap.now {
                    (reset - snap.now) * 1_000
                } else {
                    RETRY_MS
                });
                let last = next.last_ok_hour.map(|h| h * HOUR_S);
                if let Some(last) = last.filter(|_| !alarmed) {
                    waits.push(
                        (last + gh::RATE_LIMIT_ALARM_SECS as u64 + 1)
                            .saturating_sub(snap.now)
                            .max(1)
                            * 1_000,
                    );
                }
            }
            Some(Pages::Error(_)) => waits.push(RETRY_MS),
            Some(Pages::Issues(page))
                if next.open.get(&t.slug).is_some_and(|open| {
                    open.iter().any(|n| !page.iter().any(|i| i.number == *n))
                }) =>
            {
                waits.push(RETRY_MS)
            }
            Some(Pages::Issues(_)) => {}
            None => {}
        }
    }
    waits.into_iter().min()
}

/// Whether the run was woken by a change in the store and by nothing else: no delivery, due or restart came with it.
fn store_only(ctx: &Ctx) -> bool {
    let moved = ctx.delivered();
    !moved.is_empty()
        && moved
            .iter()
            .all(|k| k.starts_with(STORE_KEY_PREFIX) && k != STORE_KEYS_OVERFLOW)
}

/// `look_at` once a retry is asked for at `at`: the earlier of it and a due still ahead.
fn retry_by(carry: &Carry, now: u64, at: u64) -> Option<u64> {
    Some(
        carry
            .look_at
            .filter(|due| *due > now)
            .map_or(at, |due| due.min(at)),
    )
}

/// `times` wakes of the row, each a tick delivered as a cause would, a second apart.
#[cfg(test)]
fn woken(rig: &mut runtime::taskrig::TaskRig, times: usize) {
    for _ in 0..times {
        rig.advance(1_000).unwrap();
        rig.deliver(STREAM, EventKind::new(TICK, "")).unwrap();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntakeGh {
    pub config: BTreeMap<String, String>,
}

impl IntakeGh {
    pub fn from_settings(settings: &crate::Settings) -> Result<Self, String> {
        Ok(IntakeGh {
            config: super::pinned(settings, KEYS)?,
        })
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("intake.gh/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, kit::Retrying::new(self, &SHAPE, RETRY_MS))
            .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }

    /// A write's input with the pinned config beside the act, so its runner reads no config.
    fn pinned(&self, a: EffectSpec) -> EffectSpec {
        if a.name == WATCH_PUBLISH || a.name == PUBLISH {
            return a;
        }
        let act: serde_json::Value =
            serde_json::from_str(&a.input).unwrap_or(serde_json::Value::Null);
        EffectSpec {
            input: serde_json::json!({ "cfg": self.config, "act": act }).to_string(),
            ..a
        }
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Map {
        name: "seen",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "filing",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "digested",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "refused",
        drop: &[],
    },
    runtime::rows::Part::Field("last_ok_hour"),
    runtime::rows::Part::Field("watch"),
    runtime::rows::Part::Map {
        name: "open",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "untrusted",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "warned",
        drop: &[],
    },
    runtime::rows::Part::Field("look_at"),
];

impl Handler for IntakeGh {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        let carry = carried::<Carry>(view, &ev.stream, STATE);
        // The carry has moved past a publish lost with a stopping process, so nothing else resends it.
        if let Some(lost) = answered_spec(view, ev)
            .filter(|s| ev.stream.0 == STREAM && s.name == PUBLISH && lost_at_restart(ev))
        {
            return serde_json::from_str(&lost.input)
                .ok()
                .and_then(|topics| publication(&topics, ev.at))
                .map(Command::Effect)
                .into_iter()
                .collect();
        }
        if ev.stream.0 == STREAM {
            if let Some(again) = watch_topics::again(view, ev, &carry.watch.published) {
                return vec![Command::Effect(again)];
            }
        }
        if ev.stream.0 == STREAM {
            if let Some((ext_ref, r)) = refused_filing(view, ev) {
                let mut next = carry.clone();
                record(&mut next.refused, ext_ref, r);
                next.look_at = retry_by(&carry, ev.at, ev.at + RETRY_MS);
                let mut out = commands(&carry, &next, STATE, vec![]);
                out.push(Command::Due {
                    at: ev.at + RETRY_MS,
                });
                return out;
            }
            if matches!(ev.kind.tag.as_str(), EFFECT_FAILED | EFFECT_TIMED_OUT)
                && !lost_at_restart(ev)
                && answered_spec(view, ev).is_some()
            {
                let next = Carry {
                    look_at: retry_by(&carry, ev.at, ev.at + RETRY_MS),
                    ..carry.clone()
                };
                return commands(&carry, &next, STATE, vec![]);
            }
        }
        let offline = store_only(ctx) && !carry.look_at.is_some_and(|due| due <= ev.at);
        let input = || {
            watch_topics::asked_with(
                serde_json::json!({ "cfg": self.config, "seen": carry.seen, "untrusted": carry.untrusted, "open": carry.open, "offline": offline }),
                NAME,
                &carry.watch.published,
            )
        };
        CYCLE.on_cause(view, ev, input, |body| {
            let Ok(snap) = serde_json::from_str::<Snapshot>(body) else {
                return vec![];
            };
            let (mut next, mut acts, refused) = decide(&carry, &snap);
            next.look_at = if snap.offline {
                carry.look_at
            } else {
                look_after_ms(&next, &snap, refused.is_some()).map(|ms| ev.at + ms)
            };
            let scope = self
                .config
                .get("SPIRA_SCOPE_LABEL")
                .map(String::as_str)
                .unwrap_or("");
            let left = if scope.is_empty() || snap.halted {
                vec![]
            } else {
                unclaimable(&snap, scope)
            };
            let unclaimed = (!left.is_empty()).then(|| {
                refusal(&format!(
                    "{} work bead(s) carry no {scope} label and no rune can claim them: {}",
                    left.len(),
                    left.join(", ")
                ))
            });
            let held = standing(
                &carry.watch,
                &snap,
                refused.as_deref(),
                unclaimed.as_deref().map(|line| (left.as_slice(), line)),
                &next,
            );
            acts.extend(next.watch.pass(NAME, held, ev.at));
            let mut out = commands(
                &carry,
                &next,
                STATE,
                acts.into_iter().map(|a| self.pinned(a)).collect(),
            );
            out.extend(next.look_at.map(|at| Command::Due { at }));
            out
        })
    }
}

/// A successful filing's answer when the content door refused it, with the door's text.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DoorRefused {
    refused: String,
}

fn not_created(ext_ref: &str, why: &str) -> String {
    format!("could not create a bead for {ext_ref}: {why}")
}

/// The ref and refusal `ev` brings: a filing the door refused, or a `file_work` that failed.
fn refused_filing(view: &Projection, ev: &Event) -> Option<(String, Refusal)> {
    if ev.kind.tag != EFFECT_SUCCEEDED && ev.kind.tag != EFFECT_FAILED {
        return None;
    }
    let door = ev.kind.tag == EFFECT_SUCCEEDED;
    let spec = answered_spec(view, ev)
        .filter(|s| s.name == FILE_WORK || (door && s.name == FILE_UNTRUSTED))?;
    let filing = parse::<Filing>(&spec.input).ok()?.act;
    let why = if door {
        not_created(
            &filing.ext_ref,
            &serde_json::from_str::<DoorRefused>(&ev.kind.body)
                .ok()?
                .refused,
        )
    } else {
        ev.kind.body.clone()
    };
    Some((
        filing.ext_ref,
        Refusal {
            bead_repo: filing.bead_repo,
            why: keeping_the_end(why),
            at: ev.at,
            door,
        },
    ))
}

/// The first text heard stands, so one that varies between ticks publishes nothing; only a door
/// refusal replaces an error that was none, since the refusal names the exit.
fn record(refused: &mut BTreeMap<String, Refusal>, ext_ref: String, new: Refusal) {
    let held = refused.entry(ext_ref).or_insert_with(|| new.clone());
    held.bead_repo = new.bead_repo;
    if new.door && !held.door {
        held.why = new.why;
        held.door = true;
    }
}

// ── runners ─────────────────────────────────────────────────────────────────────────────────

/// A write's input: the pinned config and the act `decide` asked for.
#[derive(Deserialize)]
struct Pinned<T> {
    cfg: BTreeMap<String, String>,
    act: T,
}

fn parse<T: serde::de::DeserializeOwned>(input: &str) -> Result<Pinned<T>, String> {
    serde_json::from_str(input).map_err(|e| format!("{NAME}: unreadable input: {e}"))
}

fn get<'a>(cfg: &'a BTreeMap<String, String>, k: &str) -> &'a str {
    cfg.get(k).map(String::as_str).unwrap_or("")
}

fn bd() -> Result<gh_intake::real::RealBd, String> {
    Ok(gh_intake::real::RealBd::default())
}

fn mail(cfg: &BTreeMap<String, String>) -> gh_intake::real::RealMail {
    gh_intake::real::RealMail::new(
        Some(get(cfg, "SPIRA_MAIL_BIN").to_string()).filter(|m| !m.is_empty()),
    )
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0) // clock-safe: the snapshot's stamp, read once per probe
}

#[derive(Deserialize)]
struct ObserveInput {
    cfg: BTreeMap<String, String>,
    #[serde(default)]
    seen: BTreeMap<String, Vec<u64>>,
    #[serde(default)]
    untrusted: BTreeMap<String, Vec<u64>>,
    #[serde(default)]
    open: BTreeMap<String, Vec<u64>>,
    #[serde(default)]
    offline: bool,
}

/// The target `SPIRA_GH_INTAKE_REPO` names, if it names one.
fn explicit_target(
    repo: &dyn gh_intake::ports::Repo,
    cfg: &BTreeMap<String, String>,
) -> Option<Target> {
    let slug = Some(get(cfg, "SPIRA_GH_INTAKE_REPO")).filter(|s| !s.is_empty())?;
    let bead_repo = get(cfg, "SPIRA_GH_INTAKE_BEAD_REPO").to_string();
    // The registry resolves an empty name to the home repository, so it is never asked.
    let root_ok = !bead_repo.is_empty() && repo.root_with_git(&bead_repo).is_some();
    Some(Target {
        slug: slug.into(),
        root_ok,
        bead_repo,
        existing_issues: None,
    })
}

/// The targets: the explicit one, then each registered repo with a forge remote. The choice is
/// read only for a slug with no carried `seen`, so no choice can fail a pass over read slugs.
fn probe_targets(
    repo: &dyn gh_intake::ports::Repo,
    cfg: &BTreeMap<String, String>,
    seen: &mut BTreeMap<String, Vec<u64>>,
) -> Result<Vec<Target>, String> {
    let mut targets: Vec<Target> = explicit_target(repo, cfg).into_iter().collect();
    for name in repo.all_names() {
        if let Some(slug) = repo.forge_slug(&name) {
            if !targets.iter().any(|t| t.slug.eq_ignore_ascii_case(&slug)) {
                targets.push(Target {
                    slug,
                    bead_repo: name,
                    root_ok: true,
                    existing_issues: None,
                });
            }
        }
    }
    for t in targets
        .iter_mut()
        .filter(|t| t.root_ok && !seen.contains_key(&t.slug))
    {
        t.existing_issues = repo.existing_issues(&t.bead_repo)?;
    }
    file_first_reads(&targets, seen);
    Ok(targets)
}

/// A first read that files the backlog asks what any read of new issues asks, so the probe is
/// handed the empty set `decide` will carry for it.
fn file_first_reads(targets: &[Target], seen: &mut BTreeMap<String, Vec<u64>>) {
    for t in targets
        .iter()
        .filter(|t| t.existing_issues == Some(ExistingIssues::File))
    {
        seen.entry(t.slug.clone()).or_default();
    }
}

/// Whether a git config of `root` pulls in another file, whose moves the held key does not see.
fn includes_other_config(root: &std::path::Path) -> bool {
    let Some((gitdir, common)) = spira_config::git_refs::git_dirs(root) else {
        return true;
    };
    [common.join("config"), gitdir.join("config.worktree")]
        .iter()
        .filter_map(|f| std::fs::read_to_string(f).ok())
        .any(|text| {
            text.lines()
                .map(str::trim)
                .any(|l| l.to_ascii_lowercase().starts_with("[include"))
        })
}

/// A repository's forge slug, read again only when its git config files move.
struct HeldSlugs<'a> {
    run: &'a std::path::Path,
    inner: gh_intake::real::RealRepo,
}

impl gh_intake::ports::Repo for HeldSlugs<'_> {
    fn root_with_git(&self, name: &str) -> Option<String> {
        self.inner.root_with_git(name)
    }

    fn forge_slug(&self, name: &str) -> Option<String> {
        let root = self.inner.root_with_git(name)?;
        let root = std::path::Path::new(&root);
        let key = stamp(|i| match spira_config::git_refs::git_dirs(root) {
            Some((gitdir, common)) => {
                i.file(&common.join("config"));
                i.file(&gitdir.join("config.worktree"));
            }
            None => i.file(&root.join(".git")),
        });
        if includes_other_config(root) {
            return self.inner.forge_slug(name);
        }
        spira_config::git_refs::held(
            self.run,
            &format!("{NAME} forge slug of {}", root.display()),
            &key,
            || Ok(self.inner.forge_slug(name)),
        )
        .unwrap_or(None)
    }

    fn all_names(&self) -> Vec<String> {
        self.inner.all_names()
    }

    fn existing_issues(&self, name: &str) -> Result<Option<ExistingIssues>, String> {
        self.inner.existing_issues(name)
    }
}

/// `intake.gh.observe`: the targets, the store's refs, every open issue page and, for each
/// issue not yet handled, GitHub's trust answer.
pub fn run_observe(e: &Effects, _key: &str, s: &EffectSpec) -> Result<String, String> {
    e.issue_connect();
    e.watch_track(&s.input);
    let mut input: ObserveInput =
        serde_json::from_str(&s.input).map_err(|e| format!("{NAME}: unreadable input: {e}"))?;
    let cfg = &input.cfg.clone();
    let now = now_secs();
    let halted = e.world.run_dir.join("world.halted").exists();
    let empty = Snapshot {
        halted,
        targets: vec![],
        store: vec![],
        now,
        pages: BTreeMap::new(),
        accept: vec![],
        contributor_hidden: vec![],
        reopens: vec![],
        closed: vec![],
        offline: false,
    };
    if halted {
        return serde_json::to_string(&empty).map_err(|e| e.to_string());
    }
    let home = spira_config::resolve::locate_home_for_process()?;
    let registry = held_registry(&e.world.run_dir, NAME, std::env::vars().collect(), &home);
    let repo = HeldSlugs {
        run: &e.world.run_dir,
        inner: gh_intake::real::RealRepo::over(home.to_string_lossy().into_owned(), registry),
    };
    let targets = probe_targets(&repo, cfg, &mut input.seen)?;
    if targets.is_empty() {
        return serde_json::to_string(&empty).map_err(|e| e.to_string());
    }
    let lc = spira_store::lc_call::LcClient::socket(&e.world.lc_socket);
    let api = Some(get(cfg, "SPIRA_GH_INTAKE_API"))
        .filter(|a| !a.is_empty())
        .unwrap_or(gh::GITHUB_API)
        .to_string();
    let http = Counted {
        inner: &gh_intake::real::RealHttp::from_broker(),
        caller: NAME,
    };
    let held = DiskPages(e.world.run_dir.join(PAGES_DIR));
    let by_ref = |r: &str| gh_intake::real::by_ref_on(&lc, r);
    let probed = probe(
        &targets,
        &http,
        &held,
        &api,
        &input,
        now,
        &now_secs,
        &by_ref,
        &gh_intake::real::RealLifecycle::over(lc.clone()),
    );
    e.forge.report_spend();
    let probed = probed?;
    serde_json::to_string(&probed.snapshot(halted, targets, now, input.offline))
        .map_err(|e| e.to_string())
}

/// Where the last 200 answer of each open-issue page is kept, beside the run state, so a restart
/// sends the validators it held.
const PAGES_DIR: &str = "intake-gh-pages";

/// One page's last 200: a file named for its URL, holding the validator and the body together.
struct DiskPages(std::path::PathBuf);

#[derive(Serialize, Deserialize)]
struct HeldPage {
    url: String,
    etag: String,
    body: String,
}

impl DiskPages {
    fn file(&self, url: &str) -> std::path::PathBuf {
        self.0.join(format!("{:016x}.json", fnv1a(url)))
    }
}

impl gh_intake::ports::PageHold for DiskPages {
    fn held(&self, url: &str) -> Option<(String, Vec<u8>)> {
        let page: HeldPage = serde_json::from_slice(&std::fs::read(self.file(url)).ok()?).ok()?;
        (page.url == url && !page.etag.is_empty()).then(|| (page.etag, page.body.into_bytes()))
    }

    fn keep(&self, url: &str, etag: &str, body: &[u8]) {
        let Ok(body) = String::from_utf8(body.to_vec()) else {
            return self.drop_page(url);
        };
        let file = self.file(url);
        let tmp = file.with_extension("tmp");
        let page = HeldPage {
            url: url.into(),
            etag: etag.into(),
            body,
        };
        let written = std::fs::create_dir_all(&self.0)
            .and_then(|()| std::fs::write(&tmp, serde_json::to_vec(&page).unwrap_or_default()))
            .and_then(|()| std::fs::rename(&tmp, &file));
        if let Err(e) = written {
            eprintln!("{NAME}: page validator for {url} not kept: {e}");
            self.drop_page(url);
        }
    }

    fn drop_page(&self, url: &str) {
        let _ = std::fs::remove_file(self.file(url));
    }
}

/// Counts every answer `inner` gives on `spira_gh_api_calls` under `caller`.
struct Counted<'a> {
    inner: &'a dyn gh_intake::ports::Http,
    caller: &'a str,
}

impl Counted<'_> {
    fn tally(&self, status: Option<u16>) {
        crate::api_budget::count(
            self.caller,
            match status {
                Some(304) => crate::api_budget::CACHED,
                Some(200..=299) => crate::api_budget::FRESH,
                _ => crate::api_budget::FAILED,
            },
        );
    }
}

impl gh_intake::ports::Http for Counted<'_> {
    fn get(&self, url: &str, timeout_secs: u64) -> Result<(u16, Vec<u8>), String> {
        let got = self.inner.get(url, timeout_secs);
        self.tally(got.as_ref().ok().map(|(status, _)| *status));
        got
    }

    fn get_validated(
        &self,
        url: &str,
        timeout_secs: u64,
        etag: Option<&str>,
    ) -> Result<gh_intake::ports::Answer, String> {
        let got = self.inner.get_validated(url, timeout_secs, etag);
        self.tally(got.as_ref().ok().map(|a| a.status));
        got
    }
}

/// What the probe adds to the snapshot beyond the targets.
#[derive(Default)]
struct Probed {
    pages: BTreeMap<String, Pages>,
    store: Vec<KnownRef>,
    accept: Vec<Accept>,
    hidden: Vec<(String, String, bool)>,
    reopens: Vec<Reopened>,
    closed: Vec<Closed>,
}

impl Probed {
    fn snapshot(self, halted: bool, targets: Vec<Target>, now: u64, offline: bool) -> Snapshot {
        Snapshot {
            halted,
            targets,
            store: self.store,
            now,
            pages: self.pages,
            accept: self.accept,
            contributor_hidden: self.hidden,
            reopens: self.reopens,
            closed: self.closed,
            offline,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn probe(
    targets: &[Target],
    http: &dyn gh_intake::ports::Http,
    held: &dyn gh_intake::ports::PageHold,
    api: &str,
    input: &ObserveInput,
    now: u64,
    clock: &dyn Fn() -> u64,
    by_ref: &dyn Fn(&str) -> Result<Vec<gh_intake::store::KnownRef>, String>,
    lc: &dyn gh_intake::ports::Lifecycle,
) -> Result<Probed, String> {
    let mut out = Probed::default();
    let mut lookups = Lookups::new(clock);
    for t in targets {
        let pages_http: &dyn gh_intake::ports::Http = if input.offline { &HeldOnly } else { http };
        match gh::fetch_open_issues_held(pages_http, api, &t.slug, held) {
            Err(gh::Fetch::RateLimited) => {
                let reset = gh::rate_limit_reset(http, api).unwrap_or(0).max(0) as u64;
                out.pages
                    .insert(t.slug.clone(), Pages::RateLimited { reset });
                break;
            }
            Err(gh::Fetch::Error(_)) if input.offline => {}
            Err(gh::Fetch::Error(err)) => {
                out.pages.insert(t.slug.clone(), Pages::Error(err));
            }
            Ok(issues) => {
                if let Some(carried) = input.open.get(&t.slug).filter(|_| !input.offline) {
                    out.closed.extend(closed_answers(
                        http,
                        api,
                        &t.slug,
                        carried,
                        &issues,
                        now,
                        &mut lookups,
                    ));
                }
                let read = read_slug(http, api, &t.slug, issues, input, by_ref, lc)?;
                out.store.extend(read.store);
                out.accept.extend(read.accept);
                out.hidden.extend(read.contributor_hidden);
                out.reopens.extend(read.reopens);
                out.pages.insert(t.slug.clone(), Pages::Issues(read.issues));
            }
        }
    }
    Ok(out)
}

/// A GitHub that is not asked: a conditional read is answered 304, so the page held beside its
/// validator stands, and any other read fails.
struct HeldOnly;

impl gh_intake::ports::Http for HeldOnly {
    fn get(&self, url: &str, _: u64) -> Result<(u16, Vec<u8>), String> {
        Err(format!("{url}: not asked, the store woke this run"))
    }

    fn get_validated(
        &self,
        url: &str,
        timeout_secs: u64,
        etag: Option<&str>,
    ) -> Result<gh_intake::ports::Answer, String> {
        match etag {
            Some(_) => Ok(gh_intake::ports::Answer {
                status: 304,
                body: vec![],
                etag: None,
            }),
            None => self
                .get(url, timeout_secs)
                .map(|(status, body)| gh_intake::ports::Answer {
                    status,
                    body,
                    etag: None,
                }),
        }
    }
}

/// How many departed issues one probe may still ask about: a count, and a time from the first.
struct Lookups<'a> {
    left: usize,
    until: Option<u64>,
    clock: &'a dyn Fn() -> u64,
}

impl<'a> Lookups<'a> {
    fn new(clock: &'a dyn Fn() -> u64) -> Lookups<'a> {
        Lookups {
            left: CLOSED_LOOKUPS,
            until: None,
            clock,
        }
    }

    fn take(&mut self) -> bool {
        let now = (self.clock)();
        let until = *self.until.get_or_insert(now + CLOSED_LOOKUP_SECS);
        if self.left == 0 || now >= until {
            return false;
        }
        self.left -= 1;
        true
    }
}

/// What GitHub says of each number in `carried` that `issues` lacks, as far as `lookups` goes.
/// One still open, or one GitHub would not answer for, is left out.
fn closed_answers(
    http: &dyn gh_intake::ports::Http,
    api: &str,
    slug: &str,
    carried: &[u64],
    issues: &[gh_intake::model::GhIssue],
    now: u64,
    lookups: &mut Lookups,
) -> Vec<Closed> {
    let mut left: Vec<u64> = carried
        .iter()
        .copied()
        .filter(|n| !issues.iter().any(|i| i.number == *n))
        .collect();
    // The start moves with the clock, so numbers that never answer cannot hold every lookup.
    let start = (now / 60) as usize % left.len().max(1);
    left.rotate_left(start);
    let mut out = vec![];
    for number in left {
        if !lookups.take() {
            break;
        }
        match closed_answer(http, api, slug, number) {
            Ok(answer) => out.extend(answer),
            Err(e) => eprintln!("{NAME}: {slug}#{number} is left for a later tick: {e}"),
        }
    }
    out
}

/// `Ok(None)` is an issue still open.
fn closed_answer(
    http: &dyn gh_intake::ports::Http,
    api: &str,
    slug: &str,
    number: u64,
) -> Result<Option<Closed>, String> {
    let answer = Closed {
        slug: slug.to_string(),
        number,
        ..Closed::default()
    };
    let gone = || {
        Ok(Some(Closed {
            gone: true,
            ..answer.clone()
        }))
    };
    let (status, body) = http.get(
        &format!("{api}/repos/{slug}/issues/{number}"),
        CALL_TIMEOUT_S,
    )?;
    match status {
        200 => {}
        404 | 410 => return gone(),
        _ => return Err(format!("issue: HTTP {status}")),
    }
    let issue: serde_json::Value =
        serde_json::from_slice(&body).map_err(|e| format!("issue: not JSON: {e}"))?;
    // A transfer can answer as a redirect the client follows to the issue's new number.
    if issue["number"].as_u64().is_some_and(|n| n != number) {
        return gone();
    }
    if issue["state"] != "closed" {
        return Ok(None);
    }
    let commit = gh::closer_of(http, api, slug, number)?;
    let pr = if commit.is_empty() {
        None
    } else {
        merging_pr(http, api, slug, &commit)?
    };
    let reason = issue["state_reason"].as_str().unwrap_or("").to_string();
    let at = issue["closed_at"]
        .as_str()
        .and_then(gh_intake::model::epoch)
        .ok_or("issue: no readable closed_at")?;
    Ok(Some(Closed {
        reason,
        commit,
        pr,
        at,
        ..answer
    }))
}

/// The pull request whose merge made `commit`. A 404 or 422 is a commit this repository does not
/// hold (another repository's closed the issue), which no later tick would answer differently.
fn merging_pr(
    http: &dyn gh_intake::ports::Http,
    api: &str,
    slug: &str,
    commit: &str,
) -> Result<Option<u64>, String> {
    let (status, body) = http.get(
        &format!("{api}/repos/{slug}/commits/{commit}/pulls"),
        CALL_TIMEOUT_S,
    )?;
    match status {
        200 => {}
        404 | 422 => return Ok(None),
        _ => return Err(format!("commit pulls: HTTP {status}")),
    }
    let pulls: Vec<serde_json::Value> =
        serde_json::from_slice(&body).map_err(|e| format!("commit pulls: no list: {e}"))?;
    Ok(pulls
        .iter()
        .find(|p| p["merge_commit_sha"] == commit)
        .and_then(|p| p["number"].as_u64()))
}

/// What the probe adds to the snapshot for one slug's open issues.
struct SlugRead {
    issues: Vec<GhIssue>,
    store: Vec<KnownRef>,
    accept: Vec<Accept>,
    contributor_hidden: Vec<(String, String, bool)>,
    reopens: Vec<Reopened>,
}

fn read_slug(
    http: &dyn gh_intake::ports::Http,
    api: &str,
    slug: &str,
    issues: Vec<gh_intake::model::GhIssue>,
    input: &ObserveInput,
    by_ref: &dyn Fn(&str) -> Result<Vec<gh_intake::store::KnownRef>, String>,
    lc: &dyn gh_intake::ports::Lifecycle,
) -> Result<SlugRead, String> {
    let (seen, untrusted) = (input.seen.get(slug), input.untrusted.get(slug));
    let mut store = known_for(slug, &issues, seen, untrusted, by_ref)?;
    let reopens = reopen_answers(http, api, slug, &issues, &mut store, lc)?;
    let (accept, contributor_hidden) = if input.offline {
        (vec![], vec![])
    } else {
        trust_answers(http, api, slug, &issues, seen, untrusted)
    };
    let issues = issues
        .into_iter()
        .map(|i| GhIssue {
            number: i.number,
            title: i.title,
            body: i.body,
            author: i.login,
            is_pr: false,
            reopened: i.reopened,
        })
        .collect();
    Ok(SlugRead {
        issues,
        store,
        accept,
        contributor_hidden,
        reopens,
    })
}

/// A seen issue recorded as untrusted that now carries the accept label.
fn accept_asked(i: &gh_intake::model::GhIssue, untrusted: Option<&Vec<u64>>) -> bool {
    untrusted.is_some_and(|u| u.contains(&i.number))
        && gh_intake::model::has_accept_label(&i.labels)
}

/// The store's beads for the refs `decide` will ask about: one point lookup per work and
/// untrusted ref of each open issue not yet handled, reopened, or recorded as untrusted and now
/// labelled. With no `untrusted` set, each other seen issue is asked for its untrusted record, and
/// for its work ref only if it has one. A slug with no carried set baselines and asks nothing.
pub fn known_for(
    slug: &str,
    issues: &[gh_intake::model::GhIssue],
    seen: Option<&Vec<u64>>,
    untrusted: Option<&Vec<u64>>,
    by_ref: &dyn Fn(&str) -> Result<Vec<gh_intake::store::KnownRef>, String>,
) -> Result<Vec<KnownRef>, String> {
    let Some(seen) = seen else { return Ok(vec![]) };
    let mut out: Vec<KnownRef> = vec![];
    // Whether the store holds the ref.
    let mut ask = |prefix: &str, number: u64| -> Result<bool, String> {
        let ext_ref = format!("{prefix}:{slug}#{number}");
        let mut held = false;
        for k in by_ref(&ext_ref)?
            .into_iter()
            .filter(|k| k.ext_ref == ext_ref)
        {
            held = true;
            if !out.iter().any(|o| o.id == k.id) {
                out.push(KnownRef {
                    id: k.id,
                    ext_ref: k.ext_ref,
                    labels: k.labels,
                    state: String::new(),
                    updated_at: 0,
                });
            }
        }
        Ok(held)
    };
    for i in issues {
        if i.reopened || !seen.contains(&i.number) || accept_asked(i, untrusted) {
            ask("github", i.number)?;
            ask("github-untrusted", i.number)?;
        } else if untrusted.is_none() && ask("github-untrusted", i.number)? {
            ask("github", i.number)?;
        }
    }
    Ok(out)
}

/// For each reopened issue with work beads in `store`: puts each bead's lifecycle row on it and,
/// once all are terminal, answers its last reopen; access and the comments since the close are
/// read only when that reopen makes the issue new work. A lifecycle read that fails fails the
/// probe; an issue GitHub would not answer for is left out, and `decide` leaves it as it was.
pub fn reopen_answers(
    http: &dyn gh_intake::ports::Http,
    api: &str,
    slug: &str,
    issues: &[gh_intake::model::GhIssue],
    store: &mut [KnownRef],
    lc: &dyn gh_intake::ports::Lifecycle,
) -> Result<Vec<Reopened>, String> {
    let mut out = vec![];
    for i in issues.iter().filter(|i| i.reopened) {
        let ext_ref = format!("github:{slug}#{}", i.number);
        let mut facts: Vec<gh::BeadFact> = vec![];
        for k in store.iter_mut().filter(|k| k.ext_ref == ext_ref) {
            let row = lc
                .bead(&k.id)
                .map_err(|e| format!("{NAME}: no lifecycle answer for {} ({ext_ref}): {e}", k.id))?
                .unwrap_or_default();
            (k.state, k.updated_at) = (row.state, row.updated_at);
            facts.push((k.id.clone(), k.state.clone(), k.updated_at));
        }
        if facts.is_empty() || gh::in_flight(&facts).is_some() {
            continue;
        }
        let answer = gh::reopen_event_of(http, api, slug, i.number).and_then(|event| {
            let Some(event) = event else { return Ok(None) };
            let refile = matches!(
                gh::reopen_verdict(&facts, Some(event.at)),
                gh::Reopen::Refile { .. }
            );
            let has_access = refile
                && !event.actor.is_empty()
                && gh::actor_has_access(http, api, slug, &event.actor);
            let hidden = refile
                && !has_access
                && !event.actor.is_empty()
                && gh::membership_hidden(http, api, slug, &event.actor);
            let comments = if has_access {
                gh::comments_since(http, api, slug, i.number, event.closed_at.unwrap_or(0))?
            } else {
                vec![]
            };
            Ok(Some(Reopened {
                slug: slug.to_string(),
                number: i.number,
                at: event.at,
                at_text: event.at_text,
                actor: event.actor,
                has_access,
                hidden,
                comments,
            }))
        });
        match answer {
            Ok(reopen) => out.extend(reopen),
            Err(e) => eprintln!("{NAME}: {ext_ref} is left for a later tick: {e}"),
        }
    }
    Ok(out)
}

/// Trust answers for the issues not seen before, and those recorded as untrusted and now
/// labelled: who is admitted, and which CONTRIBUTOR authors are hidden members.
pub fn trust_answers(
    http: &dyn gh_intake::ports::Http,
    api: &str,
    slug: &str,
    issues: &[gh_intake::model::GhIssue],
    seen: Option<&Vec<u64>>,
    untrusted: Option<&Vec<u64>>,
) -> (Vec<Accept>, Vec<(String, String, bool)>) {
    let (mut accept, mut hidden) = (vec![], vec![]);
    for i in issues
        .iter()
        .filter(|i| seen.is_some_and(|s| !s.contains(&i.number) || accept_asked(i, untrusted)))
    {
        if gh::author_has_access(http, api, slug, i) {
            accept.push(Accept {
                slug: slug.to_string(),
                number: i.number,
                actor: None,
                has_access: true,
                hidden: false,
            });
            continue;
        }
        if gh_intake::model::has_accept_label(&i.labels) {
            let actor = gh::accept_actor_of(http, api, slug, i.number);
            if !actor.is_empty() {
                let has_access = gh::actor_has_access(http, api, slug, &actor);
                let hidden = !has_access && gh::membership_hidden(http, api, slug, &actor);
                accept.push(Accept {
                    slug: slug.to_string(),
                    number: i.number,
                    actor: Some(actor),
                    has_access,
                    hidden,
                });
                if has_access {
                    continue;
                }
            }
        }
        if i.association == "CONTRIBUTOR" {
            hidden.push((
                slug.to_string(),
                i.login.clone(),
                gh::membership_hidden(http, api, slug, &i.login),
            ));
        }
    }
    (accept, hidden)
}

fn file(
    e: &Effects,
    s: &EffectSpec,
    labels: impl Fn(&BTreeMap<String, String>, &Filing) -> (String, String),
) -> Result<String, String> {
    use gh_intake::real::Filed;
    let p: Pinned<Filing> = parse(&s.input)?;
    let known = gh_intake::real::by_ref_on(
        &spira_store::lc_call::LcClient::socket(&e.world.lc_socket),
        &p.act.ext_ref,
    )?;
    // A reopen's filing succeeds the beads it names; any other bead means it is already filed.
    if let Some(held) = known
        .iter()
        .find(|k| k.ext_ref == p.act.ext_ref && !p.act.reopen_of.contains(&k.id))
    {
        return Err(format!(
            "{} is already in the store as {} — refusing a second bead",
            p.act.ext_ref, held.id
        ));
    }
    let (labels, priority) = labels(&p.cfg, &p.act);
    let store = gh_intake::real::RealBd {
        lc: Some(spira_store::lc_call::LcClient::socket(&e.world.lc_socket)),
    };
    match store.create_or_refused(
        &p.act.title,
        &p.act.ext_ref,
        &labels,
        &priority,
        p.act.body.as_bytes(),
    ) {
        Ok(Filed::Id(_)) => Ok(format!("filed {}", p.act.ext_ref)),
        Ok(Filed::Refused(refused)) => {
            serde_json::to_string(&DoorRefused { refused }).map_err(|e| e.to_string())
        }
        Err(why) => Err(not_created(&p.act.ext_ref, &why)),
    }
}

/// `intake.gh.file_work`: a work bead for a trusted issue, an error when its ref is already filed.
pub fn run_file_work(e: &Effects, _key: &str, s: &EffectSpec) -> Result<String, String> {
    file(e, s, |cfg, f| {
        (
            gh::work_labels(
                get(cfg, "SPIRA_SCOPE_LABEL"),
                get(cfg, "SPIRA_SKULD_LABEL"),
                &f.bead_repo,
            ),
            get(cfg, "SPIRA_GH_INTAKE_PRIORITY").to_string(),
        )
    })
}

/// `intake.gh.file_untrusted`: the untrusted record, refused when it already exists.
pub fn run_file_untrusted(e: &Effects, _key: &str, s: &EffectSpec) -> Result<String, String> {
    file(e, s, |_, _| {
        (gh::UNTRUSTED_LABEL.to_string(), "4".to_string())
    })
}

/// `intake.gh.note_seen`: the re-ingest note on the bead already tracking the ref.
pub fn run_note_seen(_: &Effects, _key: &str, s: &EffectSpec) -> Result<String, String> {
    use gh_intake::ports::Bd;
    let p: Pinned<Note> = parse(&s.input)?;
    bd()?
        .note(&p.act.id, &p.act.text)
        .then(|| format!("noted {}", p.act.id))
        .ok_or_else(|| format!("could not note {}", p.act.id))
}

/// `intake.gh.close_promoted`: closes the untrusted record through the lifecycle machine.
pub fn run_close_promoted(_: &Effects, _key: &str, s: &EffectSpec) -> Result<String, String> {
    use gh_intake::ports::Bd;
    let p: Pinned<Close> = parse(&s.input)?;
    bd()?
        .close(&p.act.id, &p.act.reason)
        .then(|| format!("closed {}", p.act.id))
        .ok_or_else(|| format!("could not close {}", p.act.id))
}

/// `intake.gh.digest`: one operator note per slug listing its new untrusted issues.
pub fn run_digest(_: &Effects, _key: &str, s: &EffectSpec) -> Result<String, String> {
    use gh_intake::ports::Mail;
    let p: Pinned<Digest> = parse(&s.input)?;
    if p.act.items.is_empty() {
        return Err("an empty digest is not sent".into());
    }
    let subject = gh::digest_subject(p.act.items.len(), &p.act.slug);
    mail(&p.cfg)
        .send_operator_note(&subject, gh::render_digest(&p.act.items).as_bytes())
        .then(|| subject.clone())
        .ok_or_else(|| format!("could not send: {subject}"))
}

/// `intake.gh.unverifiable`: the operator note naming a login whose membership GitHub hides.
pub fn run_unverifiable(_: &Effects, _key: &str, s: &EffectSpec) -> Result<String, String> {
    use gh_intake::ports::Mail;
    let p: Pinned<Unverifiable> = parse(&s.input)?;
    let (subject, body) = gh::unverifiable_note(&p.act.login, &p.act.slug);
    mail(&p.cfg)
        .send_operator_note(&subject, body.as_bytes())
        .then(|| subject.clone())
        .ok_or_else(|| format!("could not send: {subject}"))
}

/// `intake.gh.publish`: the issues that changed, each retained on its own topic.
pub fn run_publish(e: &Effects, _key: &str, s: &EffectSpec) -> Result<String, String> {
    e.issue_publish(&s.input)
}

/// An issue that changed is retained on `issue/<repo>/<n>`.
pub fn declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{Declared, Delivery};
    vec![Declared {
        delivers: Delivery::Topic {
            family: "issue/<repo>/<n>",
            sample: "issue/probe/1",
        },
        drive: |h, _| crate::compose::publish_topic(h, PUBLISH, "issue/probe/1"),
    }]
}

#[cfg(test)]
mod tests {
    use super::*;
    use gh_intake::ports::Http;
    use std::collections::HashMap;

    struct Fake(HashMap<String, (u16, Vec<u8>)>);
    impl Http for Fake {
        fn get(&self, url: &str, _t: u64) -> Result<(u16, Vec<u8>), String> {
            self.0
                .get(url)
                .cloned()
                .ok_or_else(|| format!("no fixture for {url}"))
        }
    }

    fn contributor(login: &str) -> gh_intake::model::GhIssue {
        let page = format!(
            r#"[{{"number":348,"title":"t","body":"b","user":{{"login":"{login}","type":"User"}},"labels":[],"author_association":"CONTRIBUTOR"}}]"#
        );
        gh_intake::model::parse_issues_page(page.as_bytes())
            .unwrap()
            .remove(0)
    }

    fn issue(n: u64) -> gh_intake::model::GhIssue {
        let page = format!(
            r#"[{{"number":{n},"title":"t","body":"b","user":{{"login":"a","type":"User"}},"labels":[],"author_association":"NONE"}}]"#
        );
        gh_intake::model::parse_issues_page(page.as_bytes())
            .unwrap()
            .remove(0)
    }

    fn row(id: &str, ext: &str) -> gh_intake::store::KnownRef {
        gh_intake::store::KnownRef {
            id: id.into(),
            ext_ref: ext.into(),
            labels: vec![],
        }
    }

    #[test_id(tnj050b)]
    #[test]
    fn known_for_asks_one_point_lookup_per_ref_of_each_unseen_issue_and_lists_nothing() {
        let asked = std::cell::RefCell::new(vec![]);
        let by_ref = |r: &str| {
            asked.borrow_mut().push(r.to_string());
            Ok(if r == "github:acme/widgets#7" {
                vec![row("b-1", r), row("b-x", "github:acme/widgets#70")]
            } else {
                vec![]
            })
        };
        let got = known_for(
            "acme/widgets",
            &[issue(3), issue(7)],
            Some(&vec![3]),
            Some(&vec![]),
            &by_ref,
        )
        .unwrap();
        assert_eq!(
            *asked.borrow(),
            ["github:acme/widgets#7", "github-untrusted:acme/widgets#7"]
        );
        assert_eq!(
            got.iter().map(|k| k.id.as_str()).collect::<Vec<_>>(),
            ["b-1"]
        );
    }

    #[test_id(t89f2j6)]
    #[test]
    fn decide_over_known_for_notes_a_tracked_ref_and_refiles_no_untrusted_record() {
        let by_ref = |r: &str| {
            Ok(match r {
                "github:acme/widgets#7" => vec![row("b-7", r)],
                "github-untrusted:acme/widgets#8" => vec![row("u-8", r)],
                _ => vec![],
            })
        };
        let list = vec![issue(7), issue(8)];
        let store = known_for(
            "acme/widgets",
            &list,
            Some(&vec![1]),
            Some(&vec![]),
            &by_ref,
        )
        .unwrap();
        let pages = BTreeMap::from([(
            "acme/widgets".to_string(),
            Pages::Issues(
                list.into_iter()
                    .map(|i| GhIssue {
                        number: i.number,
                        title: i.title,
                        body: i.body,
                        author: i.login,
                        is_pr: false,
                        reopened: false,
                    })
                    .collect(),
            ),
        )]);
        let targets = vec![Target {
            slug: "acme/widgets".into(),
            bead_repo: "r".into(),
            root_ok: true,
            existing_issues: Some(ExistingIssues::FromNow),
        }];
        let snap = Snapshot {
            halted: false,
            targets,
            store,
            now: 0,
            pages,
            accept: vec![],
            contributor_hidden: vec![],
            reopens: vec![],
            closed: vec![],
            offline: false,
        };
        let carry = Carry {
            seen: BTreeMap::from([("acme/widgets".to_string(), vec![1])]),
            ..Carry::default()
        };
        let (_, acts, _) = decide(&carry, &snap);
        assert_eq!(
            acts.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
            [NOTE_SEEN]
        );
    }

    #[test_id(tbmv4vd)]
    #[test]
    fn known_for_asks_nothing_on_a_slugs_first_read() {
        let by_ref =
            |_: &str| -> Result<Vec<gh_intake::store::KnownRef>, String> { panic!("asked") };
        assert!(known_for("acme/widgets", &[issue(1)], None, None, &by_ref)
            .unwrap()
            .is_empty());
    }

    #[test_id(t0e15x4)]
    #[test]
    fn known_for_surfaces_a_failed_lookup() {
        let by_ref = |_: &str| Err("deadline".to_string());
        assert_eq!(
            known_for(
                "acme/widgets",
                &[issue(1)],
                Some(&vec![]),
                Some(&vec![]),
                &by_ref
            )
            .unwrap_err(),
            "deadline"
        );
    }

    /// As the real registry does, answers a checkout for any name, the empty one included.
    struct AnyRoot;
    impl gh_intake::ports::Repo for AnyRoot {
        fn root_with_git(&self, _: &str) -> Option<String> {
            Some("repos/home".into())
        }
        fn forge_slug(&self, _: &str) -> Option<String> {
            None
        }
        fn all_names(&self) -> Vec<String> {
            vec![]
        }
        fn existing_issues(&self, _: &str) -> Result<Option<ExistingIssues>, String> {
            Ok(Some(ExistingIssues::File))
        }
    }

    #[test_id(tvuq554)]
    #[test]
    fn an_explicit_slug_with_an_empty_bead_repo_is_refused_by_key_and_handles_no_issue() {
        let cfg = BTreeMap::from([
            (
                "SPIRA_GH_INTAKE_REPO".to_string(),
                "acme/widgets".to_string(),
            ),
            ("SPIRA_GH_INTAKE_BEAD_REPO".to_string(), String::new()),
        ]);
        let target = explicit_target(&AnyRoot, &cfg).unwrap();
        assert!(!target.root_ok, "{target:?}");
        let list = vec![GhIssue {
            number: 7,
            title: "t".into(),
            body: "b".into(),
            author: "a".into(),
            is_pr: false,
            reopened: false,
        }];
        let pages = BTreeMap::from([("acme/widgets".to_string(), Pages::Issues(list))]);
        let accept = vec![Accept {
            slug: "acme/widgets".into(),
            number: 7,
            actor: None,
            has_access: true,
            hidden: false,
        }];
        let snap = Snapshot {
            halted: false,
            targets: vec![target],
            store: vec![],
            now: 0,
            pages,
            accept,
            contributor_hidden: vec![],
            reopens: vec![],
            closed: vec![],
            offline: false,
        };
        let carry = Carry {
            seen: BTreeMap::from([("acme/widgets".to_string(), vec![1])]),
            ..Carry::default()
        };

        let (next, acts, refused) = decide(&carry, &snap);

        assert!(!acts.iter().any(|a| a.name == FILE_WORK), "{acts:?}");
        assert_eq!(next.seen, carry.seen);
        assert!(
            refused
                .as_deref()
                .is_some_and(|l| l.contains("SPIRA_GH_INTAKE_BEAD_REPO is empty")),
            "{refused:?}"
        );
        let held = standing(&carry.watch, &snap, refused.as_deref(), None, &next);
        assert_eq!(
            held.iter().map(|h| h.subject.as_str()).collect::<Vec<_>>(),
            ["acme/widgets"],
            "the condition's topic needs a name"
        );
    }

    #[test_id(tbikrn7)]
    #[test]
    fn a_contributor_with_write_access_is_admitted_as_an_author() {
        let api = "https://api.example";
        let http = Fake(HashMap::from([
            (format!("{api}/orgs/acme/members/rgantt"), (404, vec![])),
            (
                format!("{api}/repos/acme/widgets/collaborators/rgantt/permission"),
                (200, br#"{"permission":"admin"}"#.to_vec()),
            ),
        ]));
        let (accept, hidden) = trust_answers(
            &http,
            api,
            "acme/widgets",
            &[contributor("rgantt")],
            Some(&vec![]),
            None,
        );
        assert_eq!(accept.len(), 1);
        assert!(accept[0].actor.is_none() && accept[0].has_access && !accept[0].hidden);
        assert!(hidden.is_empty());
    }

    #[test_id(t0lniff)]
    #[test]
    fn a_contributor_without_access_stays_a_hidden_member_question() {
        let api = "https://api.example";
        let http = Fake(HashMap::from([(
            format!("{api}/orgs/acme/members/rgantt"),
            (404, vec![]),
        )]));
        let (accept, hidden) = trust_answers(
            &http,
            api,
            "acme/widgets",
            &[contributor("rgantt")],
            Some(&vec![]),
            None,
        );
        assert!(accept.is_empty());
        assert_eq!(hidden.len(), 1);
    }

    fn bead(id: &str, state: &str, updated_at: u64) -> KnownRef {
        KnownRef {
            id: id.into(),
            ext_ref: "github:acme/widgets#7".into(),
            labels: vec!["spira".into()],
            state: state.into(),
            updated_at,
        }
    }

    /// #7, seen and reopened at 500 by `maintainer`, over `store`.
    fn reopened_world(store: Vec<KnownRef>, has_access: bool) -> (Carry, Snapshot) {
        let list = vec![GhIssue {
            number: 7,
            title: "t".into(),
            body: "b".into(),
            author: "a".into(),
            is_pr: false,
            reopened: true,
        }];
        let reopens = vec![Reopened {
            slug: "acme/widgets".into(),
            number: 7,
            at: 500,
            at_text: "2026-01-02T03:04:05Z".into(),
            actor: "maintainer".into(),
            has_access,
            hidden: false,
            comments: vec![(
                "reporter".into(),
                "2026-01-02T03:00:00Z".into(),
                "still broken".into(),
            )],
        }];
        let targets = vec![Target {
            slug: "acme/widgets".into(),
            bead_repo: "r".into(),
            root_ok: true,
            existing_issues: Some(ExistingIssues::FromNow),
        }];
        let pages = BTreeMap::from([("acme/widgets".to_string(), Pages::Issues(list))]);
        let snap = Snapshot {
            halted: false,
            targets,
            store,
            now: 0,
            pages,
            accept: vec![],
            contributor_hidden: vec![],
            reopens,
            closed: vec![],
            offline: false,
        };
        (
            Carry {
                seen: BTreeMap::from([("acme/widgets".to_string(), vec![7])]),
                ..Carry::default()
            },
            snap,
        )
    }

    fn act_of<T: serde::de::DeserializeOwned>(spec: &EffectSpec) -> T {
        serde_json::from_str(&spec.input).unwrap()
    }

    fn kinds(acts: &[EffectSpec]) -> Vec<&str> {
        acts.iter().map(|a| a.name.as_str()).collect()
    }

    #[test_id(tnrr8o7)]
    #[test]
    fn a_seen_issue_reopened_after_its_beads_settled_is_filed_once_naming_them() {
        let (carry, snap) = reopened_world(
            vec![bead("sp-b", "LANDED", 400), bead("sp-a", "DONE", 300)],
            true,
        );

        let (_, acts, _) = decide(&carry, &snap);

        assert_eq!(kinds(&acts), [FILE_WORK]);
        assert_eq!(acts[0].key, "github:acme/widgets#7@sp-b");
        let filing: Filing = act_of(&acts[0]);
        assert_eq!(
            (filing.ext_ref.as_str(), filing.reopen_of),
            (
                "github:acme/widgets#7",
                vec!["sp-a".to_string(), "sp-b".to_string()]
            )
        );
        assert!(
            filing
                .body
                .contains("Reopened by maintainer at 2026-01-02T03:04:05Z; earlier: sp-a, sp-b")
                && filing.body.contains("still broken"),
            "{}",
            filing.body
        );
    }

    #[test_id(tgyrv9v)]
    #[test]
    fn the_new_bead_in_the_store_stops_the_reopen_being_filed_again() {
        let (carry, snap) = reopened_world(vec![bead("sp-a", "LANDED", 400)], true);
        let (next, acts, _) = decide(&carry, &snap);
        assert_eq!(kinds(&acts), [FILE_WORK]);
        let (_, after) = reopened_world(
            vec![bead("sp-a", "LANDED", 400), bead("sp-new", "READY", 600)],
            true,
        );

        let (settled, acts, _) = decide(&next, &after);

        assert!(acts.is_empty(), "{:?}", kinds(&acts));
        assert_eq!(settled.seen["acme/widgets"], [7]);
        assert!(settled.filing.is_empty(), "{settled:?}");
    }

    #[test_id(tzd38i5)]
    #[test]
    fn a_seen_reopened_issue_with_a_bead_in_flight_draws_no_act_and_no_note() {
        let (carry, snap) = reopened_world(
            vec![bead("sp-a", "LANDED", 400), bead("sp-new", "WORKING", 300)],
            true,
        );

        let (_, acts, _) = decide(&carry, &snap);

        assert!(acts.is_empty(), "{:?}", kinds(&acts));
    }

    #[test_id(tnqmkrw)]
    #[test]
    fn an_untrusted_reopen_is_recorded_and_digested_once() {
        let (carry, snap) = reopened_world(vec![bead("sp-a", "LANDED", 400)], false);

        let (next, acts, _) = decide(&carry, &snap);

        assert_eq!(kinds(&acts), [FILE_UNTRUSTED, DIGEST]);
        let digest: Digest = act_of(&acts[1]);
        assert_eq!(
            digest
                .items
                .iter()
                .map(|i| (i.0, i.1.as_str()))
                .collect::<Vec<_>>(),
            [(7, "maintainer")]
        );
        let (_, again, _) = decide(&next, &snap);
        assert_eq!(
            kinds(&again),
            [FILE_UNTRUSTED],
            "asked again until the store shows it, with no second digest"
        );
        let mut recorded = snap.clone();
        recorded.store.push(KnownRef {
            ext_ref: "github-untrusted:acme/widgets#7".into(),
            ..bead("u-7", "", 0)
        });
        assert!(decide(&next, &recorded).1.is_empty());
    }

    struct States(
        &'static [(&'static str, &'static str, u64)],
        std::cell::RefCell<Vec<String>>,
    );
    impl gh_intake::ports::Lifecycle for States {
        fn bead(&self, id: &str) -> Result<Option<gh_intake::ports::LcBead>, String> {
            self.1.borrow_mut().push(id.to_string());
            let (_, state, at) = self
                .0
                .iter()
                .find(|b| b.0 == id)
                .ok_or("the machine did not answer")?;
            Ok(Some(gh_intake::ports::LcBead {
                state: state.to_string(),
                updated_at: *at,
                ..Default::default()
            }))
        }
    }

    fn reopened_issue(n: u64) -> gh_intake::model::GhIssue {
        gh_intake::model::GhIssue {
            reopened: true,
            ..issue(n)
        }
    }

    fn reopen_pages() -> Fake {
        let url = |what: &str| {
            format!("https://api.example/repos/acme/widgets/issues/7/{what}?per_page=100&page=1")
        };
        Fake(HashMap::from([
            (url("events"), (200, br#"[{"event":"closed","created_at":"1970-01-01T00:05:00Z"},{"event":"reopened","created_at":"1970-01-01T00:10:00Z","actor":{"login":"maintainer"}}]"#.to_vec())),
            (url("comments"), (200, br#"[{"user":{"login":"a"},"created_at":"1970-01-01T00:04:00Z","body":"old"},{"user":{"login":"b"},"created_at":"1970-01-01T00:09:00Z","body":"new"}]"#.to_vec())),
            ("https://api.example/orgs/acme/members/maintainer".to_string(), (204, vec![])),
        ]))
    }

    fn rows(ids: &[&str]) -> Vec<KnownRef> {
        ids.iter().map(|id| bead(id, "", 0)).collect()
    }

    #[test_id(tgn5kby)]
    #[test]
    fn the_probe_reads_the_record_and_the_accept_actor_of_a_labelled_recorded_issue() {
        let api = "https://api.example";
        let http = Fake(HashMap::from([
            (format!("{api}/repos/acme/widgets/issues/7/events"), (200, br#"[{"event":"labeled","label":{"name":"spira:accept"},"actor":{"login":"maintainer"}}]"#.to_vec())),
            (format!("{api}/orgs/acme/members/maintainer"), (204, vec![])),
        ]));
        let labelled = gh_intake::model::GhIssue {
            labels: vec!["spira:accept".into()],
            ..issue(7)
        };
        let by_ref = |r: &str| {
            Ok(if r == "github-untrusted:acme/widgets#7" {
                vec![row("u-7", r)]
            } else {
                vec![]
            })
        };
        let input: ObserveInput = serde_json::from_str(
            r#"{"cfg":{},"seen":{"acme/widgets":[7]},"untrusted":{"acme/widgets":[7]}}"#,
        )
        .unwrap();

        let read = read_slug(
            &http,
            api,
            "acme/widgets",
            vec![labelled],
            &input,
            &by_ref,
            &States(&[], Default::default()),
        )
        .unwrap();

        assert_eq!(
            read.store.iter().map(|k| k.id.as_str()).collect::<Vec<_>>(),
            ["u-7"]
        );
        assert_eq!(
            read.accept
                .iter()
                .map(|a| (a.actor.as_deref(), a.has_access))
                .collect::<Vec<_>>(),
            [(Some("maintainer"), true)]
        );
    }

    #[test_id(tn43g1b)]
    #[test]
    fn known_for_asks_about_a_seen_number_once_it_is_reopened() {
        let by_ref = |r: &str| {
            Ok(if r == "github:acme/widgets#7" {
                vec![row("sp-a", r)]
            } else {
                vec![]
            })
        };
        let got = known_for(
            "acme/widgets",
            &[issue(3), reopened_issue(7)],
            Some(&vec![3, 7]),
            Some(&vec![]),
            &by_ref,
        )
        .unwrap();
        assert_eq!(
            got.iter().map(|k| k.id.as_str()).collect::<Vec<_>>(),
            ["sp-a"]
        );
    }

    #[test_id(ta20h81)]
    #[test]
    fn the_probe_answers_a_settled_reopen_with_its_actor_access_and_the_comments_since_the_close() {
        let mut store = rows(&["sp-a"]);
        let lc = States(&[("sp-a", "LANDED", 400)], Default::default());

        let got = reopen_answers(
            &reopen_pages(),
            "https://api.example",
            "acme/widgets",
            &[reopened_issue(7)],
            &mut store,
            &lc,
        )
        .unwrap();

        assert_eq!(
            (store[0].state.as_str(), store[0].updated_at),
            ("LANDED", 400)
        );
        let [r] = &got[..] else { panic!("{got:?}") };
        assert_eq!(
            (r.at, r.actor.as_str(), r.has_access, r.hidden),
            (600, "maintainer", true, false)
        );
        assert_eq!(
            r.comments.iter().map(|c| c.2.as_str()).collect::<Vec<_>>(),
            ["new"]
        );
    }

    #[test_id(tyd2mc9)]
    #[test]
    fn the_probe_asks_github_nothing_while_a_bead_is_in_flight_and_nothing_at_all_for_an_unreopened_issue(
    ) {
        let http = Fake(HashMap::new());
        let lc = States(&[("sp-a", "SUBMITTED", 400)], Default::default());
        assert!(reopen_answers(
            &http,
            "https://api.example",
            "acme/widgets",
            &[reopened_issue(7)],
            &mut rows(&["sp-a"]),
            &lc
        )
        .unwrap()
        .is_empty());
        lc.1.borrow_mut().clear();
        assert!(reopen_answers(
            &http,
            "https://api.example",
            "acme/widgets",
            &[issue(7)],
            &mut rows(&["sp-a"]),
            &lc
        )
        .unwrap()
        .is_empty());
        assert!(lc.1.borrow().is_empty());
    }

    #[test_id(t6yafi2)]
    #[test]
    fn a_lifecycle_read_that_fails_fails_the_probe_naming_the_bead() {
        let lc = States(&[], Default::default());
        let why = reopen_answers(
            &reopen_pages(),
            "https://api.example",
            "acme/widgets",
            &[reopened_issue(7)],
            &mut rows(&["sp-gone"]),
            &lc,
        )
        .unwrap_err();
        assert!(why.contains("sp-gone"), "{why}");
    }

    #[test_id(tp62gdn)]
    #[test]
    fn a_settled_bead_without_the_scope_label_is_not_unclaimable() {
        let bare = |id: &str, state: &str| KnownRef {
            labels: vec![],
            ..bead(id, state, 0)
        };
        let (_, snap) = reopened_world(vec![bare("sp-a", "LANDED"), bare("sp-b", "READY")], true);
        assert_eq!(unclaimable(&snap, "spira"), ["sp-b github:acme/widgets#7"]);
    }

    #[test_id(t2lm0gx)]
    #[test]
    fn a_refused_reopen_filing_is_held_under_the_ref_and_not_the_effect_key() {
        let (_, snap) = reopened_world(vec![bead("sp-a", "LANDED", 400)], true);
        let task = IntakeGh {
            config: BTreeMap::new(),
        };
        let seen_world = serde_json::to_string(&snap).unwrap();
        let baseline = Snapshot {
            pages: BTreeMap::from([(
                "acme/widgets".to_string(),
                Pages::Issues(vec![GhIssue {
                    number: 7,
                    title: "t".into(),
                    body: "b".into(),
                    author: "a".into(),
                    is_pr: false,
                    reopened: false,
                }]),
            )]),
            store: vec![],
            reopens: vec![],
            ..snap
        };
        let mut rig = crate::watch_topics::fired(
            task.registration(),
            IntakeGh::boot(),
            OBSERVE,
            serde_json::to_string(&baseline).unwrap(),
        )
        .double(OBSERVE, move |_| Ok(seen_world.clone()))
        .double(FILE_WORK, |_| Err("refusing: no".into()))
        .double(WATCH_PUBLISH, |_| Ok(String::new()));
        woken(&mut rig, 3);
        let changes = crate::watch_topics::asked(&rig);
        let [change] = &changes[..] else {
            panic!("one publish: {changes:?}")
        };
        let text = &change.set["r"].text;
        assert!(
            text.contains("cannot file github:acme/widgets#7: ") && !text.contains("@sp-a"),
            "{text}"
        );
    }

    #[test_id(tli1zoo)]
    #[test]
    fn a_hidden_reopen_actor_is_told_once_and_not_again_while_the_reopen_stays_settled() {
        let (carry, mut snap) = reopened_world(vec![bead("sp-a", "LANDED", 400)], false);
        snap.reopens[0].hidden = true;
        let (next, first, _) = decide(&carry, &snap);
        assert_eq!(kinds(&first), [UNVERIFIABLE, FILE_UNTRUSTED, DIGEST]);
        assert_eq!(
            kinds(&decide(&next, &snap).1),
            [FILE_UNTRUSTED],
            "not while the record is awaited"
        );
        snap.store.push(KnownRef {
            ext_ref: "github-untrusted:acme/widgets#7".into(),
            ..bead("u-7", "", 0)
        });
        let (settled, recorded, _) = decide(&next, &snap);
        assert!(recorded.is_empty(), "{:?}", kinds(&recorded));
        assert!(decide(&settled, &snap).1.is_empty());
    }

    #[test_id(tp9hx8p)]
    #[test]
    fn a_trusted_reopen_closes_an_untrusted_record_naming_the_actor() {
        let (carry, mut snap) = reopened_world(vec![bead("sp-a", "LANDED", 400)], true);
        snap.store.push(KnownRef {
            ext_ref: "github-untrusted:acme/widgets#7".into(),
            ..bead("u-7", "", 0)
        });

        let (_, acts, _) = decide(&carry, &snap);

        assert_eq!(kinds(&acts), [CLOSE_PROMOTED, FILE_WORK]);
        let close: Close = act_of(&acts[0]);
        assert_eq!(
            (
                close.id.as_str(),
                close.reason.contains("reopened") && close.reason.contains("maintainer")
            ),
            ("u-7", true),
            "{}",
            close.reason
        );
    }

    #[test_id(t25sgeh)]
    #[test]
    fn a_reopen_github_would_not_answer_for_changes_nothing_until_it_does() {
        for seen in [vec![7], vec![]] {
            let (_, mut snap) = reopened_world(vec![bead("sp-a", "LANDED", 400)], true);
            snap.reopens.clear();
            let pending = BTreeMap::from([("acme/widgets".to_string(), vec![7])]);
            let refusal = Refusal {
                bead_repo: "r".into(),
                why: "refusing".into(),
                at: 1,
                door: true,
            };
            let carry = Carry {
                seen: BTreeMap::from([("acme/widgets".to_string(), seen)]),
                filing: pending.clone(),
                digested: pending.clone(),
                refused: BTreeMap::from([("github:acme/widgets#7".to_string(), refusal)]),
                ..Carry::default()
            };

            let (next, acts, _) = decide(&carry, &snap);

            assert!(acts.is_empty(), "{:?}", kinds(&acts));
            assert_eq!(
                (next.seen, next.filing, next.digested, next.refused),
                (carry.seen, carry.filing, carry.digested, carry.refused)
            );
        }
    }

    #[test_id(txl6tsf)]
    #[test]
    fn a_reopened_issues_page_is_read_by_the_probe_into_a_filing() {
        let page = br#"[{"number":7,"title":"t","body":"b","state_reason":"reopened","user":{"login":"a"},"labels":[],"author_association":"NONE"}]"#;
        let mut http = reopen_pages();
        http.0.insert(
            "https://api.example/repos/acme/widgets/issues?state=open&per_page=100&page=1".into(),
            (200, page.to_vec()),
        );
        let issues = gh::fetch_open_issues(&http, "https://api.example", "acme/widgets").unwrap();
        let by_ref = |r: &str| {
            Ok(if r == "github:acme/widgets#7" {
                vec![gh_intake::store::KnownRef {
                    labels: vec!["spira".into()],
                    ..row("sp-a", r)
                }]
            } else {
                vec![]
            })
        };
        let lc = States(&[("sp-a", "LANDED", 400)], Default::default());
        let input: ObserveInput = serde_json::from_str(
            r#"{"cfg":{},"seen":{"acme/widgets":[7]},"untrusted":{"acme/widgets":[]}}"#,
        )
        .unwrap();

        let read = read_slug(
            &http,
            "https://api.example",
            "acme/widgets",
            issues,
            &input,
            &by_ref,
            &lc,
        )
        .unwrap();

        let (carry, base) = reopened_world(vec![], true);
        let snap = Snapshot {
            store: read.store,
            accept: read.accept,
            contributor_hidden: read.contributor_hidden,
            reopens: read.reopens,
            closed: vec![],
            pages: BTreeMap::from([("acme/widgets".to_string(), Pages::Issues(read.issues))]),
            ..base
        };
        let (_, acts, _) = decide(&carry, &snap);
        assert_eq!(kinds(&acts), [FILE_WORK]);
        assert_eq!(act_of::<Filing>(&acts[0]).reopen_of, ["sp-a"]);
    }

    /// The store holds the settled `sp-a` and, filed since, `sp-new`.
    fn two_beads(
        argv: &[String],
    ) -> Option<Result<spira_store::lc_call::Reply, spira_store::lc_call::LcError>> {
        assert_eq!(argv[..2], ["content", "ref"]);
        let out = r#"[{"id":"sp-a","external_ref":"github:acme/widgets#7"},{"id":"sp-new","external_ref":"github:acme/widgets#7"}]"#;
        Some(Ok(spira_store::lc_call::Reply {
            code: 0,
            out: out.into(),
            err: String::new(),
            read_ended: false,
        }))
    }

    #[test_id(ta74ez9)]
    #[test]
    fn a_reopen_filing_is_refused_when_the_store_holds_a_bead_it_does_not_name() {
        let filing = Filing {
            title: "t".into(),
            ext_ref: "github:acme/widgets#7".into(),
            bead_repo: "r".into(),
            body: "b".into(),
            reopen_of: vec!["sp-a".into()],
        };
        let input = serde_json::json!({ "cfg": {}, "act": filing }).to_string();
        let _held = spira_store::lc_call::ThreadReads::begin(two_beads);

        let got = run_file_work(
            &Effects::default(),
            "k",
            &EffectSpec::keyed(FILE_WORK, "k", input, 1_000),
        );

        let why = got.expect_err("a second bead for the same reopen");
        assert!(why.contains("sp-new") && why.contains("refusing"), "{why}");
    }

    const SHA: &str = "32167012aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn page_of(numbers: &[(u64, bool)]) -> Pages {
        Pages::Issues(
            numbers
                .iter()
                .map(|(n, reopened)| GhIssue {
                    number: *n,
                    title: "t".into(),
                    body: "b".into(),
                    author: "a".into(),
                    is_pr: false,
                    reopened: *reopened,
                })
                .collect(),
        )
    }

    fn tick(pages: Pages, closed: Vec<Closed>) -> Snapshot {
        let targets = vec![Target {
            slug: "acme/widgets".into(),
            bead_repo: "r".into(),
            root_ok: true,
            existing_issues: Some(ExistingIssues::FromNow),
        }];
        Snapshot {
            halted: false,
            targets,
            store: vec![],
            now: 1_000,
            pages: BTreeMap::from([("acme/widgets".to_string(), pages)]),
            accept: vec![],
            contributor_hidden: vec![],
            reopens: vec![],
            closed,
            offline: false,
        }
    }

    /// A carry that has seen every number used here, so only the topics have anything to say.
    fn holding_open(open: &[u64]) -> Carry {
        Carry {
            seen: BTreeMap::from([("acme/widgets".to_string(), vec![7, 9, 11, 12])]),
            open: BTreeMap::from([("acme/widgets".to_string(), open.to_vec())]),
            ..Carry::default()
        }
    }

    fn closed_seven() -> Closed {
        Closed {
            slug: "acme/widgets".into(),
            number: 7,
            reason: "completed".into(),
            commit: SHA.into(),
            pr: Some(681),
            at: 900,
            gone: false,
        }
    }

    fn published(acts: &[EffectSpec]) -> Vec<serde_json::Value> {
        acts.iter()
            .filter(|a| a.name == PUBLISH)
            .map(act_of)
            .collect()
    }

    #[test_id(tf1dd1g)]
    #[test]
    fn an_issue_that_closed_opened_or_reopened_is_published_once_on_its_own_topic() {
        let (next, acts, _) = decide(
            &holding_open(&[7, 9]),
            &tick(
                page_of(&[(9, false), (11, false), (12, true)]),
                vec![closed_seven()],
            ),
        );

        let value = |state: &str, reason: &str, commit: &str, pr: Option<u64>, at: u64| serde_json::json!({ "state": state, "reason": reason, "commit": commit, "pr": pr, "at": at });
        let want = serde_json::json!({
            "issue/r/7": value("CLOSED", "completed", SHA, Some(681), 900),
            "issue/r/11": value("OPEN", "", "", None, 1_000),
            "issue/r/12": value("REOPENED", "reopened", "", None, 1_000),
        });
        assert_eq!(published(&acts), [want]);
        let spec = acts.iter().find(|a| a.name == PUBLISH).unwrap();
        assert_eq!(
            spec.key,
            format!("intake.gh:publish:1000:{:016x}", fnv1a(&spec.input))
        );
        assert_eq!(next.open["acme/widgets"], [9, 11, 12]);
    }

    #[test_id(tqh97x8)]
    #[test]
    fn an_unchanged_open_set_publishes_nothing_and_changes_no_state() {
        let page = || tick(page_of(&[(9, false), (11, false)]), vec![]);
        let (first, acts, _) = decide(&holding_open(&[9]), &page());
        assert_eq!(published(&acts).len(), 1);

        let (second, acts, _) = decide(&first, &page());

        assert!(published(&acts).is_empty(), "{:?}", kinds(&acts));
        assert_eq!(second, first);
    }

    #[test_id(t20kcbq)]
    #[test]
    fn the_first_read_of_a_slug_records_its_open_set_and_publishes_nothing() {
        let (next, acts, _) = decide(
            &Carry::default(),
            &tick(page_of(&[(12, true), (9, false)]), vec![closed_seven()]),
        );

        assert_eq!(next.open.get("acme/widgets"), Some(&vec![9, 12]));
        assert!(published(&acts).is_empty(), "{:?}", kinds(&acts));
    }

    /// A first read of #9 (a trusted author) and #11 (a stranger) under `existing`.
    fn unread(existing_issues: Option<ExistingIssues>) -> Snapshot {
        let mut snap = tick(page_of(&[(9, false), (11, false)]), vec![]);
        snap.targets[0].existing_issues = existing_issues;
        snap.accept = vec![Accept {
            slug: "acme/widgets".into(),
            number: 9,
            actor: None,
            has_access: true,
            hidden: false,
        }];
        snap
    }

    #[test_id(tc21b3w)]
    #[test]
    fn a_first_read_with_the_choice_file_triages_every_open_issue_in_that_pass() {
        let (next, acts, _) = decide(&Carry::default(), &unread(Some(ExistingIssues::File)));

        assert_eq!(kinds(&acts), [FILE_WORK, FILE_UNTRUSTED, DIGEST]);
        assert_eq!(
            (
                act_of::<Filing>(&acts[0]).ext_ref.as_str(),
                act_of::<Filing>(&acts[1]).ext_ref.as_str()
            ),
            ("github:acme/widgets#9", "github-untrusted:acme/widgets#11")
        );
        assert_eq!(
            (
                next.seen["acme/widgets"].clone(),
                next.filing["acme/widgets"].clone()
            ),
            (vec![], vec![9, 11]),
            "unseen until the store shows each"
        );
        assert_eq!(next.open["acme/widgets"], [9, 11]);
    }

    #[test_id(ta298uo)]
    #[test]
    fn a_slug_already_read_is_read_the_same_whatever_its_choice() {
        let carry = Carry {
            seen: BTreeMap::from([("acme/widgets".to_string(), vec![9])]),
            ..Carry::default()
        };
        let want = decide(&carry, &unread(Some(ExistingIssues::FromNow)));
        for existing in [Some(ExistingIssues::File), None] {
            let got = decide(&carry, &unread(existing));
            assert_eq!(
                (&got.0, &got.1, &got.2),
                (&want.0, &want.1, &want.2),
                "{existing:?}"
            );
        }
        assert_eq!(kinds(&want.1), [FILE_UNTRUSTED, DIGEST]);
    }

    /// Registered names with their slugs and recorded choices; a name with none cannot be read.
    struct Registered(&'static [(&'static str, &'static str, Option<Option<ExistingIssues>>)]);
    impl gh_intake::ports::Repo for Registered {
        fn root_with_git(&self, _: &str) -> Option<String> {
            Some("repos/any".into())
        }
        fn forge_slug(&self, name: &str) -> Option<String> {
            self.0.iter().find(|r| r.0 == name).map(|r| r.1.to_string())
        }
        fn all_names(&self) -> Vec<String> {
            self.0.iter().map(|r| r.0.to_string()).collect()
        }
        fn existing_issues(&self, name: &str) -> Result<Option<ExistingIssues>, String> {
            self.0
                .iter()
                .find(|r| r.0 == name)
                .and_then(|r| r.2)
                .ok_or_else(|| format!("cannot read {name}"))
        }
    }

    #[test_id(te7phch)]
    #[test]
    fn the_probe_reads_each_unread_slugs_choice_and_asks_trust_and_store_for_a_file_first_read() {
        let repo = Registered(&[
            ("widgets", "acme/widgets", Some(Some(ExistingIssues::File))),
            (
                "baseline",
                "a/from-now",
                Some(Some(ExistingIssues::FromNow)),
            ),
            ("held", "a/held", Some(None)),
            ("read", "a/read", None),
            ("named", "a/named", Some(Some(ExistingIssues::File))),
        ]);
        let cfg = BTreeMap::from([
            ("SPIRA_GH_INTAKE_REPO".to_string(), "a/explicit".to_string()),
            ("SPIRA_GH_INTAKE_BEAD_REPO".to_string(), "named".to_string()),
        ]);
        let mut input: ObserveInput =
            serde_json::from_str(r#"{"cfg":{},"seen":{"a/read":[7]}}"#).unwrap();

        let targets = probe_targets(&repo, &cfg, &mut input.seen).unwrap();

        let choices: Vec<_> = targets
            .iter()
            .map(|t| (t.slug.as_str(), t.existing_issues))
            .collect();
        let (file, from_now) = (Some(ExistingIssues::File), Some(ExistingIssues::FromNow));
        assert_eq!(
            choices,
            [
                ("a/explicit", file),
                ("acme/widgets", file),
                ("a/from-now", from_now),
                ("a/held", None),
                ("a/read", None),
                ("a/named", file)
            ]
        );
        assert_eq!(
            input.seen.get("a/read"),
            Some(&vec![7]),
            "a read slug's choice is never asked, so it cannot fail the probe"
        );
        assert_eq!(
            input.seen.keys().collect::<Vec<_>>(),
            ["a/explicit", "a/named", "a/read", "acme/widgets"]
        );
        assert!(
            probe_targets(&repo, &cfg, &mut BTreeMap::new())
                .unwrap_err()
                .contains("cannot read read"),
            "an unread slug's unreadable choice is no answer"
        );
        let asked = std::cell::RefCell::new(vec![]);
        let by_ref = |r: &str| {
            asked.borrow_mut().push(r.to_string());
            Ok(vec![])
        };
        let member = gh_intake::model::GhIssue {
            association: "MEMBER".into(),
            ..issue(9)
        };
        let read = read_slug(
            &Fake(HashMap::new()),
            "https://api.example",
            "acme/widgets",
            vec![member],
            &input,
            &by_ref,
            &States(&[], Default::default()),
        )
        .unwrap();
        assert_eq!(
            *asked.borrow(),
            ["github:acme/widgets#9", "github-untrusted:acme/widgets#9"]
        );
        assert_eq!(
            read.accept
                .iter()
                .map(|a| (a.number, a.has_access))
                .collect::<Vec<_>>(),
            [(9, true)]
        );
    }

    #[test_id(tjvb3in)]
    #[test]
    fn a_read_that_got_no_pages_leaves_the_open_set_alone() {
        for pages in [Pages::Error("502".into()), Pages::RateLimited { reset: 0 }] {
            let (next, acts, _) = decide(
                &holding_open(&[7, 9]),
                &tick(pages.clone(), vec![closed_seven()]),
            );

            assert_eq!(
                next.open.get("acme/widgets"),
                Some(&vec![7, 9]),
                "{pages:?}"
            );
            assert!(published(&acts).is_empty(), "{pages:?}");
        }
    }

    #[test_id(t57jkyh)]
    #[test]
    fn an_issue_github_has_not_answered_for_stays_open_until_it_does() {
        let (waiting, acts, _) = decide(
            &holding_open(&[7, 9]),
            &tick(page_of(&[(9, false)]), vec![]),
        );
        assert_eq!(waiting.open.get("acme/widgets"), Some(&vec![7, 9]));
        assert!(published(&acts).is_empty(), "{:?}", kinds(&acts));

        let (answered, acts, _) = decide(
            &waiting,
            &tick(page_of(&[(9, false)]), vec![closed_seven()]),
        );

        assert_eq!(published(&acts)[0]["issue/r/7"]["state"], "CLOSED");
        assert_eq!(answered.open["acme/widgets"], [9]);
    }

    #[test_id(tfzbdrj)]
    #[test]
    fn an_issue_github_no_longer_has_leaves_the_open_set_unpublished() {
        let gone = Closed {
            slug: "acme/widgets".into(),
            number: 7,
            gone: true,
            ..Closed::default()
        };

        let (next, acts, _) = decide(
            &holding_open(&[7, 9]),
            &tick(page_of(&[(9, false)]), vec![gone]),
        );

        assert_eq!(next.open.get("acme/widgets"), Some(&vec![9]));
        assert!(published(&acts).is_empty(), "{:?}", kinds(&acts));
    }

    #[test_id(tykj6ks)]
    #[test]
    fn a_carry_written_before_the_open_set_loads_and_baselines() {
        let old: Carry = serde_json::from_str(r#"{"seen":{"acme/widgets":[7]},"filing":{},"digested":{},"refused":{},"last_ok_hour":1}"#).unwrap();
        assert!(old.open.is_empty());

        let (next, acts, _) = decide(&old, &tick(page_of(&[(9, false)]), vec![]));

        assert_eq!(next.open.get("acme/widgets"), Some(&vec![9]));
        assert!(published(&acts).is_empty(), "{:?}", kinds(&acts));
    }

    /// Answers from its table and remembers every URL asked for.
    struct Asked(Fake, std::cell::RefCell<Vec<String>>);
    impl Http for Asked {
        fn get(&self, url: &str, t: u64) -> Result<(u16, Vec<u8>), String> {
            self.1.borrow_mut().push(url.to_string());
            self.0.get(url, t)
        }
    }

    const API: &str = "https://api.example";

    fn issue_url(n: u64) -> String {
        format!("{API}/repos/acme/widgets/issues/{n}")
    }

    fn events_url(n: u64) -> String {
        format!("{}/events?per_page=100&page=1", issue_url(n))
    }

    fn pulls_url() -> String {
        format!("{API}/repos/acme/widgets/commits/{SHA}/pulls")
    }

    fn github_closed_seven() -> Asked {
        let page = |body: String| (200, body.into_bytes());
        Asked(Fake(HashMap::from([
            (issue_url(7), page(r#"{"number":7,"state":"closed","state_reason":"completed","closed_at":"1970-01-01T00:15:00Z"}"#.into())),
            (events_url(7), page(format!(r#"[{{"event":"closed","commit_id":"{SHA}"}}]"#))),
            (pulls_url(), page(format!(r#"[{{"number":600,"merge_commit_sha":"other"}},{{"number":681,"merge_commit_sha":"{SHA}"}}]"#))),
        ])), Default::default())
    }

    fn answers(http: &Asked, carried: &[u64], page: &[u64]) -> Vec<Closed> {
        let issues: Vec<_> = page.iter().map(|n| issue(*n)).collect();
        closed_answers(
            http,
            API,
            "acme/widgets",
            carried,
            &issues,
            2_000,
            &mut Lookups::new(&|| 0),
        )
    }

    #[test_id(t96dpbq)]
    #[test]
    fn a_number_that_left_the_page_is_asked_about_with_exactly_three_reads() {
        let http = github_closed_seven();

        let got = answers(&http, &[7, 9], &[9]);

        assert_eq!(got, [closed_seven()]);
        assert_eq!(*http.1.borrow(), [issue_url(7), events_url(7), pulls_url()]);
    }

    #[test_id(tdgqxpt)]
    #[test]
    fn an_unchanged_page_asks_github_nothing_more() {
        let http = github_closed_seven();

        assert!(answers(&http, &[7, 9], &[7, 9, 11]).is_empty());
        assert!(http.1.borrow().is_empty(), "{:?}", http.1.borrow());
    }

    #[test_id(tzyx3qi)]
    #[test]
    fn an_issue_still_open_or_unanswered_is_left_for_a_later_tick() {
        let open = (200, br#"{"number":7,"state":"open"}"#.to_vec());
        let undated = (
            200,
            br#"{"number":7,"state":"closed","state_reason":"completed"}"#.to_vec(),
        );
        for (what, url, answer) in [
            ("no close time", issue_url(7), undated),
            ("still open", issue_url(7), open),
            ("issue read fails", issue_url(7), (502, vec![])),
            ("events read fails", events_url(7), (502, vec![])),
            ("pulls read fails", pulls_url(), (403, vec![])),
        ] {
            let mut http = github_closed_seven();
            http.0 .0.insert(url, answer);

            assert_eq!(answers(&http, &[7], &[]), [], "{what}");
        }
    }

    #[test_id(tj1mp9t)]
    #[test]
    fn a_deleted_or_transferred_issue_is_answered_gone() {
        let moved = (200, br#"{"number":31,"state":"open"}"#.to_vec());
        for answer in [(404, vec![]), (410, vec![]), moved] {
            let mut http = github_closed_seven();
            http.0 .0.insert(issue_url(7), answer.clone());

            let got = answers(&http, &[7], &[]);

            assert_eq!(
                got,
                [Closed {
                    slug: "acme/widgets".into(),
                    number: 7,
                    gone: true,
                    ..Closed::default()
                }],
                "{answer:?}"
            );
        }
    }

    #[test_id(tvqf3gs)]
    #[test]
    fn a_closing_commit_this_repository_lacks_is_published_with_no_pull_request() {
        for status in [404, 422] {
            let mut http = github_closed_seven();
            http.0 .0.insert(pulls_url(), (status, vec![]));

            assert_eq!(
                answers(&http, &[7], &[]),
                [Closed {
                    pr: None,
                    ..closed_seven()
                }],
                "{status}"
            );
        }
    }

    #[test_id(taahl0b)]
    #[test]
    fn a_mass_close_is_asked_about_a_bounded_number_per_probe() {
        let many: Vec<u64> = (1..=CLOSED_LOOKUPS as u64 + 5).collect();
        let http = Asked(Fake(HashMap::new()), Default::default());

        answers(&http, &many, &[]);

        assert_eq!(http.1.borrow().len(), CLOSED_LOOKUPS);
    }

    #[test_id(tfsawzw)]
    #[test]
    fn numbers_that_never_answer_do_not_keep_the_others_from_being_asked_about() {
        let many: Vec<u64> = (1..=CLOSED_LOOKUPS as u64 + 15).collect();
        let http = Asked(Fake(HashMap::new()), Default::default());

        for now in [0, 900] {
            closed_answers(
                &http,
                API,
                "acme/widgets",
                &many,
                &[],
                now,
                &mut Lookups::new(&|| 0),
            );
        }

        let asked = http.1.borrow();
        assert!(
            many.iter().all(|n| asked.contains(&issue_url(*n))),
            "{asked:?}"
        );
    }

    #[test_id(tfln9w3)]
    #[test]
    fn slow_answers_stop_the_lookups_before_the_probes_deadline() {
        let at = std::cell::Cell::new(0);
        let clock = || at.replace(at.get() + 20);
        let http = Asked(Fake(HashMap::new()), Default::default());

        closed_answers(
            &http,
            API,
            "acme/widgets",
            &[1, 2, 3, 4, 5, 6],
            &[],
            0,
            &mut Lookups::new(&clock),
        );

        assert_eq!(http.1.borrow().len(), 3, "asked at 0, 20 and 40 s");
    }

    /// The registered task past a baseline read of #9, whose next probes read `after`.
    fn rig_past_a_baseline(after: Snapshot) -> runtime::taskrig::TaskRig {
        let task = IntakeGh {
            config: BTreeMap::from([("SPIRA_SCOPE_LABEL".to_string(), "spira".to_string())]),
        };
        let baseline = serde_json::to_string(&tick(page_of(&[(9, false)]), vec![])).unwrap();
        let world = std::sync::Mutex::new(std::collections::VecDeque::from([baseline]));
        let after = serde_json::to_string(&after).unwrap();
        let mut rig = runtime::taskrig::TaskRig::new(1, task.registration())
            .unwrap()
            .double(OBSERVE, move |_| {
                Ok(world
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| after.clone()))
            });
        for e in EFFECTS.iter().filter(|e| **e != OBSERVE && **e != PUBLISH) {
            rig = rig.double(e, |_| Ok(String::new()));
        }
        rig
    }

    fn start(rig: &mut runtime::taskrig::TaskRig) {
        let (_, stream, kind) = IntakeGh::boot();
        rig.tick(stream, kind).unwrap();
    }

    fn inputs<'a>(rig: &'a runtime::taskrig::TaskRig, name: &str) -> Vec<&'a str> {
        rig.requested()
            .iter()
            .filter(|q| q.name == name)
            .map(|q| q.input.as_str())
            .collect()
    }

    #[test_id(thz5mdc)]
    #[test]
    fn the_probe_is_handed_the_open_set_and_the_publish_is_handed_the_bare_topics() {
        let mut rig = rig_past_a_baseline(tick(page_of(&[(9, false), (11, false)]), vec![]))
            .double(PUBLISH, |_| Ok(String::new()));
        start(&mut rig);

        woken(&mut rig, 2);

        let asked: ObserveInput = serde_json::from_str(inputs(&rig, OBSERVE)[1]).unwrap();
        assert_eq!(asked.open["acme/widgets"], [9]);
        let [publish] = inputs(&rig, PUBLISH)[..] else {
            panic!("one publish: {:?}", inputs(&rig, PUBLISH))
        };
        let topics: Topics = serde_json::from_str(publish).unwrap();
        assert_eq!(topics.keys().collect::<Vec<_>>(), ["issue/r/11"]);
    }

    #[test_id(t43s7lu)]
    #[test]
    fn a_publish_lost_with_a_stopping_process_is_asked_for_again() {
        let mut rig =
            rig_past_a_baseline(tick(page_of(&[(9, false), (11, false)]), vec![])).hanging(PUBLISH);
        start(&mut rig);
        woken(&mut rig, 1);
        assert_eq!(inputs(&rig, PUBLISH).len(), 1);

        rig.reopen(
            IntakeGh {
                config: BTreeMap::new(),
            }
            .registration(),
        )
        .unwrap();
        rig.run_until_idle().unwrap();

        let asked = inputs(&rig, PUBLISH);
        assert_eq!(asked, [asked[0], asked[0]]);
    }

    #[test_id(tprhuj7)]
    #[test]
    fn a_mass_of_transitions_is_split_into_effects_the_journal_can_hold() {
        let many: Vec<(u64, bool)> = (100..900).map(|n| (n, false)).collect();

        let (_, acts, _) = decide(&holding_open(&[]), &tick(page_of(&many), vec![]));

        let parts: Vec<&EffectSpec> = acts.iter().filter(|a| a.name == PUBLISH).collect();
        assert!(
            parts.len() > 1 && parts.iter().all(|a| a.input.len() < 20_000),
            "{:?}",
            parts.iter().map(|a| a.input.len()).collect::<Vec<_>>()
        );
        let keys: std::collections::BTreeSet<&str> = parts.iter().map(|a| a.key.as_str()).collect();
        assert_eq!(keys.len(), parts.len());
        assert_eq!(
            published(&acts)
                .iter()
                .map(|p| p.as_object().unwrap().len())
                .sum::<usize>(),
            many.len()
        );
    }

    /// A GitHub whose one list page answers from a script and which records the validator each request carried.
    struct Github {
        script: std::cell::RefCell<std::collections::VecDeque<(u16, String, Option<&'static str>)>>,
        sent: std::cell::RefCell<Vec<Option<String>>>,
    }

    impl Github {
        fn answering(script: Vec<(u16, String, Option<&'static str>)>) -> Github {
            Github {
                script: std::cell::RefCell::new(script.into()),
                sent: Default::default(),
            }
        }
    }

    impl Http for Github {
        fn get(&self, url: &str, t: u64) -> Result<(u16, Vec<u8>), String> {
            self.get_validated(url, t, None).map(|a| (a.status, a.body))
        }

        fn get_validated(
            &self,
            url: &str,
            _t: u64,
            etag: Option<&str>,
        ) -> Result<gh_intake::ports::Answer, String> {
            assert_eq!(
                url,
                format!("{API}/repos/acme/widgets/issues?state=open&per_page=100&page=1")
            );
            self.sent.borrow_mut().push(etag.map(str::to_string));
            let (status, body, etag) = self
                .script
                .borrow_mut()
                .pop_front()
                .ok_or("unscripted request")?;
            Ok(gh_intake::ports::Answer {
                status,
                body: body.into_bytes(),
                etag: etag.map(str::to_string),
            })
        }
    }

    fn list(numbers: &[u64]) -> String {
        let one = |n: &u64| {
            format!(
                r#"{{"number":{n},"title":"t","body":"b","user":{{"login":"a","type":"User"}},"labels":[],"author_association":"OWNER"}}"#
            )
        };
        format!(
            "[{}]",
            numbers.iter().map(one).collect::<Vec<_>>().join(",")
        )
    }

    struct NoRow;
    impl gh_intake::ports::Lifecycle for NoRow {
        fn bead(&self, _: &str) -> Result<Option<gh_intake::ports::LcBead>, String> {
            Ok(None)
        }
    }

    /// One tick as the task runs it: the probe over `carry`'s inputs, then `decide`. Returns the
    /// store lookups the probe made.
    fn run_tick(
        carry: &Carry,
        github: &Github,
        held: &DiskPages,
        caller: &str,
    ) -> (Carry, Vec<EffectSpec>, usize) {
        let targets = vec![Target {
            slug: "acme/widgets".into(),
            bead_repo: "r".into(),
            root_ok: true,
            existing_issues: Some(ExistingIssues::FromNow),
        }];
        let input = ObserveInput {
            cfg: BTreeMap::new(),
            seen: carry.seen.clone(),
            untrusted: carry.untrusted.clone(),
            open: carry.open.clone(),
            offline: false,
        };
        let lookups = std::cell::Cell::new(0);
        let by_ref = |_: &str| {
            lookups.set(lookups.get() + 1);
            Ok(vec![])
        };
        let counted = Counted {
            inner: github,
            caller,
        };
        let p = probe(
            &targets,
            &counted,
            held,
            API,
            &input,
            1_000,
            &|| 0,
            &by_ref,
            &NoRow,
        )
        .unwrap();
        let snap = Snapshot {
            halted: false,
            targets,
            store: p.store,
            now: 1_000,
            pages: p.pages,
            accept: p.accept,
            contributor_hidden: p.hidden,
            reopens: p.reopens,
            closed: p.closed,
            offline: false,
        };
        let (next, acts, _) = decide(carry, &snap);
        (next, acts, lookups.get())
    }

    fn pages_in(d: &testkit::TempDir) -> DiskPages {
        DiskPages(d.path().join(PAGES_DIR))
    }

    #[test_id(t3qbijp)]
    #[test]
    fn an_unchanged_list_answers_304_to_its_etag_and_costs_the_task_nothing_more() {
        let dir = testkit::TempDir::new("intake-gh-304");
        let held = pages_in(&dir);
        let caller = "intake.gh";
        let counted = |outcome| crate::api_budget::calls(caller, outcome);
        let before = (
            counted(crate::api_budget::FRESH),
            counted(crate::api_budget::CACHED),
        );
        let github = Github::answering(vec![
            (200, list(&[7]), Some("\"v1\"")),
            (304, String::new(), None),
            (200, list(&[7, 8]), Some("\"v2\"")),
            (304, String::new(), None),
        ]);

        let (first, _, _) = run_tick(&Carry::default(), &github, &held, caller);
        let (second, acts, lookups) = run_tick(&first, &github, &held, caller);

        assert_eq!(*github.sent.borrow(), [None, Some("\"v1\"".to_string())]);
        assert_eq!((lookups, kinds(&acts)), (0, Vec::<&str>::new()));
        assert_eq!(second, first, "no state recorded");
        assert_eq!(
            (
                counted(crate::api_budget::FRESH) - before.0,
                counted(crate::api_budget::CACHED) - before.1
            ),
            (1, 1)
        );

        let (third, acts, _) = run_tick(&second, &github, &held, caller);
        assert!(kinds(&acts).contains(&FILE_WORK), "{:?}", kinds(&acts));
        let (_, acts, lookups) = run_tick(&third, &github, &held, caller);
        assert_eq!(github.sent.borrow()[3], Some("\"v2\"".to_string()));
        assert!(
            lookups > 0 && kinds(&acts).contains(&FILE_WORK),
            "a 304 tick still owes the lookup for #8, still in filing"
        );
    }

    #[test_id(tkd8s57)]
    #[test]
    fn a_restarted_task_sends_the_validator_it_held_and_decides_a_304_as_unchanged() {
        let dir = testkit::TempDir::new("intake-gh-restart");
        let before_restart = Github::answering(vec![(200, list(&[7]), Some("\"v1\""))]);
        let (first, _, _) = run_tick(
            &Carry::default(),
            &before_restart,
            &pages_in(&dir),
            "intake.gh.restart-test",
        );
        let survived: Carry =
            serde_json::from_str(&serde_json::to_string(&first).unwrap()).unwrap();

        let after = Github::answering(vec![(304, String::new(), None)]);
        let (next, acts, lookups) =
            run_tick(&survived, &after, &pages_in(&dir), "intake.gh.restart-test");

        assert_eq!(*after.sent.borrow(), [Some("\"v1\"".to_string())]);
        assert_eq!((kinds(&acts), lookups), (Vec::<&str>::new(), 0));
        assert_eq!(next, first, "no filing, no CLOSED transition, no state");
    }

    #[test_id(tgfm4ed)]
    #[test]
    fn a_validator_is_sent_only_while_its_body_is_held() {
        let dir = testkit::TempDir::new("intake-gh-held");
        let held = pages_in(&dir);
        let github = Github::answering(vec![
            (200, list(&[7]), Some("\"v1\"")),
            (200, list(&[7]), None),
            (200, list(&[7]), None),
        ]);
        run_tick(&Carry::default(), &github, &held, "intake.gh.held-test");
        std::fs::write(
            held.file(&format!(
                "{API}/repos/acme/widgets/issues?state=open&per_page=100&page=1"
            )),
            "{",
        )
        .unwrap();
        run_tick(&Carry::default(), &github, &held, "intake.gh.held-test");
        run_tick(&Carry::default(), &github, &held, "intake.gh.held-test");

        assert_eq!(
            *github.sent.borrow(),
            [None, None, None],
            "an unreadable hold and an answer without an ETag are asked for plainly"
        );
    }
}

#[cfg(test)]
mod topic_tests {
    use super::*;
    use crate::watch_topics;

    fn snap(root_ok: bool, pages: Pages) -> Snapshot {
        let target = Target {
            slug: "o/r".into(),
            bead_repo: "r".into(),
            root_ok,
            existing_issues: Some(ExistingIssues::FromNow),
        };
        Snapshot {
            halted: false,
            targets: vec![target],
            store: vec![],
            now: 100_000,
            pages: BTreeMap::from([("o/r".to_string(), pages)]),
            accept: vec![],
            contributor_hidden: vec![],
            reopens: vec![],
            closed: vec![],
            offline: false,
        }
    }

    #[test_id(tk2uzrp)]
    #[test]
    fn an_unresolved_bead_repo_publishes_the_condition_on_its_topic() {
        let task = IntakeGh {
            config: BTreeMap::new(),
        };
        let world = serde_json::to_string(&snap(false, Pages::Issues(vec![]))).unwrap();
        let mut rig = watch_topics::fired(task.registration(), IntakeGh::boot(), OBSERVE, world);
        let [change] = &watch_topics::asked(&rig)[..] else {
            panic!("one publish")
        };
        assert_eq!(
            (
                change.prefix.as_str(),
                change.set.keys().map(String::as_str).collect::<Vec<_>>()
            ),
            (&*format!("watch/{NAME}"), vec!["r"])
        );
        assert!(
            change.set["r"]
                .text
                .starts_with("gh-intake: repo:r does not resolve"),
            "{change:?}"
        );
        watch_topics::assert_next_observe_carries(&mut rig, OBSERVE, change);
    }

    #[test_id(tzvuk5x)]
    #[test]
    fn a_rate_limit_outlives_a_failed_fetch_and_ends_at_a_good_one() {
        let pass = |watch: &mut Watched, carry: &Carry, pages: Pages| {
            let snap = snap(true, pages);
            let (next, _, refused) = decide(carry, &snap);
            let held = standing(watch, &snap, refused.as_deref(), None, &next);
            watch.pass(NAME, held, 1);
        };
        let stale = Carry {
            last_ok_hour: Some(0),
            ..Carry::default()
        };
        let mut watch = Watched::default();
        pass(&mut watch, &stale, Pages::RateLimited { reset: 0 });
        assert!(
            watch.published["all"].text.contains("rate limit"),
            "{watch:?}"
        );
        pass(&mut watch, &stale, Pages::Error("502".into()));
        assert!(watch.published.contains_key("all"), "{watch:?}");
        pass(&mut watch, &stale, Pages::Issues(vec![]));
        assert!(watch.published.is_empty(), "{watch:?}");
    }

    const WHY: &str = "bead: refusing: r does not meet the landing contract\nnot met environment: flake.nix is not in the tree\nbead: bring it in line with `repo-contract scaffold r` filed as `bead.sh file ... --contract-fix`";

    fn trusted(numbers: &[u64], filed: &[u64]) -> Snapshot {
        let list = numbers
            .iter()
            .map(|n| GhIssue {
                number: *n,
                title: "t".into(),
                body: "b".into(),
                author: "a".into(),
                is_pr: false,
                reopened: false,
            })
            .collect();
        let accept = numbers
            .iter()
            .map(|n| Accept {
                slug: "o/r".into(),
                number: *n,
                actor: None,
                has_access: true,
                hidden: false,
            })
            .collect();
        let store = filed
            .iter()
            .map(|n| KnownRef {
                id: format!("sp-{n}"),
                ext_ref: format!("github:o/r#{n}"),
                labels: vec![],
                state: String::new(),
                updated_at: 0,
            })
            .collect();
        Snapshot {
            accept,
            store,
            ..snap(true, Pages::Issues(list))
        }
    }

    /// How a filing double answers `WHY`.
    #[derive(Clone, Copy, Debug)]
    enum Answer {
        /// The effect fails: no door refusal.
        Errs,
        /// The effect succeeds, its answer saying the door refused.
        Refuses,
    }

    const BOTH: [Answer; 2] = [Answer::Errs, Answer::Refuses];

    fn answering(
        answer: Answer,
    ) -> impl Fn(&str) -> Result<String, String> + Send + Sync + 'static {
        move |input| {
            let p: Pinned<Filing> = parse(input)?;
            match answer {
                Answer::Errs => Err(format!(
                    "could not create a bead for {}: {WHY}",
                    p.act.ext_ref
                )),
                Answer::Refuses => Ok(serde_json::json!({ "refused": WHY }).to_string()),
            }
        }
    }

    /// A rig past the baseline read, every filing answered `WHY`, over a settable world.
    struct Refusing {
        rig: runtime::taskrig::TaskRig,
        world: std::sync::Arc<std::sync::Mutex<Snapshot>>,
    }

    impl Refusing {
        fn new(answer: Answer) -> Refusing {
            let task = IntakeGh {
                config: BTreeMap::new(),
            };
            let baseline = trusted(&[], &[]);
            let world = std::sync::Arc::new(std::sync::Mutex::new(baseline.clone()));
            let read = world.clone();
            let rig = watch_topics::fired(
                task.registration(),
                IntakeGh::boot(),
                OBSERVE,
                serde_json::to_string(&baseline).unwrap(),
            )
            .double(OBSERVE, move |_| {
                Ok(serde_json::to_string(&*read.lock().unwrap()).unwrap())
            })
            .double(FILE_WORK, answering(answer))
            .double(FILE_UNTRUSTED, answering(answer))
            .double(DIGEST, |_| Ok(String::new()))
            .double(PUBLISH, |_| Ok(String::new()))
            .double(WATCH_PUBLISH, |_| Ok(String::new()));
            Refusing { rig, world }
        }

        /// `passes` further ticks that read `snap`, and the changes they published.
        fn read(&mut self, snap: Snapshot, passes: u64) -> Vec<watch_topics::Change> {
            *self.world.lock().unwrap() = snap;
            let before = watch_topics::asked(&self.rig).len();
            woken(&mut self.rig, passes as usize);
            watch_topics::asked(&self.rig).split_off(before)
        }

        fn filings(&self) -> usize {
            self.rig
                .requested()
                .iter()
                .filter(|q| q.name == FILE_WORK)
                .count()
        }

        /// A rig whose condition for #9 is published.
        fn held(answer: Answer) -> Refusing {
            let mut r = Refusing::new(answer);
            assert_eq!(r.read(trusted(&[9], &[]), 2).len(), 1);
            r
        }
    }

    #[test_id(t4rhm3e)]
    #[test]
    fn a_refused_filing_publishes_one_condition_naming_the_ref_and_the_refusal() {
        for answer in BOTH {
            let mut r = Refusing::new(answer);
            let changes = r.read(trusted(&[9], &[]), 2);
            let [change] = &changes[..] else {
                panic!("one publish: {changes:?}")
            };
            assert_eq!(
                (
                    change.prefix.as_str(),
                    change.set.keys().map(String::as_str).collect::<Vec<_>>()
                ),
                (&*format!("watch/{NAME}"), vec!["r"])
            );
            let text = &change.set["r"].text;
            assert!(
                text.contains("github:o/r#9") && text.contains(WHY),
                "{text}"
            );
            watch_topics::assert_next_observe_carries(&mut r.rig, OBSERVE, change);
        }
    }

    #[test_id(t8xhptn)]
    #[test]
    fn a_repeat_refusal_publishes_nothing_and_the_filing_is_still_asked_every_tick() {
        for answer in BOTH {
            let mut r = Refusing::held(answer);
            let asked = r.filings();
            assert_eq!(r.read(trusted(&[9], &[]), 3), vec![]);
            assert_eq!(r.filings(), asked + 3);
        }
    }

    #[test_id(t0hu4g5)]
    #[test]
    fn a_refused_filing_clears_once_the_store_holds_the_ref() {
        for answer in BOTH {
            let mut r = Refusing::held(answer);
            let changes = r.read(trusted(&[9], &[9]), 1);
            assert_eq!(
                changes.iter().map(|c| c.clear.clone()).collect::<Vec<_>>(),
                [vec!["r".to_string()]]
            );
        }
    }

    #[test_id(te32ndu)]
    #[test]
    fn a_refused_filing_clears_once_its_issue_is_no_longer_open() {
        for answer in BOTH {
            let mut r = Refusing::held(answer);
            let changes = r.read(trusted(&[], &[]), 1);
            assert_eq!(
                changes.iter().map(|c| c.clear.clone()).collect::<Vec<_>>(),
                [vec!["r".to_string()]]
            );
        }
    }

    #[test_id(tt1qdwm)]
    #[test]
    fn a_refused_filing_outlives_a_failed_page_fetch() {
        for answer in BOTH {
            let mut r = Refusing::held(answer);
            assert_eq!(r.read(snap(true, Pages::Error("502".into())), 2), vec![]);
            assert_eq!(r.read(trusted(&[9], &[]), 2), vec![]);
        }
    }

    #[test_id(tw2c6so)]
    #[test]
    fn refusals_answered_together_are_all_named_with_the_first_ones_text() {
        for answer in BOTH {
            let mut r = Refusing::new(answer);
            let changes = r.read(trusted(&[9, 10], &[]), 2);
            let [change] = &changes[..] else {
                panic!("one publish: {changes:?}")
            };
            let text = &change.set["r"].text;
            assert!(text.contains("github:o/r#10, github:o/r#9"), "{text}");
            assert_eq!(text.matches(WHY).count(), 1, "{text}");
            assert_eq!(r.read(trusted(&[9, 10], &[]), 2), vec![]);
        }
    }

    #[test_id(t3avbc8)]
    #[test]
    fn a_second_refused_ref_joins_the_held_condition() {
        for answer in BOTH {
            let mut r = Refusing::held(answer);
            let changes = r.read(trusted(&[9, 11], &[]), 3);
            let [change] = &changes[..] else {
                panic!("one publish: {changes:?}")
            };
            let text = &change.set["r"].text;
            assert!(
                text.contains("github:o/r#11, github:o/r#9")
                    && text.contains("could not create a bead for github:o/r#9: "),
                "{text}"
            );
        }
    }

    #[test_id(tt5ilck)]
    #[test]
    fn a_held_refusal_survives_a_restart_without_a_second_publish() {
        for answer in BOTH {
            let mut r = Refusing::held(answer);
            r.rig
                .reopen(
                    IntakeGh {
                        config: BTreeMap::new(),
                    }
                    .registration(),
                )
                .unwrap();
            r.rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
            assert_eq!(r.read(trusted(&[9], &[]), 3), vec![]);
            assert_eq!(
                r.read(trusted(&[9], &[9]), 1).len(),
                1,
                "still held, so it can still clear"
            );
        }
    }

    #[test_id(tewvvia)]
    #[test]
    fn a_refusal_replaces_an_earlier_error_and_then_stands() {
        let heard = |why: &str, at, door| Refusal {
            bead_repo: "r".into(),
            why: why.into(),
            at,
            door,
        };
        let mut refused = BTreeMap::new();
        // The kind decides, not the words: an error that says "refusing" is still no door refusal.
        for r in [
            heard("already in the store — refusing a second bead", 1, false),
            heard(WHY, 2, true),
            heard("store not running", 3, false),
            heard("the door's other text", 4, true),
        ] {
            record(&mut refused, "github:o/r#9".into(), r);
        }
        assert_eq!(refused["github:o/r#9"], heard(WHY, 1, true));
    }

    fn failed_effects(r: &Refusing) -> usize {
        r.rig
            .journaled()
            .iter()
            .filter(|e| e.kind.tag == EFFECT_FAILED)
            .count()
    }

    #[test_id(tpvbtqh)]
    #[test]
    fn a_door_refused_filing_is_a_successful_effect_held_once_on_the_row() {
        let mut errs = Refusing::new(Answer::Errs);
        errs.read(trusted(&[9], &[]), 2);
        assert!(
            failed_effects(&errs) > 0,
            "the count must see a failed filing"
        );

        let mut r = Refusing::new(Answer::Refuses);
        let changes = r.read(trusted(&[9], &[]), 2);

        assert!(r.filings() > 0);
        assert_eq!(failed_effects(&r), 0);
        let [change] = &changes[..] else {
            panic!("one publish: {changes:?}")
        };
        let text = &change.set["r"].text;
        assert!(
            text.contains("github:o/r#9") && text.contains(WHY),
            "{text}"
        );
        let row = r
            .rig
            .journal
            .state()
            .into_iter()
            .find(|((t, k), _)| t == NAME && k == "watch")
            .map(|(_, v)| v)
            .unwrap();
        assert!(row.contains("refused/r"), "{row}");
        let asked = r.filings();
        assert_eq!(r.read(trusted(&[9], &[]), 3), vec![]);
        assert_eq!(r.filings(), asked + 3);
    }

    #[test_id(ta1o5q4)]
    #[test]
    fn a_door_refused_untrusted_record_is_held_on_the_row_until_the_store_holds_it() {
        let mut r = Refusing::new(Answer::Refuses);
        let stranger = || Snapshot {
            accept: vec![],
            ..trusted(&[9], &[])
        };

        let changes = r.read(stranger(), 2);

        let [change] = &changes[..] else {
            panic!("one publish: {changes:?}")
        };
        let text = &change.set["r"].text;
        assert!(
            text.contains("github-untrusted:o/r#9") && text.contains(WHY),
            "{text}"
        );
        assert_eq!((failed_effects(&r), r.read(stranger(), 3)), (0, vec![]));
        let mut recorded = stranger();
        recorded.store.push(KnownRef {
            id: "sp-u".into(),
            ext_ref: "github-untrusted:o/r#9".into(),
            labels: vec![],
            state: String::new(),
            updated_at: 0,
        });
        assert_eq!(
            r.read(recorded, 1)
                .iter()
                .map(|c| c.clear.clone())
                .collect::<Vec<_>>(),
            [vec!["r".to_string()]]
        );
    }

    #[test_id(twv7f7k)]
    #[test]
    fn a_first_read_with_no_choice_holds_one_condition_until_the_choice_exists() {
        let task = IntakeGh {
            config: BTreeMap::new(),
        };
        let choosing = |existing_issues| {
            let mut s = trusted(&[9, 10], &[]);
            s.targets[0].existing_issues = existing_issues;
            s
        };
        let world = std::sync::Arc::new(std::sync::Mutex::new(choosing(None)));
        let read = world.clone();
        let rig = runtime::taskrig::TaskRig::new(1, task.registration())
            .unwrap()
            .double(OBSERVE, move |_| {
                Ok(serde_json::to_string(&*read.lock().unwrap()).unwrap())
            })
            .double(WATCH_PUBLISH, |_| Ok(String::new()));
        let mut r = Refusing { rig, world };
        let seen = |r: &Refusing| {
            r.rig
                .journal
                .state()
                .into_iter()
                .any(|((t, k), _)| t == NAME && (k == "seen/o/r" || k == "open/o/r"))
        };

        let (_, stream, kind) = IntakeGh::boot();
        r.rig.tick(stream, kind).unwrap();
        woken(&mut r.rig, 2);
        let first = watch_topics::asked(&r.rig);
        let [change] = &first[..] else {
            panic!("one publish: {first:?}")
        };
        assert_eq!(
            (
                change.prefix.as_str(),
                change.set.keys().map(String::as_str).collect::<Vec<_>>()
            ),
            (&*format!("watch/{NAME}"), vec!["r"])
        );
        let text = &change.set["r"].text;
        assert!(
            text.contains("2 open issue(s) of o/r")
                && text.contains("spira-config repo set r existing-issues <file|from-now>"),
            "{text}"
        );
        assert!(!seen(&r), "nothing is recorded until the choice exists");
        let unfetched = Snapshot {
            pages: BTreeMap::from([("o/r".to_string(), Pages::Error("502".into()))]),
            ..choosing(None)
        };
        assert_eq!(
            r.read(unfetched, 2),
            vec![],
            "an unread page says nothing new"
        );
        assert_eq!(r.read(choosing(None), 2), vec![]);
        assert_eq!(r.filings(), 0);

        let chosen = r.read(choosing(Some(ExistingIssues::FromNow)), 2);

        assert_eq!(
            chosen.iter().map(|c| c.clear.clone()).collect::<Vec<_>>(),
            [vec!["r".to_string()]]
        );
        assert!(seen(&r));
        assert_eq!(r.filings(), 0);
        assert_eq!(failed_effects(&r), 0);
    }

    #[test_id(to8bju9)]
    #[test]
    fn a_refused_filing_clears_once_its_repo_is_no_longer_a_target() {
        for answer in BOTH {
            let mut r = Refusing::held(answer);
            let other = Target {
                slug: "o/other".into(),
                bead_repo: "other".into(),
                root_ok: true,
                existing_issues: Some(ExistingIssues::FromNow),
            };
            let changes = r.read(
                Snapshot {
                    targets: vec![other],
                    pages: BTreeMap::new(),
                    ..trusted(&[], &[])
                },
                1,
            );
            assert_eq!(
                changes.iter().map(|c| c.clear.clone()).collect::<Vec<_>>(),
                [vec!["r".to_string()]]
            );
        }
    }

    #[test_id(tmd2lc2)]
    #[test]
    fn a_long_refusal_keeps_its_exit_inside_the_line_bound() {
        let exit = "bring it in line with `repo-contract scaffold r`";
        let why = format!(
            "bead: refusing: r does not meet the landing contract\n{}\nbead: {exit}",
            "é".repeat(2000)
        );
        let refused = BTreeMap::from([(
            "github:o/r#9".to_string(),
            Refusal {
                bead_repo: "r".into(),
                why,
                at: 1,
                door: true,
            },
        )]);
        let mut watch = Watched::default();
        let held = standing(
            &watch,
            &snap(true, Pages::Issues(vec![])),
            None,
            None,
            &Carry {
                refused,
                ..Carry::default()
            },
        );
        watch.pass(NAME, held, 1);
        let text = &watch.published["r"].text;
        assert!(
            text.contains("github:o/r#9")
                && text.contains("does not meet the landing contract")
                && text.ends_with(exit),
            "{text}"
        );
    }

    mod wakes {
        use super::*;
        use crate::tasks::f::{asked, swept};
        use runtime::{ForgeChanged, ForgeKind, FORGE_STREAM};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex};

        const REPO: &str = "o/r";

        /// The registered row on a sweeping rig whose probe answers `worlds` in turn, the last for ever; `calls` counts the probes.
        fn rig(
            worlds: Vec<Snapshot>,
            filing: impl Fn(&str) -> Result<String, String> + Send + Sync + 'static,
        ) -> (
            runtime::taskrig::TaskRig,
            Arc<AtomicUsize>,
            Arc<Mutex<Vec<String>>>,
        ) {
            let calls = Arc::new(AtomicUsize::new(0));
            let filed = Arc::new(Mutex::new(vec![]));
            let (n, seen_filings) = (calls.clone(), filed.clone());
            let worlds: Vec<String> = worlds
                .iter()
                .map(|w| serde_json::to_string(w).unwrap())
                .collect();
            let mut rig = swept(NAME, &crate::settings::fixture()).double(OBSERVE, move |_| {
                Ok(worlds[n.fetch_add(1, Ordering::SeqCst).min(worlds.len() - 1)].clone())
            });
            for e in EFFECTS
                .iter()
                .filter(|e| **e != OBSERVE && **e != FILE_WORK && **e != PUBLISH)
            {
                rig = rig.double(e, |_| Ok(String::new()));
            }
            rig = rig
                .double(PUBLISH, |_| Ok(String::new()))
                .double(FILE_WORK, move |input| {
                    seen_filings.lock().unwrap().push(input.to_string());
                    filing(input)
                });
            let (_, stream, kind) = IntakeGh::boot();
            rig.tick(stream, kind).unwrap();
            (rig, calls, filed)
        }

        fn issue_delivered(rig: &mut runtime::taskrig::TaskRig, n: u64) {
            rig.deliver(
                FORGE_STREAM,
                ForgeChanged {
                    repository: REPO.into(),
                    kind: ForgeKind::Issue,
                    number: Some(n),
                }
                .kind(),
            )
            .unwrap();
        }

        fn closed_seven() -> Closed {
            Closed {
                slug: REPO.into(),
                number: 7,
                reason: "completed".into(),
                commit: String::new(),
                pr: None,
                at: 1,
                gone: false,
            }
        }

        #[test_id(t6ievcs)]
        #[test]
        fn the_deferral_alarm_is_a_due_at_the_last_good_read_plus_three_hours_and_is_armed_once() {
            let alarm_s = gh::RATE_LIMIT_ALARM_SECS as u64 + 1;
            let far = 30 * 24 * 3_600;
            let (mut rig, calls, _) = rig(
                vec![
                    limited(far, 0),
                    Snapshot {
                        now: alarm_s,
                        ..limited(far, alarm_s)
                    },
                ],
                |_| Ok(String::new()),
            );
            rig.advance(alarm_s * 1_000 - 1).unwrap();
            assert_eq!(calls.load(Ordering::SeqCst), 1, "not before the alarm");
            rig.advance(1).unwrap();
            assert_eq!(
                calls.load(Ordering::SeqCst),
                2,
                "the alarm's pass runs at last good plus 3 h"
            );
            assert!(
                rig.requested()
                    .iter()
                    .any(|q| q.name == WATCH_PUBLISH && q.input.contains("rate limit")),
                "and raises the condition"
            );
            rig.advance(24 * 3_600_000).unwrap();
            assert_eq!(
                calls.load(Ordering::SeqCst),
                2,
                "once raised, only the reset is a cause, and it is days off"
            );
        }

        #[test_id(tbg8hpz)]
        #[test]
        fn a_carried_open_number_no_answer_settled_is_looked_for_again_and_a_settled_one_arms_nothing(
        ) {
            let page_with_7 = trusted(&[1, 7], &[1, 7]);
            let page = trusted(&[1], &[1]);
            let answered = Snapshot {
                closed: vec![closed_seven()],
                ..trusted(&[1], &[1])
            };
            let (mut rig, calls, _) =
                rig(vec![page_with_7.clone(), page.clone(), answered], |_| {
                    Ok(String::new())
                });
            woken(&mut rig, 1);
            assert_eq!(
                calls.load(Ordering::SeqCst),
                2,
                "the page lost #7 and nothing answered for it"
            );
            rig.advance(RETRY_MS - 1).unwrap();
            assert_eq!(calls.load(Ordering::SeqCst), 2);
            rig.advance(1).unwrap();
            assert_eq!(
                calls.load(Ordering::SeqCst),
                3,
                "the pass armed a due for it"
            );
            rig.advance(24 * 3_600_000).unwrap();
            assert_eq!(
                calls.load(Ordering::SeqCst),
                3,
                "an answered number leaves nothing to look for"
            );
        }

        fn limited(reset: u64, now: u64) -> Snapshot {
            Snapshot {
                now,
                ..snap(true, Pages::RateLimited { reset })
            }
        }

        #[test_id(t9nsq7b)]
        #[test]
        fn an_issue_delivery_for_a_repository_it_reads_files_the_new_issue_with_no_time_passing() {
            let (mut rig, calls, filed) =
                rig(vec![trusted(&[1], &[1]), trusted(&[1, 2], &[1])], |_| {
                    Ok(String::new())
                });
            assert_eq!(
                (calls.load(Ordering::SeqCst), asked(&rig, FILE_WORK)),
                (1, 0),
                "the boot read baselines #1"
            );
            let before = rig.now();
            issue_delivered(&mut rig, 2);
            assert_eq!(rig.now(), before, "no virtual time was advanced");
            assert_eq!(calls.load(Ordering::SeqCst), 2);
            assert!(
                filed
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|i| i.contains("github:o/r#2")),
                "{filed:?}"
            );
        }

        #[test_id(t3ygjxb)]
        #[test]
        fn a_virtual_day_with_no_delivery_runs_no_probe_and_so_makes_no_github_call() {
            let (mut rig, calls, _) = rig(vec![trusted(&[1], &[1])], |_| Ok(String::new()));
            rig.advance(24 * 3_600_000).unwrap();
            assert_eq!(calls.load(Ordering::SeqCst), 1, "only the boot read");
        }

        #[test_id(t12fy25)]
        #[test]
        fn a_rate_limited_answer_runs_the_task_again_at_its_reset_and_not_before() {
            let reset = 600;
            let (mut rig, calls, _) = rig(vec![limited(reset, 0), trusted(&[1], &[1])], |_| {
                Ok(String::new())
            });
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            rig.advance(reset * 1_000 - 1).unwrap();
            assert_eq!(calls.load(Ordering::SeqCst), 1, "not before the reset");
            rig.advance(1).unwrap();
            assert_eq!(calls.load(Ordering::SeqCst), 2, "at the reset");
            rig.advance(24 * 3_600_000).unwrap();
            assert_eq!(
                calls.load(Ordering::SeqCst),
                2,
                "and nothing after a good read"
            );
        }

        #[test_id(thkp86x)]
        #[test]
        fn a_rate_limit_that_names_no_reset_is_asked_again_after_the_retry_spacing_and_the_alarm_is_a_deadline_of_its_own(
        ) {
            let (mut rig, calls, _) = rig(vec![limited(0, 0)], |_| Ok(String::new()));
            rig.advance(RETRY_MS - 1).unwrap();
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            rig.advance(1).unwrap();
            assert_eq!(calls.load(Ordering::SeqCst), 2);
        }

        #[test_id(tm8z216)]
        #[test]
        fn a_filing_the_content_door_refused_is_asked_for_again_and_files_the_issue_with_no_period()
        {
            let refused = Arc::new(AtomicUsize::new(0));
            let door = refused.clone();
            let (mut rig, _, filed) = rig(
                vec![trusted(&[1], &[1]), trusted(&[1, 2], &[1])],
                move |_| {
                    if door.fetch_add(1, Ordering::SeqCst) == 0 {
                        Ok(r#"{"refused":"landing contract check is running"}"#.into())
                    } else {
                        Ok(String::new())
                    }
                },
            );
            issue_delivered(&mut rig, 2);
            assert_eq!(filed.lock().unwrap().len(), 1, "refused once");
            rig.advance(RETRY_MS - 1).unwrap();
            assert_eq!(
                filed.lock().unwrap().len(),
                1,
                "not before the retry spacing"
            );
            rig.advance(1).unwrap();
            assert_eq!(filed.lock().unwrap().len(), 2, "filed on the retry");
        }

        #[test_id(trbjq2z)]
        #[test]
        fn a_filing_that_failed_is_retried_after_the_spacing_and_a_number_the_cap_left_is_taken_up_by_a_due(
        ) {
            let failed = Arc::new(AtomicUsize::new(0));
            let f = failed.clone();
            let (mut rig, _, filed) = rig(
                vec![trusted(&[1], &[1]), trusted(&[1, 2], &[1])],
                move |_| {
                    if f.fetch_add(1, Ordering::SeqCst) == 0 {
                        Err("could not create a bead".into())
                    } else {
                        Ok(String::new())
                    }
                },
            );
            issue_delivered(&mut rig, 2);
            rig.advance(RETRY_MS).unwrap();
            assert_eq!(
                filed.lock().unwrap().len(),
                2,
                "the failed filing was retried"
            );
        }

        /// A GitHub that answers one repository's open list and the reads after a reopen, a store of beads and their lifecycle rows, and counts each request it is asked.
        struct World {
            dir: testkit::TempDir,
            issues: Mutex<Vec<(u64, bool)>>,
            version: AtomicUsize,
            requests: Mutex<Vec<String>>,
            store: Mutex<Vec<(String, String)>>,
            lifecycle: Mutex<BTreeMap<String, (String, u64)>>,
        }

        const LIST: &str = "https://api.example/repos/o/r/issues?state=open&per_page=100&page=1";

        impl World {
            fn new(issues: &[(u64, bool)]) -> Arc<World> {
                Arc::new(World {
                    dir: testkit::TempDir::new("intake-gh-wakes"),
                    issues: Mutex::new(issues.to_vec()),
                    version: AtomicUsize::new(1),
                    requests: Mutex::new(vec![]),
                    store: Mutex::new(vec![]),
                    lifecycle: Mutex::new(BTreeMap::new()),
                })
            }

            fn opens(&self, issues: &[(u64, bool)]) {
                *self.issues.lock().unwrap() = issues.to_vec();
                self.version.fetch_add(1, Ordering::SeqCst);
            }

            fn requests(&self) -> Vec<String> {
                self.requests.lock().unwrap().clone()
            }

            fn list_reads(&self) -> usize {
                self.requests().iter().filter(|u| *u == LIST).count()
            }
        }

        impl gh_intake::ports::Http for World {
            fn get(&self, url: &str, _: u64) -> Result<(u16, Vec<u8>), String> {
                self.requests.lock().unwrap().push(url.to_string());
                let events = r#"[{"event":"closed","created_at":"2026-01-01T00:00:10Z"},{"event":"reopened","created_at":"2026-01-01T00:03:20Z","actor":{"login":"bob"}}]"#;
                Ok(match url {
                    u if u.contains("/issues/1/events") => (200, events.into()), // not a path: a URL fragment
                    u if u.contains("/issues/1/comments") => (200, b"[]".to_vec()), // not a path: a URL fragment
                    u if u.contains("/members/bob") => (204, vec![]), // not a path: a URL fragment
                    _ => (404, vec![]),
                })
            }

            fn get_validated(
                &self,
                url: &str,
                _: u64,
                etag: Option<&str>,
            ) -> Result<gh_intake::ports::Answer, String> {
                self.requests.lock().unwrap().push(url.to_string());
                assert_eq!(url, LIST);
                let tag = format!("\"v{}\"", self.version.load(Ordering::SeqCst));
                if etag == Some(tag.as_str()) {
                    return Ok(gh_intake::ports::Answer {
                        status: 304,
                        body: vec![],
                        etag: None,
                    });
                }
                let one = |(n, reopened): &(u64, bool)| {
                    format!(
                        r#"{{"number":{n},"title":"t","body":"b","user":{{"login":"a","type":"User"}},"labels":[],"author_association":"OWNER","state_reason":"{}"}}"#,
                        if *reopened { "reopened" } else { "" }
                    )
                };
                let body = format!(
                    "[{}]",
                    self.issues
                        .lock()
                        .unwrap()
                        .iter()
                        .map(one)
                        .collect::<Vec<_>>()
                        .join(",")
                );
                Ok(gh_intake::ports::Answer {
                    status: 200,
                    body: body.into_bytes(),
                    etag: Some(tag),
                })
            }
        }

        impl gh_intake::ports::Lifecycle for World {
            fn bead(&self, id: &str) -> Result<Option<gh_intake::ports::LcBead>, String> {
                Ok(self
                    .lifecycle
                    .lock()
                    .unwrap()
                    .get(id)
                    .map(|(state, updated_at)| gh_intake::ports::LcBead {
                        state: state.clone(),
                        updated_at: *updated_at,
                        ..Default::default()
                    }))
            }
        }

        /// The registered row whose probe is `probe` over `world`, past its boot read; the count is of probes run.
        fn reading(world: &Arc<World>) -> (runtime::taskrig::TaskRig, Arc<AtomicUsize>) {
            let probes = Arc::new(AtomicUsize::new(0));
            let (w, n) = (world.clone(), probes.clone());
            let mut rig = swept(NAME, &crate::settings::fixture()).double(OBSERVE, move |input| {
                n.fetch_add(1, Ordering::SeqCst);
                let input: ObserveInput = serde_json::from_str(input).map_err(|e| e.to_string())?;
                let targets = vec![Target {
                    slug: REPO.into(),
                    bead_repo: "r".into(),
                    root_ok: true,
                    existing_issues: Some(ExistingIssues::FromNow),
                }];
                let held = DiskPages(w.dir.path().join(PAGES_DIR));
                let by_ref = |ext_ref: &str| {
                    Ok(w.store
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|(_, r)| r == ext_ref)
                        .map(|(id, r)| gh_intake::store::KnownRef {
                            id: id.clone(),
                            ext_ref: r.clone(),
                            labels: vec![],
                        })
                        .collect())
                };
                let p = probe(
                    &targets,
                    &*w,
                    &held,
                    "https://api.example",
                    &input,
                    1_000,
                    &|| 0,
                    &by_ref,
                    &*w,
                )?;
                serde_json::to_string(&p.snapshot(false, targets, 1_000, input.offline))
                    .map_err(|e| e.to_string())
            });
            for e in EFFECTS.iter().filter(|e| **e != OBSERVE) {
                rig = rig.double(e, |_| Ok(String::new()));
            }
            let (_, stream, kind) = IntakeGh::boot();
            rig.tick(stream, kind).unwrap();
            (rig, probes)
        }

        /// A change under `key` in the store, a minute after the last, announced by nothing else.
        fn store_changed(rig: &mut runtime::taskrig::TaskRig, rev: u64, key: &str) {
            rig.advance(60_000).unwrap();
            rig.deliver(
                runtime::event::STORE_STREAM,
                runtime::event::StoreChanged {
                    rev,
                    keys: vec![key.into()],
                    reload: false,
                    ..Default::default()
                }
                .kind(),
            )
            .unwrap();
            rig.advance(60_000).unwrap();
        }

        fn last_observe_input(rig: &runtime::taskrig::TaskRig) -> serde_json::Value {
            let last = rig
                .requested()
                .iter()
                .rev()
                .find(|q| q.name == OBSERVE)
                .map(|q| q.input.clone())
                .unwrap();
            serde_json::from_str(&last).unwrap()
        }

        #[test_id(t9g7acq)]
        #[test]
        fn a_run_of_store_changes_asks_github_nothing_and_an_issue_delivery_reads_the_list_once() {
            let world = World::new(&[(1, false)]);
            let (mut rig, probes) = reading(&world);
            assert_eq!(world.list_reads(), 1, "the boot read");
            let boot = world.requests().len();
            for (rev, key) in (1..).zip([
                "lifecycle/sp-a",
                "planning/sp-b",
                "lifecycle/sp-c",
                "planning/sp-d",
            ]) {
                store_changed(&mut rig, rev, key);
            }
            assert_eq!(
                probes.load(Ordering::SeqCst),
                5,
                "each change ran the probe"
            );
            assert_eq!(
                world.requests().len(),
                boot,
                "and none of them asked GitHub: {:?}",
                world.requests()
            );
            issue_delivered(&mut rig, 1);
            assert_eq!(
                (
                    probes.load(Ordering::SeqCst),
                    world.list_reads(),
                    world.requests().len() - boot
                ),
                (6, 2, 1),
                "the delivery reads the list once and nothing else"
            );
        }

        #[test_id(tpypiwf)]
        #[test]
        fn a_filing_the_store_now_shows_joins_seen_on_a_store_change_with_no_github_request() {
            let world = World::new(&[(1, false)]);
            let (mut rig, _) = reading(&world);
            world.opens(&[(1, false), (2, false)]);
            issue_delivered(&mut rig, 2);
            assert_eq!(asked(&rig, FILE_WORK), 1);
            let before = world.requests().len();
            world
                .store
                .lock()
                .unwrap()
                .push(("sp-2".into(), "github:o/r#2".into()));
            store_changed(&mut rig, 1, "planning/sp-2");
            store_changed(&mut rig, 2, "lifecycle/sp-2");
            assert_eq!(world.requests().len(), before, "{:?}", world.requests());
            assert_eq!(
                asked(&rig, FILE_WORK),
                1,
                "the filing is not asked for again"
            );
            let input = last_observe_input(&rig);
            assert_eq!(
                (&input["seen"][REPO], &input["offline"]),
                (&serde_json::json!([1, 2]), &serde_json::json!(true))
            );
        }

        #[test_id(tb5x0za)]
        #[test]
        fn a_reopened_issue_whose_last_bead_turns_terminal_on_a_store_change_gets_its_reopen_reads_and_no_list_read(
        ) {
            let world = World::new(&[(1, true)]);
            world
                .store
                .lock()
                .unwrap()
                .push(("sp-a".into(), "github:o/r#1".into()));
            world
                .lifecycle
                .lock()
                .unwrap()
                .insert("sp-a".into(), ("WORKING".into(), 50));
            let (mut rig, _) = reading(&world);
            let before = world.requests().len();
            store_changed(&mut rig, 1, "lifecycle/sp-b");
            assert_eq!(
                world.requests().len(),
                before,
                "a bead in flight leaves nothing to read: {:?}",
                world.requests()
            );
            world
                .lifecycle
                .lock()
                .unwrap()
                .insert("sp-a".into(), ("DONE".into(), 60));
            store_changed(&mut rig, 2, "lifecycle/sp-a");
            let reads = &world.requests()[before..];
            assert!(
                reads.iter().any(|u| u.contains("/issues/1/events")),
                "{reads:?}"
            ); // not a path: a URL fragment
            assert!(!reads.iter().any(|u| u == LIST), "{reads:?}");
            assert_eq!(asked(&rig, FILE_WORK), 1, "the reopen is filed");
            let after = world.requests().len();
            world
                .store
                .lock()
                .unwrap()
                .push(("sp-c".into(), "github:o/r#1".into()));
            world
                .lifecycle
                .lock()
                .unwrap()
                .insert("sp-c".into(), ("WORKING".into(), 70));
            store_changed(&mut rig, 3, "lifecycle/sp-c");
            assert_eq!(
                world.requests().len(),
                after,
                "the new bead in flight asks nothing more: {:?}",
                world.requests()
            );
        }

        #[test_id(txui21z)]
        #[test]
        fn an_issue_delivery_that_arrives_with_a_store_change_still_reads_the_list() {
            let world = World::new(&[(1, false)]);
            let (mut rig, _) = reading(&world);
            rig.advance(60_000).unwrap();
            let before = world.list_reads();
            rig.deliver(
                runtime::event::STORE_STREAM,
                runtime::event::StoreChanged {
                    rev: 1,
                    keys: vec!["lifecycle/sp-a".into()],
                    reload: false,
                    ..Default::default()
                }
                .kind(),
            )
            .unwrap();
            issue_delivered(&mut rig, 1);
            rig.advance(60_000).unwrap();
            assert_eq!(world.list_reads(), before + 1);
        }

        #[test_id(t6ako00)]
        #[test]
        fn a_failed_filing_is_retried_at_its_due_whatever_store_changes_come_before_it() {
            let world = World::new(&[(1, false)]);
            let (rig, _) = reading(&world);
            let failed = Arc::new(AtomicUsize::new(0));
            let f = failed.clone();
            let mut rig = rig.double(FILE_WORK, move |_| {
                if f.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err("could not create a bead".into())
                } else {
                    Ok(String::new())
                }
            });
            world.opens(&[(1, false), (2, false)]);
            issue_delivered(&mut rig, 2);
            let lists = world.list_reads();
            rig.advance(RETRY_MS / 2).unwrap();
            rig.deliver(
                runtime::event::STORE_STREAM,
                runtime::event::StoreChanged {
                    rev: 1,
                    keys: vec!["lifecycle/sp-a".into()],
                    reload: false,
                    ..Default::default()
                }
                .kind(),
            )
            .unwrap();
            rig.advance(RETRY_MS / 4).unwrap();
            assert_eq!(
                (world.list_reads(), failed.load(Ordering::SeqCst)),
                (lists, 1),
                "the store change before the due reads no list"
            );
            rig.advance(RETRY_MS).unwrap();
            assert_eq!(
                (world.list_reads(), failed.load(Ordering::SeqCst)),
                (lists + 1, 2),
                "the due still reads the list and files again"
            );
        }
    }
}
