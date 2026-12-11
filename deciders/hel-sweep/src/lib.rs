//! What `hel.sweep` decides: each `spira/*` branch's fate in one repository at a time (keep, send,
//! archive, free its worktree, close on land), the pass it carries and the effects it asks for. It
//! does no input or output; the observe and the effect runners are in `worker-housekeeping`'s `hel_sweep`.

use std::collections::{BTreeMap, BTreeSet};

use decider::{Effect, Request};
use serde::{Deserialize, Serialize};
use unit_model::Exit;

use crate::sentinel_pure::is_terminal;

mod decide;
pub mod rules;
pub use decide::*;
use rules::Disp;

pub const NAME: &str = "hel.sweep";
pub const STREAM: &str = "task.hel.sweep";
pub const TICK: &str = "hel.sweep.tick";
pub const STATE: &str = "hel.sweep.state";
pub const HEARD: &str = "hel.sweep.heard";

pub const OBSERVE: &str = "hel.sweep.observe";
pub const PR_TIP: &str = "hel.sweep.pr_tip";
pub const SEND: &str = "hel.sweep.send";
pub const CONTENT_ON_BASE: &str = "hel.sweep.content_on_base";
pub const CLOSE_ON_LAND: &str = "hel.sweep.close_on_land";
pub const ARCHIVE: &str = "hel.sweep.archive";
pub const FREE_WORKTREE: &str = "hel.sweep.free_worktree";
pub const ORPHAN_WORKTREE: &str = "hel.sweep.orphan_worktree";
pub const PRUNE: &str = "hel.sweep.prune";
pub const EFFECTS: &[&str] = &[
    OBSERVE,
    PR_TIP,
    SEND,
    CONTENT_ON_BASE,
    CLOSE_ON_LAND,
    ARCHIVE,
    FREE_WORKTREE,
    ORPHAN_WORKTREE,
    PRUNE,
];

/// The shortest time between two of its turns woken by what it reads.
pub const MIN_GAP_MS: u64 = 90_000;
/// The pass deadline in carried state.
pub const BUDGET_KEY: &str = "SPIRA_RUNTIME_HEL_SWEEP_BUDGET_SECS";
/// Milliseconds of rest after each send leg starts.
pub const PACE_KEY: &str = "SPIRA_HEL_PACE_MS";
pub const SUBMITTED_LABEL_KEY: &str = "SPIRA_SUBMITTED_LABEL";
pub const KEYS: &[&str] = &[
    BUDGET_KEY,
    "SPIRA_RUN",
    "SPIRA_REAPLOG",
    SUBMITTED_LABEL_KEY,
    "SPIRA_GH",
    "SPIRA_GH_TIMEOUT",
    "SPIRA_RELEASE",
    PACE_KEY,
];

