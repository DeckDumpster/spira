//! STEWARD CHANGE: a submitted tip its repository's brief selects gets a steward pass, at submit
//! and beside the gate. A tip with no verdict by the pass's deadline is one retained condition on
//! `watch/steward-change/<item>`; it stays out of landing, which the landing paths hold. An
//! express or hand-landed item is read after it lands, and every selected landing is recorded
//! with whether it had captures. `observe` and `act` do the IO; `decide` does none.

use std::path::{Path, PathBuf};

use bead::steward::{Change, Pass, Target};
use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};
use spira_config::change_pass::{self, Facts};
use spira_config::fact_kind::{
    STEWARD_LANDED, STEWARD_PASS, STEWARD_SKIPPED, STEWARD_VERDICT, STEWARD_WANTED,
};
use spira_otel::metrics::{MetricsSink, Point};
use spira_store::lc_call::LcClient;
use spira_store::lc_state::{self, Row};

use super::{answers_observe, carried};
use crate::watch_topics::{self, Standing, Watched};
use crate::world::EVENT_SEQ_SPAN;

pub const NAME: &str = bead::steward::DISPATCHER;
pub const STREAM: &str = "watch.steward-change";
pub const TICK: EventKindTag = "steward-change.tick";
pub const STATE: EventKindTag = "steward-change.state";
pub const OBSERVE: &str = "steward-change.observe";
pub const ACT: &str = "steward-change.act";
/// The shortest gap between passes.
pub const CADENCE_MS: u64 = 60_000;

const OBSERVE_DEADLINE_MS: u64 = 120_000;
const ACT_DEADLINE_MS: u64 = 300_000;
const IN_FLIGHT: [&str; 3] = ["SUBMITTED", "CERTIFIED", "IN_DELIVERY"];
const ROW_PARTS: &[Part] = &[
    Part::Field("through"),
    Part::Field("unselected"),
    Part::Field("owing"),
    Part::Field("watch"),
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StewardChange;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    /// The store revision read through; `None` before the first pass.
    pub through: Option<u64>,
    /// `<item> <tip>` pairs the brief does not select, so their trees are read once.
    pub unselected: Vec<String>,
    /// Landed items still owed a pass or a record.
    pub owing: Vec<String>,
    pub watch: Watched,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Asked {
    pub through: Option<u64>,
    pub unselected: Vec<String>,
    pub owing: Vec<String>,
    pub watch: String,
}

/// One tip the steward is owed on, or one selected landing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Item {
    pub id: String,
    pub tip: String,
    pub base: String,
    pub repo: String,
    pub title: String,
    pub priority: u8,
    /// When the tip was submitted.
    pub ready_ms: u64,
    pub due_ms: u64,
    pub pass: Option<String>,
    pub judged: bool,
    pub express: bool,
    pub landed: bool,
    /// A landed item that is read after it lands.
    pub read_after: bool,
    pub recorded: bool,
    pub captures: bool,
}

impl Item {
    fn wants_pass(&self) -> bool {
        let owed = if self.landed {
            self.read_after
        } else {
            !self.express
        };
        owed && self.pass.is_none() && !self.judged
    }

