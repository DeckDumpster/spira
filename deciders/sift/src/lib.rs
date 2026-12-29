//! What `sift` decides: which candidates of each queue repository to send back, pass, supersede
//! or hold out, from the facts the observe read. The pool the store lists is a declared fact;
//! everything git, the identity pages and the registry say is the observe's answer.

use std::collections::{BTreeMap, BTreeSet};

use decider::{
    Arg, Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome as Answer, Request, Root,
    Row, Values, Watch,
};
use serde::{Deserialize, Serialize};
use task_names::Act;
pub use task_names::WORK_SUBMITTED;

pub const NAME: &str = "sift";
pub const STREAM: &str = "task.sift";
pub const TICK: &str = "sift.tick";
pub const STATE: &str = "sift.state";
pub const OBSERVE: &str = "sift.observe";
pub const FAULT: &str = "sift.fault";
pub const NOTE: &str = "sift.note";
pub const SEND_BACK: &str = "sift.send_back";
pub const RECORD_PASS: &str = "sift.record_pass";
pub const SUPERSEDE: &str = "sift.supersede";
/// The pool the store lists, as the decider declares it.
pub const POOL: &str = "pool";

pub const CADENCE_MS: u64 = 60_000;
pub const OBSERVE_DEADLINE_MS: u64 = 120_000;
pub const SEND_BACK_CAP: u8 = 3;
/// Prefix of an identity error that is the check failing to run, not a finding about the work.
pub const INFRA_FAULT: &str = "infra: ";
/// The streams a recorded pass hands `work.submitted` to.
pub const HANDOFF: [&str; 2] = [task_names::BATCHER_LOCAL_STREAM, "task.batcher.forge"];

/// Each request and its deadline.
pub const ACTS: &[(&str, u64)] = &[
    (FAULT, 30_000),
    (NOTE, 10_000),
    (SEND_BACK, 10_000),
    (RECORD_PASS, 10_000),
    (SUPERSEDE, 10_000),
];
pub const EFFECTS: &[&str] = &[OBSERVE, FAULT, SEND_BACK, RECORD_PASS, decider::STORE_CALL];
pub const KEYS: &[&str] = &[
    "SPIRA_RUN",
    "SPIRA_LC_TIMEOUT",
    "SPIRA_WIKI",
    "SPIRA_IDENTITY_PROJECTS",
    "SPIRA_REPO_MAP",
];

/// A bead the screen judges: its id and the tip it was recorded at.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cand {
    pub id: String,
    pub tip: String,
}

/// One SUBMITTED or CERTIFIED row, as the pool reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PoolRow {
    pub id: String,
    pub state: String,
    pub version: u64,
    pub tip: String,
    pub holds: Vec<String>,
    pub ejected_red_tip: Option<String>,
    pub sifted_tip: Option<String>,
}

/// The git facts of one candidate (or open-round member), read by the observe.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Candidate {
    pub base: String,
    /// The conflicting files of the trial merge; empty is a clean merge. A conflict is not a finding.
    pub conflicts: Vec<String>,
    pub patch_id: Option<String>,
    pub stacked_on: Vec<String>,
    /// The identity check's finding, when it found one.
    pub identity_gap: Option<String>,
    /// Why the identity check refused or could not run (an `INFRA_FAULT` prefix: could not run).
    pub identity_error: Option<String>,
    /// Why a git read of this tip failed: the screen cannot judge it and passes it unscreened.
    pub error: Option<String>,
}

/// An item a failed git step kept from being screened, with git's own words.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Fault {
    pub id: String,
    pub tip: String,
    pub why: String,
}

/// What one pass over a repository has for the ledger of failed git steps.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Faults {
    pub repo: String,
    pub faults: Vec<Fault>,
    /// Items with a failure on record that have now been read.
    pub cleared: Vec<String>,
    /// Every item of the repository still waiting on a screen.
    pub live: Vec<String>,
    /// The ledger has a message still to send, or a record of an item that left.
    pub owed: bool,
}

