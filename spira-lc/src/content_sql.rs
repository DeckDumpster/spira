//! The content door's reads: plain SQL against the beads database, never a `bd` process.
//! A read verb is one query, plus the few that fill a row's labels and edges or name the ids a
//! list selects by. Filters are WHERE clauses and nothing is filtered here; only a list read in
//! chunks is ordered and limited again, over its merged rows.
//!
//! The rows are this server's own shape, [`Bead`]: one typed row per bead, labels and
//! dependency edges as arrays. It is not `bd`'s JSON and is not kept equal to it.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock};

use serde_json::{json, Map, Value};

use crate::db::Conn;
use crate::rows::escape;

const RFC3339: &str = "%Y-%m-%dT%H:%i:%sZ";
/// A list without `--limit` stops here, as `bd list` does.
const DEFAULT_LIMIT: u64 = 50;
const ID_CHUNK: usize = 500;
/// The prefix `bd remember` stores a memory under in the config table.
/// How long a refused layout stands before the store is asked again.
const LAYOUT_RECHECK: std::time::Duration = std::time::Duration::from_secs(30);
const MEMORY_PREFIX: &str = "kv.memory.";
/// Issue types `bd list` hides unless asked for by type or id.
const HIDDEN_TYPES: &[&str] = &["gate", "agent", "role", "message"];

/// The text columns a `--brief` row leaves out.
const TEXT: &[&str] = &["description", "design", "acceptance_criteria", "notes"];

/// Why a read was not answered: the request is not one the door serves (or names a bead that is
/// not there), or the store could not be asked or is not laid out as the reads expect.
#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    Request(String),
    Store(String),
}

impl Failure {
    pub fn text(&self) -> &str {
        match self {
            Failure::Request(t) | Failure::Store(t) => t,
        }
    }
}

type Res<T> = Result<T, Failure>;

/// Where a query is sent. The live one is a read-only connection to the beads database.
pub trait Sql {
    fn rows(&self, sql: &str) -> Res<Vec<Value>>;
    /// Marks this thread's request as doing content work, a wait for another's query included.
    fn working(&self) -> Option<crate::reach::Working<'_>> {
        None
    }
}

impl Sql for Conn {
    fn rows(&self, sql: &str) -> Res<Vec<Value>> {
        self.query(sql)
            .map_err(|e| Failure::Store(format!("{e:?}")))
    }
    fn working(&self) -> Option<crate::reach::Working<'_>> {
        Some(Conn::working(self))
    }
}

/// One edge out of a bead: it depends on (or, for `parent-child`, is a child of) `depends_on_id`.
#[derive(Debug, Clone, PartialEq)]
pub struct Edge {
    pub issue_id: String,
    pub depends_on_id: String,
    pub kind: String,
}

/// How much of each bead a read fetches.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Shape {
    Full,
    /// No text columns and no metadata.
    Brief,
    /// No text columns, no comment count, and no edge but parent-child.
    Lineage,
}

/// The row a content read returns for one bead.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Bead {
    pub id: String,
    pub title: String,
    pub status: String,
    pub priority: i64,
    pub issue_type: String,
    pub created_at: String,
    pub updated_at: String,
    pub closed_at: Option<String>,
    pub assignee: Option<String>,
    pub owner: Option<String>,
    pub created_by: Option<String>,
    pub external_ref: Option<String>,
    pub defer_until: Option<String>,
    pub close_reason: Option<String>,
    pub await_type: Option<String>,
    pub await_id: Option<String>,
    /// description, design, acceptance_criteria, notes; empty under `--brief` and `--lineage`.
    pub text: BTreeMap<&'static str, String>,
    pub metadata: Option<Value>,
    pub labels: Vec<String>,
    pub parent: Option<String>,
    pub dependencies: Vec<Edge>,
    /// `None` where the comments were not read.
    pub comment_count: Option<u64>,
}

impl Bead {
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        let mut put = |k: &str, v: Value| {
            m.insert(k.to_string(), v);
        };
        put("id", json!(self.id));
        put("title", json!(self.title));
        for col in TEXT {
            if let Some(t) = self.text.get(col).filter(|t| !t.is_empty()) {
                put(col, json!(t));
            }
        }
        put("status", json!(self.status));
        put("priority", json!(self.priority));
        put("issue_type", json!(self.issue_type));
        for (k, v) in [
            ("assignee", &self.assignee),
            ("owner", &self.owner),
            ("created_by", &self.created_by),
            ("external_ref", &self.external_ref),
            ("close_reason", &self.close_reason),
            ("await_type", &self.await_type),
            ("await_id", &self.await_id),
        ] {
            if let Some(v) = v {
                put(k, json!(v));
            }
        }
        put("created_at", json!(self.created_at));
        put("updated_at", json!(self.updated_at));
        for (k, v) in [
            ("closed_at", &self.closed_at),
            ("defer_until", &self.defer_until),
        ] {
            if let Some(v) = v {
                put(k, json!(v));
            }
        }
        if let Some(md) = &self.metadata {
            put("metadata", md.clone());
        }
        put("labels", json!(self.labels));
        put("parent", json!(self.parent));
        if let Some(n) = self.comment_count {
            put("comment_count", json!(n));
        }
        put("dependencies", Value::Array(self.dependencies.iter().map(|e| json!({ "issue_id": e.issue_id, "depends_on_id": e.depends_on_id, "type": e.kind })).collect()));
        Value::Object(m)
    }
}

/// A parsed `content list`: each field is a WHERE clause or the LIMIT, nothing more.
#[derive(Debug, Default, PartialEq)]
pub struct List {
    pub all: bool,
    pub brief: bool,
    /// Rows of `id`, `description` and `created_at` alone, with no labels, edges or comments.
    pub descriptions: bool,
    /// `--brief` rows that keep `metadata`, with no comment count and the parent edge alone.
    pub lineage: bool,
    /// `None` is unlimited (`--limit 0`).
    pub limit: Option<u64>,
    pub ids: Vec<String>,
    pub statuses: Vec<String>,
    pub types: Vec<String>,
    pub exclude_types: Vec<String>,
    pub labels_all: Vec<String>,
    pub labels_any: Vec<String>,
    pub labels_none: Vec<String>,
    pub parent: Option<String>,
    /// `parent`'s children, read from the edges before the list: what its WHERE selects by.
    pub children: Option<Vec<String>>,
    pub no_parent: bool,
    pub external_ref: Option<String>,
    pub external_contains: Option<String>,
    /// `(key, value)` rows the metadata must hold.
    pub metadata: Vec<(String, String)>,
    pub title_contains: Option<String>,
    pub title_exact: Option<String>,
    pub description_contains: Option<String>,
    pub priority: Option<i64>,
    pub times: Vec<(&'static str, &'static str, String)>,
    /// The row was rewritten, or an event or comment filed, after this: a label change moves only
    /// an event, a comment only itself.
    pub changed_after: Option<String>,
    /// Closes the window `changed_after` opens, at or before this.
    pub changed_before: Option<String>,
    /// Ids read before the list, those of the changed rows or of a label's beads: what its WHERE
    /// selects by, a chunk at a time.
    pub read_ids: Option<Vec<String>>,
}

