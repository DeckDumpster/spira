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
use task_kernel::Settings;

use gh_intake::logic as gh;
use gh_intake::ports::ExistingIssues;
use runtime::engine::{STORE_KEYS_OVERFLOW, STORE_KEY_PREFIX};
use runtime::event::*;
use serde::{Deserialize, Serialize};

use super::{commands, Cycle, Transition};
use crate::Host;
use task_kernel::answers::{answered_spec, carried, lost_at_restart, WATCH_PUBLISH};
use task_kernel::shape::{Retrying, Shape};
use task_kernel::watch_topics::{self, Standing, Watched};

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
const SHAPE: Shape = Shape {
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
            &task_kernel::watch_topics::digest_id("unclaimable/", &beads.join(",")),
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

/// Topic to payload.
type Topics = BTreeMap<String, serde_json::Value>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntakeGh {
    pub config: BTreeMap<String, String>,
}

impl IntakeGh {
    pub fn from_settings(settings: &impl Settings) -> Result<Self, String> {
        Ok(IntakeGh {
            config: super::pinned(settings, KEYS)?,
        })
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("intake.gh/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, Retrying::new(self, &SHAPE, RETRY_MS))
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
    stamp: &'a dyn Fn(&[std::path::PathBuf]) -> String,
}

impl gh_intake::ports::Repo for HeldSlugs<'_> {
    fn root_with_git(&self, name: &str) -> Option<String> {
        self.inner.root_with_git(name)
    }

    fn forge_slug(&self, name: &str) -> Option<String> {
        let root = self.inner.root_with_git(name)?;
        let root = std::path::Path::new(&root);
        let key = (self.stamp)(&match spira_config::git_refs::git_dirs(root) {
            Some((gitdir, common)) => vec![common.join("config"), gitdir.join("config.worktree")],
            None => vec![root.join(".git")],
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

/// What `intake.gh.observe` reads through: the run directory and store, the repositories under
/// the home, GitHub, and the clock.
pub struct ObservePorts<'a> {
    pub run: &'a std::path::Path,
    pub lc: spira_store::lc_call::LcClient,
    /// The home checkout and the registry of repositories under it, read once the world is not
    /// halted.
    pub repos: &'a dyn Fn() -> Result<(std::path::PathBuf, spira_config::repos::Registry), String>,
    /// A key that changes when any of the files does.
    pub stamp: &'a dyn Fn(&[std::path::PathBuf]) -> String,
    pub http: &'a dyn gh_intake::ports::Http,
    /// One GitHub API answer, counted under the caller.
    pub tally: fn(&str, Option<u16>),
    /// Epoch seconds.
    pub now_secs: &'a dyn Fn() -> u64,
}

/// `intake.gh.observe`: the targets, the store's refs, every open issue page and, for each
/// issue not yet handled, GitHub's trust answer.
pub fn observe(p: &ObservePorts, input: &str) -> Result<String, String> {
    let mut input: ObserveInput =
        serde_json::from_str(input).map_err(|e| format!("{NAME}: unreadable input: {e}"))?;
    let cfg = &input.cfg.clone();
    let now = (p.now_secs)();
    let halted = p.run.join("world.halted").exists();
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
    let (home, registry) = (p.repos)()?;
    let repo = HeldSlugs {
        stamp: p.stamp,
        run: p.run,
        inner: gh_intake::real::RealRepo::over(home.to_string_lossy().into_owned(), registry),
    };
    let targets = probe_targets(&repo, cfg, &mut input.seen)?;
    if targets.is_empty() {
        return serde_json::to_string(&empty).map_err(|e| e.to_string());
    }
    let api = Some(get(cfg, "SPIRA_GH_INTAKE_API"))
        .filter(|a| !a.is_empty())
        .unwrap_or(gh::GITHUB_API)
        .to_string();
    let http = Counted {
        inner: p.http,
        caller: NAME,
        tally: p.tally,
    };
    let held = DiskPages(p.run.join(PAGES_DIR));
    let by_ref = |r: &str| gh_intake::real::by_ref_on(&p.lc, r);
    let probed = probe(
        &targets,
        &http,
        &held,
        &api,
        &input,
        now,
        p.now_secs,
        &by_ref,
        &gh_intake::real::RealLifecycle::over(p.lc.clone()),
    )?;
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
    tally: fn(&str, Option<u16>),
}

impl Counted<'_> {
    fn tally(&self, status: Option<u16>) {
        (self.tally)(self.caller, status);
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

fn file<E: Host>(
    e: &E,
    s: &EffectSpec,
    labels: impl Fn(&BTreeMap<String, String>, &Filing) -> (String, String),
) -> Result<String, String> {
    use gh_intake::real::Filed;
    let p: Pinned<Filing> = parse(&s.input)?;
    let known = gh_intake::real::by_ref_on(
        &spira_store::lc_call::LcClient::socket(e.lc_socket()),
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
        lc: Some(spira_store::lc_call::LcClient::socket(e.lc_socket())),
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
pub fn run_file_work<E: Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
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
pub fn run_file_untrusted<E: Host>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    file(e, s, |_, _| {
        (gh::UNTRUSTED_LABEL.to_string(), "4".to_string())
    })
}

/// `intake.gh.note_seen`: the re-ingest note on the bead already tracking the ref.
pub fn run_note_seen<E: Host>(_: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    use gh_intake::ports::Bd;
    let p: Pinned<Note> = parse(&s.input)?;
    bd()?
        .note(&p.act.id, &p.act.text)
        .then(|| format!("noted {}", p.act.id))
        .ok_or_else(|| format!("could not note {}", p.act.id))
}

/// `intake.gh.close_promoted`: closes the untrusted record through the lifecycle machine.
pub fn run_close_promoted<E: Host>(_: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    use gh_intake::ports::Bd;
    let p: Pinned<Close> = parse(&s.input)?;
    bd()?
        .close(&p.act.id, &p.act.reason)
        .then(|| format!("closed {}", p.act.id))
        .ok_or_else(|| format!("could not close {}", p.act.id))
}

/// `intake.gh.digest`: one operator note per slug listing its new untrusted issues.
pub fn run_digest<E: Host>(_: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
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
pub fn run_unverifiable<E: Host>(_: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    use gh_intake::ports::Mail;
    let p: Pinned<Unverifiable> = parse(&s.input)?;
    let (subject, body) = gh::unverifiable_note(&p.act.login, &p.act.slug);
    mail(&p.cfg)
        .send_operator_note(&subject, body.as_bytes())
        .then(|| subject.clone())
        .ok_or_else(|| format!("could not send: {subject}"))
}

/// `intake.gh.publish`: the issues that changed, each retained on its own topic. The first
/// publish connects, so `publisher/intake.gh` reads up.
pub fn run_publish<E: Needs>(e: &E, _key: &str, s: &EffectSpec) -> Result<String, String> {
    e.issue_connect();
    e.issue_publish(&s.input)
}

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    fn issue_connect(&self);
    fn issue_publish(&self, input: &str) -> Result<String, String>;
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host + Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Only(&["planning/", "lifecycle/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: IntakeGh::boot,
        cadence_ms: |_| WAKE_GAP_MS,
        files: |_| vec![],
        units: |_| vec![],
        forge: &[runtime::ForgeKind::Issue],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[
            (FILE_WORK, run_file_work),
            (FILE_UNTRUSTED, run_file_untrusted),
            (NOTE_SEEN, run_note_seen),
            (CLOSE_PROMOTED, run_close_promoted),
            (DIGEST, run_digest),
            (UNVERIFIABLE, run_unverifiable),
            (PUBLISH, run_publish),
        ],
        keys: &[KEYS],
        wake: |_, w| runtime::Wake { keys: true, ..w },
        build: |s| crate::refuse(NAME, IntakeGh::from_settings(s)).registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    (
        "intake.gh.close_promoted",
        runtime::pools::EffectClass::Store,
    ),
    ("intake.gh.digest", runtime::pools::EffectClass::Store),
    (
        "intake.gh.file_untrusted",
        runtime::pools::EffectClass::Store,
    ),
    ("intake.gh.file_work", runtime::pools::EffectClass::Store),
    ("intake.gh.note_seen", runtime::pools::EffectClass::Store),
    ("intake.gh.observe", runtime::pools::EffectClass::Forge),
    ("intake.gh.publish", runtime::pools::EffectClass::Host),
    ("intake.gh.unverifiable", runtime::pools::EffectClass::Store),
];

#[cfg(test)]
impl Needs for crate::tests::Nowhere {
    fn issue_connect(&self) {}
    fn issue_publish(&self, _: &str) -> Result<String, String> {
        unreachable!("no row is run here")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SLUG: &str = "org/repo";
    const NOW: u64 = 10_000_000;

    fn target(existing: Option<ExistingIssues>) -> Target {
        Target {
            slug: SLUG.into(),
            bead_repo: "brepo".into(),
            root_ok: true,
            existing_issues: existing,
        }
    }

    fn issue(number: u64) -> GhIssue {
        GhIssue {
            number,
            title: format!("title {number}"),
            body: "body".into(),
            author: "stranger".into(),
            is_pr: false,
            reopened: false,
        }
    }

    fn snap(existing: Option<ExistingIssues>, issues: Vec<GhIssue>) -> Snapshot {
        Snapshot {
            halted: false,
            targets: vec![target(existing)],
            store: vec![],
            now: NOW,
            pages: BTreeMap::from([(SLUG.to_string(), Pages::Issues(issues))]),
            accept: vec![],
            contributor_hidden: vec![],
            reopens: vec![],
            closed: vec![],
            offline: false,
        }
    }

    fn seen(numbers: &[u64]) -> Carry {
        Carry {
            seen: BTreeMap::from([(SLUG.to_string(), numbers.to_vec())]),
            untrusted: BTreeMap::from([(SLUG.to_string(), vec![])]),
            ..Carry::default()
        }
    }

    fn accept(number: u64, has_access: bool) -> Accept {
        Accept {
            slug: SLUG.into(),
            number,
            actor: Some("maint".into()),
            has_access,
            hidden: false,
        }
    }

    fn names(acts: &[EffectSpec]) -> Vec<&str> {
        acts.iter().map(|a| a.name.as_str()).collect()
    }

    fn known(id: &str, ext_ref: &str, state: &str) -> KnownRef {
        KnownRef {
            id: id.into(),
            ext_ref: ext_ref.into(),
            labels: vec![],
            state: state.into(),
            updated_at: 0,
        }
    }

    #[test_id(td2h6y7)]
    #[test]
    fn an_issue_steps_from_unseen_only_by_the_transitions_the_table_lists() {
        assert_eq!(
            step(IssueState::Unseen, "baseline"),
            Ok(IssueState::SeenBaseline)
        );
        assert_eq!(
            step(IssueState::Unseen, "trusted"),
            Ok(IssueState::WorkFiled)
        );
        assert_eq!(
            step(IssueState::Unseen, "untrusted"),
            Ok(IssueState::UntrustedRecorded)
        );
        assert_eq!(
            step(IssueState::UntrustedRecorded, "accepted"),
            Ok(IssueState::Promoted)
        );
    }

    #[test_id(ti0unnf)]
    #[test]
    fn a_step_the_table_lacks_is_refused_naming_the_state_the_issue_is_in() {
        let err = step(IssueState::WorkFiled, "accepted").unwrap_err();
        assert!(
            err.contains("WorkFiled") && err.contains("accepted"),
            "{err}"
        );
        assert!(step(IssueState::Unseen, "accepted").is_err());
    }

    #[test_id(tk0qm73)]
    #[test]
    fn a_halted_snapshot_decides_nothing_and_leaves_the_carry() {
        let mut s = snap(Some(ExistingIssues::File), vec![issue(1)]);
        s.halted = true;
        let carry = seen(&[7]);
        let (next, acts, refused) = decide(&carry, &s);
        assert_eq!((next, acts, refused), (carry, vec![], None));
    }

    #[test_id(tww48o1)]
    #[test]
    fn a_target_whose_repo_does_not_resolve_refuses_and_files_nothing() {
        let mut s = snap(Some(ExistingIssues::File), vec![issue(1)]);
        s.targets[0].root_ok = false;
        let (_, acts, refused) = decide(&Carry::default(), &s);
        assert!(acts.is_empty());
        let line = refused.expect("a refusal");
        assert!(line.starts_with("gh-intake: "), "{line}");
        assert!(line.contains("brepo"), "{line}");
    }

    #[test_id(t3cihyh)]
    #[test]
    fn a_first_read_with_no_choice_baselines_nothing_and_holds_the_slug() {
        let s = snap(None, vec![issue(1), issue(2)]);
        let (next, acts, _) = decide(&Carry::default(), &s);
        assert!(acts.is_empty());
        assert!(!next.seen.contains_key(SLUG));
    }

    #[test_id(tx8aohn)]
    #[test]
    fn a_first_read_that_is_from_now_baselines_every_open_issue_without_filing() {
        let s = snap(Some(ExistingIssues::FromNow), vec![issue(2), issue(1)]);
        let (next, acts, _) = decide(&Carry::default(), &s);
        assert!(acts.iter().all(|a| a.name == PUBLISH), "{:?}", names(&acts));
        assert_eq!(next.seen[SLUG], [1, 2]);
        assert_eq!(next.untrusted[SLUG], Vec::<u64>::new());
    }

    #[test_id(tcsmqnu)]
    #[test]
    fn a_first_read_that_files_existing_issues_treats_them_as_unseen() {
        let mut s = snap(Some(ExistingIssues::File), vec![issue(1)]);
        s.accept = vec![accept(1, true)];
        let (next, acts, _) = decide(&Carry::default(), &s);
        assert_eq!(names(&acts)[0], FILE_WORK);
        assert_eq!(acts[0].key, "github:org/repo#1");
        assert_eq!(next.filing[SLUG], [1]);
        assert!(!next.seen[SLUG].contains(&1));
    }

    #[test_id(tlykuil)]
    #[test]
    fn a_new_issue_whose_author_cannot_file_work_is_recorded_untrusted_and_digested() {
        let s = snap(Some(ExistingIssues::FromNow), vec![issue(1), issue(2)]);
        let (next, acts, _) = decide(&seen(&[1]), &s);
        let ns = names(&acts);
        assert!(
            ns.contains(&FILE_UNTRUSTED) && ns.contains(&DIGEST),
            "{ns:?}"
        );
        assert!(!ns.contains(&FILE_WORK));
        let digest = acts.iter().find(|a| a.name == DIGEST).unwrap();
        assert_eq!(digest.key, "org/repo/2");
        assert_eq!(next.filing[SLUG], [2]);
        assert_eq!(next.digested[SLUG], [2]);
    }

    #[test_id(trekjos)]
    #[test]
    fn a_new_issue_accepted_by_a_trusted_login_becomes_a_work_filing() {
        let mut s = snap(Some(ExistingIssues::FromNow), vec![issue(3)]);
        s.accept = vec![accept(3, true)];
        let (next, acts, _) = decide(&seen(&[]), &s);
        assert_eq!(names(&acts), [FILE_WORK]);
        let filing: Filing = serde_json::from_str(&acts[0].input).unwrap();
        assert_eq!(
            (filing.ext_ref.as_str(), filing.bead_repo.as_str()),
            ("github:org/repo#3", "brepo")
        );
        assert!(filing.reopen_of.is_empty());
        assert_eq!(next.filing[SLUG], [3]);
    }

    #[test_id(tarq0qw)]
    #[test]
    fn a_pull_request_is_never_filed() {
        let mut pr = issue(4);
        pr.is_pr = true;
        let s = snap(Some(ExistingIssues::FromNow), vec![pr]);
        let (next, acts, _) = decide(&seen(&[]), &s);
        assert!(acts.iter().all(|a| a.name == PUBLISH));
        assert!(next.filing.is_empty());
    }

    #[test_id(t226mam)]
    #[test]
    fn an_issue_the_store_already_tracks_is_noted_once_and_then_seen() {
        let mut s = snap(Some(ExistingIssues::FromNow), vec![issue(5)]);
        s.store = vec![known("b-1", "github:org/repo#5", "WORKING")];
        let (next, acts, _) = decide(&seen(&[]), &s);
        assert_eq!(names(&acts), [NOTE_SEEN]);
        assert_eq!(acts[0].key, "b-1/github:org/repo#5");
        assert_eq!(next.seen[SLUG], [5]);
        let (_, again, _) = decide(&next, &s);
        assert!(again.is_empty(), "{:?}", names(&again));
    }

    #[test_id(t77paos)]
    #[test]
    fn an_untrusted_record_whose_issue_is_accepted_is_closed_and_filed_as_work() {
        let mut s = snap(Some(ExistingIssues::FromNow), vec![issue(6)]);
        s.store = vec![known("u-1", "github-untrusted:org/repo#6", "READY")];
        s.accept = vec![accept(6, true)];
        let mut carry = seen(&[6]);
        carry.untrusted.insert(SLUG.into(), vec![6]);
        let (next, acts, _) = decide(&carry, &s);
        assert_eq!(names(&acts), [CLOSE_PROMOTED, FILE_WORK]);
        assert_eq!(acts[0].key, "u-1");
        assert_eq!(next.filing[SLUG], [6]);
        assert!(!next.seen[SLUG].contains(&6));
        assert!(next.untrusted[SLUG].is_empty());
    }

    #[test_id(t2imkex)]
    #[test]
    fn an_accept_by_a_login_without_access_leaves_an_untrusted_record_alone() {
        let mut s = snap(Some(ExistingIssues::FromNow), vec![issue(6)]);
        s.store = vec![known("u-1", "github-untrusted:org/repo#6", "READY")];
        s.accept = vec![accept(6, false)];
        let mut carry = seen(&[6]);
        carry.untrusted.insert(SLUG.into(), vec![6]);
        let (next, acts, _) = decide(&carry, &s);
        assert!(acts.is_empty(), "{:?}", names(&acts));
        assert_eq!(next.untrusted[SLUG], [6]);
    }

    #[test_id(tqi4ane)]
    #[test]
    fn a_hidden_accept_actor_is_told_to_the_operator_once() {
        let mut s = snap(Some(ExistingIssues::FromNow), vec![issue(7)]);
        let mut a = accept(7, false);
        a.hidden = true;
        s.accept = vec![a];
        let (next, acts, _) = decide(&seen(&[]), &s);
        let note = acts
            .iter()
            .find(|a| a.name == UNVERIFIABLE)
            .expect("a note");
        assert_eq!(note.key, "org/repo/maint");
        assert_eq!(next.warned[SLUG], [(7, "maint".to_string())]);
    }

    #[test_id(trli57w)]
    #[test]
    fn an_offline_pass_files_no_untrusted_record_and_keeps_the_ask_standing() {
        let mut s = snap(Some(ExistingIssues::FromNow), vec![issue(8)]);
        s.offline = true;
        let mut carry = seen(&[]);
        carry.filing.insert(SLUG.into(), vec![8]);
        let (next, acts, _) = decide(&carry, &s);
        assert!(acts.iter().all(|a| a.name == PUBLISH));
        assert_eq!(next.filing[SLUG], [8]);
        assert_eq!(next.last_ok_hour, None);
    }

    #[test_id(tkkxllu)]
    #[test]
    fn a_good_read_records_the_hour_of_the_last_success() {
        let s = snap(Some(ExistingIssues::FromNow), vec![]);
        let (next, _, _) = decide(&Carry::default(), &s);
        assert_eq!(next.last_ok_hour, Some(NOW / HOUR_S));
    }

    #[test_id(ty9isge)]
    #[test]
    fn a_rate_limit_with_no_good_read_yet_starts_the_alarm_clock_and_refuses_nothing() {
        let mut s = snap(Some(ExistingIssues::File), vec![]);
        s.pages
            .insert(SLUG.into(), Pages::RateLimited { reset: NOW + 60 });
        let (next, _, refused) = decide(&Carry::default(), &s);
        assert_eq!(next.last_ok_hour, Some(NOW / HOUR_S));
        assert_eq!(refused, None);
    }

    #[test_id(tyi4v9v)]
    #[test]
    fn a_rate_limit_older_than_the_alarm_bound_refuses_naming_the_reset() {
        let mut s = snap(Some(ExistingIssues::File), vec![]);
        s.pages.insert(SLUG.into(), Pages::RateLimited { reset: 0 });
        let carry = Carry {
            last_ok_hour: Some(1),
            ..Carry::default()
        };
        let (_, _, refused) = decide(&carry, &s);
        let line = refused.expect("an alarm");
        assert!(
            line.contains("rate limit") && line.contains("reset unknown"),
            "{line}"
        );
        let mut recent = carry.clone();
        recent.last_ok_hour = Some(NOW / HOUR_S);
        assert_eq!(decide(&recent, &s).2, None);
    }

    #[test_id(tj7nsn5)]
    #[test]
    fn a_page_that_errored_or_is_missing_leaves_the_slug_untouched() {
        let mut s = snap(Some(ExistingIssues::File), vec![]);
        s.pages.insert(SLUG.into(), Pages::Error("boom".into()));
        let carry = seen(&[1]);
        let (next, acts, refused) = decide(&carry, &s);
        assert_eq!((next, acts, refused), (carry.clone(), vec![], None));
        s.pages.clear();
        assert_eq!(decide(&carry, &s).0, carry);
    }

    #[test_id(tbgrhlb)]
    #[test]
    fn a_refusal_of_a_ref_no_target_holds_any_more_is_forgotten() {
        let s = snap(Some(ExistingIssues::File), vec![]);
        let mut carry = seen(&[]);
        let r = Refusal {
            bead_repo: "x".into(),
            why: "w".into(),
            at: 1,
            door: false,
        };
        carry.refused.insert("github:org/repo#1".into(), r.clone());
        carry.refused.insert("github:other/repo#1".into(), r);
        let (next, _, _) = decide(&carry, &s);
        assert!(!next.refused.contains_key("github:other/repo#1"));
    }

    #[test_id(tzffs7o)]
    #[test]
    fn a_reopened_issue_whose_beads_have_settled_is_filed_again_naming_the_earlier_beads() {
        let mut i = issue(9);
        i.reopened = true;
        let mut s = snap(Some(ExistingIssues::FromNow), vec![i]);
        let mut b = known("b-9", "github:org/repo#9", "LANDED");
        b.updated_at = 100;
        s.store = vec![b];
        s.reopens = vec![Reopened {
            slug: SLUG.into(),
            number: 9,
            at: 500,
            at_text: "then".into(),
            actor: "maint".into(),
            has_access: true,
            hidden: false,
            comments: vec![],
        }];
        let (next, acts, _) = decide(&seen(&[9]), &s);
        let work = acts.iter().find(|a| a.name == FILE_WORK).expect("a refile");
        assert_eq!(work.key, "github:org/repo#9@b-9");
        let filing: Filing = serde_json::from_str(&work.input).unwrap();
        assert_eq!(filing.reopen_of, ["b-9"]);
        assert_eq!(next.filing[SLUG], [9]);
    }

    #[test_id(tdosqwi)]
    #[test]
    fn a_reopened_issue_with_no_answer_from_github_keeps_its_carry_and_asks_nothing() {
        let mut i = issue(9);
        i.reopened = true;
        let mut s = snap(Some(ExistingIssues::FromNow), vec![i]);
        s.store = vec![known("b-9", "github:org/repo#9", "LANDED")];
        let (next, acts, _) = decide(&seen(&[9]), &s);
        assert!(
            acts.iter()
                .all(|a| a.name != FILE_WORK && a.name != NOTE_SEEN),
            "{:?}",
            names(&acts)
        );
        assert_eq!(next.seen[SLUG], [9]);
    }

    #[test_id(tecmpbe)]
    #[test]
    fn an_issue_that_enters_the_open_set_is_published_on_its_bead_repo_topic() {
        let s = snap(Some(ExistingIssues::FromNow), vec![issue(1), issue(2)]);
        let mut carry = seen(&[1, 2]);
        carry.open.insert(SLUG.into(), vec![1]);
        let (next, acts, _) = decide(&carry, &s);
        let publish = acts.iter().find(|a| a.name == PUBLISH).expect("publish");
        let topics: Topics = serde_json::from_str(&publish.input).unwrap();
        assert_eq!(topics.keys().collect::<Vec<_>>(), ["issue/brepo/2"]);
        assert_eq!(topics["issue/brepo/2"]["state"], "OPEN");
        assert_eq!(next.open[SLUG], [1, 2]);
    }

    #[test_id(tj1le3m)]
    #[test]
    fn an_issue_that_left_the_page_is_carried_until_an_answer_settles_it_then_published_closed() {
        let s = snap(Some(ExistingIssues::FromNow), vec![]);
        let mut carry = seen(&[3]);
        carry.open.insert(SLUG.into(), vec![3]);
        let (next, acts, _) = decide(&carry, &s);
        assert!(acts.iter().all(|a| a.name != PUBLISH));
        assert_eq!(next.open[SLUG], [3]);

        let mut answered = s.clone();
        answered.closed = vec![Closed {
            slug: SLUG.into(),
            number: 3,
            reason: "completed".into(),
            at: 42,
            ..Closed::default()
        }];
        let (next, acts, _) = decide(&carry, &answered);
        let publish = acts.iter().find(|a| a.name == PUBLISH).expect("publish");
        let topics: Topics = serde_json::from_str(&publish.input).unwrap();
        assert_eq!(topics["issue/brepo/3"]["state"], "CLOSED");
        assert_eq!(topics["issue/brepo/3"]["reason"], "completed");
        assert!(next.open[SLUG].is_empty());
    }

    #[test_id(t26lx6y)]
    #[test]
    fn an_issue_gone_from_github_leaves_the_open_set_without_a_publication() {
        let mut s = snap(Some(ExistingIssues::FromNow), vec![]);
        s.closed = vec![Closed {
            slug: SLUG.into(),
            number: 3,
            gone: true,
            ..Closed::default()
        }];
        let mut carry = seen(&[3]);
        carry.open.insert(SLUG.into(), vec![3]);
        let (next, acts, _) = decide(&carry, &s);
        assert!(acts.iter().all(|a| a.name != PUBLISH));
        assert!(next.open[SLUG].is_empty());
    }

    #[test_id(t6mb61u)]
    #[test]
    fn a_ref_belongs_to_a_slug_only_on_a_whole_slug_followed_by_an_issue_number() {
        assert!(is_ref_of("github:org/repo#1", "org/repo"));
        assert!(is_ref_of("github-untrusted:org/repo#1", "org/repo"));
        assert!(!is_ref_of("github:org/repo-two#1", "org/repo"));
        assert!(!is_ref_of("other:org/repo#1", "org/repo"));
    }

    #[test_id(tpdegtw)]
    #[test]
    fn the_unclaimable_are_the_in_flight_work_beads_lacking_the_scope_label() {
        let mut s = snap(Some(ExistingIssues::File), vec![]);
        let mut scoped = known("b-1", "github:org/repo#1", "WORKING");
        scoped.labels = vec!["scope:x".into()];
        s.store = vec![
            scoped,
            known("b-2", "github:org/repo#2", "WORKING"),
            known("b-3", "github:org/repo#3", "LANDED"),
            known("b-4", "github-untrusted:org/repo#4", "READY"),
            known("b-5", "github:org/repo#5", ""),
        ];
        assert_eq!(
            unclaimable(&s, "scope:x"),
            ["b-2 github:org/repo#2", "b-5 github:org/repo#5"]
        );
    }

    fn rate_limited(reset: u64) -> Snapshot {
        let mut s = snap(Some(ExistingIssues::File), vec![]);
        s.pages.insert(SLUG.into(), Pages::RateLimited { reset });
        s
    }

    #[test_id(tvou04b)]
    #[test]
    fn a_rate_limit_is_looked_at_again_when_it_resets_or_a_retry_apart_when_it_names_no_future_reset(
    ) {
        let carry = Carry::default();
        assert_eq!(
            look_after_ms(&carry, &rate_limited(NOW + 90), false),
            Some(90_000)
        );
        assert_eq!(
            look_after_ms(&carry, &rate_limited(0), false),
            Some(RETRY_MS)
        );
        assert_eq!(
            look_after_ms(&carry, &rate_limited(NOW - 1), false),
            Some(RETRY_MS)
        );
    }

    #[test_id(tl5bqjd)]
    #[test]
    fn an_unraised_alarm_pulls_the_next_look_to_the_moment_it_is_due() {
        let carry = Carry {
            last_ok_hour: Some(NOW / HOUR_S),
            ..Carry::default()
        };
        let s = rate_limited(NOW + 100_000);
        let due_s = (NOW / HOUR_S) * HOUR_S + gh::RATE_LIMIT_ALARM_SECS as u64 + 1 - NOW;
        assert_eq!(look_after_ms(&carry, &s, false), Some(due_s * 1_000));
        assert_eq!(look_after_ms(&carry, &s, true), Some(100_000 * 1_000));
    }

    #[test_id(tm1h2bg)]
    #[test]
    fn a_failed_read_or_a_carried_open_number_the_page_lacks_asks_for_a_retry() {
        let mut s = snap(Some(ExistingIssues::File), vec![]);
        s.pages.insert(SLUG.into(), Pages::Error("x".into()));
        assert_eq!(look_after_ms(&Carry::default(), &s, false), Some(RETRY_MS));

        let s = snap(Some(ExistingIssues::File), vec![issue(1)]);
        let mut carry = Carry::default();
        carry.open.insert(SLUG.into(), vec![1, 2]);
        assert_eq!(look_after_ms(&carry, &s, false), Some(RETRY_MS));
        carry.open.insert(SLUG.into(), vec![1]);
        assert_eq!(look_after_ms(&carry, &s, false), None);
    }

    #[test_id(t9cf4ix)]
    #[test]
    fn a_retry_is_asked_at_the_earlier_of_the_ask_and_a_due_still_ahead() {
        let mut carry = Carry::default();
        assert_eq!(retry_by(&carry, 100, 500), Some(500));
        carry.look_at = Some(300);
        assert_eq!(retry_by(&carry, 100, 500), Some(300));
        carry.look_at = Some(900);
        assert_eq!(retry_by(&carry, 100, 500), Some(500));
        carry.look_at = Some(50);
        assert_eq!(retry_by(&carry, 100, 500), Some(500));
    }

    #[test_id(tw4cw2y)]
    #[test]
    fn the_first_refusal_text_stands_and_only_a_door_refusal_replaces_it() {
        let mut refused = BTreeMap::new();
        let r = |why: &str, door: bool, repo: &str| Refusal {
            bead_repo: repo.into(),
            why: why.into(),
            at: 1,
            door,
        };
        record(&mut refused, "e".into(), r("first", false, "a"));
        record(&mut refused, "e".into(), r("second", false, "b"));
        assert_eq!(
            (refused["e"].why.as_str(), refused["e"].bead_repo.as_str()),
            ("first", "b")
        );
        record(&mut refused, "e".into(), r("door", true, "b"));
        assert_eq!(
            (refused["e"].why.as_str(), refused["e"].door),
            ("door", true)
        );
        record(&mut refused, "e".into(), r("later", true, "b"));
        assert_eq!(refused["e"].why, "door");
    }

    #[test_id(tes8gkz)]
    #[test]
    fn a_line_over_the_topic_bound_loses_its_middle_and_keeps_its_end() {
        let short = "short".to_string();
        assert_eq!(keeping_the_end(short.clone()), short);
        let long = format!("{}MIDDLE{}END-MARK", "a".repeat(2_000), "b".repeat(500));
        let cut = keeping_the_end(long);
        assert!(cut.len() <= watch_topics::LINE_BYTES, "{}", cut.len());
        assert!(cut.ends_with("END-MARK") && cut.contains(" … "));
    }

    #[test_id(tkm9axy)]
    #[test]
    fn refused_filings_are_one_condition_per_bead_repo_naming_the_earliest_reason() {
        let mut refused = BTreeMap::new();
        let r = |why: &str, at: u64, repo: &str| Refusal {
            bead_repo: repo.into(),
            why: why.into(),
            at,
            door: false,
        };
        refused.insert("github:o/r#2".to_string(), r("late", 9, "brepo"));
        refused.insert("github:o/r#1".to_string(), r("early", 3, "brepo"));
        refused.insert("github:o/r#3".to_string(), r("other", 5, "crepo"));
        let held = refused_filings(&refused);
        assert_eq!(held.len(), 2);
        assert_eq!(held[0].id, "refused/brepo");
        assert!(
            held[0].line.contains("github:o/r#1, github:o/r#2") && held[0].line.ends_with("early"),
            "{}",
            held[0].line
        );
        assert_eq!(held[1].subject, "crepo");
    }

    #[test_id(tq80c83)]
    #[test]
    fn an_unread_slug_with_no_choice_is_held_with_the_command_that_sets_it() {
        let s = snap(None, vec![issue(1), issue(2)]);
        let held = held_backlogs(&Watched::default(), &s, &BTreeMap::new());
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].id, "backlog/org/repo");
        assert!(held[0].line.contains("2 open issue(s)"), "{}", held[0].line);
        let read = BTreeMap::from([(SLUG.to_string(), vec![])]);
        assert!(held_backlogs(&Watched::default(), &s, &read).is_empty());
    }

    #[test_id(tejnbvm)]
    #[test]
    fn a_halted_pass_ends_no_condition_and_keeps_what_was_held() {
        let mut s = snap(Some(ExistingIssues::File), vec![]);
        s.halted = true;
        let held = Standing {
            id: "x".into(),
            subject: "y".into(),
            line: "z".into(),
        };
        let watch = Watched {
            held: vec![held.clone()],
            ..Watched::default()
        };
        assert_eq!(standing(&watch, &s, None, None, &Carry::default()), [held]);
    }

    #[test_id(tjcjxbx)]
    #[test]
    fn a_refusal_from_an_unresolved_root_is_held_on_that_bead_repo() {
        let mut s = snap(Some(ExistingIssues::File), vec![]);
        s.targets[0].root_ok = false;
        let held = standing(
            &Watched::default(),
            &s,
            Some("line"),
            None,
            &Carry::default(),
        );
        assert_eq!(
            (held[0].id.as_str(), held[0].subject.as_str()),
            ("root/brepo", "brepo")
        );
    }

    #[test_id(tbjsvu0)]
    #[test]
    fn a_publication_is_keyed_by_time_and_content_and_asked_only_for_a_change() {
        assert!(publication(&Topics::new(), NOW).is_none());
        let t = Topics::from([("a".to_string(), serde_json::json!(1))]);
        let u = Topics::from([("a".to_string(), serde_json::json!(2))]);
        let one = publication(&t, NOW).unwrap();
        assert_eq!(one.name, PUBLISH);
        assert_ne!(one.key, publication(&u, NOW).unwrap().key);
        assert_ne!(one.key, publication(&t, NOW + 1).unwrap().key);
        assert_eq!(one.key, publication(&t, NOW).unwrap().key);
    }

    #[test_id(tsc2igk)]
    #[test]
    fn a_publish_connects_the_issue_publisher_before_it_publishes() {
        struct Told(std::cell::RefCell<Vec<String>>);
        impl Needs for Told {
            fn issue_connect(&self) {
                self.0.borrow_mut().push("connect".into());
            }
            fn issue_publish(&self, input: &str) -> Result<String, String> {
                self.0.borrow_mut().push(format!("publish {input}"));
                Ok("published".into())
            }
        }
        let told = Told(Default::default());
        let spec = EffectSpec::keyed(PUBLISH, "k", "topics", 1_000);
        assert_eq!(run_publish(&told, "k", &spec), Ok("published".into()));
        assert_eq!(*told.0.borrow(), ["connect", "publish topics"]);
    }
}