/// One repository's facts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Repo {
    pub rows: Vec<PoolRow>,
    pub outside: Vec<PoolRow>,
    /// Each member's prerequisites not yet finished.
    pub stack: BTreeMap<String, Vec<String>>,
    pub prereq_state: BTreeMap<String, String>,
    /// Description and notes of each bead with a content row, for the target verdict.
    pub items: BTreeMap<String, String>,
    /// `id:tip` of the open round's members.
    pub open_round: Vec<String>,
    pub branch_tips: BTreeMap<String, String>,
    /// By bead id: the pool's candidates and the open round's members.
    pub candidates: BTreeMap<String, Candidate>,
    /// `None` when the identity pages could not be read: the check holds the bead out.
    pub identity_pages: Option<Vec<String>>,
    /// Whether this repo's base was fetched; `false` refuses its pass.
    pub fetched: bool,
    pub git: Faults,
    /// The ledger has a failure of this repo on record, so it is looked at again.
    pub unsettled: bool,
    /// When the observe read this repository (epoch ms).
    pub read_at_ms: u64,
    /// The first end, in epoch seconds, of a timed `wait` hold still running when the rows were read.
    pub wait_ends_s: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub repos: BTreeMap<String, Repo>,
}

/// What the observe is asked: the config it reads with, the pool the store listed and the time.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ObserveIn {
    pub pinned: BTreeMap<String, String>,
    /// What `list --state SUBMITTED,CERTIFIED` printed; `None` when the scheduler handed none over.
    pub pool: Option<String>,
    /// Why the scheduler could not read the pool, when it could not.
    pub unread: Option<String>,
    pub now_ms: u64,
}

/// What a store write's runner needs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Write {
    pub id: String,
    pub tip: String,
    pub text: String,
    pub keeper: String,
    /// The note the send-back stands on, recorded as its `send-back` fact once it is sent.
    pub brief: String,
}

/// One bead's `Sifted` machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sifted {
    #[default]
    Unrecorded,
    Screened,
    SentBack(u8),
    Capped,
    Mending,
}

/// The legal moves: any state to screened or to mending; sent back one at a time from none, from
/// screened and from mending, up to the cap; capped from the cap and from capped. Nothing moves
/// a bead back to unrecorded.
pub static MOVES: &[(Sifted, Sifted)] = &[
    (Sifted::Unrecorded, Sifted::Screened),
    (Sifted::Screened, Sifted::Screened),
    (Sifted::SentBack(1), Sifted::Screened),
    (Sifted::SentBack(2), Sifted::Screened),
    (Sifted::SentBack(3), Sifted::Screened),
    (Sifted::Capped, Sifted::Screened),
    (Sifted::Mending, Sifted::Screened),
    (Sifted::Unrecorded, Sifted::SentBack(1)),
    (Sifted::Screened, Sifted::SentBack(1)),
    (Sifted::Mending, Sifted::SentBack(1)),
    (Sifted::SentBack(1), Sifted::SentBack(2)),
    (Sifted::SentBack(2), Sifted::SentBack(3)),
    (Sifted::SentBack(3), Sifted::Capped),
    (Sifted::Capped, Sifted::Capped),
    (Sifted::Unrecorded, Sifted::Mending),
    (Sifted::Screened, Sifted::Mending),
    (Sifted::SentBack(1), Sifted::Mending),
    (Sifted::SentBack(2), Sifted::Mending),
    (Sifted::SentBack(3), Sifted::Mending),
    (Sifted::Capped, Sifted::Mending),
    (Sifted::Mending, Sifted::Mending),
];

/// Move bead `id` from `from` to `to`, or refuse naming the state it is in.
pub fn record(id: &str, from: Sifted, to: Sifted) -> Result<Sifted, String> {
    if MOVES.contains(&(from, to)) {
        return Ok(to);
    }
    if to == Sifted::Unrecorded {
        return Err(format!(
            "{id} is {from:?}; nothing moves a bead back to unrecorded"
        ));
    }
    Err(format!("{id} is {from:?}; it cannot become {to:?}"))
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    #[default]
    Pending,
    Applied,
    Failed(String),
}

/// One send-back of `tip` judged against `base` in `repo`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Attempt {
    pub repo: String,
    pub tip: String,
    pub base: String,
    pub outcome: Outcome,
    /// The evidence note landed, so a retry asks for the send-back alone.
    pub noted: bool,
}