#[derive(Debug, PartialEq)]
pub enum Read {
    List(Box<List>),
    Show(Vec<String>),
    Ref(String),
    Comments(String),
    Notes(String),
    Gates {
        all: bool,
    },
    Memories,
    State {
        id: String,
        dimension: String,
    },
    ConfigGet(String),
    Kv {
        key: String,
        json: bool,
    },
    Recall(String),
    Search {
        query: String,
        all: bool,
        limit: Option<u64>,
    },
    DepList {
        id: String,
        up: bool,
        kind: Option<String>,
    },
    Labels(String),
    Events(Vec<String>),
}

impl Read {
    /// The tables this read selects from: the layout it needs, and no more.
    pub fn tables(&self) -> &'static [&'static str] {
        match self {
            Read::List(l) if l.changed_after.is_some() => {
                &["issues", "labels", "dependencies", "comments", "events"]
            }
            Read::List(_) | Read::Show(_) | Read::Search { .. } => {
                &["issues", "labels", "dependencies", "comments"]
            }
            Read::Ref(_) => &["issues", "labels"],
            Read::Comments(_) => &["comments"],
            Read::Notes(_) => &["issues"],
            Read::Gates { .. } | Read::Memories => &["issues", "labels", "dependencies"],
            Read::State { .. } | Read::Labels(_) => &["labels"],
            Read::ConfigGet(_) | Read::Kv { .. } | Read::Recall(_) => &["config"],
            Read::DepList { .. } => &["dependencies"],
            Read::Events(_) => &["events"],
        }
    }
}

fn csv(v: &str) -> impl Iterator<Item = String> + '_ {
    v.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// `YYYY-MM-DD` or RFC 3339 in UTC, as a DATETIME literal body.
fn instant(flag: &str, v: &str) -> Result<String, String> {
    let bad = || format!("{flag} takes YYYY-MM-DD or an RFC3339 UTC time, not {v:?}");
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    let (date, rest) = match v.split_once('T') {
        Some((d, r)) => (d, Some(r)),
        None => (v, None),
    };
    let mut d = date.split('-');
    let (y, mo, da) = (
        d.next().unwrap_or(""),
        d.next().unwrap_or(""),
        d.next().unwrap_or(""),
    );
    if !(digits(y, 4) && digits(mo, 2) && digits(da, 2) && d.next().is_none()) {
        return Err(bad());
    }
    let time = match rest {
        None => "00:00:00".to_string(),
        Some(r) => {
            let r = r.strip_suffix('Z').ok_or_else(bad)?;
            let r = r.split('.').next().unwrap_or("");
            let mut t = r.split(':');
            let (h, mi, s) = (
                t.next().unwrap_or(""),
                t.next().unwrap_or(""),
                t.next().unwrap_or(""),
            );
            if !(digits(h, 2) && digits(mi, 2) && digits(s, 2) && t.next().is_none()) {
                return Err(bad());
            }
            r.to_string()
        }
    };
    Ok(format!("{date} {time}"))
}

/// The flag and its value, from `--flag value` or `--flag=value`.
fn take<'a>(a: &'a [String], i: &mut usize) -> Result<(&'a str, String), String> {
    let arg = a[*i].as_str();
    if let Some((f, v)) = arg.split_once('=').filter(|(f, _)| f.starts_with("--")) {
        return Ok((f, v.to_string()));
    }
    *i += 1;
    match a.get(*i) {
        Some(v) => Ok((arg, v.clone())),
        None => Err(format!("{arg} needs a value")),
    }
}

