//! What `duties` decides: which open duties are due, which are overdue, what each duty's topic
//! holds, and when the nearest deadline falls. The open duties, the rounds, whether a session is
//! working and the states of the items and asks waited on are declared facts; the release the link names and
//! the commits it holds are the answer to [`RELEASE`]; the marks, the publishes and the mail are
//! requests.

use std::collections::{BTreeMap, BTreeSet};

use conditions::{fnv1a, Change};
use decider::{Arg, Ask, Asked, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request, Row, Values, Watch, PUBLISH, STORE_CALL};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const NAME: &str = "duties";
pub const STREAM: &str = "task.duties";
pub const TICK: &str = "duties.tick";
pub const STATE: &str = "duties.state";
pub const RELEASE: &str = "duties.release";
pub const MAIL: &str = "duties.mail";
pub const EFFECTS: &[&str] = &[RELEASE, STORE_CALL, MAIL, PUBLISH];
pub const READS: &[&str] = &["lifecycle/", "duties/", "batches/", "asks/"];
pub const KEYS: &[&str] = &["SPIRA_RELEASES", "SPIRA_HOME_REPO_SHIPS_RELEASE"];
/// The most recent commits of the active release read for the items it names: one `git log`.
pub const ITEM_WINDOW: usize = 5_000;

/// What the facts' `list`, `list --batches` and `list --ids` read besides the state they decide from.
pub const LOOKS: &[&str] = &["ask-duty-owed/", "ask-note-owed/", "deliveries/", "locks/lifecycle/", "planning/", "readiness/"];

/// The store's key a changed row is delivered as, and the one that says the window was exceeded.
pub const STORE_KEY_PREFIX: &str = "store:";
pub const STORE_KEYS_OVERFLOW: &str = "store:*";

pub const OPEN: &str = "open";
pub const ROUNDS: &str = "rounds";
pub const WORKING: &str = "working";
pub const STATES: &str = "states";
pub const ASKS: &str = "asks";
pub const OWED: &str = "ask_duties_owed";
/// The verb that opens the follow-through duty an answered ask is owed.
pub const OPEN_ASK_DUTY: &str = "open-ask-duty";
pub const NOTES_OWED: &str = "ask_notes_owed";
/// The verb that writes an answered ask's words on the item it names.
pub const NOTE_ASK_ANSWER: &str = "note-ask-answer";
/// How long after a turn that saw a duty still owed the next one asks again.
pub const REDRIVE_MS: u64 = 60_000;
/// What the states or asks read is asked with while nothing is waited on.
pub const NO_IDS: &str = "none";
/// What the open read is asked after while it reads from the first duty: it sorts before any id.
pub const NO_CURSOR: &str = ".";

pub const RELEASE_DEADLINE_MS: u64 = 30_000;
const ACT_DEADLINE_MS: u64 = 15_000;
const PUBLISH_DEADLINE_MS: u64 = 10_000;
const LIFECYCLE: &str = "lifecycle/";
const DUTIES: &str = "duties/";
const BATCHES: &str = "batches/";
const ASKED: &str = "asks/";
/// The most duties one read answers.
const PAGE: &str = "500";
/// The most duties one turn marks overdue; the rest follow on the next.
const OVERDUE_BATCH: usize = 200;
/// The most owed duties one turn opens; the rest follow on the next.
const OWED_BATCH: usize = 200;
const STEP_MS: u64 = 1_000;
pub const OPERATOR_FROM: &str = "Duties <duties@spira>";
/// The owner whose duties its own `duty/` subscription tells.
const CONCIERGE: &str = "concierge";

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
    pub owed_to_operator: bool,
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

    /// The argument of a WAITING duty's `name` condition.
    fn waiting_arg(&self, name: &str) -> Option<&str> {
        if self.state != "WAITING" {
            return None;
        }
        self.condition.as_deref()?.strip_prefix(name)?.strip_prefix('=')
    }

    /// The items a duty waits on, and the state every one of them must be in.
    fn awaited_items(&self) -> Option<(Vec<&str>, &str)> {
        if let Some(want) = self.item_state() {
            return Some((vec![self.item.as_deref()?], want));
        }
        let listed = self.waiting_arg("items-landed")?;
        Some((listed.split(',').collect(), "LANDED"))
    }

    /// The condition of a duty waiting on one of the facts other than an item's or an ask's state.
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

    /// The topic an open duty holds as read; none for a closed duty or a WAITING one not overdue.
    fn open_topic(&self) -> Option<Value> {
        match (self.overdue, self.state.as_str()) {
            (_, "DONE" | "WITHDRAWN") => None,
            (true, _) => Some(self.topic_value("OVERDUE")),
            (_, "DUE") => Some(self.topic_value("DUE")),
            _ => None,
        }
    }

    /// Whether the mail is the only thing that tells anyone this duty is overdue.
    fn mailed_when_overdue(&self) -> bool {
        !self.owed_to_operator && self.owner != CONCIERGE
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

impl Fact<'_> {
    fn needs_release(&self) -> bool {
        matches!(self, Fact::ReleaseActive(_) | Fact::ItemLive(_))
    }
}

