//! What `intake.gh` decides: which open GitHub issues become work, which are recorded as
//! untrusted and told to the operator, which tracked ones are noted, and which promoted records
//! are closed. The store's refs for the open issues, GitHub, the page cache, git config and
//! the registry are the observe's answer (`intake.gh.observe`, a request); each filing, note,
//! close, mail and topic publish is a request.

use std::collections::{BTreeMap, BTreeSet};

use conditions::Watching;
use decider::{Ask, Decider, Decision, Event, ForgeKind, Input, Root, Row, Values, Watch};
use serde::{Deserialize, Serialize};

mod judge;
pub mod text;
mod wake;

pub use judge::{judge, unclaimable};

pub const NAME: &str = "intake.gh";
pub const STREAM: &str = "task.intake.gh";
pub const TICK: &str = "intake.gh.tick";
pub const STATE: &str = "intake.gh.state";

pub const OBSERVE: &str = "intake.gh.observe";
pub const FILE_WORK: &str = "intake.gh.file_work";
pub const FILE_UNTRUSTED: &str = "intake.gh.file_untrusted";
pub const NOTE_SEEN: &str = "intake.gh.note_seen";
pub const CLOSE_PROMOTED: &str = "intake.gh.close_promoted";
pub const DIGEST: &str = "intake.gh.digest";
pub const UNVERIFIABLE: &str = "intake.gh.unverifiable";
pub const PUBLISH: &str = "intake.gh.publish";
pub const EFFECTS: &[&str] = &[
    OBSERVE,
    FILE_WORK,
    FILE_UNTRUSTED,
    decider::STORE_CALL,
    DIGEST,
    UNVERIFIABLE,
    PUBLISH,
    decider::PUBLISH,
];

/// The key a failing observe is carried under; a failing page's is its slug, and an unsettled
/// departed issue's is `<slug>#<number>`.
pub const OBSERVE_FAILING: &str = "observe";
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
pub const CLOSED_LOOKUPS: usize = 30;
/// And the time after its first, past which one probe starts no further departed issue.
pub const CLOSED_LOOKUP_SECS: u64 = 45;
pub const OBSERVE_DEADLINE_MS: u64 = 120_000;
// batch-job: a filing the content door records waits out its 300 s contract check.
pub const FILE_DEADLINE_MS: u64 = 390_000;
const NOTE_DEADLINE_MS: u64 = 30_000;
const HOUR_S: u64 = 3_600;

/// The fact the lifecycle rows of the beads in the carry's `asking` arrive as.
pub const LIFECYCLE: &str = "lifecycle";
/// Stands for no id until the carry holds the ids to read.
pub const NO_IDS: &str = "none";
/// The file under the run directory the observe's program writes when it starts with nothing
/// read, so the reads it owes are asked for.
pub const STARTED_FILE: &str = "intake-gh-started";

/// A bead repo's `existing-issues` choice, as the registry spells it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExistingIssues {
    /// They are triaged like any new issue.
    File,
    /// They are recorded as seen and never filed.
    FromNow,
}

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
    /// Asked to read from the store and the held pages: no list, trust or closed read, but for
    /// the slugs in `read`.
    #[serde(default)]
    pub offline: bool,
    /// The slugs an offline ask read whole all the same, its process not having read them yet.
    #[serde(default)]
    pub read: BTreeSet<String>,
    /// An offline ask that may not read found a read the observe has not made.
    #[serde(default)]
    pub owes: bool,
    /// The departed issues asked about, or left unasked, and not settled.
    #[serde(default)]
    pub unsettled: Vec<Unsettled>,
    #[serde(default)]
    pub looked: Vec<Looked>,
}

/// Why one departed issue's closing was not settled by this read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unsettled {
    pub slug: String,
    pub number: u64,
    pub why: String,
}

