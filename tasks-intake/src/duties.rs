//! # duties — contract
//!
//! Contract page: `wiki/projects/spira/designs/tasks/duties.md`.
//!
//! Tells a duty's owner once when the fact the duty names becomes true, and publishes it retained
//! on `duty/<owner>/<id>`. Each fact is read from its decider, never from a topic:
//!
//! | Condition | Decided by | Wakes on |
//! |---|---|---|
//! | `item-state=<S>` | bead machine | `lifecycle/` |
//! | `round-finished=<repo>` | batch machine: no batch OPEN, CI_RUNNING, GREEN, ATTRIBUTING or REBUILDING | `batches/` |
//! | `fleet-idle` | bead machine (no WORKING row, any persona) and batch machine (no open round) | `lifecycle/`, `batches/` |
//! | `release-active=<release>` | `release`'s `current` link: its name or commit | the link |
//! | `item-live` | the link: the active release's last [`ITEM_WINDOW`] commits name the item | the link |
//!
//! A moved input looks up the WAITING duties on the facts it can move, one lookup per fact; a duty
//! added or changed is judged alone; a run delivered nothing reads every WAITING duty once. At its
//! deadline a duty still open is marked overdue, its topic says OVERDUE, and the operator is
//! mailed once. A duty added or changed has its topic set from the row as read, without mail; a DONE
//! or WITHDRAWN duty's topic is cleared. The one [`DEADLINE`] timer is armed for the nearest
//! deadline; there is no period.
//!
//! | Effect | Class | Does |
//! |---|---|---|
//! | `duties.look` | store | reads the facts and duties the moved inputs name, the catch-up, or the deadlines passed |
//! | `duties.mark-due` | store | `spira-lc mark-duty <id> --as due` |
//! | `duties.mark-overdue` | store | `spira-lc mark-duty <id> --as overdue` |
//! | `duties.mail` | host | one operator mail for a duty that moved to overdue |
//!
//! `watch.publish` (shared) sets or clears the topic. A mark the machine refuses changes nothing.

use crate::Host;
use std::collections::{BTreeMap, BTreeSet};
use task_kernel::Settings;

use runtime::engine::{STORE_KEYS_OVERFLOW, STORE_KEY_PREFIX};
use runtime::event::*;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spira_store::lc_call::LcClient;

use task_kernel::answers::{answered_spec, WATCH_PUBLISH};
use task_kernel::watch_topics::{key, Change};

pub const NAME: &str = "duties";
pub const STREAM: &str = "task.duties";
pub const TICK: EventKindTag = "duties.tick";
pub const DEADLINE: EventKindTag = "duties.deadline";
pub const LOOK: &str = "duties.look";
pub const MARK_DUE: &str = "duties.mark-due";
pub const MARK_OVERDUE: &str = "duties.mark-overdue";
pub const MAIL: &str = "duties.mail";
pub const EFFECTS: &[&str] = &[LOOK, MARK_DUE, MARK_OVERDUE, MAIL, WATCH_PUBLISH];
pub const READS: &[&str] = &["lifecycle/", "duties/", "batches/"];
pub const KEYS: &[&str] = &["SPIRA_RELEASES"];
/// The most recent commits of the active release read for the items it names: one `git log`.
pub const ITEM_WINDOW: usize = 5_000;

/// What the look's `show`, `list --batches` and `list --state WORKING` read besides the state it decides from: a duty's item row and each round member's title.
pub const LOOKS: &[&str] = &["deliveries/", "locks/lifecycle/", "planning/", "readiness/"];

const BOOT: &str = "boot";
const LOOK_DEADLINE_MS: u64 = 30_000;
const ACT_DEADLINE_MS: u64 = 15_000;
const PUBLISH_DEADLINE_MS: u64 = 10_000;
const LIFECYCLE: &str = "lifecycle/";
const DUTIES: &str = "duties/";
const BATCHES: &str = "batches/";
const PAGE: &str = "500";
/// The most duties one read of the deadlines marks overdue; the rest follow on the next look.
const OVERDUE_BATCH: usize = 200;
pub const OPERATOR_FROM: &str = "Duties <duties@spira>";

/// A duty as `spira-lc` answers it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Duty {
    pub duty_id: String,
    pub owner: String,
    pub item: Option<String>,
    pub condition: Option<String>,
    /// Epoch seconds.
    pub deadline: i64,
    pub text: String,
    pub state: String,
    pub overdue: bool,
    pub version: u64,
}

impl Duty {
    /// The `item-state` argument of a duty waiting on its item's state.
    fn item_state(&self) -> Option<&str> {
        if self.state != "WAITING" {
            return None;
        }
        self.condition.as_deref()?.strip_prefix("item-state=")
    }

    /// The condition of a duty waiting on one of the facts other than an item's state.
    fn fact(&self) -> Option<Fact<'_>> {
        if self.state != "WAITING" {
            return None;
        }
        let spec = self.condition.as_deref()?;
        let (name, arg) = spec
            .split_once('=')
            .map_or((spec, None), |(n, a)| (n, Some(a)));
        match (name, arg) {
            ("round-finished", Some(repo)) => Some(Fact::RoundFinished(repo)),
            ("fleet-idle", None) => Some(Fact::FleetIdle),
            ("release-active", Some(release)) => Some(Fact::ReleaseActive(release)),
            ("item-live", None) => self.item.as_deref().map(Fact::ItemLive),
            _ => None,
        }
    }

    fn closed(&self) -> bool {
        self.state == "DONE" || self.state == "WITHDRAWN"
    }

    /// The topic an open duty holds as read; none for a closed duty or a WAITING one not overdue.
    fn open_topic(&self) -> Option<Value> {
        match (self.closed(), self.overdue, self.state.as_str()) {
            (true, ..) => None,
            (_, true, _) => Some(self.topic_value("OVERDUE")),
            (_, _, "DUE") => Some(self.topic_value("DUE")),
            _ => None,
        }
    }

    fn topic_value(&self, state: &str) -> Value {
        json!({ "state": state, "item": self.item, "deadline": self.deadline, "text": self.text })
    }
}

