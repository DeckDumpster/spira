//! The contract a scheduler task decides under. A decider is called with the event that woke it,
//! the time the scheduler says it is and the facts it declared, and answers with effects, the
//! state to carry and, if it wants one, when to wake next. The scheduler fetches the facts and
//! runs the effects: a decider holds no store handle, clock, file, network or child process,
//! because this crate and the crates of its deciders depend on nothing that does.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod calendar;

use std::collections::BTreeMap;
use std::str::FromStr;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub use conditions::{Change, Condition, Published};

/// The name a [`Effect::Publish`] runs under, as an [`Asked`] names it.
pub const PUBLISH: &str = "watch.publish";

/// The name of the one request that makes a write to the control store: its input is the
/// `spira-lc` call's argv as a JSON object `{"argv": [...]}`, the verb first and the actor
/// wherever the verb takes it.
pub const STORE_CALL: &str = "store.call";

/// One argument of a control-store call a decider declares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Arg {
    Text(String),
    /// The scalar at the JSON pointer `pointer` of the decider's own carried state as it stands when
    /// the turn is called; `initially` before it has carried anything.
    Carried {
        pointer: String,
        initially: String,
    },
    /// The bead ids the earlier facts of the same declaration name, comma-joined, as the
    /// scheduler settles them from what it has read so far; a read none of them names is not made
    /// and its fact is the empty list.
    Ids(Vec<(String, Pick)>),
}

/// Which ids an earlier fact names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    /// Each row's own: the `bead_id` of a lifecycle row, the `id` of a content row.
    Rows,
    /// The beads each content row waits on: its `blocks` dependencies.
    Blocks,
    /// The successor each superseded lifecycle row names as its reason.
    Successors,
    /// The item each fact row is about: its `issue_id`.
    Issues,
}

/// The sorted, distinct ids `picks` name among `reads`, the facts read so far by name. A fact not
/// read yet or not a JSON list names none.
pub fn ids_of(picks: &[(String, Pick)], reads: &BTreeMap<String, String>) -> Vec<String> {
    let mut ids: Vec<String> = vec![];
    for (fact, pick) in picks {
        let rows = reads
            .get(fact)
            .and_then(|text| serde_json::from_str::<serde_json::Value>(text.trim()).ok())
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();
        for row in &rows {
            let text = |k: &str| {
                row.get(k)
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
            };
            match pick {
                Pick::Rows => ids.extend(text("bead_id").or_else(|| text("id"))),
                Pick::Blocks => ids.extend(blocks_of(row)),
                Pick::Issues => ids.extend(text("issue_id")),
                Pick::Successors => {
                    if text("state").as_deref() == Some("SUPERSEDED") {
                        ids.extend(text("reason").filter(|r| is_bead_id(r)));
                    }
                }
            }
        }
    }
    ids.sort();
    ids.dedup();
    ids
}