/// Carried between turns: each bead's `Sifted` state and the tip it was judged at, each
/// send-back waiting on its evidence note (by the note's key), and the send-back last attempted
/// for each bead.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub beads: BTreeMap<String, (Sifted, String)>,
    pub pending: BTreeMap<String, Act>,
    pub sent: BTreeMap<String, Attempt>,
}

// ---------------------------------------------------------------------------------------------
// The pool.

fn blocks_screen(hold: &str) -> bool {
    !matches!(hold, "manual" | "operator")
}

fn ejected_at_tip(r: &PoolRow) -> bool {
    r.ejected_red_tip.as_deref() == Some(r.tip.as_str())
}

/// `(id, tip)` of every pool row not held other than manual and not ejected at its tip, by id.
fn read_pool(rows: &[PoolRow]) -> Vec<(String, String)> {
    let mut pool: Vec<(String, String)> = rows
        .iter()
        .filter(|r| matches!(r.state.as_str(), "SUBMITTED" | "CERTIFIED"))
        .filter(|r| !r.holds.iter().any(|h| blocks_screen(h)) && !ejected_at_tip(r))
        .map(|r| (r.id.clone(), r.tip.clone()))
        .collect();
    pool.sort();
    pool.dedup_by(|a, b| a.0 == b.0);
    pool
}

/// The ids of the pool rows whose recorded tip is their branch's live tip.
pub fn at_live_tips(rows: &[PoolRow], branches: &BTreeMap<String, String>) -> Vec<String> {
    read_pool(rows)
        .into_iter()
        .filter(|(id, tip)| branches.get(id) == Some(tip))
        .map(|(id, _)| id)
        .collect()
}

struct Member {
    id: String,
    tip: String,
    stacked_on: Vec<String>,
}

/// The pool: of the `rows` not held other than manual and not ejected at their tip, those at their
/// branch's live tip with a content row (`shown`), less every member stacked on a bead held or
/// ejected at its tip in `rows` or `outside`, on one whose tip moved, or on a member dropped for
/// that reason.
pub fn select_pool(
    rows: &[PoolRow],
    outside: &[PoolRow],
    branches: &BTreeMap<String, String>,
    shown: &BTreeSet<String>,
    stacks: &BTreeMap<String, Vec<String>>,
) -> Vec<Cand> {
    let (current, moved): (Vec<_>, Vec<_>) = read_pool(rows)
        .into_iter()
        .partition(|(id, tip)| branches.get(id) == Some(tip));
    let mut barred: BTreeSet<String> = moved.into_iter().map(|(id, _)| id).collect();
    let mut members: Vec<Member> = current
        .into_iter()
        .filter(|(id, _)| shown.contains(id))
        .map(|(id, tip)| Member {
            stacked_on: stacks.get(&id).cloned().unwrap_or_default(),
            id,
            tip,
        })
        .collect();
    barred.extend(
        rows.iter()
            .chain(outside)
            .filter(|r| !r.holds.is_empty() || ejected_at_tip(r))
            .map(|r| r.id.clone()),
    );
    while let Some(i) = members
        .iter()
        .position(|m| m.stacked_on.iter().any(|p| barred.contains(p)))
    {
        barred.insert(members.remove(i).id);
    }
    members
        .into_iter()
        .map(|m| Cand {
            id: m.id,
            tip: m.tip,
        })
        .collect()
}

impl Repo {
    /// The pool the screen judges from these facts.
    pub fn pool(&self) -> Vec<Cand> {
        let shown: BTreeSet<String> = self.items.keys().cloned().collect();
        select_pool(
            &self.rows,
            &self.outside,
            &self.branch_tips,
            &shown,
            &self.stack,
        )
    }

