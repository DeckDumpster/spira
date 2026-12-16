//! A draft's `Depends:` line: its tokens, and what a reference to another issue's or request's
//! work names now. The decider, the hand filing, `work done` and the source check read it here.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::issue::sourced_ref;
use crate::source_check::{redraft_chain, redraft_of, redrafted_from};
use crate::{
    declined_reason, draft_blocks, draft_key, is_bead_token, last_headed, DraftMark, Kind, Session,
};

/// The forms of the line, as the persona and the refusals say them.
pub const FORM_RULE: &str = "A `Depends:` line holds only, comma-separated: an item's bead id; `draft N`, a draft of this request; `github:<owner>/<repo>#<n>`, every item drafted for that issue; `<request id>`, every item drafted from that Skuld request; either of the last two followed by a draft's title in double quotes (`\\\"` for a quote and `\\\\` for a backslash inside it), only the item that draft becomes; or `none`.";

const ISSUE_PREFIX: &str = "github:";
const DONE: &str = "DONE";
const VOID: [&str; 2] = ["DROPPED", "SUPERSEDED"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// `github:<owner>/<repo>#<n>`.
    Issue(String),
    Id(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    pub target: Target,
    pub title: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Token {
    Draft(usize),
    /// A bare id: an item, or a Skuld request, which only the store can tell apart.
    Id(String),
    Work(Reference),
}

/// The tokens of a line as written: split on the commas that are outside a quoted title.
pub fn split_line(line: &str) -> Vec<String> {
    let mut tokens = vec![String::new()];
    let (mut quoted, mut escaped) = (false, false);
    for c in line.chars() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ',' if !quoted => {
                tokens.push(String::new());
                continue;
            }
            _ => {}
        }
        tokens.last_mut().expect("never empty").push(c);
    }
    tokens
        .iter()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect()
}

/// The text of a quoted title that is all of `quoted`.
fn unquoted(quoted: &str) -> Option<String> {
    let inner = quoted.strip_prefix('"')?;
    let mut title = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => title.push(chars.next()?),
            '"' => {
                let title = title.trim().to_string();
                return (chars.next().is_none() && !title.is_empty()).then_some(title);
            }
            c => title.push(c),
        }
    }
    None
}

fn is_issue_ref(t: &str) -> bool {
    let Some((path, n)) = t.strip_prefix(ISSUE_PREFIX).and_then(|r| r.split_once('#')) else {
        return false;
    };
    let part = |s: &str| !s.is_empty() && !s.contains(['/', ' ', '"']);
    path.split_once('/')
        .is_some_and(|(o, r)| part(o) && part(r))
        && !n.is_empty()
        && n.bytes().all(|b| b.is_ascii_digit())
}

/// What one token names; `None` for `none` and for prose.
pub fn token(t: &str) -> Option<Token> {
    if let Some(n) = t.to_ascii_lowercase().strip_prefix("draft ") {
        let digits = !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
        return digits.then(|| n.parse().ok().map(Token::Draft)).flatten();
    }
    let (name, title) = match t.split_once(char::is_whitespace) {
        Some((name, rest)) => (name, Some(unquoted(rest.trim())?)),
        None => (t, None),
    };
    let target = if is_issue_ref(name) {
        Target::Issue(name.to_string())
    } else if is_bead_token(name) {
        if title.is_none() {
            return Some(Token::Id(name.to_string()));
        }
        Target::Id(name.to_string())
    } else {
        return None;
    };
    Some(Token::Work(Reference { target, title }))
}

/// Whether `t` may stand on a `Depends:` line.
pub fn admits(t: &str) -> bool {
    t.eq_ignore_ascii_case("none") || token(t).is_some()
}

/// A Skuld request as the chain of redrafts sees it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Link {
    pub id: String,
    pub origin: Option<String>,
    pub parent: Option<String>,
}

impl Link {
    pub fn of(id: &str, description: &str) -> Link {
        Link {
            id: id.to_string(),
            origin: redraft_of(description).map(str::to_string),
            parent: redrafted_from(description).map(str::to_string),
        }
    }
}