pub const OBSERVE_DEADLINE_MS: u64 = 120_000;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Base {
    pub landref: String,
    pub landrefs: Vec<String>,
    pub remote: String,
    pub sha: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Branch {
    pub id: String,
    pub br: String,
    pub tip: String,
    pub ahead: u32,
    pub content_on_base: bool,
    pub merges_clean: bool,
    pub cherry_unapplied: u32,
    pub landed_by_subject: bool,
    pub has_own_commit: bool,
    pub only_stacked_base: bool,
    pub base_names: Vec<String>,
    pub worktree: Option<String>,
    /// The merged PR's head, read by the observe only where the rules reach the forge.
    pub pr_merged_tip: Option<String>,
    /// The forge read did not answer: gh's exit code and stderr. The branch is judged as unmerged.
    pub pr_failure: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Orphan {
    pub id: String,
    pub path: String,
    pub br: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Bead {
    pub labels: Vec<String>,
    pub supersedes: Vec<String>,
}

/// One repository's observe. Halted carries nothing else.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub repo: String,
    pub halted: bool,
    pub base: Base,
    pub branches: Vec<Branch>,
    pub orphans: Vec<Orphan>,
    pub rows: BTreeMap<String, String>,
    /// Live beads holding an ask: their landing cannot be recorded yet. The decider's own store
    /// read ([`ASKING`]), not the observe's.
    pub asking: BTreeSet<String>,
    pub beads: BTreeMap<String, Bead>,
    /// A bead whose store did not answer is held (the positive control).
    pub holders: BTreeMap<String, String>,
    /// The repositories after this one, in registry order: the next observe's input is the first.
    pub repos: Vec<String>,
    /// The repository's forge slug, lowercase; empty when it has none.
    pub forge: String,
    /// The branch this observe resumed after, empty from the start.
    pub resumed_after: String,
    /// The last branch judged by an observe its time slice cut, empty when it walked to the end.
    pub cut_at: String,
    /// The repository's branches could not be read.
    pub unread: bool,
    /// The row states or the land ref's sha could not be read: no input can be seen to move.
    pub inputs_unread: bool,
}

impl Snapshot {
    /// Whether `b` stands as it did when `recorded` failed; an input that could not be read has not moved.
    fn unmoved(&self, recorded: &str, b: &Branch) -> bool {
        self.inputs_unread || recorded == inputs_of(self, &b.id, &b.tip)
    }

    /// Whether this observe would have listed `br` had it existed: only then is its absence "gone".
    fn covers(&self, br: &str) -> bool {
        !self.unread
            && br > self.resumed_after.as_str()
            && (self.cut_at.is_empty() || br <= self.cut_at.as_str())
    }
}

/// The prefix of a `pull_request` delivery in a wake's deliveries; the rest names the repository.
pub const PULL_REQUEST_DELIVERY: &str = "forge:pull_request:";

/// What the observe is asked: the repository (the first registered when empty) and the resume
/// cursor of each repository.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ObserveIn {
    pub repo: String,
    pub cursors: BTreeMap<String, String>,
    /// The forge repositories a `pull_request` delivery named since their last observe: the only
    /// cause, besides a first look, to fetch a remote.
    pub pulled: BTreeSet<String>,
}

/// The prune's answer: whether a branch sorts after the cursor it was asked with.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pruned {
    pub repo: String,
    pub after: String,
    pub unwalked: bool,
}

/// The pass machine. `Observing` is read from older journals and never entered: a pass walking
/// between repositories is `Acting` with no job.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Idle,
    Observing,
    Acting,
    BudgetSpent,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pass {
    pub started: u64,
}

/// Where a pass is among the repositories. Not among the rows a restart keeps: after one, `live`
/// is false and the pass walks again from the first repository.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Walk {
    pub repos_left: Vec<String>,
    pub live: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tally {
    pub sent: u32,
    pub failed: u32,
    pub refused: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub phase: Phase,
    pub last_fired: Option<u64>,
    pub pass: Option<Pass>,
    pub walk: Walk,
    pub tally: Tally,
    /// The pass's acts still without an answer, by key: a send leg by `repo:br:tip` (answered
    /// by its unit's `unit.ran`), every other act by `<kind>:<repo>:<id>` (answered by its outcome).
    pub jobs: BTreeMap<String, Job>,
    /// `repo:br` to the [`Job::inputs`] of that branch's last failed act.
    pub refused: BTreeMap<String, String>,
    /// Each repository's resume cursor: branches sort by refname, so the next observe of it judges
    /// only those after this one.
    pub cursors: BTreeMap<String, String>,
    /// Forge repositories (lowercase slugs) a `pull_request` delivery named, until an observe of
    /// each has answered.
    pub pulled: BTreeSet<String>,
}

/// One act of a pass, kept until it answers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    /// The effect that answers it: [`SEND`] (by `unit.ran`), [`ARCHIVE`], [`FREE_WORKTREE`], [`ORPHAN_WORKTREE`].
    pub effect: String,
    pub repo: String,
    pub id: String,
    pub br: String,
    pub tip: String,
    /// Close the bead at the land ref's sha once the send leg ends clean.
    pub close: bool,
    /// `tip|row state|land ref sha` as planned.
    pub inputs: String,
}

/// The [`SEND`] effect's input: one branch's send leg.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Send {
    pub repo: String,
    pub id: String,
    pub br: String,
    pub tip: String,
    pub why: String,
    pub caller: String,
    /// Record `content-on-base` (evidence before deleting) before the leg starts.
    pub proof: bool,
}

/// The input of every other act: one branch or worktree of one repository. A prune's `after` is
/// the repository's resume cursor.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Target {
    pub repo: String,
    pub id: String,
    pub br: String,
    pub tip: String,
    pub path: String,
    pub after: String,
}

/// What one turn of the machine is handed.
pub enum Step<'a> {
    Observed(&'a Snapshot),
    /// A send leg's unit ended: its key and exit.
    Ran {
        key: String,
        exit: Exit,
    },
    /// An act's answer, with the job its request names when it names one.
    Outcome {
        effect: &'a str,
        ok: bool,
        job: Option<String>,
    },
}