    fn held(&self) -> bool {
        !self.landed && !self.express && !self.judged
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub through: Option<u64>,
    pub items: Vec<Item>,
    pub unselected: Vec<String>,
    /// Candidates whose read failed.
    pub unreadable: Vec<String>,
    /// The in-flight ones among them: the landing paths hold them, so their deadline still runs.
    pub blind: Vec<Blind>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Blind {
    pub id: String,
    pub tip: String,
    pub due_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    Dispatch(Item),
    Landed(Item),
}

/// A repository's checkout and landing ref; `None` when it has no checkout.
pub type RepoOf<'a> = dyn Fn(&str) -> Result<Option<(PathBuf, String)>, String> + 'a;

pub struct Looking<'a> {
    pub lc: &'a LcClient,
    pub run: &'a Path,
    pub repo_of: &'a RepoOf<'a>,
    /// `SPIRA_STEWARD_DEADLINE_SECS`.
    pub allowed_secs: u64,
    pub now_secs: i64,
}

fn git(checkout: &Path, args: &[&str]) -> Result<String, String> {
    let out = spira_config::bounded::bounded("git")
        .arg("-C")
        .arg(checkout)
        .args(args)
        .output()
        .map_err(|e| format!("git {args:?}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

struct Content {
    title: String,
    priority: u8,
    repo: Option<String>,
}

impl Looking<'_> {
    fn content(&self, id: &str) -> Result<Content, String> {
        let text = self
            .lc
            .answer(&["content", "show", id, "--json"])
            .map_err(|e| e.to_string())?;
        let at = text.find(['[', '{']).ok_or("content show: no JSON")?;
        let v: serde_json::Value =
            serde_json::from_str(&text[at..]).map_err(|e| format!("content show: {e}"))?;
        let row = v.as_array().and_then(|a| a.first()).unwrap_or(&v);
        Ok(Content {
            title: row["title"].as_str().unwrap_or_default().to_string(),
            priority: row["priority"].as_u64().map_or(2, |p| p.min(3) as u8),
            repo: row["labels"]
                .as_array()
                .into_iter()
                .flatten()
                .find_map(|l| l.as_str()?.strip_prefix("repo:"))
                .map(str::to_string),
        })
    }

    fn facts(&self, id: &str) -> Result<Facts, String> {
        let kinds = change_pass::KINDS.map(|k| k.to_string()).join(",");
        let said = self
            .lc
            .answer(&["fact", "list", "--ids", id, "--kinds", &kinds])
            .map_err(|e| e.to_string())?;
        change_pass::facts_from_list(&said)
    }

    /// The commit the tip's diff is taken from, when the brief at the tip selects that diff.
    fn selects(&self, repo: &str, tip: &str) -> Result<Option<String>, String> {
        let Some((checkout, land_ref)) = (self.repo_of)(repo)? else {
            return Ok(None);
        };
        let Some(brief) = bead::steward::brief_in(&checkout, tip)? else {
            return Ok(None);
        };
        let base = git(&checkout, &["merge-base", &land_ref, tip])?
            .trim()
            .to_string();
        let range = format!("{base}..{tip}");
        let changed: Vec<String> =
            git(&checkout, &["diff", "--name-only", "--no-renames", &range])? // BDQ_READ_CONSIDERED="git diff, no bead store"
                .lines()
                .map(str::to_string)
                .collect();
        Ok(change_pass::select(&brief, &changed).map(|_| base))
    }

    fn item(&self, id: &str, tip: &str, facts: &Facts, content: Content) -> Item {
        let pass = change_pass::at(facts, STEWARD_PASS, tip);
        let mut words = pass.unwrap_or_default().split_whitespace();
        let (pass_id, ready) = (words.next(), words.next().and_then(|w| w.parse().ok()));
        let ready: i64 = ready.unwrap_or(self.now_secs);
        Item {
            id: id.to_string(),
            tip: tip.to_string(),
            repo: content.repo.unwrap_or_default(),
            title: content.title,
            priority: content.priority,
            ready_ms: ready.max(0) as u64 * 1000,
            due_ms: (ready.max(0) as u64 + self.allowed_secs) * 1000,
            pass: pass_id.map(str::to_string),
            judged: change_pass::at(facts, STEWARD_VERDICT, tip).is_some(),
            recorded: change_pass::at(facts, STEWARD_LANDED, tip).is_some(),
            captures: !change_pass::captured(self.run, id, tip).is_empty(),
            ..Item::default()
        }
    }

    fn in_flight(&self, row: &Row, asked: &Asked, snap: &mut Snapshot) -> Result<(), String> {
        let Some(tip) = row.tip.as_deref().filter(|t| !t.is_empty()) else {
            return Ok(());
        };
        let pair = format!("{} {tip}", row.bead_id);
        if asked.unselected.contains(&pair) {
            snap.unselected.push(pair);
            return Ok(());
        }
        let content = self.content(&row.bead_id)?;
        let selected = match content.repo.as_deref() {
            Some(repo) => self.selects(repo, tip)?,
            None => None,
        };
        let Some(base) = selected else {
            snap.unselected.push(pair);
            return Ok(());
        };
        let facts = self.facts(&row.bead_id)?;
        let mut item = self.item(&row.bead_id, tip, &facts, content);
        if item.pass.is_none() {
            let since = row.since.unwrap_or(self.now_secs).max(0) as u64;
            item.ready_ms = since * 1000;
            item.due_ms = (since + self.allowed_secs) * 1000;
        }
        item.base = base;
        item.express = row.express;
        snap.items.push(item);
        Ok(())
    }

    /// A landed item the landing paths marked. A mark names what landed only when its tip is the
    /// row's or is on the landing ref: the item may have been reworked off an earlier one.
    fn landed(&self, row: &Row, snap: &mut Snapshot) -> Result<(), String> {
        let id = row.bead_id.as_str();
        let content = self.content(id)?;
        let checkout = match content.repo.as_deref() {
            Some(repo) => (self.repo_of)(repo)?,
            None => None,
        };
        let on_base = |tip: &str| {
            checkout.as_ref().is_some_and(|(at, land_ref)| {
                git(at, &["merge-base", "--is-ancestor", tip, land_ref]).is_ok()
            })
        };
        let facts = self.facts(id)?;
        let marks = [STEWARD_SKIPPED, STEWARD_WANTED, STEWARD_VERDICT].map(|k| k.as_str());
        let Some(tip) = facts
            .iter()
            .rev()
            .filter(|(k, _)| marks.contains(&k.as_str()))
            .filter_map(|(_, cause)| cause.split_whitespace().next())
            .find(|tip| row.tip.as_deref() == Some(*tip) || on_base(tip))
        else {
            return Ok(());
        };
        let skipped = change_pass::skipped(&facts).filter(|(skipped, _)| *skipped == tip);
        let filed_with_item = facts
            .iter()
            .any(|(k, cause)| k == STEWARD_PASS.as_str() && cause == change_pass::FILED_WITH_ITEM);
        let mut item = self.item(id, tip, &facts, content);
        item.base = skipped.map_or_else(String::new, |(_, base)| base.to_string());
        item.landed = true;
        item.read_after = skipped.is_some() && !filed_with_item;
        snap.items.push(item);
        Ok(())
    }
}

/// Every in-flight tip, and the landings among what changed since `asked.through` or is still owed.
pub fn observe(asked: &Asked, at: &Looking) -> Result<String, String> {
    let said = match asked.through {
        Some(since) => at.lc.answer(&[
            "event-seq",
            "--since",
            &since.to_string(),
            "--through",
            &since.saturating_add(EVENT_SEQ_SPAN).to_string(),
        ]),
        None => at.lc.answer(&["event-seq", "--head"]),
    }
    .map_err(|e| e.to_string())?;
    let seen: serde_json::Value =
        serde_json::from_str(&said).map_err(|e| format!("event-seq: {e}"))?;
    let mut snap = Snapshot {
        through: Some(seen["seq"].as_u64().ok_or("event-seq: no seq")?),
        ..Snapshot::default()
    };
    let mut flying = std::collections::BTreeSet::new();
    for state in IN_FLIGHT {
        for row in lc_state::list_state_on(at.lc, state)? {
            flying.insert(row.bead_id.clone());
            if at.in_flight(&row, asked, &mut snap).is_err() {
                if !row.express {
                    let since = row.since.unwrap_or_default().max(0) as u64;
                    snap.blind.push(Blind {
                        id: row.bead_id.clone(),
                        tip: row.tip.unwrap_or_default(),
                        due_ms: (since + at.allowed_secs) * 1000,
                    });
                }
                snap.unreadable.push(row.bead_id);
            }
        }
    }
    let mut moved: std::collections::BTreeSet<String> = seen["keys"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|k| k.as_str())
        .map(str::to_string)
        .collect();
    moved.extend(asked.owing.iter().cloned());
    moved.retain(|id| !flying.contains(id));
    let moved: Vec<String> = moved.into_iter().collect();
    if !moved.is_empty() {
        for row in lc_state::list_bare_ids_on(at.lc, &moved)? {
            if row.state.starts_with("LANDED") && at.landed(&row, &mut snap).is_err() {
                snap.unreadable.push(row.bead_id);
            }
        }
    }
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

fn dispatch(item: &Item, at: &Looking) -> Result<(), String> {
    if change_pass::at(&at.facts(&item.id)?, STEWARD_PASS, &item.tip).is_some() {
        return Ok(());
    }
    let ready = item.ready_ms / 1000;
    let body = Pass {
        target: Target::Item(item.id.clone()),
        repo: item.repo.clone(),
        ready: ready as i64,
        change: Some(Change {
            tip: item.tip.clone(),
            base: item.base.clone(),
        }),
    }
    .body();
    let short: String = item.tip.chars().take(10).collect();
    let title = format!("Steward pass: {} {short}", item.id);
    let request = bead::steward::filing(&title, &item.repo, item.priority);
    let filed = at
        .lc
        .call_stdin(&request, &body)
        .map_err(|e| e.to_string())?;
    if filed.code != 0 {
        return Err(format!("work file {title:?}: {}", filed.why()));
    }
    let pass = filed
        .out
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .ok_or("work file printed no id")?;
    fact(
        at,
        &item.id,
        STEWARD_PASS.as_str(),
        &format!("{} {pass} {ready} {}", item.tip, item.base),
    )
}

fn fact(at: &Looking, id: &str, kind: &str, cause: &str) -> Result<(), String> {
    at.lc
        .answer(&[
            "fact", "add", id, "--kind", kind, "--actor", NAME, "--cause", cause,
        ])
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// One selected landing, by product and whether it had captures.
pub fn count_landed(sink: &MetricsSink, product: &str, captures: bool) {
    let captures = if captures { "yes" } else { "no" };
    sink.push(
        &[Point::Count {
            name: "spira_steward_landed",
            value: 1,
        }],
        &[("product", product), ("captures", captures)],
    );
}

/// Files the owed pass, or records the selected landing; `count` is the telemetry of one.
pub fn act(action: &Action, at: &Looking, count: &dyn Fn(&str, bool)) -> Result<String, String> {
    match action {
        Action::Dispatch(item) => dispatch(item, at)?,
        Action::Landed(item) => {
            let captures = if item.captures { "yes" } else { "no" };
            let cause = format!("{} captures={captures}", item.tip);
            fact(at, &item.id, STEWARD_LANDED.as_str(), &cause)?;
            count(&item.repo, item.captures);
        }
    }
    Ok("done".into())
}

impl Action {
    fn effect(&self) -> EffectSpec {
        let (what, item) = match self {
            Action::Dispatch(item) => ("pass", item),
            Action::Landed(item) => ("landed", item),
        };
        EffectSpec::keyed(
            ACT,
            format!("{NAME}:{what}:{}:{}", item.id, item.tip),
            serde_json::to_string(self).unwrap_or_default(),
            ACT_DEADLINE_MS,
        )
    }
}

/// The title as the line shows it: a bare priority word in it would be read as the line's level.
fn plain(title: &str) -> String {
    title
        .split_whitespace()
        .map(|w| match w {
            "P0" | "P1" | "P2" | "P3" => "P-",
            w => w,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn overdue(i: &Item) -> String {
    let pass = i.pass.as_deref().unwrap_or("none filed");
    format!(
        "Item {} \"{}\" P{} — OVERDUE: no steward verdict on tip {} by the pass's deadline (pass {pass}); it stays out of landing",
        i.id,
        plain(&i.title),
        i.priority,
        i.tip
    )
}

fn unread(b: &Blind) -> String {
    format!(
        "Item {} — OVERDUE: tip {} cannot be read to ask for a steward verdict, and the pass's deadline has passed; it stays out of landing",
        b.id, b.tip
    )
}

/// The carry after `snap`, what is to be done about it, and the condition effect if one moved.
pub fn decide(
    carry: &Carry,
    snap: &Snapshot,
    now_ms: u64,
) -> (Carry, Vec<Action>, Option<EffectSpec>) {
    let mut next = carry.clone();
    next.through = snap.through.or(next.through);
    next.unselected = snap.unselected.clone();
    let mut actions = Vec::new();
    let mut owing: Vec<String> = Vec::new();
    for item in &snap.items {
        let wants_pass = item.wants_pass();
        if wants_pass {
            actions.push(Action::Dispatch(item.clone()));
        }
        if item.landed {
            if !item.recorded {
                actions.push(Action::Landed(item.clone()));
            }
            if wants_pass || !item.recorded {
                owing.push(item.id.clone());
            }
        }
    }
    owing.extend(
        snap.unreadable
            .iter()
            .filter(|id| carry.watch.find(id, id).is_none())
            .cloned(),
    );
    next.owing = owing;
    let mut held: Vec<Standing> = snap
        .items
        .iter()
        .filter(|i| i.held() && now_ms >= i.due_ms)
        .map(|i| Standing {
            id: i.id.clone(),
            subject: i.id.clone(),
            line: overdue(i),
        })
        .collect();
    held.extend(snap.unreadable.iter().filter_map(|id| {
        carry.watch.find(id, id).cloned().or_else(|| {
            let b = snap.blind.iter().find(|b| &b.id == id)?;
            (now_ms >= b.due_ms).then(|| Standing {
                id: id.clone(),
                subject: id.clone(),
                line: unread(b),
            })
        })
    }));
    let effect = next.watch.pass(NAME, held, now_ms);
    (next, actions, effect)
}

impl StewardChange {
    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("steward-change/boot", STREAM, EventKind::new(TICK, ""))
    }
}

impl Handler for StewardChange {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        let carry = carried::<Carry>(view, &ev.stream, STATE);
        if ev.kind.tag == TICK {
            let asked = Asked {
                through: carry.through,
                unselected: carry.unselected.clone(),
                owing: carry.owing.clone(),
                watch: carry.watch.input(NAME),
            };
            return vec![
                Command::Probe(EffectSpec::probe(
                    OBSERVE,
                    serde_json::to_string(&asked).unwrap_or_default(),
                    OBSERVE_DEADLINE_MS,
                )),
                Command::Timer {
                    at: ev.at + CADENCE_MS,
                    kind: EventKind::new(TICK, ""),
                },
            ];
        }
        if ev.kind.tag == EFFECT_TIMED_OUT {
            if let Some(again) = watch_topics::again(view, ev, &carry.watch.published) {
                return vec![Command::Effect(again)];
            }
        }
        if !answers_observe(view, ev, OBSERVE) {
            return vec![];
        }
        if ev.kind.tag != EFFECT_SUCCEEDED {
            return vec![Command::Due {
                at: ev.at + CADENCE_MS,
            }];
        }
        let Ok(snap) = serde_json::from_str::<Snapshot>(&ev.kind.body) else {
            return vec![];
        };
        let (next, actions, effect) = decide(&carry, &snap, ev.at);
        ctx.event()
            .set("steward_change.overdue", next.watch.held.len() as u64);
        // A steward that never runs changes nothing in the store, so the deadline is its own wake.
        let due = snap
            .items
            .iter()
            .filter(|i| i.held())
            .map(|i| i.due_ms)
            .chain(snap.blind.iter().map(|b| b.due_ms))
            .filter(|due| *due > ev.at)
            .min()
            .map(|at| Command::Due { at });
        let mut out = Vec::new();
        if next != carry {
            let state = EventKind::new(STATE, &serde_json::to_string(&next).unwrap_or_default());
            // Journaled only when something is owed: any other write moves the head the next read sees.
            out.push(
                if carry.through.is_none() || next.watch != carry.watch || next.owing != carry.owing
                {
                    Command::Emit(state)
                } else {
                    Command::Note(state)
                },
            );
        }
        out.extend(actions.iter().map(|a| Command::Effect(a.effect())));
        out.extend(effect.map(Command::Effect));
        out.extend(due);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000_000;

    fn item() -> Item {
        Item {
            id: "sp-x".into(),
            tip: "t1".into(),
            title: "Draw".into(),
            priority: 2,
            due_ms: NOW + 1,
            ..Item::default()
        }
    }

    fn at(carry: &Carry, item: Item, now: u64) -> (Carry, Vec<Action>, Option<EffectSpec>) {
        let snap = Snapshot {
            through: Some(5),
            items: vec![item],
            ..Snapshot::default()
        };
        decide(carry, &snap, now)
    }

    #[test_id(tj7tyeq)]
    #[test]
    fn a_selected_submission_is_dispatched_once_and_held_only_past_its_deadline() {
        let (c, actions, effect) = at(&Carry::default(), item(), NOW);
        assert_eq!(actions, [Action::Dispatch(item())]);
        assert!(c.watch.held.is_empty() && effect.is_none());
        let mut passed = item();
        passed.pass = Some("sp-pass".into());
        let (c, actions, effect) = at(&c, passed.clone(), NOW + 1);
        assert!(actions.is_empty());
        let line = &c.watch.held[0].line;
        assert!(
            line.contains("sp-x") && line.contains("OVERDUE") && line.contains("sp-pass"),
            "{line}"
        );
        assert!(effect.is_some());
        passed.judged = true;
        let (c, _, effect) = at(&c, passed, NOW + 2);
        assert!(c.watch.held.is_empty() && effect.is_some(), "cleared");
    }

    #[test_id(tuehaug)]
    #[test]
    fn an_express_item_is_neither_dispatched_nor_held_before_it_lands() {
        let mut express = item();
        express.express = true;
        let (c, actions, effect) = at(&Carry::default(), express, NOW + 5);
        assert!(actions.is_empty() && c.watch.held.is_empty() && effect.is_none());
    }

    #[test_id(tr0glqd)]
    #[test]
    fn a_landed_item_that_was_skipped_is_dispatched_and_recorded_and_owed_until_both() {
        let mut landed = item();
        (landed.landed, landed.read_after) = (true, true);
        let (c, actions, _) = at(&Carry::default(), landed.clone(), NOW + 5);
        assert_eq!(
            actions,
            [
                Action::Dispatch(landed.clone()),
                Action::Landed(landed.clone())
            ]
        );
        assert_eq!(c.owing, ["sp-x"]);
        assert!(c.watch.held.is_empty(), "never held");
        (landed.pass, landed.recorded) = (Some("sp-pass".into()), true);
        let (c, actions, _) = at(&c, landed, NOW + 6);
        assert!(actions.is_empty() && c.owing.is_empty());
    }
}