/// What the store holds of one bead.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub repo: Option<String>,
    pub external_ref: String,
    pub description: String,
    pub notes: String,
    pub metadata: serde_json::Map<String, serde_json::Value>,
    /// The lifecycle state, empty while it has no row.
    pub state: String,
    /// Whether it is a Skuld request.
    pub request: bool,
}

/// The reads a resolution makes; each is made only for what the line reaches.
pub trait Store {
    /// The Skuld requests redrafted from the origin `origin`, at any round.
    fn redrafts(&self, origin: &str) -> Result<Vec<Link>, String>;
    /// The ids carrying the external ref `issue`.
    fn carrying(&self, issue: &str) -> Result<Vec<String>, String>;
    fn row(&self, id: &str) -> Result<Option<Row>, String>;
}

/// A reference and what is said of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Said {
    pub reference: String,
    pub why: String,
}

/// What one request a reference covers holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Covered {
    pub id: String,
    pub state: String,
    /// Each draft and amendment by title, with what it stands as.
    pub drafts: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Named {
    pub reference: String,
    pub requests: Vec<Covered>,
}

/// What one draft's `Depends:` line comes to.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deps {
    /// The items each token that is resolved names.
    pub resolved: BTreeMap<String, Vec<String>>,
    pub waits: Vec<Said>,
    pub never: Vec<Said>,
    pub named: Vec<Named>,
}

impl Deps {
    /// The first reference not resolved, as a refusal says it.
    pub fn unresolved(&self) -> Option<String> {
        let never = self
            .never
            .first()
            .map(|s| format!("{} can never resolve: {}", s.reference, s.why));
        never.or_else(|| {
            self.waits
                .first()
                .map(|s| format!("{} has not resolved yet: {}", s.reference, s.why))
        })
    }
}

/// By draft title, the drafts whose line names an id or a reference.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub drafts: BTreeMap<String, Deps>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Stands {
    Unfiled,
    Item(String),
    Nothing,
}

#[derive(Clone, Debug)]
struct Entry {
    title: String,
    stands: Stands,
    body: String,
}

#[derive(Clone, Debug)]
struct Loaded {
    repo: Option<String>,
    issue: Option<String>,
    state: String,
    entries: Vec<Entry>,
    blocks: Vec<String>,
    unreadable: Option<String>,
    request: bool,
    origin: Option<String>,
}

impl Loaded {
    fn void(&self) -> bool {
        VOID.contains(&self.state.as_str())
    }

    fn tokens(body: &str) -> Vec<String> {
        crate::depends_line(body).unwrap_or_default()
    }
}

fn entries(session: &Session, metadata: &serde_json::Map<String, serde_json::Value>) -> Vec<Entry> {
    let set = |kind, title: &str| {
        metadata
            .get(&draft_key(kind, title))
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    last_headed(session)
        .into_iter()
        .map(|(h, body)| {
            let declined = declined_reason(metadata, &h.title).is_some();
            let stands = match (&h.kind, set(DraftMark::Filed, &h.title)) {
                (Kind::Draft | Kind::Replace(_), Some(id)) => Stands::Item(id),
                _ if declined => Stands::Nothing,
                (Kind::Amend(_), _) if set(DraftMark::Held, &h.title).is_some() => Stands::Unfiled,
                (Kind::Amend(survivor), _) => Stands::Item(survivor.clone()),
                (Kind::Draft | Kind::Replace(_), None) => Stands::Unfiled,
            };
            Entry {
                title: h.title,
                stands,
                body,
            }
        })
        .collect()
}

type Node = (String, String);

enum Outcome {
    Items(Vec<String>),
    Waits(String),
    Never(String),
}

/// What a live request still lacks before its work is all items.
fn unsettled(id: &str, l: &Loaded) -> Option<String> {
    if let Some(why) = &l.unreadable {
        return Some(format!("{id} cannot be read: {why}"));
    }
    if l.state != DONE {
        let state = if l.state.is_empty() {
            "not yet open"
        } else {
            &l.state
        };
        return Some(format!("request {id} is {state}"));
    }
    let unfiled: Vec<&str> = l
        .entries
        .iter()
        .filter(|e| e.stands == Stands::Unfiled)
        .map(|e| e.title.as_str())
        .collect();
    (!unfiled.is_empty()).then(|| format!("request {id} has not filed {}", quoted(&unfiled)))
}

struct World<'a> {
    store: &'a dyn Store,
    redrafts: BTreeMap<String, Vec<Link>>,
    loaded: BTreeMap<String, Option<Loaded>>,
    repo: Option<String>,
    issue: Option<String>,
    chain: BTreeSet<String>,
}