/// `<key>=<value>`; the key is a plain word, because it goes into a JSON path.
fn metadata_field(v: &str) -> Result<(String, String), String> {
    v.split_once('=')
        .filter(|(k, _)| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .ok_or_else(|| format!("--metadata-field takes <key>=<value> with a plain key, not {v:?}"))
}

fn parse_list(a: &[String]) -> Result<List, String> {
    let mut l = List {
        limit: Some(DEFAULT_LIMIT),
        ..List::default()
    };
    let mut i = 0;
    while i < a.len() {
        let flag = a[i]
            .split_once('=')
            .filter(|(f, _)| f.starts_with("--"))
            .map_or(a[i].as_str(), |(f, _)| f);
        match flag {
            "--all" => l.all = true,
            "--brief" => l.brief = true,
            "--descriptions" => l.descriptions = true,
            "--lineage" => l.lineage = true,
            "--json" | "--long" | "--flat" | "--no-pager" | "--tree" | "-q" | "--quiet" => {}
            "--no-parent" => l.no_parent = true,
            _ => {
                let (f, v) = take(a, &mut i)?;
                match f {
                    "--limit" | "-n" => {
                        let n: u64 = v.parse().map_err(|_| format!("--limit takes a count, not {v:?}"))?;
                        l.limit = (n != 0).then_some(n);
                    }
                    "--id" => l.ids.extend(csv(&v)),
                    "--status" | "-s" => l.statuses.extend(csv(&v)),
                    "--type" | "-t" => l.types.extend(csv(&v)),
                    "--exclude-type" => l.exclude_types.extend(csv(&v)),
                    "--label" | "-l" => l.labels_all.extend(csv(&v)),
                    "--label-any" => l.labels_any.extend(csv(&v)),
                    "--exclude-label" => l.labels_none.extend(csv(&v)),
                    "--parent" => l.parent = Some(v),
                    "--external-ref" => l.external_ref = Some(v),
                    "--metadata-field" => l.metadata.push(metadata_field(&v)?),
                    "--external-contains" => l.external_contains = Some(v),
                    "--title" | "--title-contains" => l.title_contains = Some(v),
                    "--title-exact" => l.title_exact = Some(v),
                    "--desc-contains" => l.description_contains = Some(v),
                    "--priority" | "-p" => l.priority = Some(v.trim_start_matches(['P', 'p']).parse().map_err(|_| format!("--priority takes 0-4 or P0-P4, not {v:?}"))?),
                    "--closed-after" => l.times.push(("closed_at", ">", instant(f, &v)?)),
                    "--closed-before" => l.times.push(("closed_at", "<", instant(f, &v)?)),
                    "--updated-after" => l.times.push(("updated_at", ">", instant(f, &v)?)),
                    "--updated-before" => l.times.push(("updated_at", "<", instant(f, &v)?)),
                    "--created-after" => l.times.push(("created_at", ">", instant(f, &v)?)),
                    "--created-before" => l.times.push(("created_at", "<", instant(f, &v)?)),
                    "--changed-after" => l.changed_after = Some(instant(f, &v)?),
                    "--changed-before" => l.changed_before = Some(instant(f, &v)?),
                    other => return Err(format!("list takes no `{other}`: the content door reads the filters it serves as SQL")),
                }
            }
        }
        i += 1;
    }
    if l.brief && l.descriptions {
        return Err("--brief leaves out the description --descriptions reads: give one".into());
    }
    if l.lineage && (l.brief || l.descriptions) {
        return Err(
            "--lineage is its own set of columns: give it without --brief or --descriptions".into(),
        );
    }
    if l.changed_before.is_some() && l.changed_after.is_none() {
        return Err(
            "--changed-before closes the window --changed-after opens: give --changed-after too"
                .into(),
        );
    }
    Ok(l)
}

fn parse_search(a: &[String]) -> Result<Read, String> {
    let (mut query, mut all, mut limit) = (Vec::new(), false, Some(DEFAULT_LIMIT));
    let mut i = 0;
    while i < a.len() {
        match a[i].as_str() {
            "--all" => all = true,
            "--json" | "--long" | "-q" | "--quiet" | "--no-pager" => {}
            s if s.starts_with('-') => {
                let (f, v) = take(a, &mut i)?;
                match f {
                    "--limit" | "-n" => {
                        let n: u64 = v
                            .parse()
                            .map_err(|_| format!("--limit takes a count, not {v:?}"))?;
                        limit = (n != 0).then_some(n);
                    }
                    other => {
                        return Err(format!(
                            "search takes only --all and --limit, not `{other}`"
                        ))
                    }
                }
            }
            w => query.push(w.to_string()),
        }
        i += 1;
    }
    if query.is_empty() {
        return Err("search needs a query".into());
    }
    Ok(Read::Search {
        query: query.join(" "),
        all,
        limit,
    })
}

fn parse_dep_list(a: &[String]) -> Result<Read, String> {
    let (mut id, mut up, mut kind) = (None, false, None);
    let mut i = 0;
    while i < a.len() {
        match a[i].as_str() {
            "--json" => {}
            s if s.starts_with('-') => {
                let (f, v) = take(a, &mut i)?;
                match (f, v.as_str()) {
                    ("--direction", "up") => up = true,
                    ("--direction", "down") => up = false,
                    ("--direction", other) => {
                        return Err(format!("--direction takes down or up, not {other:?}"))
                    }
                    ("--type", t) if !t.is_empty() => kind = Some(t.to_string()),
                    (other, _) => {
                        return Err(format!(
                            "dep list takes only --direction and --type, not `{other}`"
                        ))
                    }
                }
            }
            w if id.is_none() => id = Some(w.to_string()),
            _ => return Err("dep list takes one bead id".into()),
        }
        i += 1;
    }
    Ok(Read::DepList {
        id: id.ok_or("dep list needs a bead id")?,
        up,
        kind,
    })
}

/// The content args (after `content`) of a read verb, parsed.
pub fn parse(args: &[String]) -> Result<Read, String> {
    let words = |a: &[String]| -> Vec<String> {
        a.iter()
            .filter(|x| {
                !matches!(
                    x.as_str(),
                    "--json" | "--long" | "-q" | "--quiet" | "--no-pager"
                )
            })
            .cloned()
            .collect()
    };
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    match a.as_slice() {
        ["list", ..] => parse_list(&args[1..]).map(|l| Read::List(Box::new(l))),
        ["show", ..] => {
            let ids = words(&args[1..]);
            match ids.iter().find(|i| i.starts_with('-')) {
                Some(f) => Err(format!("show takes bead ids, not `{f}`")),
                None if ids.is_empty() => Err("show needs a bead id".into()),
                None => Ok(Read::Show(ids)),
            }
        }
        ["ref", ..] => match words(&args[1..]).as_slice() {
            [x] if !x.starts_with('-') => Ok(Read::Ref(x.clone())),
            _ => Err("ref takes one external reference".into()),
        },
        ["comments", ..] => match words(&args[1..]).as_slice() {
            [id] if !id.starts_with('-') => Ok(Read::Comments(id.clone())),
            _ => Err("comments takes one bead id".into()),
        },
        ["notes", ..] => match words(&args[1..]).as_slice() {
            [id] if !id.starts_with('-') => Ok(Read::Notes(id.clone())),
            _ => Err("notes takes one bead id".into()),
        },
        ["gate", "list", rest @ ..] => {
            let rest = words(&rest.iter().map(|s| s.to_string()).collect::<Vec<_>>());
            match rest.iter().find(|f| f.as_str() != "--all") {
                Some(f) => Err(format!("gate list takes only --all, not `{f}`")),
                None => Ok(Read::Gates {
                    all: !rest.is_empty(),
                }),
            }
        }
        ["memories", rest @ ..] => match rest.iter().find(|f| **f != "--json") {
            Some(f) => Err(format!("memories takes no `{f}`")),
            None => Ok(Read::Memories),
        },
        ["state", ..] => match words(&args[1..]).as_slice() {
            [id, dim] if !id.starts_with('-') && !dim.starts_with('-') => Ok(Read::State {
                id: id.clone(),
                dimension: dim.clone(),
            }),
            _ => Err("state takes a bead id and a dimension".into()),
        },
        ["config", "get", key] if !key.starts_with('-') => Ok(Read::ConfigGet(key.to_string())),
        ["kv", "get", key] if !key.starts_with('-') => Ok(Read::Kv {
            key: key.to_string(),
            json: false,
        }),
        ["kv", "get", key, "--json"] if !key.starts_with('-') => Ok(Read::Kv {
            key: key.to_string(),
            json: true,
        }),
        ["recall", key] if !key.starts_with('-') => Ok(Read::Recall(key.to_string())),
        ["search", ..] => parse_search(&args[1..]),
        ["dep", "list", ..] => parse_dep_list(&args[2..]),
        ["label", "list", ..] => match words(&args[2..]).as_slice() {
            [id] if !id.starts_with('-') => Ok(Read::Labels(id.clone())),
            _ => Err("label list takes one bead id".into()),
        },
        ["events", ..] => {
            let mut ids = Vec::new();
            let mut i = 1;
            while i < args.len() {
                if args[i] == "--json" {
                    i += 1;
                    continue;
                }
                match take(args, &mut i)? {
                    ("--id", v) => ids.extend(csv(&v)),
                    (other, _) => {
                        return Err(format!("events takes only --id <a,b,...>, not `{other}`"))
                    }
                }
                i += 1;
            }
            Ok(Read::Events(ids))
        }
        _ => Err(format!("`{}` is not a content read", a.join(" "))),
    }
}

fn quoted(items: &[String]) -> String {
    items
        .iter()
        .map(|i| format!("'{}'", escape(i)))
        .collect::<Vec<_>>()
        .join(",")
}

fn issue_columns(shape: Shape) -> String {
    let free_text = if shape == Shape::Full {
        "description, design, acceptance_criteria, notes, "
    } else {
        ""
    };
    let metadata = if shape == Shape::Brief {
        ""
    } else {
        "metadata, "
    };
    format!(
        "id, title, {free_text}status, priority, issue_type, assignee, owner, created_by, external_ref, close_reason, await_type, await_id, {metadata}\
         DATE_FORMAT(created_at, '{RFC3339}') AS created_at, DATE_FORMAT(updated_at, '{RFC3339}') AS updated_at, DATE_FORMAT(closed_at, '{RFC3339}') AS closed_at, DATE_FORMAT(defer_until, '{RFC3339}') AS defer_until"
    )
}

impl List {
    fn shape(&self) -> Shape {
        match (self.brief, self.lineage) {
            (true, _) => Shape::Brief,
            (_, true) => Shape::Lineage,
            _ => Shape::Full,
        }
    }

    pub fn where_clause(&self, db: &str) -> String {
        let mut w: Vec<String> = Vec::new();
        if !self.ids.is_empty() {
            w.push(format!("id IN ({})", quoted(&self.ids)));
        }
        if !self.statuses.is_empty() {
            w.push(format!("status IN ({})", quoted(&self.statuses)));
        } else if !self.all {
            w.push("status <> 'closed'".into());
        }
        if !self.types.is_empty() {
            w.push(format!("issue_type IN ({})", quoted(&self.types)));
        } else if self.ids.is_empty() && self.changed_after.is_none() {
            // A change feed names every changed bead, as a read by id does.
            let hidden: Vec<String> = HIDDEN_TYPES.iter().map(|t| t.to_string()).collect();
            w.push(format!("issue_type NOT IN ({})", quoted(&hidden)));
        }
        if !self.exclude_types.is_empty() {
            w.push(format!(
                "issue_type NOT IN ({})",
                quoted(&self.exclude_types)
            ));
        }
        w.push("COALESCE(is_template, 0) = 0".into());
        for l in &self.labels_all {
            w.push(format!(
                "id IN (SELECT issue_id FROM {db}.labels WHERE label = '{}')",
                escape(l)
            ));
        }
        if !self.labels_any.is_empty() {
            w.push(format!(
                "id IN (SELECT issue_id FROM {db}.labels WHERE label IN ({}))",
                quoted(&self.labels_any)
            ));
        }
        if !self.labels_none.is_empty() {
            w.push(format!(
                "id NOT IN (SELECT issue_id FROM {db}.labels WHERE label IN ({}))",
                quoted(&self.labels_none)
            ));
        }
        match (&self.parent, &self.children) {
            (_, Some(children)) => w.push(format!("id IN ({})", quoted(children))),
            (Some(_), None) => w.push("FALSE".into()),
            (None, None) => {}
        }
        if self.no_parent {
            w.push(format!(
                "id NOT IN (SELECT issue_id FROM {db}.dependencies WHERE type = 'parent-child')"
            ));
        }
        if let Some(x) = &self.external_ref {
            w.push(format!("external_ref = '{}'", escape(x)));
        }
        for (k, v) in &self.metadata {
            w.push(format!(
                "JSON_UNQUOTE(JSON_EXTRACT(metadata, '$.\"{k}\"')) = '{}'",
                escape(v)
            ));
        }
        if let Some(x) = &self.external_contains {
            w.push(format!(
                "LOCATE(LOWER('{}'), LOWER(external_ref)) > 0",
                escape(x)
            ));
        }
        if let Some(x) = &self.title_contains {
            w.push(format!("LOCATE(LOWER('{}'), LOWER(title)) > 0", escape(x)));
        }
        if let Some(x) = &self.title_exact {
            w.push(format!("title = '{}'", escape(x)));
        }
        if let Some(x) = &self.description_contains {
            w.push(format!(
                "LOCATE(LOWER('{}'), LOWER(description)) > 0",
                escape(x)
            ));
        }
        if let Some(p) = self.priority {
            w.push(format!("priority = {p}"));
        }
        for (col, op, at) in &self.times {
            w.push(format!("{col} {op} '{}'", escape(at)));
        }
        match (&self.changed_after, &self.read_ids) {
            (_, Some(ids)) => w.push(format!("id IN ({})", quoted(ids))),
            (Some(_), None) => w.push("FALSE".into()),
            (None, None) => {}
        }
        w.join(" AND ")
    }

    pub fn issues_sql(&self, db: &str) -> String {
        let columns = if self.descriptions {
            // `priority` for the chunk merge's order.
            format!("id, priority, description, DATE_FORMAT(created_at, '{RFC3339}') AS created_at")
        } else {
            issue_columns(self.shape())
        };
        format!(
            "SELECT {columns} FROM {db}.issues WHERE {}{}",
            self.where_clause(db),
            Self::order(self.limit)
        )
    }

    fn order(limit: Option<u64>) -> String {
        format!(
            " ORDER BY priority ASC, created_at DESC, id ASC{}",
            limit.map_or(String::new(), |n| format!(" LIMIT {n}"))
        )
    }
}

fn cell<'a>(row: &'a Value, col: &str) -> Option<&'a str> {
    row.get(col).and_then(Value::as_str)
}

