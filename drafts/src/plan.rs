//! The larger plan an item or a drafting request is part of: the designs it serves, the epics over
//! it and the items beside it. Everyone handed or judging by the plan resolves and renders it here.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::source_check::{design_path_ok, redraft_line, redraft_of, DESIGN_LINE, ORIGIN_DEPTH};
use crate::DRAFTED_BY_KEY;

const DRAFTED_BY_LINE: &str = "Drafted by Skuld: ";

/// What the resolver reads. A failed read is an error, never an empty answer.
pub trait Reads {
    /// The content store's row for `id`.
    fn item(&self, id: &str) -> Result<Value, String>;
    /// The rows of every item drafted by `request`, closed ones included.
    fn drafted_by(&self, request: &str) -> Result<Vec<Value>, String>;
    /// The rows of every child of `epic`, closed ones included.
    fn children(&self, epic: &str) -> Result<Vec<Value>, String>;
    /// The rows of every item whose description contains `text`, closed ones included.
    fn mentioning(&self, text: &str) -> Result<Vec<Value>, String>;
    /// `id`'s lifecycle state.
    fn state(&self, id: &str) -> Result<String, String>;
    /// The text of `path` under the wiki checkout; `None` when the checkout holds no such file.
    fn design(&self, path: &str) -> Result<Option<String>, String>;
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// Each design's path, with its text or why it cannot be read.
    pub designs: Vec<(String, Result<String, String>)>,
    /// The nearest epic first.
    pub epics: Vec<Epic>,
    pub siblings: Vec<Sibling>,
    /// The reads that failed, so what they would have named is unknown.
    pub unread: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Epic {
    pub id: String,
    pub title: String,
    pub text: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Sibling {
    pub id: String,
    pub title: String,
    pub state: Result<String, String>,
    pub outcome: Option<String>,
}

struct Item {
    id: String,
    title: String,
    description: String,
    issue_type: String,
    drafted_by: Option<String>,
    parent: Option<String>,
}

fn item(row: &Value) -> Option<Item> {
    let row = match row {
        Value::Array(rows) => rows.first()?,
        one => one,
    };
    let text = |key: &str| row[key].as_str().unwrap_or("").to_string();
    let id = text("id");
    if id.is_empty() {
        return None;
    }
    let description = text("description");
    let first_line = description.lines().find(|l| !l.trim().is_empty());
    let drafted_by = row["metadata"][DRAFTED_BY_KEY]
        .as_str()
        .or_else(|| first_line?.trim().strip_prefix(DRAFTED_BY_LINE))
        .map(|r| r.trim().to_string())
        .filter(|r| !r.is_empty());
    Some(Item {
        id,
        title: text("title"),
        issue_type: text("issue_type"),
        parent: row["parent"].as_str().map(str::to_string),
        drafted_by,
        description,
    })
}

fn read(reads: &dyn Reads, id: &str) -> Result<Item, String> {
    item(&reads.item(id)?).ok_or_else(|| "the answer holds no item".to_string())
}

/// Every design document under a `designs/` directory of the wiki that `body` names.
fn named_designs(body: &str) -> impl Iterator<Item = &str> {
    body.split(|c: char| c.is_whitespace() || "`()[]<>\"',;".contains(c))
        .map(|t| {
            t.split(['#', ':'])
                .next()
                .unwrap_or("")
                .trim_end_matches('.')
        })
        .filter(|t| {
            let file = t.rsplit('/').next().unwrap_or("");
            t.starts_with("wiki/")
                && t.contains("/designs/")
                && file.contains('.')
                && !t.contains(['*', '{'])
        })
}

fn design_text(reads: &dyn Reads, path: &str) -> Result<String, String> {
    if !design_path_ok(path) {
        return Err("the path is not one under the wiki checkout".into());
    }
    reads
        .design(path)?
        .ok_or_else(|| "the wiki checkout holds no such file".to_string())
}

/// `request` and, when it is a redraft, the requests back to its origin (last).
fn request_chain(reads: &dyn Reads, request: &str, unread: &mut Vec<String>) -> Vec<Item> {
    let mut chain = Vec::new();
    let mut next = Some(request.to_string());
    for _ in 0..=ORIGIN_DEPTH {
        let Some(id) = next.take() else { break };
        match read(reads, &id) {
            Ok(found) => {
                next = redraft_of(&found.description).map(str::to_string);
                chain.push(found);
            }
            Err(e) => unread.push(format!("the request {id} cannot be read: {e}")),
        }
    }
    chain
}

/// The design the `Source: design` line of `body` names.
fn source_design(body: &str) -> Option<&str> {
    body.lines()
        .find_map(|l| l.trim().strip_prefix(DESIGN_LINE))
        .map(str::trim)
}

fn listed(rows: Result<Vec<Value>, String>, what: &str, unread: &mut Vec<String>) -> Vec<Item> {
    match rows {
        Ok(rows) => rows.iter().filter_map(item).collect(),
        Err(e) => {
            unread.push(format!("{what} cannot be listed: {e}"));
            Vec::new()
        }
    }
}

fn gather(
    found: &mut BTreeMap<String, Item>,
    rows: Result<Vec<Value>, String>,
    what: String,
    unread: &mut Vec<String>,
) {
    found.extend(
        listed(rows, &what, unread)
            .into_iter()
            // An event is a record, not work.
            .filter(|i| i.issue_type != "event")
            .map(|i| (i.id.clone(), i)),
    );
}

/// Adds the epics over `from`, nearest first, and the nearest one's children.
fn walk_epics(
    reads: &dyn Reads,
    from: &Item,
    seen: &mut Vec<String>,
    found: &mut BTreeMap<String, Item>,
    plan: &mut Plan,
) {
    let mut parent = from.parent.clone();
    while let Some(up) = parent.take().filter(|p| !seen.contains(p)) {
        let epic = match read(reads, &up) {
            Ok(epic) => epic,
            Err(e) => {
                plan.unread
                    .push(format!("the parent {up} cannot be read: {e}"));
                break;
            }
        };
        if epic.issue_type != "epic" {
            break;
        }
        if plan.epics.is_empty() {
            gather(
                found,
                reads.children(&up),
                format!("the children of {up}"),
                &mut plan.unread,
            );
        }
        seen.push(up);
        parent = epic.parent;
        plan.epics.push(Epic {
            id: epic.id,
            title: epic.title,
            text: epic.description,
        });
    }
}

/// Reads each design once, and each item `found` that `seen` does not already name.
fn complete(
    reads: &dyn Reads,
    plan: &mut Plan,
    design_paths: Vec<String>,
    found: BTreeMap<String, Item>,
    seen: &[String],
) {
    for path in design_paths {
        if !plan.designs.iter().any(|(p, _)| *p == path) {
            let text = design_text(reads, &path);
            plan.designs.push((path, text));
        }
    }
    plan.siblings = found
        .into_values()
        .filter(|i| !seen.contains(&i.id))
        .map(|i| Sibling {
            state: reads.state(&i.id),
            outcome: outcome(&i.description),
            id: i.id,
            title: i.title,
        })
        .collect();
}

/// What plan `id` is part of.
pub fn resolve(id: &str, reads: &dyn Reads) -> Plan {
    let mut plan = Plan::default();
    let own = match read(reads, id) {
        Ok(own) => own,
        Err(e) => {
            plan.unread
                .push(format!("{id} cannot be read, so its plan is unknown: {e}"));
            return plan;
        }
    };

    let mut bodies = vec![own.description.clone()];
    let mut found = BTreeMap::new();
    let mut design_paths: Vec<String> = Vec::new();
    if let Some(request) = &own.drafted_by {
        let chain = request_chain(reads, request, &mut plan.unread);
        design_paths.extend(
            chain
                .last()
                .and_then(|origin| source_design(&origin.description))
                .map(str::to_string),
        );
        bodies.extend(chain.into_iter().map(|r| r.description));
        gather(
            &mut found,
            reads.drafted_by(request),
            format!("the items drafted by {request}"),
            &mut plan.unread,
        );
    }

    let mut seen = vec![own.id.clone()];
    walk_epics(reads, &own, &mut seen, &mut found, &mut plan);
    for body in &bodies {
        design_paths.extend(named_designs(body).map(str::to_string));
    }
    complete(reads, &mut plan, design_paths, found, &seen);
    plan
}

/// Every item that may be a request of one of `designs`, and `chain`, each with its redrafts.
fn requests_of(
    reads: &dyn Reads,
    chain: &[Item],
    designs: &[String],
    unread: &mut Vec<String>,
) -> BTreeSet<String> {
    let mut requests: BTreeSet<String> = chain.iter().map(|r| r.id.clone()).collect();
    for path in designs {
        let rows = reads.mentioning(path);
        let naming = listed(rows, &format!("the requests of {path}"), unread)
            .into_iter()
            .filter(|i| i.drafted_by.is_none() && i.issue_type != "epic")
            .filter(|i| {
                source_design(&i.description) == Some(path)
                    || named_designs(&i.description).any(|p| p == path)
            });
        requests.extend(naming.map(|i| i.id));
    }
    let mut unwalked: Vec<String> = requests.iter().cloned().collect();
    while let Some(origin) = unwalked.pop() {
        let rows = reads.mentioning(&redraft_line(&origin));
        for r in listed(rows, &format!("the redrafts of {origin}"), unread) {
            if redraft_of(&r.description) == Some(&origin) && requests.insert(r.id.clone()) {
                unwalked.push(r.id);
            }
        }
    }
    requests
}

/// What plan the drafting request `id` asks for a part of.
pub fn resolve_request(id: &str, reads: &dyn Reads) -> Plan {
    let mut plan = Plan::default();
    let chain = request_chain(reads, id, &mut plan.unread);
    let mut design_paths: Vec<String> = chain
        .last()
        .and_then(|origin| source_design(&origin.description))
        .map(str::to_string)
        .into_iter()
        .collect();
    for request in &chain {
        design_paths.extend(named_designs(&request.description).map(str::to_string));
    }
    design_paths.sort();
    design_paths.dedup();

    let mut found = BTreeMap::new();
    let mut seen: Vec<String> = chain.iter().map(|r| r.id.clone()).collect();
    for request in &chain {
        if plan.epics.is_empty() {
            walk_epics(reads, request, &mut seen, &mut found, &mut plan);
        }
    }
    if !design_paths.is_empty() {
        for request in requests_of(reads, &chain, &design_paths, &mut plan.unread) {
            let drafted = listed(
                reads.drafted_by(&request),
                &format!("the items drafted by {request}"),
                &mut plan.unread,
            );
            // Only drafting shows it was a request; naming the design does not.
            if !drafted.is_empty() {
                seen.push(request);
            }
            found.extend(drafted.into_iter().map(|i| (i.id.clone(), i)));
        }
    }
    complete(reads, &mut plan, design_paths, found, &seen);
    plan
}

/// The text under `## Outcome`, subsections included.
pub fn outcome(body: &str) -> Option<String> {
    let mut lines = body.lines();
    lines.find(|l| l.trim_end().eq_ignore_ascii_case("## Outcome"))?;
    let text: Vec<&str> = lines
        .take_while(|l| !l.starts_with("# ") && !l.starts_with("## "))
        .collect();
    let text = text.join("\n").trim().to_string();
    (!text.is_empty()).then_some(text)
}

impl Plan {
    /// The `## The plan` section of an item; empty when it is part of nothing larger.
    pub fn section(&self) -> String {
        self.rendered("item", "Sibling items")
    }

    /// The `## The plan` section of a drafting request.
    pub fn request_section(&self) -> String {
        self.rendered("request", "Existing items")
    }

    /// Why each part that could not be read was not.
    pub fn unreadable(&self) -> Vec<String> {
        let designs = self.designs.iter().filter_map(|(path, text)| {
            let why = text.as_ref().err()?;
            Some(format!("the design {path} cannot be read: {why}"))
        });
        let states = self.siblings.iter().filter_map(|s| {
            let why = s.state.as_ref().err()?;
            Some(format!("the state of {} cannot be read: {why}", s.id))
        });
        designs
            .chain(states)
            .chain(self.unread.iter().cloned())
            .collect()
    }

    /// Every text is whole, and fenced by tags because its own headings would read as the task's.
    fn rendered(&self, of: &str, items: &str) -> String {
        if *self == Plan::default() {
            return String::new();
        }
        let mut s = format!("## The plan\n\nWhat this {of} is a part of.\n");
        for (path, text) in &self.designs {
            match text {
                Ok(text) => s.push_str(&format!(
                    "\n### Design {path}\n\n<design path=\"{path}\">\n{}\n</design>\n",
                    text.trim_end()
                )),
                Err(e) => s.push_str(&format!("\n### Design {path}\n\nCannot be read: {e}\n")),
            }
        }
        for Epic { id, title, text } in &self.epics {
            s.push_str(&format!(
                "\n### Epic {id}: {title}\n\n<epic id=\"{id}\">\n{}\n</epic>\n",
                text.trim_end()
            ));
        }
        if !self.siblings.is_empty() {
            s.push_str(&format!("\n### {items}\n"));
        }
        for sib in &self.siblings {
            let state = match &sib.state {
                Ok(state) => state.clone(),
                Err(e) => format!("state cannot be read ({e})"),
            };
            s.push_str(&format!(
                "\n#### {} · {state} · {}\n\n{}\n",
                sib.id,
                sib.title,
                sib.outcome
                    .as_deref()
                    .unwrap_or("Its body has no `## Outcome` section.")
            ));
        }
        if !self.unread.is_empty() {
            s.push_str("\n### Parts of the plan that could not be read\n\n");
            for why in &self.unread {
                s.push_str(&format!("- {why}\n"));
            }
        }
        s
    }
}
