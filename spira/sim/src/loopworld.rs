//! The loop world: the service's own registrations (`spira_runtime::registrations`, every row of
//! `tasks::all()`) on the `VirtualDriver` under virtual time, every effect answered by a double
//! (ruling D6 of the scheduler consolidation design). The dwarf sessions and the round's legs are
//! units on the simulator's manager (`ScriptedUnits`); their ends reach the owning task's stream
//! through the service's own `unit.ran` source. Every other effect answers the quiet world
//! (`quiet_service`) unless a scenario lays a double of its own over it ([`run_with`]).
//!
//! The world the doubles answer from is one in-memory lifecycle store whose rows move only
//! through the store's own machine (`lifecycle::bead::apply`). It widens `sim/tests/it/whole_loop.rs`
//! with what its scenarios script: a dwarf session may submit
//! more than once (a moved tip); beads carry a priority and a file they touch, so two siblings
//! can conflict and the dwarf claims in priority order; REWORK is claimable again; a gate outside
//! the loop can write verdicts at fixed virtual times; and the repo can publish by PR.
//!
//! A scenario file with `driver = "loop"` is one of these ([`parse`]); `sim run` drives it and
//! writes `exec.log` in the kept run directory, one line per effect
//! (`=== t=<vt> <effect> exit status: <rc>`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::causes::{self, Declared};
use crate::fakes::Fake;
use crate::judge;
use crate::messages::Table;
use crate::registryworld::{self, Registry};
use crate::sitting::{Amendment, Branch, Sitting, STEP_MS};
use crate::storefacts::{Unanswered, WorldFacts};
use deciders::{batcher_forge as bf, batcher_local as bl};
use deciders::{gate_worker as gw, publish as pb, queue_step as qs};
use deciders::{sentinel_call as sc, sift};
use lifecycle::bead::{BeadEvent, BeadEventKind, BeadState, HoldKind, LifecycleRow};
use lifecycle::reason::{GateRedReason, HoldCause};
use runtime::host::{EffectRunner, VirtualDriver};
use runtime::journal::Journal;
use runtime::ports::{Clock, CountingProc, Proc, ProcSpec, VirtualClock};
use runtime::sources::Sources;
use runtime::units::{
    self, Exit, ScopeSpec, ScriptedUnits, StartSpec, UnitSpec, UNIT_RUN_SCOPE, UNIT_START,
};
use runtime::{EffectSpec, Engine, MemJournal};
use runtime_host::composition::Composition;
use serde::Deserialize;
use sim::doubles::Doubles;
use sim::weather::{Ending, Failure, Moment, Weather};
use spira_claim::rank::{self, EpicLookup, Grouping, ReadyRow};
use spira_runtime::{registrations, tasks, Effects, Settings};

pub const REPO: &str = "spira";
pub const RUNE: &str = "builder";
pub const BASE: &str = "ba5eba5eba5eba5eba5eba5eba5eba5eba5eba5e";
pub const MIN: u64 = 60_000;
pub const SESSION_CEILING_MS: u64 = 10 * MIN;
pub const CORPUS_MS: u64 = 5 * MIN;
pub const CERTIFY_MS: u64 = 2 * MIN;
/// How long a forge batch's PR takes to merge, and a settling leg to run.
pub const MERGE_MS: u64 = 3 * MIN;
pub const SETTLE_MS: u64 = MIN;
/// The quiet at the end of a run: chance failures are over before it, and the loop finishes what
/// they interrupted inside it.
pub const QUIET_MS: u64 = 40 * MIN;
/// The value of a scenario's `driver` key that makes it a loop world.
pub const DRIVER: &str = "loop";

/// The `n`th tip a dwarf submits for `id` (from 0): full-length, distinct per submit.
pub fn tip_of(id: &str, n: usize) -> String {
    let hex: String = id.bytes().map(|b| format!("{b:02x}")).collect();
    format!("{n:x}{hex:0>39}")
}

/// The local main after the `n`th landing (from 1): full-length, distinct per landing.
pub fn main_after(n: usize) -> String {
    format!("{n:0>40x}")
}

fn default_priority() -> u8 {
    2
}

fn default_fake() -> String {
    "good".into()
}

/// One bead the scenario files: when, at what priority, and the file its change touches (its own
/// id when empty).
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bead {
    pub id: String,
    #[serde(default)]
    pub at: u64,
    #[serde(default = "default_priority")]
    pub priority: u8,
    #[serde(default)]
    pub file: String,
    /// The beads that must finish, or stand certified and not known red, before this one is offered.
    #[serde(default)]
    pub blocks: Vec<String>,
    /// The repository the bead belongs to; the home repository when empty.
    #[serde(default)]
    pub repo: String,
    /// The bead is filed already CERTIFIED at its tip, as a gate outside the loop leaves it.
    #[serde(default)]
    pub certified: bool,
    /// The labels the bead carries, which a bias's `label:` rule reads.
    #[serde(default)]
    pub labels: Vec<String>,
    /// The fake that runs its builder sessions.
    #[serde(default = "default_fake")]
    pub fake: String,
    /// The beads whose commits its branch carries when its session begins.
    #[serde(default)]
    pub carries: Vec<String>,
    /// How the item is settled when its first session ends: `superseded`, `reopened` (a
    /// submitted item handed back to rework), or the reason it is dropped for
    /// (`closed-no-branch`, or the residue rule's name).
    #[serde(default)]
    pub settle: Option<String>,
    /// The item is settled as soon as its first session is claimed, not when it ends.
    #[serde(default)]
    pub settle_at_claim: bool,
}

/// The operator's answer to the question `bead` holds, at a virtual time.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnswerAt {
    pub bead: String,
    pub at: u64,
}

/// The operator's amendment of `bead` at a virtual time, which a live session hears.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AmendAt {
    pub bead: String,
    pub at: u64,
    pub id: String,
    pub text: String,
}

/// What a run must show of one bead: the refusal its sessions met, how they were judged, how
/// many claimed it, and the amendments left unacknowledged.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expect {
    pub bead: String,
    /// Some refusal the world recorded holds this text.
    #[serde(default)]
    pub refusal: Option<String>,
    /// Some session of the bead was judged with this note (`NoteKey`'s name).
    #[serde(default)]
    pub note: Option<String>,
    /// How many sessions claimed it.
    #[serde(default)]
    pub sessions: Option<usize>,
    /// With `sessions`: count only the claims made by this virtual time (ms).
    #[serde(default)]
    pub by: Option<u64>,
    /// Some claim of the bead came after this virtual time (ms).
    #[serde(default)]
    pub reclaimed_after: Option<u64>,
    /// The amendments of the bead never acknowledged, by id.
    #[serde(default)]
    pub unacked: Option<Vec<String>>,
    /// The bead's row carries a hold of this kind at the end (`ask`), or none (`none`).
    #[serde(default)]
    pub hold: Option<String>,
    /// The first session of the bead is of this class of the session lake (its exact name), and
    /// every saga of the bead keeps the saga contract.
    #[serde(default)]
    pub class: Option<String>,
    /// The sessions the class was drawn from, as `job/attempt`; required with `class`.
    #[serde(default)]
    pub drawn_from: Vec<String>,
}

/// The operator's bias at a virtual time: `rules` as `bias set` takes them, none to clear it.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BiasAt {
    pub at: u64,
    #[serde(default)]
    pub rules: Vec<String>,
}

/// A claim the run must have made, in order: the bead and, when `at_slot_free`, that it came at
/// the instant the claim before it ended its session and freed the one slot.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimIs {
    pub bead: String,
    #[serde(default)]
    pub at_slot_free: bool,
}

/// How a repository of the scenario lands its rounds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lands {
    #[default]
    Local,
    Forge,
}

/// A repository of the scenario besides the home one.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepoSpec {
    pub name: String,
    #[serde(default)]
    pub lands: Lands,
    /// The run must see a batch asked for, holding every bead the scenario files in this repository.
    #[serde(default)]
    pub expects_batch: bool,
}

impl Bead {
    pub fn new(id: &str, at: u64) -> Bead {
        Bead {
            id: id.into(),
            at,
            priority: default_priority(),
            file: String::new(),
            fake: default_fake(),
            carries: vec![],
            settle: None,
            settle_at_claim: false,
            blocks: Vec::new(),
            repo: String::new(),
            certified: false,
            labels: Vec::new(),
        }
    }

    pub fn file(&self) -> &str {
        if self.file.is_empty() {
            &self.id
        } else {
            &self.file
        }
    }

    pub fn repo(&self) -> &str {
        if self.repo.is_empty() {
            REPO
        } else {
            &self.repo
        }
    }
}

/// A verdict a gate outside the loop writes into the store at a virtual time, at the bead's
/// tip as the store then holds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    Red,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerdictAt {
    pub at: u64,
    pub bead: String,
    pub verdict: Verdict,
}

fn one() -> u32 {
    1
}

fn yes() -> bool {
    true
}

/// A test that is red on the combined tree of any round carrying one of `members` and green on
/// each member alone, until the registry holds it out of the run. The round's flip handling
/// disables it and files `follow_on`, which the world files READY, or held when it does not land.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Flip {
    pub test: String,
    pub members: Vec<String>,
    pub follow_on: String,
    #[serde(default = "yes")]
    pub follow_on_lands: bool,
    /// From this virtual time (ms) a round carrying the test must find it red again.
    #[serde(default)]
    pub blocks_again_after: Option<u64>,
}

/// A registry row that names `owner`, a member of the round that lands the fix: the round lifts it,
/// and `test` is green on the merged tree.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lift {
    pub test: String,
    pub owner: String,
    /// A member that is not the owner and edits the test's body: its change is the row's claimed fix.
    #[serde(default)]
    pub claimed_by: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LookRow {
    pub test: String,
    pub bead: String,
}

/// A read of the registry's held rows at a virtual time, which must list exactly `rows`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Look {
    pub at: u64,
    #[serde(default)]
    pub rows: Vec<LookRow>,
}

/// What a loop scenario scripts.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Script {
    /// The test id the scenario test program lists the file under; none for a file only `sim run` plays.
    #[serde(default)]
    pub id: Option<String>,
    /// `"loop"` in a scenario file; ignored by [`run`].
    #[serde(default)]
    pub driver: String,
    /// `<bead>:<STATE>` the run must end in; `sim run` fails when it does not.
    #[serde(default)]
    pub goal: Option<String>,
    /// The repo publishes by PR: `sim run` also fails unless a publish PR opened at the head of
    /// the last landing.
    #[serde(default)]
    pub publish: bool,
    #[serde(default, rename = "bead")]
    pub beads: Vec<Bead>,
    /// The repositories besides the home one.
    #[serde(default, rename = "repo")]
    pub repos: Vec<RepoSpec>,
    #[serde(default = "one")]
    pub max_concurrent: u32,
    /// Until when (virtual ms) the repo's `rounds` lane is stopped (a scoped stop).
    #[serde(default)]
    pub stopped_until: u64,
    #[serde(default, rename = "verdict")]
    pub verdicts: Vec<VerdictAt>,
    #[serde(default, rename = "flip")]
    pub flips: Vec<Flip>,
    #[serde(default, rename = "lift")]
    pub lifts: Vec<Lift>,
    #[serde(default, rename = "look")]
    pub looks: Vec<Look>,
    #[serde(default, rename = "bias")]
    pub biases: Vec<BiasAt>,
    /// The claims the loop must have made, in order; none lists nothing to check.
    #[serde(default, rename = "claim")]
    pub claims: Vec<ClaimIs>,
    #[serde(default, rename = "answer")]
    pub answers: Vec<AnswerAt>,
    /// The operator answers each question a session asks this many virtual ms after it is asked.
    #[serde(default)]
    pub answer_asks_after: Option<u64>,
    #[serde(default, rename = "amendment")]
    pub amendments: Vec<AmendAt>,
    #[serde(default, rename = "expect")]
    pub expects: Vec<Expect>,
    /// Where the run stops, in virtual ms.
    pub until: u64,
    /// Settings the service boots with over [`settings_with`]'s defaults, by key.
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
    /// Failures drawn from the run's seed, over before the last [`QUIET_MS`].
    #[serde(default)]
    pub chance: bool,
    #[serde(default, rename = "fail")]
    pub fails: Vec<Fail>,
}

/// One exact failure at one exact moment.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fail {
    /// The effect asked, the unit's task started, or the topic published; none for a restart.
    #[serde(default)]
    pub on: String,
    pub at: u64,
    pub failure: String,
}

impl Fail {
    fn moment(&self) -> Result<Moment, String> {
        Ok(Moment {
            on: self.on.clone(),
            at: self.at,
            failure: Failure::parse(&self.failure)?,
        })
    }
}

/// A loop scenario file: `driver = "loop"` and the [`Script`] keys.
pub fn parse(text: &str) -> Result<Script, String> {
    let s: Script = spira_config::parse_foreign(text).map_err(|e| format!("loop scenario: {e}"))?;
    if s.driver != DRIVER {
        return Err(format!(
            "loop scenario: driver is {:?}, not {DRIVER:?}",
            s.driver
        ));
    }
    if s.until == 0 {
        return Err("loop scenario: until must be a positive virtual time".into());
    }
    if let Some(g) = &s.goal {
        let (b, _) = crate::rundir::parse_bead_state(g)?;
        if !s.beads.iter().any(|x| x.id == b) && !s.flips.iter().any(|f| f.follow_on == b) {
            return Err(format!(
                "loop scenario: goal {g:?} names no bead the scenario files or a flip files"
            ));
        }
    }
    for f in &s.fails {
        let m = f
            .moment()
            .map_err(|e| format!("loop scenario: fail: {e}"))?;
        if m.on.is_empty() != (m.failure == Failure::Restart) {
            return Err(format!(
                "loop scenario: fail {:?} at {}: only a restart names nothing, and every other failure names what it befalls",
                f.failure, f.at
            ));
        }
    }
    let mut named = vec![REPO];
    for r in &s.repos {
        if named.contains(&r.name.as_str()) || r.name.is_empty() {
            return Err(format!(
                "loop scenario: repo {:?} repeats, is empty, or is the home repository {REPO}",
                r.name
            ));
        }
        named.push(&r.name);
    }
    if let Some(b) = s.beads.iter().find(|b| !named.contains(&b.repo())) {
        return Err(format!(
            "loop scenario: bead {} names the repo {}, which the scenario does not declare",
            b.id,
            b.repo()
        ));
    }
    for r in s.repos.iter().filter(|r| r.expects_batch) {
        if r.lands != Lands::Forge || !s.beads.iter().any(|b| b.repo() == r.name) {
            return Err(format!(
                "loop scenario: repo {} expects a batch, so it lands by the forge and files a bead",
                r.name
            ));
        }
    }
    let mut seen: Vec<&str> = vec![];
    for b in &s.beads {
        if seen.contains(&b.id.as_str()) {
            return Err(format!("loop scenario: bead {} repeats", b.id));
        }
        seen.push(&b.id);
    }
    if let Some(v) = s.verdicts.iter().find(|v| !seen.contains(&v.bead.as_str())) {
        return Err(format!(
            "loop scenario: a verdict names {}, which the scenario does not file",
            v.bead
        ));
    }
    for f in &s.flips {
        if f.members.iter().any(|m| !seen.contains(&m.as_str()))
            || seen.contains(&f.follow_on.as_str())
        {
            return Err(format!("loop scenario: flip {} names a member the scenario does not file, or a follow-on it files itself", f.test));
        }
    }
    for l in &s.lifts {
        if !seen.contains(&l.owner.as_str())
            || l.claimed_by
                .as_ref()
                .is_some_and(|c| !seen.contains(&c.as_str()))
        {
            return Err(format!(
                "loop scenario: lift {} names a bead the scenario does not file",
                l.test
            ));
        }
    }
    Ok(s)
}

/// Whether a scenario file's text is a loop world's.
pub fn is_loop(text: &str) -> bool {
    #[derive(Deserialize)]
    struct Driver {
        #[serde(default)]
        driver: String,
    }
    spira_config::parse_foreign::<Driver>(text).is_ok_and(|d| d.driver == DRIVER)
}