/// The active release as its link names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Active {
    pub name: String,
    pub commit: String,
}

/// What [`RELEASE`] is asked with: the releases root, whether to read the commits' items, the
/// items to look for in the whole history, and the duties to judge on the answer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReleaseAsk {
    pub releases: String,
    pub window: bool,
    pub named: Vec<String>,
    pub judge: Vec<String>,
}

/// What [`RELEASE`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReleaseLook {
    pub active: Option<Active>,
    /// The item ids the last [`ITEM_WINDOW`] commits name; read when the ask had a window.
    pub items: BTreeSet<String>,
    /// The asked items some commit of the whole history names.
    pub named: BTreeSet<String>,
}

/// What the keys a turn was woken by moved.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Moved {
    /// Items whose lifecycle row moved.
    pub items: Vec<String>,
    /// Duties added or changed.
    pub duties: Vec<String>,
    /// Asks whose record moved.
    pub asks: Vec<String>,
    /// Repositories with a batch row that moved.
    pub rounds: Vec<String>,
    /// A lifecycle row moved.
    pub sessions: bool,
    /// The `current` link moved.
    pub link: bool,
}

impl Moved {
    fn is_empty(&self) -> bool {
        self.items.is_empty()
            && self.duties.is_empty()
            && self.asks.is_empty()
            && self.rounds.is_empty()
            && !self.link
            && !self.sessions
    }
}

/// The items, duties and asks the delivered keys name; a key of another shape names none.
pub fn moved_by(delivered: &[String]) -> Moved {
    let mut moved = Moved::default();
    for k in delivered
        .iter()
        .filter_map(|d| d.strip_prefix(STORE_KEY_PREFIX))
    {
        if let Some(item) = k
            .strip_prefix(LIFECYCLE)
            .filter(|i| !i.is_empty() && !i.contains('/'))
        {
            moved.items.push(item.to_string());
            moved.sessions = true;
        } else if let Some(id) = k
            .strip_prefix(DUTIES)
            .filter(|i| !i.is_empty() && !i.contains('/'))
        {
            moved.duties.push(id.to_string());
        } else if let Some(id) = k
            .strip_prefix(ASKED)
            .filter(|i| !i.is_empty() && !i.contains('/'))
        {
            moved.asks.push(id.to_string());
        } else if let Some(repo) = k
            .strip_prefix(BATCHES)
            .filter(|r| !r.ends_with("/progress"))
            .and_then(|r| r.split('/').next())
            .filter(|r| !r.is_empty())
        {
            if !moved.rounds.iter().any(|r| r == repo) {
                moved.rounds.push(repo.to_string());
            }
        }
    }
    moved.link = delivered
        .iter()
        .any(|d| d.ends_with("/current") && !d.starts_with(STORE_KEY_PREFIX));
    moved
}

/// A topic this task published: whose it is, what it holds and the order it was told in.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Held {
    pub owner: String,
    pub version: u64,
    pub topic: Value,
}