/// The ids a content row's `blocks` dependencies name.
pub fn blocks_of(row: &serde_json::Value) -> Vec<String> {
    let id = row
        .get("id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let mut out: Vec<String> = row
        .get("dependencies")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter(|d| {
            d.get("dep_type")
                .or_else(|| d.get("type"))
                .and_then(serde_json::Value::as_str)
                == Some("blocks")
        })
        .filter(|d| {
            d.get("issue_id")
                .and_then(serde_json::Value::as_str)
                .is_none_or(|i| i == id)
        })
        .filter_map(|d| {
            d.get("depends_on_id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Whether `s` is a bead id: `sp-` and then letters, digits and dots.
pub fn is_bead_id(s: &str) -> bool {
    s.len() > 3
        && s.starts_with("sp-")
        && s[3..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.')
}

impl Arg {
    pub fn text(text: &str) -> Arg {
        Arg::Text(text.to_string())
    }

    pub fn carried(pointer: &str, initially: &str) -> Arg {
        Arg::Carried {
            pointer: pointer.to_string(),
            initially: initially.to_string(),
        }
    }
}

/// One kind of fact a decider declares it decides from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    /// Every live lifecycle row: [`Facts::live`].
    LiveLifecycle,
    /// The wiki checkout's dirty paths, read by a source program: [`Facts::wiki`].
    WikiDirty,
    /// What the control store prints for the call `argv`, made under the task's name: [`Facts::read`] of `fact`.
    Read { fact: String, argv: Vec<Arg> },
    /// Another task's carried state, as its stream last emitted it: [`Facts::carry`] of `task`.
    Carry { task: String },
    /// A fact a source program publishes, named as its declaration names it, handed over as the
    /// program printed it: [`Facts::published`] of `fact`. A turn is given one published fact.
    Published { fact: &'static str },
}

impl Ask {
    pub fn read(fact: &str, argv: Vec<Arg>) -> Ask {
        Ask::Read {
            fact: fact.to_string(),
            argv,
        }
    }

    pub fn carry(task: &str) -> Ask {
        Ask::Carry {
            task: task.to_string(),
        }
    }
}

impl Ask {
    /// The name of the fact a source program publishes for this ask, when one does; the scheduler
    /// fetches every other ask itself, before the turn.
    pub fn published(&self) -> Option<&'static str> {
        match self {
            Ask::WikiDirty => Some(WIKI_DIRTY),
            Ask::Published { fact } => Some(fact),
            Ask::LiveLifecycle | Ask::Read { .. } | Ask::Carry { .. } => None,
        }
    }
}

/// The fact a source program publishes for [`Ask::WikiDirty`].
pub const WIKI_DIRTY: &str = "wiki.dirty";

/// The wiki checkout as a source program read it. `not_repo` says git does not own the directory;
/// `dirty` is (path, mtime in epoch seconds) of every changed path that still exists. An unset
/// wiki is empty.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wiki {
    pub wiki: String,
    pub not_repo: bool,
    pub dirty: Vec<(String, u64)>,
}

/// One live lifecycle row, as the store holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveItem {
    pub id: String,
    /// How many times a builder has claimed it.
    pub builder_claims: u32,
    /// How each kept earlier builder session ended, oldest first.
    pub session_ends: Vec<serde_json::Value>,
}

/// What the scheduler fetched for the asks a decider declared; what was not asked for is empty.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    pub live: Vec<LiveItem>,
    pub wiki: Option<Wiki>,
    /// What each [`Ask::Read`] printed, by its fact name.
    pub reads: BTreeMap<String, String>,
    /// The latest carried state of each [`Ask::Carry`] task that has emitted one, by task name.
    pub carries: BTreeMap<String, String>,
    /// What the source program answered for each [`Ask::Published`] fact, by its name.
    pub published: BTreeMap<String, String>,
}

/// A fact a turn was given and could not read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unread {
    pub turn: String,
    pub fact: String,
    pub why: String,
}

thread_local! {
    static TURN: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    static UNREAD: std::cell::RefCell<Option<Vec<Unread>>> = const { std::cell::RefCell::new(None) };
}

/// The watch [`watch_unread`] starts; it ends when taken or dropped.
pub struct UnreadWatch(());

/// Starts keeping, on this thread, each fact a turn could not read.
pub fn watch_unread() -> UnreadWatch {
    UNREAD.with(|u| *u.borrow_mut() = Some(Vec::new()));
    UnreadWatch(())
}

impl UnreadWatch {
    /// What was unread on this thread since the watch began.
    pub fn take(self) -> Vec<Unread> {
        UNREAD.with(|u| u.borrow_mut().take().unwrap_or_default())
    }
}

impl Drop for UnreadWatch {
    fn drop(&mut self) {
        UNREAD.with(|u| *u.borrow_mut() = None);
    }
}

/// Runs `f`, a turn of the task whose stream is `turn`: a fact it cannot read is kept under that name.
pub fn in_turn<R>(turn: &str, f: impl FnOnce() -> R) -> R {
    let before = TURN.with(|t| std::mem::replace(&mut *t.borrow_mut(), turn.to_string()));
    let out = f();
    TURN.with(|t| *t.borrow_mut() = before);
    out
}

fn unreadable(fact: &str, why: String) -> String {
    UNREAD.with(|u| {
        if let Some(kept) = u.borrow_mut().as_mut() {
            kept.push(Unread {
                turn: TURN.with(|t| t.borrow().clone()),
                fact: fact.to_string(),
                why: why.clone(),
            });
        }
    });
    why
}

impl Facts {
    /// What the call declared as `fact` printed.
    pub fn read(&self, fact: &str) -> Result<&str, String> {
        self.reads
            .get(fact)
            .map(String::as_str)
            .ok_or_else(|| format!("{fact} is not among the reads the decider declared"))
    }

    /// The body of the published `fact`, read as `T`.
    pub fn published<T: DeserializeOwned>(&self, fact: &str) -> Result<T, String> {
        let body = self
            .published
            .get(fact)
            .ok_or_else(|| format!("{fact} is not among the facts the decider declared"))?;
        serde_json::from_str(body)
            .map_err(|e| unreadable(fact, format!("{fact} is unreadable: {e}")))
    }

    /// The carried state of `task`; `None` before it has carried any.
    pub fn carry<T: DeserializeOwned>(&self, task: &str) -> Result<Option<T>, String> {
        self.carries
            .get(task)
            .map(|body| {
                serde_json::from_str(body)
                    .map_err(|e| unreadable(task, format!("{task}'s carry is unreadable: {e}")))
            })
            .transpose()
    }
}

/// A request a decider's earlier turn made, as the answer to it names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    pub name: String,
    pub input: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Succeeded(String),
    Failed(String),
    /// It ended with no answer; `lost_at_restart` says the process that asked did not live to
    /// hear it, so whether it ran is unknown.
    TimedOut {
        lost_at_restart: bool,
    },
    /// It was not run: the task observes, and the scheduler recorded the request instead.
    Shadowed,
}