fn quoted(titles: &[&str]) -> String {
    titles
        .iter()
        .map(|t| format!("\"{t}\""))
        .collect::<Vec<_>>()
        .join(", ")
}

impl<'a> World<'a> {
    fn open(store: &'a dyn Store, request: &str) -> Result<Self, String> {
        let mut world = World {
            store,
            redrafts: BTreeMap::new(),
            loaded: BTreeMap::new(),
            repo: None,
            issue: None,
            chain: BTreeSet::from([request.to_string()]),
        };
        if let Some(own) = world.load(request)? {
            world.repo = own.repo.clone();
            world.issue = own.issue.clone();
            world.chain = world.chain_of(request, own.origin.as_deref())?;
        }
        Ok(world)
    }

    fn redrafts(&mut self, origin: &str) -> Result<Vec<Link>, String> {
        if let Some(held) = self.redrafts.get(origin) {
            return Ok(held.clone());
        }
        let found = self.store.redrafts(origin)?;
        self.redrafts.insert(origin.to_string(), found.clone());
        Ok(found)
    }

    /// The requests of `request`'s redraft chain, as the decider counts its rounds.
    fn chain_of(
        &mut self,
        request: &str,
        origin: Option<&str>,
    ) -> Result<BTreeSet<String>, String> {
        let root = origin.unwrap_or(request).to_string();
        let redrafts = self.redrafts(&root)?;
        let mut chain = vec![(root.as_str(), None, "")];
        chain.extend(
            redrafts
                .iter()
                .map(|l| (l.id.as_str(), Some(root.as_str()), "")),
        );
        let members = redraft_chain(&chain, request).map(|(members, _)| members);
        Ok(members
            .unwrap_or_else(|| vec![request])
            .into_iter()
            .map(str::to_string)
            .collect())
    }

    fn is_request(&mut self, id: &str) -> Result<bool, String> {
        Ok(self.load(id)?.is_some_and(|l| l.request))
    }

    fn load(&mut self, id: &str) -> Result<Option<Loaded>, String> {
        if let Some(held) = self.loaded.get(id) {
            return Ok(held.clone());
        }
        let found = match self.store.row(id)? {
            None => None,
            Some(row) => {
                let origin = match redraft_of(&row.description) {
                    Some(o) => self.store.row(o)?.map(|o| (o.description, o.external_ref)),
                    None => None,
                };
                let issue = sourced_ref(&row.description, &row.external_ref, origin.as_ref())
                    .map(str::to_string);
                let (entries, blocks, unreadable) = match Session::read(&row.notes, &row.metadata) {
                    Ok(s) => (entries(&s, &row.metadata), draft_blocks(&s), None),
                    Err(e) => (vec![], vec![], Some(e.why(id))),
                };
                Some(Loaded {
                    repo: row.repo,
                    issue,
                    state: row.state,
                    entries,
                    blocks,
                    unreadable,
                    request: row.request,
                    origin: redraft_of(&row.description).map(str::to_string),
                })
            }
        };
        self.loaded.insert(id.to_string(), found.clone());
        Ok(found)
    }

    /// `from` and every redraft made from one of them.
    fn with_redrafts(&mut self, from: Vec<String>) -> Result<BTreeSet<String>, String> {
        let mut found: BTreeSet<String> = from.iter().cloned().collect();
        let mut next = from;
        while let Some(at) = next.pop() {
            let origin = self.load(&at)?.and_then(|l| l.origin);
            for l in self.redrafts(origin.as_deref().unwrap_or(&at))? {
                if l.parent.as_ref().or(l.origin.as_ref()) == Some(&at)
                    && found.insert(l.id.clone())
                {
                    next.push(l.id.clone());
                }
            }
        }
        Ok(found)
    }