impl Snapshot {
    /// Whether GitHub was asked about `slug`, rather than its held page read.
    pub fn was_read(&self, slug: &str) -> bool {
        !self.offline || self.read.contains(slug)
    }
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub seen: BTreeMap<String, Vec<u64>>,
    pub filing: BTreeMap<String, Vec<u64>>,
    pub digested: BTreeMap<String, Vec<u64>>,
    pub refused: BTreeMap<String, Refusal>,
    pub last_ok_hour: Option<u64>,
    pub watch: Watching,
    /// Per slug, the open issue numbers of the last good page read.
    #[serde(default)]
    pub open: BTreeMap<String, Vec<u64>>,
    /// Per slug, the seen numbers recorded as untrusted and not promoted. A slug with no entry
    /// has not had its seen numbers looked up for a record.
    pub untrusted: BTreeMap<String, Vec<u64>>,
    /// Per slug, each number and hidden accept actor the operator has been told of.
    pub warned: BTreeMap<String, Vec<(u64, String)>>,
    /// The due armed, ms: the earliest of `limit_at` and the dues in `failing`. A turn that moves
    /// neither keeps it, because any tick clears the engine's.
    pub look_at: Option<u64>,
    /// The rate limit's reset or its alarm's moment, ms.
    pub limit_at: Option<u64>,
    /// The reads that failed and have not since answered, by slug or by what was read.
    pub failing: BTreeMap<String, Failing>,
    /// The ids of the work beads of the issues last read as reopened, comma-joined, which the
    /// next turn's lifecycle read asks the store for; [`NO_IDS`] for none.
    pub asking: String,
    /// The due armed, ms, for the reads the observe said it owes.
    pub owed_at: Option<u64>,
    /// When the unanswered ask that reads GitHub went out, ms.
    pub reading: Option<u64>,
    /// Per delivered repository, what each issue's latest delivery said, until the list of open
    /// issues agrees. One it disagrees with is a failing read under `<slug>#<number>`.
    pub awaiting: Awaiting,
}

impl Default for Carry {
    fn default() -> Self {
        Carry {
            seen: BTreeMap::new(),
            filing: BTreeMap::new(),
            digested: BTreeMap::new(),
            refused: BTreeMap::new(),
            last_ok_hour: None,
            watch: Watching::default(),
            open: BTreeMap::new(),
            untrusted: BTreeMap::new(),
            warned: BTreeMap::new(),
            look_at: None,
            limit_at: None,
            failing: BTreeMap::new(),
            asking: NO_IDS.to_string(),
            owed_at: None,
            reading: None,
            awaiting: BTreeMap::new(),
        }
    }
}

/// What a delivery said was done to an issue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Told {
    Opened,
    Reopened,
    Closed,
    Deleted,
    Transferred,
}

impl Told {
    /// Whether the list of open issues should show the issue.
    pub fn open(self) -> bool {
        matches!(self, Told::Opened | Told::Reopened)
    }
}

/// Repository, as its delivery spelled it, to issue number to what was last said of it.
pub type Awaiting = BTreeMap<String, BTreeMap<u64, Told>>;

/// One awaited issue a whole read of its repository looked for: `lag` is why the read does not
/// agree with its delivery, and none when it does.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Looked {
    pub slug: String,
    pub number: u64,
    pub told: Told,
    pub lag: Option<String>,
}

/// A read that keeps failing: the tries so far, and the first's time and error.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failing {
    /// Empty when the read is no one bead repo's.
    pub bead_repo: String,
    pub count: u32,
    /// Epoch seconds.
    pub since: u64,
    pub why: String,
    /// The retry's due, ms; none once the retries are spent.
    pub due: Option<u64>,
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

/// A bead `file_work` or `file_untrusted` writes. The runner builds the body from `author` and
/// `text` (or `reopen`) and takes the labels and priority from the pinned config.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filing {
    pub title: String,
    pub ext_ref: String,
    pub bead_repo: String,
    /// The issue's author, or the reopening login for a reopened issue's filing.
    pub author: String,
    /// The issue's body.
    pub text: String,
    /// The settled beads a reopened issue's filing succeeds; empty for a first filing.
    #[serde(default)]
    pub reopen_of: Vec<String>,
    /// What the reopen says, for a reopened issue's work filing.
    #[serde(default)]
    pub reopen: Option<ReopenNote>,
}