impl Outcome {
    /// It was run and did not succeed. One lost with a stopping process is not known to have.
    pub fn failed(&self) -> bool {
        matches!(
            self,
            Outcome::Failed(_)
                | Outcome::TimedOut {
                    lost_at_restart: false
                }
        )
    }
}

/// What [`Input::delivered`] holds in a run an operator's look began, for a decider that declares
/// a forge kind.
pub const LOOK_DELIVERY: &str = "look";

/// The failures in a row a row retries on its own before it waits for its next cause.
pub const RETRIES: u32 = 5;
pub const RETRY_BASE_MS: u64 = 60_000;

/// When to retry the `failures`th failure in a row: a minute on, doubling, then never.
pub fn retry_at_ms(failures: u32, now_ms: u64) -> Option<u64> {
    (1..=RETRIES)
        .contains(&failures)
        .then(|| now_ms + (RETRY_BASE_MS << (failures - 1)))
}

/// What woke the decider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Its own wake: the time it asked for, or a change it declared it reads.
    Woke,
    /// The end of a request it made.
    Answered { asked: Asked, outcome: Outcome },
    /// An event of a tag it declared in [`Decider::HEARS`], on any stream, with its body.
    Heard { tag: String, body: String },
}

/// The values the scheduler read for the config keys a decider declared, by key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Values(BTreeMap<String, String>);

impl Values {
    pub fn of<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> Values {
        Values(
            pairs
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        )
    }

    pub fn get(&self, key: &str) -> Result<&str, String> {
        self.0
            .get(key)
            .map(String::as_str)
            .ok_or_else(|| format!("{key} is not among the keys the decider declared"))
    }

    /// The value of `key` as `true` or `false`; anything else, an empty value included, is refused
    /// naming the key.
    pub fn flag(&self, key: &str) -> Result<bool, String> {
        match self.get(key)?.trim() {
            "1" | "true" => Ok(true),
            "0" | "false" => Ok(false),
            raw => Err(format!("{key} must be true or false, got {raw:?}")),
        }
    }

    /// The value of `key` as a number above zero; anything else is refused naming the key.
    pub fn positive<T: FromStr + PartialOrd + Default>(&self, key: &str) -> Result<T, String> {
        let raw = self.get(key)?;
        raw.trim()
            .parse::<T>()
            .ok()
            .filter(|v| *v > T::default())
            .ok_or_else(|| format!("{key} must be a positive integer, got {raw:?}"))
    }
}