    /// The requests of this repository a target covers.
    fn covered(&mut self, target: &Target) -> Result<Vec<(String, Loaded)>, String> {
        let from = match target {
            Target::Id(id) => vec![id.clone()],
            Target::Issue(issue) => {
                let mut requests = Vec::new();
                for id in self.store.carrying(issue)? {
                    if self.is_request(&id)? {
                        requests.push(id);
                    }
                }
                requests
            }
        };
        let mut found = Vec::new();
        for id in self.with_redrafts(from)? {
            let Some(l) = self.load(&id)? else { continue };
            let sourced = match target {
                Target::Id(_) => true,
                Target::Issue(issue) => l.issue.as_ref() == Some(issue),
            };
            if sourced && l.repo == self.repo {
                found.push((id, l));
            }
        }
        Ok(found)
    }

    /// Why `id` is no request this repository's line can name.
    fn id_fault(&mut self, id: &str) -> Result<Option<&'static str>, String> {
        let own = self.repo.clone();
        Ok(match self.load(id)? {
            Some(l) if l.request => (l.repo != own).then_some("it belongs to another repository"),
            _ => Some("there is no such Skuld request"),
        })
    }

    fn resolve(&mut self, r: &Reference) -> Result<(Outcome, Vec<(String, Loaded)>), String> {
        if let Target::Issue(issue) = &r.target {
            if self.issue.as_ref() == Some(issue) {
                return Ok((Outcome::Never("it is the draft's own issue".into()), vec![]));
            }
        }
        if let Target::Id(id) = &r.target {
            if let Some(why) = self.id_fault(id)? {
                return Ok((Outcome::Never(why.into()), vec![]));
            }
        }
        let covered = self.covered(&r.target)?;
        let outcome = self.judge(r, &covered);
        Ok((outcome, covered))
    }

    fn judge(&self, r: &Reference, covered: &[(String, Loaded)]) -> Outcome {
        if covered.is_empty() {
            return Outcome::Waits("there is no request for it yet".into());
        }
        if let Some((id, _)) = covered.iter().find(|(id, _)| self.chain.contains(id)) {
            return Outcome::Never(format!(
                "it leads to {id}, a request of the draft's own chain"
            ));
        }
        let live: Vec<&(String, Loaded)> = covered.iter().filter(|(_, l)| !l.void()).collect();
        if live.is_empty() {
            let ended: Vec<String> = covered
                .iter()
                .map(|(id, l)| format!("{id} {}", l.state))
                .collect();
            return Outcome::Never(format!(
                "every request it covers ended DROPPED or SUPERSEDED ({})",
                ended.join(", ")
            ));
        }
        let pending: Vec<String> = live.iter().filter_map(|(id, l)| unsettled(id, l)).collect();
        let wanted = |e: &&Entry| r.title.as_ref().is_none_or(|t| *t == e.title);
        let items: BTreeSet<String> = live
            .iter()
            .flat_map(|(_, l)| l.entries.iter().filter(wanted))
            .filter_map(|e| match &e.stands {
                Stands::Item(id) => Some(id.clone()),
                Stands::Unfiled | Stands::Nothing => None,
            })
            .collect();
        let items: Vec<String> = items.into_iter().collect();
        match &r.title {
            Some(title) => {
                let unfiled = live.iter().any(|(_, l)| {
                    l.entries
                        .iter()
                        .filter(wanted)
                        .any(|e| e.stands == Stands::Unfiled)
                });
                if !items.is_empty() && !unfiled {
                    Outcome::Items(items)
                } else if !pending.is_empty() {
                    Outcome::Waits(pending.join("; "))
                } else {
                    Outcome::Never(format!(
                        "the work is settled and holds no filed draft titled \"{title}\""
                    ))
                }
            }
            None if !pending.is_empty() => Outcome::Waits(pending.join("; ")),
            None if items.is_empty() => {
                Outcome::Never("the work is settled and came to no item".into())
            }
            None => Outcome::Items(items),
        }
    }

    /// The reference a token is, if it names a request's or an issue's work.
    fn reference(&mut self, t: &str) -> Result<Option<Reference>, String> {
        Ok(match token(t) {
            Some(Token::Work(r)) => Some(r),
            Some(Token::Id(id)) if self.is_request(&id)? => Some(Reference {
                target: Target::Id(id),
                title: None,
            }),
            Some(Token::Id(_) | Token::Draft(_)) | None => None,
        })
    }

    fn unfiled(&mut self, node: &Node) -> Result<Option<(Entry, Vec<String>)>, String> {
        Ok(self.load(&node.0)?.and_then(|l| {
            let entry = l
                .entries
                .iter()
                .find(|e| e.title == node.1 && e.stands == Stands::Unfiled)?;
            (l.state == DONE).then(|| (entry.clone(), l.blocks.clone()))
        }))
    }

    /// The unfiled drafts the draft at `node` waits on, each with the token that says so.
    fn waits_on(&mut self, node: &Node) -> Result<Vec<(String, Node)>, String> {
        let Some((entry, blocks)) = self.unfiled(node)? else {
            return Ok(vec![]);
        };
        let mut found = Vec::new();
        for t in Loaded::tokens(&entry.body) {
            if let Some(Token::Draft(n)) = token(&t) {
                if let Some(title) = n.checked_sub(1).and_then(|n| blocks.get(n)) {
                    found.push((t, (node.0.clone(), title.clone())));
                }
                continue;
            }
            let Some(r) = self.reference(&t)? else {
                continue;
            };
            for (id, l) in self.covered(&r.target)? {
                let wanted = |e: &&Entry| {
                    e.stands == Stands::Unfiled && r.title.as_ref().is_none_or(|x| *x == e.title)
                };
                if l.state == DONE {
                    found.extend(
                        l.entries
                            .iter()
                            .filter(wanted)
                            .map(|e| (t.clone(), (id.clone(), e.title.clone()))),
                    );
                }
            }
        }
        Ok(found)
    }

    fn reachable(
        &mut self,
        from: &Node,
        edges: &mut BTreeMap<Node, Vec<(String, Node)>>,
    ) -> Result<BTreeSet<Node>, String> {
        let mut seen = BTreeSet::new();
        let mut next = VecDeque::from([from.clone()]);
        while let Some(at) = next.pop_front() {
            if !edges.contains_key(&at) {
                let out = self.waits_on(&at)?;
                edges.insert(at.clone(), out);
            }
            for (_, to) in &edges[&at] {
                if seen.insert(to.clone()) {
                    next.push_back(to.clone());
                }
            }
        }
        Ok(seen)
    }

    /// Moves to `never` each reference of `node` on a loop through another request.
    fn name_loops(&mut self, node: &Node, deps: &mut Deps) -> Result<(), String> {
        let mut edges = BTreeMap::new();
        let ahead = self.reachable(node, &mut edges)?;
        if !ahead.contains(node) {
            return Ok(());
        }
        let mut looped = BTreeSet::new();
        for m in &ahead {
            if self.reachable(m, &mut edges)?.contains(node) {
                looped.insert(m.clone());
            }
        }
        let requests: BTreeSet<&str> = looped.iter().map(|n| n.0.as_str()).collect();
        if requests.len() < 2 {
            return Ok(());
        }
        let why = format!(
            "the references of requests {} lead back to each other",
            requests.into_iter().collect::<Vec<_>>().join(", ")
        );
        let on: BTreeSet<&String> = edges[node]
            .iter()
            .filter(|(_, to)| looped.contains(to))
            .map(|(t, _)| t)
            .collect();
        for t in on {
            if let Some(at) = deps.waits.iter().position(|s| s.reference == *t) {
                deps.waits.remove(at);
                deps.never.push(Said {
                    reference: t.clone(),
                    why: why.clone(),
                });
            }
        }
        Ok(())
    }

    fn deps(&mut self, request: &str, title: &str, body: &str) -> Result<Option<Deps>, String> {
        let mut deps = Deps::default();
        let mut any = false;
        for t in Loaded::tokens(body) {
            let Some(r) = self.reference(&t)? else {
                if let Some(Token::Id(id)) = token(&t) {
                    deps.resolved.insert(t, vec![id]);
                    any = true;
                }
                continue;
            };
            any = true;
            let (outcome, covered) = self.resolve(&r)?;
            deps.named.push(Named {
                reference: t.clone(),
                requests: covered.iter().map(|(id, l)| shown(id, l)).collect(),
            });
            match outcome {
                Outcome::Items(items) => {
                    deps.resolved.insert(t, items);
                }
                Outcome::Waits(why) => deps.waits.push(Said { reference: t, why }),
                Outcome::Never(why) => deps.never.push(Said { reference: t, why }),
            }
        }
        if !deps.waits.is_empty() {
            self.name_loops(&(request.to_string(), title.to_string()), &mut deps)?;
        }
        Ok(any.then_some(deps))
    }
}