pub enum Due {
    File(String),
    Verdict {
        bead: String,
        verdict: Verdict,
    },
    Look(usize),
    Bias(Vec<String>),
    /// The fake that runs the unit's session takes its next move.
    Step(String),
    /// The operator answers the question the bead holds.
    Answer(String),
    Amend {
        bead: String,
        id: String,
        text: String,
    },
    /// A forge batch's settling leg ended; it settled the batch only if it ended well.
    Settled {
        round: String,
        ok: bool,
    },
}

/// A registry row a round's flip handling wrote.
#[derive(Clone, Debug, PartialEq)]
pub struct Disabled {
    pub test: String,
    pub bead: String,
    pub since: i64,
    pub until: i64,
}

/// What the registry held at a look.
#[derive(Clone, Debug)]
pub struct Looked {
    pub at: u64,
    pub held: Vec<registryworld::Held>,
}

/// A write the scenario made from outside the loop, and whether the store applied it.
#[derive(Clone, Debug)]
pub struct Outside {
    pub state_before: BeadState,
    pub applied: bool,
}
/// The state a history entry moves from when it is a filing.
const UNFILED: &str = "-";

#[derive(Default)]
pub struct Lc {
    pub rows: BTreeMap<String, LifecycleRow>,
    pub due: Vec<(u64, Due)>,
    pub history: Vec<(u64, String, String, String)>,
    /// One entry per write to the rows: the bead an applied event named, `None` for a filing.
    pub events: Vec<Option<String>>,
    /// When each row was last written, in ms.
    pub written: BTreeMap<String, u64>,
    /// The commit each delivered bead's event recorded.
    pub merged: BTreeMap<String, String>,
    pub refused: Vec<String>,
    pub outside: Vec<Outside>,
    pub round: Option<(String, Vec<(String, String)>)>,
    /// The tree `round open` was handed, which the queue records as the round's worktree.
    pub round_wt: String,
    /// The members of the open round whose own gate went red there, as `id -> (tip, the gate's
    /// mark)`: the row stays IN_DELIVERY and carries the mark, it does not leave the round.
    pub gate_red: BTreeMap<String, (String, String)>,
    pub rounds: u32,
    /// Every claim the loop made: the bead and the tips it stacked on.
    pub claims: Vec<(String, lifecycle::bead::Stack)>,
    /// When each of [`Self::claims`] was made.
    pub claimed_at: Vec<u64>,
    /// The unit of each of [`Self::claims`].
    pub claimed_by: Vec<String>,
    /// The units whose sessions have ended and whose process the manager has not yet been told to stop.
    pub closed: Vec<String>,
    /// The operator's bias now, as the rules of the last `bias set`.
    pub bias: Option<Vec<String>>,
    pub dwarves: BTreeMap<String, u64>,
    pub items: BTreeMap<String, String>,
    /// Per bead: the claims it has had (its sessions), so each session's tips are distinct.
    pub sessions: BTreeMap<String, usize>,
    /// The tips each bead was submitted at, in order.
    pub submitted: BTreeMap<String, Vec<String>>,
    /// Per submitted tip: how many landings had touched its file when it was built.
    pub built_on: BTreeMap<String, usize>,
    /// The beads landed, in order, with the file each touched.
    pub landed: Vec<(String, String)>,
    /// Every round opened, with its members as the batcher cut them.
    pub opened: Vec<Vec<(String, String)>>,
    /// Every round landed, with its members at their tips.
    pub lands: Vec<Vec<(String, String)>>,
    /// Every pass sift recorded, at its tip.
    pub sifted: Vec<(String, String)>,
    /// The publish PRs the forge holds, each at the head it was opened for.
    pub prs: Vec<(u64, String)>,
    /// The publish records written, as `(pr, head)`.
    pub published: Vec<(u64, String)>,
    pub reg: Option<Arc<Registry>>,
    pub disabled: Vec<Disabled>,
    pub looks: Vec<(usize, Looked)>,
    /// Corpus passes the world scripted red: when, the round, the test.
    pub reds: Vec<(u64, String, String)>,
    /// The registry rows a landing cleared, with when.
    pub cleared: Vec<(u64, Vec<String>)>,
    /// The repository of each bead the scenario filed.
    pub repos: BTreeMap<String, String>,
    /// Every round and forge batch the store holds, in the order they were opened.
    pub rounds_log: Vec<Round>,
    /// Every forge batch asked for: the repository and the beads it was asked to hold.
    pub forge_asked: Vec<(String, Vec<String>)>,
    /// What the machine and the doubles publish.
    pub messages: Table,
    /// Each ended session's bead and what the judges said of it.
    pub judged: Vec<(String, judge::Judgement)>,
    /// The directory holding the account's capacity pause, made when a session first needs it.
    pub capacity_dir: Option<std::path::PathBuf>,
    /// Each fake's session by unit, with the fake that runs it.
    pub sittings: BTreeMap<String, (Sitting, Box<dyn Fake>)>,
    /// The commits each bead's branch carries.
    pub branches: BTreeMap<String, Branch>,
    /// The amendments made of each bead.
    pub amendments: BTreeMap<String, Vec<Amendment>>,
    /// What the world's messages brought each session, by unit.
    pub inbox: BTreeMap<String, Vec<(String, String)>>,
    /// Each notice delivered, once for each distinct act: when and what.
    pub told: Vec<(u64, String)>,
    told_acts: BTreeSet<String>,
    /// The beads a settled forge batch landed, with when.
    pub forge_landed: Vec<(u64, String)>,
    /// The seed of the run, for the fakes that choose.
    pub seed: u64,
    pub answer_asks_after: Option<u64>,
    /// Every question a session asked and the world took: the item and when.
    pub asks: Vec<(String, u64)>,
    /// Every answer the operator gave and the store took: the item and when.
    pub answers: Vec<(String, u64)>,
    /// Sessions seated while another live session held the same item: the item and when.
    pub doubled: Vec<(String, u64)>,
    /// Steps a session took while its item was held by another: the item and when.
    pub outlived: Vec<(String, u64)>,
    /// What each session ended by a tool's fault left of its item.
    pub faults: Vec<crate::promises::Fault>,
    /// What each ended session's saga showed, as the session lake reads one.
    pub sagas: Vec<SagaFacts>,
    /// How each item is settled when its first session ends.
    pub settles: BTreeMap<String, String>,
}

/// What the lake would read of an ended session's saga, and whether it keeps the saga contract.
#[derive(Clone, Debug)]
pub struct SagaFacts {
    pub bead: String,
    pub session: usize,
    pub moves: Vec<(i64, String)>,
    pub ending: String,
    pub breaches: Vec<String>,
}

/// The tool a simulated session is classed under: the lake's, not the sim's own.
const CLASSED_TOOL: &str = "claude-code";

impl Lc {
    fn capacity_dir(&mut self) -> std::path::PathBuf {
        let seed = self.seed;
        self.capacity_dir
            .get_or_insert_with(|| {
                let d = std::env::temp_dir()
                    .join(format!("sim-capacity-{}-{seed}", std::process::id()));
                let _ = std::fs::remove_dir_all(&d);
                let _ = std::fs::create_dir_all(&d);
                d
            })
            .clone()
    }

    /// The pause the dwarf writes when a session's account refused it until `at` (epoch seconds).
    pub fn pause_calling(&mut self, now: u64, bead: &str, at: i64) {
        let dir = self.capacity_dir();
        dwarf::capacity::pause_set_in(
            &dir.join("capacity-pause"),
            None,
            &dir.join("dwarf-ledger.log"),
            (now / 1000) as i64,
            dwarf::conf::DEFAULT_CAPACITY_BACKOFF,
            at,
            bead,
            &spira_pub::report::Bus::Off,
        );
    }

    /// Whether the account's capacity is paused at `now`, as sentinel-call reads the pause row.
    fn capacity_at(&mut self, now: u64) -> (sc::Capacity, Option<i64>) {
        if self.capacity_dir.is_none() {
            return (sc::Capacity::Clear, None);
        }
        let dir = self.capacity_dir();
        match dwarf::capacity::pause_state(&dir.join("capacity-pause"), (now / 1000) as i64) {
            dwarf::capacity::PauseState::Paused { until, .. } => {
                (sc::Capacity::Paused, Some(until))
            }
            dwarf::capacity::PauseState::Unknown => (sc::Capacity::Unknown, None),
            dwarf::capacity::PauseState::Open => (sc::Capacity::Clear, None),
        }
    }

    /// Reads the saga of an ended sitting as the lake does, and judges it under the contract.
    pub fn record_saga(&mut self, s: &Sitting) {
        let text = std::fs::read_to_string(s.session.saga()).unwrap_or_default();
        let mut moves = vec![];
        let mut ending = "none".to_string();
        for (seq, line) in text.lines().enumerate() {
            let Ok(entry) = saga::Entry::parse(line) else {
                continue;
            };
            let mut row = serde_json::to_value(&entry).unwrap_or_default();
            row["command"] = row["input"]["command"].clone();
            if row["entry"] == "turn_ended" {
                ending = format!(
                    "{}/{}",
                    row["outcome"].as_str().unwrap_or_default(),
                    dwarf::lake_classes::word(&row["why"])
                );
            }
            for m in dwarf::lake_classes::moves_of(&row) {
                moves.push((seq as i64, m));
            }
        }
        let given = saga_contract::Given {
            item: Some(s.bead.clone()),
            ended: Some(s.last_ms as i64),
        };
        let breaches = match saga_contract::check(s.session.saga(), "", &given) {
            Ok(v) => v.breaches.iter().map(|b| b.to_string()).collect(),
            Err(e) => vec![e.to_string()],
        };
        self.sagas.push(SagaFacts {
            bead: s.bead.clone(),
            session: self.sessions.get(&s.bead).copied().unwrap_or(1),
            moves,
            ending,
            breaches,
        });
    }

    /// Settles the item as its scenario says, once, when its first session has ended.
    pub fn settle_after_session(&mut self, now: u64, bead: &str) {
        let Some(how) = self.settles.remove(bead) else {
            return;
        };
        let kind = match how.as_str() {
            "superseded" => BeadEventKind::Supersede {
                by: "sp-successor".into(),
            },
            "reopened" => {
                let Some(tip) = self.rows.get(bead).and_then(|r| r.tip.clone()) else {
                    return;
                };
                BeadEventKind::Reopened {
                    tip,
                    cause: "sim".into(),
                    bars_tip: false,
                }
            }
            "closed-no-branch" => BeadEventKind::Drop {
                reason: lifecycle::reason::DropReason::ClosedNoBranch,
            },
            why => BeadEventKind::Retire { why: why.into() },
        };
        let _ = self.apply(now, bead, "operator", kind);
    }
}

/// A round or a forge batch as the store records it.
#[derive(Clone, Debug)]
pub struct Round {
    pub id: String,
    pub repo: String,
    pub members: Vec<(String, String)>,
    pub opened_ms: u64,
    pub state: &'static str,
    pub head: String,
    pub forge: bool,
    pub pr: Option<u64>,
}

impl Round {
    pub fn ended(&self) -> bool {
        matches!(self.state, "LANDED" | "ABANDONED")
    }
}

impl Lc {
    /// The repository of `id`: the home one unless the scenario filed it elsewhere.
    pub fn repo_of(&self, id: &str) -> &str {
        self.repos.get(id).map_or(REPO, String::as_str)
    }

    fn end_round(&mut self, id: &str, state: &'static str) {
        if let Some(r) = self.rounds_log.iter_mut().find(|r| r.id == id) {
            r.state = state;
        }
    }

    /// The bead certified at its tip, by the gate's own moves: claimed, submitted, passed.
    fn certify_filed(&mut self, now: u64, id: &str) {
        let tip = tip_of(id, 0);
        let kinds = [
            BeadEventKind::Claim {
                holder: "sim/seed".into(),
                lease_until: (now / 1000) as i64 + 600,
                stack: Default::default(),
                stack_depth: 0,
                stack_max_depth: 0,
                persona: None,
                directed: None,
                account: None,
                launch: None,
            },
            BeadEventKind::Submit { tip: tip.clone() },
            BeadEventKind::GatePass {
                tip,
                gate_key: format!("gate:{id}"),
            },
        ];
        for kind in kinds {
            if self.apply(now, id, "sim/seed", kind).is_err() {
                return;
            }
        }
    }
}

impl Lc {
    /// The local main: the base, moved by each landing.
    pub fn main(&self) -> String {
        if self.lands.is_empty() {
            BASE.into()
        } else {
            main_after(self.lands.len())
        }
    }
}

impl Lc {
    /// A bead filed READY at `now`, with no session of its own until a dwarf claims it.
    pub fn file(&mut self, now: u64, id: &str) {
        self.rows.insert(id.into(), LifecycleRow::filed(id));
        self.items
            .insert(id.into(), format!("{id}: the scenario's work\n"));
        self.history.push((
            now,
            id.into(),
            UNFILED.into(),
            BeadState::Ready.as_str().into(),
        ));
        self.events.push(None);
        self.written.insert(id.into(), now);
    }

    pub fn event(
        &mut self,
        now: u64,
        id: &str,
        actor: &str,
        kind: BeadEventKind,
    ) -> Result<(), String> {
        let row = self
            .rows
            .get(id)
            .cloned()
            .ok_or_else(|| format!("no row {id}"))?;
        let ev = BeadEvent {
            expect: row.state,
            version: row.version,
            kind,
            actor: actor.into(),
            at: Some((now / 1000) as i64),
        };
        let out = lifecycle::bead::apply(&row, &ev);
        if !out.applied {
            return Err(format!(
                "{id} {:?} refused {:?}: {:?}",
                row.state, ev.kind, out.refusal
            ));
        }
        if out.row.state != row.state {
            self.history.push((
                now,
                id.into(),
                row.state.as_str().into(),
                out.row.state.as_str().into(),
            ));
        }
        let repo = self.repos.get(id).map_or(REPO, String::as_str);
        self.messages.committed(repo, &row, &ev, &out.row);
        if let BeadEventKind::Delivered { merge_sha, .. } = ev.kind {
            self.merged.insert(id.into(), merge_sha);
        }
        self.rows.insert(id.into(), out.row);
        self.events.push(Some(id.into()));
        self.written.insert(id.into(), now);
        Ok(())
    }

    /// One event of the loop through the store's machine; a refusal is recorded and returned.
    pub fn apply(
        &mut self,
        now: u64,
        id: &str,
        actor: &str,
        kind: BeadEventKind,
    ) -> Result<(), String> {
        self.event(now, id, actor, kind)
            .inspect_err(|why| self.refused.push(why.clone()))
    }

    /// When the next fake takes a move, if one is waiting.
    fn next_step(&self) -> Option<u64> {
        self.due
            .iter()
            .filter(|(_, d)| matches!(d, Due::Step(_)))
            .map(|(at, _)| *at)
            .min()
    }

    fn landings_of(&self, file: &str) -> usize {
        self.landed.iter().filter(|(_, f)| f == file).count()
    }

