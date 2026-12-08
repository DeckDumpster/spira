//! # duties — contract
//!
//! Contract page: `wiki/projects/spira/designs/tasks/duties.md`; its acceptance is `tests/it/task_duties.rs`.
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

use std::collections::{BTreeMap, BTreeSet};

use runtime::engine::{STORE_KEYS_OVERFLOW, STORE_KEY_PREFIX};
use runtime::event::*;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spira_store::lc_call::LcClient;

use crate::watch_topics::{key, Change};
use crate::watchers::{answered_spec, WATCH_PUBLISH};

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
pub fn files(s: &crate::Settings) -> Vec<std::path::PathBuf> {
    s.task_config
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
}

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
        let out = crate::wiki_git::git_ok(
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
        let out = crate::wiki_git::git_ok(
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

/// [`look`] on the scheduler's own store and disk.
pub fn run_look(e: &crate::Effects, _: &str, spec: &EffectSpec) -> Result<String, String> {
    let ask: Look =
        serde_json::from_str(&spec.input).map_err(|e| format!("{LOOK}: bad input: {e}"))?;
    let repo = crate::tasks::e::watch_transitions::repo_root(&e.world.repo_map, &e.world.home_repo)
        .unwrap_or_default();
    look(
        &crate::tasks::b::lc(e),
        &spec.input,
        &Disk {
            releases: ask.releases.into(),
            repo: repo.into(),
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

/// The two marks move a duty in the lifecycle store.
pub fn declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{Declared, Delivery};
    vec![
        Declared {
            delivers: Delivery::Store {
                write: "marks a duty due",
                read: &["list-duties", "--state", "DUE"],
                holds: "composition-due",
            },
            drive: |hosted, drive| open_and_mark(hosted, drive, MARK_DUE, "composition-due"),
        },
        Declared {
            delivers: Delivery::Store {
                write: "marks a duty overdue",
                read: &["list-duties", "--overdue"],
                holds: "composition-overdue",
            },
            drive: |hosted, drive| {
                open_and_mark(hosted, drive, MARK_OVERDUE, "composition-overdue")
            },
        },
    ]
}

/// A duty opened at the store the composition's settings name, then marked by `effect`.
fn open_and_mark(
    hosted: &crate::compose::Hosted,
    drive: &crate::compose::Drive,
    effect: &str,
    owner: &str,
) -> Result<(), String> {
    let store = LcClient::socket(drive.settings.lc_socket.clone());
    let opened = store
        .call(&[
            "create-duty",
            "--owner",
            owner,
            "--text",
            "a duty to mark",
            "--deadline",
            "1",
        ])
        .map_err(|e| e.to_string())?;
    if opened.code != 0 {
        return Err(opened.why().to_string());
    }
    hosted.run(effect, &opened.out).map(|_| ())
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