fn shown(id: &str, l: &Loaded) -> Covered {
    let drafts = l
        .entries
        .iter()
        .map(|e| {
            let stands = match &e.stands {
                _ if l.void() => "stands for nothing".to_string(),
                Stands::Unfiled => "not filed".to_string(),
                Stands::Item(item) => format!("item {item}"),
                Stands::Nothing => "declined".to_string(),
            };
            (e.title.clone(), stands)
        })
        .collect();
    Covered {
        id: id.to_string(),
        state: l.state.clone(),
        drafts,
    }
}

/// Whether a line of `bodies` names anything a store read is needed for.
pub fn reads_needed<'a>(bodies: impl IntoIterator<Item = &'a str>) -> bool {
    bodies.into_iter().any(|body| {
        Loaded::tokens(body)
            .iter()
            .any(|t| matches!(token(t), Some(Token::Id(_) | Token::Work(_))))
    })
}

/// What the line of each draft and replacement of `request` not declined comes to now.
pub fn evaluate(request: &str, store: &dyn Store) -> Result<Report, String> {
    let row = store
        .row(request)?
        .ok_or_else(|| format!("no such bead {request}"))?;
    let session = Session::read(&row.notes, &row.metadata).map_err(|e| e.why(request))?;
    let standing: Vec<Entry> = entries(&session, &row.metadata)
        .into_iter()
        .filter(|e| e.stands != Stands::Nothing)
        .collect();
    let mut report = Report::default();
    if !reads_needed(standing.iter().map(|e| e.body.as_str())) {
        return Ok(report);
    }
    let mut world = World::open(store, request)?;
    for e in standing {
        if let Some(deps) = world.deps(request, &e.title, &e.body)? {
            report.drafts.insert(e.title, deps);
        }
    }
    Ok(report)
}