/// What a turn is given. `facts` is `Err` with the reason when the scheduler could not fetch what
/// the decider declared.
pub struct Input<'a, S, C> {
    pub event: &'a Event,
    /// Epoch milliseconds, as the scheduler's clock says.
    pub now_ms: u64,
    pub facts: Result<&'a Facts, &'a str>,
    /// What the subscriptions heard since the previous turn: topic payloads, changed files and
    /// forge deliveries, as the scheduler's tick carries them.
    pub delivered: &'a [String],
    /// What the decider's previous turn asked to carry; the default before the first.
    pub carried: &'a S,
    /// What [`Decider::configure`] made of the declared config keys' values at start.
    pub config: &'a C,
}

/// A request to the outside or a write to the store, which the scheduler runs under `key`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub name: String,
    pub key: String,
    pub input: String,
    pub deadline_ms: u64,
}

impl Request {
    /// A write to the control store: the `spira-lc` call `argv`, run by the scheduler under the
    /// decider's name.
    pub fn store_call(key: &str, argv: &[&str], deadline_ms: u64) -> Request {
        Request {
            name: STORE_CALL.to_string(),
            key: key.to_string(),
            input: serde_json::json!({ "argv": argv }).to_string(),
            deadline_ms,
        }
    }

    /// [`store_call`](Self::store_call) whose `body` the store reads as the call's stdin, as
    /// `create --body-file -` and `note --stdin` do; the body never enters the argv.
    pub fn store_call_with_body(key: &str, argv: &[&str], body: &str, deadline_ms: u64) -> Request {
        Request {
            name: STORE_CALL.to_string(),
            key: key.to_string(),
            input: serde_json::json!({ "argv": argv, "body": body }).to_string(),
            deadline_ms,
        }
    }
}

/// The argv of a [`STORE_CALL`] request's input, as the scheduler runs it and an answer names it.
pub fn store_argv(input: &str) -> Option<Vec<String>> {
    let v: serde_json::Value = serde_json::from_str(input).ok()?;
    v.get("argv")?
        .as_array()?
        .iter()
        .map(|a| a.as_str().map(str::to_string))
        .collect()
}