/// What the decider keeps between turns.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    /// What this task last published on each duty's topic, by duty id; a cleared topic is absent.
    pub held: BTreeMap<String, Held>,
    /// The items the next turn's states read asks for, comma-joined; [`NO_IDS`] for none.
    pub ids: Option<String>,
    /// The asks the next turn's asks read asks for, as [`Carry::ids`] is for items.
    pub asks: Option<String>,
    /// The duty the next turn's open read is asked after; [`NO_CURSOR`] for the first page.
    pub after: String,
}

impl Default for Carry {
    fn default() -> Self {
        Carry {
            held: BTreeMap::new(),
            ids: None,
            asks: None,
            after: NO_CURSOR.to_string(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// The releases root whose `current` link names the active release.
    pub releases: String,
    /// Whether a landing puts an item into the active release; when it does not, an item is live
    /// once it is LANDED.
    pub ships_release: bool,
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        let read = |fact: &str, argv: &[&str]| Ask::read(fact, argv.iter().map(|a| Arg::text(a)).collect());
        Decide {
            asks: vec![
                Ask::read(
                    OPEN,
                    vec![
                        Arg::text("list-duties"),
                        Arg::text("--limit"),
                        Arg::text(PAGE),
                        Arg::text("--after"),
                        Arg::carried("/after", NO_CURSOR), // not a path: a JSON pointer into the carry
                    ],
                ),
                read(ROUNDS, &["list", "--batches", "--window", "1"]),
                read(WORKING, &["list", "--state", "WORKING", "--limit", "1"]),
                Ask::read(
                    ASKS,
                    vec![
                        Arg::text("list-asks"),
                        Arg::text("--bare"),
                        Arg::text("--ids"),
                        Arg::carried("/asks", NO_IDS), // not a path: a JSON pointer into the carry
                    ],
                ),
                read(OWED, &["list-ask-duties-owed"]),
                read(NOTES_OWED, &["list-ask-notes-owed"]),
                Ask::read(
                    STATES,
                    vec![
                        Arg::text("list"),
                        Arg::text("--bare"),
                        Arg::text("--ids"),
                        Arg::carried("/ids", NO_IDS), // not a path: a JSON pointer into the carry
                    ],
                ),
            ],
        }
    }
}

/// The open duties the store answered, and the duty the page after it is asked after.
fn open_duties(facts: &Facts) -> Result<(Vec<Duty>, Option<String>), String> {
    let page: Value = serde_json::from_str(facts.read(OPEN)?).map_err(|e| format!("{OPEN}: {e}"))?;
    let duties = page["duties"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| serde_json::from_value(d.clone()).ok())
        .collect();
    Ok((duties, page["next"].as_str().map(str::to_string)))
}

/// The answered asks still owed their follow-through duty.
fn owed_asks(facts: &Facts, fact: &str) -> Result<Vec<String>, String> {
    serde_json::from_str(facts.read(fact)?).map_err(|e| format!("{fact}: {e}"))
}

/// How many batches stand open in each repository.
fn open_rounds(facts: &Facts) -> Result<BTreeMap<String, usize>, String> {
    let listed: Value = serde_json::from_str(facts.read(ROUNDS)?).map_err(|e| format!("{ROUNDS}: {e}"))?;
    let mut by = BTreeMap::new();
    for b in listed.as_array().into_iter().flatten() {
        let (Some(repo), Some(state)) = (b["repo"].as_str(), b["state"].as_str()) else {
            continue;
        };
        if matches!(state, "OPEN" | "CI_RUNNING" | "GREEN" | "ATTRIBUTING" | "REBUILDING") {
            *by.entry(repo.to_string()).or_default() += 1;
        }
    }
    Ok(by)
}

fn working(facts: &Facts) -> Result<bool, String> {
    let rows: Value = serde_json::from_str(facts.read(WORKING)?).map_err(|e| format!("{WORKING}: {e}"))?;
    Ok(!rows.as_array().is_none_or(Vec::is_empty))
}

/// The state of each row `fact` listed, by the id under `id`.
fn states(facts: &Facts, fact: &str, id: &str) -> Result<BTreeMap<String, String>, String> {
    let rows: Value = serde_json::from_str(facts.read(fact)?).map_err(|e| format!("{fact}: {e}"))?;
    Ok(rows
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| Some((r[id].as_str()?.to_string(), r["state"].as_str()?.to_string())))
        .collect())
}

/// The ids a fact was asked for by the carry that asked it.
fn asked_ids(carried: &Option<String>) -> BTreeSet<&str> {
    carried
        .iter()
        .flat_map(|ids| ids.split(','))
        .filter(|s| !s.is_empty() && *s != NO_IDS)
        .collect()
}

/// The ids the next turn asks for.
fn carried_ids(wanted: &BTreeSet<&str>) -> Option<String> {
    let joined = wanted.iter().copied().collect::<Vec<_>>().join(",");
    Some(if joined.is_empty() { NO_IDS.to_string() } else { joined })
}

fn request(name: &str, key: String, input: &impl Serialize, deadline_ms: u64) -> Effect {
    Effect::Request(Request {
        name: name.into(),
        key,
        input: serde_json::to_string(input).unwrap_or_default(),
        deadline_ms,
    })
}

fn publish(duty: &Duty, value: Option<Value>, now_ms: u64) -> Effect {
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
    Effect::Request(Request {
        name: PUBLISH.into(),
        key: format!("{prefix}/{now_ms}/{:016x}", fnv1a(&input)),
        input,
        deadline_ms: PUBLISH_DEADLINE_MS,
    })
}

fn mark(d: &Duty, as_: &str) -> Effect {
    Effect::Request(Request::store_call(
        &format!("{NAME}/{}/{as_}/{}", d.duty_id, d.version),
        &["mark-duty", &d.duty_id, "--as", as_],
        ACT_DEADLINE_MS,
    ))
}

/// What a turn calls for.
#[derive(Default)]
struct Plan {
    effects: Vec<Effect>,
    marked: BTreeSet<String>,
}

impl Plan {
    fn due(&mut self, d: &Duty, holds: bool) {
        if holds && self.marked.insert(d.duty_id.clone()) {
            self.effects.push(mark(d, "due"));
        }
    }
}

fn quiet(carry: &Carry) -> Decision<Carry> {
    Decision {
        effects: vec![],
        carry: carry.clone(),
        next_wake_ms: None,
    }
}

impl Decide {
    /// The turn a wake calls for: what the facts say of every open duty but those that wait on the
    /// release, and the request that asks for the release.
    fn woke(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        let catch_up = input.delivered.is_empty() || input.delivered.iter().any(|d| d == STORE_KEYS_OVERFLOW);
        let moved = moved_by(input.delivered);
        if !catch_up && moved.is_empty() {
            return quiet(carry);
        }
        let Ok(facts) = input.facts else {
            return quiet(carry);
        };
        let (Ok((open, after)), Ok(rounds), Ok(working), Ok(states), Ok(asks)) = (
            open_duties(facts),
            open_rounds(facts),
            working(facts),
            states(facts, STATES, "bead_id"),
            states(facts, ASKS, "ask_id"),
        ) else {
            return quiet(carry);
        };
        let (Ok(owed), Ok(unnoted)) = (owed_asks(facts, OWED), owed_asks(facts, NOTES_OWED)) else {
            return quiet(carry);
        };
        let (now_ms, now_s) = (input.now_ms, (input.now_ms / 1000) as i64);
        let (read, asks_read) = (asked_ids(&carry.ids), asked_ids(&carry.asks));
        let mut plan = Plan::default();
        let mut next = carry.clone();
        let (mut wanted, mut asks_wanted, mut unread) = (BTreeSet::new(), BTreeSet::new(), false);
        let (mut judge, mut window, mut named) = (vec![], false, vec![]);
        let release_moved = catch_up || moved.link;
        for d in open.iter().filter(|d| d.state == "WAITING") {
            if let Some((items, want)) = d.awaited_items() {
                wanted.extend(items.iter().copied());
                if items.iter().all(|i| read.contains(i)) {
                    plan.due(d, items.iter().all(|i| states.get(*i).map(String::as_str) == Some(want)));
                } else {
                    unread = true;
                }
                continue;
            }
            if let Some(ask) = d.waiting_arg("ask-answered") {
                asks_wanted.insert(ask);
                if asks_read.contains(ask) {
                    plan.due(d, asks.get(ask).map(String::as_str) == Some("ANSWERED"));
                } else {
                    unread = true;
                }
                continue;
            }
            let Some(fact) = d.fact() else { continue };
            if let (Fact::ItemLive(item), false) = (&fact, input.config.ships_release) {
                wanted.insert(*item);
                if read.contains(item) {
                    plan.due(d, states.get(*item).map(String::as_str) == Some("LANDED"));
                } else {
                    unread = true;
                }
                continue;
            }
            let alone = moved.duties.contains(&d.duty_id) && !catch_up;
            if fact.needs_release() {
                if release_moved || alone {
                    judge.push(d.duty_id.clone());
                    if let Fact::ItemLive(item) = fact {
                        window = true;
                        if alone {
                            named.push(item.to_string());
                        }
                    }
                }
                continue;
            }
            plan.due(
                d,
                match fact {
                    Fact::RoundFinished(repo) => !rounds.contains_key(repo),
                    _ => rounds.is_empty() && !working,
                },
            );
        }
        next.ids = carried_ids(&wanted);
        next.asks = carried_ids(&asks_wanted);
        for d in &open {
            let want = d.open_topic();
            let known = next.held.get(&d.duty_id).map(|h| h.topic.clone());
            if want != known {
                plan.effects.push(publish(d, want.clone(), now_ms));
                match want {
                    Some(topic) => drop(next.held.insert(d.duty_id.clone(), held(d, topic))),
                    None => drop(next.held.remove(&d.duty_id)),
                }
            }
        }
        let whole = after.is_none() && carry.after == NO_CURSOR;
        next.after = after.clone().unwrap_or_else(|| NO_CURSOR.to_string());
        if whole {
            let open_ids: BTreeSet<&str> = open.iter().map(|d| d.duty_id.as_str()).collect();
            let closed: Vec<(String, Held)> = next
                .held
                .iter()
                .filter(|(id, _)| !open_ids.contains(id.as_str()))
                .map(|(id, h)| (id.clone(), h.clone()))
                .collect();
            for (id, h) in closed {
                let gone = Duty {
                    duty_id: id.clone(),
                    owner: h.owner,
                    version: h.version + 1,
                    ..Duty::default()
                };
                plan.effects.push(publish(&gone, None, now_ms));
                next.held.remove(&id);
            }
        }
        let (mut passed, ahead): (Vec<&Duty>, Vec<&Duty>) = open
            .iter()
            .filter(|d| !d.overdue)
            .partition(|d| d.deadline <= now_s);
        passed.sort_by_key(|d| (d.deadline, d.duty_id.clone()));
        let mut deadline = ahead.iter().map(|d| d.deadline).min();
        if passed.len() > OVERDUE_BATCH {
            deadline = Some(now_s);
        }
        for d in passed.into_iter().take(OVERDUE_BATCH) {
            plan.effects.push(mark(d, "overdue"));
        }
        for (verb, asks) in [(OPEN_ASK_DUTY, &owed), (NOTE_ASK_ANSWER, &unnoted)] {
            for ask in asks.iter().take(OWED_BATCH) {
                plan.effects.push(Effect::Request(Request::store_call(
                    &format!("{NAME}/{ask}/{verb}"),
                    &[verb, ask],
                    ACT_DEADLINE_MS,
                )));
            }
        }
        if !judge.is_empty() {
            plan.effects.push(request(
                RELEASE,
                RELEASE.into(),
                &ReleaseAsk {
                    releases: input.config.releases.clone(),
                    window,
                    named,
                    judge,
                },
                RELEASE_DEADLINE_MS,
            ));
        }
        let timer = deadline.map(|next| (next.max(0) as u64 * 1000).max(now_ms + STEP_MS));
        let redrive = (!owed.is_empty() || !unnoted.is_empty()).then_some(now_ms + REDRIVE_MS);
        let timer = timer.into_iter().chain(redrive).min();
        Decision {
            effects: plan.effects,
            carry: next,
            next_wake_ms: if unread || after.is_some() { Some(now_ms) } else { timer },
        }
    }

