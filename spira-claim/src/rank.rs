//! Claim selection: the stacked-dependents claimability rule (machine mode) and the
//! claim rank. Pure. DESIGN.md §2 `select`, §3.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use lifecycle::bead::{BeadState, HoldKind, Stack};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// A `bd ready`/`bd list --json` row — only the fields read.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct ReadyRow {
    pub id: String,
    /// Content only: carried so a ready set handed to a display (the cockpit's NEXT rows)
    /// names each bead without a second read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Set from the lifecycle row by [`mark_express`]; never read from bd.
    #[serde(default, skip_serializing)]
    pub express: bool,
    #[serde(default, deserialize_with = "lenient_i64")]
    pub priority: Option<i64>,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default, deserialize_with = "null_vec")]
    pub labels: Vec<String>,
    #[serde(default)]
    pub issue_type: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub defer_until: Option<String>,
    #[serde(default, deserialize_with = "null_vec")]
    pub dependencies: Vec<Dependency>,
    /// Read only under a bias: the GitHub reference the item was filed from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_ref: Option<String>,
    /// Read only under a bias: the Skuld request the item was drafted from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drafted_by: Option<String>,
    /// Read only under a bias: the item this one was filed as the fix, remainder or mender
    /// item of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub came_from: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Dependency {
    #[serde(default)]
    pub issue_id: Option<String>,
    #[serde(default, alias = "id")]
    pub depends_on_id: Option<String>,
    #[serde(default, rename = "type", alias = "dependency_type")]
    pub dep_type: Option<String>,
}

fn null_vec<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Vec<T>, D::Error> {
    Ok(Option::<Vec<T>>::deserialize(d)?.unwrap_or_default())
}

fn lenient_i64<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    })
}

impl ReadyRow {
    pub fn label_value(&self, prefix: &str) -> Option<&str> {
        self.labels.iter().find_map(|l| l.strip_prefix(prefix))
    }
    pub fn prio(&self) -> i64 {
        self.priority.unwrap_or(99)
    }
}

/// Parse a JSON array (or single object, or null/empty) of rows. Empty text is zero rows —
/// `json.loads(sys.stdin.read() or "[]")`, as epic_rank_rows reads it.
pub fn parse_ready(text: &str) -> Result<Vec<ReadyRow>, String> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(Vec::new());
    }
    let v: Value = serde_json::from_str(t).map_err(|e| format!("ready set is not JSON: {e}"))?;
    let arr = match v {
        Value::Null => return Ok(Vec::new()),
        Value::Array(a) => a,
        other => vec![other],
    };
    arr.into_iter()
        .map(|r| {
            serde_json::from_value::<ReadyRow>(r.clone())
                .map_err(|e| format!("bad ready row ({e}): {r}"))
        })
        .collect()
}

/// epic_parent_lookup's output: `{"prio": {epic: priority}, "started": [epic, ...]}`.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct EpicLookup {
    #[serde(default)]
    pub prio: BTreeMap<String, i64>,
    #[serde(default)]
    pub started: Vec<String>,
}

pub fn parse_lookup(text: &str) -> Result<EpicLookup, String> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(EpicLookup::default());
    }
    serde_json::from_str(t).map_err(|e| format!("epic lookup is not JSON: {e}"))
}

/// The distinct parents a ready set references, sorted; only those that are epics group.
pub fn parents(rows: &[ReadyRow]) -> Vec<String> {
    rows.iter()
        .filter_map(|r| r.parent.clone())
        .filter(|p| !p.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// An epic is started when any child's lifecycle row has left the queue: a dwarf holds it
/// (WORKING) or the builder has handed it on (SUBMITTED onwards, or over) — what bd's
/// "in progress, closed, or open with the submitted label" meant (epic_parent_lookup's
/// rule). A child read from its lifecycle row, never bd status (design §3.4, sp-mve9i); a
/// child with no row has not started anything.
pub fn epic_started(children: &[ReadyRow], lc: &HashMap<String, LifecycleRow>) -> bool {
    children.iter().any(|c| {
        lc.get(&c.id)
            .is_some_and(|r| !matches!(r.state, BeadState::Ready | BeadState::Rework))
    })
}

/// The operator's order of groups, the labels that mark a repair, and the content of the
/// parents and origins the rows name that are not rows themselves, which a group is read from.
#[derive(Debug, Clone, Copy)]
pub struct Grouping<'a> {
    pub rules: &'a [String],
    pub parents: &'a BTreeMap<String, ReadyRow>,
    pub repair_labels: &'a [String],
}

pub use bias_pure::{Place, LINEAGE_HOPS};

impl bias_pure::Facts for ReadyRow {
    fn id(&self) -> &str {
        &self.id
    }
    fn parent(&self) -> Option<&str> {
        self.parent.as_deref()
    }
    fn labels(&self) -> &[String] {
        &self.labels
    }
    fn external_ref(&self) -> Option<&str> {
        self.external_ref.as_deref()
    }
    fn drafted_by(&self) -> Option<&str> {
        self.drafted_by.as_deref()
    }
    fn came_from(&self) -> Option<&str> {
        self.came_from.as_deref()
    }
}

impl Grouping<'_> {
    /// `r`'s place in the bias: a repair is in no group; else the group of the first rule `r`
    /// or its parent matches, else of the item it came from, else one past the last rule
    /// (`rest`).
    pub fn place(&self, r: &ReadyRow, rows: &[ReadyRow]) -> Place {
        bias_pure::Bias::new(self.rules, self.repair_labels, |id| {
            self.parents
                .get(id)
                .or_else(|| rows.iter().find(|x| x.id == id))
        })
        .place(r)
    }
}

/// What orders a bead: express, then REWORK (by bead priority), then a repair, then fresh work
/// by its group's place in the operator's bias, then bead priority, which is a floor within the group; the epic's
/// priority and started-ness only break ties among equal bead priority
/// (law-a-beads-priority-is-a-floor).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Tier {
    express: u8,
    /// 0 = REWORK, 1 = fresh.
    fresh: u8,
    /// 0 = a repair under a bias, which no group outranks.
    repair: u8,
    group: usize,
    bead_priority: i64,
    epic_priority: i64,
    epic_started: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Ranked {
    pub epic_priority: i64,
    /// 0 = Express: ahead of every non-Express bead, REWORK and every priority included
    /// (law-a-beads-priority-is-a-floor; sp-2kntz0).
    pub express: u8,
    /// 0 = the epic has started (sorts first).
    pub epic_started: u8,
    pub bead_priority: i64,
    /// 0 = an unheld REWORK bead with a tip: ranks ahead of all fresh READY work, and
    /// ignores epic priority and started-ness among its own kind.
    pub rework: u8,
    /// 0 = resumable (sorts first).
    pub resumable: u8,
    pub age: String,
    pub id: String,
    pub epic_id: String,
    /// Where the bias puts the bead; the default with no bias.
    #[serde(skip)]
    pub place: Place,
}

impl Ranked {
    fn tier(&self) -> Tier {
        if self.rework == 0 {
            Tier {
                express: self.express,
                fresh: 0,
                repair: 1,
                group: 0,
                bead_priority: self.bead_priority,
                epic_priority: 0,
                epic_started: 0,
            }
        } else {
            Tier {
                express: self.express,
                fresh: 1,
                repair: u8::from(!self.place.repair),
                group: self.place.group,
                bead_priority: self.bead_priority,
                epic_priority: self.epic_priority,
                epic_started: self.epic_started.into(),
            }
        }
    }
    fn key(&self) -> (Tier, u8, &str, &str, &str) {
        (
            self.tier(),
            self.resumable,
            &self.age,
            &self.id,
            &self.epic_id,
        )
    }
    pub fn tsv(&self) -> String {
        format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            self.epic_priority,
            self.epic_started,
            self.bead_priority,
            self.resumable,
            self.age,
            self.id,
            self.epic_id
        )
    }
}

pub fn rank_one(
    r: &ReadyRow,
    lookup: &EpicLookup,
    resumable: &BTreeSet<String>,
    rework: &BTreeSet<String>,
    place: Place,
) -> Ranked {
    // The lookup lists only epics, so any other parent is no grouping at all.
    let epic = r
        .parent
        .as_deref()
        .and_then(|p| lookup.prio.get_key_value(p));
    Ranked {
        epic_priority: epic.map_or(r.prio(), |(_, prio)| (*prio).min(r.prio())),
        express: if r.express { 0 } else { 1 },
        epic_started: if epic.is_some_and(|(id, _)| lookup.started.contains(id)) {
            0
        } else {
            1
        },
        bead_priority: r.prio(),
        rework: if rework.contains(&r.id) { 0 } else { 1 },
        resumable: if resumable.contains(&r.id) { 0 } else { 1 },
        age: r
            .created_at
            .clone()
            .or_else(|| r.updated_at.clone())
            .unwrap_or_default(),
        id: r.id.clone(),
        epic_id: epic.map_or(&r.id, |(id, _)| id).clone(),
        place,
    }
}

fn place_of(r: &ReadyRow, rows: &[ReadyRow], grouping: Option<&Grouping>) -> Place {
    grouping.map_or_else(Place::default, |g| g.place(r, rows))
}

/// Best first. Epic/event rows are dropped defensively (READY_ARGS excludes them already).
pub fn rank(
    rows: &[ReadyRow],
    lookup: &EpicLookup,
    resumable: &BTreeSet<String>,
    rework: &BTreeSet<String>,
    grouping: Option<&Grouping>,
) -> Vec<Ranked> {
    let mut v: Vec<Ranked> = rows
        .iter()
        .filter(|r| !is_container(r))
        .map(|r| rank_one(r, lookup, resumable, rework, place_of(r, rows, grouping)))
        .collect();
    v.sort_by(|a, b| a.key().cmp(&b.key()));
    v
}

pub fn is_container(r: &ReadyRow) -> bool {
    matches!(r.issue_type.as_deref(), Some("epic") | Some("event"))
}

/// dwarf.sh's band lines for the best tier — express first, then REWORK beads by bead
/// priority, else the best (group, bead priority, epic priority, epic started):
/// `id|branch|repo|eprio|estarted|bprio`,
/// in input order.
pub fn top_tier(
    rows: &[ReadyRow],
    lookup: &EpicLookup,
    rework: &BTreeSet<String>,
    grouping: Option<&Grouping>,
) -> Vec<String> {
    let none = BTreeSet::new();
    let ranked: Vec<(&ReadyRow, Tier)> = rows
        .iter()
        .filter(|r| !is_container(r))
        .map(|r| {
            let k = rank_one(r, lookup, &none, rework, place_of(r, rows, grouping));
            (r, k.tier())
        })
        .collect();
    let Some(best) = ranked.iter().map(|(_, t)| *t).min() else {
        return Vec::new();
    };
    ranked
        .iter()
        .filter(|(_, t)| *t == best)
        .map(|(r, _)| {
            format!(
                "{}|{}|{}|{}|{}|{}",
                r.id,
                r.label_value("branch:").unwrap_or(""),
                r.label_value("repo:").unwrap_or(""),
                best.epic_priority,
                best.epic_started,
                best.bead_priority
            )
        })
        .collect()
}