fn present(row: &Value, col: &str) -> Option<String> {
    cell(row, col).filter(|v| !v.is_empty()).map(str::to_string)
}

fn priority_of(row: &Value) -> i64 {
    cell(row, "priority")
        .and_then(|p| p.parse().ok())
        .unwrap_or(2)
}

fn bead_of(row: &Value, shape: Shape) -> Option<Bead> {
    let id = present(row, "id")?;
    let mut text = BTreeMap::new();
    if shape == Shape::Full {
        for col in TEXT {
            text.insert(*col, cell(row, col).unwrap_or("").to_string());
        }
    }
    Some(Bead {
        id,
        title: cell(row, "title").unwrap_or("").to_string(),
        status: cell(row, "status").unwrap_or("").to_string(),
        priority: priority_of(row),
        issue_type: cell(row, "issue_type").unwrap_or("").to_string(),
        created_at: cell(row, "created_at").unwrap_or("").to_string(),
        updated_at: cell(row, "updated_at").unwrap_or("").to_string(),
        closed_at: present(row, "closed_at"),
        assignee: present(row, "assignee"),
        owner: present(row, "owner"),
        created_by: present(row, "created_by"),
        external_ref: present(row, "external_ref"),
        defer_until: present(row, "defer_until"),
        close_reason: present(row, "close_reason"),
        await_type: present(row, "await_type"),
        await_id: present(row, "await_id"),
        text,
        metadata: if shape == Shape::Brief {
            None
        } else {
            cell(row, "metadata")
                .and_then(|m| serde_json::from_str::<Value>(m).ok())
                .filter(|m| m.as_object().is_some_and(|o| !o.is_empty()))
        },
        ..Bead::default()
    })
}

/// One statement per source: joined by UNION, Dolt scans each table whole. The ORDER BY makes it
/// take the window column's index on a table it holds no statistics for.
fn changed_ids_sql(db: &str, after: &str, before: Option<&str>) -> [String; 3] {
    [
        ("id", "issues", "updated_at"),
        ("issue_id AS id", "events", "created_at"),
        ("issue_id AS id", "comments", "created_at"),
    ]
    .map(|(id, table, at)| {
        let end = before.map_or(String::new(), |b| format!(" AND {at} <= '{}'", escape(b)));
        format!(
            "SELECT {id} FROM {db}.{table} WHERE {at} > '{}'{end} ORDER BY {at}",
            escape(after)
        )
    })
}