enum Fact<'a> {
    RoundFinished(&'a str),
    FleetIdle,
    ReleaseActive(&'a str),
    ItemLive(&'a str),
}

/// What [`LOOK`] is asked for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    /// Items whose lifecycle row moved.
    pub items: Vec<String>,
    /// Duties added or changed.
    pub duties: Vec<String>,
    /// Read the deadlines: the epoch second the duties overdue are counted at.
    pub now: Option<i64>,
    /// Read every WAITING duty: the restart's catch-up.
    pub catch_up: bool,
    /// Repositories with a batch row that moved.
    pub rounds: Vec<String>,
    /// A lifecycle row moved.
    pub sessions: bool,
    /// The `current` link moved.
    pub link: bool,
    /// The releases root the link is read in.
    pub releases: String,
}

impl Look {
    fn is_empty(&self) -> bool {
        self.items.is_empty()
            && self.duties.is_empty()
            && self.rounds.is_empty()
            && !self.link
            && !self.sessions
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ItemLook {
    pub item: String,
    /// The lifecycle state, when a duty is waiting on the item.
    pub state: Option<String>,
    /// The WAITING `item-state` duties on it.
    pub waiting: Vec<Duty>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DutyLook {
    pub duty: Duty,
    /// The lifecycle state of the item of a duty waiting on it.
    pub item_state: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Looked {
    pub items: Vec<ItemLook>,
    pub duties: Vec<DutyLook>,
    /// Duties open, not yet marked, whose deadline has passed.
    pub overdue: Vec<Duty>,
    /// The nearest deadline not yet passed, when the look read the deadlines.
    pub next_deadline: Option<i64>,
    /// Duties waiting on a fact other than an item's state, as the look judged them.
    pub judged: Vec<Judged>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Judged {
    pub duty: Duty,
    pub holds: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Marked {
    pub moved: bool,
    pub duty: Duty,
}

/// `releases` is the releases root whose `current` link the row wakes on.
#[derive(Default)]
pub struct Duties {
    pub releases: String,
}

/// The files the row wakes on: the `current` link.
pub fn files(s: &impl Settings) -> Vec<std::path::PathBuf> {
    s.task_config()
        .get("SPIRA_RELEASES")
        .map(|d| std::path::Path::new(d).join("current"))
        .into_iter()
        .collect()
}

/// The active release as its link names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Active {
    pub name: String,
    pub commit: String,
}

/// The release facts a look reads; the scheduler's is [`Disk`].
pub trait Releases {
    fn active(&self) -> Option<Active>;
    /// The item ids the commits of `commit` name, the last [`ITEM_WINDOW`] of them.
    fn items(&self, commit: &str) -> Result<BTreeSet<String>, String>;
    /// Whether any commit of `commit`'s whole history names `item`.
    fn names(&self, commit: &str, item: &str) -> Result<bool, String>;
}

pub struct Disk {
    pub releases: std::path::PathBuf,
    pub repo: std::path::PathBuf,
    pub git: GitRead,
}

/// Runs git in a directory and answers stdout on exit 0.
pub type GitRead = fn(&std::path::Path, &[&str]) -> Result<Vec<u8>, String>;

impl Releases for Disk {
    fn active(&self) -> Option<Active> {
        let link = self.releases.join("current");
        let name = std::fs::read_link(&link)
            .ok()?
            .to_string_lossy()
            .trim_end_matches('/')
            .rsplit('/')
            .next()?
            .to_string();
        let commit = release::manifest::Manifest::load(&link).ok()?.commit;
        Some(Active { name, commit })
    }

    fn items(&self, commit: &str) -> Result<BTreeSet<String>, String> {
        let out = (self.git)(
            &self.repo,
            &["log", &format!("-n{ITEM_WINDOW}"), "--format=%s", commit],
        )?;
        Ok(String::from_utf8_lossy(&out)
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .filter(|t| t.contains('-') && !t.starts_with('-'))
            .map(str::to_string)
            .collect())
    }

    fn names(&self, commit: &str, item: &str) -> Result<bool, String> {
        let out = (self.git)(
            &self.repo,
            &[
                "log",
                "-1",
                "--fixed-strings",
                &format!("--grep={item}"),
                "--format=%H",
                commit,
            ],
        )?;
        Ok(!out.is_empty())
    }
}

/// The items and duties the delivered keys name; a key of another shape names none.
pub fn moved_by(delivered: &[String]) -> Look {
    let mut look = Look::default();
    for k in delivered
        .iter()
        .filter_map(|d| d.strip_prefix(STORE_KEY_PREFIX))
    {
        if let Some(item) = k
            .strip_prefix(LIFECYCLE)
            .filter(|i| !i.is_empty() && !i.contains('/'))
        {
            look.items.push(item.to_string());
            look.sessions = true;
        } else if let Some(id) = k
            .strip_prefix(DUTIES)
            .filter(|i| !i.is_empty() && !i.contains('/'))
        {
            look.duties.push(id.to_string());
        } else if let Some(repo) = k
            .strip_prefix(BATCHES)
            .filter(|r| !r.ends_with("/progress"))
            .and_then(|r| r.split('/').next())
            .filter(|r| !r.is_empty())
        {
            if !look.rounds.iter().any(|r| r == repo) {
                look.rounds.push(repo.to_string());
            }
        }
    }
    look.link = delivered
        .iter()
        .any(|d| d.ends_with("/current") && !d.starts_with(STORE_KEY_PREFIX));
    look
}

fn spec(name: &str, key: String, input: &impl Serialize, deadline_ms: u64) -> EffectSpec {
    EffectSpec::keyed(
        name,
        key,
        serde_json::to_string(input).unwrap_or_default(),
        deadline_ms,
    )
}

fn publish(duty: &Duty, value: Option<Value>, at: u64) -> Command {
    let prefix = format!("duty/{}", duty.owner);
    let mut change: Change<Value> = Change {
        prefix: prefix.clone(),
        set: Default::default(),
        clear: vec![],
        seq: duty.version,
        event: None,
    };
    match value {
        Some(v) => drop(change.set.insert(duty.duty_id.clone(), v)),
        None => change.clear.push(duty.duty_id.clone()),
    }
    let input = serde_json::to_string(&change).unwrap_or_default();
    Command::Effect(EffectSpec::keyed(
        WATCH_PUBLISH,
        key(&prefix, &input, at),
        input,
        PUBLISH_DEADLINE_MS,
    ))
}

#[derive(Default)]
struct Plan {
    cmds: Vec<Command>,
    marked: BTreeSet<String>,
    evaluated: BTreeSet<String>,
    pairs: BTreeSet<(String, String)>,
}

impl Plan {
    fn evaluate(&mut self, d: &Duty, want: &str, holds: bool) {
        self.evaluated.insert(d.duty_id.clone());
        self.pairs
            .insert((d.item.clone().unwrap_or_default(), want.to_string()));
        if holds && self.marked.insert(d.duty_id.clone()) {
            self.cmds.push(Command::Effect(spec(
                MARK_DUE,
                format!("{NAME}/{}/due/{}", d.duty_id, d.version),
                d,
                ACT_DEADLINE_MS,
            )));
        }
    }
}

/// What a look calls for: the marks, the topics to clear, the timer, and how many duties and
/// distinct (item, argument) pairs it evaluated.
/// `held`: what this task last published on the duty's topic; `Some(None)` is a clear.
pub fn decide(
    looked: &Looked,
    at: u64,
    held: &dyn Fn(&Duty) -> Option<Option<Value>>,
) -> (Vec<Command>, usize, usize) {
    let mut plan = Plan::default();
    for i in &looked.items {
        for d in &i.waiting {
            if let Some(want) = d.item_state() {
                plan.evaluate(d, want, i.state.as_deref() == Some(want));
            }
        }
    }
    for j in &looked.judged {
        plan.evaluate(
            &j.duty,
            j.duty.condition.as_deref().unwrap_or_default(),
            j.holds,
        );
    }
    for l in &looked.duties {
        let want = l.duty.open_topic();
        let known = if l.duty.closed() {
            None
        } else {
            held(&l.duty).or_else(|| want.is_none().then_some(None))
        };
        if known.as_ref() != Some(&want) {
            plan.cmds.push(publish(&l.duty, want, at));
        }
        if let (false, Some(want)) = (l.duty.closed(), l.duty.item_state()) {
            plan.evaluate(&l.duty, want, l.item_state.as_deref() == Some(want));
        }
    }
    for d in &looked.overdue {
        plan.cmds.push(Command::Effect(spec(
            MARK_OVERDUE,
            format!("{NAME}/{}/overdue/{}", d.duty_id, d.version),
            d,
            ACT_DEADLINE_MS,
        )));
    }
    if let Some(next) = looked.next_deadline {
        plan.cmds.push(Command::Timer {
            at: (next.max(0) as u64 * 1000).max(at + 1000),
            kind: EventKind::new(DEADLINE, ""),
        });
    }
    (plan.cmds, plan.evaluated.len(), plan.pairs.len())
}

impl Duties {
    pub fn registration(self) -> Registration {
        Registration::new(NAME, self)
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("duties/boot", STREAM, EventKind::new(TICK, BOOT))
    }
}

impl Handler for Duties {
    fn interests(&self) -> &[EventKindTag] {
        &[
            TICK,
            DEADLINE,
            EFFECT_SUCCEEDED,
            EFFECT_FAILED,
            EFFECT_TIMED_OUT,
        ]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        let look = |look: Look| {
            vec![Command::Probe(spec(
                LOOK,
                format!("{NAME}/look/{}", ev.id.0),
                &Look {
                    releases: self.releases.clone(),
                    ..look
                },
                LOOK_DEADLINE_MS,
            ))]
        };
        let now = Some((ev.at / 1000) as i64);
        match ev.kind.tag.as_str() {
            TICK if ev.stream.0 == STREAM => {
                if ctx.delivered().is_empty()
                    || ctx.delivered().iter().any(|d| d == STORE_KEYS_OVERFLOW)
                {
                    return look(Look {
                        now,
                        catch_up: true,
                        ..Look::default()
                    });
                }
                let moved = moved_by(ctx.delivered());
                if moved.is_empty() {
                    return vec![];
                }
                look(moved)
            }
            DEADLINE if ev.stream.0 == STREAM => look(Look {
                now,
                ..Look::default()
            }),
            EFFECT_SUCCEEDED => {
                let Some(asked) = answered_spec(view, ev)
                    .filter(|s| s.name == LOOK || s.name == MARK_DUE || s.name == MARK_OVERDUE)
                else {
                    return vec![];
                };
                if asked.name == LOOK {
                    let Ok(looked) = serde_json::from_str::<Looked>(&ev.kind.body) else {
                        return vec![];
                    };
                    let (cmds, evaluated, pairs) =
                        decide(&looked, ev.at, &|d| published(view, ev, d));
                    ctx.event().set("duties.evaluated", evaluated);
                    ctx.event().set("duties.pairs", pairs);
                    return cmds;
                }
                let Ok(marked) = serde_json::from_str::<Marked>(&ev.kind.body) else {
                    return vec![];
                };
                if !marked.moved {
                    return vec![];
                }
                if asked.name == MARK_DUE {
                    return vec![publish(
                        &marked.duty,
                        Some(marked.duty.topic_value("DUE")),
                        ev.at,
                    )];
                }
                vec![
                    publish(
                        &marked.duty,
                        Some(marked.duty.topic_value("OVERDUE")),
                        ev.at,
                    ),
                    Command::Effect(spec(
                        MAIL,
                        format!("{NAME}/{}/mail", marked.duty.duty_id),
                        &marked.duty,
                        ACT_DEADLINE_MS,
                    )),
                ]
            }
            _ => vec![],
        }
    }
}

/// The latest value this task's stream published on `duty`'s topic, read from its own journal.
fn published(view: &Projection, ev: &Event, duty: &Duty) -> Option<Option<Value>> {
    let prefix = format!("duty/{}", duty.owner);
    view.events(&ev.stream)
        .iter()
        .rev()
        .filter(|e| e.kind.tag == EFFECT_REQUESTED)
        .find_map(|e| {
            let spec: EffectSpec = serde_json::from_value(
                serde_json::from_str::<Value>(&e.kind.body).ok()?["spec"].clone(),
            )
            .ok()?;
            if spec.name != WATCH_PUBLISH {
                return None;
            }
            let mut change: Change<Value> = serde_json::from_str(&spec.input).ok()?;
            if change.prefix != prefix {
                return None;
            }
            change
                .set
                .remove(&duty.duty_id)
                .map(Some)
                .or_else(|| change.clear.contains(&duty.duty_id).then_some(None))
        })
}

fn answer(lc: &LcClient, argv: &[&str]) -> Result<Value, String> {
    let out = lc
        .answer(argv)
        .map_err(|e| format!("{}: {e}", argv.join(" ")))?;
    serde_json::from_str(&out).map_err(|e| format!("{}: {e}", argv.join(" ")))
}

fn duties_of(v: &Value) -> Vec<Duty> {
    v["duties"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| serde_json::from_value(d.clone()).ok())
        .collect()
}

fn lifecycle_state(lc: &LcClient, item: &str) -> Result<Option<String>, String> {
    let shown = answer(lc, &["show", item])?; // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
    Ok(shown["bead"]["state"].as_str().map(str::to_string))
}

fn waiting_on(lc: &LcClient, item: &str) -> Result<ItemLook, String> {
    let mut waiting = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let mut argv = vec![
            "list-duties",
            "--item",
            item,
            "--state",
            "WAITING",
            "--limit",
            "500",
        ];
        argv.extend(after.as_deref().into_iter().flat_map(|a| ["--after", a]));
        let page = answer(lc, &argv)?;
        waiting.extend(
            duties_of(&page)
                .into_iter()
                .filter(|d| d.item_state().is_some()),
        );
        match page["next"].as_str() {
            Some(next) => after = Some(next.to_string()),
            None => break,
        }
    }
    let state = if waiting.is_empty() {
        None
    } else {
        lifecycle_state(lc, item)?
    };
    Ok(ItemLook {
        item: item.to_string(),
        state,
        waiting,
    })
}

/// What one look has read of the fleet and the release, each at most once.
struct Facts<'a> {
    lc: &'a LcClient,
    rel: &'a dyn Releases,
    rounds: Option<BTreeMap<String, usize>>,
    working: Option<bool>,
    active: Option<Option<Active>>,
    items: Option<Result<BTreeSet<String>, String>>,
}

impl Facts<'_> {
    fn open_rounds(&mut self) -> Result<&BTreeMap<String, usize>, String> {
        if self.rounds.is_none() {
            let listed = answer(self.lc, &["list", "--batches", "--window", "1"])?; // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
            let mut by = BTreeMap::new();
            for b in listed.as_array().into_iter().flatten() {
                let (Some(repo), Some(state)) = (b["repo"].as_str(), b["state"].as_str()) else {
                    continue;
                };
                if matches!(
                    state,
                    "OPEN" | "CI_RUNNING" | "GREEN" | "ATTRIBUTING" | "REBUILDING"
                ) {
                    *by.entry(repo.to_string()).or_default() += 1;
                }
            }
            self.rounds = Some(by);
        }
        Ok(self.rounds.get_or_insert_with(Default::default))
    }

    fn working(&mut self) -> Result<bool, String> {
        if self.working.is_none() {
            let rows = answer(self.lc, &["list", "--state", "WORKING", "--limit", "1"])?; // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
            self.working = Some(!rows.as_array().is_none_or(Vec::is_empty));
        }
        Ok(self.working.unwrap_or_default())
    }

    fn active(&mut self) -> Option<Active> {
        self.active.get_or_insert_with(|| self.rel.active()).clone()
    }

    /// `deep`: a duty judged alone, whose item may have landed before the window.
    fn item_live(&mut self, item: &str, deep: bool) -> Result<bool, String> {
        let Some(active) = self.active() else {
            return Ok(false);
        };
        let items = self
            .items
            .get_or_insert_with(|| self.rel.items(&active.commit));
        if items.as_ref().map_err(Clone::clone)?.contains(item) {
            return Ok(true);
        }
        if deep {
            self.rel.names(&active.commit, item)
        } else {
            Ok(false)
        }
    }

    fn holds(&mut self, fact: Fact, deep: bool) -> Result<bool, String> {
        Ok(match fact {
            Fact::RoundFinished(repo) => !self.open_rounds()?.contains_key(repo),
            Fact::FleetIdle => self.open_rounds()?.is_empty() && !self.working()?,
            Fact::ReleaseActive(release) => self
                .active()
                .is_some_and(|a| a.name == release || a.commit == release),
            Fact::ItemLive(item) => self.item_live(item, deep)?,
        })
    }
}

fn lc<E: Host>(e: &E) -> spira_store::lc_call::LcClient {
    spira_store::lc_call::LcClient::socket(e.lc_socket())
}

/// [`look`] on the scheduler's own store and disk.
pub fn run_look<E: Host + Needs>(e: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
    let ask: Look =
        serde_json::from_str(&spec.input).map_err(|e| format!("{LOOK}: bad input: {e}"))?;
    let repo = e.home_repo_root().unwrap_or_default();
    look(
        &lc(e),
        &spec.input,
        &Disk {
            releases: ask.releases.into(),
            repo: repo.into(),
            git: E::git_read,
        },
    )
}

/// Every WAITING duty `list-duties` answers for `extra`, page by page.
fn waiting(lc: &LcClient, extra: &[&str]) -> Result<Vec<Duty>, String> {
    let mut out = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let mut argv = vec!["list-duties", "--state", "WAITING", "--limit", PAGE];
        argv.extend(extra);
        argv.extend(after.as_deref().into_iter().flat_map(|a| ["--after", a]));
        let page = answer(lc, &argv)?;
        out.extend(duties_of(&page));
        match page["next"].as_str() {
            Some(next) => after = Some(next.to_string()),
            None => return Ok(out),
        }
    }
}

/// The runner of [`LOOK`]; `rel` answers the active release.
pub fn look(lc: &LcClient, input: &str, rel: &dyn Releases) -> Result<String, String> {
    let ask: Look = serde_json::from_str(input).map_err(|e| format!("{LOOK}: bad input: {e}"))?;
    let mut out = Looked::default();
    let mut items: BTreeSet<String> = ask.items.iter().cloned().collect();
    let mut facts = Facts {
        lc,
        rel,
        rounds: None,
        working: None,
        active: None,
        items: None,
    };
    let mut judge: BTreeMap<String, Duty> = BTreeMap::new();
    let mut alone: BTreeSet<String> = BTreeSet::new();
    if ask.catch_up {
        for d in waiting(lc, &[])? {
            if d.item_state().is_some() {
                items.extend(d.item.clone());
            } else if d.fact().is_some() {
                judge.insert(d.duty_id.clone(), d);
            }
        }
    } else {
        for repo in &ask.rounds {
            judge.extend(
                waiting(lc, &["--condition", &format!("round-finished={repo}")])?
                    .into_iter()
                    .map(|d| (d.duty_id.clone(), d)),
            );
        }
        if ask.sessions || !ask.rounds.is_empty() {
            judge.extend(
                waiting(lc, &["--condition", "fleet-idle"])?
                    .into_iter()
                    .map(|d| (d.duty_id.clone(), d)),
            );
        }
        if ask.link {
            for name in ["release-active", "item-live"] {
                judge.extend(
                    waiting(lc, &["--condition", name])?
                        .into_iter()
                        .map(|d| (d.duty_id.clone(), d)),
                );
            }
        }
    }
    for item in &items {
        let l = waiting_on(lc, item)?;
        if !l.waiting.is_empty() {
            out.items.push(l);
        }
    }
    for id in ask.duties.iter().collect::<BTreeSet<_>>() {
        let shown = answer(lc, &["show-duty", id]);
        let Ok(shown) = shown else { continue };
        let Ok(duty) = serde_json::from_value::<Duty>(shown) else {
            continue;
        };
        if duty.fact().is_some() {
            alone.insert(duty.duty_id.clone());
            out.duties.push(DutyLook {
                duty: duty.clone(),
                item_state: None,
            });
            judge.insert(duty.duty_id.clone(), duty);
            continue;
        }
        let item_state = match (duty.item_state(), duty.item.as_deref()) {
            (Some(_), Some(item)) => lifecycle_state(lc, item)?,
            _ => None,
        };
        out.duties.push(DutyLook { duty, item_state });
    }
    for duty in judge.into_values() {
        let Some(fact) = duty.fact() else { continue };
        let holds = facts.holds(fact, alone.contains(&duty.duty_id))?;
        out.judged.push(Judged { duty, holds });
    }
    if let Some(now) = ask.now {
        let listed = answer(
            lc,
            &[
                "duty-deadlines",
                "--limit",
                &(OVERDUE_BATCH + 1).to_string(),
            ],
        )?;
        let all = duties_of(&listed);
        let (passed, ahead): (Vec<Duty>, Vec<Duty>) =
            all.into_iter().partition(|d| d.deadline <= now);
        out.next_deadline = if passed.len() > OVERDUE_BATCH {
            Some(now)
        } else {
            ahead.first().map(|d| d.deadline)
        };
        out.overdue = passed.into_iter().take(OVERDUE_BATCH).collect();
    } else if !ask.duties.is_empty() {
        let listed = answer(lc, &["duty-deadlines", "--limit", "1"])?;
        out.next_deadline = duties_of(&listed).first().map(|d| d.deadline);
    }
    serde_json::to_string(&out).map_err(|e| e.to_string())
}

/// The runner of [`MARK_DUE`]: the duty as the machine now holds it, and whether this call moved it.
pub fn mark_due(lc: &LcClient, input: &str) -> Result<String, String> {
    mark(lc, input, "due")
}

/// The runner of [`MARK_OVERDUE`].
pub fn mark_overdue(lc: &LcClient, input: &str) -> Result<String, String> {
    mark(lc, input, "overdue")
}

/// The runner of [`MAIL`]: `send` is the operator mail.
pub fn mail(
    input: &str,
    send: &dyn Fn(&str, &str) -> Result<String, String>,
) -> Result<String, String> {
    let d: Duty = serde_json::from_str(input).map_err(|e| format!("bad input: {e}"))?;
    let item = d
        .item
        .as_deref()
        .map(|i| format!(" on {i}"))
        .unwrap_or_default();
    send(
        &format!("Duty overdue: {}{item}", d.duty_id),
        &format!(
            "{} owes: {}\nDeadline passed at {}; state {}.\n",
            d.owner,
            d.text,
            duty::instant::utc(d.deadline),
            d.state
        ),
    )
}

fn mark(lc: &LcClient, input: &str, as_: &str) -> Result<String, String> {
    let duty: Duty = serde_json::from_str(input).map_err(|e| format!("bad input: {e}"))?;
    let reply = lc
        .call(&["mark-duty", &duty.duty_id, "--as", as_])
        .map_err(|e| format!("mark-duty {}: {e}", duty.duty_id))?;
    let (moved, row) = match reply.code {
        0 => (
            true,
            serde_json::from_str::<Duty>(&reply.out).map_err(|e| e.to_string())?,
        ),
        spira_store::lc_call::REFUSED => (false, duty),
        _ => return Err(format!("mark-duty {}: {}", duty.duty_id, reply.why())),
    };
    serde_json::to_string(&Marked { moved, duty: row }).map_err(|e| e.to_string())
}

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    /// The checkout of the home repository, from the repo map.
    fn home_repo_root(&self) -> Result<String, String>;
    /// Runs git read-only in a directory and answers stdout on exit 0.
    fn git_read(dir: &std::path::Path, args: &[&str]) -> Result<Vec<u8>, String>;
    fn operator_alert(&self, from: &str, subject: &str, body: &str) -> Result<String, String>;
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host + Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: READS,
            looks: LOOKS,
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: Duties::boot,
        cadence_ms: |_| 1_000,
        files: files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[
            (LOOK, run_look),
            (MARK_DUE, |e, _, s| mark_due(&lc(e), &s.input)),
            (MARK_OVERDUE, |e, _, s| mark_overdue(&lc(e), &s.input)),
            (MAIL, |e, _, s| {
                mail(&s.input, &|subject, body| {
                    e.operator_alert(OPERATOR_FROM, subject, body)
                })
            }),
        ],
        keys: &[KEYS],
        wake: |_, w| runtime::Wake { keys: true, ..w },
        build: |s| {
            Duties {
                releases: s
                    .task_config()
                    .get("SPIRA_RELEASES")
                    .cloned()
                    .unwrap_or_default(),
            }
            .registration()
        },
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("duties.look", runtime::pools::EffectClass::Store),
    ("duties.mail", runtime::pools::EffectClass::Host),
    ("duties.mark-due", runtime::pools::EffectClass::Store),
    ("duties.mark-overdue", runtime::pools::EffectClass::Store),
];

#[cfg(test)]
impl Needs for crate::tests::Nowhere {
    fn home_repo_root(&self) -> Result<String, String> {
        unreachable!("no row is run here")
    }
    fn git_read(_: &std::path::Path, _: &[&str]) -> Result<Vec<u8>, String> {
        unreachable!("no row is run here")
    }
    fn operator_alert(&self, _: &str, _: &str, _: &str) -> Result<String, String> {
        unreachable!("no row is run here")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn duty(id: &str, state: &str, condition: Option<&str>) -> Duty {
        Duty {
            duty_id: id.into(),
            owner: "o".into(),
            item: Some("it".into()),
            condition: condition.map(String::from),
            deadline: 1_000,
            text: "do it".into(),
            state: state.into(),
            overdue: false,
            version: 3,
        }
    }

    fn waiting_on(id: &str, state: &str) -> Duty {
        duty(id, "WAITING", Some(&format!("item-state={state}")))
    }

    fn nothing_held(_: &Duty) -> Option<Option<Value>> {
        None
    }

    fn names(cmds: &[Command]) -> Vec<(&str, &str)> {
        cmds.iter()
            .filter_map(|c| match c {
                Command::Effect(e) | Command::Probe(e) => Some((e.name.as_str(), e.key.as_str())),
                _ => None,
            })
            .collect()
    }

    fn event(stream: &str, tag: &str, body: &str, at: u64, id: &str, cause: Option<&str>) -> Event {
        Event {
            id: EventId(id.into()),
            stream: StreamKey(stream.into()),
            kind: EventKind::new(tag, body),
            at,
            cause: cause.map(|c| EventId(c.into())),
            correlation: CorrelationId("c".into()),
        }
    }

    fn requested(id: &str, spec: &EffectSpec) -> Event {
        let body = serde_json::json!({ "stream": STREAM, "spec": spec }).to_string();
        event(STREAM, EFFECT_REQUESTED, &body, 1, id, None)
    }

    fn task() -> Duties {
        Duties {
            releases: "rel-dir".into(),
        }
    }

    fn heard(ev: &Event, delivered: &[&str]) -> Vec<Command> {
        let mut view = Projection::default();
        view.push(ev);
        let ctx =
            Ctx::new(ev.at, 1).with_delivered(delivered.iter().map(|d| d.to_string()).collect());
        task().handle(&ctx, &view, ev)
    }

    fn answered(asked: EffectSpec, body: &str, at: u64) -> Vec<Command> {
        let ev = event(STREAM, EFFECT_SUCCEEDED, body, at, "ans", Some("req"));
        let mut view = Projection::default();
        view.push(&requested("req", &asked));
        view.push(&ev);
        task().handle(&Ctx::new(at, 1), &view, &ev)
    }

    fn look_of(cmds: &[Command]) -> Look {
        let [Command::Probe(p)] = cmds else {
            panic!("expected one probe")
        };
        assert_eq!((p.name.as_str(), p.deadline_ms), (LOOK, LOOK_DEADLINE_MS));
        serde_json::from_str(&p.input).unwrap()
    }

    fn key_of(k: &str) -> String {
        format!("{STORE_KEY_PREFIX}{k}")
    }

    #[test_id(th0djk3)]
    #[test]
    fn a_lifecycle_key_names_its_item_and_a_duty_key_its_duty_and_other_shapes_name_none() {
        let look = moved_by(&[
            key_of("lifecycle/bd-1"),
            key_of("lifecycle/bd-1/extra"),
            key_of("lifecycle/"),
            key_of("duties/d-9"),
            key_of("duties/a/b"),
            key_of("planning/x"),
            "lifecycle/bd-2".into(),
        ]);
        assert_eq!(look.items, ["bd-1"]);
        assert!(look.sessions);
        assert_eq!(look.duties, ["d-9"]);
        assert!(look.rounds.is_empty() && !look.link);
    }

    #[test_id(ttv363k)]
    #[test]
    fn a_batch_key_names_its_repository_once_and_a_progress_key_names_none() {
        let look = moved_by(&[
            key_of("batches/r1/b1"),
            key_of("batches/r1/b2"),
            key_of("batches/r2/progress"),
            key_of("batches//b"),
        ]);
        assert_eq!(look.rounds, ["r1"]);
        assert!(!look.sessions);
    }

    #[test_id(t7gd4nk)]
    #[test]
    fn a_moved_current_link_outside_the_store_is_the_link_and_a_store_key_ending_in_it_is_not() {
        assert!(moved_by(&["rel-dir/current".into()]).link);
        assert!(!moved_by(&[key_of("planning/current")]).link);
        assert!(moved_by(&[]).is_empty());
    }

    #[test_id(tajvcc5)]
    #[test]
    fn a_waiting_duty_reads_its_condition_as_an_item_state_or_one_of_the_facts() {
        assert_eq!(waiting_on("a", "LANDED").item_state(), Some("LANDED"));
        assert_eq!(
            duty("a", "DUE", Some("item-state=LANDED")).item_state(),
            None
        );
        assert!(matches!(
            duty("a", "WAITING", Some("fleet-idle")).fact(),
            Some(Fact::FleetIdle)
        ));
        assert!(matches!(
            duty("a", "WAITING", Some("round-finished=r")).fact(),
            Some(Fact::RoundFinished("r"))
        ));
        assert!(matches!(
            duty("a", "WAITING", Some("release-active=v1")).fact(),
            Some(Fact::ReleaseActive("v1"))
        ));
        assert!(matches!(
            duty("a", "WAITING", Some("item-live")).fact(),
            Some(Fact::ItemLive("it"))
        ));
        assert!(duty("a", "WAITING", Some("fleet-idle=x")).fact().is_none());
        assert!(duty("a", "WAITING", Some("nonsense")).fact().is_none());
        assert!(duty("a", "DUE", Some("fleet-idle")).fact().is_none());
    }

    #[test_id(tjuvb18)]
    #[test]
    fn an_open_duty_holds_a_topic_only_when_due_or_overdue() {
        let mut d = duty("a", "DUE", None);
        assert_eq!(d.open_topic().unwrap()["state"], "DUE");
        d.state = "WAITING".into();
        assert_eq!(d.open_topic(), None);
        d.overdue = true;
        assert_eq!(d.open_topic().unwrap()["state"], "OVERDUE");
        d.state = "DONE".into();
        assert_eq!(d.open_topic(), None);
        d.state = "WITHDRAWN".into();
        assert_eq!(d.open_topic(), None);
    }

    #[test_id(t7lbasj)]
    #[test]
    fn a_duty_waiting_on_an_item_state_the_item_has_reached_is_marked_due_once_under_its_version() {
        let looked = Looked {
            items: vec![ItemLook {
                item: "it".into(),
                state: Some("LANDED".into()),
                waiting: vec![waiting_on("d1", "LANDED"), waiting_on("d2", "DROPPED")],
            }],
            ..Looked::default()
        };
        let (cmds, evaluated, pairs) = decide(&looked, 5_000, &nothing_held);
        assert_eq!(names(&cmds), [(MARK_DUE, "duties/d1/due/3")]);
        assert_eq!((evaluated, pairs), (2, 2));
    }

    #[test_id(tyihxkj)]
    #[test]
    fn a_duty_both_in_the_item_list_and_the_duty_list_is_marked_due_once() {
        let d = waiting_on("d1", "LANDED");
        let looked = Looked {
            items: vec![ItemLook {
                item: "it".into(),
                state: Some("LANDED".into()),
                waiting: vec![d.clone()],
            }],
            duties: vec![DutyLook {
                duty: d,
                item_state: Some("LANDED".into()),
            }],
            ..Looked::default()
        };
        let (cmds, evaluated, pairs) = decide(&looked, 5_000, &nothing_held);
        let marks = names(&cmds)
            .into_iter()
            .filter(|(n, _)| *n == MARK_DUE)
            .count();
        assert_eq!((marks, evaluated, pairs), (1, 1, 1));
    }

    #[test_id(trskzck)]
    #[test]
    fn a_duty_waiting_on_a_fact_is_marked_due_only_when_the_look_judged_the_fact_to_hold() {
        let judged = |holds| Looked {
            judged: vec![Judged {
                duty: duty("d1", "WAITING", Some("fleet-idle")),
                holds,
            }],
            ..Looked::default()
        };
        assert_eq!(
            names(&decide(&judged(true), 0, &nothing_held).0),
            [(MARK_DUE, "duties/d1/due/3")]
        );
        let (cmds, evaluated, _) = decide(&judged(false), 0, &nothing_held);
        assert!(cmds.is_empty());
        assert_eq!(evaluated, 1);
    }

    #[test_id(tq3y40p)]
    #[test]
    fn an_overdue_duty_is_published_when_the_topic_does_not_hold_it_and_not_when_it_does() {
        let mut d = duty("d1", "DUE", None);
        d.overdue = true;
        let looked = Looked {
            duties: vec![DutyLook {
                duty: d.clone(),
                item_state: None,
            }],
            ..Looked::default()
        };
        let (cmds, ..) = decide(&looked, 7_000, &nothing_held);
        assert_eq!(names(&cmds)[0].0, WATCH_PUBLISH);
        let held = d.open_topic();
        let (cmds, ..) = decide(&looked, 7_000, &|_| Some(held.clone()));
        assert!(cmds.is_empty());
    }

    #[test_id(tsdlzcm)]
    #[test]
    fn a_closed_duty_has_its_topic_cleared_whatever_the_task_last_published_for_it() {
        let cleared = |held: Option<Option<Value>>| {
            let looked = Looked {
                duties: vec![DutyLook {
                    duty: duty("d1", "DONE", None),
                    item_state: None,
                }],
                ..Looked::default()
            };
            let (cmds, ..) = decide(&looked, 0, &move |_| held.clone());
            let [Command::Effect(e)] = &cmds[..] else {
                panic!("expected one publish")
            };
            assert_eq!(e.name, WATCH_PUBLISH);
            let change: Change<Value> = serde_json::from_str(&e.input).unwrap();
            assert_eq!(change.clear, ["d1"]);
            assert!(change.set.is_empty());
        };
        cleared(None);
        cleared(Some(Some(json!({"state": "DUE"}))));
    }

    #[test_id(tlshfo2)]
    #[test]
    fn a_topic_that_holds_the_wrong_value_is_replaced_with_the_open_one() {
        let looked = Looked {
            duties: vec![DutyLook {
                duty: duty("d1", "DUE", None),
                item_state: None,
            }],
            ..Looked::default()
        };
        let stale = Some(Some(json!({"state": "OVERDUE"})));
        let (cmds, ..) = decide(&looked, 0, &|_| stale.clone());
        assert_eq!(names(&cmds)[0].0, WATCH_PUBLISH);
    }

    #[test_id(tarwfgu)]
    #[test]
    fn each_overdue_duty_is_marked_under_its_version_and_the_next_deadline_arms_a_timer_a_second_on_at_least(
    ) {
        let looked = Looked {
            overdue: vec![duty("d1", "DUE", None)],
            next_deadline: Some(10),
            ..Looked::default()
        };
        let (cmds, ..) = decide(&looked, 50_000, &nothing_held);
        assert_eq!(names(&cmds), [(MARK_OVERDUE, "duties/d1/overdue/3")]);
        assert!(matches!(&cmds[1], Command::Timer { at: 51_000, kind } if kind.tag == DEADLINE));
        let later = Looked {
            next_deadline: Some(900),
            ..Looked::default()
        };
        assert!(matches!(
            &decide(&later, 50_000, &nothing_held).0[0],
            Command::Timer { at: 900_000, .. }
        ));
        assert!(decide(&Looked::default(), 0, &nothing_held).0.is_empty());
    }

    #[test_id(tr0kgum)]
    #[test]
    fn a_boot_tick_with_nothing_delivered_looks_at_every_waiting_duty_and_the_deadlines() {
        let out = heard(&event(STREAM, TICK, "boot", 90_500, "t", None), &[]);
        let look = look_of(&out);
        assert!(look.catch_up);
        assert_eq!(look.now, Some(90));
        assert_eq!(look.releases, "rel-dir");
        assert_eq!(names(&out)[0].1, "duties/look/t");
    }

    #[test_id(tdwyyfm)]
    #[test]
    fn a_tick_after_the_store_keys_overflowed_catches_up_like_a_boot() {
        let out = heard(
            &event(STREAM, TICK, "", 1_000, "t", None),
            &[STORE_KEYS_OVERFLOW],
        );
        assert!(look_of(&out).catch_up);
    }

    #[test_id(to5p7bm)]
    #[test]
    fn a_tick_that_delivered_a_moved_item_looks_at_that_item_only() {
        let k = key_of("lifecycle/bd-1");
        let out = heard(&event(STREAM, TICK, "", 1_000, "t", None), &[&k]);
        let look = look_of(&out);
        assert_eq!(look.items, ["bd-1"]);
        assert!(!look.catch_up && look.now.is_none());
    }

    #[test_id(tl2jvja)]
    #[test]
    fn a_tick_that_delivered_only_keys_it_does_not_read_looks_at_nothing() {
        let k = key_of("planning/x");
        assert!(heard(&event(STREAM, TICK, "", 1_000, "t", None), &[&k]).is_empty());
    }

    #[test_id(tfmd63y)]
    #[test]
    fn a_deadline_reads_the_deadlines_at_the_second_it_fires() {
        let look = look_of(&heard(
            &event(STREAM, DEADLINE, "", 12_999, "d", None),
            &["x"],
        ));
        assert_eq!(look.now, Some(12));
        assert!(!look.catch_up);
    }

    #[test_id(t8j20q4)]
    #[test]
    fn a_tick_or_deadline_on_another_stream_is_not_this_tasks() {
        assert!(heard(&event("other", TICK, "", 1, "t", None), &[]).is_empty());
        assert!(heard(&event("other", DEADLINE, "", 1, "t", None), &[]).is_empty());
    }

    #[test_id(t1busc0)]
    #[test]
    fn a_look_answer_is_decided_into_the_marks_it_calls_for() {
        let looked = Looked {
            overdue: vec![duty("d1", "DUE", None)],
            ..Looked::default()
        };
        let asked = EffectSpec::probe(LOOK, "", 1);
        let out = answered(asked, &serde_json::to_string(&looked).unwrap(), 5_000);
        assert_eq!(names(&out), [(MARK_OVERDUE, "duties/d1/overdue/3")]);
    }

    #[test_id(t08xqqk)]
    #[test]
    fn a_duty_marked_due_is_published_due_and_one_marked_overdue_is_published_and_mailed() {
        let marked = serde_json::to_string(&Marked {
            moved: true,
            duty: duty("d1", "DUE", None),
        })
        .unwrap();
        let out = answered(EffectSpec::keyed(MARK_DUE, "k", "{}", 1), &marked, 5_000);
        assert_eq!(names(&out).len(), 1);
        assert_eq!(names(&out)[0].0, WATCH_PUBLISH);
        let Command::Effect(e) = &out[0] else {
            unreachable!()
        };
        let change: Change<Value> = serde_json::from_str(&e.input).unwrap();
        assert_eq!(change.prefix, "duty/o");
        assert_eq!(change.set["d1"]["state"], "DUE");

        let out = answered(
            EffectSpec::keyed(MARK_OVERDUE, "k", "{}", 1),
            &marked,
            5_000,
        );
        assert_eq!(names(&out)[0].0, WATCH_PUBLISH);
        assert_eq!(names(&out)[1], (MAIL, "duties/d1/mail"));
        let Command::Effect(e) = &out[0] else {
            unreachable!()
        };
        let change: Change<Value> = serde_json::from_str(&e.input).unwrap();
        assert_eq!(change.set["d1"]["state"], "OVERDUE");
    }

    #[test_id(t0gtfq9)]
    #[test]
    fn a_mark_that_moved_nothing_or_an_answer_that_is_not_json_is_ignored() {
        let unmoved = serde_json::to_string(&Marked {
            moved: false,
            duty: duty("d1", "DUE", None),
        })
        .unwrap();
        let mark = || EffectSpec::keyed(MARK_DUE, "k", "{}", 1);
        assert!(answered(mark(), &unmoved, 1).is_empty());
        assert!(answered(mark(), "nope", 1).is_empty());
        assert!(answered(EffectSpec::probe(LOOK, "", 1), "nope", 1).is_empty());
        assert!(answered(EffectSpec::keyed(MAIL, "k", "{}", 1), "{}", 1).is_empty());
    }
}