/// Ids from a resumable file: comma- or whitespace-separated.
pub fn parse_id_set(text: &str) -> BTreeSet<String> {
    text.split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

// ---- machine mode: the stacked-dependents claim rule --------------------------------------

/// A `spira-lc list` row. Dolt returns columns string-valued, so each field accepts either
/// the string or its native JSON type.
#[derive(Debug, Clone, PartialEq)]
pub struct LifecycleRow {
    pub bead_id: String,
    pub state: BeadState,
    pub holds: BTreeSet<HoldKind>,
    pub stack_depth: u32,
    /// The row's own certified tip — `None` for a row never submitted, or one whose tip
    /// column came back empty. The stack proposal a dependent builds names this, not the
    /// bd branch head, so a prerequisite that never certifies is never stackable regardless
    /// of state.
    pub tip: Option<String>,
    /// An unexpired `wait` snooze's end, resolved against the clock at parse time.
    pub snoozed_until: Option<i64>,
    /// A dependent's stacked base failed to merge this row's tip; set by [`mark_stack_conflicts`].
    pub stack_conflict: bool,
    /// The standing waits that name this row; set by [`mark_stack_conflicts`].
    pub waits: Vec<spira_config::stack_conflict::Wait>,
    /// A round or a gate found this row's tip red; nothing stacks on it (`spira-lc list`'s `known_red`).
    pub known_red: bool,
    /// A directed claim has reserved the row (`spira-lc list`'s `takeover`).
    pub taken_over: bool,
    /// The stack recorded on the row at its last claim, and the reason it last left the
    /// queue — what the machine's REWORK `Claim` compares a proposal against.
    pub stack: Stack,
    pub reason: Option<String>,
}

pub fn mark_express(rows: &mut [ReadyRow], express: &BTreeSet<String>) {
    for r in rows {
        r.express = express.contains(&r.id);
    }
}

/// The beads whose lifecycle row carries Express (`spira-lc list`'s `express` column,
/// string-valued like the rest).
pub fn express_ids(text: &str) -> Result<BTreeSet<String>, String> {
    let v: Value = serde_json::from_str(text.trim())
        .map_err(|e| format!("lifecycle snapshot is not JSON: {e}"))?;
    let on = |r: &Value| match r.get("express") {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_u64().unwrap_or(0) != 0,
        Some(Value::String(s)) => matches!(s.trim(), "1" | "true"),
        _ => false,
    };
    Ok(v.as_array()
        .into_iter()
        .flatten()
        .filter(|r| on(r))
        .filter_map(|r| r.get("bead_id").and_then(Value::as_str).map(str::to_string))
        .collect())
}

pub fn parse_lifecycle(text: &str) -> Result<HashMap<String, LifecycleRow>, String> {
    let t = text.trim();
    if t.is_empty() {
        return Err("empty lifecycle snapshot".into());
    }
    let v: Value =
        serde_json::from_str(t).map_err(|e| format!("lifecycle snapshot is not JSON: {e}"))?;
    let arr = match v {
        Value::Array(a) => a,
        Value::Null => Vec::new(),
        other => vec![other],
    };
    let mut out = HashMap::new();
    for r in arr {
        let id = r
            .get("bead_id")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("lifecycle row without bead_id: {r}"))?;
        let st = r.get("state").and_then(Value::as_str).unwrap_or("");
        let state = BeadState::from_str(st)
            .ok_or_else(|| format!("lifecycle row {id}: bad state {st:?}"))?;
        let holds_v = match r.get("holds") {
            Some(Value::String(s)) if s.trim().is_empty() => Value::Null,
            Some(Value::String(s)) => {
                serde_json::from_str(s).map_err(|e| format!("lifecycle row {id}: holds: {e}"))?
            }
            Some(v) => v.clone(),
            None => Value::Null,
        };
        let mut holds = BTreeSet::new();
        for h in holds_v.as_array().into_iter().flatten() {
            let s = h.as_str().unwrap_or("");
            // An unknown hold kind refuses the bead rather than being ignored.
            holds.insert(HoldKind::from_str(s).unwrap_or(HoldKind::Manual));
        }
        let stack_depth = match r.get("stack_depth") {
            Some(Value::Number(n)) => n.as_u64().unwrap_or(0) as u32,
            Some(Value::String(s)) => s.trim().parse().unwrap_or(0),
            _ => 0,
        };
        let tip = match r.get("tip") {
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            _ => None,
        };
        let snoozed_until = match r.get("reason") {
            Some(Value::String(reason)) if holds.contains(&HoldKind::Wait) => {
                spira_store::lc_state::snooze_until(reason)
                    .filter(|t| *t > crate::ready::now_epoch())
            }
            _ => None,
        };
        let stack: Stack = match r.get("stack") {
            Some(Value::String(s)) if !s.trim().is_empty() => {
                serde_json::from_str(s).map_err(|e| format!("lifecycle row {id}: stack: {e}"))?
            }
            Some(v @ Value::Object(_)) => serde_json::from_value(v.clone())
                .map_err(|e| format!("lifecycle row {id}: stack: {e}"))?,
            _ => Stack::new(),
        };
        let reason = match r.get("reason") {
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            _ => None,
        };
        let known_red = match r.get("known_red") {
            Some(Value::Bool(b)) => *b,
            Some(Value::Number(n)) => n.as_u64().unwrap_or(0) != 0,
            Some(Value::String(s)) => matches!(s.trim(), "1" | "true"),
            _ => false,
        };
        out.insert(
            id.to_string(),
            LifecycleRow {
                bead_id: id.to_string(),
                state,
                holds,
                stack_depth,
                tip,
                snoozed_until,
                stack_conflict: false,
                waits: Vec::new(),
                known_red,
                taken_over: r.get("takeover").is_some_and(|t| !t.is_null()),
                stack,
                reason,
            },
        );
    }
    Ok(out)
}

pub fn mark_stack_conflicts(lc: &mut HashMap<String, LifecycleRow>, run: &std::path::Path) {
    let waits = spira_config::stack_conflict::waits(run);
    for r in lc.values_mut() {
        r.waits = waits
            .iter()
            .filter(|w| w.parties.contains_key(&r.bead_id))
            .cloned()
            .collect();
        r.stack_conflict = matches!(r.state, BeadState::Certified | BeadState::InDelivery)
            && r.tip
                .as_deref()
                .is_some_and(|t| spira_config::stack_conflict::holds(run, &r.bead_id, t));
    }
}

/// A blocker's bd record (bd list --id … --status all).
pub fn index_rows(rows: Vec<ReadyRow>) -> HashMap<String, ReadyRow> {
    rows.into_iter().map(|r| (r.id.clone(), r)).collect()
}

/// What a candidate may wait on: its parent, then its `blocks` targets. A `blocks` edge onto the
/// candidate's own parent is read as parent-child, not a second blocker.
pub fn blockers(r: &ReadyRow) -> Vec<String> {
    let parent = r
        .parent
        .iter()
        .filter(|p| !p.is_empty() && **p != r.id)
        .cloned();
    parent
        .chain(declared_blockers(r))
        .chain(edges::awaits_landed(&r.labels))
        .fold(Vec::new(), |mut all, b| {
            if !all.contains(&b) {
                all.push(b);
            }
            all
        })
}

/// A parent that does not hold its child back, by [`edges::blocks`].
pub(crate) fn parent_exempt(
    cand: &ReadyRow,
    parent: &str,
    lc: &HashMap<String, LifecycleRow>,
) -> bool {
    !edges::blocks(edges::Edge::Parent {
        parent: lc.get(parent).map(|row| (row.state, row.tip.is_some())),
        split: cand.labels.iter().any(|l| l == SPLIT_LABEL),
    })
}

fn declared_blockers(r: &ReadyRow) -> impl Iterator<Item = String> + '_ {
    r.dependencies
        .iter()
        .filter(|d| edges::blocks(edges::Edge::Dep(d.dep_type.as_deref().unwrap_or(""))))
        .filter(|d| d.issue_id.as_deref().is_none_or(|i| i == r.id))
        .filter_map(|d| d.depends_on_id.clone())
        .filter(|b| r.parent.as_deref() != Some(b.as_str()))
}

use spira_config::edges;
use spira_config::nonwork::SPLIT_LABEL;