    fn settle(&mut self, now: u64, script: &Script) {
        let (ready, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.due)
            .into_iter()
            .partition(|(at, _)| *at <= now);
        self.due = later;
        let mut ready = ready;
        ready.sort_by_key(|(at, _)| *at);
        for (at, d) in ready {
            match d {
                Due::File(id) => {
                    let bead = script.beads.iter().find(|b| b.id == id);
                    if let Some(b) = bead {
                        self.repos.insert(id.clone(), b.repo().to_string());
                    }
                    self.file(at, &id);
                    if bead.is_some_and(|b| b.certified) {
                        self.certify_filed(at, &id);
                    }
                }
                Due::Step(unit) => {
                    if let Some((mut s, mut fake)) = self.sittings.remove(&unit) {
                        let stepped = s.step(self, fake.as_mut(), at);
                        self.wrote(stepped);
                        if s.over.is_none() {
                            self.due
                                .push((at + fake.pause_ms(), Due::Step(unit.clone())));
                            self.sittings.insert(unit, (s, fake));
                        }
                    }
                }
                Due::Answer(bead) => {
                    let _ = self.answer(at, &bead);
                }
                Due::Amend { bead, id, text } => self.amend(&bead, &id, &text),
                Due::Settled { round, ok } => {
                    let open = self
                        .rounds_log
                        .iter()
                        .find(|r| r.id == round && !r.ended())
                        .map(|r| r.members.clone());
                    if let (true, Some(members)) = (ok, open) {
                        for (id, _) in &members {
                            let merge_sha = main_after(self.rounds_log.len());
                            let kinds = [
                                BeadEventKind::Deliver,
                                BeadEventKind::Delivered {
                                    merge_sha,
                                    proof: format!("batch {round}"),
                                },
                            ];
                            for kind in kinds {
                                let _ = self.apply(at, id, qs::NAME, kind);
                            }
                            self.forge_landed.push((at, id.clone()));
                        }
                        self.end_round(&round, "LANDED");
                    }
                }
                Due::Bias(rules) => self.bias = (!rules.is_empty()).then_some(rules),
                Due::Look(i) => {
                    if let Some(reg) = &self.reg {
                        self.looks.push((
                            i,
                            Looked {
                                at,
                                held: reg.held(at),
                            },
                        ));
                    }
                }
                Due::Verdict { bead, verdict } => {
                    let Some(row) = self.rows.get(&bead).cloned() else {
                        continue;
                    };
                    let tip = row.tip.clone().unwrap_or_default();
                    // `spira-lc certify <bead> <tip> pass`: a row already CERTIFIED at that tip
                    // answers APPLIED with no event (spira-lc's own `certify_voids_a_stale_
                    // certification_first_and_leaves_a_current_one_alone`).
                    let in_round = self
                        .round
                        .as_ref()
                        .is_some_and(|(_, m)| m.iter().any(|(id, t)| *id == bead && *t == tip));
                    let applied = match verdict {
                        Verdict::Red if in_round => {
                            self.gate_red.insert(
                                bead.clone(),
                                (tip, GateRedReason::SuitesFailed.as_str().to_string()),
                            );
                            true
                        }
                        Verdict::Pass if row.state == BeadState::Certified => true,
                        Verdict::Pass => self
                            .event(
                                at,
                                &bead,
                                "gate",
                                BeadEventKind::GatePass {
                                    tip,
                                    gate_key: format!("gate:{bead}"),
                                },
                            )
                            .is_ok(),
                        Verdict::Red => self
                            .event(
                                at,
                                &bead,
                                "gate",
                                BeadEventKind::GateRed {
                                    tip,
                                    reason: GateRedReason::SuitesFailed,
                                    step: None,
                                    message: None,
                                    deny: None,
                                    run_started: None,
                                },
                            )
                            .is_ok(),
                    };
                    self.outside.push(Outside {
                        state_before: row.state,
                        applied,
                    });
                }
            }
        }
    }

    /// A saga line that could not be written fails the run as a refusal does.
    fn wrote(&mut self, written: Result<(), String>) {
        if let Err(why) = written {
            self.refused.push(why);
        }
    }

    /// The rows `spira-claim` would offer a dwarf: READY or REWORK and under no hold.
    fn open_rows(&self) -> impl Iterator<Item = &LifecycleRow> {
        self.rows.values().filter(|r| {
            r.holds.is_empty() && matches!(r.state, BeadState::Ready | BeadState::Rework)
        })
    }

    /// When `id` was filed, in epoch seconds.
    pub(crate) fn filed_at(&self, id: &str) -> Option<i64> {
        self.history
            .iter()
            .find(|(_, bead, from, _)| bead == id && from == UNFILED)
            .map(|(at_ms, ..)| (at_ms / 1000) as i64)
    }

    /// When the first state move was made, in epoch seconds.
    pub(crate) fn first_move_at(&self) -> Option<i64> {
        self.history
            .iter()
            .filter(|(_, _, from, _)| from != UNFILED)
            .map(|(at_ms, ..)| (at_ms / 1000) as i64)
            .min()
    }

    /// The stack a claim of `id` would carry, or `None` while a blocker is neither finished nor
    /// stackable (certified or in a round, and not known red).
    pub(crate) fn stack_for(&self, script: &Script, id: &str) -> Option<lifecycle::bead::Stack> {
        self.stack_or_blocker(script, id).ok()
    }

    /// [`Self::stack_for`], naming the blocker that refuses it.
    pub(crate) fn stack_or_blocker(
        &self,
        script: &Script,
        id: &str,
    ) -> Result<lifecycle::bead::Stack, String> {
        let mut stack = lifecycle::bead::Stack::new();
        for blocker in script
            .beads
            .iter()
            .find(|b| b.id == id)
            .map(|b| b.blocks.as_slice())
            .unwrap_or_default()
        {
            let Some(row) = self.rows.get(blocker) else {
                return Err(blocker.clone());
            };
            let gate = spira_config::edges::gate(
                row.state,
                row.tip.as_deref(),
                lifecycle::bead::known_red(row),
            );
            match gate.class {
                spira_config::edges::GateClass::Finished => {}
                spira_config::edges::GateClass::Stackable
                    if !lifecycle::bead::provisional(row.state, row.reason.as_deref()) =>
                {
                    let tip = gate.tip.ok_or_else(|| blocker.clone())?;
                    stack.insert(blocker.clone(), tip);
                }
                _ => return Err(blocker.clone()),
            }
        }
        Ok(stack)
    }

    /// The bead a dwarf claims and the stack it builds on: the first of `spira-claim`'s own sort
    /// of the beads that may be claimed, under the bias in force.
    fn claimable(&self, script: &Script) -> Option<(String, lifecycle::bead::Stack)> {
        let rows: Vec<ReadyRow> = self
            .open_rows()
            .filter(|r| self.stack_for(script, &r.bead_id).is_some())
            .map(|r| {
                let bead = script.beads.iter().find(|b| b.id == r.bead_id);
                ReadyRow {
                    id: r.bead_id.clone(),
                    priority: Some(bead.map_or(i64::from(u8::MAX), |b| i64::from(b.priority))),
                    labels: bead.map(|b| b.labels.clone()).unwrap_or_default(),
                    issue_type: Some("task".into()),
                    express: r.express,
                    ..Default::default()
                }
            })
            .collect();
        let rework: BTreeSet<String> = self
            .open_rows()
            .filter(|r| r.state == BeadState::Rework)
            .map(|r| r.bead_id.clone())
            .collect();
        let no_parents = BTreeMap::new();
        let grouping = self.bias.as_ref().map(|rules| Grouping {
            rules,
            parents: &no_parents,
            repair_labels: &[],
        });
        let id = rank::rank(
            &rows,
            &EpicLookup::default(),
            &BTreeSet::new(),
            &rework,
            grouping.as_ref(),
        )
        .into_iter()
        .next()?
        .id;
        let stack = self.stack_for(script, &id)?;
        Some((id, stack))
    }
}

pub struct World {
    pub clock: VirtualClock,
    pub units: Arc<ScriptedUnits>,
    pub lc: Mutex<Lc>,
    pub script: Script,
    pub proc: Arc<CountingProc>,
    pub weather: Arc<Weather>,
    /// Round pass scopes a test keeps alive: (batch, virtual ms it ends).
    pub pass_scopes: Mutex<Vec<(String, u64)>>,
}

impl World {
    /// The batches whose pass scope is still alive now.
    pub fn live_pass_scopes(&self) -> Vec<String> {
        let now = self.now();
        self.pass_scopes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, until)| *until > now)
            .map(|(n, _)| n.clone())
            .collect()
    }

    pub fn now(&self) -> u64 {
        self.clock.now_ms()
    }

    pub fn lc(&self) -> MutexGuard<'_, Lc> {
        let mut g = self.lc.lock().unwrap_or_else(|e| e.into_inner());
        g.settle(self.clock.now_ms(), &self.script);
        g
    }

    /// The sessions that ended since this was last asked: their units stop, so the scheduler is
    /// told at the very instant the slot freed.
    fn stop_ended_sessions(&self) {
        let ended = std::mem::take(&mut self.lc().closed);
        for unit in ended {
            let _ = units::Units::stop(&*self.units, &units::UnitHandle::named(&unit));
        }
    }

    pub fn bead(&self, id: &str) -> Option<&Bead> {
        self.script.beads.iter().find(|b| b.id == id)
    }
}

fn json<T: serde::Serialize>(v: &T) -> Result<String, String> {
    serde_json::to_string(v).map_err(|e| e.to_string())
}

fn parse_json<T: serde::de::DeserializeOwned>(what: &str, s: &str) -> Result<T, String> {
    serde_json::from_str(s).map_err(|e| format!("{what}: {e}"))
}

// --- sentinel-call ------------------------------------------------------------------------------

fn sentinel_observe(w: &World) -> Result<String, String> {
    let now = w.now();
    let mut lc = w.lc();
    let (capacity, capacity_ends_s) = lc.capacity_at(now);
    let live: Vec<String> = lc
        .dwarves
        .iter()
        .filter(|(_, end)| **end > now)
        .map(|(u, _)| u.clone())
        .collect();
    let ready = lc
        .open_rows()
        .filter(|r| lc.stack_for(&w.script, &r.bead_id).is_some())
        .count() as u32;
    let snap = sc::Snapshot {
        live_by_rune: [(RUNE.to_string(), live.len() as u32)].into(),
        ready_by_rune: [(
            RUNE.to_string(),
            Some(if w.script.max_concurrent == 0 {
                0
            } else {
                ready
            }),
        )]
        .into(),
        urgent: Some(vec![]),
        express_ready: Some(0),
        max_live: Some(4),
        max_dwarves: Some(4),
        roster: vec![RUNE.into()],
        runes: [(
            RUNE.to_string(),
            sc::RuneCfg {
                single_flight: w.script.max_concurrent == 1,
                elastic: false,
                uses: vec![],
                reactive: false,
            },
        )]
        .into(),
        live_units: live,
        capacity,
        capacity_ends_s,
        ..sc::Snapshot::default()
    };
    json(&snap)
}

/// The dwarf claims the first claimable bead in priority order (READY or REWORK and unheld, as
/// `spira-claim` ranks them); the bead's fake runs the session.
fn sentinel_unit_start(w: &World, input: &str) -> Result<String, String> {
    let start: sc::Start = parse_json(sc::UNIT_START, input)?;
    let now = w.now();
    let unit = units::unit_name(sc::NAME, &start.key).map_err(|e| e.0)?;
    let mut lc = w.lc();
    let (bead, stack) = lc
        .claimable(&w.script)
        .ok_or("the dwarf found nothing ready")?;
    let (stack_depth, stack_max_depth) = if stack.is_empty() { (0, 0) } else { (1, 4) };
    lc.apply(
        now,
        &bead,
        &unit,
        BeadEventKind::Claim {
            holder: unit.clone(),
            lease_until: ((now + SESSION_CEILING_MS) / 1000) as i64 + 600,
            stack: stack.clone(),
            stack_depth,
            stack_max_depth,
            persona: None,
            directed: None,
            account: None,
            launch: None,
        },
    )?;
    lc.claims.push((bead.clone(), stack));
    lc.claimed_at.push(now);
    lc.claimed_by.push(unit.clone());
    *lc.sessions.entry(bead.clone()).or_default() += 1;
    let fake_name = w.bead(&bead).map_or_else(default_fake, |b| b.fake.clone());
    let key = format!("{bead}#{}", lc.sessions[&bead]);
    let fake = crate::fakes::seeded(&fake_name, lc.seed, &key)?;
    let file = w
        .bead(&bead)
        .map_or(bead.as_str(), |b| b.file())
        .to_string();
    let carries = w.bead(&bead).map(|b| b.carries.clone()).unwrap_or_default();
    if lc.sessions[&bead] == 1 {
        if let Some(how) = w.bead(&bead).and_then(|b| b.settle.clone()) {
            lc.settles.insert(bead.clone(), how);
            if w.bead(&bead).is_some_and(|b| b.settle_at_claim) {
                lc.settle_after_session(now, &bead);
            }
        }
    }
    let sitting = lc.seat(now, &unit, &bead, &file, &carries)?;
    lc.sittings.insert(unit.clone(), (sitting, fake));
    lc.due.push((now + STEP_MS, Due::Step(unit.clone())));
    lc.dwarves.insert(unit, u64::MAX);
    drop(lc);
    start_unit(w, start)
}

fn start_unit(w: &World, start: sc::Start) -> Result<String, String> {
    w.units.script(sc::NAME, SESSION_CEILING_MS, Exit::Code(0));
    let spec = UnitSpec {
        task: sc::NAME.into(),
        key: start.key,
        argv: vec![
            "dwarf".into(),
            "--home".into(),
            "sim/home".into(),
            start.rune,
        ],
        env: vec![],
        cwd: None,
    };
    units::effect(
        &*w.units,
        UNIT_START,
        &json(&StartSpec {
            unit: spec,
            props: units::dwarf_props("3600", 20)?,
        })?,
    )
}

// --- sift ---------------------------------------------------------------------------------------

fn pool_row(r: &LifecycleRow) -> sift::PoolRow {
    sift::PoolRow {
        id: r.bead_id.clone(),
        state: r.state.as_str().into(),
        version: r.version,
        tip: r.tip.clone().unwrap_or_default(),
        holds: vec![],
        ejected_red_tip: r.ejected_red_tip.clone(),
        sifted_tip: r.sifted_tip.clone(),
    }
}

/// A candidate conflicts with the base when a bead touching its file landed after its tip was
/// built: git's `merge-tree` of that tip on the moved base.
fn sift_observe(w: &World) -> Result<String, String> {
    let now = w.now();
    let lc = w.lc();
    let rows: Vec<&LifecycleRow> = lc
        .rows
        .values()
        .filter(|r| matches!(r.state, BeadState::Submitted | BeadState::Certified))
        .filter(|r| lc.repo_of(&r.bead_id) == REPO)
        .collect();
    let mut repo = sift::Repo {
        rows: rows.iter().map(|r| pool_row(r)).collect(),
        fetched: true,
        read_at_ms: now,
        identity_pages: Some(vec![]),
        ..sift::Repo::default()
    };
    for r in &rows {
        let tip = r.tip.clone().unwrap_or_default();
        let file = w.bead(&r.bead_id).map_or(r.bead_id.as_str(), |b| b.file());
        let stale = lc
            .built_on
            .get(&tip)
            .is_some_and(|n| lc.landings_of(file) > *n);
        let conflicts = if stale {
            vec![format!("out/{file}.txt")]
        } else {
            vec![]
        };
        repo.branch_tips.insert(r.bead_id.clone(), tip.clone());
        repo.items.insert(
            r.bead_id.clone(),
            lc.items.get(&r.bead_id).cloned().unwrap_or_default(),
        );
        repo.candidates.insert(
            r.bead_id.clone(),
            sift::Candidate {
                base: BASE.into(),
                patch_id: Some(format!("patch-{tip}")),
                conflicts,
                ..sift::Candidate::default()
            },
        );
    }
    if let Some((_, members)) = &lc.round {
        repo.open_round = members.iter().map(|(i, t)| format!("{i}:{t}")).collect();
    }
    json(&sift::Snapshot {
        repos: [(REPO.to_string(), repo)].into(),
    })
}

fn sift_record_pass(w: &World, input: &str) -> Result<String, String> {
    let wr: sift::Write = parse_json(sift::RECORD_PASS, input)?;
    let now = w.now();
    let mut lc = w.lc();
    lc.apply(
        now,
        &wr.id,
        sift::NAME,
        BeadEventKind::Sifted {
            tip: wr.tip.clone(),
        },
    )?;
    lc.sifted.push((wr.id, wr.tip));
    Ok("{}".into())
}

/// `lc gate-red` at the screened tip: the bead goes back to its dwarf.
fn sift_send_back(w: &World, input: &str) -> Result<String, String> {
    let wr: sift::Write = parse_json(sift::SEND_BACK, input)?;
    let now = w.now();
    w.lc().apply(
        now,
        &wr.id,
        sift::NAME,
        BeadEventKind::GateRed {
            tip: wr.tip,
            reason: GateRedReason::SuitesFailed,
            step: None,
            message: None,
            deny: None,
            run_started: None,
        },
    )?;
    Ok("{}".into())
}

// --- batcher.local ------------------------------------------------------------------------------