/// The body a [`STORE_CALL`] request's input hands the store as stdin; `None` for a call without one.
pub fn store_body(input: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(input).ok()?;
    v.get("body")?.as_str().map(str::to_string)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Take the broker to this set of held conditions.
    Publish(Change),
    Request(Request),
    /// A read whose answer is never journaled and whose repeat changes nothing; it is
    /// asked under its name and answered like any request.
    Probe(Request),
    /// A write whose answer is never journaled and whose repeat changes nothing. Unlike a
    /// probe it runs only where a request would run now: under Observe, or a halt that holds
    /// its plane, it is not run and not answered, so the next poll asks again.
    Quiet(Request),
    /// An event on another task's stream, which wakes it.
    Emit {
        stream: String,
        tag: String,
        body: String,
    },
    /// Hand this turn's changed carry to the next turn without journaling it, so the store's
    /// event head does not move; a restart hands back the last carry that was journaled.
    CarryUnjournaled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision<S> {
    pub effects: Vec<Effect>,
    /// The state to carry into the next turn.
    pub carry: S,
    /// Epoch milliseconds to wake at next; `None` asks for no wake of its own.
    pub next_wake_ms: Option<u64>,
}

/// A top-level field of a decider's carried state, stored as rows of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    /// The field as one row.
    Field(&'static str),
    /// An object field, one row for each entry.
    Map(&'static str),
    /// A field of strings, one row for each element, which the row holds as it is.
    Set(&'static str),
}

/// How a decider keeps a carry whose rows are not whole fields or entries: `split` writes the rows
/// and `join` reads them back, and a journal written under the same rows resumes as it was.
#[derive(Clone, Copy)]
pub struct Codec {
    pub split: fn(&str) -> BTreeMap<String, String>,
    pub join: fn(&BTreeMap<String, String>) -> String,
}

/// Where a path a decider watches is rooted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Root {
    /// The wiki checkout.
    Wiki,
    Run,
    Queue,
    /// The harness's own home: what a release ships beside its binaries.
    Home,
}

/// What on disk wakes a decider when it changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Watch {
    /// One file, by its path under the root.
    File(Root, &'static str),
    /// Every directory under the root, outside `.git`.
    Tree(Root),
    /// The root and the directories below it down to this many levels.
    TreeTo(Root, usize),
    /// The file or directory at the path the declared config key holds.
    Path(&'static str),
    /// The path under the directory the declared config key holds, when the key is not empty.
    PathUnder(&'static str, &'static str),
    /// The directory at the path the declared config key holds and every directory under it,
    /// outside `.git`.
    PathTree(&'static str),
    /// The directory at the path the declared config key holds and the directories below it down
    /// to this many levels.
    PathTreeTo(&'static str, usize),
    /// Each path of the whitespace-separated list the declared config key holds.
    PathList(&'static str),
    /// The directory `<root>/<under>` and the directories below it down to this many levels.
    UnderTo(Root, &'static str, usize),
    /// The path under each configuration directory of each persona's Claude account, and the
    /// directories below it down to this many levels.
    PersonaTreeTo(&'static str, usize),
    /// `<root>/<under>/<n>` for each `n` below the number the declared config key holds.
    Numbered(Root, &'static str, &'static str),
    /// The file or directory at this path under `$HOME`.
    Home(&'static str),
    /// The file or directory at this path under the system configuration directory.
    System(&'static str),
    /// For each whitespace-separated word of the declared config key's value, the directory of that
    /// name under `<root>/<under>`.
    EachWord {
        key: &'static str,
        root: Root,
        under: &'static str,
    },
    /// The path under the root, when the declared config key's value is not empty.
    IfSet {
        key: &'static str,
        root: Root,
        path: &'static str,
    },
    /// The file of this name in each directory directly under the root.
    EachDirFile(Root, &'static str),
    /// The file of this name in each directory directly under `<root>/<under>`.
    EachDirFileUnder(Root, &'static str, &'static str),
    /// The directory at the path the declared config key holds, else the one under the root, and
    /// the directories below it down to this many levels.
    PathOrTreeTo {
        key: &'static str,
        root: Root,
        under: &'static str,
        depth: usize,
    },
    /// Each of `below` under the directory the declared config key holds, else under the one
    /// beneath the root.
    PathOrBelow {
        key: &'static str,
        root: Root,
        under: &'static str,
        below: &'static [&'static str],
    },
    /// The directory the first of the declared config keys that holds a value names, else the one
    /// beneath the root.
    FirstPathOrUnder {
        keys: &'static [&'static str],
        root: Root,
        under: &'static str,
    },
    /// The object directory and its `pack` directory of each registered repository and of the
    /// wiki checkout.
    ObjectDirs,
    /// The repository map.
    RepoMap,
    /// Each file of the configuration the process was started with.
    ConfigLayers,
    /// The directory of the default tmux socket for the scheduler's user.
    TmuxSocketDir,
    /// Each registered repository's `<common>/worktrees`.
    Worktrees,
    /// For each registered repository, the directory of its name under `<root>/<under>`; `under`
    /// empty is the root itself.
    EachRepo(Root, &'static str),
    /// The directory holding the running release, where its `current` link is renamed over.
    ReleaseDirs,
    /// The personas' rune directory.
    RunesDir,
    /// The nearest existing directory above each agent program named by a path: each persona's own
    /// `agent` and the declared config key `SPIRA_AGENT`.
    AgentDirs,
    /// The path under each word of the declared config key's value.
    EachPathUnder(&'static str, &'static str),
    /// Each configured build-output base and the directories below it down to this many levels.
    BuildBases(usize),
    /// The directory `<root>/<value of the declared config key>` and the directories below it down
    /// to this many levels; nothing while the key is empty.
    UnderKeyTo {
        key: &'static str,
        root: Root,
        depth: usize,
    },
}

/// The kinds of forge change a decider can declare, as the scheduler's forge deliveries reduce to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForgeKind {
    Issue,
    PullRequest,
    Check,
    Push,
    JobQueued,
    JobLeftQueue,
}

impl ForgeKind {
    pub const ALL: [ForgeKind; 6] = [
        ForgeKind::Issue,
        ForgeKind::PullRequest,
        ForgeKind::Check,
        ForgeKind::Push,
        ForgeKind::JobQueued,
        ForgeKind::JobLeftQueue,
    ];
}

/// What was done to an issue, for an action the list of open issues must come to agree with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IssueAction {
    Opened,
    Reopened,
    Closed,
    Deleted,
    Transferred,
}

impl IssueAction {
    /// Whether the list of open issues should show the issue.
    pub fn open(self) -> bool {
        matches!(self, IssueAction::Opened | IssueAction::Reopened)
    }
}

pub trait Decider: Send + Sync {
    type State: Default + PartialEq + Serialize + DeserializeOwned;
    /// The decider's config keys' values, read once at start.
    type Config: Send + Sync;

    /// How the scheduler stores `State`: the top-level fields it keeps as rows of their own. Empty
    /// keeps the whole state as one row.
    const ROWS: &'static [Row] = &[];

    /// How the carry is kept as rows when [`ROWS`](Self::ROWS) cannot say it; it replaces `ROWS`.
    const CODEC: Option<Codec> = None;

    /// What on disk wakes the decider besides what its declaration says wakes it.
    const WATCHES: &'static [Watch] = &[];

    /// The MQTT filters whose messages wake the decider, each turn carrying them in
    /// [`Input::delivered`]. `ref/@land` and `ref/@publish` stand for each registered
    /// repository's ref.
    const TOPICS: &'static [&'static str] = &[];

    /// The declared config keys that each hold the name of an installed unit whose end wakes the
    /// decider.
    const UNIT_KEYS: &'static [&'static str] = &[];

    /// Installed units, by their fixed names, whose end wakes the decider.
    const UNITS: &'static [&'static str] = &[];

    /// Watches whose removals wake nothing: the decider reads what arrives there. Each is also
    /// watched, as if it were in [`WATCHES`](Self::WATCHES).
    const ARRIVALS: &'static [Watch] = &[];

    /// The keys under the declaration's `wakes` that moved since the previous turn arrive in
    /// [`Input::delivered`]; those under its `reads` wake nothing and arrive in none.
    const DELIVERS_KEYS: bool = false;

    /// A declared unit's end wakes the decider after its delay only, never held back by
    /// [`min_gap_ms`](Self::min_gap_ms) or a request in flight.
    const UNITS_PAST_GAP: bool = false;

    /// The forge kinds whose change wakes the decider.
    const FORGE: &'static [ForgeKind] = &[];

    /// The tags of the events the decider emits onto its own stream that are noted in memory and
    /// not journaled.
    const NOTES: &'static [&'static str] = &[];

    /// The tags of the events, whatever stream carries them, that wake the decider with
    /// [`Event::Heard`].
    const HEARS: &'static [&'static str] = &[];

    /// The paths the decider's config names that wake it besides [`WATCHES`](Self::WATCHES).
    fn watched_paths(_config: &Self::Config) -> Vec<std::path::PathBuf> {
        Vec::new()
    }

    /// The least time between two turns of the decider, from its config; zero for none.
    fn min_gap_ms(_config: &Self::Config) -> u64 {
        0
    }

    /// The period of a decider whose `row.toml` declares one, from its config; zero is no period,
    /// which refuses the decider. It is read for no decider whose `row.toml` declares none.
    fn period_ms(_config: &Self::Config) -> u64 {
        0
    }

    /// Reads the values of the keys the declaration names; a value it refuses registers the task
    /// refused, naming the reason, and it takes no turn while every other task runs.
    fn configure(values: &Values) -> Result<Self::Config, String>;

    /// The decider built for `config`, for one whose declared facts depend on it; the scheduler
    /// builds every other decider from `Default`.
    fn for_config(_config: &Self::Config) -> Option<Self>
    where
        Self: Sized,
    {
        None
    }

    /// The facts a turn is given.
    fn declares(&self) -> &[Ask];

    /// The facts a turn is given when what they ask depends on the config; the scheduler registers
    /// these, and a decider whose asks never depend on it leaves [`declares`](Self::declares) as they are.
    fn declares_for(&self, _config: &Self::Config) -> Vec<Ask> {
        self.declares().to_vec()
    }

    fn decide(&self, input: &Input<'_, Self::State, Self::Config>) -> Decision<Self::State>;
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Idle;

    impl Decider for Idle {
        type State = u32;
        type Config = u64;

        fn configure(values: &Values) -> Result<u64, String> {
            values.positive("STEP_MS")
        }

        fn declares(&self) -> &[Ask] {
            &[]
        }

        fn decide(&self, input: &Input<'_, u32, u64>) -> Decision<u32> {
            Decision {
                effects: vec![],
                carry: input.carried + 1,
                next_wake_ms: Some(input.now_ms + input.config),
            }
        }
    }

    #[test_id(tn8r3dy)]
    #[test]
    fn a_decider_is_called_with_an_event_a_time_and_facts_and_answers_what_it_carries_and_when_it_wakes(
    ) {
        let facts = Facts::default();
        let got = Idle.decide(&Input {
            event: &Event::Woke,
            now_ms: 1_000,
            facts: Ok(&facts),
            delivered: &[],
            carried: &4,
            config: &10,
        });
        assert_eq!((got.carry, got.next_wake_ms), (5, Some(1_010)));
    }

    #[test_id(tdmk2t6)]
    #[test]
    fn a_store_call_carries_its_argv_whole_and_the_argv_reads_back_from_its_input() {
        let argv = ["unhold", "sp-a b", "wait", "reconciler"];
        let request = Request::store_call("row:1", &argv, 5_000);
        assert_eq!(
            (
                request.name.as_str(),
                request.key.as_str(),
                request.deadline_ms
            ),
            (STORE_CALL, "row:1", 5_000)
        );
        assert_eq!(
            store_argv(&request.input),
            Some(argv.map(String::from).to_vec())
        );
        assert_eq!(store_argv(r#"{"argv":[1]}"#), None);
        assert_eq!(store_argv("not json"), None);
    }

    #[test_id(tt64x7u)]
    #[test]
    fn a_declared_key_reads_as_a_positive_number_and_anything_else_is_refused_by_name() {
        let values = Values::of([("A", " 7 "), ("B", "0"), ("C", "x")]);
        assert_eq!(values.positive::<u64>("A"), Ok(7));
        for key in ["B", "C", "D"] {
            let why = values.positive::<u64>(key).unwrap_err();
            assert!(why.contains(key), "{why}");
        }
        assert_eq!(Idle::configure(&Values::of([("STEP_MS", "5")])), Ok(5));
    }

    #[test_id(tq5avb2)]
    #[test]
    fn a_published_fact_is_read_by_its_name_and_a_missing_or_unreadable_one_is_refused_by_name() {
        let facts = Facts {
            published: [
                ("sweep.x".to_string(), "[1,2]".to_string()),
                ("sweep.y".to_string(), "no".to_string()),
            ]
            .into(),
            ..Facts::default()
        };
        assert_eq!(facts.published::<Vec<u8>>("sweep.x"), Ok(vec![1, 2]));
        for missing in ["sweep.z", "sweep.y"] {
            let why = facts.published::<Vec<u8>>(missing).unwrap_err();
            assert!(why.contains(missing), "{why}");
        }
        assert_eq!(
            Ask::Published { fact: "sweep.x" }.published(),
            Some("sweep.x")
        );
    }

    #[test_id(t0edqlf)]
    #[test]
    fn a_fact_a_turn_cannot_read_is_kept_under_its_turn_only_while_watched() {
        let facts = Facts {
            published: [("sweep.y".to_string(), "no".to_string())].into(),
            ..Facts::default()
        };
        let _ = in_turn("task.a", || facts.published::<Vec<u8>>("sweep.y"));
        let watch = watch_unread();
        let _ = in_turn("task.a", || facts.published::<Vec<u8>>("sweep.y"));
        let _ = in_turn("task.b", || facts.published::<Vec<u8>>("sweep.missing"));
        let kept = watch.take();
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(
            (kept[0].turn.as_str(), kept[0].fact.as_str()),
            ("task.a", "sweep.y")
        );
        let _ = facts.published::<Vec<u8>>("sweep.y");
        let dropped = watch_unread();
        drop(dropped);
        let _ = in_turn("task.a", || facts.published::<Vec<u8>>("sweep.y"));
        assert_eq!(watch_unread().take(), [], "a dropped watch keeps nothing");
    }
}