    /// The duties the release answer judges, marked due when the release or the commits say so.
    fn released(&self, input: &Input<'_, Carry, Config>, asked: &Asked, body: &str) -> Decision<Carry> {
        let carry = input.carried;
        let (Ok(ask), Ok(look), Ok(facts)) = (
            serde_json::from_str::<ReleaseAsk>(&asked.input),
            serde_json::from_str::<ReleaseLook>(body),
            input.facts,
        ) else {
            return quiet(carry);
        };
        let Ok((open, _)) = open_duties(facts) else {
            return quiet(carry);
        };
        let mut plan = Plan::default();
        for d in open.iter().filter(|d| ask.judge.contains(&d.duty_id)) {
            let holds = match d.fact() {
                Some(Fact::ReleaseActive(release)) => look
                    .active
                    .as_ref()
                    .is_some_and(|a| a.name == release || a.commit == release),
                Some(Fact::ItemLive(item)) => {
                    look.active.is_some() && (look.items.contains(item) || look.named.contains(item))
                }
                _ => false,
            };
            plan.due(d, holds);
        }
        Decision {
            effects: plan.effects,
            carry: carry.clone(),
            next_wake_ms: None,
        }
    }

    /// The topic and the mail a mark that moved calls for; a mark the machine refused arrives as
    /// a failure and calls for nothing.
    fn marked(&self, input: &Input<'_, Carry, Config>, overdue: bool, body: &str) -> Decision<Carry> {
        let carry = input.carried;
        let Ok(duty) = serde_json::from_str::<Duty>(body) else {
            return quiet(carry);
        };
        let duty = &duty;
        let state = if overdue { "OVERDUE" } else { "DUE" };
        let value = duty.topic_value(state);
        let mut next = carry.clone();
        next.held.insert(duty.duty_id.clone(), held(duty, value.clone()));
        let mut effects = vec![publish(duty, Some(value), input.now_ms)];
        if overdue && duty.mailed_when_overdue() {
            effects.push(request(
                MAIL,
                format!("{NAME}/{}/mail", duty.duty_id),
                duty,
                ACT_DEADLINE_MS,
            ));
        }
        Decision {
            effects,
            carry: next,
            next_wake_ms: None,
        }
    }
}

/// Whether the `mark-duty` call asked was for overdue; `None` for any other store call.
fn marked_as(input: &str) -> Option<bool> {
    let argv = decider::store_argv(input)?;
    match argv.as_slice() {
        [verb, _, flag, as_] if verb == "mark-duty" && flag == "--as" => Some(as_ == "overdue"),
        _ => None,
    }
}

fn held(duty: &Duty, topic: Value) -> Held {
    Held {
        owner: duty.owner.clone(),
        version: duty.version,
        topic,
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const ROWS: &'static [Row] = &[Row::Map("held"), Row::Field("ids"), Row::Field("asks"), Row::Field("after")];
    const WATCHES: &'static [Watch] = &[Watch::PathUnder("SPIRA_RELEASES", "current")];
    const DELIVERS_KEYS: bool = true;

    fn min_gap_ms(_: &Config) -> u64 {
        STEP_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            releases: values.get("SPIRA_RELEASES")?.to_string(),
            ships_release: match values.get("SPIRA_HOME_REPO_SHIPS_RELEASE")?.trim() {
                "1" | "true" => true,
                "0" | "false" => false,
                o => return Err(format!("SPIRA_HOME_REPO_SHIPS_RELEASE = {o:?} is not a boolean")),
            },
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        match input.event {
            Event::Woke => self.woke(input),
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(body),
            } => match asked.name.as_str() {
                RELEASE => self.released(input, asked, body),
                STORE_CALL => match marked_as(&asked.input) {
                    Some(overdue) => self.marked(input, overdue, body),
                    None => quiet(input.carried),
                },
                _ => quiet(input.carried),
            },
            Event::Answered { .. } | Event::Heard { .. } => quiet(input.carried),
        }
    }
}

#[cfg(test)]
mod tests;