pub type Stepped = Result<(Carry, Vec<Effect>), String>;
type Asked = Result<Effect, String>;

/// The builder has handed the bead on, or it is over.
fn past_builder(state: &str) -> bool {
    !state.is_empty() && !matches!(state, "READY" | "WORKING" | "REWORK")
}

/// The snapshot's facts of one branch, as `rules::judge` reads them.
struct Snap<'a> {
    s: &'a Snapshot,
    b: &'a Branch,
    submitted_label: &'a str,
}

impl rules::Facts for Snap<'_> {
    fn content_on_base(&self) -> bool {
        self.b.content_on_base
    }
    fn has_bead(&self) -> bool {
        self.s.beads.contains_key(&self.b.id) || self.s.rows.contains_key(&self.b.id)
    }
    fn superseded(&self) -> bool {
        self.s
            .beads
            .get(&self.b.id)
            .is_some_and(|b| !b.supersedes.is_empty())
    }
    fn ahead(&self) -> Option<u64> {
        Some(u64::from(self.b.ahead))
    }
    fn merges_clean(&self) -> bool {
        self.b.merges_clean
    }
    fn terminal(&self) -> bool {
        self.s.rows.get(&self.b.id).is_some_and(|r| is_terminal(r))
    }
    fn submitted(&self) -> bool {
        self.s
            .beads
            .get(&self.b.id)
            .is_some_and(|b| b.labels.iter().any(|l| l == self.submitted_label))
            || self.s.rows.get(&self.b.id).is_some_and(|r| past_builder(r))
    }
    fn tip(&self) -> Option<String> {
        Some(self.b.tip.clone()).filter(|t| !t.is_empty())
    }
    fn pr_merged_tip(&self) -> Option<String> {
        self.b.pr_merged_tip.clone()
    }
    fn landed(&self) -> bool {
        self.s.rows.get(&self.b.id).is_some_and(|r| r == "LANDED")
    }
    fn cherry_unapplied(&self) -> bool {
        self.b.cherry_unapplied > 0
    }
    fn landed_by_subject(&self) -> bool {
        self.b.landed_by_subject
    }
}

fn request(name: &str, key: String, input: &impl Serialize, deadline_ms: u64) -> Asked {
    Ok(Effect::Request(Request {
        name: name.into(),
        key,
        input: serde_json::to_string(input).map_err(|e| e.to_string())?,
        deadline_ms,
    }))
}

pub fn leg_key(repo: &str, br: &str, tip: &str) -> String {
    format!("{repo}:{br}:{tip}")
}

pub fn job_key(kind: &str, repo: &str, id: &str) -> String {
    format!("{kind}:{repo}:{id}")
}

/// The job a request of `effect` with `input` is for; `None` when the input names none.
pub fn job_of_request(effect: &str, input: &str) -> Option<String> {
    if effect == SEND {
        serde_json::from_str::<Send>(input)
            .ok()
            .map(|s| leg_key(&s.repo, &s.br, &s.tip))
    } else {
        serde_json::from_str::<Target>(input)
            .ok()
            .map(|t| job_key(effect, &t.repo, &t.id))
    }
}

fn refusal_key(repo: &str, br: &str) -> String {
    format!("{repo}:{br}")
}

/// What an act on a branch is judged from: a retry needs one of these to have moved.
fn inputs_of(s: &Snapshot, id: &str, tip: &str) -> String {
    format!(
        "{tip}|{}|{}",
        s.rows.get(id).map_or("-", String::as_str),
        s.base.sha
    )
}

fn record_failure(refused: &mut BTreeMap<String, String>, j: &Job) {
    if j.effect != ORPHAN_WORKTREE {
        refused.insert(refusal_key(&j.repo, &j.br), j.inputs.clone());
    }
}

fn send_leg(
    jobs: &mut BTreeMap<String, Job>,
    s: &Snapshot,
    b: &Branch,
    caller: &str,
    proof: bool,
    close: bool,
    inputs: String,
) -> Asked {
    jobs.insert(
        leg_key(&s.repo, &b.br, &b.tip),
        Job {
            effect: SEND.into(),
            repo: s.repo.clone(),
            id: b.id.clone(),
            br: b.br.clone(),
            tip: b.tip.clone(),
            close,
            inputs,
        },
    );
    let why = if caller == "archived" {
        "archived".to_string()
    } else {
        format!("landed in {}", s.base.landref)
    };
    request(
        SEND,
        leg_key(&s.repo, &b.br, &b.tip),
        &Send {
            repo: s.repo.clone(),
            id: b.id.clone(),
            br: b.br.clone(),
            tip: b.tip.clone(),
            why,
            caller: caller.into(),
            proof,
        },
        120_000,
    )
}