    /// The open round's members as the screen takes them.
    pub fn open_members(&self) -> Vec<Cand> {
        self.open_round
            .iter()
            .map(|t| {
                let (id, tip) = t.split_once(':').unwrap_or((t, ""));
                Cand {
                    id: id.to_string(),
                    tip: tip.to_string(),
                }
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------------------------
// A bead's declared target and the verdict its submission must carry.

const TARGET_PREFIX: &str = "Target: ";
const VERDICT_PREFIX: &str = "TARGET VERDICT: ";

/// Why a bead that declares a target may not proceed: its submission carries no verdict, or a
/// SHORT with no follow-on or escalation.
pub fn target_gap(description_and_notes: &str) -> Option<String> {
    let target = description_and_notes
        .lines()
        .find_map(|l| l.trim().strip_prefix(TARGET_PREFIX))
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())?;
    let verdict = description_and_notes
        .lines()
        .rev()
        .find_map(|l| l.trim().strip_prefix(VERDICT_PREFIX))
        .map(|t| t.trim().to_string());
    match verdict {
        None => Some(format!("declares target [{target}] but its submission carries no verdict (--met, --contradicted, or --short with --follow-on/--escalation)")),
        Some(v) if v.starts_with("SHORT ") && !v.contains(" follow-on: ") && !v.contains(" escalation: ") => {
            Some(format!("target [{target}] verdict is SHORT with no follow-on bead or escalation"))
        }
        Some(_) => None,
    }
}

// ---------------------------------------------------------------------------------------------
// The screen.

/// What the screen made of one repository: the acts it asks for in the order it made them and the
/// beads' machines as it left them.
struct Screen<'a> {
    repo: &'a Repo,
    /// tip → bead id, over the pool and the open round.
    by_tip: BTreeMap<String, String>,
    beads: BTreeMap<String, (Sifted, String)>,
    acts: Vec<Act>,
    tips: BTreeMap<String, String>,
    sifted: BTreeMap<String, String>,
    /// Beads whose send-back at this tip never landed: it was not one of theirs to count.
    unsent: BTreeSet<String>,
}

impl Screen<'_> {
    fn facts(&self, tip: &str) -> Result<&Candidate, String> {
        let id = self
            .by_tip
            .get(tip)
            .ok_or_else(|| format!("no facts for tip {tip}"))?;
        let f = self
            .repo
            .candidates
            .get(id)
            .ok_or_else(|| format!("no facts for {id}"))?;
        match &f.error {
            Some(e) => Err(e.clone()),
            None => Ok(f),
        }
    }

    fn patch_id(&self, tip: &str) -> Result<String, String> {
        self.facts(tip)?
            .patch_id
            .clone()
            .ok_or_else(|| format!("no patch-id for tip {tip}"))
    }

    fn state_of(&self, id: &str) -> Option<String> {
        let row = || {
            self.repo
                .rows
                .iter()
                .chain(&self.repo.outside)
                .find(|r| r.id == id)
                .map(|r| r.state.clone())
        };
        self.repo.prereq_state.get(id).cloned().or_else(row)
    }

    fn identity_gap(&self, tip: &str) -> Result<Option<String>, String> {
        if self.repo.identity_pages.is_none() {
            return Err(format!("{INFRA_FAULT}the identity pages could not be read"));
        }
        let f = self.facts(tip)?;
        match &f.identity_error {
            Some(e) => Err(e.clone()),
            None => Ok(f.identity_gap.clone()),
        }
    }

    fn state(&self, id: &str) -> Sifted {
        self.beads.get(id).map_or(Sifted::Unrecorded, |b| b.0)
    }

    fn set(&mut self, id: &str, to: Sifted, tip: &str) -> Result<(), String> {
        if self.beads.get(id) == Some(&(to, tip.to_string())) {
            return Ok(());
        }
        record(id, self.state(id), to)?;
        self.beads.insert(id.to_string(), (to, tip.to_string()));
        Ok(())
    }

    fn send_backs(&self, id: &str) -> u8 {
        match self.state(id) {
            Sifted::SentBack(n) => n,
            Sifted::Capped => SEND_BACK_CAP,
            _ => 0,
        }
    }

    fn push(&mut self, effect: &str, key: String, w: Write) {
        self.acts
            .push(Act::new(effect, key).with_input(serde_json::to_string(&w).unwrap_or_default()));
    }

    /// The patch id of `c`'s tip, when the screen can judge it.
    fn judged(&self, c: &Cand) -> Option<String> {
        self.facts(&c.tip).ok()?;
        self.patch_id(&c.tip).ok()
    }

    fn run(&mut self, pool: &[Cand], open: &[Cand]) {
        let verdicts: BTreeMap<String, (String, Vec<String>)> = pool
            .iter()
            .filter_map(|c| {
                let patch = self.judged(c)?;
                let stacked = self.facts(&c.tip).ok()?.stacked_on.clone();
                Some((c.id.clone(), (patch, stacked)))
            })
            .collect();
        let mut by_patch: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut in_round: Vec<String> = Vec::new();
        for m in open {
            if let Some(p) = self.patch_id(&m.tip).ok().filter(|p| !p.is_empty()) {
                by_patch.entry(p).or_default().push(m.id.clone());
                in_round.push(m.id.clone());
            }
        }
        for (id, (patch, _)) in &verdicts {
            if !patch.is_empty() {
                by_patch.entry(patch.clone()).or_default().push(id.clone());
            }
        }
        let mut duplicate_of: BTreeMap<String, String> = BTreeMap::new();
        for ids in by_patch.values().filter(|ids| ids.len() > 1) {
            let mut sorted = ids.clone();
            sorted.sort();
            let keeper = sorted
                .iter()
                .find(|i| in_round.contains(i))
                .unwrap_or(&sorted[0])
                .clone();
            for id in sorted
                .into_iter()
                .filter(|i| *i != keeper && verdicts.contains_key(i))
            {
                duplicate_of.insert(id, keeper.clone());
            }
        }
        for c in pool {
            let Some((_, stacked)) = verdicts.get(&c.id) else {
                continue;
            };
            if let Some(keeper) = duplicate_of.get(&c.id) {
                self.push(
                    SUPERSEDE,
                    format!("{}:superseded-by:{keeper}", c.id),
                    Write {
                        id: c.id.clone(),
                        keeper: keeper.clone(),
                        ..Write::default()
                    },
                );
                continue;
            }
            let mut findings: Vec<(&str, String)> = stacked
                .iter()
                .filter(|other| self.state_of(other).as_deref() == Some("REWORK"))
                .map(|other| {
                    (
                        "suites-failed",
                        format!("stacked on {other}, which is in REWORK: its commits ride in with this branch"),
                    )
                })
                .collect();
            if let Some(text) = self.repo.items.get(&c.id).and_then(|t| target_gap(t)) {
                findings.push(("policy-violation", text));
            }
            match self.identity_gap(&c.tip) {
                Ok(Some(text)) => findings.push(("policy-violation", text)),
                Ok(None) => {}
                Err(e) if e.starts_with(INFRA_FAULT) => continue,
                Err(e) => {
                    findings.push(("policy-violation", format!("identity check refused: {e}")))
                }
            }
            if findings.is_empty() {
                let _ = self.set(&c.id, Sifted::Screened, &c.tip);
                if self.sifted.get(&c.id) != Some(&c.tip) {
                    self.push(
                        RECORD_PASS,
                        format!("{}:{}:Sifted", c.id, c.tip),
                        Write {
                            id: c.id.clone(),
                            tip: c.tip.clone(),
                            ..Write::default()
                        },
                    );
                }
                continue;
            }
            let prior = self
                .send_backs(&c.id)
                .saturating_sub(u8::from(self.unsent.contains(&c.id)));
            if prior >= SEND_BACK_CAP {
                if self.beads.get(&c.id) != Some(&(Sifted::Capped, c.tip.clone())) {
                    let _ = self.set(&c.id, Sifted::Capped, &c.tip);
                }
                continue;
            }
            let note = format!(
                "Sift (pre-round screen) sent this back before it reached a round. Fix these, then resubmit:\n{}",
                findings
                    .iter()
                    .map(|(reason, text)| format!("- [{reason}] {text}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            );
            let tip = self.tips.get(&c.id).cloned().unwrap_or_default();
            self.push(
                NOTE,
                format!("{}:{tip}:note", c.id),
                Write {
                    id: c.id.clone(),
                    tip,
                    text: note.clone(),
                    ..Write::default()
                },
            );
            self.push(
                SEND_BACK,
                format!("{}:{}:GateRed", c.id, c.tip),
                Write {
                    id: c.id.clone(),
                    tip: c.tip.clone(),
                    text: findings[0].0.into(),
                    brief: note,
                    ..Write::default()
                },
            );
            let n = prior + 1;
            let _ = self.set(&c.id, Sifted::SentBack(n), &c.tip);
        }
    }
}

/// The key of the note a send-back waits on: `:note` for the send-back's `:GateRed`.
pub fn note_key(send_back_key: &str) -> String {
    format!(
        "{}:note",
        send_back_key
            .strip_suffix(":GateRed")
            .unwrap_or(send_back_key)
    )
}

/// The screen over the snapshot: supersede, send back, record a pass, or hold out. A repo whose
/// pool is empty does nothing; one whose base was not fetched asks for the fetch and screens
/// nothing ("an unrefreshed base is the wrong base").
pub fn screen(carry: &Carry, snap: &Snapshot) -> (Carry, Vec<Act>) {
    let mut next = carry.clone();
    let mut acts = vec![];
    for (name, repo) in &snap.repos {
        let git = &repo.git;
        if git.owed || !git.faults.is_empty() || !git.cleared.is_empty() {
            acts.push(
                Act::new(FAULT, format!("{name}:{}", repo.read_at_ms))
                    .with_input(serde_json::to_string(git).unwrap_or_default()),
            );
        }
        let pool = repo.pool();
        if pool.is_empty() || !repo.fetched {
            continue;
        }
        let open = repo.open_members();
        let attempt_of = |c: &Cand| next.sent.get(&c.id).filter(|a| a.tip == c.tip);
        let at_base = |c: &Cand, a: &Attempt| {
            repo.candidates
                .get(&c.id)
                .is_some_and(|f| a.base == f.base)
        };
        let unsent: BTreeSet<String> = pool
            .iter()
            .filter(|c| attempt_of(c).is_some_and(|a| matches!(a.outcome, Outcome::Failed(_))))
            .map(|c| c.id.clone())
            .collect();
        let noted: BTreeSet<String> = pool
            .iter()
            .filter(|c| attempt_of(c).is_some_and(|a| a.noted && at_base(c, a)))
            .map(|c| c.id.clone())
            .collect();
        let refused: BTreeMap<String, Option<(Sifted, String)>> = pool
            .iter()
            .filter(|c| {
                attempt_of(c).is_some_and(|a| !unsent.contains(&c.id) && at_base(c, a))
            })
            .map(|c| (c.id.clone(), next.beads.get(&c.id).cloned()))
            .collect();
        let mut screen = Screen {
            repo,
            by_tip: pool
                .iter()
                .chain(&open)
                .map(|c| (c.tip.clone(), c.id.clone()))
                .collect(),
            beads: std::mem::take(&mut next.beads),
            acts: vec![],
            tips: pool.iter().map(|c| (c.id.clone(), c.tip.clone())).collect(),
            sifted: repo
                .rows
                .iter()
                .filter_map(|r| r.sifted_tip.clone().map(|t| (r.id.clone(), t)))
                .collect(),
            unsent,
        };
        screen.run(&pool, &open);
        let (mut made, mut beads) = (screen.acts, screen.beads);
        let mut attempts = vec![];
        for a in made.drain(..) {
            let Some(w) = serde_json::from_str::<Write>(&a.input)
                .ok()
                .filter(|_| a.effect == NOTE || a.effect == SEND_BACK)
            else {
                acts.push(a);
                continue;
            };
            if let Some(before) = refused.get(&w.id) {
                match before {
                    Some(b) => beads.insert(w.id.clone(), b.clone()),
                    None => beads.remove(&w.id),
                };
                continue;
            }
            if a.effect == NOTE && noted.contains(&w.id) {
                continue;
            }
            if a.effect == SEND_BACK {
                let base = repo
                    .candidates
                    .get(&w.id)
                    .map(|f| f.base.clone())
                    .unwrap_or_default();
                attempts.push((
                    w.id.clone(),
                    Attempt {
                        repo: name.clone(),
                        tip: w.tip.clone(),
                        base,
                        outcome: Outcome::Pending,
                        noted: noted.contains(&w.id),
                    },
                ));
            }
            acts.push(a);
        }
        next.beads = beads;
        next.sent.extend(attempts);
    }
    let live: BTreeMap<&str, &str> = snap
        .repos
        .iter()
        .flat_map(|(n, r)| r.rows.iter().map(move |row| (row.id.as_str(), n.as_str())))
        .collect();
    next.sent.retain(|id, a| {
        live.get(id.as_str()).is_some_and(|n| *n == a.repo) || !snap.repos.contains_key(&a.repo)
    });
    (next, acts)
}

// ---------------------------------------------------------------------------------------------
// The decider.

/// The config keys' values, handed to the observe.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub pinned: BTreeMap<String, String>,
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![Ask::read(
                POOL,
                vec![
                    Arg::text("list"),
                    Arg::text("--state"),
                    Arg::text("SUBMITTED,CERTIFIED"),
                ],
            )],
        }
    }
}

/// The bead whose evidence note `asked` is the store call for.
fn noted_bead(asked: &Asked) -> Option<String> {
    match decider::store_argv(&asked.input)?.as_slice() {
        [work, id, note, dash, _, _] if work == "work" && note == "note" && dash == "-" => {
            Some(id.clone())
        }
        _ => None,
    }
}

fn deadline_of(name: &str) -> u64 {
    ACTS.iter()
        .find(|(n, _)| *n == name)
        .map_or(OBSERVE_DEADLINE_MS, |(_, d)| *d)
}

/// The evidence note and the supersede are plain writes: the scheduler's store call. The rest run
/// in the program that owns what they touch.
fn request(act: &Act) -> Effect {
    let write = serde_json::from_str::<Write>(&act.input).unwrap_or_default();
    let deadline_ms = deadline_of(&act.effect);
    match act.effect.as_str() {
        NOTE => {
            return Effect::Request(Request::store_call_with_body(
                &act.key,
                &["work", &write.id, "note", "-", "--writer", "sift"],
                &write.text,
                deadline_ms,
            ))
        }
        SUPERSEDE => {
            return Effect::Request(Request::store_call_with_body(
                &act.key,
                &[
                    "close",
                    &write.id,
                    "--reason-file",
                    "-",
                    "--actor",
                    "sift",
                    "--superseded-by",
                    &write.keeper,
                ],
                &format!("Sift: identical patch (patch-id) to {}.", write.keeper),
                deadline_ms,
            ))
        }
        _ => {}
    }
    Effect::Request(Request {
        name: act.effect.clone(),
        key: act.key.clone(),
        input: act.input.clone(),
        deadline_ms: deadline_of(&act.effect),
    })
}

/// The first end of a timed `wait` hold among the repositories read, on the turn's clock.
fn wait_due(snap: &Snapshot, now_ms: u64) -> Option<u64> {
    snap.repos
        .values()
        .filter_map(|r| Some(now_ms + (r.wait_ends_s? * 1000).saturating_sub(r.read_at_ms)))
        .min()
}

impl Decide {
    fn observe(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let (pool, unread) = match input.facts {
            Ok(facts) => (facts.read(POOL).ok().map(str::to_string), None),
            Err(why) => (None, Some(why.to_string())),
        };
        let ask = ObserveIn {
            pinned: input.config.pinned.clone(),
            pool,
            unread,
            now_ms: input.now_ms,
        };
        Decision {
            effects: vec![Effect::Probe(Request {
                name: OBSERVE.into(),
                key: OBSERVE.into(),
                input: serde_json::to_string(&ask).unwrap_or_default(),
                deadline_ms: OBSERVE_DEADLINE_MS,
            })],
            carry: input.carried.clone(),
            next_wake_ms: None,
        }
    }