/// Whether only a label narrows `l` once closed beads are in it: the label as a subquery is then
/// planned as a walk of every issue.
fn selects_by_label_alone(l: &List) -> bool {
    let closed = match l.statuses.is_empty() {
        true => l.all,
        false => l.statuses.iter().any(|s| s == "closed"),
    };
    closed
        && (!l.labels_all.is_empty() || !l.labels_any.is_empty())
        && l.ids.is_empty()
        && l.parent.is_none()
        && l.changed_after.is_none()
        && l.times.is_empty()
        && l.external_ref.is_none()
}

/// The ids carrying every one of `l.labels_all` and, if any are named, one of `l.labels_any`.
fn labelled_ids(sql: &dyn Sql, db: &str, l: &List) -> Res<Vec<String>> {
    let mut wanted: Vec<String> = l
        .labels_all
        .iter()
        .map(|x| format!("label = '{}'", escape(x)))
        .collect();
    if !l.labels_any.is_empty() {
        wanted.push(format!("label IN ({})", quoted(&l.labels_any)));
    }
    let mut ids: Option<BTreeSet<String>> = None;
    for clause in wanted {
        let found: BTreeSet<String> = sql
            .rows(&format!("SELECT issue_id FROM {db}.labels WHERE {clause}"))?
            .iter()
            .filter_map(|r| present(r, "issue_id"))
            .collect();
        ids = Some(match ids {
            Some(before) => before.intersection(&found).cloned().collect(),
            None => found,
        });
    }
    Ok(ids.unwrap_or_default().into_iter().collect())
}

/// A `--descriptions` row: what the list selected, less the order's `priority`.
fn described(row: &Value) -> Option<Value> {
    let mut m = Map::new();
    m.insert("id".into(), json!(present(row, "id")?));
    if let Some(d) = present(row, "description") {
        m.insert("description".into(), json!(d));
    }
    m.insert(
        "created_at".into(),
        json!(cell(row, "created_at").unwrap_or("")),
    );
    Some(Value::Object(m))
}

/// The `issues` rows `l` selects. Ids read ahead are read a chunk at a time: the first `limit` of
/// all of it are among the first `limit` of each chunk, so the merge only re-applies the order.
fn list_rows(sql: &dyn Sql, db: &str, mut l: List) -> Res<Vec<Value>> {
    let Some(ids) = l.read_ids.take_if(|c| c.len() > ID_CHUNK) else {
        return sql.rows(&l.issues_sql(db));
    };
    let mut rows = Vec::new();
    for chunk in ids.chunks(ID_CHUNK) {
        l.read_ids = Some(chunk.to_vec());
        rows.extend(sql.rows(&l.issues_sql(db))?);
    }
    // The key of `List::order`.
    rows.sort_by_cached_key(|r| {
        (
            priority_of(r),
            Reverse(cell(r, "created_at").unwrap_or("").to_string()),
            cell(r, "id").unwrap_or("").to_string(),
        )
    });
    if let Some(n) = l.limit {
        rows.truncate(usize::try_from(n).unwrap_or(usize::MAX));
    }
    Ok(rows)
}

/// The beads of `issues` rows with their labels and edges, in the rows' order.
fn fill(sql: &dyn Sql, db: &str, issues: &[Value], shape: Shape) -> Res<Vec<Bead>> {
    let mut beads: Vec<Bead> = issues.iter().filter_map(|r| bead_of(r, shape)).collect();
    let lineage = shape == Shape::Lineage;
    let parents_only = if lineage {
        " AND `type` = 'parent-child'"
    } else {
        ""
    };
    let ids: Vec<String> = beads.iter().map(|b| b.id.clone()).collect();
    let mut labels: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut edges: BTreeMap<String, Vec<Edge>> = BTreeMap::new();
    let mut comments: BTreeMap<String, u64> = BTreeMap::new();
    for chunk in ids.chunks(ID_CHUNK) {
        let list = quoted(chunk);
        if !lineage {
            for r in sql.rows(&format!("SELECT issue_id, COUNT(*) AS n FROM {db}.comments WHERE issue_id IN ({list}) GROUP BY issue_id"))? {
                if let (Some(id), Some(n)) = (present(&r, "issue_id"), cell(&r, "n").and_then(|n| n.parse().ok())) {
                    comments.insert(id, n);
                }
            }
        }
        for r in sql.rows(&format!("SELECT issue_id, label FROM {db}.labels WHERE issue_id IN ({list}) ORDER BY issue_id, label"))? {
            if let (Some(id), Some(l)) = (present(&r, "issue_id"), present(&r, "label")) {
                labels.entry(id).or_default().push(l);
            }
        }
        for r in sql.rows(&format!("SELECT issue_id, depends_on_issue_id, `type` FROM {db}.dependencies WHERE issue_id IN ({list}) AND depends_on_issue_id IS NOT NULL{parents_only} ORDER BY issue_id, depends_on_issue_id"))? {
            if let (Some(id), Some(on)) = (present(&r, "issue_id"), present(&r, "depends_on_issue_id")) {
                edges.entry(id.clone()).or_default().push(Edge { issue_id: id, depends_on_id: on, kind: present(&r, "type").unwrap_or_else(|| "blocks".into()) });
            }
        }
    }
    for b in &mut beads {
        b.comment_count = (!lineage).then(|| comments.remove(&b.id).unwrap_or(0));
        b.labels = labels.remove(&b.id).unwrap_or_default();
        b.dependencies = edges.remove(&b.id).unwrap_or_default();
        b.parent = b
            .dependencies
            .iter()
            .find(|e| e.kind == "parent-child")
            .map(|e| e.depends_on_id.clone());
    }
    Ok(beads)
}

fn array(beads: Vec<Bead>) -> String {
    Value::Array(beads.iter().map(Bead::to_json).collect()).to_string()
}