fn job(jobs: &mut BTreeMap<String, Job>, kind: &str, t: &Target, inputs: String) -> Asked {
    jobs.insert(
        job_key(kind, &t.repo, &t.id),
        Job {
            effect: kind.into(),
            repo: t.repo.clone(),
            id: t.id.clone(),
            br: t.br.clone(),
            tip: t.tip.clone(),
            close: false,
            inputs,
        },
    );
    request(
        kind,
        format!("{}:{}:{}:{}:{}:{kind}", t.repo, t.id, t.br, t.tip, t.path),
        t,
        if kind == ARCHIVE { 30_000 } else { 120_000 },
    )
}

/// One repository's acts: `rules::judge` per branch (round branches and held beads skipped),
/// then the orphaned worktrees. Also answers how many branches `refused` held back.
pub fn plan(
    label: &str,
    s: &Snapshot,
    refused: &BTreeMap<String, String>,
    jobs: &mut BTreeMap<String, Job>,
) -> Result<(Vec<Effect>, u64), String> {
    let mut acts = vec![];
    let mut held_back = 0;
    for b in &s.branches {
        if b.id.starts_with("round-") || s.holders.contains_key(&b.id) {
            continue;
        }
        let inputs = inputs_of(s, &b.id, &b.tip);
        if refused
            .get(&refusal_key(&s.repo, &b.br))
            .is_some_and(|r| s.unmoved(r, b))
        {
            held_back += 1;
            continue;
        }
        let target = Target {
            repo: s.repo.clone(),
            id: b.id.clone(),
            br: b.br.clone(),
            tip: b.tip.clone(),
            path: b.worktree.clone().unwrap_or_default(),
            after: String::new(),
        };
        let terminal = s.rows.get(&b.id).is_some_and(|r| is_terminal(r));
        let landed = s.rows.get(&b.id).is_some_and(|r| r == "LANDED");
        match rules::judge(&Snap {
            s,
            b,
            submitted_label: label,
        }) {
            Disp::KeepUnlanded => {}
            // Kept, not attempted and refused: lifting the hold moves nothing a refusal is judged from.
            Disp::SendContentLanded | Disp::SendOtherPr | Disp::ReapSquashMerged
                if s.asking.contains(&b.id) => {}
            Disp::KeepSupersededUnsafe => {
                if b.worktree.is_some() {
                    acts.push(job(jobs, FREE_WORKTREE, &target, inputs)?);
                }
            }
            Disp::OrphanNoBead | Disp::ArchiveTerminal => {
                acts.push(job(jobs, ARCHIVE, &target, inputs)?)
            }
            Disp::SendContentLanded => {
                let ahead = u64::from(b.ahead);
                if !landed
                    && rules::needs_evidence(
                        ahead,
                        terminal,
                        || b.has_own_commit,
                        || b.only_stacked_base,
                        || !b.base_names.is_empty(),
                    )
                {
                    continue;
                }
                acts.push(send_leg(
                    jobs,
                    s,
                    b,
                    "hel",
                    ahead > 0 && !terminal,
                    true,
                    inputs,
                )?);
            }
            Disp::SendOtherPr | Disp::ReapSquashMerged => {
                acts.push(send_leg(jobs, s, b, "hel", false, true, inputs)?)
            }
            Disp::ReapSupersededSafe => {
                acts.push(send_leg(jobs, s, b, "hel", false, false, inputs)?)
            }
        }
    }
    for o in &s.orphans {
        if s.holders.contains_key(&o.id) {
            continue;
        }
        acts.push(job(
            jobs,
            ORPHAN_WORKTREE,
            &Target {
                repo: s.repo.clone(),
                id: o.id.clone(),
                br: o.br.clone(),
                path: o.path.clone(),
                ..Target::default()
            },
            String::new(),
        )?);
    }
    Ok((acts, held_back))
}