/// The pool the decider handed the observe: the rows of `list --state SUBMITTED,CERTIFIED` as the
/// store printed them, of the beads in `repo`.
fn handed_pool(script: &Script, repo: &str, pool: Option<&str>) -> Result<Vec<bl::Member>, String> {
    let printed = pool.ok_or("the observe was handed no pool: its fact was not fetched")?;
    let rows: Vec<serde_json::Value> = parse_json("the handed pool", printed)?;
    let text = |r: &serde_json::Value, k: &str| r[k].as_str().map(str::to_string);
    rows.iter()
        .filter(|r| r["repo"].as_str() == Some(repo))
        .map(|r| {
            let id = text(r, "bead_id").ok_or("a handed pool row has no bead_id")?;
            let version = text(r, "version")
                .ok_or_else(|| format!("{id}: a handed pool row has no version"))?
                .parse()
                .map_err(|e| format!("{id}: version: {e}"))?;
            Ok(bl::Member {
                state: text(r, "state").ok_or_else(|| format!("{id}: no state"))?,
                version,
                tip: text(r, "tip").unwrap_or_default(),
                sifted_tip: text(r, "sifted_tip"),
                title: id.clone(),
                priority: script
                    .beads
                    .iter()
                    .find(|b| b.id == id)
                    .map_or(2, |b| b.priority),
                id,
                ..bl::Member::default()
            })
        })
        .collect()
}

fn batcher_observe(w: &World, input: &str) -> Result<String, String> {
    let asked = parse_json::<bl::ObserveIn>(bl::OBSERVE, input)?;
    let held = asked.carry.repos.get(REPO).and_then(|rc| rc.batch.clone());
    let pool = handed_pool(&w.script, REPO, asked.pool.as_deref())?;
    let lc = w.lc();
    let open_round = lc.round.as_ref().map(|(id, m)| {
        let gate_red = m
            .iter()
            .filter_map(|(i, _)| {
                lc.gate_red
                    .get(i)
                    .map(|(tip, mark)| (i.clone(), tip.clone(), mark.clone()))
            })
            .collect();
        bl::Round {
            id: id.clone(),
            members: m.iter().map(|(i, _)| i.clone()).collect(),
            head: BASE.into(),
            worktree: lc.round_wt.clone(),
            driven: held.as_ref() == Some(id),
            gate_red,
            ..bl::Round::default()
        }
    });
    let live_legs = units::Units::list(&*w.units, &units::task_glob(bl::NAME))
        .ok()
        .map(|all| bl::running_legs(&all));
    let repo = bl::Repo {
        pool,
        open_round,
        base_sha: BASE.into(),
        stopped: w.now() < w.script.stopped_until,
        live_legs,
        scoped_batches: Some(w.live_pass_scopes()),
        ..bl::Repo::default()
    };
    json(&bl::Snapshot {
        repos: [(REPO.to_string(), repo)].into(),
        now_ms: w.now(),
        ..Default::default()
    })
}

/// The merge of each member on the base in the order the batcher gave: a member whose file a
/// landed bead or an earlier member touched conflicts, and the cut resolves that conflict into
/// the round (every conflict in this world is mechanical), so every member is merged.
fn batcher_assemble(_w: &World, input: &str) -> Result<String, String> {
    let leg: bl::Leg = parse_json("assemble", input)?;
    json(&bl::Assembled {
        merged: leg.members.clone(),
        wt: format!("sim/wt/{}", bl::digest(&leg.round_key)),
        base: leg.base,
        ..bl::Assembled::default()
    })
}

pub fn batcher_round_open(w: &World, input: &str) -> Result<String, String> {
    let leg: bl::Leg = parse_json(bl::ROUND_OPEN, input)?;
    let mut lc = w.lc();
    if lc.round.is_some() {
        return Err("a round is already open".into());
    }
    lc.rounds += 1;
    let batch = format!("round-{}", lc.rounds);
    lc.opened.push(leg.members.clone());
    let opened_ms = w.now();
    lc.rounds_log.push(Round {
        id: batch.clone(),
        repo: leg.repo.clone(),
        members: leg.members.clone(),
        opened_ms,
        state: "OPEN",
        head: BASE.into(),
        forge: false,
        pr: None,
    });
    lc.round_wt = leg.wt;
    lc.round = Some((batch.clone(), leg.members));
    json(&bl::Opened {
        batch,
        ..bl::Opened::default()
    })
}

/// The flips of `script` the round of `leg` carries that the registry does not hold out of the
/// run at `now`: red on the combined tree.
fn undenied(w: &World, leg: &bl::Leg) -> Result<Vec<Flip>, String> {
    let Some(reg) = w.lc().reg.clone() else {
        return Ok(vec![]);
    };
    let denied = reg.denied(w.now())?;
    Ok(w.script
        .flips
        .iter()
        .filter(|f| {
            f.members
                .iter()
                .any(|m| leg.members.iter().any(|(id, _)| id == m))
                && !denied.iter().map(String::as_str).any(|d| d == f.test)
        })
        .cloned()
        .collect())
}

fn note_reds(w: &World, leg: &bl::Leg, red: &[Flip]) {
    let now = w.now();
    w.lc()
        .reds
        .extend(red.iter().map(|f| (now, leg.batch.clone(), f.test.clone())));
}

/// How a leg that would end with `code` ends: badly or killed when the weather says so.
fn ending(w: &World, task: &str, code: i32) -> Exit {
    match (code, w.weather.leg(task, w.now())) {
        (0, Some(Ending::Failed)) => Exit::Code(1),
        (0, Some(Ending::Killed)) => Exit::Signal(9),
        _ => Exit::Code(code),
    }
}

fn run_leg(
    w: &World,
    leg: &bl::Leg,
    argv: Vec<String>,
    code: i32,
    ms: u64,
    said: &str,
    scoped: bool,
) -> Result<String, String> {
    let spec = UnitSpec {
        task: bl::NAME.into(),
        key: leg.unit.clone(),
        argv,
        env: vec![],
        cwd: None,
    };
    let exit = ending(w, bl::NAME, code);
    w.units.script(bl::NAME, ms, exit);
    if !said.is_empty() && exit == Exit::Code(code) {
        w.units.script_output(bl::NAME, said.as_bytes(), b"");
    }
    if scoped {
        units::effect(
            &*w.units,
            UNIT_RUN_SCOPE,
            &json(&ScopeSpec {
                unit: spec,
                cpu_quota_pct: None,
                cpu_weight: None,
                memory_max_bytes: None,
            })?,
        )
    } else {
        units::effect(
            &*w.units,
            UNIT_START,
            &json(&StartSpec {
                unit: spec,
                props: Default::default(),
            })?,
        )
    }
}

/// `batcher attribute` on a red round: a flip is disabled through batcher-cut's own flip handling
/// against the world's registry, and a test the registry already disabled once reproduces.
fn attribute_flips(w: &World, leg: &bl::Leg, flips: &[Flip]) -> Result<String, String> {
    let now = w.now();
    let reg = w.lc().reg.clone().ok_or("flips without a registry")?;
    for f in flips {
        if reg.ever_disabled(&f.test)? {
            let why = format!(
                "{} reproduces on the rerun: red on the round tree and on the base",
                f.test
            );
            let said = format!(
                "attribution\t{}\n",
                serde_json::json!({ "end": "blocked", "why": why })
            );
            return run_leg(
                w,
                leg,
                vec!["batcher".into(), "attribute".into()],
                0,
                CORPUS_MS,
                &said,
                true,
            );
        }
    }
    let pass = reg.pass_dir(now, &format!("pass-{}", leg.batch))?;
    let tests: Vec<(String, String)> = flips
        .iter()
        .map(|f| {
            (
                f.test.clone(),
                "the scenario's mender answered flaky".to_string(),
            )
        })
        .collect();
    let rows = {
        let mut lc = w.lc();
        let mut file_bead = |test: &str| {
            let f = flips
                .iter()
                .find(|f| f.test == test)
                .ok_or_else(|| format!("{test} is no flip"))?;
            lc.file(now, &f.follow_on);
            if !f.follow_on_lands {
                lc.apply(
                    now,
                    &f.follow_on,
                    bl::NAME,
                    BeadEventKind::Hold {
                        kind: HoldKind::Manual,
                        cause: HoldCause::ManualHold,
                        detail: Some("a follow-on the scenario never lands".into()),
                    },
                )?;
            }
            Ok(f.follow_on.clone())
        };
        batcher_cut::io::disable_flips_with(
            &batcher_cut::io::MemoryRecords::default(),
            "spira",
            &mut file_bead,
            &mut |t, b, r| reg.disable(now, t, b, r),
            &pass,
            &leg.batch,
            &tests,
        )?
    };
    let since = registryworld::epoch_at(now);
    w.lc().disabled.extend(rows.iter().map(|r| Disabled {
        test: r.test.clone(),
        bead: r.bead.clone(),
        since,
        until: r.until,
    }));
    let said = format!(
        "attribution\t{}\n",
        serde_json::json!({ "end": "land", "members": leg.members, "attribution_secs": 60, "mended": false })
    );
    run_leg(
        w,
        leg,
        vec!["batcher".into(), "attribute".into()],
        0,
        CORPUS_MS,
        &said,
        true,
    )
}

/// The corpus is green unless the scenario's flips make it red: these ports turn on the store and
/// the cut, not on attribution.
fn batcher_corpus(w: &World, input: &str) -> Result<String, String> {
    let leg: bl::Leg = parse_json(bl::CORPUS, input)?;
    let red = undenied(w, &leg)?;
    if leg.why == bl::ATTRIBUTE && !red.is_empty() {
        return attribute_flips(w, &leg, &red);
    }
    note_reds(w, &leg, &red);
    run_leg(
        w,
        &leg,
        vec!["round-vm".into(), "run".into(), leg.wt.clone()],
        i32::from(!red.is_empty()),
        CORPUS_MS,
        "",
        false,
    )
}

/// (test, member) of each scripted claim whose member is among `ids`.
fn claims_among(w: &World, ids: &[String]) -> Vec<(String, String)> {
    w.script
        .lifts
        .iter()
        .filter_map(|l| {
            Some((
                l.test.clone(),
                l.claimed_by.clone().filter(|c| ids.contains(c))?,
            ))
        })
        .collect()
}

fn batcher_certify(w: &World, input: &str) -> Result<String, String> {
    let leg: bl::Leg = parse_json(bl::CERTIFY, input)?;
    let red = undenied(w, &leg)?;
    note_reds(w, &leg, &red);
    let said = if red.is_empty() {
        "certified\n".to_string()
    } else {
        format!("red={}\n", red[0].test.replace(' ', "_"))
    };
    let argv = vec![
        "queue".into(),
        "round".into(),
        "certify".into(),
        leg.batch.clone(),
        REPO.into(),
    ];
    run_leg(
        w,
        &leg,
        argv,
        i32::from(!red.is_empty()),
        CERTIFY_MS,
        &said,
        true,
    )
}

/// `round certify`'s store half (`lc_certify_round`): every SUBMITTED member to CERTIFIED at its
/// tip; a member in any other state (already CERTIFIED by a gate) is left alone.
fn batcher_lc_certify(w: &World, input: &str) -> Result<String, String> {
    let leg: bl::Leg = parse_json(bl::LC_CERTIFY, input)?;
    let now = w.now();
    let mut lc = w.lc();
    for (id, tip) in &leg.members {
        if lc
            .rows
            .get(id)
            .is_some_and(|r| r.state == BeadState::Submitted)
        {
            lc.apply(
                now,
                id,
                bl::NAME,
                BeadEventKind::GatePass {
                    tip: tip.clone(),
                    gate_key: format!("round:{}", leg.round_key),
                },
            )?;
        }
    }
    Ok("{}".into())
}

fn batcher_land(w: &World, input: &str) -> Result<String, String> {
    let leg: bl::Leg = parse_json(bl::LAND, input)?;
    let now = w.now();
    let mut lc = w.lc();
    match &lc.round {
        Some((batch, _)) if *batch == leg.batch => {}
        other => return Err(format!("land {}: the open round is {other:?}", leg.batch)),
    }
    for (id, _) in &leg.members {
        lc.apply(now, id, bl::NAME, BeadEventKind::Deliver)?;
        let merge_sha = main_after(lc.lands.len() + 1);
        lc.apply(
            now,
            id,
            bl::NAME,
            BeadEventKind::Delivered {
                merge_sha,
                proof: format!("round {}", leg.batch),
            },
        )?;
        let file = w.bead(id).map_or(id.as_str(), |b| b.file()).to_string();
        lc.landed.push((id.clone(), file));
    }
    if let Some(reg) = lc.reg.clone() {
        let ids: Vec<String> = leg.members.iter().map(|(id, _)| id.clone()).collect();
        match reg.clear_landed(now, &ids) {
            Ok(cleared) if !cleared.is_empty() => lc.cleared.push((now, cleared)),
            Ok(_) => {}
            Err(e) => lc.refused.push(e),
        }
        let standing = claims_among(w, &ids);
        let mut activated = vec![];
        for failed in batcher_cut::io::activate_claimed_with(
            &mut |t, reason| {
                activated.push(t.to_string());
                reg.activate(now, t, reason)
            },
            &leg.batch,
            &standing,
        ) {
            lc.refused.push(format!("{}: {}", failed.0, failed.1));
        }
        if !activated.is_empty() {
            lc.cleared.push((now, activated));
        }
    }
    lc.end_round(&leg.batch, "LANDED");
    lc.lands.push(leg.members.clone());
    lc.round = None;
    json(&bl::Landed {
        staged: None,
        base_moved: None,
        release_refused: None,
    })
}

/// `queue round eject` for a gate-red member: it leaves the open round and goes back to its dwarf.
fn batcher_eject_gate_red(w: &World, input: &str) -> Result<String, String> {
    let leg: bl::Leg = parse_json(bl::EJECT_GATE_RED, input)?;
    let now = w.now();
    let mut lc = w.lc();
    let ids: Vec<&str> = leg.bead.split(',').filter(|s| !s.is_empty()).collect();
    match &mut lc.round {
        Some((batch, members)) if *batch == leg.batch => {
            members.retain(|(id, _)| !ids.iter().any(|i| i == id))
        }
        other => return Err(format!("eject {}: the open round is {other:?}", leg.batch)),
    }
    for id in ids {
        lc.gate_red.remove(id);
        lc.apply(now, id, bl::NAME, BeadEventKind::Deliver)?;
        lc.apply(
            now,
            id,
            bl::NAME,
            BeadEventKind::Returned {
                reason: lifecycle::reason::ReturnedReason::BatchEjectedRed,
            },
        )?;
    }
    Ok("{}".into())
}

fn batcher_abandon(w: &World) -> Result<String, String> {
    let mut lc = w.lc();
    if let Some((batch, _)) = lc.round.take() {
        lc.end_round(&batch, "ABANDONED");
    }
    Ok("{}".into())
}

/// `round withdraw` (`lc_withdraw`): a CERTIFIED member that kept conflicting is delivered and
/// returned (`batch-conflict`) to REWORK; a member in any other state is left alone.
fn batcher_withdraw(w: &World, input: &str) -> Result<String, String> {
    let leg: bl::Leg = parse_json(bl::WITHDRAW, input)?;
    let now = w.now();
    let mut lc = w.lc();
    if lc
        .rows
        .get(&leg.bead)
        .is_some_and(|r| r.state == BeadState::Certified)
    {
        lc.apply(now, &leg.bead, bl::NAME, BeadEventKind::Deliver)?;
        lc.apply(
            now,
            &leg.bead,
            bl::NAME,
            BeadEventKind::Returned {
                reason: lifecycle::reason::ReturnedReason::BatchConflict,
            },
        )?;
    }
    Ok("{}".into())
}

fn queue_step_observe(w: &World) -> Result<String, String> {
    let lc = w.lc();
    let local = qs::Repo {
        mode: "queue.local".into(),
        lc_ok: true,
        open_batch: None,
        base_sha: lc.main(),
        ..qs::Repo::default()
    };
    let mut repos = BTreeMap::from([(REPO.to_string(), local)]);
    for spec in w.script.repos.iter().filter(|r| r.lands == Lands::Forge) {
        let repo = qs::Repo {
            mode: "queue".into(),
            base_sha: BASE.into(),
            ..qs::Repo::default()
        };
        repos.insert(spec.name.clone(), repo);
    }
    json(&qs::Snapshot {
        repos,
        world_running: true,
        batches_on_store: true,
    })
}