const OWN_CHAIN: &str = "; name a draft of this request as `draft N`";

impl World<'_> {
    /// Why `work done` refuses the token `t`; `new_item` when its draft is filed as a new item.
    fn refusal(&mut self, t: &str, new_item: bool) -> Result<Option<String>, String> {
        let Some(r) = self.reference(t)? else {
            return Ok(match token(t) {
                Some(Token::Id(id)) if self.store.row(&id)?.is_none() => {
                    Some("there is no such item or Skuld request".to_string())
                }
                _ => None,
            });
        };
        if !new_item {
            return Ok(Some("this draft is not filed as a new item, so it carries no reference; name the ids of the items it waits on".to_string()));
        }
        Ok(match &r.target {
            Target::Issue(issue) if self.issue.as_ref() == Some(issue) => {
                Some(format!("it is the draft's own issue{OWN_CHAIN}"))
            }
            Target::Issue(_) => None,
            Target::Id(id) if self.chain.contains(id) => Some(format!(
                "it is a request of this draft's own chain{OWN_CHAIN}"
            )),
            Target::Id(id) => self.id_fault(id)?.map(str::to_string),
        })
    }
}

/// The refusals `work done` earns for the lines of `request`'s drafts. `new_item` says whether a
/// draft is filed as a new item; any other may carry no reference.
pub fn done_refusals(
    request: &str,
    session: &Session,
    new_item: &dyn Fn(&str) -> bool,
    store: &dyn Store,
) -> Result<Vec<String>, String> {
    let drafts = crate::last_drafts(session);
    if !reads_needed(drafts.iter().map(|(_, b)| b.as_str())) {
        return Ok(vec![]);
    }
    let mut world = World::open(store, request)?;
    let mut refusals = Vec::new();
    for (title, body) in drafts {
        for t in Loaded::tokens(&body) {
            if let Some(why) = world.refusal(&t, new_item(&title))? {
                refusals.push(format!("draft \"{title}\": `Depends:` names `{t}`: {why}"));
            }
        }
    }
    Ok(refusals)
}

#[cfg(test)]
mod tests;