/// The observe of `repo` (the first registered when empty), handed every repository's cursor.
pub fn observe_next(repo: &str, next: &Carry) -> Effect {
    let asked = ObserveIn {
        repo: repo.into(),
        cursors: next.cursors.clone(),
        pulled: next.pulled.clone(),
    };
    Effect::Probe(Request {
        name: OBSERVE.into(),
        key: OBSERVE.into(),
        input: serde_json::to_string(&asked).unwrap_or_default(),
        deadline_ms: OBSERVE_DEADLINE_MS,
    })
}

/// After an answer: while jobs remain, wait; once the repository's are all in, prune it and
/// observe the next repository, or end the pass.
fn settle(mut next: Carry, repo: &str, mut acts: Vec<Effect>) -> Stepped {
    if !next.jobs.is_empty() {
        return Ok((next, acts));
    }
    if !repo.is_empty() {
        acts.push(request(
            PRUNE,
            format!("{repo}:prune"),
            &Target {
                repo: repo.into(),
                after: next.cursors.get(repo).cloned().unwrap_or_default(),
                ..Target::default()
            },
            30_000,
        )?);
    }
    if next.pass.is_some() && !next.walk.live {
        next.walk.live = true;
        acts.push(observe_next("", &next));
    } else if next.pass.is_some() && !next.walk.repos_left.is_empty() {
        let r = next.walk.repos_left.remove(0);
        acts.push(observe_next(&r, &next));
    } else {
        next.phase = Phase::Idle;
        next.pass = None;
        next.walk = Walk::default();
        next.pulled.clear();
    }
    Ok((next, acts))
}

/// The job an outcome of `effect` answers, and whether that is certain: the one its request
/// names, or the only one in flight. Otherwise the first, which ends a wait but is recorded
/// against nothing. A request naming a job no longer carried answers none.
fn answered_job(
    jobs: &BTreeMap<String, Job>,
    effect: &str,
    named: Option<&str>,
) -> Option<(String, bool)> {
    let mut of_effect = jobs
        .iter()
        .filter(|(_, j)| j.effect == effect)
        .map(|(k, _)| k);
    if let Some(k) = named {
        return of_effect
            .find(|c| c.as_str() == k)
            .map(|k| (k.clone(), true));
    }
    let first = of_effect.next()?;
    Some((first.clone(), of_effect.next().is_none()))
}

/// An answer to a pass past its budget issues nothing, but a failure is still counted and recorded.
fn drain(carry: &mut Carry, step: &Step) {
    let (key, failed) = match step {
        Step::Ran { key, exit } => (Some(key.clone()), !matches!(exit, Exit::Code(0 | 2))),
        // A send's good outcome is only its leg starting.
        Step::Outcome { effect, ok, job } if !(*ok && *effect == SEND) => {
            match answered_job(&carry.jobs, effect, job.as_deref()) {
                Some((k, certain)) => (Some(k), certain && !ok),
                None => (None, false),
            }
        }
        _ => (None, false),
    };
    if let Some(j) = key.and_then(|k| carry.jobs.remove(&k)).filter(|_| failed) {
        carry.tally.failed += 1;
        record_failure(&mut carry.refused, &j);
    }
}

fn phase_name(p: Phase) -> &'static str {
    match p {
        Phase::Idle => "idle",
        Phase::Observing => "observing",
        Phase::Acting => "acting",
        Phase::BudgetSpent => "budget_spent",
    }
}

/// The budget of a pass in milliseconds, read from its seconds.
pub fn budget_ms(raw: &str) -> Result<u64, String> {
    raw.trim()
        .parse::<u64>()
        .ok()
        .filter(|s| *s > 0)
        .map(|s| s * 1000)
        .ok_or_else(|| {
            format!("{BUDGET_KEY} must be a positive whole number of seconds, got {raw:?}")
        })
}

/// What the machine is configured with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub submitted_label: String,
    /// The pass budget, or why its value is refused: a refusal is the turn's, not the start's.
    pub budget_ms: Result<u64, String>,
}