/// Answers one content read from `sql`.
pub fn answer(sql: &dyn Sql, db: &str, args: &[String]) -> Res<String> {
    match parse(args).map_err(Failure::Request)? {
        Read::List(mut l) => {
            if let Some(parent) = &l.parent {
                // A subquery here is planned as a walk of every issue once no status narrows it.
                let parents: Vec<String> = parent.split(',').map(str::to_string).collect();
                let edges = sql.rows(&format!("SELECT issue_id FROM {db}.dependencies WHERE type = 'parent-child' AND depends_on_issue_id IN ({})", quoted(&parents)))?;
                let children: Vec<String> = edges
                    .iter()
                    .filter_map(|r| present(r, "issue_id"))
                    .collect();
                if children.is_empty() {
                    return Ok("[]".to_string());
                }
                l.children = Some(children);
            }
            if let Some(at) = &l.changed_after {
                // Read first for the same reason as the children.
                let mut changed = BTreeSet::new();
                for statement in changed_ids_sql(db, at, l.changed_before.as_deref()) {
                    changed.extend(
                        sql.rows(&statement)?
                            .iter()
                            .filter_map(|r| present(r, "id")),
                    );
                }
                if changed.is_empty() {
                    return Ok("[]".to_string());
                }
                l.read_ids = Some(changed.into_iter().collect());
            }
            if selects_by_label_alone(&l) {
                let ids = labelled_ids(sql, db, &l)?;
                if ids.is_empty() {
                    return Ok("[]".to_string());
                }
                l.labels_all.clear();
                l.labels_any.clear();
                l.read_ids = Some(ids);
            }
            let (shape, descriptions) = (l.shape(), l.descriptions);
            let issues = list_rows(sql, db, *l)?;
            if descriptions {
                return Ok(Value::Array(issues.iter().filter_map(described).collect()).to_string());
            }
            Ok(array(fill(sql, db, &issues, shape)?))
        }
        Read::Show(ids) => {
            let issues = sql.rows(&format!(
                "SELECT {} FROM {db}.issues WHERE id IN ({}) ORDER BY id",
                issue_columns(Shape::Full),
                quoted(&ids)
            ))?;
            if issues.is_empty() {
                return Err(Failure::Request(format!(
                    "no issue found matching {}",
                    ids.iter()
                        .map(|i| format!("{i:?}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
            Ok(array(fill(sql, db, &issues, Shape::Full)?))
        }
        Read::Ref(x) => {
            let issues = sql.rows(&format!("SELECT id, status, external_ref FROM {db}.issues WHERE external_ref = '{}' ORDER BY id", escape(&x)))?;
            let mut out = Vec::new();
            for i in &issues {
                let Some(id) = present(i, "id") else { continue };
                let labels = sql.rows(&format!("SELECT issue_id, label FROM {db}.labels WHERE issue_id IN ('{}') ORDER BY label", escape(&id)))?;
                let labels: Vec<String> =
                    labels.iter().filter_map(|r| present(r, "label")).collect();
                out.push(json!({ "id": id, "labels": labels, "status": cell(i, "status"), "external_ref": cell(i, "external_ref") }));
            }
            Ok(Value::Array(out).to_string())
        }
        Read::Comments(id) => {
            let rows = sql.rows(&format!("SELECT id, issue_id, author, text, DATE_FORMAT(created_at, '{RFC3339}') AS created_at FROM {db}.comments WHERE issue_id = '{}' ORDER BY created_at, id", escape(&id)))?;
            Ok(Value::Array(rows.iter().map(|r| json!({ "id": cell(r, "id"), "issue_id": cell(r, "issue_id"), "author": cell(r, "author"), "text": cell(r, "text"), "created_at": cell(r, "created_at") })).collect()).to_string())
        }
        Read::Notes(id) => {
            let rows = sql.rows(&format!(
                "SELECT id, COALESCE(notes, '') AS notes, metadata FROM {db}.issues WHERE id = '{}'",
                escape(&id)
            ))?;
            let Some(row) = rows.first() else {
                return Err(Failure::Request(format!("no issue found matching {id:?}")));
            };
            let metadata = cell(row, "metadata")
                .and_then(|m| serde_json::from_str::<Value>(m).ok())
                .filter(Value::is_object)
                .unwrap_or_else(|| json!({}));
            Ok(json!([{ "id": cell(row, "id"), "notes": cell(row, "notes"), "metadata": metadata }]).to_string())
        }
        Read::Gates { all } => {
            let l = List {
                all,
                types: vec!["gate".into()],
                limit: None,
                ..List::default()
            };
            let issues = sql.rows(&l.issues_sql(db))?;
            Ok(array(fill(sql, db, &issues, Shape::Full)?))
        }
        Read::Memories => {
            let rows = sql.rows(&format!("SELECT `key`, value FROM {db}.config WHERE LEFT(`key`, {}) = '{MEMORY_PREFIX}' ORDER BY `key`", MEMORY_PREFIX.len()))?;
            let mut m = Map::new();
            for r in &rows {
                if let (Some(k), Some(v)) = (cell(r, "key"), cell(r, "value")) {
                    m.insert(k[MEMORY_PREFIX.len()..].to_string(), json!(v));
                }
            }
            Ok(Value::Object(m).to_string())
        }
        Read::State { id, dimension } => {
            let prefix = format!("{dimension}:");
            let rows = sql.rows(&format!("SELECT label FROM {db}.labels WHERE issue_id = '{}' AND LEFT(label, {}) = '{}' ORDER BY label", escape(&id), prefix.chars().count(), escape(&prefix)))?;
            Ok(match rows.first().and_then(|r| cell(r, "label")) {
                Some(l) => format!("{}\n", &l[prefix.len()..]),
                None => format!("(no {dimension} state set)\n"),
            })
        }
        Read::Search { query, all, limit } => {
            let l = List {
                all,
                limit,
                ..List::default()
            };
            let words: Vec<&str> = query.split_whitespace().collect();
            let words = if words.is_empty() { vec![""] } else { words };
            let hit = words
                .iter()
                .map(|w| {
                    let q = escape(w);
                    let any = ["id", "title", "description", "notes"]
                        .iter()
                        .map(|c| format!("LOCATE(LOWER('{q}'), LOWER({c})) > 0"))
                        .collect::<Vec<_>>()
                        .join(" OR ");
                    format!("({any})")
                })
                .collect::<Vec<_>>()
                .join(" AND ");
            let issues = sql.rows(&format!(
                "SELECT {} FROM {db}.issues WHERE {} AND ({hit}){}",
                issue_columns(Shape::Brief),
                l.where_clause(db),
                List::order(limit)
            ))?;
            Ok(array(fill(sql, db, &issues, Shape::Brief)?))
        }
        Read::DepList { id, up, kind } => {
            let (near, far) = if up {
                ("depends_on_issue_id", "issue_id")
            } else {
                ("issue_id", "depends_on_issue_id")
            };
            let kind = kind.map_or(String::new(), |t| format!(" AND type = '{}'", escape(&t)));
            let rows = sql.rows(&format!("SELECT issue_id, depends_on_issue_id, `type` FROM {db}.dependencies WHERE {near} = '{}'{kind} ORDER BY {far}", escape(&id)))?;
            Ok(Value::Array(
                rows.iter()
                    .filter_map(|r| {
                        Some(json!({ "id": present(r, far)?, "type": present(r, "type")? }))
                    })
                    .collect(),
            )
            .to_string())
        }
        Read::Labels(id) => {
            let rows = sql.rows(&format!(
                "SELECT label FROM {db}.labels WHERE issue_id = '{}' ORDER BY label",
                escape(&id)
            ))?;
            let mut labels: Vec<String> = rows.iter().filter_map(|r| present(r, "label")).collect();
            labels.sort();
            Ok(json!(labels).to_string())
        }
        Read::Events(ids) => {
            if ids.is_empty() {
                return Err(Failure::Request("events needs --id <a,b,...>".into()));
            }
            let mut out = Vec::new();
            for chunk in ids.chunks(ID_CHUNK) {
                let kinds: Vec<String> = EVENT_KINDS.iter().map(|k| k.to_string()).collect();
                let q = format!(
                    "SELECT issue_id, event_type, SUBSTRING(COALESCE(new_value,''),1,120) AS new_value, actor, DATE_FORMAT(created_at, '{RFC3339}') AS created_at FROM {db}.events WHERE issue_id IN ({}) AND event_type IN ({}) ORDER BY issue_id, created_at",
                    quoted(chunk),
                    quoted(&kinds)
                );
                out.extend(sql.rows(&q)?);
            }
            Ok(Value::Array(out).to_string())
        }
        Read::Kv { key, json } => {
            let value = kv(sql, db, &key)?;
            Ok(match (value, json) {
                (Some(v), true) => json!({ "key": key, "value": v, "found": true }).to_string(),
                (None, true) => json!({ "key": key, "found": false }).to_string(),
                (Some(v), false) => format!("{v}\n"),
                (None, false) => format!("{key} (not set)\n"),
            })
        }
        Read::Recall(key) => match kv(sql, db, &format!("memory.{key}"))? {
            Some(text) => Ok(format!("{text}\n")),
            None => Err(Failure::Request(format!("no memory stored under {key:?}"))),
        },
        Read::ConfigGet(key) => {
            let rows = sql.rows(&format!(
                "SELECT value FROM {db}.config WHERE `key` = '{}'",
                escape(&key)
            ))?;
            Ok(match rows.first().and_then(|r| cell(r, "value")) {
                Some(v) => format!("{v}\n"),
                None => format!("{key} (not set)\n"),
            })
        }
    }
}

/// The event types the claim fold reads.
const EVENT_KINDS: &[&str] = &[
    "claimed",
    "status_changed",
    "closed",
    "requeued",
    "reopened",
    "reopen",
    "reclaimed",
    "poison.cleared",
];

pub(crate) const KV_PREFIX: &str = "kv.";

/// The bead `id` with its labels and edges; `None` when the store holds none.
pub fn bead(sql: &dyn Sql, db: &str, id: &str) -> Res<Option<Bead>> {
    let issues = sql.rows(&format!(
        "SELECT {} FROM {db}.issues WHERE id = '{}'",
        issue_columns(Shape::Full),
        escape(id)
    ))?;
    Ok(fill(sql, db, &issues, Shape::Full)?.into_iter().next())
}

/// `id`'s external reference, reading that column alone.
pub fn external_ref(sql: &dyn Sql, db: &str, id: &str) -> Res<Option<String>> {
    let rows = sql.rows(&format!(
        "SELECT external_ref FROM {db}.issues WHERE id = '{}'",
        escape(id)
    ))?;
    Ok(rows.first().and_then(|r| present(r, "external_ref")))
}

/// The rows of `ids` the store holds, any status, without labels or edges.
pub fn statuses(sql: &dyn Sql, db: &str, ids: &[String]) -> Res<Vec<Bead>> {
    let mut found = Vec::new();
    for chunk in ids.chunks(ID_CHUNK) {
        let l = List {
            all: true,
            brief: true,
            limit: None,
            ids: chunk.to_vec(),
            ..List::default()
        };
        found.extend(
            sql.rows(&l.issues_sql(db))?
                .iter()
                .filter_map(|r| bead_of(r, Shape::Brief)),
        );
    }
    Ok(found)
}

/// The ids `id` blocks: beads with a `blocks` edge onto it.
pub fn blocked_by(sql: &dyn Sql, db: &str, id: &str) -> Res<Vec<String>> {
    let rows = sql.rows(&format!("SELECT issue_id FROM {db}.dependencies WHERE type = 'blocks' AND depends_on_issue_id = '{}' ORDER BY issue_id", escape(id)))?;
    Ok(rows.iter().filter_map(|r| present(r, "issue_id")).collect())
}

/// bd's kv value under `key`; `None` while unset.
pub fn kv(sql: &dyn Sql, db: &str, key: &str) -> Res<Option<String>> {
    let rows = sql.rows(&format!(
        "SELECT value FROM {db}.config WHERE `key` = '{KV_PREFIX}{}'",
        escape(key)
    ))?;
    Ok(rows
        .first()
        .and_then(|r| cell(r, "value"))
        .map(str::to_string))
}

/// `work show`'s text for `id`: the head line `work show` rewrites the status word of, the
/// fields, then the comments. `None` when the store holds no such bead.
pub fn show_text(sql: &dyn Sql, db: &str, id: &str) -> Res<Option<String>> {
    let Some(b) = bead(sql, db, id)? else {
        return Ok(None);
    };
    let mut out = format!(
        "○ {} · {}   [P{} · {}]\n",
        b.id, b.title, b.priority, b.status
    );
    let mut field = |k: &str, v: &str| {
        if !v.is_empty() {
            out.push_str(&format!("{k}: {v}\n"));
        }
    };
    field("Type", &b.issue_type);
    field("Assignee", b.assignee.as_deref().unwrap_or(""));
    field("Owner", b.owner.as_deref().unwrap_or(""));
    field("External", b.external_ref.as_deref().unwrap_or(""));
    let filed_by = b
        .metadata
        .as_ref()
        .and_then(|m| m[::bead::FILED_BY_KEY].as_str());
    field("Filed by", filed_by.unwrap_or(""));
    field("Parent", b.parent.as_deref().unwrap_or(""));
    field("Labels", &b.labels.join(", "));
    let deps: Vec<String> = b
        .dependencies
        .iter()
        .filter(|e| e.kind != "parent-child")
        .map(|e| format!("{} ({})", e.depends_on_id, e.kind))
        .collect();
    field("Depends on", &deps.join(", "));
    for (col, head) in [
        ("description", "DESCRIPTION"),
        ("design", "DESIGN"),
        ("acceptance_criteria", "ACCEPTANCE CRITERIA"),
        ("notes", "NOTES"),
    ] {
        if let Some(t) = b.text.get(col).filter(|t| !t.is_empty()) {
            out.push_str(&format!("\n{head}\n{t}\n"));
        }
    }
    let comments = sql.rows(&format!(
        "SELECT author, text FROM {db}.comments WHERE issue_id = '{}' ORDER BY created_at, id",
        escape(id)
    ))?;
    if !comments.is_empty() {
        out.push_str("\nCOMMENTS\n");
        for c in &comments {
            out.push_str(&format!(
                "  {}: {}\n",
                cell(c, "author").unwrap_or(""),
                cell(c, "text").unwrap_or("")
            ));
        }
    }
    Ok(Some(out))
}

/// Every `(table, column)` the database `db` has, lowercased.
pub fn columns(sql: &dyn Sql, db: &str) -> Res<BTreeSet<(String, String)>> {
    let schema = db.trim_matches('`');
    let rows = sql.rows(&format!("SELECT table_name AS t, column_name AS c FROM information_schema.columns WHERE table_schema = '{}'", escape(schema)))?;
    Ok(rows
        .iter()
        .filter_map(|r| Some((cell(r, "t")?.to_lowercase(), cell(r, "c")?.to_lowercase())))
        .collect())
}

/// The layout check: the `table.column` names the reads query that the beads database lacks.
pub fn layout_gaps(sql: &dyn Sql, db: &str) -> Res<Vec<String>> {
    Ok(crate::plan::missing_columns(&columns(sql, db)?))
}

/// The `table.column` names of [`crate::admin_indexes::WINDOW_INDEXES`] whose window no index of the beads database bounds.
/// With no statistics, Dolt bounds a range by a column two indexes hold only when the first of them by name leads with it;
/// otherwise it walks a whole index and filters, however narrow the window.
pub fn index_gaps(sql: &dyn Sql, db: &str) -> Res<Vec<String>> {
    let rows = sql.rows(&format!("SELECT table_name AS t, column_name AS c, index_name AS i, seq_in_index AS n FROM information_schema.statistics WHERE table_schema = '{}'", escape(db.trim_matches('`'))))?;
    // (table, column) to the first index by name holding it, and whether that one leads with it.
    let mut first: BTreeMap<(String, String), (String, bool)> = BTreeMap::new();
    for r in &rows {
        let (Some(t), Some(c), Some(i), Some(n)) =
            (cell(r, "t"), cell(r, "c"), cell(r, "i"), cell(r, "n"))
        else {
            continue;
        };
        let held = (i.to_lowercase(), n == "1");
        let best = first
            .entry((t.to_lowercase(), c.to_lowercase()))
            .or_insert_with(|| held.clone());
        if held.0 < best.0 {
            *best = held;
        }
    }
    let bounded = |t: &str, c: &str| {
        first
            .get(&(t.to_string(), c.to_string()))
            .is_some_and(|(_, leads)| *leads)
    };
    Ok(crate::admin_indexes::WINDOW_INDEXES
        .iter()
        .filter(|(t, c)| !bounded(t, c))
        .map(|(t, c)| format!("{t}.{c}"))
        .collect())
}

fn index_warning(db: &str, gaps: &[String]) -> String {
    format!(
        "the beads database {} has no index that bounds a window on {}; windowed content reads scan every bead (served anyway); run `spira-lc admin-ensure-indexes`",
        db.trim_matches('`'),
        gaps.join(", ")
    )
}

/// The gaps in `tables` only: a read is refused for the columns it selects, not for another read's.
fn gaps_in(gaps: &[String], tables: &[&str]) -> Vec<String> {
    gaps.iter()
        .filter(|g| {
            tables
                .iter()
                .any(|t| g.strip_prefix(t).is_some_and(|rest| rest.starts_with('.')))
        })
        .cloned()
        .collect()
}

fn refusal(db: &str, gaps: &[String]) -> String {
    format!(
        "the beads database {} does not have the layout the content reads query (missing {}); content reads are refused (exit 2), not served by forking bd",
        db.trim_matches('`'),
        gaps.join(", ")
    )
}

/// The read side of the beads database: a read-only connection and the layout verdict.
pub struct Reader {
    sql: Box<dyn Sql + Send + Sync>,
    db: String,
    /// Every gap the layout check found and when: a store with gaps is asked again after
    /// `recheck`, so a repaired store is served without a restart; an unreadable server is asked again at once.
    verdict: Mutex<Option<(std::time::Instant, Vec<String>)>>,
    recheck: std::time::Duration,
}

impl Reader {
    pub fn new(sql: Box<dyn Sql + Send + Sync>, db: String) -> Self {
        Reader {
            sql,
            db,
            verdict: Mutex::new(None),
            recheck: LAYOUT_RECHECK,
        }
    }

    /// The reader's held connection, for the reads that name the beads database themselves.
    pub fn sql(&self) -> &dyn Sql {
        self.sql.as_ref()
    }

    #[cfg(test)]
    fn rechecking_at(mut self, every: std::time::Duration) -> Self {
        self.recheck = every;
        self
    }

    /// `Ok` when the columns of `tables` are all present; the refusal naming the missing ones otherwise.
    fn layout_of(&self, tables: &[&str]) -> Res<()> {
        let _working = self.sql.working();
        let mut held = self.verdict.lock().unwrap_or_else(|p| p.into_inner());
        let stale = held.as_ref().is_some_and(|(at, gaps)| {
            !gaps_in(gaps, tables).is_empty() && at.elapsed() >= self.recheck
        });
        if held.is_none() || stale {
            *held = Some((
                std::time::Instant::now(),
                layout_gaps(self.sql.as_ref(), &self.db)?,
            ));
        }
        let gaps = gaps_in(held.as_ref().map_or(&[][..], |(_, g)| g), tables);
        if gaps.is_empty() {
            Ok(())
        } else {
            Err(Failure::Store(refusal(&self.db, &gaps)))
        }
    }

    /// `Ok` when the layout every read but `events` needs is known; the refusal otherwise.
    pub fn layout(&self) -> Res<()> {
        self.layout_of(crate::plan::CORE_TABLES)
    }

    /// `ask` against this store once its layout is known.
    pub fn with<T>(&self, ask: impl FnOnce(&dyn Sql, &str) -> Res<T>) -> Res<T> {
        self.layout()?;
        ask(self.sql.as_ref(), &self.db)
    }

    pub fn read(&self, args: &[String]) -> Res<String> {
        self.layout_of(parse(args).map_err(Failure::Request)?.tables())?;
        answer(self.sql.as_ref(), &self.db, args)
    }
}

/// The connection settings, from the config registry. The secret is read from its file, never
/// from argv, and appears in no message.
pub struct Settings {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password_file: String,
}

impl Settings {
    pub fn from_config() -> Result<Self, String> {
        let get = |k: &str| spira_config::process::cfg(k);
        let port = get("SPIRA_BEADS_SQL_PORT")?;
        let user = get("SPIRA_BEADS_SQL_USER")?;
        let file = get("SPIRA_BEADS_SQL_PASSWORD_FILE")?;
        let file = if file.trim().is_empty() {
            spira_config::process::ro_credential(&get("SPIRA_LC_PASSWORD_FILE")?)
        } else {
            file
        };
        Ok(Settings {
            host: get("SPIRA_BEADS_SQL_HOST")?,
            port: port
                .trim()
                .parse()
                .map_err(|e| format!("SPIRA_BEADS_SQL_PORT {port:?}: {e}"))?,
            user,
            password_file: file,
        })
    }
}

static READER: OnceLock<Result<Reader, String>> = OnceLock::new();

/// This process's reader.
pub fn served() -> Result<&'static Reader, String> {
    READER
        .get_or_init(|| {
            let s = Settings::from_config()?;
            let db = crate::plan::content_db()?.to_string();
            let conn = Conn::reader(
                &s.host,
                s.port,
                &s.user,
                &s.password_file,
                db.trim_matches('`'),
            )?;
            Ok(Reader::new(Box::new(conn), db))
        })
        .as_ref()
        .map_err(|e| e.clone())
}

/// Reads at server start: a layout the reads do not know is logged by name rather than found by
/// the first caller.
pub fn check_at_startup() -> Result<(), String> {
    let reader = served()?;
    reader.layout().map_err(|f| f.text().to_string())?;
    match index_gaps(reader.sql(), &reader.db) {
        Ok(gaps) if !gaps.is_empty() => eprintln!("{}", index_warning(&reader.db, &gaps)),
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod index_tests;
#[cfg(test)]
mod tests;
