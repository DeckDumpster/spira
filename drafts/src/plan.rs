//! The larger plan an item is part of: the designs it serves, the epics over it and its sibling
//! items. Everyone handed or judging by the plan resolves and renders it here.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::source_check::{design_path_ok, redraft_of, DESIGN_LINE, ORIGIN_DEPTH};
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

/// The description of `request` and, when it is a redraft, of its origin (last).
fn request_bodies(reads: &dyn Reads, request: &str, unread: &mut Vec<String>) -> Vec<String> {
    let mut bodies: Vec<String> = Vec::new();
    let mut next = Some(request.to_string());
    for _ in 0..=ORIGIN_DEPTH {
        let Some(id) = next.take() else { break };
        match read(reads, &id) {
            Ok(found) => {
                next = redraft_of(&found.description).map(str::to_string);
                bodies.push(found.description);
            }
            Err(e) => unread.push(format!("the request {id} cannot be read: {e}")),
        }
    }
    bodies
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
    let mut found: BTreeMap<String, Item> = BTreeMap::new();
    let mut add = |rows: Result<Vec<Value>, String>, what: String, unread: &mut Vec<String>| {
        match rows {
            Ok(rows) => found.extend(
                rows.iter()
                    .filter_map(item)
                    // An event is a record, not work.
                    .filter(|i| i.id != id && i.issue_type != "event")
                    .map(|i| (i.id.clone(), i)),
            ),
            Err(e) => unread.push(format!("{what} cannot be listed: {e}")),
        }
    };

    let mut design_paths: Vec<String> = Vec::new();
    if let Some(request) = &own.drafted_by {
        let requests = request_bodies(reads, request, &mut plan.unread);
        if let Some(path) = requests.last().and_then(|origin| {
            origin
                .lines()
                .find_map(|l| l.trim().strip_prefix(DESIGN_LINE))
        }) {
            design_paths.push(path.trim().to_string());
        }
        bodies.extend(requests);
        add(
            reads.drafted_by(request),
            format!("the items drafted by {request}"),
            &mut plan.unread,
        );
    }

    let mut seen = vec![own.id.clone()];
    let mut parent = own.parent.clone();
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
            add(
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

    for body in &bodies {
        design_paths.extend(named_designs(body).map(str::to_string));
    }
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
    /// The `## The plan` section; empty for an item that is part of nothing larger. Every text is
    /// whole, and fenced by tags because its own headings would read as the task's.
    pub fn section(&self) -> String {
        if *self == Plan::default() {
            return String::new();
        }
        let mut s = String::from("## The plan\n\nWhat this item is a part of.\n");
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
            s.push_str("\n### Sibling items\n");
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