/// One turn of the pass machine.
pub fn step(cfg: &Config, carry: &Carry, input: &Step, now_ms: u64) -> Stepped {
    if let Some(spent) = past_budget(cfg, carry, input, now_ms)? {
        return Ok(spent);
    }
    // With no pass open, a job still carried is one the budget left behind, whichever wake came since.
    if carry.pass.is_none()
        && carry.phase != Phase::Acting
        && matches!(input, Step::Ran { .. } | Step::Outcome { .. })
    {
        let mut next = carry.clone();
        drain(&mut next, input);
        if next != *carry {
            return Ok((next, vec![]));
        }
    }
    match input {
        // Single-flight: an observation while a pass acts changes nothing.
        Step::Observed(_) if carry.phase == Phase::Acting && !carry.jobs.is_empty() => {
            Ok((carry.clone(), vec![]))
        }
        Step::Observed(s) if s.halted => Ok((carry.clone(), vec![])),
        Step::Observed(s) => observed(cfg, carry, s, now_ms),
        Step::Ran { key, exit } => ran(carry, key, exit),
        Step::Outcome { effect, ok, job } => outcome(carry, effect, *ok, job.as_deref()),
    }
}

/// A pass at or past its budget stops issuing effects; one far past it is forgotten, and an
/// observe that finds it so is decided afresh. `None` inside the budget or outside a pass.
fn past_budget(
    cfg: &Config,
    carry: &Carry,
    input: &Step,
    now_ms: u64,
) -> Result<Option<(Carry, Vec<Effect>)>, String> {
    let Some(started) = carry
        .pass
        .as_ref()
        .filter(|_| matches!(carry.phase, Phase::Acting | Phase::Observing))
        .map(|p| p.started)
    else {
        return Ok(None);
    };
    let budget = cfg.budget_ms.clone()?;
    if now_ms < started + budget {
        return Ok(None);
    }
    let mut spent = Carry {
        phase: Phase::BudgetSpent,
        pass: None,
        walk: Walk::default(),
        ..carry.clone()
    };
    drain(&mut spent, input);
    if now_ms >= started + 2 * budget {
        spent.phase = Phase::Idle;
        if matches!(input, Step::Observed(_)) {
            return step(cfg, &spent, input, now_ms).map(Some);
        }
    }
    Ok(Some((spent, vec![])))
}

fn ran(carry: &Carry, key: &str, exit: &Exit) -> Stepped {
    let Some(j) = carry.jobs.get(key).cloned() else {
        return match carry.phase {
            Phase::Acting => Err(format!("{NAME}: in state acting no leg {key} is in flight")),
            _ => Ok((carry.clone(), vec![])),
        };
    };
    let mut next = carry.clone();
    next.jobs.remove(key);
    let mut acts = vec![];
    match exit {
        Exit::Code(0) => {
            next.tally.sent += 1;
            next.refused.remove(&refusal_key(&j.repo, &j.br));
            if j.close {
                acts.push(request(
                    CLOSE_ON_LAND,
                    format!("{}:{}", j.id, j.tip),
                    &Target {
                        repo: j.repo.clone(),
                        id: j.id.clone(),
                        br: j.br.clone(),
                        tip: j.tip.clone(),
                        ..Target::default()
                    },
                    5_000,
                )?);
            }
        }
        // Queued behind a certification: neither sent nor failed.
        Exit::Code(2) => {}
        _ => {
            next.tally.failed += 1;
            record_failure(&mut next.refused, &j);
        }
    }
    settle(next, &j.repo, acts)
}

fn outcome(carry: &Carry, effect: &str, ok: bool, named: Option<&str>) -> Stepped {
    let acted = [SEND, ARCHIVE, FREE_WORKTREE, ORPHAN_WORKTREE].contains(&effect);
    if !acted {
        return match [CLOSE_ON_LAND, PRUNE, CONTENT_ON_BASE, PR_TIP].contains(&effect) {
            true => Ok((carry.clone(), vec![])),
            false => Err(format!(
                "{NAME}: in state {} an outcome of {effect} is not expected",
                phase_name(carry.phase)
            )),
        };
    }
    // A send's good outcome is its leg starting; the leg answers by `unit.ran`.
    if effect == SEND && ok {
        return Ok((carry.clone(), vec![]));
    }
    let Some((key, certain)) = answered_job(&carry.jobs, effect, named) else {
        return match carry.phase {
            Phase::Acting if effect != SEND => {
                Err(format!("{NAME}: in state acting no {effect} is in flight"))
            }
            _ => Ok((carry.clone(), vec![])),
        };
    };
    let mut next = carry.clone();
    let j = next.jobs.remove(&key).unwrap_or_default();
    let mut acts = vec![];
    if !ok {
        next.tally.failed += 1;
        if certain {
            record_failure(&mut next.refused, &j);
        }
        return settle(next, &j.repo, acts);
    }
    next.refused.remove(&refusal_key(&j.repo, &j.br));
    if effect == ARCHIVE {
        // Parked and read back: only now is the branch reaped.
        let b = Branch {
            id: j.id.clone(),
            br: j.br.clone(),
            tip: j.tip.clone(),
            ..Branch::default()
        };
        let s = Snapshot {
            repo: j.repo.clone(),
            ..Snapshot::default()
        };
        acts.push(send_leg(
            &mut next.jobs,
            &s,
            &b,
            "archived",
            false,
            false,
            j.inputs.clone(),
        )?);
    } else {
        next.tally.sent += 1;
    }
    settle(next, &j.repo, acts)
}