    fn observed(&self, input: &Input<'_, Carry, Config>, snap: &Snapshot) -> Decision<Carry> {
        let (mut next, acts) = screen(input.carried, snap);
        let mut effects = vec![];
        let notes: BTreeSet<String> = acts
            .iter()
            .filter(|a| a.effect == NOTE)
            .map(|a| a.key.clone())
            .collect();
        for act in acts {
            if act.effect == SEND_BACK && notes.contains(&note_key(&act.key)) {
                next.pending.insert(note_key(&act.key), act);
            } else {
                effects.push(request(&act));
            }
        }
        Decision {
            effects,
            carry: next,
            next_wake_ms: snap
                .repos
                .values()
                .any(|r| r.unsettled)
                .then_some(input.now_ms + CADENCE_MS)
                .into_iter()
                .chain(wait_due(snap, input.now_ms))
                .min(),
        }
    }

    fn answered(
        &self,
        input: &Input<'_, Carry, Config>,
        asked: &Asked,
        outcome: &Answer,
    ) -> Decision<Carry> {
        let mut next = input.carried.clone();
        let mut effects = vec![];
        // Nothing else need move after a call that did not land, so the screen is owed again.
        let again = (asked.name != OBSERVE
            && matches!(outcome, Answer::Failed(_) | Answer::TimedOut { .. }))
        .then_some(input.now_ms + CADENCE_MS);
        let why = |name: &str| match outcome {
            Answer::Failed(why) => why.clone(),
            Answer::TimedOut {
                lost_at_restart: true,
            } => "lost at a restart".into(),
            _ => format!("timed out after {} ms", deadline_of(name)),
        };
        let write = serde_json::from_str::<Write>(&asked.input)
            .ok()
            .filter(|_| asked.name != decider::STORE_CALL);
        match (asked.name.as_str(), outcome) {
            (decider::STORE_CALL, _) => {
                let Some(id) = noted_bead(asked) else {
                    return Decision {
                        next_wake_ms: again,
                        ..self.unchanged(input)
                    };
                };
                let pending = next
                    .pending
                    .keys()
                    .find_map(|k| {
                        let tip = k.strip_prefix(&format!("{id}:"))?.strip_suffix(":note")?;
                        Some((k.clone(), tip.to_string()))
                    });
                let ok = matches!(outcome, Answer::Succeeded(_));
                if let Some((key, tip)) = pending {
                    let act = next.pending.remove(&key).expect("found above");
                    if ok {
                        effects.push(request(&act));
                    }
                    if let Some(a) = next.sent.get_mut(&id).filter(|a| a.tip == tip) {
                        if ok {
                            a.noted = true;
                        } else {
                            a.outcome = Outcome::Failed(why(NOTE));
                        }
                    }
                }
            }
            (OBSERVE, Answer::Succeeded(body)) => {
                if let Ok(snap) = serde_json::from_str::<Snapshot>(body) {
                    return self.observed(input, &snap);
                }
            }
            (
                OBSERVE,
                Answer::Failed(_)
                | Answer::TimedOut {
                    lost_at_restart: false,
                },
            ) => {
                return Decision {
                    effects,
                    carry: next,
                    next_wake_ms: crate::batcher_local::work_waits(input.facts).then_some(input.now_ms + CADENCE_MS),
                };
            }
            (RECORD_PASS, Answer::Succeeded(_)) => {
                if let Some(w) = &write {
                    let body = serde_json::json!({ "id": w.id, "tip": w.tip }).to_string();
                    effects.extend(HANDOFF.iter().map(|stream| Effect::Emit {
                        stream: stream.to_string(),
                        tag: WORK_SUBMITTED.into(),
                        body: body.clone(),
                    }));
                }
            }
            (SEND_BACK, _) => {
                let Some(w) = &write else {
                    return self.unchanged(input);
                };
                let ok = matches!(outcome, Answer::Succeeded(_));
                let mut settle = |outcome: Outcome| {
                    if let Some(a) = next.sent.get_mut(&w.id).filter(|a| a.tip == w.tip) {
                        a.outcome = outcome;
                    }
                };
                settle(if ok {
                    Outcome::Applied
                } else {
                    Outcome::Failed(why(SEND_BACK))
                });
            }
            _ => {}
        }
        Decision {
            effects,
            carry: next,
            next_wake_ms: again,
        }
    }

    fn unchanged(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        Decision {
            effects: vec![],
            carry: input.carried.clone(),
            next_wake_ms: None,
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;
    const WATCHES: &'static [Watch] = &[
        Watch::RepoMap,
        Watch::TreeTo(Root::Wiki, 0),
        Watch::UnderKeyTo {
            key: "SPIRA_IDENTITY_PROJECTS",
            root: Root::Wiki,
            depth: 1,
        },
    ];
    const TOPICS: &'static [&'static str] = &["ref/@land", "ref/+/refs/heads/spira/#"];
    const ROWS: &'static [Row] = &[Row::Map("beads"), Row::Map("pending"), Row::Map("sent")];

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let pinned = KEYS
            .iter()
            .map(|k| values.get(k).map(|v| (k.to_string(), v.to_string())))
            .collect::<Result<_, _>>()?;
        Ok(Config { pinned })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        match input.event {
            Event::Woke => self.observe(input),
            Event::Heard { .. } => self.unchanged(input),
            Event::Answered { asked, outcome } => self.answered(input, asked, outcome),
        }
    }
}

#[cfg(test)]
mod tests;