/// What the forge says of each open forge batch's pull request: open and testing until it merges.
fn queue_step_forge_read(w: &World, input: &str) -> Result<String, String> {
    let ask: qs::ForgeAsk = parse_json(qs::FORGE_READ, input)?;
    let (lc, now) = (w.lc(), w.now());
    let mut answer = qs::ForgeAnswer::default();
    for (repo, reads) in &ask.repos {
        if !matches!(reads.batch, Some(qs::ForgePlan::Read(_))) {
            continue;
        }
        let open = lc
            .rounds_log
            .iter()
            .find(|r| r.forge && r.repo == *repo && !r.ended());
        if let Some(r) = open {
            let merged = now >= r.opened_ms + MERGE_MS;
            answer.repos.insert(
                repo.clone(),
                qs::RepoAnswer {
                    pr_state: Some(if merged { "MERGED" } else { "OPEN" }.into()),
                    status: Some(if merged { "green" } else { "pending" }.into()),
                    run: Some(qs::RunRead {
                        id: "1".into(),
                        started: Some(r.opened_ms / 1000),
                        last_activity: Some(now / 1000),
                        timeout_sec: 0,
                    }),
                    ..qs::RepoAnswer::default()
                },
            );
        }
    }
    json(&answer)
}

/// The leg that settles a merged batch: its members land when the unit ends well, and a unit that
/// ends badly leaves the batch as it was.
fn queue_step_settle(w: &World, input: &str) -> Result<String, String> {
    let step: qs::Step = parse_json(qs::RECONCILE, input)?;
    let exit = ending(w, qs::NAME, 0);
    {
        let mut lc = w.lc();
        let ok = exit == Exit::Code(0);
        lc.due.push((
            w.now() + SETTLE_MS,
            Due::Settled {
                round: step.batch.clone(),
                ok,
            },
        ));
    }
    w.units.script(qs::NAME, SETTLE_MS, exit);
    let spec = UnitSpec {
        task: qs::NAME.into(),
        key: step.unit,
        argv: vec!["queue".into(), "reconcile".into(), step.batch],
        env: vec![],
        cwd: None,
    };
    units::effect(
        &*w.units,
        UNIT_START,
        &json(&StartSpec {
            unit: spec,
            props: Default::default(),
        })?,
    )
}

/// A retained topic's publish delivered: the same message arriving again leaves the topic as it was.
fn told(w: &World, act: &str, said: String) -> Result<String, String> {
    let now = w.now();
    let mut lc = w.lc();
    if lc.told_acts.insert(act.to_string()) {
        lc.told.push((now, said));
    }
    Ok("{}".into())
}

fn queue_step_notify(w: &World, input: &str) -> Result<String, String> {
    let step: qs::Step = parse_json(qs::NOTIFY, input)?;
    told(
        w,
        &format!("notify {}", step.key),
        format!("notify {}", step.subject),
    )
}

fn queue_step_topics(w: &World, input: &str) -> Result<String, String> {
    told(w, &format!("topics {input}"), format!("topics {input}"))
}

// --- batcher.forge ------------------------------------------------------------------------------

/// Every forge repository's pool, from the pool the decider handed the observe.
fn batcher_forge_observe(w: &World, input: &str) -> Result<String, String> {
    let asked = parse_json::<bf::ObserveIn>(bf::OBSERVE, input)?;
    let mut repos = BTreeMap::new();
    for spec in w.script.repos.iter().filter(|r| r.lands == Lands::Forge) {
        let mut pool = handed_pool(&w.script, &spec.name, asked.pool.as_deref())?;
        for m in &mut pool {
            m.sifted_tip = Some(m.tip.clone());
        }
        repos.insert(
            spec.name.clone(),
            bf::Repo {
                branch_tips: pool.iter().map(|m| (m.id.clone(), m.tip.clone())).collect(),
                pool,
                base_sha: BASE.into(),
                base_confirmed: true,
                ..bf::Repo::default()
            },
        );
    }
    json(&bf::Snapshot {
        repos,
        now_ms: w.now(),
        ..Default::default()
    })
}

/// `batch_open`: the forge's batch for the round, opened as a pull request and recorded as the store
/// records it. One batch is open in a repository at a time.
fn batcher_forge_batch_open(w: &World, input: &str) -> Result<String, String> {
    let leg: bl::Leg = parse_json(bf::BATCH_OPEN, input)?;
    let now = w.now();
    let mut lc = w.lc();
    if lc
        .rounds_log
        .iter()
        .any(|r| r.forge && r.repo == leg.repo && !r.ended())
    {
        return Err(format!("a batch of {} is already open", leg.repo));
    }
    lc.forge_asked.push((
        leg.repo.clone(),
        leg.members.iter().map(|(id, _)| id.clone()).collect(),
    ));
    let n = lc.rounds_log.len() + 1;
    let (pr, head) = (200 + n as u64, main_after(n));
    lc.rounds_log.push(Round {
        id: format!("forge-{n}"),
        repo: leg.repo,
        members: leg.members,
        opened_ms: now,
        state: "OPEN",
        head: head.clone(),
        forge: true,
        pr: Some(pr),
    });
    json(&bf::Opened {
        pr: pr.to_string(),
        head,
        ..bf::Opened::default()
    })
}

// --- publish ------------------------------------------------------------------------------------

/// A `queue.local` repo that publishes by PR to a forge still at the base: its local main is
/// ahead (a fast-forward) once a round lands, and the forge's PR for a head is open, untested.
fn publish_observe(w: &World) -> Result<String, String> {
    let lc = w.lc();
    let head = lc.main();
    let rec = lc.published.last().map(|(pr, h)| pb::PublishRec {
        pr: *pr,
        head: h.clone(),
        branch: format!("publish/{}", &h[..12]),
        rerun: false,
        alarmed: false,
        ..Default::default()
    });
    let pr = match lc.prs.last() {
        Some(_) => pb::Pr::Open {
            ci: "pending".into(),
            behind: lc.prs.last().is_some_and(|(_, h)| *h != head),
            tries: 0,
            fail: String::new(),
        },
        None => pb::Pr::Gone,
    };
    let repo = pb::Repo {
        mode: "queue.local".into(),
        publish_mode: "pr".into(),
        unpublished: !w.script.publish,
        publish_rec: rec,
        pr,
        open_publish_prs: lc.prs.iter().map(|(n, _)| *n).collect(),
        forge_sha: Some(BASE.into()),
        head_sha: head,
        diverged: Some(false),
        ..pb::Repo::default()
    };
    json(&pb::Snapshot {
        repos: [(REPO.to_string(), repo)].into(),
        world_running: true,
    })
}

fn publish_push_branch(_: &World, input: &str) -> Result<String, String> {
    let p: pb::Pub = parse_json(pb::PUSH_BRANCH, input)?;
    json(&pb::Pub {
        branch: format!("publish/{}", &p.head[..12.min(p.head.len())]),
        ..p
    })
}

fn publish_pr_create(w: &World, input: &str) -> Result<String, String> {
    let p: pb::Pub = parse_json(pb::PR_CREATE, input)?;
    let mut lc = w.lc();
    let pr = 100 + lc.prs.len() as u64;
    lc.prs.push((pr, p.head));
    json(&pb::Created { pr })
}

/// A new PR's record: refused, as queue's `settle_publish` would refuse the record, unless the
/// act carries the PR, its branch, its head and the base its members are read from.
fn publish_record(w: &World, input: &str) -> Result<String, String> {
    let p: pb::Pub = parse_json(pb::RECORD, input)?;
    if p.record.is_empty()
        && (p.pr == 0 || p.branch.is_empty() || p.head.is_empty() || p.base.is_empty())
    {
        return Err(format!(
            "{}: a new publish record without its PR, branch, head or base: {p:?}",
            pb::RECORD
        ));
    }
    w.lc().published.push((p.pr, p.head));
    Ok("{}".into())
}

/// A double over the world: what [`run_with`]'s `extra` lays over the loop's own.
pub type WorldDouble = fn(&World, &str) -> Result<String, String>;

/// `d` with `name` answered by `f` over `w`.
pub fn on(d: Doubles, w: &Arc<World>, name: &str, f: WorldDouble) -> Doubles {
    let w = w.clone();
    d.double(name, move |input| f(&w, input))
}

/// The quiet world of the service: every effect a composed row declares or runs, shared ones
/// included, answers `{}`.
pub fn quiet_service() -> Doubles {
    quiet_composition(&spira_runtime::tasks::COMPOSITION)
}

fn quiet_composition(c: &Composition<Settings, Effects>) -> Doubles {
    sim::doubles::quiet_world(
        c.all()
            .flat_map(|t| t.effects.iter().copied())
            .chain(c.routes().keys().copied())
            .chain(runtime_watchers::checks::effects()),
    )
}

fn doubles(w: &Arc<World>) -> Doubles {
    let forks = w.proc.clone();
    let d = sim::units::with_units(quiet_service(), w.units.clone()).double("fork", move |_| {
        let spec = ProcSpec {
            prog: "planted".into(),
            args: vec![],
            stdin: vec![],
            deadline: std::time::Duration::from_secs(1),
        };
        forks.run(&spec).map(|_| String::new())
    });
    WORLD.iter().fold(d, |d, (name, f)| on(d, w, name, *f))
}

/// The effects this world answers over its own state, in place of their rows or programs.
const WORLD: &[(&str, WorldDouble)] = &[
    (sc::OBSERVE, |w, _| sentinel_observe(w)),
    (sc::UNIT_START, sentinel_unit_start),
    (sift::OBSERVE, |w, _| sift_observe(w)),
    (sift::RECORD_PASS, sift_record_pass),
    (sift::SEND_BACK, sift_send_back),
    (bl::OBSERVE, batcher_observe),
    (bl::ASSEMBLE, batcher_assemble),
    (bl::ROUND_OPEN, batcher_round_open),
    (bl::CORPUS, batcher_corpus),
    (bl::CERTIFY, batcher_certify),
    (bl::LC_CERTIFY, batcher_lc_certify),
    (bl::LAND, batcher_land),
    (bl::ABANDON, |w, _| batcher_abandon(w)),
    (bl::WITHDRAW, batcher_withdraw),
    (bl::EJECT_GATE_RED, batcher_eject_gate_red),
    (bf::OBSERVE, |w, input| batcher_forge_observe(w, input)),
    (bf::ASSEMBLE, batcher_assemble),
    (bf::BATCH_OPEN, batcher_forge_batch_open),
    (qs::OBSERVE, |w, _| queue_step_observe(w)),
    (qs::FORGE_READ, queue_step_forge_read),
    (qs::RECONCILE, queue_step_settle),
    (qs::NOTIFY, queue_step_notify),
    (qs::PR_TOPIC, queue_step_topics),
    // The world queues no gate job, so a bead sent back has none to withdraw.
    (gw::WITHDRAW, |_, _| Ok("{}".into())),
    (pb::OBSERVE, |w, _| publish_observe(w)),
    (pb::PUSH_BRANCH, publish_push_branch),
    (pb::PR_CREATE, publish_pr_create),
    (pb::RECORD, publish_record),
];

/// The doubles, each answer timed: one `exec.log` line per effect.
struct Timed {
    inner: Arc<Doubles>,
    clock: VirtualClock,
    log: Mutex<Vec<String>>,
}

impl EffectRunner for Timed {
    fn run(&self, key: &str, spec: &EffectSpec) -> Result<String, String> {
        let out = self.inner.run(key, spec);
        let line = format!(
            "=== t={} {} exit status: {}",
            self.clock.now_ms(),
            spec.name,
            i32::from(out.is_err())
        );
        self.log
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(line);
        out
    }
}

/// The complete fixture (`testlib/complete.toml`) under the harness home: the sim is a binary,
/// and the tree it was compiled in is not where it runs.
fn complete_fixture_text() -> Option<String> {
    let path = spira_config::resolve::locate_home_for_process()
        .ok()
        .map(|h| h.join("testlib/complete.toml"))?;
    std::fs::read_to_string(path).ok()
}

/// Pins the process config to the complete fixture when the process names none, so a task that
/// reads its config from the process registers as it does in the service.
fn pin_complete_fixture() {
    let mut env: BTreeMap<String, String> = std::env::vars().collect();
    if env
        .get(spira_config::process::TOML_ENV)
        .is_some_and(|t| !t.is_empty())
    {
        return;
    }
    if let Ok(home) = spira_config::resolve::locate_home_for_process() {
        env.insert(
            spira_config::process::TOML_ENV.into(),
            home.join("testlib/complete.toml").display().to_string(),
        );
        let _ = spira_config::process::config_with(&env);
    }
}

/// `key`'s value under `[spira]` in the complete fixture (`spira/testlib/complete.toml`).
fn complete_fixture(key: &str) -> Option<String> {
    let doc: toml::Value = spira_config::parse_foreign(&complete_fixture_text()?).ok()?;
    let v = doc
        .get("spira")?
        .get(spira_config::registry::field_of(key))?;
    Some(v.as_str().map_or_else(|| v.to_string(), str::to_string))
}

/// The settings the loop boots the service's task table with: no task is overridden and every declared task acts, so its effects
/// reach the doubles; the container cap is the host run ceiling; the store flag is off; Tailscale is on; a calendar key holds the
/// complete fixture's spec; `set` overrides, its last entry for a key winning; the ships-release key is true, no upgrade is switched on, every other key is 300, but for the bound of a task's own silence, which each edge's bound must exceed.
pub fn settings_with(set: &[(&str, &str)]) -> Result<Settings, String> {
    Settings::from_lookup(&|k| {
        if let Some((_, v)) = set.iter().rev().find(|(s, _)| *s == k) {
            return Ok(v.to_string());
        }
        Ok(match k {
            "SPIRA_TASK_MODE_OVERRIDES" => String::new(),
            "SPIRA_TRANSITIONS_TASK_BOUND" => "30".into(),
            "SPIRA_POOL_CAP_CONTAINER" => "2".into(),
            "SPIRA_LC_LIFECYCLE_ON_STORE" => "0".into(),
            "SPIRA_TAILSCALE" => "true".into(),
            "SPIRA_HOME_REPO_SHIPS_RELEASE" => "true".into(),
            "SPIRA_UPGRADES" => String::new(),
            k if k.ends_with("_CALENDAR") => complete_fixture(k)
                .ok_or_else(|| format!("{k} has no value in the complete fixture"))?,
            _ => "300".into(),
        })
    })
}

/// Why a claim listed `at_slot_free` did not come at the instant the claim before it ended its
/// session, or `None`.
fn slot_free_missed(
    listed: &[ClaimIs],
    claimed_at: &[u64],
    session_ends: &[Option<u64>],
) -> Option<String> {
    for (n, c) in listed.iter().enumerate().skip(1) {
        if !c.at_slot_free {
            continue;
        }
        let Some(freed) = session_ends[n - 1] else {
            return Some(format!(
                "{} was to be claimed as {}'s session ends, which had not ended",
                c.bead,
                listed[n - 1].bead
            ));
        };
        if claimed_at[n] != freed {
            return Some(format!(
                "{} was claimed at {} ms, not at {freed} ms when {}'s session freed the slot",
                c.bead,
                claimed_at[n],
                listed[n - 1].bead
            ));
        }
    }
    None
}