fn observed(cfg: &Config, carry: &Carry, s: &Snapshot, now_ms: u64) -> Stepped {
    let mut next = carry.clone();
    if carry.phase == Phase::BudgetSpent {
        next.phase = Phase::Idle;
    }
    let continuing = matches!(next.phase, Phase::Acting | Phase::Observing) && next.pass.is_some();
    if !continuing {
        next.jobs.clear();
    }
    next.refused.retain(|key, inputs| {
        match key.split_once(':').filter(|(repo, _)| *repo == s.repo) {
            Some((_, br)) => s
                .branches
                .iter()
                .find(|b| b.br == br)
                .map_or(!s.covers(br), |b| s.unmoved(inputs, b)),
            None => true,
        }
    });
    let mut jobs = BTreeMap::new();
    let (acts, held_back) = plan(&cfg.submitted_label, s, &next.refused, &mut jobs)?;
    next.tally.refused += held_back;
    // A cut observe is continued by the walk itself.
    let left: Vec<String> = (!s.cut_at.is_empty())
        .then(|| s.repo.clone())
        .into_iter()
        .chain(s.repos.iter().cloned())
        .collect();
    if continuing {
        next.walk = Walk {
            repos_left: left.clone(),
            live: true,
        };
    }
    if acts.is_empty() {
        if continuing {
            return settle(next, "", vec![]);
        }
        if next.phase == Phase::Observing {
            next.phase = Phase::Idle;
        }
        // Nothing here; the remaining repositories are observed in turn.
        let walk_on = left.first().map(|r| observe_next(r, &next));
        return Ok((next, walk_on.into_iter().collect()));
    }
    if !continuing {
        next.pass = Some(Pass { started: now_ms });
        next.walk = Walk {
            repos_left: left,
            live: true,
        };
        next.last_fired = Some(now_ms);
    }
    next.phase = Phase::Acting;
    next.jobs = jobs;
    Ok((next, acts))
}

/// The cursor after an observe of `s`: one cut by its time slice resumes after the last branch it
/// judged, and one that walked to the end moves an existing cursor onto that last branch, so the
/// prune finds nothing after it and clears it. A resumed repository with nothing left to act on
/// asks for no prune, so its cursor is cleared here.
pub fn park_cursor(
    label: &str,
    cursors: &mut BTreeMap<String, String>,
    s: &Snapshot,
) -> Result<(), String> {
    let cut = !s.cut_at.is_empty();
    if let Some(last) = s.branches.last() {
        if cut || cursors.contains_key(&s.repo) {
            cursors.insert(s.repo.clone(), last.br.clone());
        }
    }
    // The observe holds no carry: a repository with only refused acts left clears on its next observe.
    if !s.resumed_after.is_empty()
        && !cut
        && plan(label, s, &BTreeMap::new(), &mut BTreeMap::new())?
            .0
            .is_empty()
    {
        cursors.remove(&s.repo);
    }
    Ok(())
}

/// The pass handled `br`: the cursor only moves forward, so an act that answers late cannot pull it back.
pub fn mark_handled(cursors: &mut BTreeMap<String, String>, repo: &str, br: &str) {
    if cursors.get(repo).is_none_or(|c| c.as_str() < br) {
        cursors.insert(repo.into(), br.into());
    }
}

/// The prune ends a repository's pass: its cursor is cleared unless a branch sorts after it, which
/// only a cut observe left unjudged.
pub fn pruned(cursors: &mut BTreeMap<String, String>, p: &Pruned) {
    if !p.unwalked && cursors.get(&p.repo) == Some(&p.after) {
        cursors.remove(&p.repo);
    }
}

/// What of a carry a restart keeps: a change outside it is handed on unjournaled.
pub fn persisted(carry: &Carry) -> Carry {
    Carry {
        walk: Walk::default(),
        tally: Tally::default(),
        ..carry.clone()
    }
}