pub fn all_blockers(rows: &[ReadyRow]) -> Vec<String> {
    rows.iter()
        .flat_map(blockers)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// A work bead is anything that is not a container/decision/event.
fn is_work(r: &ReadyRow) -> bool {
    spira_config::nonwork::is_work_type(r.issue_type.as_deref())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Claimable {
        depth: u32,
    },
    NoOwnRow,
    OwnState(BeadState),
    Held(HoldKind),
    Snoozed(i64),
    Blocked(String),
    TooDeep {
        depth: u32,
        max: u32,
    },
    /// A REWORK row whose gate-red stack the claim would repeat: the machine refuses it.
    StackUnchanged,
    TakenOver,
}

/// An incident waits for its fix to land, a pilgrimage walks the deployed feature, a Skuld
/// session delivers the release: none of them stacks on a blocker that has not landed.
pub fn stack_cap(
    cand: &ReadyRow,
    incident_label: &str,
    pilgrim_label: &str,
    skuld_label: &str,
    stack_max_depth: u32,
) -> u32 {
    let never_stacks = |label: &str| !label.is_empty() && cand.labels.iter().any(|l| l == label);
    if [incident_label, pilgrim_label, skuld_label]
        .into_iter()
        .any(never_stacks)
    {
        0
    } else {
        stack_max_depth
    }
}

/// `integrations` records, one line per integration bead: `<id> <member>...`.
pub type Integrations = Vec<(String, Vec<String>)>;

/// The records of every repo the `rows` belong to, read from `<queue_dir>/<repo>/integrations`.
pub fn load_integrations(queue_dir: &std::path::Path, rows: &[ReadyRow]) -> Integrations {
    let repos: BTreeSet<&str> = rows.iter().filter_map(|r| r.label_value("repo:")).collect();
    repos
        .into_iter()
        .flat_map(|repo| {
            std::fs::read_to_string(queue_dir.join(repo).join("integrations"))
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .filter_map(|l| {
            let mut it = l.split_whitespace().map(str::to_string);
            Some((it.next()?, it.collect()))
        })
        .collect()
}

/// The ids whose lifecycle row `lc` should hold before [`carrier`] is asked.
pub fn integration_ids(ints: &Integrations) -> Vec<String> {
    ints.iter().map(|(id, _)| id.clone()).collect()
}

/// The open integration carrying `member`: one dwarf merges the members, so none is worked
/// alone. An integration with no lifecycle row counts as open, as the round's own check does.
pub fn carrier<'a>(
    member: &str,
    ints: &'a Integrations,
    lc: &HashMap<String, LifecycleRow>,
) -> Option<&'a str> {
    ints.iter()
        .find(|(id, ms)| {
            ms.iter().any(|m| m == member) && lc.get(id).is_none_or(|r| !r.state.is_terminal())
        })
        .map(|(id, _)| id.as_str())
}

pub fn claimable(
    cand: &ReadyRow,
    lc: &HashMap<String, LifecycleRow>,
    bd: &HashMap<String, ReadyRow>,
    stack_max_depth: u32,
) -> Verdict {
    match stack_plan(cand, lc, bd, stack_max_depth) {
        Ok((_, depth)) => Verdict::Claimable { depth },
        Err(v) => v,
    }
}

/// The same claimability rule as [`claimable`], but also returning the stack proposal a
/// claim of `cand` would carry: `{prereq_bead_id: certified_tip}` for every blocker this
/// rule stacked on rather than waited for. `Err(Verdict::TooDeep { depth, .. })` still
/// carries the depth the proposal would have reached, so a caller can hand it to the
/// machine's own `Claim` event and let `DepthExceeded` be the refusal of record rather than
/// duplicating the ceiling check here.
pub fn stack_plan(
    cand: &ReadyRow,
    lc: &HashMap<String, LifecycleRow>,
    bd: &HashMap<String, ReadyRow>,
    stack_max_depth: u32,
) -> Result<(Stack, u32), Verdict> {
    let Some(own) = lc.get(&cand.id) else {
        return Err(Verdict::NoOwnRow);
    };
    if let Some(h) = own.holds.iter().find(|h| **h != HoldKind::Wait) {
        return Err(Verdict::Held(*h));
    }
    if own.taken_over {
        return Err(Verdict::TakenOver);
    }
    if let Some(t) = own.snoozed_until {
        return Err(Verdict::Snoozed(t));
    }
    if !matches!(own.state, BeadState::Ready | BeadState::Rework) {
        return Err(Verdict::OwnState(own.state));
    }
    let own_repo = cand.label_value("repo:");
    let mut stack = Stack::new();
    let mut stacked_max: Option<u32> = None;
    let awaits = edges::awaits_landed(&cand.labels);
    for bid in blockers(cand) {
        let rec = bd.get(&bid);
        if cand.parent.as_deref() == Some(bid.as_str()) && parent_exempt(cand, &bid, lc) {
            continue;
        }
        let ok = match lc.get(&bid) {
            None if awaits.contains(&bid) => false,
            Some(row) if awaits.contains(&bid) => row.state == BeadState::Landed,
            None => spira_config::edges::blocker_finished(
                None,
                rec.map(|r| (r.issue_type.as_deref(), r.status.as_deref())),
            ),
            Some(row) => {
                let is_parent = cand.parent.as_deref() == Some(bid.as_str());
                let stackable = stack_max_depth > 0
                    && !is_parent
                    && !lifecycle::bead::provisional(row.state, row.reason.as_deref())
                    && !row.known_red
                    && rec.is_some_and(|r| {
                        is_work(r) && r.label_value("repo:") == own_repo && own_repo.is_some()
                    });
                match row.state {
                    BeadState::Landed | BeadState::Done => true,
                    BeadState::Certified | BeadState::InDelivery
                        if stackable && row.stack_conflict =>
                    {
                        false
                    }
                    BeadState::Certified | BeadState::InDelivery if stackable => {
                        stacked_max = Some(stacked_max.unwrap_or(0).max(row.stack_depth));
                        if let Some(tip) = &row.tip {
                            stack.insert(bid.clone(), tip.clone());
                        }
                        true
                    }
                    // SUPERSEDED / DROPPED: nothing more will happen to the blocker, so
                    // waiting on it would wait forever (the machine's word, not bd's).
                    s => spira_config::edges::blocker_finished(Some(s), None),
                }
            }
        };
        if !ok {
            return Err(Verdict::Blocked(bid));
        }
    }
    let waiting = stack.keys().find(|b| {
        lc.get(*b)
            .is_some_and(|row| row.waits.iter().any(|w| w.blocks(&stack)))
    });
    if let Some(bid) = waiting {
        return Err(Verdict::Blocked(bid.clone()));
    }
    let depth = stacked_max.map_or(0, |d| d + 1);
    if depth > stack_max_depth {
        return Err(Verdict::TooDeep {
            depth,
            max: stack_max_depth,
        });
    }
    if own.state == BeadState::Rework
        && lifecycle::bead::rework_claim_stack_unchanged(&own.stack, own.reason.as_deref(), &stack)
    {
        return Err(Verdict::StackUnchanged);
    }
    Ok((stack, depth))
}

/// The hard ceiling the spira-config schema enforces (stacked-dependents §1).
pub const STACK_CEILING: u32 = 4;

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, prio: i64, parent: Option<&str>, created: &str) -> ReadyRow {
        ReadyRow {
            id: id.into(),
            priority: Some(prio),
            parent: parent.map(str::to_string),
            created_at: Some(created.into()),
            issue_type: Some("task".into()),
            status: Some("open".into()),
            labels: vec!["repo:spira".into(), format!("branch:spira/{id}")],
            ..Default::default()
        }
    }

    fn ids(r: &[Ranked]) -> Vec<&str> {
        r.iter().map(|k| k.id.as_str()).collect()
    }

    #[test_id(tqgtutg)]
    #[test]
    fn a_childs_own_priority_outranks_a_higher_priority_epic() {
        let rows = vec![
            row("a", 2, Some("E2"), "2026-01-01"),
            row("b", 3, Some("E1"), "2026-01-02"),
        ];
        let lk = EpicLookup {
            prio: [("E2".into(), 2), ("E1".into(), 1)].into(),
            started: vec![],
        };
        assert_eq!(
            ids(&rank(&rows, &lk, &BTreeSet::new(), &BTreeSet::new(), None)),
            ["a", "b"]
        );
    }

    #[test_id(t8a6h45)]
    #[test]
    fn a_p0_child_of_a_p1_epic_outranks_a_standalone_p1() {
        let rows = vec![
            row("solo", 1, None, "2026-01-01"),
            row("kid", 0, Some("E"), "2026-02-01"),
        ];
        let lk = EpicLookup {
            prio: [("E".into(), 1)].into(),
            started: vec![],
        };
        let r = rank(&rows, &lk, &BTreeSet::new(), &BTreeSet::new(), None);
        assert_eq!(ids(&r), ["kid", "solo"]);
        assert_eq!(r[0].epic_priority, 0);
    }

    #[test_id(tt6mhrf)]
    #[test]
    fn epic_grouping_only_breaks_ties_among_equal_bead_priority() {
        let rows = vec![
            row("a", 1, Some("E1"), "2026-01-01"),
            row("b", 0, Some("E2"), "2026-01-02"),
        ];
        let lk = EpicLookup {
            prio: [("E1".into(), 1), ("E2".into(), 1)].into(),
            started: vec!["E1".into()],
        };
        assert_eq!(
            ids(&rank(&rows, &lk, &BTreeSet::new(), &BTreeSet::new(), None)),
            ["b", "a"]
        );
        let lk = EpicLookup {
            prio: [("E1".into(), 0), ("E2".into(), 1)].into(),
            started: vec!["E1".into()],
        };
        assert_eq!(
            ids(&rank(&rows, &lk, &BTreeSet::new(), &BTreeSet::new(), None)),
            ["b", "a"]
        );
    }

    #[test_id(tg4o8ha)]
    #[test]
    fn started_epic_first_at_equal_priority() {
        let rows = vec![
            row("a", 1, Some("E1"), "2026-01-01"),
            row("b", 1, Some("E2"), "2026-01-02"),
        ];
        let lk = EpicLookup {
            prio: [("E1".into(), 1), ("E2".into(), 1)].into(),
            started: vec!["E2".into()],
        };
        assert_eq!(
            ids(&rank(&rows, &lk, &BTreeSet::new(), &BTreeSet::new(), None)),
            ["b", "a"]
        );
    }

    #[test_id(tfjmmkp)]
    #[test]
    fn bead_priority_within_epic_then_resumable_then_oldest() {
        let rows = vec![
            row("old", 1, Some("E"), "2026-01-01"),
            row("new", 1, Some("E"), "2026-02-01"),
            row("res", 1, Some("E"), "2026-03-01"),
            row("hi", 0, Some("E"), "2026-04-01"),
        ];
        let lk = EpicLookup {
            prio: [("E".into(), 0)].into(),
            started: vec![],
        };
        let res: BTreeSet<String> = ["res".to_string()].into();
        assert_eq!(
            ids(&rank(&rows, &lk, &res, &BTreeSet::new(), None)),
            ["hi", "res", "old", "new"]
        );
    }

    #[test_id(t74agoh)]
    #[test]
    fn a_standalone_p1_outranks_a_p2_child_of_a_p0_epic_and_is_its_own_epic() {
        let rows = vec![
            row("solo", 1, None, "2026-01-01"),
            row("kid", 2, Some("E"), "2026-01-01"),
        ];
        let lk = EpicLookup {
            prio: [("E".into(), 0)].into(),
            started: vec![],
        };
        let r = rank(&rows, &lk, &BTreeSet::new(), &BTreeSet::new(), None);
        assert_eq!(ids(&r), ["solo", "kid"]);
        assert_eq!((r[0].epic_id.as_str(), r[0].epic_started), ("solo", 1));
    }

    #[test_id(tda2bvw)]
    #[test]
    fn a_p2_child_of_a_started_p1_epic_ranks_between_a_fresh_p1_and_an_older_p2() {
        let rows = vec![
            row("old", 2, None, "2026-01-01"),
            row("kid", 2, Some("E"), "2026-02-01"),
            row("p1", 1, None, "2026-03-01"),
        ];
        let lk = EpicLookup {
            prio: [("E".into(), 1)].into(),
            started: vec!["E".into()],
        };
        assert_eq!(
            ids(&rank(&rows, &lk, &BTreeSet::new(), &BTreeSet::new(), None)),
            ["p1", "kid", "old"]
        );
    }

    #[test_id(tdegd5u)]
    #[test]
    fn at_equal_bead_priority_the_higher_priority_epic_goes_first_even_unstarted_and_newer() {
        let rows = vec![
            row("a", 2, Some("E1"), "2026-01-01"),
            row("b", 2, Some("E0"), "2026-02-01"),
        ];
        let lk = EpicLookup {
            prio: [("E0".into(), 0), ("E1".into(), 1)].into(),
            started: vec!["E1".into()],
        };
        assert_eq!(
            ids(&rank(&rows, &lk, &BTreeSet::new(), &BTreeSet::new(), None)),
            ["b", "a"]
        );
    }

    #[test_id(tsb5mzl)]
    #[test]
    fn a_parent_absent_from_the_lookup_counts_as_no_parent_even_when_listed_started() {
        let lk = EpicLookup {
            prio: Default::default(),
            started: vec!["T".into()],
        };
        let r = rank_one(
            &row("kid", 2, Some("T"), "t"),
            &lk,
            &BTreeSet::new(),
            &BTreeSet::new(),
            Place::default(),
        );
        assert_eq!(
            (r.epic_priority, r.epic_started, r.epic_id.as_str()),
            (2, 1, "kid")
        );
    }

    #[test_id(ty6mkji)]
    #[test]
    fn epic_missing_from_lookup_uses_bead_priority() {
        let rows = vec![
            row("a", 2, Some("Egone"), "2026-01-01"),
            row("b", 1, None, "2026-01-01"),
        ];
        assert_eq!(
            ids(&rank(
                &rows,
                &EpicLookup::default(),
                &BTreeSet::new(),
                &BTreeSet::new(),
                None
            )),
            ["b", "a"]
        );
    }

    #[test_id(t5z0pfl)]
    #[test]
    fn missing_priority_is_99_and_age_falls_back_to_updated() {
        let mut a = row("a", 0, None, "");
        a.priority = None;
        a.created_at = None;
        a.updated_at = Some("2026-05-05".into());
        let r = rank_one(
            &a,
            &EpicLookup::default(),
            &BTreeSet::new(),
            &BTreeSet::new(),
            Place::default(),
        );
        assert_eq!(
            (r.epic_priority, r.bead_priority, r.age.as_str()),
            (99, 99, "2026-05-05")
        );
    }

    #[test_id(ty186n5)]
    #[test]
    fn ties_break_on_id_deterministically() {
        let rows = vec![row("b", 1, None, "t"), row("a", 1, None, "t")];
        assert_eq!(
            ids(&rank(
                &rows,
                &EpicLookup::default(),
                &BTreeSet::new(),
                &BTreeSet::new(),
                None
            )),
            ["a", "b"]
        );
    }

    #[test_id(te83y9p)]
    #[test]
    fn epics_are_never_ranked() {
        let mut e = row("E", 0, None, "t");
        e.issue_type = Some("epic".into());
        assert!(rank(
            &[e.clone()],
            &EpicLookup::default(),
            &BTreeSet::new(),
            &BTreeSet::new(),
            None
        )
        .is_empty());
        assert!(top_tier(&[e], &EpicLookup::default(), &BTreeSet::new(), None).is_empty());
    }

    #[test_id(tec0you)]
    #[test]
    fn express_ranks_first_whatever_its_id() {
        let mut x = row("p0-z", 0, None, "2026-03-01");
        x.express = true;
        let rows = vec![
            row("p0-a", 0, None, "2026-01-01"),
            row("p0-b", 0, None, "2026-02-01"),
            x,
            row("p1-e", 1, None, "2026-01-01"),
        ];
        let r = rank(
            &rows,
            &EpicLookup::default(),
            &BTreeSet::new(),
            &BTreeSet::new(),
            None,
        );
        assert_eq!(ids(&r), ["p0-z", "p0-a", "p0-b", "p1-e"]);
    }

    /// sp-2kntz0, law-a-beads-priority-is-a-floor: the express label outranks REWORK and every
    /// priority of fresh work. An express bead filed at P1 still goes before a fresh P0 and a
    /// REWORK P2.
    #[test_id(t578prp)]
    #[test]
    fn express_outranks_a_better_priority_and_rework() {
        let mut p1x = row("p1-x", 1, None, "2026-03-01");
        p1x.express = true;
        let rows = vec![
            row("p0-a", 0, None, "2026-01-01"),
            row("p2rw", 2, None, "2026-01-01"),
            p1x,
        ];
        let rw: BTreeSet<String> = ["p2rw".to_string()].into();
        let r = rank(&rows, &EpicLookup::default(), &BTreeSet::new(), &rw, None);
        assert_eq!(ids(&r), ["p1-x", "p2rw", "p0-a"]);
        assert_eq!(
            top_tier(&rows, &EpicLookup::default(), &rw, None),
            ["p1-x|spira/p1-x|spira|1|1|1"]
        );
    }

    /// sp-2kntz0: an express P0 and a non-express P1 both outrank older fresh P2s, in that
    /// order, whatever their ids and ages.
    #[test_id(t6ndfct)]
    #[test]
    fn express_p0_then_p1_ahead_of_older_p2s() {
        let mut x = row("sp-zzz", 0, None, "2026-11-07T00:41:00Z");
        x.express = true;
        let rows = vec![
            row("sp-aaa", 2, None, "2026-10-31T17:30:18Z"),
            row("sp-bbb", 2, None, "2026-10-31T17:33:25Z"),
            row("sp-p1", 1, None, "2026-11-07T20:35:17Z"),
            x,
        ];
        let r = rank(
            &rows,
            &EpicLookup::default(),
            &BTreeSet::new(),
            &BTreeSet::new(),
            None,
        );
        assert_eq!(ids(&r), ["sp-zzz", "sp-p1", "sp-aaa", "sp-bbb"]);
    }

    /// sp-2kntz0: priority is the planning plane's, as filed and as amended — `plan items`
    /// rows are what the ranking reads, so a row re-read after `amend --priority 0` ranks at
    /// P0, ahead of the P1 it was filed beside.
    #[test_id(tni5r8i)]
    #[test]
    fn a_bead_filed_p1_and_amended_to_p0_ranks_at_p0() {
        let filed = r#"[{"id":"sp-am","priority":1,"created_at":"2026-11-07T02:00:00Z","labels":["repo:spira"],"issue_type":"task","dependencies":[]},
                        {"id":"sp-p1","priority":"1","created_at":"2026-11-07T01:00:00Z","labels":["repo:spira"],"issue_type":"task","dependencies":[]}]"#;
        let r = rank(
            &parse_ready(filed).unwrap(),
            &EpicLookup::default(),
            &BTreeSet::new(),
            &BTreeSet::new(),
            None,
        );
        assert_eq!((ids(&r), r[1].bead_priority), (vec!["sp-p1", "sp-am"], 1));
        let amended = filed.replacen(r#""priority":1,"#, r#""priority":"0","#, 1);
        let r = rank(
            &parse_ready(&amended).unwrap(),
            &EpicLookup::default(),
            &BTreeSet::new(),
            &BTreeSet::new(),
            None,
        );
        assert_eq!((ids(&r), r[0].bead_priority), (vec!["sp-am", "sp-p1"], 0));
    }

    #[test_id(td4dckb)]
    #[test]
    fn equal_priority_non_express_takes_the_older_not_the_lower_id() {
        let rows = vec![
            row("a-new", 0, None, "2026-02-01"),
            row("z-old", 0, None, "2026-01-01"),
        ];
        assert_eq!(
            ids(&rank(
                &rows,
                &EpicLookup::default(),
                &BTreeSet::new(),
                &BTreeSet::new(),
                None
            )),
            ["z-old", "a-new"]
        );
        assert_eq!(
            top_tier(&rows, &EpicLookup::default(), &BTreeSet::new(), None).len(),
            2
        );
    }

    #[test_id(tzcx88v)]
    #[test]
    fn tsv_matches_epic_rank_rows_columns() {
        let r = rank_one(
            &row("sp-a", 1, Some("sp-E"), "2026-01-01T00:00:00Z"),
            &EpicLookup {
                prio: [("sp-E".into(), 0)].into(),
                started: vec!["sp-E".into()],
            },
            &BTreeSet::new(),
            &BTreeSet::new(),
            Place::default(),
        );
        assert_eq!(r.tsv(), "0\t0\t1\t1\t2026-01-01T00:00:00Z\tsp-a\tsp-E");
    }

    #[test_id(tt2cx8d)]
    #[test]
    fn rework_outranks_fresh_ready_whatever_its_priority_and_orders_by_priority_then_age() {
        let rows = vec![
            row("p1ready", 1, None, "2026-01-01"),
            row("p0ready", 0, None, "2026-01-01"),
            row("p2rw", 2, None, "2026-03-01"),
            row("p2rw-old", 2, None, "2026-02-01"),
            row("p1rw", 1, Some("E"), "2026-04-01"),
        ];
        let lk = EpicLookup {
            prio: [("E".into(), 3)].into(),
            started: vec![],
        };
        let rw: BTreeSet<String> = ["p2rw", "p2rw-old", "p1rw"].map(String::from).into();
        let r = rank(&rows, &lk, &BTreeSet::new(), &rw, None);
        assert_eq!(ids(&r), ["p1rw", "p2rw-old", "p2rw", "p0ready", "p1ready"]);
        assert_eq!(
            top_tier(&rows, &lk, &rw, None),
            ["p1rw|spira/p1rw|spira|0|0|1"]
        );
    }

    #[test_id(tlwyx8w)]
    #[test]
    fn top_tier_lines() {
        let rows = vec![
            row("a", 1, Some("E"), "t"),
            row("b", 1, Some("E"), "t"),
            row("c", 2, Some("E"), "t"),
        ];
        let lk = EpicLookup {
            prio: [("E".into(), 0)].into(),
            started: vec!["E".into()],
        };
        assert_eq!(
            top_tier(&rows, &lk, &BTreeSet::new(), None),
            ["a|spira/a|spira|0|0|1", "b|spira/b|spira|0|0|1"]
        );
    }

    /// sp-mve9i: a child's progress is its lifecycle row, whatever bd's status says.
    #[test_id(thv3i8m)]
    #[test]
    fn epic_started_rule() {
        let mut c = row("c", 1, None, "t");
        c.status = Some("in_progress".into());
        let at = |st: BeadState| {
            HashMap::from([(
                "c".to_string(),
                LifecycleRow {
                    taken_over: false,
                    bead_id: "c".into(),
                    state: st,
                    holds: BTreeSet::new(),
                    stack_depth: 0,
                    tip: None,
                    snoozed_until: None,
                    stack_conflict: false,
                    waits: Vec::new(),
                    known_red: false,
                    stack: Stack::new(),
                    reason: None,
                },
            )])
        };
        assert!(
            !epic_started(&[c.clone()], &HashMap::new()),
            "no row: nothing started, though bd says in_progress"
        );
        assert!(!epic_started(&[c.clone()], &at(BeadState::Ready)));
        assert!(!epic_started(&[c.clone()], &at(BeadState::Rework)));
        assert!(epic_started(&[c.clone()], &at(BeadState::Working)));
        assert!(epic_started(&[c.clone()], &at(BeadState::Submitted)));
        assert!(epic_started(&[c], &at(BeadState::Landed)));
    }

    #[test_id(tr1x4a0)]
    #[test]
    fn parse_ready_contract() {
        assert!(parse_ready("").unwrap().is_empty());
        assert!(parse_ready("null").unwrap().is_empty());
        assert!(parse_ready("not json").is_err());
        assert!(parse_ready(r#"[{"title":"no id"}]"#).is_err());
        let r =
            parse_ready(r#"{"id":"a","priority":"2","labels":null,"dependencies":null}"#).unwrap();
        assert_eq!(r[0].priority, Some(2));
    }

    // ---- machine mode ----

    fn lcrow(id: &str, st: BeadState, holds: &[HoldKind], depth: u32) -> (String, LifecycleRow) {
        (
            id.into(),
            LifecycleRow {
                taken_over: false,
                bead_id: id.into(),
                state: st,
                holds: holds.iter().copied().collect(),
                stack_depth: depth,
                tip: Some(format!("tip-{id}")),
                snoozed_until: None,
                stack_conflict: false,
                waits: Vec::new(),
                known_red: false,
                stack: Stack::new(),
                reason: None,
            },
        )
    }

    fn blocked_on(id: &str, blocker: &str) -> ReadyRow {
        let mut r = row(id, 1, None, "t");
        r.dependencies.push(Dependency {
            issue_id: Some(id.into()),
            depends_on_id: Some(blocker.into()),
            dep_type: Some("blocks".into()),
        });
        r
    }

    fn bdrec(id: &str, status: &str, ty: &str, repo: &str) -> (String, ReadyRow) {
        let mut r = row(id, 1, None, "t");
        r.status = Some(status.into());
        r.issue_type = Some(ty.into());
        r.labels = vec![format!("repo:{repo}")];
        (id.into(), r)
    }

    #[test_id(t8qbwhj)]
    #[test]
    fn a_member_of_an_open_integration_is_carried_and_the_integration_is_not() {
        let ints: Integrations = vec![("I".into(), vec!["A".into(), "B".into()])];
        let open: HashMap<_, _> = [lcrow("I", BeadState::Ready, &[], 0)].into();
        assert_eq!(carrier("A", &ints, &open), Some("I"));
        assert_eq!(carrier("B", &ints, &open), Some("I"));
        assert_eq!(carrier("I", &ints, &open), None);
        let landed: HashMap<_, _> = [lcrow("I", BeadState::Landed, &[], 0)].into();
        assert_eq!(
            carrier("A", &ints, &landed),
            None,
            "a landed integration carries nothing"
        );
    }

    #[test_id(tcy2yfe)]
    #[test]
    fn stacked_blocker_certified_is_claimable() {
        let lc: HashMap<_, _> = [
            lcrow("B", BeadState::Ready, &[HoldKind::Wait], 0),
            lcrow("A", BeadState::Certified, &[], 0),
        ]
        .into();
        let bd: HashMap<_, _> = [bdrec("A", "open", "task", "spira")].into();
        assert_eq!(
            claimable(&blocked_on("B", "A"), &lc, &bd, 4),
            Verdict::Claimable { depth: 1 }
        );
    }

    #[test_id(tez863n)]
    #[test]
    fn a_rework_on_the_stack_the_gate_went_red_on_is_not_claimable_until_the_tip_moves() {
        let bd: HashMap<_, _> = [bdrec("A", "open", "task", "spira")].into();
        let mut lc: HashMap<_, _> = [
            lcrow("B", BeadState::Rework, &[], 0),
            lcrow("A", BeadState::Certified, &[], 0),
        ]
        .into();
        let b = lc.get_mut("B").unwrap();
        b.stack = Stack::from([("A".to_string(), "tip-A".to_string())]);
        b.reason = Some("suites-failed".into());
        assert_eq!(
            claimable(&blocked_on("B", "A"), &lc, &bd, 4),
            Verdict::StackUnchanged
        );
        lc.get_mut("A").unwrap().tip = Some("moved".into());
        assert_eq!(
            claimable(&blocked_on("B", "A"), &lc, &bd, 4),
            Verdict::Claimable { depth: 1 }
        );
        lc.get_mut("A").unwrap().tip = Some("tip-A".into());
        lc.get_mut("B").unwrap().reason = Some("base_withdrawn: A x".into());
        assert_eq!(
            claimable(&blocked_on("B", "A"), &lc, &bd, 4),
            Verdict::Claimable { depth: 1 },
            "only a gate-red reason repeats"
        );
    }

    #[test_id(tpu8oy8)]
    #[test]
    fn stack_plan_names_the_stacked_prerequisites_tip() {
        let lc: HashMap<_, _> = [
            lcrow("B", BeadState::Ready, &[], 0),
            lcrow("A", BeadState::Certified, &[], 0),
        ]
        .into();
        let bd: HashMap<_, _> = [bdrec("A", "open", "task", "spira")].into();
        let (stack, depth) = stack_plan(&blocked_on("B", "A"), &lc, &bd, 4).unwrap();
        assert_eq!(depth, 1);
        assert_eq!(stack.get("A").map(String::as_str), Some("tip-A"));
    }

    #[test_id(t18rv37)]
    #[test]
    fn a_deletion_waits_for_its_replacement_to_land_and_is_never_stacked_on_it() {
        let mut item = blocked_on("B", "A");
        item.labels
            .push(format!("{}A", edges::AWAITS_LANDED_PREFIX));
        let bd: HashMap<_, _> = [bdrec("A", "open", "task", "spira")].into();
        for st in [
            BeadState::Ready,
            BeadState::Working,
            BeadState::Certified,
            BeadState::InDelivery,
            BeadState::Done,
            BeadState::Dropped,
            BeadState::Superseded,
        ] {
            let lc: HashMap<_, _> =
                [lcrow("B", BeadState::Ready, &[], 0), lcrow("A", st, &[], 0)].into();
            assert_eq!(
                stack_plan(&item, &lc, &bd, 4),
                Err(Verdict::Blocked("A".into())),
                "{st:?}"
            );
        }
        let lc: HashMap<_, _> = [
            lcrow("B", BeadState::Ready, &[], 0),
            lcrow("A", BeadState::Landed, &[], 0),
        ]
        .into();
        assert_eq!(stack_plan(&item, &lc, &bd, 4), Ok((Stack::new(), 0)));
        let ordinary = blocked_on("B", "A");
        let lc: HashMap<_, _> = [
            lcrow("B", BeadState::Ready, &[], 0),
            lcrow("A", BeadState::Done, &[], 0),
        ]
        .into();
        assert!(
            stack_plan(&ordinary, &lc, &bd, 4).is_ok(),
            "an ordinary edge is judged as before"
        );
    }

    #[test_id(tjnw8ic)]
    #[test]
    fn stack_plan_omits_a_landed_blocker_it_does_not_stack_on() {
        let lc: HashMap<_, _> = [
            lcrow("B", BeadState::Ready, &[], 0),
            lcrow("A", BeadState::Landed, &[], 0),
        ]
        .into();
        let bd: HashMap<_, _> = [bdrec("A", "open", "task", "spira")].into();
        let (stack, depth) = stack_plan(&blocked_on("B", "A"), &lc, &bd, 4).unwrap();
        assert_eq!(depth, 0);
        assert!(
            stack.is_empty(),
            "a landed prerequisite is satisfied, not stacked on"
        );
    }

    #[test_id(tmupjiq)]
    #[test]
    fn a_known_red_blocker_is_neither_stacked_on_nor_claimable_and_the_snapshot_column_says_so() {
        let snapshot = r#"[{"bead_id":"A","state":"CERTIFIED","tip":"t","known_red":"1"},{"bead_id":"C","state":"CERTIFIED","tip":"t","known_red":0}]"#;
        let parsed = parse_lifecycle(snapshot).unwrap();
        assert!(parsed["A"].known_red && !parsed["C"].known_red);
        let bd: HashMap<_, _> = [bdrec("A", "open", "task", "spira")].into();
        let mut a = lcrow("A", BeadState::Certified, &[], 0).1;
        a.known_red = true;
        let lc: HashMap<_, _> = [
            lcrow("B", BeadState::Ready, &[], 0),
            ("A".to_string(), a.clone()),
        ]
        .into();
        assert_eq!(
            claimable(&blocked_on("B", "A"), &lc, &bd, 4),
            Verdict::Blocked("A".into())
        );
        assert!(stack_plan(&blocked_on("B", "A"), &lc, &bd, 4).is_err());
        a.known_red = false;
        let lc: HashMap<_, _> = [lcrow("B", BeadState::Ready, &[], 0), ("A".to_string(), a)].into();
        assert_eq!(
            claimable(&blocked_on("B", "A"), &lc, &bd, 4),
            Verdict::Claimable { depth: 1 }
        );
    }

    #[test_id(tx2ffmt)]
    #[test]
    fn stack_plan_too_deep_still_reports_the_attempted_stack() {
        let bd: HashMap<_, _> = [bdrec("A", "open", "task", "spira")].into();
        let lc: HashMap<_, _> = [
            lcrow("B", BeadState::Ready, &[], 0),
            lcrow("A", BeadState::InDelivery, &[], 4),
        ]
        .into();
        let err = stack_plan(&blocked_on("B", "A"), &lc, &bd, 4).unwrap_err();
        assert_eq!(err, Verdict::TooDeep { depth: 5, max: 4 });
    }

    #[test_id(t84srwm)]
    #[test]
    fn a_dependent_of_a_conflicting_parent_is_blocked_until_the_parent_rebases() {
        let tmp = testkit::TempDir::new("rank-sc");
        let run = tmp.path().to_path_buf();
        let bd: HashMap<_, _> = [bdrec("A", "open", "task", "spira")].into();
        let child = blocked_on("B", "A");
        let mut lc: HashMap<_, _> = [
            lcrow("B", BeadState::Ready, &[], 0),
            lcrow("A", BeadState::Certified, &[], 0),
        ]
        .into();
        mark_stack_conflicts(&mut lc, &run);
        assert_eq!(
            claimable(&child, &lc, &bd, 4),
            Verdict::Claimable { depth: 1 },
            "no marker: stacked as before"
        );
        spira_config::stack_conflict::record(&run, "A", "tip-A");
        mark_stack_conflicts(&mut lc, &run);
        assert_eq!(claimable(&child, &lc, &bd, 4), Verdict::Blocked("A".into()));
        lc.get_mut("A").unwrap().tip = Some("tip-A-rebased".into());
        mark_stack_conflicts(&mut lc, &run);
        assert_eq!(
            claimable(&child, &lc, &bd, 4),
            Verdict::Claimable { depth: 1 },
            "the parent's tip moved"
        );
    }

    #[test_id(tcw283c)]
    #[test]
    fn an_old_marker_on_an_in_delivery_parent_does_not_block_its_dependent() {
        let tmp = testkit::TempDir::new("rank-sc-old");
        let run = tmp.path().to_path_buf();
        let bd: HashMap<_, _> = [bdrec("A", "open", "task", "spira")].into();
        let child = blocked_on("B", "A");
        let mut lc: HashMap<_, _> = [
            lcrow("B", BeadState::Rework, &[], 0),
            lcrow("A", BeadState::InDelivery, &[], 0),
        ]
        .into();
        spira_config::stack_conflict::record(&run, "A", "tip-A");
        mark_stack_conflicts(&mut lc, &run);
        assert_eq!(
            claimable(&child, &lc, &bd, 4),
            Verdict::Blocked("A".into()),
            "a fresh marker blocks"
        );
        let old = std::time::SystemTime::now()
            - spira_config::stack_conflict::MAX_AGE
            - std::time::Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(run.join("stack-conflict").join("A"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        mark_stack_conflicts(&mut lc, &run);
        assert_eq!(
            claimable(&child, &lc, &bd, 4),
            Verdict::Claimable { depth: 1 }
        );
    }

    #[test_id(t8rdcob)]
    #[test]
    fn a_dependent_of_an_unbuildable_stack_stays_blocked_with_no_lapse() {
        let tmp = testkit::TempDir::new("rank-sw");
        let run = tmp.path().to_path_buf();
        let bd: HashMap<_, _> = [
            bdrec("A", "open", "task", "spira"),
            bdrec("C", "open", "task", "spira"),
        ]
        .into();
        let mut both = blocked_on("B", "A");
        both.dependencies
            .push(blocked_on("B", "C").dependencies.remove(0));
        let mut lc: HashMap<_, _> = [
            lcrow("B", BeadState::Ready, &[], 0),
            lcrow("A", BeadState::Certified, &[], 0),
            lcrow("C", BeadState::Certified, &[], 0),
        ]
        .into();
        spira_config::stack_conflict::record_wait(
            &run,
            &spira_config::stack_conflict::Wait {
                parties: [("A", "tip-A"), ("C", "tip-C")]
                    .map(|(a, b)| (a.to_string(), b.to_string()))
                    .into(),
                repo: run.clone(),
                cause: spira_config::stack_conflict::Cause::Conflict {
                    landing_ref: "main".into(),
                    landing_tip: "l1".into(),
                },
            },
        )
        .unwrap();
        for _ in 0..3 {
            mark_stack_conflicts(&mut lc, &run);
            assert_eq!(claimable(&both, &lc, &bd, 4), Verdict::Blocked("A".into()));
        }
        assert_eq!(
            claimable(&blocked_on("B", "A"), &lc, &bd, 4),
            Verdict::Claimable { depth: 1 },
            "one side of a pair alone merges"
        );
        lc.get_mut("C").unwrap().tip = Some("tip-C2".into());
        mark_stack_conflicts(&mut lc, &run);
        assert_eq!(
            claimable(&both, &lc, &bd, 4),
            Verdict::Claimable { depth: 1 }
        );
    }

    #[test_id(t6779cj)]
    #[test]
    fn a_dependent_waiting_on_a_conflicting_blocker_is_released_when_the_blocker_lands() {
        let tmp = testkit::TempDir::new("rank-sc-land");
        let run = tmp.path().to_path_buf();
        let bd: HashMap<_, _> = [bdrec("A", "open", "task", "spira")].into();
        let child = blocked_on("B", "A");
        let mut lc: HashMap<_, _> = [
            lcrow("B", BeadState::Rework, &[], 0),
            lcrow("A", BeadState::Certified, &[], 0),
        ]
        .into();
        spira_config::stack_conflict::record(&run, "A", "tip-A");
        mark_stack_conflicts(&mut lc, &run);
        assert_eq!(claimable(&child, &lc, &bd, 4), Verdict::Blocked("A".into()));
        lc.get_mut("A").unwrap().state = BeadState::Landed;
        assert_eq!(
            claimable(&child, &lc, &bd, 4),
            Verdict::Claimable { depth: 0 },
            "landed: one rebase, no stack"
        );
    }

    #[test_id(trakf1v)]
    #[test]
    fn stacked_blocker_only_submitted_waits() {
        let lc: HashMap<_, _> = [
            lcrow("B", BeadState::Ready, &[], 0),
            lcrow("A", BeadState::Submitted, &[], 0),
        ]
        .into();
        let bd: HashMap<_, _> = [bdrec("A", "open", "task", "spira")].into();
        assert_eq!(
            claimable(&blocked_on("B", "A"), &lc, &bd, 4),
            Verdict::Blocked("A".into())
        );
    }

    #[test_id(tqjht3h)]
    #[test]
    fn a_blocker_landing_releases_its_dependent_with_no_hand_step_but_a_manual_hold_never_lifts() {
        let bd: HashMap<_, _> = [bdrec("A", "open", "task", "spira")].into();
        let dep = blocked_on("B", "A");
        for blocker in [BeadState::Working, BeadState::Submitted] {
            let lc: HashMap<_, _> = [
                lcrow("B", BeadState::Ready, &[], 0),
                lcrow("A", blocker, &[], 0),
            ]
            .into();
            assert_eq!(
                claimable(&dep, &lc, &bd, 0),
                Verdict::Blocked("A".into()),
                "{blocker:?}"
            );
        }
        let landed: HashMap<_, _> = [
            lcrow("B", BeadState::Ready, &[], 0),
            lcrow("A", BeadState::Landed, &[], 0),
        ]
        .into();
        assert_eq!(
            claimable(&dep, &landed, &bd, 0),
            Verdict::Claimable { depth: 0 }
        );
        let parked: HashMap<_, _> = [
            lcrow("B", BeadState::Ready, &[HoldKind::Manual], 0),
            lcrow("A", BeadState::Landed, &[], 0),
        ]
        .into();
        assert_eq!(
            claimable(&dep, &parked, &bd, 0),
            Verdict::Held(HoldKind::Manual)
        );
    }

    #[test_id(truzm4x)]
    #[test]
    fn blocker_epic_waits_for_close() {
        let lc: HashMap<_, _> = [lcrow("B", BeadState::Ready, &[], 0)].into();
        let open: HashMap<_, _> = [bdrec("E", "open", "epic", "spira")].into();
        assert_eq!(
            claimable(&blocked_on("B", "E"), &lc, &open, 4),
            Verdict::Blocked("E".into())
        );
        let closed: HashMap<_, _> = [bdrec("E", "closed", "epic", "spira")].into();
        assert_eq!(
            claimable(&blocked_on("B", "E"), &lc, &closed, 4),
            Verdict::Claimable { depth: 0 }
        );
        // Even an epic with a lifecycle row certified does not stack.
        let lc2: HashMap<_, _> = [
            lcrow("B", BeadState::Ready, &[], 0),
            lcrow("E", BeadState::Certified, &[], 0),
        ]
        .into();
        assert_eq!(
            claimable(&blocked_on("B", "E"), &lc2, &open, 4),
            Verdict::Blocked("E".into())
        );
    }

    #[test_id(t4ccc9d)]
    #[test]
    fn a_blocks_edge_onto_the_candidates_own_open_epic_does_not_block() {
        let lc: HashMap<_, _> = [lcrow("B", BeadState::Ready, &[], 0)].into();
        let open: HashMap<_, _> = [bdrec("E", "open", "epic", "spira")].into();
        let mut child = blocked_on("B", "E");
        child.parent = Some("E".into());
        assert_eq!(
            claimable(&child, &lc, &open, 4),
            Verdict::Claimable { depth: 0 }
        );
    }

    #[test_id(t76metl)]
    #[test]
    fn cross_repo_blocker_waits_for_landed() {
        let lc: HashMap<_, _> = [
            lcrow("B", BeadState::Ready, &[], 0),
            lcrow("A", BeadState::Certified, &[], 0),
        ]
        .into();
        let bd: HashMap<_, _> = [bdrec("A", "open", "task", "other")].into();
        assert_eq!(
            claimable(&blocked_on("B", "A"), &lc, &bd, 4),
            Verdict::Blocked("A".into())
        );
        let lc2: HashMap<_, _> = [
            lcrow("B", BeadState::Ready, &[], 0),
            lcrow("A", BeadState::Landed, &[], 0),
        ]
        .into();
        assert_eq!(
            claimable(&blocked_on("B", "A"), &lc2, &bd, 4),
            Verdict::Claimable { depth: 0 }
        );
    }

    #[test_id(tr6otlq)]
    #[test]
    fn depth_capped_stack() {
        let bd: HashMap<_, _> = [bdrec("A", "open", "task", "spira")].into();
        let lc: HashMap<_, _> = [
            lcrow("B", BeadState::Ready, &[], 0),
            lcrow("A", BeadState::Certified, &[], 3),
        ]
        .into();
        assert_eq!(
            claimable(&blocked_on("B", "A"), &lc, &bd, 4),
            Verdict::Claimable { depth: 4 }
        );
        let lc: HashMap<_, _> = [
            lcrow("B", BeadState::Ready, &[], 0),
            lcrow("A", BeadState::InDelivery, &[], 4),
        ]
        .into();
        assert_eq!(
            claimable(&blocked_on("B", "A"), &lc, &bd, 4),
            Verdict::TooDeep { depth: 5, max: 4 }
        );
    }

    #[test_id(t8zy4hf)]
    #[test]
    fn stack_max_depth_zero_is_todays_rule() {
        let bd: HashMap<_, _> = [bdrec("A", "open", "task", "spira")].into();
        let lc: HashMap<_, _> = [
            lcrow("B", BeadState::Ready, &[], 0),
            lcrow("A", BeadState::Certified, &[], 0),
        ]
        .into();
        assert_eq!(
            claimable(&blocked_on("B", "A"), &lc, &bd, 0),
            Verdict::Blocked("A".into())
        );
    }

    fn snooze_snapshot(until: i64, hold: &str) -> HashMap<String, LifecycleRow> {
        let reason = spira_store::lc_state::snooze_reason(until);
        parse_lifecycle(&format!(
            r#"[{{"bead_id":"B","state":"READY","holds":["{hold}"],"reason":"{reason}"}}]"#
        ))
        .unwrap()
    }

    #[test_id(to1sd80)]
    #[test]
    fn a_row_reserved_for_a_directed_claim_is_not_claimable_by_a_pool() {
        let bd = HashMap::new();
        let b = row("B", 1, None, "t");
        let free =
            parse_lifecycle(r#"[{"bead_id":"B","state":"READY","holds":[],"takeover":null}]"#)
                .unwrap();
        assert_eq!(
            claimable(&b, &free, &bd, 4),
            Verdict::Claimable { depth: 0 }
        );
        let reserved = parse_lifecycle(r#"[{"bead_id":"B","state":"READY","holds":[],"takeover":{"by":"op","owner":"direct@1.2"}}]"#).unwrap();
        assert_eq!(claimable(&b, &reserved, &bd, 4), Verdict::TakenOver);
    }

    #[test_id(tgs5zkg)]
    #[test]
    fn an_unexpired_wait_snooze_is_not_claimable_and_an_expired_one_is() {
        let bd = HashMap::new();
        let b = row("B", 1, None, "t");
        let future = crate::ready::now_epoch() + 3600;
        assert_eq!(
            claimable(&b, &snooze_snapshot(future, "wait"), &bd, 4),
            Verdict::Snoozed(future)
        );
        assert_eq!(
            claimable(
                &b,
                &snooze_snapshot(crate::ready::now_epoch() - 1, "wait"),
                &bd,
                4
            ),
            Verdict::Claimable { depth: 0 }
        );
        assert_eq!(
            claimable(&b, &snooze_snapshot(future, "manual"), &bd, 4),
            Verdict::Held(HoldKind::Manual),
            "only a wait hold snoozes"
        );
        assert!(crate::ready::lifecycle_ready_ids(&snooze_snapshot(future, "wait")).is_empty());
    }

    #[test_id(twmulr9)]
    #[test]
    fn own_row_rules() {
        let bd = HashMap::new();
        let b = row("B", 1, None, "t");
        assert_eq!(claimable(&b, &HashMap::new(), &bd, 4), Verdict::NoOwnRow);
        let lc: HashMap<_, _> = [lcrow("B", BeadState::Ready, &[HoldKind::Poison], 0)].into();
        assert_eq!(claimable(&b, &lc, &bd, 4), Verdict::Held(HoldKind::Poison));
        let lc: HashMap<_, _> = [lcrow("B", BeadState::Working, &[], 0)].into();
        assert_eq!(
            claimable(&b, &lc, &bd, 4),
            Verdict::OwnState(BeadState::Working)
        );
        let lc: HashMap<_, _> = [lcrow("B", BeadState::Rework, &[HoldKind::Wait], 0)].into();
        assert_eq!(claimable(&b, &lc, &bd, 4), Verdict::Claimable { depth: 0 });
    }

    /// sp-mve9i: a rowless work blocker is not live work — bd's status is not read for it;
    /// a rowless gate is a non-work bead whose bd status is its state.
    #[test_id(tsic55w)]
    #[test]
    fn blocker_with_no_lifecycle_row() {
        let lc: HashMap<_, _> = [lcrow("B", BeadState::Ready, &[], 0)].into();
        let open: HashMap<_, _> = [bdrec("A", "open", "task", "spira")].into();
        assert_eq!(
            claimable(&blocked_on("B", "A"), &lc, &open, 4),
            Verdict::Claimable { depth: 0 },
            "bd's open is not read for a work bead"
        );
        // unknown to bd too: blocked (fail closed)
        assert_eq!(
            claimable(&blocked_on("B", "A"), &lc, &HashMap::new(), 4),
            Verdict::Blocked("A".into())
        );
        let gate: HashMap<_, _> = [bdrec("A", "open", "gate", "spira")].into();
        assert_eq!(
            claimable(&blocked_on("B", "A"), &lc, &gate, 4),
            Verdict::Blocked("A".into())
        );
        let gate: HashMap<_, _> = [bdrec("A", "closed", "gate", "spira")].into();
        assert_eq!(
            claimable(&blocked_on("B", "A"), &lc, &gate, 4),
            Verdict::Claimable { depth: 0 }
        );
    }

    /// A SUPERSEDED or DROPPED blocker is over: the machine's terminal word releases it,
    /// whatever bd's status still says.
    #[test_id(t1nvorb)]
    #[test]
    fn terminal_blocker_is_done_by_the_machine() {
        let open: HashMap<_, _> = [bdrec("A", "open", "task", "spira")].into();
        for st in [BeadState::Superseded, BeadState::Dropped] {
            let lc: HashMap<_, _> =
                [lcrow("B", BeadState::Ready, &[], 0), lcrow("A", st, &[], 0)].into();
            assert_eq!(
                claimable(&blocked_on("B", "A"), &lc, &open, 4),
                Verdict::Claimable { depth: 0 },
                "{st:?}"
            );
        }
    }

    #[test_id(t4mcysy)]
    #[test]
    fn a_split_child_and_a_followup_both_wait_for_an_unlanded_parent() {
        let (_, parent) = bdrec("P", "open", "task", "r");
        let mut split = row("P.1", 2, Some("P"), "t");
        split.labels = vec!["repo:r".into(), SPLIT_LABEL.into()];
        let follow = row("P.2", 2, Some("P"), "t");
        let bd: HashMap<_, _> = [("P".to_string(), parent)].into();
        let mut lc: HashMap<_, _> = [
            lcrow("P", BeadState::Rework, &[], 0),
            lcrow("P.1", BeadState::Ready, &[], 0),
            lcrow("P.2", BeadState::Ready, &[], 0),
        ]
        .into();
        assert_eq!(claimable(&split, &lc, &bd, 0), Verdict::Blocked("P".into()));
        assert_eq!(
            claimable(&follow, &lc, &bd, 0),
            Verdict::Blocked("P".into())
        );
        for st in [
            BeadState::Landed,
            BeadState::Done,
            BeadState::Superseded,
            BeadState::Dropped,
        ] {
            lc.get_mut("P").unwrap().state = st;
            assert_eq!(
                claimable(&split, &lc, &bd, 0),
                Verdict::Claimable { depth: 0 },
                "{st:?}"
            );
            assert_eq!(
                claimable(&follow, &lc, &bd, 0),
                Verdict::Claimable { depth: 0 },
                "{st:?}"
            );
        }
    }

    #[test_id(t2m6wor)]
    #[test]
    fn a_tipless_ready_parent_is_a_coordination_bead_for_a_followup_but_not_a_split_child() {
        let (_, parent) = bdrec("P", "open", "task", "r");
        let mut split = row("P.1", 2, Some("P"), "t");
        split.labels = vec!["repo:r".into(), SPLIT_LABEL.into()];
        let follow = row("P.2", 2, Some("P"), "t");
        let bd: HashMap<_, _> = [("P".to_string(), parent)].into();
        let mut lc: HashMap<_, _> = [
            lcrow("P", BeadState::Ready, &[], 0),
            lcrow("P.1", BeadState::Ready, &[], 0),
            lcrow("P.2", BeadState::Ready, &[], 0),
        ]
        .into();
        lc.get_mut("P").unwrap().tip = None;
        assert_eq!(
            claimable(&follow, &lc, &bd, 0),
            Verdict::Claimable { depth: 0 }
        );
        assert_eq!(claimable(&split, &lc, &bd, 0), Verdict::Blocked("P".into()));
        lc.get_mut("P").unwrap().tip = Some("abc".into());
        assert_eq!(
            claimable(&follow, &lc, &bd, 0),
            Verdict::Blocked("P".into())
        );
    }

    #[test_id(tanw8yh)]
    #[test]
    fn only_parented_rows_add_a_parent_to_the_blockers_to_fetch() {
        assert!(all_blockers(&[row("A", 1, None, "t"), row("B", 1, None, "t")]).is_empty());
        assert_eq!(
            all_blockers(&[row("A", 1, None, "t"), row("B", 1, Some("P"), "t")]),
            ["P"]
        );
    }

    #[test_id(tijz9mj)]
    #[test]
    fn a_child_of_an_open_epic_is_claimable_without_a_blocks_edge() {
        let lc: HashMap<_, _> = [lcrow("B", BeadState::Ready, &[], 0)].into();
        let open: HashMap<_, _> = [bdrec("E", "open", "epic", "spira")].into();
        assert_eq!(
            claimable(&row("B", 1, Some("E"), "t"), &lc, &open, 4),
            Verdict::Claimable { depth: 0 }
        );
    }

    #[test_id(tw3uwnr)]
    #[test]
    fn a_child_stacks_on_a_certified_blocker_but_waits_for_a_certified_parent() {
        let bd: HashMap<_, _> = [bdrec("P", "open", "task", "spira")].into();
        let lc: HashMap<_, _> = [
            lcrow("B", BeadState::Ready, &[], 0),
            lcrow("P", BeadState::Certified, &[], 0),
        ]
        .into();
        let declared = blocked_on("B", "P");
        assert_eq!(
            claimable(&declared, &lc, &bd, 4),
            Verdict::Claimable { depth: 1 }
        );
        assert_eq!(
            claimable(&declared, &lc, &bd, 0),
            Verdict::Blocked("P".into())
        );
        for st in [BeadState::Certified, BeadState::InDelivery] {
            let lc: HashMap<_, _> =
                [lcrow("B", BeadState::Ready, &[], 0), lcrow("P", st, &[], 0)].into();
            assert_eq!(
                claimable(&row("B", 1, Some("P"), "t"), &lc, &bd, 4),
                Verdict::Blocked("P".into()),
                "{st:?}"
            );
        }
    }

    #[test_id(thb5hrs)]
    #[test]
    fn parent_child_and_relates_edges_do_not_block() {
        let lc: HashMap<_, _> = [lcrow("B", BeadState::Ready, &[], 0)].into();
        let mut b = row("B", 1, Some("E"), "t");
        b.dependencies.push(Dependency {
            issue_id: Some("B".into()),
            depends_on_id: Some("E".into()),
            dep_type: Some("parent-child".into()),
        });
        b.dependencies.push(Dependency {
            issue_id: Some("B".into()),
            depends_on_id: Some("X".into()),
            dep_type: Some("relates-to".into()),
        });
        assert_eq!(
            claimable(&b, &lc, &HashMap::new(), 4),
            Verdict::Claimable { depth: 0 }
        );
    }

    #[test_id(tfiolbf)]
    #[test]
    fn parse_lifecycle_string_valued_rows() {
        let m = parse_lifecycle(r#"[{"bead_id":"a","state":"CERTIFIED","holds":"[\"wait\"]","stack_depth":"2"},{"bead_id":"b","state":"READY","holds":"","version":"3"}]"#).unwrap();
        assert_eq!(m["a"].state, BeadState::Certified);
        assert!(m["a"].holds.contains(&HoldKind::Wait));
        assert_eq!(m["a"].stack_depth, 2);
        assert!(m["b"].holds.is_empty());
        assert!(parse_lifecycle("").is_err());
        assert!(parse_lifecycle(r#"[{"bead_id":"a","state":"NOPE"}]"#).is_err());
    }

    #[test_id(t8mv15i)]
    #[test]
    fn express_ids_reads_the_column_in_every_encoding_and_refuses_non_json() {
        let ids = express_ids(r#"[{"bead_id":"a","express":"1"},{"bead_id":"b","express":0},{"bead_id":"c","express":true},{"bead_id":"d"},{"bead_id":"e","express":"0"}]"#).unwrap();
        assert_eq!(ids.into_iter().collect::<Vec<_>>(), ["a", "c"]);
        assert!(express_ids("nope").is_err());
    }

    /// The row `spira-lc list` prints (the fixture its own test pins), through the same
    /// parse and claimability rule `select --blockers machine` runs.
    fn epic_blocked_count(epic_status: &str) -> usize {
        let lc = parse_lifecycle(include_str!("../tests/fixtures/lc-list-row.json")).unwrap();
        let ready = parse_ready(r#"[{"id":"sp-epicb","priority":1,"labels":["repo:spira"],"issue_type":"task","dependencies":[{"issue_id":"sp-epicb","depends_on_id":"sp-epic","type":"blocks"}]}]"#).unwrap();
        let records = parse_ready(&format!(r#"[{{"id":"sp-epic","status":"{epic_status}","issue_type":"epic","labels":["repo:spira"]}}]"#)).unwrap();
        let bd = index_rows(records);
        ready
            .iter()
            .filter(|r| matches!(claimable(r, &lc, &bd, 0), Verdict::Claimable { .. }))
            .count()
    }

    #[test_id(ti59qr8)]
    #[test]
    fn a_candidate_blocked_on_an_open_epic_stays_blocked_and_is_admitted_once_the_epic_closes() {
        assert_eq!(epic_blocked_count("open"), 0);
        assert_eq!(epic_blocked_count("closed"), 1);
    }

    fn labelled(mut r: ReadyRow, labels: &[&str]) -> ReadyRow {
        r.labels.extend(labels.iter().map(|l| l.to_string()));
        r
    }

    fn rules(r: &[&str]) -> Vec<String> {
        r.iter().map(|x| x.to_string()).collect()
    }

    fn repair_labels() -> Vec<String> {
        ["incident", "spira-red-tracker", "mender-failure"]
            .map(String::from)
            .to_vec()
    }

    fn order(
        rows: &[ReadyRow],
        bias: &[&str],
        parents: &[ReadyRow],
        rework: &[&str],
    ) -> Vec<String> {
        let rules = rules(bias);
        let parents = parents.iter().map(|p| (p.id.clone(), p.clone())).collect();
        let grouping = Grouping {
            rules: &rules,
            parents: &parents,
            repair_labels: &repair_labels(),
        };
        let rework = rework.iter().map(|r| r.to_string()).collect();
        let ranked = rank(
            rows,
            &EpicLookup::default(),
            &BTreeSet::new(),
            &rework,
            Some(&grouping),
        );
        let top = top_tier(rows, &EpicLookup::default(), &rework, Some(&grouping));
        assert!(
            top.iter()
                .any(|l| l.starts_with(&format!("{}|", ranked[0].id))),
            "{top:?} does not hold the first ranked row {}",
            ranked[0].id
        );
        ranked.into_iter().map(|k| k.id).collect()
    }

    #[test_id(tnrsdbd)]
    #[test]
    fn with_no_bias_rank_and_top_tier_print_what_they_always_printed() {
        let mut express = row("e", 3, None, "2026-01-05");
        express.express = true;
        let rows = vec![
            row("a", 2, None, "2026-01-02"),
            row("b", 1, None, "2026-01-03"),
            row("c", 2, Some("E"), "2026-01-01"),
            row("d", 1, None, "2026-01-04"),
            express,
        ];
        let lookup = EpicLookup {
            prio: [("E".to_string(), 0)].into(),
            started: vec!["E".into()],
        };
        let rework: BTreeSet<String> = ["d".to_string()].into();
        let ranked = rank(&rows, &lookup, &BTreeSet::new(), &rework, None);
        let tsv: Vec<String> = ranked.iter().map(Ranked::tsv).collect();
        assert_eq!(
            tsv,
            [
                "3\t1\t3\t1\t2026-01-05\te\te",
                "1\t1\t1\t1\t2026-01-04\td\td",
                "1\t1\t1\t1\t2026-01-03\tb\tb",
                "0\t0\t2\t1\t2026-01-01\tc\tE",
                "2\t1\t2\t1\t2026-01-02\ta\ta",
            ]
        );
        assert_eq!(
            serde_json::to_string(&ranked[3]).unwrap(),
            r#"{"epic_priority":0,"express":1,"epic_started":0,"bead_priority":2,"rework":1,"resumable":1,"age":"2026-01-01","id":"c","epic_id":"E"}"#
        );
        assert_eq!(
            top_tier(&rows, &lookup, &rework, None),
            ["e|spira/e|spira|3|1|3"]
        );
        let fresh = &rows[..3];
        assert_eq!(
            top_tier(fresh, &lookup, &BTreeSet::new(), None),
            ["b|spira/b|spira|1|1|1"]
        );
        assert_eq!(
            top_tier(&rows[..4], &lookup, &rework, None),
            ["d|spira/d|spira|0|0|1"]
        );
    }

    #[test_id(tf2v7wq)]
    #[test]
    fn with_groups_a_and_b_both_claimable_the_first_claim_is_from_a() {
        let rows = [
            labelled(row("b0", 0, None, "2026-01-01"), &["b"]),
            labelled(row("a2", 2, None, "2026-01-02"), &["a"]),
        ];
        assert_eq!(
            order(&rows, &["label:a", "label:b"], &[], &[]),
            ["a2", "b0"]
        );
        assert_eq!(
            order(&rows, &["label:b", "label:a"], &[], &[]),
            ["b0", "a2"]
        );
        let a = rules(&["label:a", "label:b"]);
        let none = BTreeMap::new();
        let g = Grouping {
            rules: &a,
            parents: &none,
            repair_labels: &[],
        };
        assert_eq!(
            top_tier(&rows, &EpicLookup::default(), &BTreeSet::new(), Some(&g)),
            ["a2|spira/a2|spira|2|1|2"]
        );
    }

    #[test_id(tj73803)]
    #[test]
    fn a_group_with_no_claimable_row_hands_the_claim_to_the_next() {
        let rows = [
            labelled(row("b1", 1, None, "2026-01-01"), &["b"]),
            row("r3", 3, None, "2026-01-01"),
        ];
        assert_eq!(
            order(&rows, &["label:a", "label:b"], &[], &[]),
            ["b1", "r3"]
        );
    }

    #[test_id(tb44d3v)]
    #[test]
    fn an_epic_rule_matches_the_parent_id_a_row_already_holds() {
        let rows = [
            row("sp-x", 1, None, "2026-01-01"),
            row("sp-k", 3, Some("sp-e"), "2026-01-02"),
        ];
        assert_eq!(order(&rows, &["epic:sp-e"], &[], &[]), ["sp-k", "sp-x"]);
    }

    #[test_id(tuzpobg)]
    #[test]
    fn an_item_matching_two_rules_is_in_the_first() {
        let rows = [
            labelled(row("both", 3, None, "2026-01-01"), &["a", "b"]),
            labelled(row("only-a", 3, None, "2026-01-01"), &["a"]),
            labelled(row("only-b", 0, None, "2026-01-01"), &["b"]),
        ];
        assert_eq!(
            order(&rows, &["label:b", "label:a"], &[], &[]),
            ["only-b", "both", "only-a"]
        );
        assert_eq!(
            order(&rows, &["label:a", "label:b"], &[], &[]),
            ["both", "only-a", "only-b"]
        );
    }

    #[test_id(tgy2grh)]
    #[test]
    fn a_child_is_in_its_parents_group_whether_or_not_the_parent_is_a_row() {
        let rows = [
            row("sp-x.1", 0, None, "2026-01-01"),
            row("sp-abc.1", 3, Some("sp-abc"), "2026-01-02"),
        ];
        let parent = labelled(row("sp-abc", 2, None, "2026-01-01"), &["a"]);
        assert_eq!(
            order(&rows, &["label:a"], std::slice::from_ref(&parent), &[]),
            ["sp-abc.1", "sp-x.1"]
        );
        let as_row = [rows[0].clone(), rows[1].clone(), parent];
        assert_eq!(
            order(&as_row, &["label:a"], &[], &[]),
            ["sp-abc", "sp-abc.1", "sp-x.1"]
        );
    }

    #[test_id(tvba4ld)]
    #[test]
    fn issue_and_request_rules_read_the_reference_and_the_drafting_request() {
        let mut issue = row("i", 3, None, "2026-01-01");
        issue.external_ref = Some("github:ryan/spira#12".into());
        let mut other = row("o", 0, None, "2026-01-01");
        other.external_ref = Some("github:ryan/elsewhere#3".into());
        let mut drafted = row("d", 3, None, "2026-01-01");
        drafted.drafted_by = Some("sp-r".into());
        let rows = [other, issue, drafted];
        assert_eq!(
            order(&rows, &["issues:spira", "request:sp-r"], &[], &[]),
            ["i", "d", "o"]
        );
        assert_eq!(
            order(&rows, &["request:sp-r", "issues:spira"], &[], &[]),
            ["d", "i", "o"]
        );
        assert_eq!(order(&rows, &["request:sp-"], &[], &[]), ["o", "d", "i"]);
    }

    #[test_id(tbcxmvf)]
    #[test]
    fn rework_of_a_rest_item_is_ahead_of_fresh_work_of_the_first_group() {
        let rows = [
            labelled(row("a1", 1, None, "2026-01-01"), &["a"]),
            row("rest-rework", 3, None, "2026-01-02"),
        ];
        assert_eq!(
            order(&rows, &["label:a"], &[], &["rest-rework"]),
            ["rest-rework", "a1"]
        );
    }

    #[test_id(tsv04kk)]
    #[test]
    fn express_is_ahead_of_everything() {
        let mut express = row("x", 4, None, "2026-01-03");
        express.express = true;
        let rows = [
            labelled(row("a0", 0, None, "2026-01-01"), &["a"]),
            row("rework", 0, None, "2026-01-02"),
            express,
        ];
        assert_eq!(
            order(&rows, &["label:a"], &[], &["rework"]),
            ["x", "rework", "a0"]
        );
    }

    #[test_id(tcw894p)]
    #[test]
    fn inside_a_group_the_priority_order_is_unchanged() {
        let rows = [
            labelled(row("p2", 2, None, "2026-01-01"), &["a"]),
            labelled(row("p1", 1, None, "2026-01-02"), &["a"]),
            labelled(row("b0", 0, None, "2026-01-03"), &["b"]),
        ];
        assert_eq!(
            order(&rows, &["label:a", "label:b"], &[], &[]),
            ["p1", "p2", "b0"]
        );
    }

    fn from_item(mut r: ReadyRow, origin: &str) -> ReadyRow {
        r.came_from = Some(origin.into());
        r
    }

    #[test_id(tr8k2mv)]
    #[test]
    fn an_item_is_in_the_group_of_the_item_it_came_from_whether_or_not_that_is_open() {
        let origin = labelled(row("sp-o", 2, None, "2026-01-01"), &["a"]);
        let remainder = from_item(row("sp-rem", 2, None, "2026-01-02"), "sp-o");
        let rows = [row("rest1", 1, None, "2026-01-01"), remainder];
        assert_eq!(
            order(&rows, &["label:a"], std::slice::from_ref(&origin), &[]),
            ["sp-rem", "rest1"]
        );
        assert_eq!(order(&rows, &["label:a"], &[], &[]), ["rest1", "sp-rem"]);
    }

    #[test_id(tp5d1ws)]
    #[test]
    fn an_item_whose_origin_came_from_an_item_in_a_group_is_in_that_group() {
        let first = labelled(row("sp-1", 2, None, "2026-01-01"), &["a"]);
        let second = from_item(row("sp-2", 2, None, "2026-01-01"), "sp-1");
        let third = from_item(row("sp-3", 2, None, "2026-01-02"), "sp-2");
        let rows = [row("rest1", 1, None, "2026-01-01"), third];
        assert_eq!(
            order(&rows, &["label:a"], &[first, second], &[]),
            ["sp-3", "rest1"]
        );
    }

    #[test_id(tz3h9ju)]
    #[test]
    fn the_parents_group_takes_precedence_over_the_origins() {
        let parent = labelled(row("sp-p", 2, None, "2026-01-01"), &["b"]);
        let origin = labelled(row("sp-o", 2, None, "2026-01-01"), &["a"]);
        let mut both = from_item(row("sp-x", 2, Some("sp-p"), "2026-01-02"), "sp-o");
        both.parent = Some("sp-p".into());
        let rows = [labelled(row("b1", 2, None, "2026-01-03"), &["a"]), both];
        assert_eq!(
            order(&rows, &["label:b", "label:a"], &[parent, origin], &[]),
            ["sp-x", "b1"]
        );
    }

    #[test_id(tk6y0qa)]
    #[test]
    fn a_repair_is_ahead_of_every_group_and_behind_express_and_rework() {
        let rows = [
            labelled(row("a0", 0, None, "2026-01-01"), &["a"]),
            labelled(row("inc", 3, None, "2026-01-02"), &["incident"]),
            labelled(row("red", 3, None, "2026-01-03"), &["spira-red-tracker"]),
            labelled(row("mend", 3, None, "2026-01-04"), &["mender-failure"]),
            row("rest-rework", 4, None, "2026-01-05"),
        ];
        assert_eq!(
            order(&rows, &["label:a"], &[], &["rest-rework"]),
            ["rest-rework", "inc", "red", "mend", "a0"]
        );
        for repair in ["inc", "red", "mend"] {
            let solo: Vec<ReadyRow> = rows
                .iter()
                .filter(|r| r.id == repair || r.id == "a0")
                .cloned()
                .collect();
            assert_eq!(order(&solo, &["label:a"], &[], &[])[0], repair);
        }
    }

    #[test_id(tn1b7xe)]
    #[test]
    fn an_item_whose_parent_or_origin_is_a_repair_is_a_repair() {
        let tracker = labelled(row("sp-t", 3, None, "2026-01-01"), &["spira-red-tracker"]);
        let child = row("sp-kid", 3, Some("sp-t"), "2026-01-02");
        let remainder = from_item(row("sp-rem", 3, None, "2026-01-03"), "sp-t");
        let rows = [
            labelled(row("a0", 0, None, "2026-01-01"), &["a"]),
            child,
            remainder,
        ];
        assert_eq!(
            order(&rows, &["label:a"], &[tracker], &[]),
            ["sp-kid", "sp-rem", "a0"]
        );
    }

    #[test_id(tw4c8fh)]
    #[test]
    fn with_no_bias_repair_labels_and_origins_change_nothing() {
        let plain = vec![
            row("a", 2, None, "2026-01-02"),
            row("b", 1, None, "2026-01-03"),
            row("c", 3, None, "2026-01-01"),
        ];
        let marked = vec![
            from_item(row("a", 2, None, "2026-01-02"), "b"),
            labelled(row("b", 1, None, "2026-01-03"), &["incident"]),
            labelled(
                from_item(row("c", 3, None, "2026-01-01"), "a"),
                &["mender-failure"],
            ),
        ];
        let lookup = EpicLookup::default();
        let none = BTreeSet::new();
        let tsv = |rows: &[ReadyRow]| -> Vec<String> {
            rank(rows, &lookup, &none, &none, None)
                .iter()
                .map(Ranked::tsv)
                .collect()
        };
        assert_eq!(tsv(&marked), tsv(&plain));
        assert_eq!(
            top_tier(&marked, &lookup, &none, None),
            top_tier(&plain, &lookup, &none, None)
        );
    }

    #[test_id(thq8cgw)]
    #[test]
    fn an_incident_never_stacks_on_a_certified_fix_but_claims_once_it_lands() {
        let bd: HashMap<_, _> = [bdrec("A", "open", "task", "spira")].into();
        let mut inc = blocked_on("B", "A");
        inc.labels.push("incident".into());
        let certified: HashMap<_, _> = [
            lcrow("B", BeadState::Ready, &[HoldKind::Wait], 0),
            lcrow("A", BeadState::Certified, &[], 0),
        ]
        .into();
        let cap = stack_cap(&inc, "incident", "pilgrimage", "draft", 4);
        assert_eq!(
            claimable(&inc, &certified, &bd, cap),
            Verdict::Blocked("A".into())
        );
        assert_eq!(
            claimable(
                &blocked_on("B", "A"),
                &certified,
                &bd,
                stack_cap(&blocked_on("B", "A"), "incident", "pilgrimage", "draft", 4)
            ),
            Verdict::Claimable { depth: 1 },
            "a non-incident still stacks"
        );
        let landed: HashMap<_, _> = [
            lcrow("B", BeadState::Ready, &[HoldKind::Wait], 0),
            lcrow("A", BeadState::Landed, &[], 0),
        ]
        .into();
        assert_eq!(
            claimable(&inc, &landed, &bd, cap),
            Verdict::Claimable { depth: 0 }
        );
    }

    #[test_id(t09deqo)]
    #[test]
    fn a_pilgrimage_never_stacks_on_a_certified_feature_but_claims_once_it_lands() {
        let bd: HashMap<_, _> = [bdrec("A", "open", "task", "spira")].into();
        let mut pil = blocked_on("B", "A");
        pil.labels.push("walker".into());
        let certified: HashMap<_, _> = [
            lcrow("B", BeadState::Ready, &[HoldKind::Wait], 0),
            lcrow("A", BeadState::Certified, &[], 0),
        ]
        .into();
        let cap = stack_cap(&pil, "incident", "walker", "draft", 4);
        assert_eq!(cap, 0);
        assert_eq!(
            stack_cap(&pil, "incident", "pilgrimage", "draft", 4),
            4,
            "only the configured label never stacks"
        );
        assert_eq!(
            stack_cap(&pil, "incident", "", "", 4),
            4,
            "an unset label matches nothing"
        );
        assert_eq!(
            claimable(&pil, &certified, &bd, cap),
            Verdict::Blocked("A".into())
        );
        assert_eq!(
            stack_plan(&pil, &certified, &bd, cap),
            Err(Verdict::Blocked("A".into()))
        );
        let landed: HashMap<_, _> = [
            lcrow("B", BeadState::Ready, &[HoldKind::Wait], 0),
            lcrow("A", BeadState::Landed, &[], 0),
        ]
        .into();
        assert_eq!(
            claimable(&pil, &landed, &bd, cap),
            Verdict::Claimable { depth: 0 }
        );
    }
}