/// What one run left: the journal's trace, the store's history and rows, and what the doubles
/// saw.
pub struct Run {
    pub sagas: Vec<SagaFacts>,
    pub trace: Vec<(String, String, String, String, u64)>,
    pub history: Vec<(u64, String, String, String)>,
    pub refused: Vec<String>,
    pub outside: Vec<Outside>,
    pub rows: BTreeMap<String, LifecycleRow>,
    pub submitted: BTreeMap<String, Vec<String>>,
    pub claims: Vec<(String, lifecycle::bead::Stack)>,
    pub claimed_at: Vec<u64>,
    /// When each of [`Self::claims`] had its session end; `None` while it had not.
    pub session_ends: Vec<Option<u64>>,
    pub judged: Vec<(String, judge::Judgement)>,
    pub amendments: BTreeMap<String, Vec<Amendment>>,
    pub opened: Vec<Vec<(String, String)>>,
    pub lands: Vec<Vec<(String, String)>>,
    pub sifted: Vec<(String, String)>,
    pub prs: Vec<(u64, String)>,
    pub published: Vec<(u64, String)>,
    pub disabled: Vec<Disabled>,
    pub looks: Vec<(usize, Looked)>,
    pub reds: Vec<(u64, String, String)>,
    pub cleared: Vec<(u64, Vec<String>)>,
    pub hold_secs: i64,
    pub asked: Vec<String>,
    pub exec_log: Vec<String>,
    pub spawned: u64,
    pub wall: std::time::Duration,
    /// The forge batches asked for: the repository and the beads each was asked to hold.
    pub forge_asked: Vec<(String, Vec<String>)>,
    /// The declared facts the world could not answer.
    pub unanswered_facts: Vec<Unanswered>,
    /// The tasks no cause they declare began a turn for, each with why.
    pub idle: Vec<String>,
    /// The declared topics the world publishes nothing on, each given one empty message at start.
    pub unpublished: Vec<String>,
    /// The kinds of cause each task's turns began from.
    pub turns: BTreeMap<String, std::collections::BTreeSet<runtime::firings::CauseKind>>,
    /// The requests a hosted program answered with no default of its own, each with the tasks that ask it.
    pub undeclared: Vec<String>,
    /// The facts a turn was given and could not read.
    pub unread: Vec<decider::Unread>,
    /// Every round and forge batch the store holds, in the order they were opened.
    pub rounds: Vec<Round>,
    /// The notices delivered, with when.
    pub told: Vec<(u64, String)>,
    /// The beads a settled forge batch landed, with when.
    pub forge_landed: Vec<(u64, String)>,
    /// Every failure the weather brought, with when and on what.
    pub failures: Vec<(u64, Failure, String)>,
    /// The promises Spira made that the run broke.
    pub broken: Vec<crate::promises::Broken>,
}

/// What goes wrong in a run of `script` under `seed`: its scripted failures, and chance when it asks.
fn weather_of(seed: u64, script: &Script) -> Result<Weather, String> {
    let mut weather = if script.chance {
        let services = ["batcher", "queue", "store", "publish"];
        let over = script.until.saturating_sub(QUIET_MS);
        Weather::from_seed(seed, over, &services)
    } else {
        Weather::calm()
    };
    for f in &script.fails {
        weather = weather.with_moment(f.moment()?);
    }
    Ok(weather)
}

/// The settings [`run_with`] boots the service with: the loop's batcher wall, then the script's own.
pub fn settings_for(script: &Script) -> Result<Settings, String> {
    let mut set = vec![("SPIRA_BATCHER_WALL_SECS", "3600")];
    set.extend(
        script
            .settings
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str())),
    );
    settings_with(&set)
}

/// The store's revision as the scheduler's in-process copy would hold it: one for each move of any row.
struct StoreRev(Arc<World>);

impl runtime::changes::Changes for StoreRev {
    fn rev(&self) -> Option<u64> {
        let lc = self.0.lc();
        let moved = lc
            .rows
            .values()
            .map(|r| r.version as usize + 1)
            .sum::<usize>()
            + lc.history.len();
        Some(moved as u64)
    }
}

/// One run of `script` under `seed` on the loop's doubles.
pub fn run(seed: u64, script: Script) -> Result<Run, String> {
    run_with(seed, script, |d, _| d)
}

/// Submits what the table holds and settles it at the instant it was published, until the world
/// says nothing more. Answers how many messages went.
fn deliver(driver: &mut VirtualDriver, world: &World, sent: &mut u64) -> Result<u64, String> {
    let before = *sent;
    loop {
        driver
            .step(world.now())
            .map_err(|e| format!("the loop: {e:?}"))?;
        let due = world.lc().messages.drain();
        if due.is_empty() {
            return Ok(*sent - before);
        }
        for d in due {
            world.lc().hear(&d);
            if d.to.is_empty() {
                continue;
            }
            let times = 1 + usize::from(world.weather.twice(&d.topic, world.now()));
            for _ in 0..times {
                *sent += 1;
                let change = runtime::TopicChanged {
                    topic: d.topic.clone(),
                    payload: d.payload.clone(),
                };
                runtime::Executor::submit(
                    driver.engine_mut(),
                    &format!("published/{sent}"),
                    runtime::TOPIC_STREAM,
                    change.kind(),
                )
                .map_err(|e| format!("a published message: {e:?}"))?;
            }
        }
    }
}

/// The effects a shipped program runs that this world answers itself: its units and its own.
fn world_answered() -> Vec<&'static str> {
    units::EFFECTS
        .iter()
        .copied()
        .chain(WORLD.iter().map(|(name, _)| *name))
        .collect()
}

fn shipped_programs() -> Result<sim::programs::ShippedPrograms, String> {
    let starts = [
        std::env::var_os("CARGO_MANIFEST_DIR").map(std::path::PathBuf::from),
        std::env::current_exe().ok(),
    ];
    let mut why = String::new();
    for start in starts.iter().flatten() {
        match sim::programs::ShippedPrograms::above(start) {
            Ok(found) => return Ok(found),
            Err(e) => why = e,
        }
    }
    Err(why)
}

/// The repositories of the scenario as the registry lists them: the home repository, which lands by
/// local rounds, and each one the scenario declares.
fn scenario_registry(script: &Script) -> spira_config::repos::Registry {
    let mut map = format!("{REPO}|sim/repo/{REPO}|queue.local\n");
    for r in &script.repos {
        let land = match r.lands {
            Lands::Local => "queue.local",
            Lands::Forge => "queue.forge",
        };
        map.push_str(&format!("{}|sim/repo/{}|{land}\n", r.name, r.name));
    }
    let env = BTreeMap::from([("SPIRA_HOME_REPO".to_string(), REPO.to_string())]);
    spira_config::repos::Registry::new(Some(&map), &env, std::path::Path::new("sim/home"))
}

/// A task the scenario adds to the service's own: its registration, and the event on its stream
/// that gives it a first turn.
pub struct Fixture {
    pub reg: runtime::Registration,
    pub stream: String,
    pub tick: runtime::EventKind,
}

/// One run, with `extra` laying the scenario's own doubles over the loop's.
pub fn run_with(
    seed: u64,
    script: Script,
    extra: impl FnOnce(Doubles, &Arc<World>) -> Doubles,
) -> Result<Run, String> {
    run_with_fixtures(seed, script, vec![], extra)
}

/// [`run_with`] with `fixtures` registered beside the service's tasks.
pub fn run_with_fixtures(
    seed: u64,
    script: Script,
    fixtures: Vec<Fixture>,
    extra: impl FnOnce(Doubles, &Arc<World>) -> Doubles,
) -> Result<Run, String> {
    let began = std::time::Instant::now();
    let _registry = task_kernel::topics::scoped_registry(scenario_registry(&script));
    let until = script.until;
    let clock = VirtualClock::new(0);
    let weather = Arc::new(weather_of(seed, &script)?);
    let c: Arc<dyn Clock> = Arc::new(clock.clone());
    let units = Arc::new(ScriptedUnits::new(Arc::new(clock.clone())));
    let mut lc = Lc {
        messages: Table::new(seed),
        seed,
        answer_asks_after: script.answer_asks_after,
        ..Lc::default()
    };
    for b in &script.beads {
        lc.due.push((b.at, Due::File(b.id.clone())));
    }
    for v in &script.verdicts {
        lc.due.push((
            v.at,
            Due::Verdict {
                bead: v.bead.clone(),
                verdict: v.verdict,
            },
        ));
    }
    for (i, l) in script.looks.iter().enumerate() {
        lc.due.push((l.at, Due::Look(i)));
    }
    for b in &script.biases {
        lc.due.push((b.at, Due::Bias(b.rules.clone())));
    }
    for a in &script.answers {
        lc.due.push((a.at, Due::Answer(a.bead.clone())));
    }
    for a in &script.amendments {
        let due = Due::Amend {
            bead: a.bead.clone(),
            id: a.id.clone(),
            text: a.text.clone(),
        };
        lc.due.push((a.at, due));
    }
    if !script.flips.is_empty() || !script.looks.is_empty() || !script.lifts.is_empty() {
        let hold = script
            .settings
            .get(test_registry::cli::HOLD_KEY)
            .cloned()
            .unwrap_or_else(|| registryworld::DEFAULT_HOLD_SECS.to_string());
        let reg = Arc::new(Registry::new(&hold)?);
        for l in &script.lifts {
            reg.disable(
                0,
                &l.test,
                &l.owner,
                "the owner's flip, disabled until its fix lands",
            )?;
        }
        lc.reg = Some(reg);
    }
    pin_complete_fixture();
    let settings = settings_for(&script)?;
    let world = Arc::new(World {
        clock: clock.clone(),
        units: units.clone(),
        lc: Mutex::new(lc),
        script,
        proc: CountingProc::refusing(),
        weather: weather.clone(),
        pass_scopes: Mutex::default(),
    });
    let inner = Arc::new(extra(doubles(&world), &world).under(weather.clone(), clock.clone()));
    let runner = Arc::new(Timed {
        inner: inner.clone(),
        clock: clock.clone(),
        log: Mutex::new(vec![]),
    });
    let journal: Arc<dyn Journal> = MemJournal::new();
    let facts = Arc::new(WorldFacts::new(world.clone(), journal.clone()));
    let mut regs = registrations(&settings);
    let mut boots: BTreeMap<String, (String, runtime::EventKind)> = tasks::all()
        .map(|t| {
            let (_, stream, kind) = (t.boot)();
            (t.name.to_string(), (stream.to_string(), kind))
        })
        .collect();
    let fixture_names: Vec<String> = fixtures.iter().map(|f| f.reg.name.clone()).collect();
    boots.extend(
        fixtures
            .iter()
            .map(|f| (f.reg.name.clone(), (f.stream.clone(), f.tick.clone()))),
    );
    regs.extend(fixtures.into_iter().map(|f| f.reg));
    let tasks = Declared::of(&regs);
    let unpublished = causes::unpublished(&tasks);
    {
        // Not `lc()`: that settles what is due, and nobody would yet be there to hear it.
        let mut lc = world.lc.lock().unwrap_or_else(|e| e.into_inner());
        for t in &tasks {
            lc.messages.subscribe(&t.name, &t.wake.topics);
        }
        for topic in &unpublished {
            lc.messages.publish("unpublished", topic, "{}", false);
        }
    }
    let audited: Vec<Declared> = tasks
        .iter()
        .filter(|t| fixture_names.is_empty() || fixture_names.contains(&t.name))
        .cloned()
        .collect();
    let sink = runtime::wide::MemSink::new();
    let files: Vec<String> = tasks
        .iter()
        .flat_map(|t| t.wake.files.iter())
        .map(|f| f.to_string_lossy().into_owned())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let programs = Arc::new(shipped_programs()?.without(&world_answered()));
    let boot = |regs: Vec<runtime::Registration>| -> Result<VirtualDriver, String> {
        let mut engine = Engine::open(journal.clone(), c.clone(), regs, seed)
            .map_err(|e| format!("the service's registrations: {e:?}"))?
            .with_sweep(MIN, Arc::new(StoreRev(world.clone())))
            .with_sink(sink.clone())
            .with_facts(facts.clone());
        let rev = runtime::changes::Changes::rev(&StoreRev(world.clone())).unwrap_or(0);
        spira_runtime::start_causes(&mut engine, &settings, rev);
        for (name, (stream, kind)) in boots.iter().filter(|(n, _)| fixture_names.contains(n)) {
            engine.declare(name, stream, kind.clone());
        }
        for t in tasks
            .iter()
            .filter(|t| t.kinds().is_empty() && t.refused.is_none())
        {
            if let Some((stream, kind)) = boots.get(&t.name) {
                engine.start(stream, kind.clone());
            }
        }
        for (id, stream, kind) in causes::deliveries(&tasks, REPO) {
            runtime::Executor::submit(&mut engine, &id, &stream, kind)
                .map_err(|e| format!("a declared cause: {e:?}"))?;
        }
        let mut sources = Sources::default();
        sources
            .register(Box::new(spira_runtime::scripted_unit_ran(
                units.clone(),
                c.clone(),
            )))
            .map_err(|e| format!("the unit.ran source: {e:?}"))?;
        VirtualDriver::new(
            engine,
            clock.clone(),
            runner.clone() as Arc<dyn EffectRunner>,
        )
        .with_programs(programs.clone())
        .with_sources(sources)
        .map_err(|e| format!("the driver: {e:?}"))
    };
    let mut driver = boot(regs)?;
    let watch = decider::watch_unread();
    let rev = StoreRev(world.clone());
    use runtime::changes::Changes as _;
    let mut seen = (0, rev.rev());
    let mut sent = 0;
    let mut restarts: Vec<u64> = if fixture_names.is_empty() {
        weather
            .restarts()
            .into_iter()
            .filter(|t| *t < until)
            .collect()
    } else {
        vec![]
    };
    restarts.reverse();
    deliver(&mut driver, &world, &mut sent)?;
    loop {
        let step_limit = world
            .lc()
            .next_step()
            .map_or(until, |at| at.max(world.now() + 1).min(until));
        let limit = restarts.last().map_or(step_limit, |at| step_limit.min(*at));
        let more = driver.step(limit).map_err(|e| format!("the loop: {e:?}"))?;
        world.stop_ended_sessions();
        let moved = rev.rev();
        if moved != seen.1 {
            seen = (seen.0 + 1, moved);
            let sub = runtime::FileChanged {
                seq: seen.0,
                paths: files.clone(),
                ..Default::default()
            }
            .submit();
            runtime::Executor::submit(driver.engine_mut(), &sub.id, &sub.stream, sub.kind)
                .map_err(|e| format!("the files' change: {e:?}"))?;
        }
        let delivered = deliver(&mut driver, &world, &mut sent)?;
        let late = inner.take_late(world.now());
        for (key, answer) in &late {
            runtime::Executor::complete(
                driver.engine_mut(),
                key,
                runtime::Outcome::Succeeded(answer.clone()),
            )
            .map_err(|e| format!("a late answer: {e:?}"))?;
        }
        if more || delivered != 0 || !late.is_empty() {
            continue;
        }
        match restarts.pop() {
            Some(at) if world.now() >= at => {
                weather.restarted(at);
                driver = boot(registrations(&settings))?;
                deliver(&mut driver, &world, &mut sent)?;
            }
            Some(at) => restarts.push(at),
            None => {
                let held = inner.take_late(u64::MAX);
                if held.is_empty() && world.now() >= until {
                    break;
                }
                for (key, answer) in held {
                    runtime::Executor::complete(
                        driver.engine_mut(),
                        &key,
                        runtime::Outcome::Succeeded(answer),
                    )
                    .map_err(|e| format!("a late answer: {e:?}"))?;
                }
            }
        }
    }
    let snapshot = |unread: Vec<decider::Unread>| {
        let lc = world.lc();
        Run {
            trace: runtime::conformance::trace(&*journal),
            history: lc.history.clone(),
            refused: lc.refused.clone(),
            outside: lc.outside.clone(),
            rows: lc.rows.clone(),
            submitted: lc.submitted.clone(),
            claims: lc.claims.clone(),
            claimed_at: lc.claimed_at.clone(),
            session_ends: lc
                .claimed_by
                .iter()
                .map(|u| lc.dwarves.get(u).copied().filter(|e| *e != u64::MAX))
                .collect(),
            judged: lc.judged.clone(),
            sagas: lc.sagas.clone(),
            amendments: lc.amendments.clone(),
            opened: lc.opened.clone(),
            lands: lc.lands.clone(),
            sifted: lc.sifted.clone(),
            prs: lc.prs.clone(),
            published: lc.published.clone(),
            disabled: lc.disabled.clone(),
            looks: lc.looks.clone(),
            reds: lc.reds.clone(),
            cleared: lc.cleared.clone(),
            hold_secs: world
                .script
                .settings
                .get(test_registry::cli::HOLD_KEY)
                .and_then(|v| v.parse().ok())
                .unwrap_or(registryworld::DEFAULT_HOLD_SECS),
            asked: inner.asked(),
            exec_log: runner.log.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            spawned: world.proc.spawned(),
            wall: began.elapsed(),
            forge_asked: lc.forge_asked.clone(),
            rounds: lc.rounds_log.clone(),
            told: lc.told.clone(),
            forge_landed: lc.forge_landed.clone(),
            failures: weather.seen(),
            unanswered_facts: facts.unanswered(),
            idle: causes::idle(&audited, &causes::turns(&sink)),
            turns: causes::turns(&sink),
            unpublished: unpublished.clone(),
            undeclared: causes::named_requests(&tasks, &programs.undeclared()),
            broken: crate::promises::check(&lc, &world.script),
            unread: unread
                .into_iter()
                .map(|u| decider::Unread {
                    turn: boots
                        .iter()
                        .find(|(_, (stream, _))| *stream == u.turn)
                        .map_or(u.turn.clone(), |(task, _)| task.clone()),
                    ..u
                })
                .collect(),
        }
    };
    let run = snapshot(vec![]);
    let wait = causes::timed_wait_ms(&audited, &causes::turns(&sink));
    if wait == 0 {
        return Ok(Run {
            unread: watch.take(),
            ..run
        });
    }
    let horizon = until + wait + MIN;
    loop {
        let more = driver
            .step(horizon)
            .map_err(|e| format!("the wait for a timed cause: {e:?}"))?;
        if deliver(&mut driver, &world, &mut sent)? == 0 && !more {
            break;
        }
    }
    let after = snapshot(watch.take());
    Ok(Run {
        trace: after.trace,
        exec_log: after.exec_log,
        spawned: after.spawned,
        wall: after.wall,
        unanswered_facts: after.unanswered_facts,
        idle: after.idle,
        turns: after.turns,
        undeclared: after.undeclared,
        unread: after.unread,
        broken: after.broken,
        ..run
    })
}