/// What a reopened issue's work filing says of the reopen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReopenNote {
    pub actor: String,
    pub at_text: String,
    /// (login, time, text)
    pub comments: Vec<(String, String, String)>,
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

/// One request or write the decision asks for, before it is pinned with the config.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Act {
    pub name: &'static str,
    pub key: String,
    pub input: String,
    pub deadline_ms: u64,
}

/// A write's input: the pinned config and the act the decision asked for.
#[derive(Serialize, Deserialize)]
pub struct Pinned<T> {
    pub cfg: BTreeMap<String, String>,
    pub act: T,
}

/// A successful filing's answer when the content door refused it, with the door's text.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DoorRefused {
    pub refused: String,
}

pub fn not_created(ext_ref: &str, why: &str) -> String {
    format!("could not create a bead for {ext_ref}: {why}")
}

/// What the observe is asked: the pinned config, what the carry holds of each slug, whether the
/// run has no cause to read GitHub, and the lifecycle rows of reopened issues' beads, which say
/// whose reopen it reads from GitHub.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ObserveIn {
    pub cfg: BTreeMap<String, String>,
    pub seen: BTreeMap<String, Vec<u64>>,
    pub untrusted: BTreeMap<String, Vec<u64>>,
    pub open: BTreeMap<String, Vec<u64>>,
    pub offline: bool,
    /// The run of a due armed for owed reads: an offline ask makes those reads, and no other.
    pub catch_up: bool,
    /// The repositories the run's deliveries named: an offline ask reads those, and no other.
    pub delivered: BTreeSet<String>,
    /// Slugs whose failed read the decider retries itself: an offline ask leaves them.
    pub owed: BTreeSet<String>,
    /// Slugs whose retries are spent: a start reads each once more.
    pub spent: BTreeSet<String>,
    /// The observe itself is failing and will be retried: an offline ask reads nothing.
    pub no_start: bool,
    /// The observe's own retries are spent: a start reads once more.
    pub given_up: bool,
    pub rows: Vec<text::BeadFact>,
    pub awaiting: Awaiting,
}

/// A reopened issue whose work beads the lifecycle shows all terminal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settled {
    pub slug: String,
    pub number: u64,
    /// The latest last write among its beads, epoch seconds.
    pub last_write: u64,
}

/// The pinned values of the config keys the declaration names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config(pub BTreeMap<String, String>);

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        let mut ids = ["list", "--ids"].map(decider::Arg::text).to_vec();
        ids.push(decider::Arg::carried("/asking", NO_IDS)); // not a path: a JSON pointer into the carry
        Decide {
            asks: vec![Ask::read(LIFECYCLE, ids)],
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;
    const ROWS: &'static [Row] = &[
        Row::Map("seen"),
        Row::Map("filing"),
        Row::Map("digested"),
        Row::Map("refused"),
        Row::Field("last_ok_hour"),
        Row::Field("watch"),
        Row::Map("open"),
        Row::Map("untrusted"),
        Row::Map("warned"),
        Row::Field("look_at"),
        Row::Field("limit_at"),
        Row::Map("failing"),
        Row::Field("asking"),
        Row::Field("owed_at"),
        Row::Field("reading"),
        Row::Map("awaiting"),
    ];
    const FORGE: &'static [ForgeKind] = &[ForgeKind::Issue];
    const TOPICS: &'static [&'static str] = &["world/state"];
    const WATCHES: &'static [Watch] = &[
        Watch::File(Root::Run, STARTED_FILE),
        Watch::RepoMap,
        Watch::ConfigLayers,
    ];
    const DELIVERS_KEYS: bool = true;

    fn configure(values: &Values) -> Result<Config, String> {
        KEYS.iter()
            .map(|k| values.get(k).map(|v| (k.to_string(), v.to_string())))
            .collect::<Result<_, _>>()
            .map(Config)
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        match input.event {
            Event::Woke => wake::woke(input),
            Event::Answered { asked, outcome } => wake::answered(input, asked, outcome),
            Event::Heard { .. } => wake::unchanged(input),
        }
    }
}

#[cfg(test)]
mod tests;