impl Run {
    /// Why the first session of `bead` is not of `class`, or a saga of it breaks the contract.
    fn class_missed(&self, bead: &str, class: &str, drawn_from: &[String]) -> Option<String> {
        if drawn_from.is_empty() || drawn_from.iter().any(|s| !s.contains('/')) {
            return Some(format!(
                "{bead}: the class names no sessions as job/attempt"
            ));
        }
        if let Some(b) = self
            .sagas
            .iter()
            .filter(|f| f.bead == bead)
            .find_map(|f| f.breaches.first())
        {
            return Some(format!("{bead}: a saga breaks the contract: {b}"));
        }
        let first = self
            .sagas
            .iter()
            .find(|f| f.bead == bead && f.session == 1)?;
        let row = self.rows.get(bead)?;
        let state = row.state.as_str();
        let reason = row.reason.clone().unwrap_or_default();
        let got = dwarf::lake_classes::Session {
            job: bead.into(),
            attempt: "attempt-1".into(),
            tool: CLASSED_TOOL.into(),
            moves: first.moves.clone(),
            ending: first.ending.clone(),
            job_outcome: dwarf::lake_classes::job_outcome(state, &reason),
        };
        (got.class_name() != class).then(|| {
            format!(
                "{bead}: its first session is class {} (shape {:?}, ending {}, job {}), not {class}",
                got.class_name(),
                got.shape().join(" "),
                got.ending,
                got.job_outcome
            )
        })
    }
    /// `bead`'s lifecycle, as the store recorded it.
    pub fn lifecycle_of(&self, bead: &str) -> Vec<String> {
        self.history
            .iter()
            .filter(|(_, id, _, _)| id == bead)
            .map(|(_, _, _, to)| to.clone())
            .collect()
    }

    pub fn landed_at(&self, bead: &str) -> Option<u64> {
        self.history
            .iter()
            .find(|(_, id, _, to)| id == bead && to == "LANDED")
            .map(|(at, ..)| *at)
    }

    /// Effects some task asked for that no double answers.
    pub fn unanswered(&self) -> Vec<String> {
        self.trace
            .iter()
            .filter(|e| e.2 == runtime::EFFECT_FAILED && e.3.contains("no runner for effect"))
            .map(|e| e.3.clone())
            .collect()
    }

    /// The store's history, its refusals and the loop's own streams, for a failure message.
    pub fn dump(&self) -> String {
        let streams = [sc::STREAM, sift::STREAM, bl::STREAM, pb::STREAM];
        let interesting: Vec<String> = self
            .trace
            .iter()
            .filter(|e| streams.contains(&e.1.as_str()) && e.2 != "effect.succeeded")
            .map(|e| {
                format!(
                    "{:>8} {} {} {}",
                    e.4,
                    e.1,
                    e.2,
                    e.3.chars().take(160).collect::<String>()
                )
            })
            .collect();
        format!("history {:?}\nrefused {:?}\noutside {:?}\nopened {:?}\nlands {:?}\nsifted {:?}\nprs {:?}\n{}", self.history, self.refused, self.outside, self.opened, self.lands, self.sifted, self.prs, interesting.join("\n"))
    }

    /// Why the registry's walk missed what `script` expects of it, or `None`.
    /// Why the claims the loop made are not the ones the scenario lists, in order.
    fn claims_missed(&self, script: &Script) -> Option<String> {
        if script.claims.is_empty() {
            return None;
        }
        let made: Vec<&str> = self.claims.iter().map(|(b, _)| b.as_str()).collect();
        let listed: Vec<&str> = script.claims.iter().map(|c| c.bead.as_str()).collect();
        if made != listed {
            return Some(format!(
                "the loop claimed {made:?}, the scenario lists {listed:?}"
            ));
        }
        slot_free_missed(&script.claims, &self.claimed_at, &self.session_ends)
    }

    fn expects_missed(&self, script: &Script) -> Option<String> {
        for e in &script.expects {
            let bead = &e.bead;
            if let Some(text) = &e.refusal {
                if !self.refused.iter().any(|r| r.contains(text.as_str())) {
                    return Some(format!(
                        "{bead}: no refusal holds {text:?}: {:?}; the moves of {bead}: {:?}, of its neighbours: {:?}",
                        self.refused,
                        self.lifecycle_of(bead),
                        self.history
                            .iter()
                            .filter(|(_, id, _, _)| id != bead)
                            .map(|(at, id, _, to)| format!("{id}@{at} {to}"))
                            .collect::<Vec<_>>()
                    ));
                }
            }
            if let Some(note) = &e.note {
                let notes: Vec<String> = self
                    .judged
                    .iter()
                    .filter(|(b, _)| b == bead)
                    .map(|(_, j)| format!("{:?}", j.disposition.note))
                    .collect();
                if !notes.contains(note) {
                    return Some(format!("{bead}: no session was judged {note}: {notes:?}"));
                }
            }
            if let Some(n) = e.sessions {
                let got = self
                    .claims
                    .iter()
                    .zip(&self.claimed_at)
                    .filter(|((b, _), at)| b == bead && e.by.is_none_or(|by| **at <= by))
                    .count();
                if got != n {
                    return Some(format!("{bead}: {got} sessions claimed it, not {n}"));
                }
            }
            if let Some(t) = e.reclaimed_after {
                let later = self
                    .claims
                    .iter()
                    .zip(&self.claimed_at)
                    .any(|((b, _), at)| b == bead && *at > t);
                if !later {
                    return Some(format!("{bead}: no session claimed it after {t}"));
                }
            }
            if let Some(want) = &e.unacked {
                let got: Vec<String> = self
                    .amendments
                    .get(bead)
                    .map(|a| {
                        a.iter()
                            .filter(|a| !a.acked)
                            .map(|a| a.id.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                if &got != want {
                    return Some(format!(
                        "{bead}: unacknowledged amendments {got:?}, not {want:?}"
                    ));
                }
            }
            if let Some(class) = &e.class {
                if let Some(why) = self.class_missed(bead, class, &e.drawn_from) {
                    return Some(why);
                }
            }
            if let Some(hold) = &e.hold {
                let held: Vec<&str> = self
                    .rows
                    .get(bead)
                    .map(|r| r.holds.iter().map(|k| k.as_str()).collect())
                    .unwrap_or_default();
                let ok = if hold == "none" {
                    held.is_empty()
                } else {
                    held.contains(&hold.as_str())
                };
                if !ok {
                    return Some(format!("{bead}: holds {held:?}, expected {hold}"));
                }
            }
        }
        None
    }

    fn registry_missed(&self, script: &Script) -> Option<String> {
        for f in &script.flips {
            if !self
                .disabled
                .iter()
                .any(|d| d.test == f.test && d.bead == f.follow_on)
            {
                return Some(format!(
                    "flip {} was never disabled with follow-on {}: disabled {:?}, reds {:?}",
                    f.test, f.follow_on, self.disabled, self.reds
                ));
            }
            if let Some(after) = f.blocks_again_after {
                if !self
                    .reds
                    .iter()
                    .any(|(at, _, t)| *t == f.test && *at >= after)
                {
                    return Some(format!(
                        "{} did not block a round again after {after} ms: reds {:?}",
                        f.test, self.reds
                    ));
                }
            }
        }
        if let Some(d) = self
            .disabled
            .iter()
            .find(|d| d.until - d.since != self.hold_secs)
        {
            return Some(format!(
                "{} was disabled for {} s, not the registry's hold of {} s",
                d.test,
                d.until - d.since,
                self.hold_secs
            ));
        }
        for (i, look) in script.looks.iter().enumerate() {
            let Some((_, got)) = self.looks.iter().find(|(n, _)| *n == i) else {
                return Some(format!("the look at {} ms was never taken", look.at));
            };
            let mut want: Vec<(String, String)> = look
                .rows
                .iter()
                .map(|r| (r.test.clone(), r.bead.clone()))
                .collect();
            let mut shown: Vec<(String, String)> = got
                .held
                .iter()
                .map(|(t, b, _)| (t.clone(), b.clone()))
                .collect();
            want.sort();
            shown.sort();
            if want != shown {
                return Some(format!(
                    "the registry at {} ms held {shown:?}, not {want:?}",
                    look.at
                ));
            }
        }
        None
    }

    /// Why this run missed `script`'s goal and publish expectation, or `None` when it met both.
    pub fn missed(&self, script: &Script) -> Option<String> {
        if self.spawned != 0 {
            return Some(format!(
                "{} process(es) spawned: every effect must be a double",
                self.spawned
            ));
        }
        if let Some(e) = self.unanswered().first() {
            return Some(format!("an effect had no double: {e}"));
        }
        if !self.unanswered_facts.is_empty() {
            let mut each: Vec<String> = self
                .unanswered_facts
                .iter()
                .map(|u| {
                    format!(
                        "{}: the fact {} is not answered by the world: {}",
                        u.task, u.fact, u.why
                    )
                })
                .collect();
            each.sort();
            each.dedup();
            return Some(each.join("\n"));
        }
        if !self.undeclared.is_empty() {
            return Some(format!(
                "a hosted program answered a request with no default of its own:\n{}",
                self.undeclared.join("\n")
            ));
        }
        if !self.unread.is_empty() {
            let mut each: Vec<String> = self
                .unread
                .iter()
                .map(|u| format!("{} could not read {}: {}", u.turn, u.fact, u.why))
                .collect();
            each.sort();
            each.dedup();
            return Some(format!(
                "a turn could not read its answer:\n{}",
                each.join("\n")
            ));
        }
        if !self.idle.is_empty() {
            return Some(format!(
                "no cause a task declares began a turn for:\n{}",
                self.idle.join("\n")
            ));
        }
        if script.until >= QUIET_MS {
            if let Some(why) =
                crate::afterwards::broken(self, script, script.chance || !script.fails.is_empty())
            {
                let seen: Vec<String> = self
                    .failures
                    .iter()
                    .map(|(at, f, on)| format!("{at} ms {} {on}", f.name()))
                    .collect();
                return Some(format!("{why}\nfailures that happened: {seen:?}"));
            }
        }
        if let Some(g) = &script.goal {
            let (bead, state) = crate::rundir::parse_bead_state(g).ok()?;
            let at = self.rows.get(&bead).map(|r| r.state.as_str().to_string());
            if at.as_deref() != Some(state.as_str()) {
                return Some(format!("goal {g} unmet: {bead} is {at:?}"));
            }
        }
        if let Some(b) = self.broken.first() {
            return Some(b.to_string());
        }
        if let Some(why) = self.claims_missed(script) {
            return Some(why);
        }
        if let Some(why) = self.expects_missed(script) {
            return Some(why);
        }
        if let Some(why) = self.registry_missed(script) {
            return Some(why);
        }
        for r in script.repos.iter().filter(|r| r.expects_batch) {
            let mut want: Vec<&str> = script
                .beads
                .iter()
                .filter(|b| b.repo == r.name)
                .map(|b| b.id.as_str())
                .collect();
            want.sort_unstable();
            let asked = self.forge_asked.iter().any(|(repo, members)| {
                let mut got: Vec<&str> = members.iter().map(String::as_str).collect();
                got.sort_unstable();
                *repo == r.name && got == want
            });
            if !asked {
                return Some(format!(
                    "no batch was asked for {} holding {want:?}: asked {:?}",
                    r.name, self.forge_asked
                ));
            }
        }
        if script.publish {
            let head = main_after(self.lands.len());
            if self.lands.is_empty() || !self.published.iter().any(|(_, h)| *h == head) {
                return Some(format!("no publish PR opened at the last landing's head {head}: prs {:?}, records {:?}", self.prs, self.published));
            }
        }
        None
    }
}

#[cfg(test)]
mod complete_fixture_home_tests {
    use super::*;

    #[test_id(t36nfbl)]
    #[test]
    fn the_complete_fixture_is_read_from_spira_home_and_absent_without_one() {
        let h = testkit::TempDir::new("complete-home");
        std::fs::create_dir_all(h.path().join("testlib")).unwrap();
        std::fs::write(h.path().join("testlib/complete.toml"), "marker").unwrap();
        let home = h.path().to_str().unwrap();
        {
            let _env = testkit::env(&[("SPIRA_HOME", Some(home))]);
            assert_eq!(complete_fixture_text().as_deref(), Some("marker"));
        }
        let _env = testkit::env(&[("SPIRA_HOME", None), ("SPIRA_RELEASE", None)]);
        assert_eq!(complete_fixture_text(), None);
    }
}

#[cfg(test)]
mod quiet_service_tests {
    use super::*;
    use runtime::{EffectSpec, EventKind};
    use task_kernel::{wake, Reads, Task};

    const ROW_EFFECT: &str = "fixture.row.effect";
    const ROUTE_ONLY: &str = "fixture.route.only";
    const SHARED: &str = "fixture.shared";

    fn run_runner(_: &Effects, _: &str, _: &EffectSpec) -> Result<String, String> {
        Ok(String::new())
    }

    static ROWS: &[Task<Settings, Effects>] = &[Task {
        name: "fixture",
        reads: Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: || {
            (
                "fixture",
                "fixture.stream",
                EventKind::new("fixture.tick", ""),
            )
        },
        cadence_ms: |_| 5,
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        wake: wake::keep,
        effects: &[ROW_EFFECT],
        runners: &[(ROUTE_ONLY, run_runner)],
        keys: &[],
        build: |_| panic!("not built"),
    }];
    static SHARED_ROUTES: &[(&str, task_kernel::Runner<Effects>)] = &[(SHARED, run_runner)];

    fn ask(d: &Doubles, name: &str) -> Result<String, String> {
        runtime::host::EffectRunner::run(
            d,
            "k",
            &EffectSpec {
                name: name.into(),
                input: String::new(),
                deadline_ms: 0,
                key: "k".into(),
            },
        )
    }

    #[test_id(thcz3vc)]
    #[test]
    fn a_composed_fixture_rows_effects_and_shared_routes_answer_empty_and_any_other_name_is_refused(
    ) {
        let c: Composition<Settings, Effects> = Composition {
            rows: ROWS,
            shared: SHARED_ROUTES,
            signal_effects: &[],
            classes: &[],
            shared_classes: &[],
            declared: &[],
            extra_forge_kinds: |_| Default::default(),
            unit_ran: "unit.ran",
            repin_hold: |_, _| None,
            routes: Default::default(),
        };
        let d = quiet_composition(&c);
        for name in [ROW_EFFECT, ROUTE_ONLY, SHARED] {
            assert_eq!(ask(&d, name), Ok("{}".into()), "{name}");
        }
        assert_eq!(
            ask(&d, "in.no.row"),
            Err("no runner for effect in.no.row".into())
        );
    }

    #[test_id(tk61q3k)]
    #[test]
    fn the_service_quiet_world_answers_every_effect_its_composed_rows_declare_or_route() {
        let d = quiet_service();
        let c = &spira_runtime::tasks::COMPOSITION;
        let names: Vec<&str> = c
            .all()
            .flat_map(|t| t.effects.iter().copied())
            .chain(c.routes().keys().copied())
            .collect();
        assert!(names.contains(&"watch.publish") && names.contains(&"unit.start_installed"));
        for name in names {
            assert_eq!(ask(&d, name), Ok("{}".into()), "{name}");
        }
        assert_eq!(
            ask(&d, "in.no.row"),
            Err("no runner for effect in.no.row".into())
        );
    }
}

#[cfg(test)]
mod scenario_repos_tests {
    use super::*;

    const TWO: &str = "driver = \"loop\"\nuntil = 1000\n[[repo]]\nname = \"far\"\nlands = \"forge\"\nexpects_batch = true\n[[bead]]\nid = \"sp-far\"\nrepo = \"far\"\ncertified = true\n";

    #[test_id(tgbn1mv)]
    #[test]
    fn the_registry_a_task_sees_lists_the_scenario_repositories_by_how_they_land_and_reads_no_process_config(
    ) {
        let _env = testkit::env(&[
            ("SPIRA_TOML", None),
            ("SPIRA_HOME", None),
            ("SPIRA_RELEASE", None),
        ]);
        let reg = scenario_registry(&parse(TWO).expect("a scenario"));
        assert_eq!(reg.all(), [REPO, "far"]);
        assert_eq!(
            (reg.land(REPO), reg.land("far")),
            ("queue.local".to_string(), "queue".to_string())
        );
    }

    #[test_id(tfalnsu)]
    #[test]
    fn a_bead_in_a_repository_the_scenario_does_not_declare_or_a_batch_expected_of_a_local_one_is_refused(
    ) {
        let undeclared = TWO.replace("repo = \"far\"\ncertified", "repo = \"other\"\ncertified");
        let why = parse(&undeclared).expect_err("undeclared");
        assert!(why.contains("sp-far") && why.contains("other"), "{why}");
        let local = TWO.replace("lands = \"forge\"", "lands = \"local\"");
        let why = parse(&local).expect_err("local");
        assert!(why.contains("expects a batch"), "{why}");
    }
}

#[cfg(test)]
mod handed_pool_tests {
    use super::*;

    fn script() -> Script {
        parse("driver = \"loop\"\nuntil = 1000\n[[bead]]\nid = \"sp-a\"\npriority = 0\n")
            .expect("a scenario")
    }

    #[test_id(t2zjgv8)]
    #[test]
    fn the_pool_is_built_from_the_rows_the_decider_handed_and_a_missing_pool_is_refused() {
        let handed = r#"[{"bead_id":"sp-a","state":"CERTIFIED","version":"3","tip":"t1","sifted_tip":"t1","repo":"spira"},
            {"bead_id":"sp-z","state":"SUBMITTED","version":"1","tip":"t2","sifted_tip":null,"repo":"spira"},
            {"bead_id":"sp-o","state":"CERTIFIED","version":"1","tip":"t3","sifted_tip":"t3","repo":"elsewhere"}]"#;
        let pool = handed_pool(&script(), REPO, Some(handed)).expect("a pool");
        let seen: Vec<_> = pool
            .iter()
            .map(|m| {
                (
                    m.id.as_str(),
                    m.state.as_str(),
                    m.version,
                    m.priority,
                    m.sifted_tip.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                ("sp-a", "CERTIFIED", 3, 0, Some("t1")),
                ("sp-z", "SUBMITTED", 1, 2, None)
            ]
        );
        let why = handed_pool(&script(), REPO, None).expect_err("no pool");
        assert!(why.contains("no pool"), "{why}");
    }
}

#[cfg(test)]
mod declared_causes_tests {
    use super::*;
    use decider::{Ask, Decider, Decision, Facts, Input, Values};
    use runtime::{
        Command, Ctx, Event, EventKind, EventKindTag, Handler, Projection, Registration, Wake,
    };

    const TICK: EventKindTag = "fixture.tick";

    struct Idle;

    impl Handler for Idle {
        fn interests(&self) -> &[EventKindTag] {
            &[TICK]
        }

        fn handle(&self, _: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
            vec![]
        }
    }

    fn script() -> Script {
        parse("driver = \"loop\"\nuntil = 120000\n").expect("a scenario")
    }

    fn woken_by(name: &str, wake: Wake) -> Fixture {
        Fixture {
            reg: Registration::new(name, Idle).with_wake(wake),
            stream: format!("{name}.stream"),
            tick: EventKind::new(TICK, ""),
        }
    }

    #[test_id(taerotv)]
    #[test]
    fn a_task_its_declared_topic_wakes_took_a_turn_and_one_no_delivery_can_reach_is_named() {
        let heard = Wake {
            topics: vec!["fixture/+/changed".into()],
            ..Wake::default()
        };
        let unit_without_its_topic = Wake {
            units: vec!["spira-fixture.service".into()],
            ..Wake::default()
        };
        let fixtures = vec![
            woken_by("fixture-heard", heard),
            woken_by("fixture-unreached", unit_without_its_topic),
        ];
        let run = run_with_fixtures(7, script(), fixtures, |d, _| d).expect("the run");
        let idle: Vec<&str> = run
            .idle
            .iter()
            .filter(|i| i.starts_with("fixture-"))
            .map(String::as_str)
            .collect();
        assert_eq!(
            idle.len(),
            1,
            "{idle:?} {:?}",
            run.turns.get("fixture-unreached")
        );
        assert!(idle[0].starts_with("fixture-unreached:"), "{idle:?}");
        let missed = run.missed(&script()).expect("the idle task fails the run");
        assert!(missed.contains("fixture-unreached"), "{missed}");
        assert!(!missed.contains("fixture-heard"), "{missed}");
    }

    /// What each turn was handed on the topic stream.
    struct Hears(Arc<Mutex<Vec<String>>>);

    impl Handler for Hears {
        fn interests(&self) -> &[EventKindTag] {
            &[TICK]
        }

        fn handle(&self, ctx: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
            let changes = ctx
                .delivered()
                .iter()
                .filter_map(|d| runtime::TopicChanged::from_delivery(d));
            self.0
                .lock()
                .unwrap()
                .extend(changes.map(|c| format!("{} {}", c.topic, c.payload)));
            vec![]
        }
    }

    #[test_id(tblzlqn)]
    #[test]
    fn a_transition_the_world_records_reaches_a_task_that_declares_its_topic_with_the_new_state() {
        let heard = Arc::new(Mutex::new(vec![]));
        let fixture = Fixture {
            reg: Registration::new("fixture-states", Hears(heard.clone())).with_wake(Wake {
                topics: vec!["bead/+/state".into()],
                ..Wake::default()
            }),
            stream: "fixture-states.stream".into(),
            tick: EventKind::new(TICK, ""),
        };
        let scenario =
            parse("driver = \"loop\"\nuntil = 120000\n[[bead]]\nid = \"sp-a\"\nat = 1000\n")
                .expect("a scenario");
        let run = run_with_fixtures(7, scenario, vec![fixture], |d, _| d).expect("the run");
        let heard = heard.lock().unwrap().clone();
        assert!(
            heard
                .iter()
                .any(|h| h.starts_with("bead/sp-a/state ") && h.contains(r#""state":"WORKING""#)),
            "{heard:?} {:?}",
            run.history
        );
        assert!(!heard.iter().any(|h| h.ends_with(" {}")), "{heard:?}");
        assert!(
            run.turns["fixture-states"].contains(&runtime::firings::CauseKind::Topic),
            "{:?}",
            run.turns
        );
    }

    #[derive(Default)]
    struct Reads<const OK: bool>;

    impl<const OK: bool> Decider for Reads<OK> {
        type State = ();
        type Config = ();

        fn configure(_: &Values) -> Result<(), String> {
            Ok(())
        }

        fn declares(&self) -> &[Ask] {
            &[Ask::Published {
                fact: "alarms.held",
            }]
        }

        fn decide(&self, input: &Input<'_, (), ()>) -> Decision<()> {
            if let Ok(facts) = input.facts {
                let read = |f: &Facts| {
                    if OK {
                        f.published::<serde_json::Value>("alarms.held").is_ok()
                    } else {
                        f.published::<Vec<String>>("alarms.held").is_ok()
                    }
                };
                let _ = read(facts);
            }
            Decision {
                effects: vec![],
                carry: (),
                next_wake_ms: None,
            }
        }
    }

    fn reader<const OK: bool>(name: &str) -> Fixture {
        let (_, stream, tick) = task_kernel::decide::boot(name);
        Fixture {
            reg: task_kernel::decide::registration::<Reads<OK>>(
                name,
                &[],
                &["source-disk.alarms.held"],
                &BTreeMap::new(),
            ),
            stream: stream.to_string(),
            tick,
        }
    }

    #[test_id(tlggfbc)]
    #[test]
    fn a_task_given_an_answer_it_cannot_read_fails_the_run_naming_the_task_and_the_request() {
        let run = run_with_fixtures(7, script(), vec![reader::<true>("reads-well")], |d, _| d)
            .expect("the run");
        assert_eq!(run.unread, []);
        let run = run_with_fixtures(7, script(), vec![reader::<false>("reads-badly")], |d, _| d)
            .expect("the run");
        let missed = run
            .missed(&script())
            .expect("the unread answer fails the run");
        assert!(
            missed.contains("alarms.held") && missed.contains("reads-badly"),
            "{missed}"
        );
    }

    #[test_id(tsl0t1m)]
    #[test]
    fn a_claim_listed_at_slot_free_fails_when_it_comes_one_millisecond_after_the_session_ended() {
        let listed = |free| {
            ["sp-a", "sp-b"].map(|b| ClaimIs {
                bead: b.into(),
                at_slot_free: free,
            })
        };
        let ends = [Some(75_000), Some(90_000)];
        assert_eq!(
            slot_free_missed(&listed(true), &[60_000, 75_000], &ends),
            None
        );
        let late = slot_free_missed(&listed(true), &[60_000, 75_001], &ends)
            .expect("one millisecond late misses the slot");
        assert!(late.contains("sp-b") && late.contains("75001"), "{late}");
        assert_eq!(
            slot_free_missed(&listed(false), &[60_000, 75_001], &ends),
            None
        );
    }

    #[test_id(tn0sbmt)]
    #[test]
    fn a_scenario_that_scripts_when_a_builder_submits_is_refused_naming_the_key() {
        let why =
            parse("driver = \"loop\"\nuntil = 120000\n[[bead]]\nid = \"sp-a\"\nsubmits = [1000]\n")
                .expect_err("the key is refused");
        assert!(why.contains("submits"), "{why}");
    }

    #[test_id(ts4sxj1)]
    #[test]
    fn a_repeated_seed_gives_the_same_journal_and_the_same_turns() {
        let scenario =
            parse("driver = \"loop\"\nuntil = 900000\n[[bead]]\nid = \"sp-a\"\nat = 1000\n")
                .expect("a scenario");
        let once = run(11, scenario.clone()).expect("the run");
        let again = run(11, scenario).expect("the run");
        assert!(!once.trace.is_empty());
        assert_eq!(once.trace, again.trace);
        assert_eq!(once.turns, again.turns);
    }

    #[test_id(tj5r2md)]
    #[test]
    fn each_builder_session_of_a_run_is_judged_by_the_live_sessions_judges() {
        let scenario =
            parse("driver = \"loop\"\nuntil = 900000\n[[bead]]\nid = \"sp-a\"\nat = 1000\n")
                .expect("a scenario");
        let run = run(11, scenario).expect("the run");
        let said: Vec<_> = run
            .judged
            .iter()
            .map(|(b, j)| (b.as_str(), j.lapsed, j.disposition.note))
            .collect();
        assert_eq!(
            said,
            vec![("sp-a", false, dwarf::decide::NoteKey::Submitted)]
        );
    }

    #[test_id(t29ygp2)]
    #[test]
    fn the_loops_settings_leave_no_service_task_refused() {
        pin_complete_fixture();
        let regs = registrations(&settings_with(&[]).expect("the settings"));
        let refused: Vec<_> = regs
            .iter()
            .filter_map(|r| r.refused.as_ref().map(|why| format!("{}: {why}", r.name)))
            .collect();
        assert_eq!(refused, Vec::<String>::new());
    }

    #[test_id(tfxdrlq)]
    #[test]
    fn a_period_a_backstop_a_file_and_a_store_read_each_begin_a_turn_of_their_own_kind() {
        use runtime::firings::CauseKind;
        let fixtures = vec![
            woken_by(
                "fixture-period",
                Wake {
                    period_ms: Some(50_000),
                    ..Wake::default()
                },
            ),
            woken_by(
                "fixture-backstop",
                Wake {
                    backstop_ms: Some(50_000),
                    ..Wake::default()
                },
            ),
            woken_by(
                "fixture-file",
                Wake {
                    files: vec!["sim/fixture/watched".into()],
                    ..Wake::default()
                },
            ),
            woken_by(
                "fixture-read",
                Wake {
                    reads: vec!["lifecycle/"],
                    ..Wake::default()
                },
            ),
        ];
        let scenario =
            parse("driver = \"loop\"\nuntil = 120000\n[[bead]]\nid = \"sp-a\"\nat = 1000\n")
                .expect("a scenario");
        let run = run_with_fixtures(7, scenario, fixtures, |d, _| d).expect("the run");
        let kinds = |task: &str| run.turns.get(task).cloned().unwrap_or_default();
        assert!(
            kinds("fixture-period").contains(&CauseKind::Period),
            "{:?}",
            run.turns
        );
        assert!(
            kinds("fixture-backstop").contains(&CauseKind::Backstop),
            "{:?}",
            run.turns
        );
        assert!(
            kinds("fixture-file").contains(&CauseKind::File),
            "{:?}",
            run.turns
        );
        let read = kinds("fixture-read");
        assert!(
            read.contains(&CauseKind::Store) || read.contains(&CauseKind::Sweep),
            "{read:?}"
        );
        assert!(
            !run.idle.iter().any(|i| i.starts_with("fixture-")),
            "{:?}",
            run.idle
        );
    }

    #[test_id(t6cvkkj)]
    #[test]
    fn a_run_with_fixtures_does_not_wait_out_the_service_tasks_timed_causes_and_a_bare_run_does() {
        let fixtures = vec![woken_by("fixture-a", Wake::default())];
        let probe = run_with_fixtures(7, script(), fixtures, |d, _| d).expect("the run");
        assert!(
            !probe.turns.contains_key("main-health"),
            "{:?}",
            probe.turns.keys()
        );
        assert!(
            probe.idle.iter().all(|i| i.starts_with("fixture-")),
            "{:?}",
            probe.idle
        );
        let bare = run(7, script()).expect("the run");
        assert!(
            bare.turns.contains_key("main-health"),
            "{:?}",
            bare.turns.keys()
        );
    }

    #[test_id(tmz5kuy)]
    #[test]
    fn a_fixture_whose_only_cause_is_a_period_past_the_run_is_waited_for_and_given_its_turn() {
        let slow = Wake {
            period_ms: Some(300_000),
            ..Wake::default()
        };
        let run = run_with_fixtures(7, script(), vec![woken_by("fixture-slow", slow)], |d, _| d)
            .expect("the run");
        assert!(run.turns.contains_key("fixture-slow"), "{:?}", run.turns);
        assert_eq!(run.idle, Vec::<String>::new());
    }
}
